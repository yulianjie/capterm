use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use gpui_kit::{Context, Window};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

use super::{Event, Workbench, bot_discovery::Target};
use crate::bot::{
    BotDefinition, BotRunStatus, BotStore, DEFAULT_PROJECT_ID, LOCAL_PROFILE,
    board::{MAX_TASKS_PER_TURN, TaskCaller, TaskStatus, WorkerAction, WorkerActionEffect},
    conversation::{MainTurn, TurnEvent, TurnEventKind, parse_message},
    local_agent::{
        CoordinatorBot, CoordinatorDecision, LocalEngine, PlannedAssignment, coordinate,
    },
};

const MAX_IN_FLIGHT_ASSIGNMENTS: usize = 16;

fn coordinator_turn_model<'a>(
    prompt: &str,
    model: Option<&'a str>,
    direct: bool,
    bots: &[BotDefinition],
) -> Option<&'a str> {
    if direct {
        return None;
    }
    let addressed = parse_message(prompt, None, bots).ok()?;
    (!addressed.everyone && addressed.assistants.is_empty())
        .then_some(model)
        .flatten()
}

struct Assignment {
    bot_id: String,
    task: String,
    model: Option<String>,
    text: Option<String>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct TurnKey {
    pub(super) room: String,
    pub(super) turn: String,
}

impl TurnKey {
    pub(super) fn new(room: &str, turn: &str) -> Self {
        Self {
            room: room.to_owned(),
            turn: turn.to_owned(),
        }
    }
}

pub(super) enum ChatEvent {
    CoordinatorConnected {
        key: TurnKey,
        attempt: u64,
    },
    CoordinatorReply {
        key: TurnKey,
        attempt: u64,
        text: String,
    },
    Decision {
        key: TurnKey,
        attempt: u64,
        result: Result<(LocalEngine, CoordinatorDecision)>,
    },
    ConnectionTimeout {
        key: TurnKey,
        ticket: u64,
    },
}

pub(super) struct LiveTurn {
    text: String,
    model: Option<String>,
    mentions: Vec<String>,
    broadcast: bool,
    peers: HashMap<String, String>,
    pending: VecDeque<BoundTask>,
    connecting: HashMap<u64, WaitingAssignment>,
    active: HashSet<String>,
    stopping: bool,
    phase: Phase,
}

impl LiveTurn {
    fn is_planning(&self, attempt: u64) -> bool {
        !self.stopping
            && matches!(self.phase, Phase::Planning { attempt: active, .. } if active == attempt)
    }
}

#[derive(Clone)]
struct BoundTask {
    id: String,
    binding: String,
}

struct WaitingAssignment {
    task: BoundTask,
    profile: String,
}

enum Phase {
    Ready,
    Planning {
        attempt: u64,
        _cancel: oneshot::Sender<()>,
        bindings: HashMap<String, String>,
        reply: String,
    },
}

impl Workbench {
    pub(super) fn has_live_bot_round(&self, room: &str) -> bool {
        self.main_turns.keys().any(|key| key.room == room)
    }

    pub(super) fn can_stop_bot_round(&self, key: &TurnKey) -> bool {
        self.main_turns.get(key).is_some_and(|live| !live.stopping)
    }

    pub(super) fn coordinator_reply_preview(&self, room: &str, turn: &str) -> Option<&str> {
        if !self.settings.bot_stream_replies {
            return None;
        }
        let live = self.main_turns.get(&TurnKey::new(room, turn))?;
        match &live.phase {
            Phase::Planning { reply, .. } if !reply.trim().is_empty() => Some(reply),
            _ => None,
        }
    }

    pub(super) fn submit_main_turn(
        &mut self,
        room: &str,
        prompt: &str,
        model: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let mut addressed = parse_message(prompt, model, &self.bot_store.bots)?;
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .context("找不到该会话。")?;
        ensure!(!thread.archived, "请先恢复已归档的会话。");
        if let Some(bot) = &thread.direct_bot_id {
            ensure!(
                addressed.assistants.is_empty() || addressed.assistants == [bot.clone()],
                "私聊只能发送给当前助手。"
            );
            addressed.assistants = vec![bot.clone()];
        }
        if addressed.everyone {
            ensure!(!thread.members.is_empty(), "请先邀请助手加入会话。");
            for bot in &thread.members {
                if !addressed.assistants.contains(bot) {
                    addressed.assistants.push(bot.clone());
                }
            }
        }
        ensure!(
            addressed.assistants.len() <= MAX_TASKS_PER_TURN,
            "每轮最多向 {MAX_TASKS_PER_TURN} 位助手派工，请用 @ 指定本轮需要的助手。"
        );
        let mut turn = MainTurn {
            id: Uuid::new_v4().to_string(),
            prompt: prompt.trim().to_owned(),
            model: addressed.model.clone(),
            status: BotRunStatus::Running,
            detail: "正在分析任务…".into(),
            reply: String::new(),
            events: Vec::new(),
            finished_at: None,
            started_at: crate::config::sync_time(),
        };
        let key = TurnKey::new(room, &turn.id);
        let owned_here = self.has_live_bot_round(room);
        self.change_bot_store(
            |store| {
                let thread = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("找不到该会话。")?;
                ensure!(!thread.archived, "请先恢复已归档的会话。");
                // The persisted execution lease belongs to one window per conversation.
                ensure!(
                    owned_here || !BotStore::room_is_running(thread),
                    "该会话正在另一窗口运行。"
                );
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
                for bot in &addressed.assistants {
                    if !thread.members.contains(bot) {
                        thread.members.push(bot.clone());
                        if let Some(member) = store.bots.iter().find(|b| &b.id == bot) {
                            turn.record_event(
                                format!("{}加入了会话（由 @ 邀请）", member.name),
                                None,
                            );
                        }
                    }
                }
                thread.turns.push(turn.into());
                Ok(())
            },
            cx,
        )?;
        let peers = self
            .bot_store
            .bots
            .iter()
            .filter(|bot| {
                self.bot_store
                    .conversations
                    .iter()
                    .find(|r| r.id == room)
                    .is_some_and(|r| r.members.contains(&bot.id))
            })
            .filter_map(|bot| Some((bot.id.clone(), self.assistant_binding(bot).ok()?)))
            .collect();
        self.main_turns.insert(
            key.clone(),
            LiveTurn {
                text: addressed.text,
                model: addressed.model,
                broadcast: addressed.assistants.len() > 1 || addressed.everyone,
                mentions: addressed.assistants,
                peers,
                pending: VecDeque::new(),
                connecting: HashMap::new(),
                active: HashSet::new(),
                stopping: false,
                phase: Phase::Ready,
            },
        );
        if !self.main_turns[&key].mentions.is_empty() {
            if let Err(error) = self.queue_user_assignments(&key, cx) {
                self.finish_main_turn(
                    &key,
                    BotRunStatus::Failed,
                    format!("{error:#}"),
                    String::new(),
                    cx,
                );
            } else {
                self.settle_bot_round(&key, window, cx);
            }
        } else {
            self.ask_coordinator(&key, window, cx);
        }
        Ok(())
    }

    fn ask_coordinator(&mut self, key: &TurnKey, window: &mut Window, cx: &mut Context<Self>) {
        let room = key.room.as_str();
        let Some(live) = self.main_turns.get(key) else {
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
            .filter(|b| thread.members.contains(&b.id))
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
        let context = thread.coordinator_context(Some(&key.turn));
        let request = live.text.clone();
        let choice = thread.coordinator.clone();
        let instructions = thread.instructions.clone();
        let (profile, working_dir) = if thread.project_id == DEFAULT_PROJECT_ID {
            (choice.profile_id(), thread.working_dir.clone())
        } else if let Some(project) = self.bot_store.project(&thread.project_id) {
            (project.profile_id.clone(), project.working_dir.clone())
        } else {
            self.finish_main_turn(
                key,
                BotRunStatus::Failed,
                "会话所属项目已不存在。".into(),
                String::new(),
                cx,
            );
            return;
        };
        let model = thread
            .turns
            .iter()
            .find(|turn| turn.id == key.turn)
            .and_then(|turn| {
                coordinator_turn_model(
                    &turn.prompt,
                    turn.model.as_deref(),
                    thread.direct_bot_id.is_some(),
                    &self.bot_store.bots,
                )
                .map(str::to_owned)
            });
        let remaining_task_slots = thread.remaining_task_slots(&key.turn);
        let (cancel, cancelled) = oneshot::channel();
        let attempt = self.new_id();
        let ssh = !crate::bot::on_device(&profile);
        let waiting = ssh && !self.bot_online(&profile);
        self.main_turns.get_mut(key).unwrap().phase = Phase::Planning {
            attempt,
            _cancel: cancel,
            bindings,
            reply: String::new(),
        };
        self.set_chat_progress(
            key,
            if waiting {
                "正在连接项目的 SSH 主机…"
            } else {
                "主助手正在分析…"
            }
            .into(),
            cx,
        );
        let target = ssh.then(|| self.target_for_lookup(&profile, window, cx));
        let key = key.clone();
        let events = self.events.clone();
        self.runtime.spawn(async move {
            let (preview, mut previews) = watch::channel(String::new());
            let reply = async {
                let mut cancelled = cancelled;
                let connection = if let Some(target) = target {
                    let target = tokio::select! {
                        biased;
                        _ = &mut cancelled => return Err(anyhow::anyhow!("已停止本轮对话")),
                        result = tokio::time::timeout(Duration::from_secs(90), target) => {
                            result.context("等待项目的 SSH 连接超时")?
                                .context("SSH 连接已关闭")?
                                .map_err(anyhow::Error::msg)?
                        }
                    };
                    let Target::Ssh(connection) = target else {
                        anyhow::bail!("找不到项目的 SSH 连接");
                    };
                    if waiting {
                        let _ = events
                            .send(Event::MainChat(ChatEvent::CoordinatorConnected {
                                key: key.clone(),
                                attempt,
                            }))
                            .await;
                    }
                    Some(connection)
                } else {
                    None
                };
                coordinate(
                    &choice,
                    connection.as_deref(),
                    &request,
                    &instructions,
                    &working_dir,
                    model.as_deref(),
                    &bots,
                    &context,
                    remaining_task_slots,
                    move |text| {
                        preview.send_replace(text);
                    },
                    cancelled,
                )
                .await
            };
            let relay = async {
                while previews.changed().await.is_ok() {
                    let text = previews.borrow_and_update().clone();
                    if events
                        .send(Event::MainChat(ChatEvent::CoordinatorReply {
                            key: key.clone(),
                            attempt,
                            text,
                        }))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            let (result, ()) = tokio::join!(reply, relay);
            let _ = events
                .send(Event::MainChat(ChatEvent::Decision {
                    key,
                    attempt,
                    result,
                }))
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
            ChatEvent::CoordinatorConnected { key, attempt } => {
                if self
                    .main_turns
                    .get(&key)
                    .is_some_and(|live| live.is_planning(attempt))
                {
                    self.set_chat_progress(&key, "SSH 主助手正在分析…".into(), cx);
                }
            }
            ChatEvent::CoordinatorReply { key, attempt, text } => {
                if let Some(live) = self.main_turns.get_mut(&key)
                    && live.is_planning(attempt)
                    && let Phase::Planning { reply, .. } = &mut live.phase
                {
                    *reply = text;
                    if self.bot_mode && self.settings.bot_stream_replies {
                        cx.notify();
                    }
                }
                return;
            }
            ChatEvent::Decision {
                key,
                attempt,
                result,
            } => {
                let Some(live) = self
                    .main_turns
                    .get_mut(&key)
                    .filter(|live| live.is_planning(attempt))
                else {
                    return;
                };
                let Phase::Planning { bindings, .. } =
                    std::mem::replace(&mut live.phase, Phase::Ready)
                else {
                    return;
                };
                match result {
                    Ok((cli, CoordinatorDecision::Reply { text })) => {
                        let detail = format!("{} · 已完成", cli.label());
                        self.finish_main_turn(&key, BotRunStatus::Succeeded, detail, text, cx);
                    }
                    Ok((
                        _,
                        CoordinatorDecision::Assign {
                            bot_id,
                            task,
                            model,
                            text,
                        },
                    )) => {
                        let binding = bindings.get(&bot_id);
                        let assignment = Assignment {
                            bot_id,
                            task,
                            model,
                            text,
                        };
                        if let Err(error) = binding
                            .context("字段「assign.bot_id」指定的助手缺少可用的执行配置")
                            .and_then(|binding| {
                                self.queue_assignment(&key, assignment, binding, cx)
                            })
                        {
                            self.finish_main_turn(
                                &key,
                                BotRunStatus::Failed,
                                format!("{error:#}"),
                                String::new(),
                                cx,
                            );
                        } else {
                            self.settle_bot_round(&key, window, cx);
                        }
                    }
                    Ok((_, CoordinatorDecision::Plan { assignments, text })) => {
                        if let Err(error) = self.queue_plan(&key, assignments, text, &bindings, cx)
                        {
                            self.finish_main_turn(
                                &key,
                                BotRunStatus::Failed,
                                format!("{error:#}"),
                                String::new(),
                                cx,
                            );
                        } else {
                            self.settle_bot_round(&key, window, cx);
                        }
                    }
                    Err(error) => self.finish_main_turn(
                        &key,
                        BotRunStatus::Failed,
                        format!("主助手：{error:#}"),
                        String::new(),
                        cx,
                    ),
                }
            }
            ChatEvent::ConnectionTimeout { key, ticket } => {
                if let Some(live) = self.main_turns.get_mut(&key)
                    && !live.stopping
                    && let Some(waiting) = live.connecting.remove(&ticket)
                {
                    self.record_dispatch_problem(
                        &key,
                        &waiting.task.id,
                        Some(&waiting.profile),
                        "等待 SSH 连接超时，请连接助手所在主机后重试。",
                        cx,
                    );
                    self.settle_bot_round(&key, window, cx);
                }
            }
        }
        self.sync_bot_notices(window, cx);
    }

    fn queue_user_assignments(&mut self, key: &TurnKey, cx: &mut Context<Self>) -> Result<()> {
        let room = key.room.as_str();
        let live = self.main_turns.get(key).context("主对话已结束。")?;
        let turn = key.turn.clone();
        let text = live.text.clone();
        let model = live.model.clone();
        let bots = live.mentions.clone();
        let bindings = live.peers.clone();
        ensure!(!bots.is_empty(), "指定的助手数量无效。");
        for id in &bots {
            ensure!(bindings.contains_key(id), "助手的执行配置不可用。");
        }
        let ids = self.change_bot_store(
            |store| {
                bots.iter()
                    .map(|id| {
                        store.enqueue_task(
                            room,
                            &turn,
                            id,
                            &text,
                            model.as_deref(),
                            TaskCaller::User,
                        )
                    })
                    .collect::<Result<Vec<_>>>()
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(key).unwrap();
        for (bot, id) in bots.iter().zip(ids) {
            live.pending.push_back(BoundTask {
                id,
                binding: bindings[bot].clone(),
            });
        }
        Ok(())
    }

    fn queue_plan(
        &mut self,
        key: &TurnKey,
        assignments: Vec<PlannedAssignment>,
        text: Option<String>,
        bindings: &HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let room = key.room.as_str();
        let live = self.main_turns.get(key).context("主对话已结束。")?;
        ensure!(!assignments.is_empty(), "派工计划不能为空。");
        for assignment in &assignments {
            ensure!(
                live.mentions.is_empty() || live.mentions.contains(&assignment.bot_id),
                "计划包含未点名的助手。"
            );
            let bot = self
                .bot_store
                .bots
                .iter()
                .find(|b| b.id == assignment.bot_id)
                .context("计划中的助手已删除。")?;
            ensure!(
                bindings.get(&assignment.bot_id).is_some_and(|binding| self
                    .assistant_binding(bot)
                    .as_ref()
                    .is_ok_and(|current| current == binding)),
                "计划中的助手配置已更改。"
            );
        }
        let ids = self.change_bot_store(
            |store| {
                let ids = enqueue_plan_tasks(store, key, &assignments)?;
                let room = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("会话已不存在。")?;
                let turn = room.turn_mut(&key.turn).context("对话轮次已不存在。")?;
                turn.events.push(TurnEvent {
                    kind: TurnEventKind::Plan,
                    at: crate::config::sync_time(),
                    message: text.unwrap_or_else(|| format!("本次派工分为 {} 项任务。", ids.len())),
                    task_id: None,
                });
                Ok(ids)
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(key).unwrap();
        for (item, id) in assignments.iter().zip(ids) {
            live.pending.push_back(BoundTask {
                id,
                binding: bindings[&item.bot_id].clone(),
            });
        }
        Ok(())
    }

    pub(super) fn assistant_binding(&self, bot: &BotDefinition) -> Result<String> {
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
        key: &TurnKey,
        assignment: Assignment,
        expected: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let room = key.room.as_str();
        let live = self.main_turns.get(key).context("主对话已结束。")?;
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
            expected == binding,
            "派工期间助手的执行配置已更改，请重新发送。"
        );
        let turn = key.turn.clone();
        let id = self.change_bot_store(
            |store| {
                let id = store.enqueue_task(
                    room,
                    &turn,
                    &assignment.bot_id,
                    &assignment.task,
                    assignment.model.as_deref(),
                    TaskCaller::Coordinator,
                )?;
                if let Some(text) = assignment.text {
                    let turn = store
                        .conversations
                        .iter_mut()
                        .find(|item| item.id == room)
                        .and_then(|room| room.turn_mut(&turn))
                        .context("对话轮次已不存在。")?;
                    if turn
                        .events
                        .iter()
                        .any(|event| event.kind == TurnEventKind::Plan)
                    {
                        turn.record_event(text, Some(id.clone()));
                    } else {
                        turn.events.push(TurnEvent {
                            kind: TurnEventKind::Plan,
                            at: crate::config::sync_time(),
                            message: text,
                            task_id: Some(id.clone()),
                        });
                    }
                }
                Ok(id)
            },
            cx,
        )?;
        self.main_turns
            .get_mut(key)
            .unwrap()
            .pending
            .push_back(BoundTask { id, binding });
        Ok(())
    }

    fn pump_assignments(
        &mut self,
        key: &TurnKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let room = key.room.as_str();
        loop {
            let live = self.main_turns.get(key).context("主对话已结束。")?;
            if live.stopping || matches!(live.phase, Phase::Planning { .. }) {
                return Ok(());
            }
            let thread = self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == room)
                .context("会话已不存在。")?;
            let in_flight = live.active.len() + live.connecting.len();
            let Some(index) = next_runnable(thread, &live.pending, in_flight) else {
                return Ok(());
            };
            let task = self
                .main_turns
                .get_mut(key)
                .unwrap()
                .pending
                .remove(index)
                .unwrap();
            let id = task.id.clone();
            if let Err(error) = self.dispatch_board_task(key, task, window, cx) {
                self.record_dispatch_problem(key, &id, None, &format!("{error:#}"), cx);
                if !self.main_turns.contains_key(key) {
                    return Ok(());
                }
            }
        }
    }

    fn dispatch_board_task(
        &mut self,
        key: &TurnKey,
        task: BoundTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let room = key.room.as_str();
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
        let profile = bot.profile_id.clone();
        if crate::bot::on_device(&profile) || self.bot_online(&profile) {
            return self.start_bound_assignment(key, &task, &profile, cx);
        }
        let name = bot.name.clone();
        if !self.bot_connecting(&profile)
            && let Some(host) = self.bot_profile(&profile)
            && host.auth == crate::config::AuthMethod::Password
            && self.stored_password(host).ok().flatten().is_none()
        {
            let reason = format!("{} 所在的 {} 需要 SSH 密码。", name, host.name);
            self.record_dispatch_problem(key, &task.id, Some(&profile), &reason, cx);
            self.sync_bot_notices(window, cx);
            return Ok(());
        }
        let ticket = self.new_id();
        self.main_turns.get_mut(key).unwrap().connecting.insert(
            ticket,
            WaitingAssignment {
                task,
                profile: profile.clone(),
            },
        );
        self.set_chat_progress(key, format!("正在连接 @{name} 的 SSH 主机…"), cx);
        let events = self.events.clone();
        let key = key.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(Duration::from_secs(90)).await;
            let _ = events
                .send(Event::MainChat(ChatEvent::ConnectionTimeout {
                    key,
                    ticket,
                }))
                .await;
        });
        if !self.bot_connecting(&profile) {
            self.connect_bot_host(&profile, window, cx);
        }
        Ok(())
    }

    fn start_bound_assignment(
        &mut self,
        key: &TurnKey,
        task: &BoundTask,
        profile: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let room = key.room.as_str();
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
            .find(|b| b.id == row.bot_id && b.profile_id == profile)
            .context("等待执行期间助手的绑定已变化，请重新派工。")?;
        ensure!(
            self.assistant_binding(bot)? == task.binding,
            "等待执行期间助手的执行配置已更改，请重新发送。"
        );
        let detail = format!("@{} 正在执行任务…", bot.name);
        let run = self.start_addressed_task(room, &task.id, cx)?;
        let live = self.main_turns.get_mut(key).unwrap();
        live.active.insert(run);
        self.set_chat_progress(key, detail, cx);
        Ok(())
    }

    pub(super) fn resume_chat_assignments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ready = self.connection_tickets(|profile| self.bot_online(profile));
        for (key, tickets) in ready {
            for ticket in tickets {
                let Some(waiting) = self
                    .main_turns
                    .get_mut(&key)
                    .and_then(|live| live.connecting.remove(&ticket))
                else {
                    continue;
                };
                if let Err(error) =
                    self.start_bound_assignment(&key, &waiting.task, &waiting.profile, cx)
                {
                    self.record_dispatch_problem(
                        &key,
                        &waiting.task.id,
                        None,
                        &format!("{error:#}"),
                        cx,
                    );
                }
            }
            self.settle_bot_round(&key, window, cx);
        }
    }

    pub(super) fn fail_waiting_chat(
        &mut self,
        profile_id: &str,
        reason: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (key, tickets) in self.connection_tickets(|profile| profile == profile_id) {
            for ticket in tickets {
                if let Some(waiting) = self
                    .main_turns
                    .get_mut(&key)
                    .and_then(|live| live.connecting.remove(&ticket))
                {
                    self.record_dispatch_problem(
                        &key,
                        &waiting.task.id,
                        Some(profile_id),
                        reason,
                        cx,
                    );
                }
            }
            self.settle_bot_round(&key, window, cx);
        }
    }

    fn connection_tickets(&self, matches: impl Fn(&str) -> bool) -> Vec<(TurnKey, Vec<u64>)> {
        self.main_turns
            .iter()
            .filter(|(_, live)| !live.stopping)
            .filter_map(|(key, live)| {
                let mut tickets: Vec<_> = live
                    .connecting
                    .iter()
                    .filter_map(|(&ticket, waiting)| matches(&waiting.profile).then_some(ticket))
                    .collect();
                tickets.sort_unstable();
                (!tickets.is_empty()).then(|| (key.clone(), tickets))
            })
            .collect()
    }

    fn record_dispatch_problem(
        &mut self,
        key: &TurnKey,
        task: &str,
        profile: Option<&str>,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let room = key.room.as_str();
        let reconnect = profile
            .filter(|id| !self.bot_online(id))
            .and_then(|id| self.bot_profile(id).map(|host| (id, host.name.clone())));
        let result = self.change_bot_store(
            |store| {
                store.finish_task(room, task, TaskStatus::Failed, Some(reason.to_owned()));
                if let Some((id, host)) = reconnect {
                    store.connection_question(room, task, reason, id, &host)
                } else {
                    store.system_question(room, task, reason, vec!["重试".into()])
                }
            },
            cx,
        );
        if let Err(error) = result {
            self.finish_main_turn(
                key,
                BotRunStatus::Failed,
                format!("{error:#}"),
                String::new(),
                cx,
            );
        } else {
            self.set_chat_progress(key, reason.to_owned(), cx);
        }
    }

    pub(super) fn apply_worker_controls(
        &mut self,
        key: &TurnKey,
        run_id: &str,
        actions: Vec<WorkerAction>,
        cx: &mut Context<Self>,
    ) {
        let room = key.room.as_str();
        if actions.is_empty() {
            return;
        }
        let Some(live) = self.main_turns.get(key) else {
            return;
        };
        if live.stopping || !live.active.contains(run_id) {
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
                        WorkerActionEffect::Updated | WorkerActionEffect::NeedsApproval => {}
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
                if let Some(live) = self.main_turns.get_mut(key) {
                    live.pending.extend(children);
                }
            }
            Err(error) => self.bot_problem = Some(format!("保存任务板失败：{error:#}")),
        }
        cx.notify();
    }

    pub(super) fn worker_finished(
        &mut self,
        key: &TurnKey,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.main_turns.get_mut(key) else {
            return;
        };
        if !live.active.remove(id) {
            return;
        }
        if live.stopping {
            if live.active.is_empty() {
                self.finish_main_turn(
                    key,
                    BotRunStatus::Cancelled,
                    "已停止本轮对话".into(),
                    String::new(),
                    cx,
                );
            }
            return;
        }
        self.settle_bot_round(key, window, cx);
    }

    fn settle_bot_round(&mut self, key: &TurnKey, window: &mut Window, cx: &mut Context<Self>) {
        let room = key.room.as_str();
        if !self.main_turns.contains_key(key) {
            return;
        }
        if let Err(error) = self.pump_assignments(key, window, cx) {
            self.bot_problem = Some(format!("{error:#}"));
        }
        let Some(live) = self.main_turns.get(key) else {
            return;
        };
        if live.stopping
            || !live.active.is_empty()
            || !live.connecting.is_empty()
            || matches!(live.phase, Phase::Planning { .. })
        {
            return;
        }
        let Some(thread) = self.bot_store.conversations.iter().find(|r| r.id == room) else {
            return;
        };
        let waiting = thread
            .tasks
            .iter()
            .any(|task| task.turn_id == key.turn && task.status == TaskStatus::WaitingUser);
        let failure = thread
            .tasks
            .iter()
            .find(|task| {
                task.turn_id == key.turn
                    && matches!(task.status, TaskStatus::Failed | TaskStatus::Interrupted)
            })
            .map(|task| {
                task.detail
                    .clone()
                    .unwrap_or_else(|| format!("@{} · {}", task.bot_name, task.status.label()))
            });
        let cancelled = thread
            .tasks
            .iter()
            .any(|task| task.turn_id == key.turn && task.status == TaskStatus::Cancelled);
        if waiting {
            self.set_chat_progress(key, "等待你回答助手的问题。".into(), cx);
        } else if !live.pending.is_empty() {
            self.finish_main_turn(
                key,
                BotRunStatus::Failed,
                "依赖任务未成功，无法继续派工。".into(),
                String::new(),
                cx,
            );
        } else if let Some(reason) = failure {
            self.finish_main_turn(key, BotRunStatus::Failed, reason, String::new(), cx);
        } else if cancelled {
            self.finish_main_turn(
                key,
                BotRunStatus::Cancelled,
                "任务已停止或接管。".into(),
                String::new(),
                cx,
            );
        } else if live.mentions.len() == 1 || live.broadcast {
            self.finish_main_turn(
                key,
                BotRunStatus::Succeeded,
                "助手任务已完成".into(),
                String::new(),
                cx,
            );
        } else {
            self.ask_coordinator(key, window, cx);
        }
    }

    // Restore the in-memory scheduler after a restart or a completed round.
    fn activate_task_round<T>(
        &mut self,
        room: &str,
        task_id: &str,
        change: impl FnOnce(&mut BotStore) -> Result<T>,
        cx: &mut Context<Self>,
    ) -> Result<(TurnKey, T)> {
        ensure!(
            !self.bot_handoffs.contains_key(task_id),
            "请先关闭此任务的接管终端。"
        );
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .context("会话已不存在。")?;
        ensure!(!thread.archived, "请先恢复已归档的会话。");
        let task = thread.task(task_id).context("任务已不存在。")?;
        let key = TurnKey::new(room, &task.turn_id);
        if let Some(live) = self.main_turns.get(&key) {
            ensure!(!live.stopping, "本轮正在停止。");
            let result = self.change_bot_store(change, cx)?;
            // A user action changes this round's inputs. Replan after the new work settles.
            self.main_turns.get_mut(&key).unwrap().phase = Phase::Ready;
            return Ok((key, result));
        }
        let turn = thread
            .turns
            .iter()
            .find(|t| t.id == key.turn)
            .context("任务所在轮次已不存在。")?;
        let text = turn.prompt.clone();
        let model = turn.model.clone();
        let mentions = if thread.direct_bot_id.is_some() || matches!(task.caller, TaskCaller::User)
        {
            vec![task.bot_id.clone()]
        } else {
            Vec::new()
        };
        let peers = self
            .bot_store
            .bots
            .iter()
            .filter(|bot| thread.members.contains(&bot.id))
            .filter_map(|bot| Some((bot.id.clone(), self.assistant_binding(bot).ok()?)))
            .collect();
        let owned_here = self.has_live_bot_round(room);
        let result = self.change_bot_store(
            |store| {
                let thread = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("会话已不存在。")?;
                ensure!(!thread.archived, "请先恢复已归档的会话。");
                ensure!(
                    owned_here || !BotStore::room_is_running(thread),
                    "该会话正在另一窗口运行。"
                );
                let turn = thread
                    .turn_mut(&key.turn)
                    .context("任务所在轮次已不存在。")?;
                turn.status = BotRunStatus::Running;
                turn.finished_at = None;
                turn.detail = "正在恢复任务…".into();
                change(store)
            },
            cx,
        )?;
        self.main_turns.insert(
            key.clone(),
            LiveTurn {
                text,
                model,
                mentions,
                broadcast: false,
                peers,
                pending: VecDeque::new(),
                connecting: HashMap::new(),
                active: HashSet::new(),
                stopping: false,
                phase: Phase::Ready,
            },
        );
        Ok((key, result))
    }

    fn resume_task(
        &mut self,
        room: &str,
        task_id: &str,
        text: &str,
        answer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        // Validate before reopening the persisted round, so a rejected answer leaves
        // the waiting card and scheduler untouched.
        let mut checked = self.bot_store.clone();
        if answer {
            checked.answer_task(room, task_id, text)?;
        } else {
            checked.continue_task(room, task_id, text)?;
        }
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .context("会话已不存在。")?;
        let task = thread.task(task_id).context("任务已不存在。")?;
        let system_question = task
            .question
            .as_ref()
            .is_some_and(|question| question.system);
        if !system_question {
            let run = thread
                .runs
                .iter()
                .find(|run| Some(run.id.as_str()) == task.run_id.as_deref())
                .context("任务没有可恢复的原生会话。")?;
            ensure!(
                run.native_session_id().is_some(),
                "任务没有可恢复的原生会话。"
            );
        }
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == task.bot_id)
            .context("助手已不存在。")?;
        let binding = self.assistant_binding(bot)?;
        let (key, ()) = self.activate_task_round(
            room,
            task_id,
            |store| {
                if answer {
                    store.answer_task(room, task_id, text)
                } else {
                    store.continue_task(room, task_id, text)
                }
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(&key).unwrap();
        live.pending.push_back(BoundTask {
            id: task_id.to_owned(),
            binding,
        });
        self.settle_bot_round(&key, window, cx);
        Ok(())
    }

    pub(super) fn connect_waiting_bot_task(
        &mut self,
        room: &str,
        task: &str,
        answer: &str,
        binding: &str,
        profile: &crate::config::ConnectionProfile,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let row = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room && !r.archived)
            .and_then(|r| r.task(task))
            .context("任务已不存在。")?;
        ensure!(
            row.status == TaskStatus::WaitingUser
                && row
                    .question
                    .as_ref()
                    .is_some_and(|q| q.connect_profile.as_deref() == Some(&profile.id)
                        && q.options.iter().any(|s| s == answer)),
            "连接问题已变化。"
        );
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == row.bot_id)
            .context("助手已不存在。")?;
        ensure!(
            self.assistant_binding(bot)? == binding,
            "助手或 SSH 航线已变更。"
        );
        if !self.bot_online(&profile.id) && !self.bot_connecting(&profile.id) {
            self.start_ssh_tab(profile.clone(), password, window, cx)?;
        }
        self.resume_task(room, task, answer, true, window, cx)
    }

    pub(super) fn answer_bot_task(
        &mut self,
        room: &str,
        task_id: &str,
        answer: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let row = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room && !r.archived)
            .and_then(|r| r.task(task_id))
            .context("任务已不存在。")?;
        if let Some(question) = row
            .question
            .as_ref()
            .filter(|q| q.connect_profile.is_some())
        {
            ensure!(
                row.status == TaskStatus::WaitingUser
                    && question.options.iter().any(|o| o == answer),
                "该问题已处理。"
            );
            let profile = self
                .bot_profile(question.connect_profile.as_deref().unwrap())
                .cloned()
                .context("助手的 SSH 配置已不存在。")?;
            if !self.bot_online(&profile.id) && !self.bot_connecting(&profile.id) {
                let bot = self
                    .bot_store
                    .bots
                    .iter()
                    .find(|b| b.id == row.bot_id && b.profile_id == profile.id)
                    .context("助手所在的主机已变更。")?;
                let binding = self.assistant_binding(bot)?;
                if profile.auth == crate::config::AuthMethod::Password {
                    if let Some(password) = self.stored_password(&profile)? {
                        return self.connect_waiting_bot_task(
                            room,
                            task_id,
                            answer,
                            &binding,
                            &profile,
                            Some(password),
                            window,
                            cx,
                        );
                    }
                    self.credential_dialog(
                        profile,
                        super::dialogs::CredentialTarget::BotTask {
                            room: room.into(),
                            task: task_id.into(),
                            answer: answer.into(),
                            binding,
                        },
                        None,
                        window,
                        cx,
                    );
                    return Ok(());
                }
                return self.connect_waiting_bot_task(
                    room, task_id, answer, &binding, &profile, None, window, cx,
                );
            }
        }
        let is_limit = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .and_then(|r| r.task(task_id))
            .is_some_and(|t| t.question.as_ref().is_some_and(|q| q.limit_approval));
        if !is_limit {
            return self.resume_task(room, task_id, answer, true, window, cx);
        }
        let bindings: HashMap<_, _> = self
            .bot_store
            .bots
            .iter()
            .filter_map(|bot| Some((bot.id.clone(), self.assistant_binding(bot).ok()?)))
            .collect();
        let (key, tasks) = self.activate_task_round(
            room,
            task_id,
            |store| {
                let ids = store.resolve_task_limit(room, task_id, answer)?;
                let thread = store
                    .conversations
                    .iter()
                    .find(|r| r.id == room)
                    .context("会话已不存在。")?;
                ids.into_iter()
                    .map(|id| {
                        let row = thread.task(&id).context("派工任务已不存在。")?;
                        let binding = bindings
                            .get(&row.bot_id)
                            .context("助手的执行配置不可用。")?;
                        Ok(BoundTask {
                            id,
                            binding: binding.clone(),
                        })
                    })
                    .collect::<Result<Vec<_>>>()
            },
            cx,
        )?;
        if answer == "结束本轮" {
            self.cancel_main_turn(&key, cx);
            return Ok(());
        }
        self.main_turns.get_mut(&key).unwrap().pending.extend(tasks);
        self.settle_bot_round(&key, window, cx);
        Ok(())
    }

    pub(super) fn reply_bot_task(
        &mut self,
        room: &str,
        task_id: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let waiting = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .and_then(|r| r.task(task_id))
            .is_some_and(|t| t.status == TaskStatus::WaitingUser);
        self.resume_task(room, task_id, text, waiting, window, cx)
    }

    pub(super) fn retry_bot_task(
        &mut self,
        room: &str,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let system = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .and_then(|r| r.task(task_id))
            .is_some_and(|t| {
                t.status == TaskStatus::WaitingUser && t.question.as_ref().is_some_and(|q| q.system)
            });
        if system {
            return self.resume_task(room, task_id, "重试", true, window, cx);
        }
        let mut checked = self.bot_store.clone();
        checked.retry_task(room, task_id)?;
        let row = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .and_then(|r| r.task(task_id))
            .context("任务已不存在。")?;
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == row.bot_id)
            .context("助手已不存在。")?;
        let binding = self.assistant_binding(bot)?;
        let (key, ()) =
            self.activate_task_round(room, task_id, |store| store.retry_task(room, task_id), cx)?;
        let live = self.main_turns.get_mut(&key).unwrap();
        live.pending.push_back(BoundTask {
            id: task_id.to_owned(),
            binding,
        });
        self.settle_bot_round(&key, window, cx);
        Ok(())
    }

    pub(super) fn reassign_bot_task(
        &mut self,
        room: &str,
        task_id: &str,
        bot_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let mut checked = self.bot_store.clone();
        checked.reassign_task(room, task_id, bot_id)?;
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|bot| bot.id == bot_id)
            .context("助手已不存在。")?;
        let binding = self.assistant_binding(bot)?;
        let (key, ()) = self.activate_task_round(
            room,
            task_id,
            |store| store.reassign_task(room, task_id, bot_id),
            cx,
        )?;
        let live = self.main_turns.get_mut(&key).unwrap();
        live.pending.retain(|task| task.id != task_id);
        live.connecting
            .retain(|_, waiting| waiting.task.id != task_id);
        live.peers.insert(bot_id.to_owned(), binding.clone());
        live.pending.push_back(BoundTask {
            id: task_id.to_owned(),
            binding,
        });
        self.settle_bot_round(&key, window, cx);
        self.sync_bot_notices(window, cx);
        Ok(())
    }

    pub(super) fn cancel_waiting_bot_task(
        &mut self,
        room: &str,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let key = self.change_bot_store(
            |store| {
                let task = store
                    .conversations
                    .iter()
                    .find(|r| r.id == room)
                    .and_then(|r| r.task(task_id))
                    .context("任务已不存在。")?;
                let key = TurnKey::new(room, &task.turn_id);
                store.cancel_waiting_task(room, task_id)?;
                Ok(key)
            },
            cx,
        )?;
        if let Some(live) = self.main_turns.get_mut(&key) {
            live.pending.retain(|task| task.id != task_id);
            live.connecting
                .retain(|_, waiting| waiting.task.id != task_id);
            self.settle_bot_round(&key, window, cx);
        }
        self.sync_bot_notices(window, cx);
        Ok(())
    }

    pub(super) fn stop_bot_rounds(&mut self, room: &str, cx: &mut Context<Self>) {
        let keys: Vec<_> = self
            .main_turns
            .keys()
            .filter(|key| key.room == room)
            .cloned()
            .collect();
        for key in keys {
            self.cancel_main_turn(&key, cx);
        }
    }

    pub(super) fn cancel_main_turn(&mut self, key: &TurnKey, cx: &mut Context<Self>) {
        let Some(live) = self.main_turns.get_mut(key).filter(|live| !live.stopping) else {
            return;
        };
        live.stopping = true;
        let runs: Vec<_> = live.active.iter().cloned().collect();
        if runs.is_empty() {
            self.finish_main_turn(
                key,
                BotRunStatus::Cancelled,
                "已停止本轮对话".into(),
                String::new(),
                cx,
            );
        } else {
            for run in runs {
                self.cancel_bot_task(&run, cx);
            }
            self.set_chat_progress(key, "正在停止助手…".into(), cx);
        }
    }

    fn set_chat_progress(&mut self, key: &TurnKey, detail: String, cx: &mut Context<Self>) {
        let room = key.room.as_str();
        if let Some(turn) = self
            .bot_store
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .and_then(|r| r.turn_mut(&key.turn))
        {
            turn.detail = detail;
        }
        cx.notify();
    }

    fn finish_main_turn(
        &mut self,
        key: &TurnKey,
        status: BotRunStatus,
        detail: String,
        reply: String,
        cx: &mut Context<Self>,
    ) {
        let room = key.room.as_str();
        let Some(live) = self.main_turns.remove(key) else {
            return;
        };
        if status != BotRunStatus::Succeeded {
            for waiting in live.connecting.values() {
                self.bot_store.finish_task(
                    room,
                    &waiting.task.id,
                    status.into(),
                    Some(detail.clone()),
                );
            }
            self.bot_store
                .cancel_queued_tasks(room, &key.turn, TaskStatus::Cancelled);
            let waiting: Vec<_> = self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == room)
                .map(|r| {
                    r.tasks
                        .iter()
                        .filter(|task| {
                            task.turn_id == key.turn && task.status == TaskStatus::WaitingUser
                        })
                        .map(|task| task.id.clone())
                        .collect()
                })
                .unwrap_or_default();
            for id in waiting {
                self.bot_store.finish_task(
                    room,
                    &id,
                    TaskStatus::Cancelled,
                    Some("已停止本轮对话。".into()),
                );
            }
        }
        if let Some(turn) = self
            .bot_store
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .and_then(|r| r.turn_mut(&key.turn))
        {
            turn.status = status;
            turn.finished_at = Some(crate::config::sync_time());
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

fn enqueue_plan_tasks(
    store: &mut BotStore,
    key: &TurnKey,
    assignments: &[PlannedAssignment],
) -> Result<Vec<String>> {
    let mut ids: Vec<String> = Vec::with_capacity(assignments.len());
    for item in assignments {
        let dependencies = item
            .depends_on
            .iter()
            .map(|&index| ids.get(index).cloned().context("计划依赖无效。"))
            .collect::<Result<Vec<_>>>()?;
        let id = store.enqueue_task(
            &key.room,
            &key.turn,
            &item.bot_id,
            &item.task,
            item.model.as_deref(),
            TaskCaller::Coordinator,
        )?;
        store.set_task_dependencies(&key.room, &id, dependencies)?;
        ids.push(id);
    }
    Ok(ids)
}

fn is_runnable(thread: &crate::bot::BotConversation, bound: &BoundTask) -> bool {
    thread.task(&bound.id).is_some_and(|task| {
        task.status == TaskStatus::Queued
            && thread.dependencies_ready(task)
            && task.parent_task_id().is_none_or(|parent| {
                thread.task(parent).is_some_and(|row| {
                    !matches!(
                        row.status,
                        TaskStatus::Queued | TaskStatus::Running | TaskStatus::WaitingUser
                    )
                })
            })
    })
}

fn next_runnable(
    thread: &crate::bot::BotConversation,
    pending: &VecDeque<BoundTask>,
    in_flight: usize,
) -> Option<usize> {
    if in_flight >= MAX_IN_FLIGHT_ASSIGNMENTS {
        return None;
    }
    pending.iter().position(|bound| is_runnable(thread, bound))
}

#[cfg(test)]
mod scheduling_tests {
    use super::*;
    use serde_json::json;

    fn task(id: &str, bot: &str, status: &str, depends_on: &[&str]) -> serde_json::Value {
        json!({"id":id,"turn_id":"round","bot_id":bot,"bot_name":bot,"request":"work",
            "caller":{"kind":"user"},"status":status,"created_at":1,"depends_on":depends_on})
    }
    fn pending(ids: &[&str]) -> VecDeque<BoundTask> {
        ids.iter()
            .map(|id| BoundTask {
                id: (*id).into(),
                binding: String::new(),
            })
            .collect()
    }
    #[test]
    fn restored_peer_work_keeps_addressed_models_away_from_coordinator() {
        let bot: BotDefinition = serde_json::from_value(
            json!({"id":"alpha","name":"Alpha", "profile_id":"local:", "working_dir":"~"}),
        )
        .unwrap();
        let bots = [bot];
        assert_eq!(
            coordinator_turn_model("Review this", Some("main-model"), false, &bots),
            Some("main-model")
        );
        assert_eq!(
            coordinator_turn_model("@Alpha Review this", Some("assistant-model"), false, &bots),
            None
        );
        assert_eq!(
            coordinator_turn_model("@全体 Review this", Some("assistant-model"), false, &bots),
            None
        );
        assert_eq!(
            coordinator_turn_model("Review this", Some("assistant-model"), true, &bots),
            None
        );
    }
    #[test]
    fn dispatches_independent_tasks_on_the_same_assistant_while_honoring_dependencies() {
        let mut room: crate::bot::BotConversation =
            serde_json::from_value(json!({"id":"room","title":"test",
            "tasks":[task("a","one","running",&[]),task("b","two","queued",&["a"]),
                     task("c","one","queued",&[]),task("d","three","queued",&[])]}))
            .unwrap();
        let mut queue = pending(&["b", "c", "d"]);
        assert_eq!(next_runnable(&room, &queue, 1), Some(1));
        queue.remove(1);
        assert_eq!(next_runnable(&room, &queue, 1), Some(1));
        std::sync::Arc::make_mut(&mut room.tasks[0]).status = TaskStatus::Succeeded;
        assert_eq!(next_runnable(&room, &queue, 0), Some(0));
        std::sync::Arc::make_mut(&mut room.tasks[0]).status = TaskStatus::Failed;
        assert_eq!(next_runnable(&room, &queue, 0), Some(1));
    }

    #[test]
    fn queues_thirty_tasks_and_dispatches_in_batches_with_cross_batch_dependencies() -> Result<()> {
        use std::sync::Arc;

        let mut store = BotStore::default();
        let bot: BotDefinition = serde_json::from_value(json!({
            "id": "", "name": "Worker", "profile_id": LOCAL_PROFILE, "working_dir": "~"
        }))?;
        let bot_id = store.save_definition(bot)?;
        let room_id = store.create_conversation("Fixture")?;
        let key = TurnKey::new(&room_id, "round");
        store.conversations[0].members = vec![bot_id.clone()];
        store.conversations[0].turns.push(Arc::new(MainTurn {
            id: key.turn.clone(),
            prompt: "Review".into(),
            model: None,
            status: BotRunStatus::Running,
            detail: String::new(),
            reply: String::new(),
            events: Vec::new(),
            finished_at: None,
            started_at: 1,
        }));
        let assignments: Vec<_> = (0..30)
            .map(|index| PlannedAssignment {
                bot_id: bot_id.clone(),
                task: format!("Review item {index}"),
                model: None,
                depends_on: if index == 16 { vec![0, 15] } else { Vec::new() },
            })
            .collect();
        let ids = enqueue_plan_tasks(&mut store, &key, &assignments)?;
        let room = &mut store.conversations[0];
        assert_eq!(ids.len(), 30);
        assert_eq!(
            room.remaining_task_slots(&key.turn),
            MAX_TASKS_PER_TURN - 30
        );
        assert_eq!(room.task_limits[&key.turn], 30);
        assert_eq!(
            room.task(&ids[16]).unwrap().depends_on,
            [ids[0].clone(), ids[15].clone()]
        );

        let mut queue = pending(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        for (running, id) in ids[..16].iter().enumerate() {
            let index = next_runnable(room, &queue, running).unwrap();
            assert_eq!(&queue.remove(index).unwrap().id, id);
            Arc::make_mut(&mut room.tasks[running]).status = TaskStatus::Running;
        }
        assert_eq!(next_runnable(room, &queue, 16), None);
        Arc::make_mut(&mut room.tasks[0]).status = TaskStatus::Succeeded;
        assert_eq!(next_runnable(room, &queue, 15), Some(1));
        Arc::make_mut(&mut room.tasks[15]).status = TaskStatus::Succeeded;
        assert_eq!(next_runnable(room, &queue, 14), Some(0));
        for task in &mut room.tasks[1..13] {
            Arc::make_mut(task).status = TaskStatus::Succeeded;
        }
        for (running, id) in ids[16..].iter().enumerate() {
            let index = next_runnable(room, &queue, running + 2).unwrap();
            assert_eq!(&queue.remove(index).unwrap().id, id);
            Arc::make_mut(&mut room.tasks[16 + running]).status = TaskStatus::Running;
        }
        assert!(queue.is_empty());
        Ok(())
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn real_cli_workers_run_independently_and_answer_in_the_same_session()
    -> anyhow::Result<()> {
        use crate::bot::conversation::MainTurn;
        use crate::bot::{
            BotCli, BotDefinition, BotOutputParser, BotRunStatus, BotStore, LOCAL_PROFILE,
        };
        use crate::ssh::{TaskExit, TaskOutput};
        use std::sync::{Arc, Mutex};

        if !std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
        {
            eprintln!("Skipping local CLI fixture: Node.js is not installed.");
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let modules = dir.path().join("node_modules/@openai/codex/bin");
        std::fs::create_dir_all(&modules)?;
        std::fs::write(dir.path().join("codex.cmd"), "@rem fixture shim")?;
        std::fs::write(
            modules.join("codex.js"),
            r#"
const fs = require('fs');
let input = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', chunk => input += chunk);
process.stdin.on('end', async () => {
  const args = process.argv.slice(2), index = args.indexOf('resume');
  const id = index >= 0 ? args[index + 1] : input.trim();
  if (index >= 0) {
    if (!input.includes('yes')) process.exit(3);
    console.log(JSON.stringify({type:'thread.started',thread_id:id}));
    console.log(JSON.stringify({type:'item.completed',item:{type:'agent_message',text:'continued'}}));
    return;
  }
  fs.writeFileSync('fixture-' + id, 'running');
  const deadline = Date.now() + 8000;
  while (fs.readdirSync('.').filter(f => f.startsWith('fixture-')).length < 2) {
    if (Date.now() > deadline) process.exit(4);
    await new Promise(resolve => setTimeout(resolve, 25));
  }
  console.log(JSON.stringify({type:'thread.started',thread_id:id}));
  const action = {type:'ask',task_id:id,question:'Continue?',options:['yes'],allow_text:false};
  console.log(JSON.stringify({type:'item.completed',item:{type:'agent_message',text:'CAPTERM_ACTION '+JSON.stringify(action)}}));
});
"#,
        )?;
        let mut store = BotStore::default();
        let room = store.create_conversation("fixture")?;
        let turn = uuid::Uuid::new_v4().to_string();
        let thread = store
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .unwrap();
        thread.turns.push(Arc::new(MainTurn {
            id: turn.clone(),
            prompt: "fixture".into(),
            model: None,
            status: BotRunStatus::Running,
            detail: String::new(),
            reply: String::new(),
            events: Vec::new(),
            finished_at: None,
            started_at: 1,
        }));
        let executable = dir.path().join("codex.cmd").to_string_lossy().into_owned();
        let cwd = dir.path().to_string_lossy().into_owned();
        let mut bots = Vec::new();
        for name in ["first", "second"] {
            let bot: BotDefinition =
                serde_json::from_value(json!({"id":"","name":name,"profile_id":LOCAL_PROFILE,
                "working_dir":cwd,"cli":"codex","executable":executable}))?;
            bots.push(store.save_definition(bot)?);
        }
        store
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .unwrap()
            .members = bots.clone();
        let mut invocations = Vec::new();
        let mut task_ids = Vec::new();
        for bot in &bots {
            let id = store.enqueue_task(&room, &turn, bot, "fixture", None, TaskCaller::User)?;
            let mut invocation = store.begin_task(&room, &id, None)?;
            invocation.native.as_mut().unwrap().input = id.as_bytes().to_vec();
            task_ids.push(id);
            invocations.push(invocation);
        }
        async fn execute(
            invocation: crate::bot::BotInvocation,
            cwd: &str,
        ) -> anyhow::Result<(String, Vec<u8>)> {
            let output = Arc::new(Mutex::new(Vec::new()));
            let capture = output.clone();
            let (_cancel, cancelled) = tokio::sync::oneshot::channel();
            let result = crate::bot::worker::run_local(
                BotCli::Codex,
                cwd,
                invocation.native.unwrap(),
                cancelled,
                move |event| {
                    let capture = capture.clone();
                    async move {
                        if let TaskOutput::Stdout(bytes) = event {
                            capture.lock().unwrap().extend(bytes);
                        }
                    }
                },
            )
            .await?;
            assert_eq!(result, TaskExit::Exited(0));
            let bytes = output.lock().unwrap().clone();
            Ok((invocation.run_id, bytes))
        }
        let a = invocations.remove(0);
        let b = invocations.remove(0);
        let (a, b) = tokio::join!(execute(a, &cwd), execute(b, &cwd));
        for result in [a?, b?] {
            let (run_id, bytes) = result;
            let mut parser = BotOutputParser::new(BotCli::Codex);
            let run = store.run_mut(&room, &run_id).unwrap();
            parser.stdout(run, &bytes);
            parser.finish(run);
            for action in parser.take_actions() {
                store.apply_worker_action(&room, &run_id, &action)?;
            }
            store.finish_run(&room, &run_id, BotRunStatus::Succeeded, None);
        }
        let thread = store.conversations.iter().find(|r| r.id == room).unwrap();
        assert!(
            task_ids
                .iter()
                .all(|id| thread.task(id).unwrap().status == TaskStatus::WaitingUser)
        );
        store.answer_task(&room, &task_ids[0], "yes")?;
        let resumed = store.begin_task(&room, &task_ids[0], None)?;
        assert!(
            resumed
                .native
                .as_ref()
                .unwrap()
                .args
                .windows(2)
                .any(|pair| pair == ["resume", &task_ids[0]])
        );
        let (run_id, output) = execute(resumed, &cwd).await?;
        let mut parser = BotOutputParser::new(BotCli::Codex);
        let run = store.run_mut(&room, &run_id).unwrap();
        parser.stdout(run, &output);
        parser.finish(run);
        assert_eq!(run.native_session_id(), Some(task_ids[0].as_str()));
        store.finish_run(&room, &run_id, BotRunStatus::Succeeded, None);
        assert_eq!(
            store
                .conversations
                .iter()
                .find(|r| r.id == room)
                .unwrap()
                .task(&task_ids[0])
                .unwrap()
                .status,
            TaskStatus::Succeeded
        );
        Ok(())
    }
}
