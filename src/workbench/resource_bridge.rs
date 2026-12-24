use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use gpui_kit::*;

use crate::bot::board::{ResourceBridgeEvent, TaskStatus, parse_resource_bridge_state};
use crate::ssh::Connection;

#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) room_id: String,
    pub(crate) task_id: String,
    pub(crate) resource: String,
    pub(crate) event_path: String,
    pub(crate) working_dir: String,
    pub(crate) connection: Arc<Connection>,
}

fn remote_path(target: &Target) -> String {
    if target.event_path.starts_with('/') {
        target.event_path.clone()
    } else {
        format!(
            "{}/{}",
            target.working_dir.trim_end_matches('/'),
            target.event_path
        )
    }
}

async fn acknowledge_handoff(target: &Target, event: &ResourceBridgeEvent) {
    if event.state != crate::bot::board::ResourceEventState::Reserved {
        return;
    }
    let (Some(path), Some(k_task), Some(acquired_utc)) = (
        event.handoff_ack_path.as_deref(),
        event.k_task.as_deref(),
        event.acquired_utc.as_deref(),
    ) else {
        return;
    };
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("{}/{}", target.working_dir.trim_end_matches('/'), path)
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    let payload = serde_json::json!({
        "ack_by": "capterm-resource-bridge",
        "ack_utc": now.to_string(),
        "acquired_utc": acquired_utc,
        "k_task": k_task,
        "platform_delegate_sent": true,
        "event_id": event.event_id,
    })
    .to_string();
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
    let quoted = crate::bot::shell_quote(&path);
    let tmp = format!("{path}.capterm.tmp");
    let quoted_tmp = crate::bot::shell_quote(&tmp);
    let command = format!(
        "mkdir -p $(dirname {quoted}) && printf %s {encoded} | base64 -d > {quoted_tmp} && mv -f {quoted_tmp} {quoted}"
    );
    let _ = target.connection.exec(&command).await;
}

pub(crate) async fn poll(targets: Vec<Target>) -> Vec<ResourceBridgeEvent> {
    let mut events = Vec::new();
    for target in targets {
        let path = remote_path(&target);
        let quoted = crate::bot::shell_quote(&path);
        let command = format!("if [ -r {quoted} ]; then cat -- {quoted}; fi");
        let Ok(bytes) = target.connection.exec(&command).await else {
            continue;
        };
        let Ok(Some(event)) =
            parse_resource_bridge_state(&target.room_id, &target.task_id, &target.resource, &bytes)
        else {
            continue;
        };
        acknowledge_handoff(&target, &event).await;
        events.push(event);
    }
    events
}

impl super::Workbench {
    pub(super) fn resource_bridge_targets(&self) -> Vec<Target> {
        let mut targets = Vec::new();
        for room in &self.bot_store.conversations {
            for task in &room.tasks {
                let Some(wait) = task.resource_wait.as_ref() else {
                    continue;
                };
                let Some(event_path) = wait.event_path.as_deref() else {
                    continue;
                };
                let Some(bot) = self.bot_store.bots.iter().find(|bot| bot.id == task.bot_id) else {
                    continue;
                };
                let Some(connection) = self
                    .bot_tab(&bot.profile_id)
                    .and_then(|tab| tab.connection.clone())
                else {
                    continue;
                };
                targets.push(Target {
                    room_id: room.id.clone(),
                    task_id: task.id.clone(),
                    resource: wait.resource.clone(),
                    event_path: event_path.to_owned(),
                    working_dir: if room.working_dir.is_empty() {
                        bot.working_dir.clone()
                    } else {
                        room.working_dir.clone()
                    },
                    connection,
                });
            }
        }
        targets
    }

    pub(super) fn sync_resource_bridge_tick(&mut self, cx: &mut Context<Self>) {
        if self.resource_bridge_tick.is_some() || self.resource_bridge_targets().is_empty() {
            return;
        }
        let events = self.events.clone();
        let runtime = self.runtime.handle().clone();
        self.resource_bridge_tick = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let targets = view
                    .update(cx, |view, _| view.resource_bridge_targets())
                    .unwrap_or_default();
                if targets.is_empty() {
                    let _ = view.update(cx, |view, _| view.resource_bridge_tick = None);
                    break;
                }
                // Connection::exec uses Tokio timers and must run on the session runtime.
                // GPUI's background executor does not install a Tokio reactor.
                let found = runtime.spawn(poll(targets)).await.unwrap_or_default();
                if !found.is_empty() {
                    let _ = events.send(super::Event::ResourceBridge(found)).await;
                }
            }
        }));
    }

    pub(super) fn apply_resource_bridge(
        &mut self,
        events: Vec<ResourceBridgeEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let events: Vec<_> = events
            .into_iter()
            .filter(|event| {
                !self
                    .bot_store
                    .conversations
                    .iter()
                    .find(|room| room.id == event.room_id)
                    .and_then(|room| room.task(&event.task_id))
                    .is_some_and(|task| {
                        task.resource_event_ids
                            .iter()
                            .any(|id| id == &event.event_id)
                    })
            })
            .collect();
        if events.is_empty() {
            return;
        }
        let mut resumed = Vec::new();
        let result = self.change_bot_store(
            |store| {
                for event in &events {
                    store.apply_resource_event(
                        &event.room_id,
                        &event.task_id,
                        &event.event_id,
                        &event.resource,
                        event.state,
                        event.message.clone(),
                        event.lease_until,
                        event.replacement_bot_id.clone(),
                    )?;
                    if store
                        .conversations
                        .iter()
                        .find(|room| room.id == event.room_id)
                        .and_then(|room| room.task(&event.task_id))
                        .is_some_and(|task| {
                            task.status == TaskStatus::Queued && task.resource_wait.is_none()
                        })
                    {
                        resumed.push((event.room_id.clone(), event.task_id.clone()));
                    }
                }
                Ok(())
            },
            cx,
        );
        if let Err(error) = result {
            self.bot_problem = Some(format!("SSH 资源桥接失败：{error:#}"));
            cx.notify();
            return;
        }
        resumed.sort();
        resumed.dedup();
        for (room, task) in resumed {
            if let Err(error) = self.resume_resource_task(&room, &task, window, cx) {
                self.bot_problem = Some(format!("资源任务自动接续失败：{error:#}"));
            }
        }
        cx.notify();
    }
}
