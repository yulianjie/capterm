use super::*;
use crate::bot::board::TaskStatus;
use gpui_kit::component::notification::Notification;
use std::collections::HashSet;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct BotNotices {
    seen: HashSet<(String, String)>,
    initialized: bool,
    waiting: usize,
    working: usize,
    last_wait: Option<Instant>,
    grouped: usize,
}
impl Workbench {
    pub(in crate::workbench) fn restore_bot_badge(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            let Ok(count) = cx
                .background_executor()
                .spawn(async { crate::bot::BotStore::saved_waiting_count() })
                .await
            else {
                return;
            };
            let _ = view.update(cx, |v, c| {
                let notices = &mut v.bot_ui.shell.notices;
                if !notices.initialized && notices.waiting != count {
                    notices.waiting = count;
                    c.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::workbench) fn bot_counts(&self) -> (usize, usize) {
        if self.bot_store_lock.is_none() {
            let n = &self.bot_ui.shell.notices;
            return (n.waiting, n.working);
        }
        let mut workers = HashSet::new();
        let mut waiting = 0;
        for room in &self.bot_store.conversations {
            for t in &room.tasks {
                match t.status {
                    TaskStatus::WaitingUser => waiting += 1,
                    TaskStatus::Running => {
                        workers.insert(&t.bot_id);
                    }
                    _ => {}
                }
            }
        }
        (waiting, workers.len())
    }
    pub(in crate::workbench) fn cache_bot_counts(&mut self) {
        let (waiting, working) = self.bot_counts();
        let n = &mut self.bot_ui.shell.notices;
        n.waiting = waiting;
        n.working = working;
    }
    pub(in crate::workbench) fn sync_bot_notices(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let active = self.bot_mode && w.is_window_active();
        let n = &mut self.bot_ui.shell.notices;
        let mut now = HashSet::new();
        let mut messages = Vec::new();
        for room in &self.bot_store.conversations {
            for t in &room.tasks {
                let (label, detail, wait) = match t.status {
                    TaskStatus::WaitingUser => (
                        format!("{} 等待你决定", t.bot_name),
                        t.question
                            .as_ref()
                            .map(|q| q.question.clone())
                            .unwrap_or_else(|| t.title.clone()),
                        true,
                    ),
                    TaskStatus::Failed => (
                        format!("#{} {}失败", t.seq, t.title),
                        t.detail.clone().unwrap_or_else(|| room.title.clone()),
                        false,
                    ),
                    _ => continue,
                };
                let key = (
                    t.id.clone(),
                    format!("{}:{}", t.status.label(), t.run_id.as_deref().unwrap_or("")),
                );
                if n.initialized && !n.seen.contains(&key) {
                    if wait {
                        self.settings
                            .bot_layout
                            .collapsed_groups
                            .insert("wait".into(), false);
                    }
                    if !active {
                        messages.push((room.id.clone(), Some(t.id.clone()), label, detail, wait));
                    }
                }
                now.insert(key);
            }
            {
                for (i, t) in room
                    .turns
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.status == BotRunStatus::Succeeded)
                {
                    let key = (t.id.clone(), String::new());
                    if n.initialized
                        && !active
                        && self.settings.bot_completion_notifications
                        && !n.seen.contains(&key)
                    {
                        messages.push((
                            room.id.clone(),
                            None,
                            format!("{} · 第 {} 轮已完成", room.title, i + 1),
                            preview(&t.reply, 120),
                            false,
                        ));
                    }
                    now.insert(key);
                }
            }
        }
        n.initialized = true;
        n.seen = now;
        for (room, task, mut label, detail, wait) in messages {
            let t = Instant::now();
            let grouped = wait
                && n.last_wait
                    .is_some_and(|start| t.duration_since(start) < Duration::from_secs(30));
            if wait {
                if grouped {
                    n.grouped += 1;
                    label = format!("{} 项事项等待你", n.grouped);
                } else {
                    n.last_wait = Some(t);
                    n.grouped = 1;
                }
            }
            if grouped && let Some(index) = self.notifications.iter().position(|last| last.bot_wait)
            {
                self.notifications.remove(index);
            }
            self.notifications.push_front(super::super::SessionNotice {
                tab: 0,
                bot: Some((room.clone(), task.clone())),
                bot_wait: wait,
                label: label.clone(),
                message: detail.clone(),
                time: chrono::Local::now(),
                read: false,
            });
            self.notifications.truncate(50);
            let weak = c.weak_entity();
            let id = if wait {
                "bot-wait".to_owned()
            } else {
                task.clone().unwrap_or_else(|| room.clone())
            };
            let notice = Notification::new()
                .id1::<BotNotices>(SharedString::from(id))
                .title(label)
                .message(preview(detail.lines().next().unwrap_or_default(), 256))
                .in_app_and_system()
                .on_click(move |_, w, c| {
                    let _ = weak.update(c, |v, c| {
                        v.set_bot_mode(true, w, c);
                        if grouped {
                            v.next_bot_question(w, c);
                        } else if let Some(id) = &task {
                            v.jump_bot_task(&room, id, w, c);
                        } else {
                            v.select_bot_thread(room.clone(), w, c);
                        }
                    });
                });
            w.push_notification(notice, c);
        }
        self.cache_bot_counts();
    }
}
