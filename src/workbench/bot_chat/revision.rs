use super::*;
use crate::bot::BotConversation;

impl LiveTurn {
    // Invalidate the connection callbacks, preserving their queue order. A late retry
    // timer only moves a task to pending, which is gated by the current phase.
    pub(super) fn recall_connections(&mut self) {
        let mut tickets: Vec<_> = self.connecting.drain().collect();
        tickets.sort_unstable_by_key(|(ticket, _)| *ticket);
        for (_, waiting) in tickets.into_iter().rev() {
            self.pending.push_front(waiting.task);
        }
    }

    pub(super) fn reconcile_withdrawals(
        &mut self,
        room: &BotConversation,
        turn: &str,
    ) -> Vec<String> {
        let withdrawn = room
            .tasks
            .iter()
            .filter(|t| t.turn_id == turn && t.withdrawn.is_some());
        let mut stops = Vec::new();
        for task in withdrawn {
            self.pending.retain(|row| row.id != task.id);
            self.retrying.retain(|_, row| row.id != task.id);
            self.connecting.retain(|_, row| row.task.id != task.id);
            if task.status == TaskStatus::Running
                && let Some(run) = &task.run_id
                && self.active.contains(run)
            {
                stops.push(run.clone());
            }
        }
        if !stops.is_empty() {
            self.recall_connections();
        }
        stops
    }
}

impl Workbench {
    pub(in crate::workbench) fn steer_bot_round(
        &mut self,
        key: &TurnKey,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(
            self.can_stop_bot_round(key),
            "该轮已结束或正在停止，插话未发送。"
        );
        let request = self.change_bot_store(
            |store| {
                let room = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == key.room && !r.archived)
                    .context("会话已不存在或已归档。")?;
                ensure!(room.direct_bot_id.is_none(), "私聊不支持主助手调整计划。");
                room.turn_mut(&key.turn)
                    .context("找不到目标轮次。")?
                    .steer(text)
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(key).unwrap();
        live.phase = Phase::Ready;
        live.recall_connections();
        live.text = request;
        // A user who steers an @-routed group round explicitly brings the coordinator in.
        live.mentions.clear();
        live.broadcast = false;
        self.ask_coordinator(key, None, window, cx);
        Ok(())
    }

    pub(super) fn hold_revision(
        &mut self,
        key: &TurnKey,
        error: anyhow::Error,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.main_turns.get_mut(key) else {
            return;
        };
        live.phase = Phase::Held;
        let message = format!("调整失败，已暂停新派工。{error:#}");
        self.set_chat_progress(key, message, cx);
    }

    pub(in crate::workbench) fn revision_held(&self, key: &TurnKey) -> bool {
        self.main_turns
            .get(key)
            .is_some_and(|live| matches!(live.phase, Phase::Held))
    }

    pub(super) fn check_stop_target(&self, key: &TurnKey, id: &str) -> Result<()> {
        let task = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == key.room)
            .and_then(|room| room.task(id))
            .filter(|t| t.turn_id == key.turn)
            .context("只能撤下本轮已登记的任务。")?;
        ensure!(
            !self.bot_handoffs.contains_key(id)
                && !task
                    .run_id
                    .as_ref()
                    .is_some_and(|run| self.bot_takeovers.contains_key(run)),
            "不能打断已接管或等待接管的任务。"
        );
        if task.status == TaskStatus::Running {
            ensure!(
                task.run_id
                    .as_ref()
                    .is_some_and(|run| self.can_cancel_bot_run(key, run)),
                "任务已在停止或已结束。"
            );
        }
        Ok(())
    }

    pub(super) fn sync_withdrawals(&mut self, key: &TurnKey, cx: &mut Context<Self>) {
        let Some(room) = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == key.room)
        else {
            return;
        };
        let Some(live) = self.main_turns.get_mut(key) else {
            return;
        };
        let stops = live.reconcile_withdrawals(room, &key.turn);
        if !stops.is_empty() {
            self.set_chat_progress(key, "正在等待已撤下的任务退出…".into(), cx);
            for id in stops {
                self.cancel_bot_task(&id, cx);
            }
        } else {
            self.set_chat_progress(key, "已调整计划，正在等待保留的工作…".into(), cx);
        }
    }

    pub(in crate::workbench) fn resume_bot_schedule(
        &mut self,
        key: &TurnKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if self.revision_held(key) {
            self.ask_coordinator(key, None, window, cx);
            return Ok(());
        }
        let bindings = self
            .bot_store
            .bots
            .iter()
            .filter_map(|bot| Some((bot.id.clone(), self.assistant_binding(bot).ok()?)))
            .collect();
        let (_, pending) = self.activate_round(
            key.clone(),
            |store| {
                let room = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == key.room)
                    .context("会话已不存在。")?;
                restore_queue(room, &key.turn, &bindings)
            },
            cx,
        )?;
        self.main_turns
            .get_mut(key)
            .unwrap()
            .pending
            .extend(pending);
        self.settle_bot_round(key, window, cx);
        self.sync_bot_notices(window, cx);
        Ok(())
    }
}

pub(super) fn restore_queue(
    room: &mut BotConversation,
    turn: &str,
    bindings: &HashMap<String, String>,
) -> Result<Vec<BoundTask>> {
    let mut pending = Vec::new();
    for task in room
        .tasks
        .iter()
        .filter(|t| t.turn_id == turn && t.status == TaskStatus::Interrupted)
    {
        if !task.restorable() {
            ensure!(
                task.run_id.is_none(),
                "#{} 的上次执行未确认，请先核实并单独处理。",
                task.seq
            );
            continue;
        }
        let binding = bindings
            .get(&task.bot_id)
            .context("队列中的助手已不可用。")?;
        ensure!(
            room.members.contains(&task.bot_id) && task.queued_binding.as_ref() == Some(binding),
            "#{} 的执行配置已变化，请单独处理。",
            task.seq
        );
        pending.push(BoundTask {
            id: task.id.clone(),
            binding: binding.clone(),
        });
    }
    let revising = room
        .turns
        .iter()
        .any(|t| t.id == turn && t.revision_pending());
    ensure!(!pending.is_empty() || revising, "没有可以恢复的排队任务。");
    for task in room
        .tasks
        .iter_mut()
        .filter(|t| t.turn_id == turn && t.restorable())
    {
        let task = std::sync::Arc::make_mut(task);
        task.status = TaskStatus::Queued;
        task.detail = None;
        task.finished_at = None;
    }
    if !pending.is_empty() {
        room.turn_mut(turn)
            .context("找不到轮次。")?
            .record_event(format!("已恢复 {} 项尚未下发的任务。", pending.len()), None);
    }
    Ok(pending)
}
