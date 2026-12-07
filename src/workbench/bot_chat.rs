use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use gpui_kit::{Context, Window};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{Event, Workbench};
use crate::bot::{
    BotDefinition, BotRunStatus, LOCAL_PROFILE,
    board::{TaskCaller, TaskStatus, WorkerAction, WorkerActionEffect},
    conversation::{MainTurn, parse_message},
    local_agent::{CoordinatorBot, CoordinatorDecision, LocalEngine, coordinate},
};

const MAX_ASSIGNMENTS: usize = 8;

pub(super) struct Assignment {
    pub(super) bot_id: String,
    pub(super) task: String,
    pub(super) model: Option<String>,
}

pub(super) enum ChatEvent {
    Decision {
        room: String,
        turn: String,
        result: Result<(LocalEngine, CoordinatorDecision)>,
    },
    ConnectionTimeout {
        room: String,
        turn: String,
        ticket: u64,
    },
}

pub(super) struct LiveTurn {
    id: String,
    text: String,
    model: Option<String>,
    mentions: Vec<String>,
    assignments: usize,
    peers: HashMap<String, String>,
    pending: VecDeque<BoundTask>,
    phase: Phase,
}

#[derive(Clone)]
struct BoundTask {
    id: String,
    binding: String,
}

enum Phase {
    Ready,
    Planning {
        _cancel: oneshot::Sender<()>,
        bindings: HashMap<String, String>,
    },
    Waiting {
        task: BoundTask,
        profile: String,
        ticket: u64,
    },
    Working {
        run: String,
        stopping: bool,
    },
}

impl Workbench {
    pub(super) fn submit_main_turn(
        &mut self,
        room: &str,
        prompt: &str,
        model: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(
            !self.main_turns.contains_key(room),
            "当前消息仍在处理，可先停止本轮。"
        );
        let addressed = parse_message(prompt, model, &self.bot_store.bots)?;
        let turn = MainTurn {
            id: Uuid::new_v4().to_string(),
            prompt: prompt.trim().to_owned(),
            model: addressed.model.clone(),
            status: BotRunStatus::Running,
            detail: "正在分析任务…".into(),
            reply: String::new(),
            started_at: crate::config::sync_time(),
        };
        let id = turn.id.clone();
        self.change_bot_store(
            |store| {
                let thread = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("找不到该会话。")?;
                if thread.turns.is_empty() && thread.runs.is_empty() && thread.title == "新会话"
                {
                    thread.title = addressed
                        .text
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(36)
                        .collect();
                }
                thread.turns.push(turn.into());
                Ok(())
            },
            cx,
        )?;
        let direct = if let [only] = addressed.assistants.as_slice() {
            Some(Assignment {
                bot_id: only.clone(),
                task: addressed.text.clone(),
                model: addressed.model.clone(),
            })
        } else {
            None
        };
        let peers = self
            .bot_store
            .bots
            .iter()
            .filter_map(|bot| Some((bot.id.clone(), self.assistant_binding(bot).ok()?)))
            .collect();
        self.main_turns.insert(
            room.to_owned(),
            LiveTurn {
                id,
                text: addressed.text,
                model: addressed.model,
                mentions: addressed.assistants,
                assignments: 0,
                peers,
                pending: VecDeque::new(),
                phase: Phase::Ready,
            },
        );
        if let Some(assignment) = direct {
            if let Err(error) = self.queue_assignment(room, assignment, None, window, cx) {
                self.finish_main_turn(
                    room,
                    BotRunStatus::Failed,
                    format!("{error:#}"),
                    String::new(),
                    cx,
                );
            }
        } else {
            self.ask_coordinator(room, cx);
        }
        Ok(())
    }

    fn ask_coordinator(&mut self, room: &str, cx: &mut Context<Self>) {
        let Some(live) = self.main_turns.get(room) else {
            return;
        };
        let Some(thread) = self.bot_store.conversations.iter().find(|r| r.id == room) else {
            return;
        };
        let mut bindings = HashMap::new();
        let bots: Vec<_> = self
            .bot_store
            .bots
            .iter()
            .filter(|b| {
                if live.mentions.is_empty() {
                    !b.description.is_empty()
                } else {
                    live.mentions.contains(&b.id)
                }
            })
            .filter_map(|b| {
                let host = if b.profile_id == LOCAL_PROFILE {
                    "本机".to_owned()
                } else if let Some(d) = crate::bot::wsl::distribution(&b.profile_id) {
                    format!("WSL · {d}")
                } else {
                    let profile = self.bot_profile(&b.profile_id)?;
                    format!("{} ({})", profile.name, super::ui::target(profile))
                };
                bindings.insert(b.id.clone(), self.assistant_binding(b).ok()?);
                Some(CoordinatorBot {
                    id: b.id.clone(),
                    name: b.name.clone(),
                    profile: format!(
                        "{}\nHost: {}\nWorking directory: {}\nCLI: {}\nDefault model: {}",
                        b.description,
                        host,
                        b.working_dir,
                        b.cli.label(),
                        b.default_model
                    ),
                })
            })
            .collect();
        let context = thread.coordinator_context(&live.id);
        let request = live.text.clone();
        let choice = thread.coordinator.clone();
        let allow = live.assignments < MAX_ASSIGNMENTS && !bots.is_empty();
        let (cancel, cancelled) = oneshot::channel();
        let turn = live.id.clone();
        self.main_turns.get_mut(room).unwrap().phase = Phase::Planning {
            _cancel: cancel,
            bindings,
        };
        self.set_chat_progress(room, "本地主助手正在分析…".into(), cx);
        let room = room.to_owned();
        let events = self.events.clone();
        self.runtime.spawn(async move {
            let result = coordinate(&choice, &request, &bots, &context, allow, cancelled).await;
            let _ = events
                .send(Event::MainChat(ChatEvent::Decision { room, turn, result }))
                .await;
        });
    }

    pub(super) fn apply_chat_event(
        &mut self,
        event: ChatEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ChatEvent::Decision { room, turn, result } => {
                let Some(live) = self.main_turns.get_mut(&room)
                    .filter(|live| live.id == turn && matches!(live.phase, Phase::Planning { .. })) else { return };
                let Phase::Planning { bindings, .. } = std::mem::replace(&mut live.phase, Phase::Ready) else { return };
                match result {
                    Ok((cli, CoordinatorDecision::Reply { text })) => {
                        let detail = format!("{} · 已完成", cli.label());
                        self.finish_main_turn(&room, BotRunStatus::Succeeded, detail, text, cx);
                    }
                    Ok((_, CoordinatorDecision::Assign { bot_id, task, model })) => {
                        let binding = bindings.get(&bot_id).map(String::as_str);
                        let assignment = Assignment { bot_id, task, model: live.model.clone().or(model) };
                        if let Err(error) = self.queue_assignment(&room, assignment, binding, window, cx) {
                            self.finish_main_turn(&room, BotRunStatus::Failed, format!("{error:#}"), String::new(), cx);
                        }
                    }
                    Err(error) => self.finish_main_turn(&room, BotRunStatus::Failed, format!("本地主助手：{error:#}"), String::new(), cx),
                }
            }
            ChatEvent::ConnectionTimeout { room, turn, ticket } => {
                if self.main_turns.get(&room).is_some_and(|live| live.id == turn && matches!(live.phase, Phase::Waiting { ticket: current, .. } if current == ticket)) {
                    self.finish_main_turn(&room, BotRunStatus::Failed, "等待 SSH 连接超时，请连接助手所在主机后重试。".into(), String::new(), cx);
                }
            }
        }
    }

    fn assistant_binding(&self, bot: &BotDefinition) -> Result<String> {
        let profile = if crate::bot::on_device(&bot.profile_id) {
            None
        } else {
            let mut profile = self
                .bot_profile(&bot.profile_id)
                .context("助手的 SSH 配置已不存在。")?
                .clone();
            self.settings.resolve_jump_references(&mut profile);
            Some(profile)
        };
        Ok(format!(
            "{}:{}",
            bot.binding_scope(profile.as_ref())?,
            bot.default_model
        ))
    }

    fn queue_assignment(
        &mut self,
        room: &str,
        assignment: Assignment,
        expected: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let live = self.main_turns.get(room).context("主对话已结束。")?;
        ensure!(live.assignments < MAX_ASSIGNMENTS, "已达到本轮派工上限。");
        ensure!(
            live.mentions.is_empty() || live.mentions.contains(&assignment.bot_id),
            "本轮仅能分配给点名的助手。"
        );
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == assignment.bot_id)
            .context("接收任务的助手已删除。")?;
        let binding = self.assistant_binding(bot)?;
        ensure!(
            expected.is_none_or(|planned| planned == binding),
            "派工期间助手的执行配置已更改，请重新发送。"
        );
        let turn = live.id.clone();
        let caller = if expected.is_some() {
            TaskCaller::Coordinator
        } else {
            TaskCaller::User
        };
        let id = self.change_bot_store(
            |store| {
                store.enqueue_task(
                    room,
                    &turn,
                    &assignment.bot_id,
                    &assignment.task,
                    assignment.model.as_deref(),
                    caller,
                )
            },
            cx,
        )?;
        self.dispatch_board_task(room, BoundTask { id, binding }, window, cx)
    }

    fn dispatch_board_task(
        &mut self,
        room: &str,
        task: BoundTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let row = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .and_then(|r| r.task(&task.id))
            .context("任务已不存在。")?;
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == row.bot_id)
            .context("任务指定的助手已删除。")?;
        let name = bot.name.clone();
        let profile = bot.profile_id.clone();
        let turn = row.turn_id.clone();
        let ticket = self.new_id();
        self.main_turns.get_mut(room).unwrap().phase = Phase::Waiting {
            task,
            profile: profile.clone(),
            ticket,
        };
        if crate::bot::on_device(&profile) || self.bot_online(&profile) {
            self.start_waiting_assignment(room, cx)?;
        } else {
            self.set_chat_progress(room, format!("正在连接 @{name} 的 SSH 主机…"), cx);
            let events = self.events.clone();
            let room = room.to_owned();
            self.runtime.spawn(async move {
                tokio::time::sleep(Duration::from_secs(90)).await;
                let _ = events
                    .send(Event::MainChat(ChatEvent::ConnectionTimeout {
                        room,
                        turn,
                        ticket,
                    }))
                    .await;
            });
            if !self.bot_connecting(&profile) {
                self.connect_bot_host(&profile, window, cx);
            }
        }
        Ok(())
    }

    fn start_waiting_assignment(&mut self, room: &str, cx: &mut Context<Self>) -> Result<()> {
        let live = self.main_turns.get(room).context("主对话已结束。")?;
        let Phase::Waiting { task, profile, .. } = &live.phase else {
            return Ok(());
        };
        let row = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .and_then(|r| r.task(&task.id))
            .context("任务已不存在。")?;
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == row.bot_id && &b.profile_id == profile)
            .context("等待连接期间助手的 SSH 绑定已变化，请重新派工。")?;
        let detail = format!("@{} 正在执行任务…", bot.name);
        ensure!(
            self.assistant_binding(bot)? == task.binding,
            "连接期间助手的执行配置已更改，请重新发送。"
        );
        let task_id = task.id.clone();
        let run = self.start_addressed_task(room, &task_id, cx)?;
        let live = self.main_turns.get_mut(room).unwrap();
        live.assignments += 1;
        live.phase = Phase::Working {
            run,
            stopping: false,
        };
        self.set_chat_progress(room, detail, cx);
        Ok(())
    }

    pub(super) fn resume_chat_assignments(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<_> = self
            .main_turns
            .iter()
            .filter_map(|(room, live)| {
                if let Phase::Waiting { profile, .. } = &live.phase
                    && self.bot_online(profile)
                {
                    Some(room.clone())
                } else {
                    None
                }
            })
            .collect();
        for room in ready {
            if let Err(error) = self.start_waiting_assignment(&room, cx) {
                self.finish_main_turn(
                    &room,
                    BotRunStatus::Failed,
                    format!("{error:#}"),
                    String::new(),
                    cx,
                );
            }
        }
    }

    pub(super) fn fail_waiting_chat(
        &mut self,
        profile_id: &str,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let rooms: Vec<_> = self
            .main_turns
            .iter()
            .filter_map(|(room, live)| {
                matches!(&live.phase, Phase::Waiting { profile, .. } if profile == profile_id)
                    .then_some(room.clone())
            })
            .collect();
        for room in rooms {
            self.finish_main_turn(
                &room,
                BotRunStatus::Failed,
                reason.to_owned(),
                String::new(),
                cx,
            );
        }
    }

    pub(super) fn apply_worker_controls(
        &mut self,
        room: &str,
        run_id: &str,
        actions: Vec<WorkerAction>,
        cx: &mut Context<Self>,
    ) {
        if actions.is_empty() {
            return;
        }
        let Some(live) = self.main_turns.get(room) else {
            return;
        };
        if !matches!(&live.phase, Phase::Working { run, stopping: false } if run == run_id) {
            return;
        }
        // Stage a complete batch before publishing child jobs. History payloads
        // are shared; only touched task/run records are copied.
        let mut next = self.bot_store.clone();
        let mut children = VecDeque::new();
        let mut changed = false;
        for action in &actions {
            let effect = next
                .apply_worker_action(room, run_id, action)
                .and_then(|effect| {
                    match effect {
                        WorkerActionEffect::Ignored => return Ok(false),
                        WorkerActionEffect::Updated => {}
                        WorkerActionEffect::Delegated(id) | WorkerActionEffect::Refresh(id) => {
                            let row = next
                                .conversations
                                .iter()
                                .find(|r| r.id == room)
                                .and_then(|r| r.task(&id))
                                .context("子任务未登记")?;
                            let binding = live.peers.get(&row.bot_id);
                            if let Some(stamp) = binding {
                                children.push_back(BoundTask {
                                    id,
                                    binding: stamp.clone(),
                                });
                            } else {
                                next.finish_task(
                                    room,
                                    &id,
                                    TaskStatus::Failed,
                                    Some("助手不在本轮可用名单内。".into()),
                                );
                                anyhow::bail!("助手不在本轮可用名单内。");
                            }
                        }
                    }
                    Ok(true)
                });
            match effect {
                Ok(dirty) => changed |= dirty,
                Err(error) => {
                    if let Some(run) = next.run_mut(room, run_id) {
                        let notice = format!("任务板：{error:#}");
                        if !run.diagnostics.ends_with(&notice) {
                            run.diagnostics.push('\n');
                            run.diagnostics.push_str(&notice);
                            let start = run.diagnostics.ceil_char_boundary(
                                run.diagnostics.len().saturating_sub(16 * 1024),
                            );
                            run.diagnostics.drain(..start);
                        }
                    }
                    changed = true;
                }
            }
        }
        if !changed {
            return;
        }
        match next.save() {
            Ok(()) => {
                self.bot_store = next;
                if let Some(live) = self.main_turns.get_mut(room) {
                    live.pending.extend(children);
                }
            }
            Err(error) => self.bot_problem = Some(format!("保存任务板失败：{error:#}")),
        }
        cx.notify();
    }

    pub(super) fn worker_finished(
        &mut self,
        room: &str,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.main_turns.get_mut(room) else {
            return;
        };
        let Phase::Working { run, stopping } = &live.phase else {
            return;
        };
        if run != id {
            return;
        }
        let cancelled = *stopping;
        live.phase = Phase::Ready;
        let Some(run) = self.bot_store.run_mut(room, id) else {
            return;
        };
        if cancelled || run.status != BotRunStatus::Succeeded {
            let status = if cancelled && run.status == BotRunStatus::Succeeded {
                BotRunStatus::Cancelled
            } else {
                run.status
            };
            let reason = run
                .detail
                .clone()
                .unwrap_or_else(|| format!("@{} · {}", run.bot_name, status.label()));
            self.finish_main_turn(room, status, reason, String::new(), cx);
        } else if let Some(next) = live.pending.pop_front() {
            if let Err(error) = self.dispatch_board_task(room, next, window, cx) {
                self.finish_main_turn(
                    room,
                    BotRunStatus::Failed,
                    format!("{error:#}"),
                    String::new(),
                    cx,
                );
            }
        } else if live.mentions.len() == 1 {
            let detail = format!("@{} · 已完成", run.bot_name);
            self.finish_main_turn(room, BotRunStatus::Succeeded, detail, String::new(), cx);
        } else {
            self.ask_coordinator(room, cx);
        }
    }

    pub(super) fn cancel_main_turn(&mut self, room: &str, cx: &mut Context<Self>) {
        let Some(live) = self.main_turns.get_mut(room) else {
            return;
        };
        if let Phase::Working { run, stopping } = &mut live.phase {
            *stopping = true;
            let run = run.clone();
            self.cancel_bot_task(&run, cx);
            self.set_chat_progress(room, "正在停止远端助手…".into(), cx);
        } else {
            self.finish_main_turn(
                room,
                BotRunStatus::Cancelled,
                "已停止本轮对话".into(),
                String::new(),
                cx,
            );
        }
    }

    fn set_chat_progress(&mut self, room: &str, detail: String, cx: &mut Context<Self>) {
        if let Some(live) = self.main_turns.get(room)
            && let Some(turn) = self
                .bot_store
                .conversations
                .iter_mut()
                .find(|r| r.id == room)
                .and_then(|r| r.turn_mut(&live.id))
        {
            turn.detail = detail;
        }
        cx.notify();
    }

    fn finish_main_turn(
        &mut self,
        room: &str,
        status: BotRunStatus,
        detail: String,
        reply: String,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.main_turns.remove(room) else {
            return;
        };
        if status != BotRunStatus::Succeeded {
            if let Phase::Waiting { task, .. } = &live.phase {
                self.bot_store
                    .finish_task(room, &task.id, status.into(), Some(detail.clone()));
            }
            self.bot_store
                .cancel_queued_tasks(room, &live.id, TaskStatus::Cancelled);
        }
        if let Some(turn) = self
            .bot_store
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .and_then(|r| r.turn_mut(&live.id))
        {
            turn.status = status;
            turn.detail = detail;
            turn.reply = reply;
            if let Err(error) = self.bot_store.save() {
                self.bot_unsaved = true;
                self.bot_problem = Some(format!("无法保存主对话：{error:#}"));
            }
        }
        cx.notify();
    }
}
