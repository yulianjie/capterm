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
    pub(in crate::workbench) fn retry_stopped_task(
        &mut self,
        room: &str,
        id: &str,
        expected: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.retry_stopped_with_cli(room, id, expected, None, window, cx)
    }

    pub(in crate::workbench) fn retry_stopped_with_cli(
        &mut self,
        room: &str,
        id: &str,
        expected: &str,
        route: Option<RetryCli>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(!self.bot_runs.contains_key(expected), "原执行仍在运行。");
        let bindings: HashMap<_, _> = self
            .bot_store
            .bots
            .iter()
            .filter_map(|bot| Some((bot.id.clone(), self.assignment_binding(room, bot).ok()?)))
            .collect();
        // Confirm the exact run, validate the original queue fingerprints and
        // stage the retry in one transaction. An error leaves the graph intact.
        let (key, pending) = self.activate_task_round(
            room,
            id,
            |store| {
                store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("会话已不存在")?
                    .confirm_stopped(id, expected)?;
                let bot = store.retry_using_cli(room, id, route)?;
                let binding = bindings
                    .get(&bot)
                    .context("请检查原助手的执行配置")?
                    .clone();
                let thread = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .unwrap();
                ensure!(thread.members.contains(&bot), "助手已不在当前会话中");
                let mut pending = vec![BoundTask {
                    id: id.to_owned(),
                    binding,
                }];
                pending.extend(restore_dependents(thread, id, &bindings)?);
                Ok(pending)
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(&key).unwrap();
        for task in pending {
            if let Some(row) = self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == room)
                .and_then(|r| r.task(&task.id))
            {
                live.peers.insert(row.bot_id.clone(), task.binding.clone());
            }
            live.rebind_pending(task);
        }
        self.finish_manual_retry(&key, window, cx)?;
        self.sync_bot_notices(window, cx);
        Ok(())
    }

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

    pub(super) fn hold_coordinator_error(
        &mut self,
        key: &TurnKey,
        error: anyhow::Error,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.main_turns.get_mut(key) else {
            return;
        };
        live.phase = Phase::Held;
        live.recall_connections();
        let (unknown, mut detail) = crate::bot::local_agent::coordinator_error_notice(&error);
        detail.truncate(detail.floor_char_boundary(4096));
        let record = |store: &mut BotStore| -> Result<()> {
            let turn = store
                .conversations
                .iter_mut()
                .find(|room| room.id == key.room)
                .and_then(|room| room.turn_mut(&key.turn))
                .context("对话轮次已不存在。")?;
            turn.pause_coordinator_decision(unknown, detail.clone());
            turn.detail = detail.clone();
            Ok(())
        };
        if let Err(error) = self.change_bot_store(record, cx) {
            // The preceding pending marker remains on disk even if saving the
            // visible error fails, so restart still requires explicit recovery.
            let _ = record(&mut self.bot_store);
            self.bot_problem = Some(format!("无法保存主助手暂停状态 · {error:#}"));
            cx.notify();
        }
    }

    pub(in crate::workbench) fn coordinator_resume_label(
        &self,
        room: &BotConversation,
        turn: &MainTurn,
    ) -> Option<&'static str> {
        if room.archived {
            return None;
        }
        let key = TurnKey::new(&room.id, &turn.id);
        let stopped = match self.main_turns.get(&key) {
            Some(live) => matches!(live.phase, Phase::Held) && !live.stopping,
            None => turn.status == BotRunStatus::Interrupted,
        };
        if !stopped {
            return None;
        }
        if let Some(checkpoint) = turn.coordinator_checkpoint() {
            return Some(match checkpoint.kind {
                TurnEventKind::CoordinatorPending | TurnEventKind::CoordinatorUnconfirmed => {
                    "核对后继续决策"
                }
                _ => "继续主助手决策",
            });
        }
        if interrupted_before_decision(room, turn) {
            return Some("继续主助手决策");
        }
        None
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
        self.resume_bot_schedule_with_cli(key, None, window, cx)
    }
    pub(in crate::workbench) fn resume_bot_schedule_with_cli(
        &mut self,
        key: &TurnKey,
        route: Option<RetryCli>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let room = self
            .bot_store
            .conversations
            .iter()
            .find(|room| room.id == key.room && !room.archived)
            .context("会话已不存在或已归档。")?;
        let turn = room
            .turns
            .iter()
            .find(|turn| turn.id == key.turn)
            .context("对话轮次已不存在。")?;
        let resume_decision = self.coordinator_resume_label(room, turn).is_some();
        if let Some(route) = &route {
            ensure!(resume_decision, "本轮已恢复，请查看最新进度。");
            let profile = self
                .bot_store
                .project(&room.project_id)
                .map_or_else(|| room.coordinator.profile_id(), |p| p.profile_id.clone());
            route.coordinator(&room.coordinator, &profile)?;
        }
        ensure!(
            self.main_turns.get(key).is_none_or(|live| {
                !live.stopping
                    && !matches!(live.phase, Phase::Planning { .. } | Phase::Backoff { .. })
            }),
            "本轮已有主助手决策在执行。"
        );
        let bindings = self
            .bot_store
            .bots
            .iter()
            .filter_map(|bot| {
                Some((
                    bot.id.clone(),
                    self.assignment_binding(&key.room, bot).ok()?,
                ))
            })
            .collect();
        let (_, pending) = self.activate_round(
            key.clone(),
            |store| {
                let room = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == key.room)
                    .context("会话已不存在。")?;
                if let Some(route) = &route {
                    room.turn_mut(&key.turn)
                        .context("轮次已不存在")?
                        .record_event(format!("本轮切换到 {} 继续主助手决策", route.label()), None);
                }
                restore_queue_with_decision(room, &key.turn, &bindings, resume_decision)
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(key).unwrap();
        if let Some(route) = route {
            live.coordinator_override = Some(route);
        }
        if let Some(room) = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == key.room)
        {
            live.reconcile_withdrawals(room, &key.turn);
        }
        for task in pending {
            live.rebind_pending(task);
        }
        live.phase = Phase::Ready;
        if resume_decision
            && live.pending.is_empty()
            && live.connecting.is_empty()
            && live.active.is_empty()
            && live.retrying.is_empty()
        {
            self.ask_coordinator(key, None, window, cx);
        } else {
            self.settle_bot_round(key, window, cx);
        }
        self.sync_bot_notices(window, cx);
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn restore_queue(
    room: &mut BotConversation,
    turn: &str,
    bindings: &HashMap<String, String>,
) -> Result<Vec<BoundTask>> {
    restore_queue_with_decision(room, turn, bindings, false)
}

fn interrupted_before_decision(room: &BotConversation, turn: &MainTurn) -> bool {
    turn.status == BotRunStatus::Interrupted
        && !turn
            .events
            .iter()
            .any(|event| event.kind == TurnEventKind::Stop)
        && room.tasks.iter().any(|task| {
            task.turn_id == turn.id
                && matches!(task.caller, TaskCaller::Coordinator)
                && matches!(task.status, TaskStatus::Succeeded | TaskStatus::Failed)
        })
        && room.tasks.iter().all(|task| {
            task.turn_id != turn.id
                || matches!(
                    task.status,
                    TaskStatus::Succeeded | TaskStatus::Failed | TaskStatus::Cancelled
                )
        })
}

fn restored_binding(
    room: &BotConversation,
    task: &crate::bot::board::BoardTask,
    bindings: &HashMap<String, String>,
) -> Result<BoundTask> {
    room.check_resumption(task)?;
    let binding = bindings
        .get(&task.bot_id)
        .context("队列中的助手已不可用。")?;
    ensure!(
        room.members.contains(&task.bot_id) && task.queued_binding.as_ref() == Some(binding),
        "#{} 的执行配置已变化，请单独处理。",
        task.seq
    );
    Ok(BoundTask {
        id: task.id.clone(),
        binding: binding.clone(),
    })
}

fn restore_dependents(
    room: &mut BotConversation,
    id: &str,
    bindings: &HashMap<String, String>,
) -> Result<Vec<BoundTask>> {
    let turn = &room.task(id).context("任务已不存在")?.turn_id;
    let mut selected = HashSet::from([id.to_owned()]);
    let mut pending = Vec::new();
    loop {
        let before = selected.len();
        for task in room
            .tasks
            .iter()
            .filter(|t| &t.turn_id == turn && t.restorable())
        {
            if !selected.contains(&task.id)
                && (task.depends_on.iter().any(|dep| selected.contains(dep))
                    || (!task.parallel
                        && task
                            .parent_task_id()
                            .is_some_and(|dep| selected.contains(dep))))
            {
                pending.push(restored_binding(room, task, bindings)?);
                selected.insert(task.id.clone());
            }
        }
        if before == selected.len() {
            break;
        }
    }
    for task in room
        .tasks
        .iter_mut()
        .filter(|t| t.restorable() && selected.contains(&t.id))
    {
        let task = std::sync::Arc::make_mut(task);
        task.status = TaskStatus::Queued;
        task.detail = None;
        task.finished_at = None;
    }
    Ok(pending)
}

fn restore_queue_with_decision(
    room: &mut BotConversation,
    turn: &str,
    bindings: &HashMap<String, String>,
    resume_decision: bool,
) -> Result<Vec<BoundTask>> {
    let mut pending = Vec::new();
    for task in room
        .tasks
        .iter()
        .filter(|t| t.turn_id == turn && t.status == TaskStatus::Interrupted)
    {
        if !task.restorable() {
            room.check_resumption(task)?;
            continue;
        }
        pending.push(restored_binding(room, task, bindings)?);
    }
    let revising = room
        .turns
        .iter()
        .any(|t| t.id == turn && t.revision_pending());
    ensure!(
        !pending.is_empty() || revising || resume_decision,
        "没有可以恢复的排队任务。"
    );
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

#[cfg(test)]
mod coordinator_recovery_tests {
    use super::*;
    use serde_json::json;

    fn room_with_tasks(tasks: serde_json::Value) -> Result<BotConversation> {
        Ok(serde_json::from_value(json!({
            "id": "room",
            "title": "recover",
            "members": ["bot"],
            "turns": [{
                "id": "round",
                "prompt": "Review the existing result.",
                "status": "interrupted",
                "started_at": 1
            }],
            "tasks": tasks
        }))?)
    }

    #[test]
    fn retry_restores_only_verified_downstream_work_and_keeps_dependency_order() -> Result<()> {
        let mut room = room_with_tasks(json!([
            {"id":"root", "turn_id":"round", "bot_id":"bot", "bot_name":"bot", "caller":{"kind":"coordinator"},
                "status":"queued", "request":"Write", "created_at":1},
            {"id":"publish", "turn_id":"round", "bot_id":"bot", "bot_name":"bot", "caller":{"kind":"coordinator"},
                "status":"interrupted", "request":"Publish", "created_at":2, "queued_binding":"current","depends_on":["review"]},
            {"id":"review", "turn_id":"round", "bot_id":"bot", "bot_name":"bot", "caller":{"kind":"coordinator"},
                "status":"interrupted", "request":"Review", "created_at":3,"queued_binding":"current","depends_on":["root"]},
            {"id":"other", "turn_id":"round", "bot_id":"bot", "bot_name":"bot", "caller":{"kind":"coordinator"},
                "status":"interrupted", "request":"Other", "created_at":4,"queued_binding":"current"}
        ]))?;
        let mut bindings = HashMap::from([("bot".into(), "changed".into())]);
        assert!(restore_dependents(&mut room, "root", &bindings).is_err());
        assert!(room.task("review").unwrap().restorable());
        bindings.insert("bot".into(), "current".into());
        let pending = restore_dependents(&mut room, "root", &bindings)?;
        assert_eq!(
            pending.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["review", "publish"]
        );
        assert!(room.task("other").unwrap().restorable());
        assert!(!room.ready_to_start(room.task("review").unwrap()));
        std::sync::Arc::make_mut(&mut room.tasks[0]).status = TaskStatus::Succeeded;
        assert!(room.ready_to_start(room.task("review").unwrap()));
        assert!(!room.ready_to_start(room.task("publish").unwrap()));
        Ok(())
    }

    #[test]
    fn decision_recovery_keeps_existing_results_and_restores_only_admitted_queue() -> Result<()> {
        let mut room = room_with_tasks(json!([
            {"id":"finished", "turn_id":"round", "bot_id":"bot", "bot_name":"bot",
            "caller":{"kind":"coordinator"}, "status":"succeeded", "request":"Ready", "created_at":1,
            "run_id":"done"},
            {"id":"waiting", "turn_id":"round", "bot_id":"bot", "bot_name":"bot",
            "caller":{"kind":"coordinator"}, "status":"interrupted", "request":"Next", "created_at":1,
            "queued_binding":"current"}
        ]))?;
        room.turn_mut("round")
            .unwrap()
            .pause_coordinator_decision(false, "refused".into());
        assert!(restore_queue_with_decision(&mut room, "round", &HashMap::new(), true).is_err());
        let pending = restore_queue_with_decision(
            &mut room,
            "round",
            &HashMap::from([("bot".into(), "current".into())]),
            true,
        )?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "waiting");
        assert_eq!(room.task("finished").unwrap().status, TaskStatus::Succeeded);
        assert_eq!(
            room.task("finished").unwrap().run_id.as_deref(),
            Some("done")
        );
        assert_eq!(room.task("waiting").unwrap().status, TaskStatus::Queued);
        assert!(room.turns[0].coordinator_checkpoint().is_some());
        Ok(())
    }

    #[test]
    fn decision_recovery_does_not_replay_a_worker_with_unknown_outcome() -> Result<()> {
        let mut room = room_with_tasks(json!([
            {"id":"running", "turn_id":"round", "bot_id":"bot", "bot_name":"bot",
            "caller":{"kind":"coordinator"}, "status":"interrupted", "request":"Write", "created_at":1,
            "run_id":"maybe-running"}
        ]))?;
        room.turn_mut("round").unwrap().begin_coordinator_decision();
        assert!(restore_queue_with_decision(&mut room, "round", &HashMap::new(), true).is_err());
        assert_eq!(
            room.task("running").unwrap().status,
            TaskStatus::Interrupted
        );
        Ok(())
    }

    #[test]
    fn decision_without_worker_queue_can_be_restored() -> Result<()> {
        let mut room = room_with_tasks(json!([]))?;
        room.turn_mut("round").unwrap().begin_coordinator_decision();
        assert!(restore_queue_with_decision(&mut room, "round", &HashMap::new(), true)?.is_empty());
        assert!(room.turns[0].coordinator_checkpoint().is_some());
        Ok(())
    }
}
