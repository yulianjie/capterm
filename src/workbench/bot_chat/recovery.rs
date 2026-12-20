use super::*;
pub(super) use crate::bot::recovery::preflight_error;

#[derive(Clone, Default)]
pub(super) struct DecisionRetry {
    attempts: usize,
    pub(super) route: Option<RetryCli>,
}

impl LiveTurn {
    pub(super) fn take_decision_retry(&mut self, ticket: u64) -> Option<DecisionRetry> {
        if self.stopping || !matches!(self.phase, Phase::Backoff { ticket: t, .. } if ticket == t) {
            return None;
        }
        let Phase::Backoff { retry, .. } = std::mem::replace(&mut self.phase, Phase::Ready) else {
            unreachable!()
        };
        Some(retry)
    }
}

impl Workbench {
    pub(in crate::workbench) fn can_change_coordinator(&self, room: &str) -> bool {
        self.main_turns
            .iter()
            .filter(|(k, _)| k.room == room)
            .all(|(_, l)| !l.stopping && matches!(l.phase, Phase::Held))
    }

    pub(in crate::workbench) fn task_retry_label(
        &self,
        room: &crate::bot::BotConversation,
        task: &crate::bot::board::BoardTask,
    ) -> &'static str {
        if task.restorable() {
            return "恢复队列";
        }
        if let Some(label) = room
            .turns
            .iter()
            .find(|t| t.id == task.turn_id)
            .and_then(|turn| self.coordinator_resume_label(room, turn))
        {
            if label == "核对后继续决策" {
                return "核对后重试并恢复本轮";
            }
            return "重试并恢复本轮";
        }
        if task.recovery.repair.is_some() {
            "仅修正交接"
        } else {
            "重试任务"
        }
    }

    pub(in crate::workbench) fn clear_coordinator_overrides(&mut self, room: &str) {
        for (_, live) in self.main_turns.iter_mut().filter(|(k, _)| k.room == room) {
            live.coordinator_override = None;
        }
    }
    pub(super) fn retry_decision(
        &mut self,
        key: &TurnKey,
        mut retry: DecisionRetry,
        error: &anyhow::Error,
        cx: &mut Context<Self>,
    ) -> bool {
        let issue = match error.downcast_ref::<StartupIssue>() {
            Some(issue) => *issue,
            None if error.is::<crate::ssh::ChannelOpenFailure>() => StartupIssue::Network,
            None => return false,
        };
        let Some(room) = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == key.room && !r.archived)
        else {
            return false;
        };
        let fallback = room.retries.coordinator.as_ref().filter(|r| {
            retry.route.is_none()
                && self
                    .main_turns
                    .get(key)
                    .and_then(|l| l.coordinator_override.as_ref())
                    != Some(*r)
        });
        let Some((delay, switch)) = issue.next(retry.attempts, fallback.is_some()) else {
            return false;
        };
        if switch {
            retry.route = fallback.cloned();
        }
        retry.attempts += 1;
        let label = retry
            .route
            .as_ref()
            .or_else(|| self.main_turns.get(key)?.coordinator_override.as_ref())
            .map(RetryCli::label)
            .unwrap_or_else(|| {
                room.coordinator
                    .cli
                    .map_or("默认 CLI", |cli| cli.label())
                    .to_owned()
            });
        let message = format!(
            "主助手{issue} · {delay} 秒后用 {label} 重试本次决策（{}/3）",
            retry.attempts
        );
        let ticket = self.new_id();
        let Some(live) = self.main_turns.get_mut(key).filter(|l| !l.stopping) else {
            return false;
        };
        live.phase = Phase::Backoff { ticket, retry };
        if let Some(turn) = self
            .bot_store
            .conversations
            .iter_mut()
            .find(|r| r.id == key.room)
            .and_then(|r| r.turn_mut(&key.turn))
        {
            turn.record_event(message.clone(), None);
        }
        self.set_chat_progress(key, message, cx);
        self.save_bot_progress(cx);
        let events = self.events.clone();
        let key = key.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            let _ = events
                .send(Event::MainChat(ChatEvent::RetryDecision { key, ticket }))
                .await;
        });
        true
    }

    // A worker can fail before a CLI exists, or after a confirmed, empty startup.
    // Both paths re-enter normal preparation, including binding, scope and lock checks.
    pub(super) fn retry_worker_start(
        &mut self,
        key: &TurnKey,
        id: &str,
        run: Option<&str>,
        issue: StartupIssue,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(live) = self.main_turns.get(key).filter(|l| !l.stopping) else {
            return false;
        };
        let Some(room) = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == key.room && !r.archived)
        else {
            return false;
        };
        let Some(task) = room
            .task(id)
            .filter(|t| t.turn_id == key.turn && t.withdrawn.is_none())
        else {
            return false;
        };
        if self.bot_handoffs.contains_key(id)
            || task
                .run_id
                .as_ref()
                .is_some_and(|r| self.bot_takeovers.contains_key(r))
            || live.retrying.values().any(|b| b.id == id)
        {
            return false;
        }
        let Some(bot) = self.bot_store.members(room).find(|b| b.id == task.bot_id) else {
            return false;
        };
        let Ok(binding) = self.assignment_binding(&key.room, bot) else {
            return false;
        };
        if live.peers.get(&bot.id) != Some(&binding) {
            return false;
        }
        let next = room
            .retries
            .workers
            .get(&bot.id)
            .filter(|route| task.recovery.route.is_none() && route.worker(bot).is_ok());
        let Some((delay, switch)) = issue.next(task.recovery.attempts, next.is_some()) else {
            return false;
        };
        let route = next.filter(|_| switch).cloned();
        let label = route
            .as_ref()
            .or(task.recovery.route.as_ref())
            .map(RetryCli::label)
            .unwrap_or_else(|| bot.cli.label().to_owned());
        let message = format!(
            "#{} {issue} · {delay} 秒后用 {label} 重试（{}/3）",
            task.seq,
            task.recovery.attempts + 1
        );
        if let Err(error) = self.change_bot_store(
            |store| {
                let room = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == key.room)
                    .context("会话已不存在")?;
                room.queue_startup_retry(id, run, route, &message)
            },
            cx,
        ) {
            self.bot_problem = Some(format!("无法安排重试，{error:#}"));
            return false;
        }
        let ticket = self.new_id();
        let live = self.main_turns.get_mut(key).unwrap();
        live.pending.retain(|b| b.id != id);
        live.retrying.insert(
            ticket,
            BoundTask {
                id: id.to_owned(),
                binding,
            },
        );
        self.set_chat_progress(key, message, cx);
        self.send_retry_timer(key, ticket, delay);
        true
    }

    pub(super) fn send_retry_timer(&self, key: &TurnKey, ticket: u64, delay: u64) {
        let events = self.events.clone();
        let key = key.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            let _ = events
                .send(Event::MainChat(ChatEvent::RetryReady { key, ticket }))
                .await;
        });
    }
}
