//! Async preparation uses the same revocable tickets as SSH connection waits.
//! No CLI is started until the UI thread has rechecked the queue entry.
use super::*;
use crate::bot::launch::{CheckedLaunch, LaunchSpec, RuleSource, queue_stamp};
use crate::ssh::Connection;
use std::sync::Arc;

pub(in crate::workbench) struct PreparedWorker {
    checked: CheckedLaunch,
    reviewed: Option<crate::bot::workspace::WorkPaths>,
    connection: Option<Arc<Connection>>,
    read_connection: Option<Arc<Connection>>,
    workspace_revision: u64,
}

// One correction per round. A second invalid plan needs user input, never
// a wider implicit scope or an endless cycle of coordinator requests.
fn request_scope_revision(
    room: &mut crate::bot::BotConversation,
    key: &TurnKey,
    id: &str,
    reason: &str,
) -> bool {
    let Some(task) = room.task(id) else {
        return false;
    };
    if room.id != key.room
        || room.direct_bot_id.is_some()
        || task.turn_id != key.turn
        || task.status != TaskStatus::Queued
        || task.run_id.is_some()
        || matches!(task.caller, TaskCaller::User)
    {
        return false;
    }
    let seq = task.seq;
    let Some(turn) = room.turn_mut(&key.turn) else {
        return false;
    };
    if turn
        .events
        .iter()
        .any(|event| event.kind == TurnEventKind::ScopeRejected)
    {
        return false;
    }
    turn.events.push(TurnEvent {
        proposal_id: None,
        kind: TurnEventKind::ScopeRejected,
        at: crate::config::sync_time(),
        message: format!("任务 #{seq} 未启动，已退回主助手重新规划。{reason}"),
        task_id: Some(id.to_owned()),
    });
    true
}

impl Workbench {
    fn shared_read_connection(&self, spec: &LaunchSpec) -> Result<Option<Arc<Connection>>> {
        let Some(request) = &spec.shared_read else {
            return Ok(None);
        };
        let profile = request.verify_route(&self.bot_store, |bot| self.assistant_binding(bot))?;
        self.workspace_connection(profile)
            .context("请先连接只读目录所在的 SSH 主机")
    }

    pub(super) fn assignment_binding(&self, room: &str, bot: &BotDefinition) -> Result<String> {
        queue_stamp(&self.bot_store, room, bot, self.assistant_binding(bot)?)
    }

    fn workspace_connection(&self, profile: &str) -> Result<Option<Arc<Connection>>> {
        if crate::bot::on_device(profile) {
            return Ok(None);
        }
        Ok(Some(
            self.bot_tab(profile)
                .and_then(|tab| tab.connection.clone())
                .context("请先连接项目或助手所在的 SSH 主机。")?,
        ))
    }

    fn workspace_sources(
        &self,
        key: &TurnKey,
        task: &BoundTask,
        profile: &str,
    ) -> Result<(LaunchSpec, Option<Arc<Connection>>, Option<RuleSource>)> {
        let room = self
            .bot_store
            .conversations
            .iter()
            .find(|room| room.id == key.room)
            .context("会话已不存在")?;
        let row = room.task(&task.id).context("任务已不存在")?;
        let spec = LaunchSpec::new(&self.bot_store, room, row)?;
        let connection = self.workspace_connection(profile)?;
        let source = if room.project_id == DEFAULT_PROJECT_ID {
            None
        } else {
            let project = self
                .bot_store
                .project(&room.project_id)
                .context("找不到所属项目")?;
            Some(RuleSource {
                choice: project.coordinator.clone(),
                root: project.working_dir.clone(),
                connection: self.workspace_connection(&project.profile_id)?,
            })
        };
        Ok((spec, connection, source))
    }

    pub(super) fn check_assignment_workspace(
        &mut self,
        key: &TurnKey,
        task: &BoundTask,
        profile: &str,
        cx: &mut Context<Self>,
    ) {
        let check =
            self.workspace_sources(key, task, profile)
                .and_then(|(spec, connection, source)| {
                    let read_connection = self.shared_read_connection(&spec)?;
                    Ok((spec, connection, source, read_connection))
                });
        let workspace_revision = self.bot_workspace_revisions.get(profile);
        let ticket = self.new_id();
        let live = self.main_turns.get_mut(key).unwrap();
        live.connecting.insert(
            ticket,
            WaitingAssignment {
                task: task.clone(),
                wait: AssignmentWait::Checking,
            },
        );
        let events = self.events.clone();
        let key = key.clone();
        self.set_chat_progress(&key, "正在核验执行目录与交接证据…".into(), cx);
        self.runtime.spawn(async move {
            let result = async {
                let (spec, connection, source, read_connection) = check?;
                let rules = match source {
                    Some(r) => r.read().await?,
                    None => None,
                };
                let mut checked = spec.check(connection.as_deref(), rules).await?;
                checked.read_shared(read_connection.as_deref()).await?;
                Ok(Box::new(PreparedWorker {
                    checked,
                    reviewed: None,
                    connection,
                    read_connection,
                    workspace_revision,
                }))
            }
            .await;
            let _ = events
                .send(Event::MainChat(ChatEvent::WorkspaceChecked {
                    key,
                    ticket,
                    result,
                }))
                .await;
        });
    }

    pub(super) fn after_workspace_check(
        &mut self,
        key: &TurnKey,
        ticket: u64,
        result: Result<Box<PreparedWorker>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.main_turns.get_mut(key).filter(|live| !live.stopping) else {
            return;
        };
        let Some(waiting) = live.connecting.remove(&ticket) else {
            return;
        };
        let task = waiting.task;
        let ready = matches!(live.phase, Phase::Ready)
            && self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == key.room)
                .is_some_and(|room| !room.dispatch_paused(&key.turn) && is_runnable(room, &task));
        if !ready {
            live.pending.push_back(task);
        } else if let Err(error) =
            result.and_then(|prepared| self.launch_checked_worker(key, &task, *prepared, cx))
        {
            if let Some(issue @ StartupIssue::Network) =
                StartupIssue::before_launch(&format!("{error:#}"))
                && self.retry_worker_start(key, &task.id, None, issue, cx)
            {
                self.settle_bot_round(key, window, cx);
                return;
            }
            let missing = self
                .bot_store
                .conversations
                .iter()
                .find(|room| room.id == key.room)
                .and_then(|room| {
                    self.bot_store
                        .missing_workspace_mapping(room, &room.task(&task.id)?.bot_id)
                });
            let reason = if let Some((project, bot)) = missing {
                let target = self.bot_project_location(&bot.profile_id);
                format!(
                    "「{}」在「{}」执行，缺少项目「{}」的工作目录映射。请选择该环境中已有的项目根目录，保存后重试。映射不会复制文件。",
                    bot.name, target, project.name
                )
            } else {
                format!("任务未启动，请核对执行环境、项目目录和交接材料后重试。{error:#}")
            };
            let message = crate::bot::launch::short_problem(&reason);
            let invalid_scope = error.is::<crate::bot::launch::InvalidScope>();
            let saved = self.change_bot_store(
                |store| {
                    if invalid_scope
                        && let Some(room) =
                            store.conversations.iter_mut().find(|r| r.id == key.room)
                        && request_scope_revision(room, key, &task.id, &format!("{error:#}"))
                    {
                        return Ok(true);
                    }
                    store.system_question(&key.room, &task.id, &message, vec!["重试".into()])?;
                    Ok(false)
                },
                cx,
            );
            match saved {
                Err(error) => {
                    self.record_dispatch_problem(key, &task.id, None, &format!("{error:#}"), cx)
                }
                Ok(true) => self
                    .main_turns
                    .get_mut(key)
                    .unwrap()
                    .pending
                    .push_front(task),
                Ok(false) => self.set_chat_progress(key, message, cx),
            }
        }
        self.settle_bot_round(key, window, cx);
    }

    fn launch_checked_worker(
        &mut self,
        key: &TurnKey,
        task: &BoundTask,
        prepared: PreparedWorker,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let profile = &prepared.checked.workspace.plan.profile_id;
        if self.bot_workspace_revisions.get(profile) != prepared.workspace_revision {
            self.main_turns
                .get_mut(key)
                .unwrap()
                .pending
                .push_front(task.clone());
            return Ok(());
        }
        let checked = &prepared.checked;
        let current = self.shared_read_connection(&checked.spec)?;
        ensure!(
            match (&prepared.read_connection, &current) {
                (Some(start), Some(now)) => Arc::ptr_eq(start, now),
                (None, None) => true,
                _ => false,
            },
            "读取期间授权来源的 SSH 连接发生变化"
        );
        let room = self
            .bot_store
            .conversations
            .iter()
            .find(|room| room.id == key.room)
            .context("会话已不存在")?;
        let row = room.task(&task.id).context("任务已不存在")?;
        let turn = room
            .turns
            .iter()
            .find(|t| t.id == key.turn)
            .context("轮次已结束")?;
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == row.bot_id)
            .context("助手已不存在")?;
        ensure!(
            self.assignment_binding(&key.room, bot)? == task.binding,
            "等待期间助手或项目配置已更改"
        );
        if let Some(connection) = &prepared.connection {
            ensure!(
                self.workspace_connection(&bot.profile_id)?
                    .is_some_and(|c| Arc::ptr_eq(connection, &c)),
                "核验后 SSH 连接发生变化"
            );
        }
        if turn.project_rules_digest().is_some_and(|hash| {
            hash != crate::bot::local_agent::project_rules_digest(checked.rules.as_deref())
        }) {
            self.change_bot_store(
                |store| {
                    let turn = store
                        .conversations
                        .iter_mut()
                        .find(|r| r.id == key.room)
                        .and_then(|r| r.turn_mut(&key.turn))
                        .context("轮次已结束")?;
                    turn.events.push(TurnEvent {
                        proposal_id: None,
                        kind: TurnEventKind::RulesChanged,
                        at: crate::config::sync_time(),
                        message: "项目 BOTS.md 已变化，正在重新核对派工与剩余任务。".into(),
                        task_id: Some(task.id.clone()),
                    });
                    Ok(())
                },
                cx,
            )?;
            let live = self.main_turns.get_mut(key).unwrap();
            live.pending.push_front(task.clone());
            live.recall_connections();
            return Ok(());
        }
        let blocker = self
            .bot_store
            .workspace_blocker(&checked.workspace, |id| self.bot_runs.contains_key(id));
        // Scope inference cannot launch or authorize a worker. Re-enter the
        // ordinary preparation path after it returns, even on fallback.
        if let Some(paths) = prepared.reviewed {
            ensure!(
                LaunchSpec::new(&self.bot_store, room, row)? == checked.spec,
                "核对范围期间任务或交接材料已改变"
            );
            let paths = if checked.workspace.validate_scope(&paths).is_ok() {
                paths
            } else {
                Default::default()
            };
            self.change_bot_store(
                |store| {
                    store
                        .conversations
                        .iter_mut()
                        .find(|r| r.id == key.room)
                        .context("会话已不存在")?
                        .apply_scope_review(&task.id, paths)
                },
                cx,
            )?;
            self.main_turns
                .get_mut(key)
                .unwrap()
                .pending
                .push_front(task.clone());
            return Ok(());
        }
        if checked.needs_scope_review(row, blocker.is_some()) {
            let project = self
                .bot_store
                .project(&room.project_id)
                .context("项目已不存在")?;
            let connection = self.workspace_connection(&project.profile_id)?;
            let choice = room.coordinator.clone();
            let root = project.working_dir.clone();
            let model = coordinator_turn_model(
                &turn.prompt,
                turn.model.as_deref(),
                room.direct_bot_id.is_some(),
                &self.bot_store.bots,
            )
            .map(str::to_owned);
            let context = checked.scope_review_context(room, row, &turn.effective_request());
            let ticket = self.new_id();
            let (cancel, cancelled) = oneshot::channel();
            self.main_turns.get_mut(key).unwrap().connecting.insert(
                ticket,
                WaitingAssignment {
                    task: task.clone(),
                    wait: AssignmentWait::ReviewingScope { _cancel: cancel },
                },
            );
            let events = self.events.clone();
            let key = key.clone();
            self.set_chat_progress(&key, "主助手正在核对任务的读写范围…".into(), cx);
            self.runtime.spawn(async move {
                let mut worker = prepared;
                let (stop, stopped) = oneshot::channel();
                let review = crate::bot::local_agent::review_scope(
                    choice,
                    connection.as_deref(),
                    &root,
                    model.as_deref(),
                    context,
                    stopped,
                );
                tokio::pin!(review);
                worker.reviewed = Some(tokio::select! {
                    result = &mut review => result.unwrap_or_default(),
                    _ = tokio::time::timeout(Duration::from_secs(60), cancelled) => {
                        // Let the CLI adapter stop its child and clean up the
                        // temporary workspace before retiring this ticket.
                        let _ = stop.send(());
                        let _ = review.await;
                        Default::default()
                    }
                });
                let _ = events
                    .send(Event::MainChat(ChatEvent::WorkspaceChecked {
                        key,
                        ticket,
                        result: Ok(Box::new(worker)),
                    }))
                    .await;
            });
            return Ok(());
        }

        // Recalled wait tickets and delayed checks can outlive a writer.
        // Consult the durable task state as well as the local active map.
        for other in &self.bot_store.conversations {
            for interrupted in other
                .tasks
                .iter()
                .filter(|other_task| other_task.id != task.id && other.needs_exit_check(other_task))
            {
                if let Some(run) = other
                    .runs
                    .iter()
                    .rev()
                    .find(|run| Some(&run.id) == interrupted.run_id.as_ref())
                    && run.status == BotRunStatus::Interrupted
                    && run
                        .workspace
                        .as_ref()
                        .is_some_and(|work| checked.workspace.conflicts_with(work))
                {
                    let run = run.id.clone();
                    return self.change_bot_store(
                        |store| store.workspace_blocked_question(&key.room, &task.id, &run),
                        cx,
                    );
                }
            }
        }
        if let Some((room, run, path)) = blocker {
            let owner = run.id.clone();
            let seq = run
                .task_id
                .as_deref()
                .and_then(|id| room.task(id))
                .map(|task| format!("#{} ", task.seq))
                .unwrap_or_default();
            let location = if room.id == key.room {
                String::new()
            } else {
                format!(
                    "会话「{}」的 ",
                    room.title.chars().take(24).collect::<String>()
                )
            };
            let detail = format!("等待{location}{seq}@{} 释放路径 {path}", run.bot_name);
            let ticket = self.new_id();
            let live = self.main_turns.get_mut(key).unwrap();
            live.connecting.insert(
                ticket,
                WaitingAssignment {
                    task: task.clone(),
                    wait: AssignmentWait::Writer {
                        run_id: owner,
                        detail: detail.clone(),
                    },
                },
            );
            self.set_chat_progress(key, detail, cx);
            return Ok(());
        }
        let detail = format!("@{} 正在执行任务…", bot.name);
        let id = self.start_addressed_task(&key.room, &task.id, &task.binding, checked, cx)?;
        self.main_turns.get_mut(key).unwrap().active.insert(id);
        self.set_chat_progress(key, detail, cx);
        Ok(())
    }
}

impl Workbench {
    pub(in crate::workbench) fn workspace_wait_detail(
        &self,
        room: &crate::bot::BotConversation,
        task: &crate::bot::board::BoardTask,
    ) -> Option<String> {
        if task.status != TaskStatus::Queued {
            return None;
        }
        let turn = self
            .main_turns
            .get(&TurnKey::new(&room.id, &task.turn_id))?;
        turn.connecting
            .values()
            .find_map(|entry| match &entry.wait {
                AssignmentWait::ReviewingScope { .. } if entry.task.id == task.id => {
                    Some("主助手正在核对读写范围…".into())
                }
                AssignmentWait::Writer { detail, .. } if entry.task.id == task.id => {
                    Some(detail.clone())
                }
                _ => None,
            })
    }

    pub(in crate::workbench) fn release_workspace_waiters(
        &mut self,
        id: &str,
        status: BotRunStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut affected = Vec::new();
        for (key, live) in &mut self.main_turns {
            let mut tickets = live
                .connecting
                .iter()
                .filter_map(|(ticket, entry)| {
                    matches!(&entry.wait, AssignmentWait::Writer { run_id, .. } if run_id == id)
                        .then_some(*ticket)
                })
                .collect::<Vec<_>>();
            tickets.sort_unstable();
            if tickets.is_empty() {
                continue;
            }
            let mut unknown = vec![];
            for ticket in tickets {
                let entry = live.connecting.remove(&ticket).unwrap();
                if status == BotRunStatus::Interrupted {
                    unknown.push(entry.task.id);
                } else {
                    live.pending.push_back(entry.task);
                }
            }
            affected.push((key.clone(), unknown));
        }
        for (key, unknown) in affected {
            for task in unknown {
                if let Err(error) = self.change_bot_store(
                    |store| store.workspace_blocked_question(&key.room, &task, id),
                    cx,
                ) {
                    self.record_dispatch_problem(&key, &task, None, &format!("{error:#}"), cx);
                }
            }
            self.settle_bot_round(&key, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_new_cooperative_work_requests_one_scope_correction() -> Result<()> {
        let mut room: crate::bot::BotConversation = serde_json::from_value(json!({
            "id":"room", "title":"scope", "members":["bot"], "turns":[
                {"id":"round", "prompt":"Work", "status":"running", "started_at":1}
            ],
            "tasks":[
                {"id":"first","turn_id":"round","bot_id":"bot","bot_name":"bot","caller":{"kind":"coordinator"},
                 "created_at":1,"status":"queued","request":"Work"},
                {"id":"direct","turn_id":"round","bot_id":"bot","bot_name":"bot","caller":{"kind":"user"},
                 "created_at":1,"status":"queued","request":"Work"}
            ]
        }))?;
        let key = TurnKey::new("room", "round");
        assert!(!request_scope_revision(
            &mut room, &key, "direct", "invalid"
        ));
        assert!(request_scope_revision(&mut room, &key, "first", "invalid"));
        assert!(room.dispatch_paused("round"));
        let turn = room.turn_mut("round").unwrap();
        assert_eq!(
            turn.rejected_scope().unwrap().task_id.as_deref(),
            Some("first")
        );
        assert_eq!(turn.request_version(), 0);
        turn.events.push(TurnEvent {
            kind: TurnEventKind::Revision,
            at: 2,
            task_id: None,
            proposal_id: None,
            message: "Rechecked".into(),
        });
        assert!(turn.rejected_scope().is_none());
        assert!(!request_scope_revision(&mut room, &key, "first", "invalid"));
        assert!(!room.dispatch_paused("round"));
        Ok(())
    }
}
