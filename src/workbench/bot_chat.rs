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
        CoordinatorBot, CoordinatorDecision, CoordinatorHistory, LocalEngine,
        NativeCoordinatorMode, PlannedAssignment, coordinate,
    },
    native_coordinator::NativeCoordinatorStart,
    recovery::{RetryCli, StartupIssue},
};

#[cfg(test)]
mod handoff_flow_tests;
mod recovery;
mod revision;
mod workspace_check;

const MAX_IN_FLIGHT_ASSIGNMENTS: usize = 16;

#[derive(Default)]
pub(super) struct WorkspaceRevisions(HashMap<String, u64>);

impl WorkspaceRevisions {
    pub(super) fn get(&self, profile: &str) -> u64 {
        self.0.get(profile).copied().unwrap_or(0)
    }

    pub(super) fn changed(&mut self, profile: &str) {
        let revision = self.0.entry(profile.to_owned()).or_default();
        *revision = revision.wrapping_add(1);
    }
}

#[cfg(test)]
mod workspace_revision_tests {
    use super::WorkspaceRevisions;

    #[test]
    fn worker_start_and_exit_invalidate_inflight_scans_only_on_the_same_host() {
        let mut revisions = WorkspaceRevisions::default();
        let scan = revisions.get("ssh-a");
        revisions.changed("ssh-b");
        assert_eq!(scan, revisions.get("ssh-a"));
        revisions.changed("ssh-a"); // worker starts
        revisions.changed("ssh-a"); // worker exits before the scan returns
        assert_ne!(scan, revisions.get("ssh-a"));
    }
}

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

struct PlanRevision<'a> {
    stop_task_ids: &'a [String],
    accept_handoff_proposal_ids: &'a [String],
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
    RetryDecision {
        key: TurnKey,
        ticket: u64,
    },
    WorkspaceChecked {
        key: TurnKey,
        ticket: u64,
        result: Result<Box<workspace_check::PreparedWorker>>,
    },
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
        result: Box<Result<(LocalEngine, CoordinatorDecision)>>,
    },
    ConnectionTimeout {
        key: TurnKey,
        ticket: u64,
    },
    RetryReady {
        key: TurnKey,
        ticket: u64,
    },
}

pub(super) struct LiveTurn {
    coordinator_override: Option<RetryCli>,
    text: String,
    model: Option<String>,
    mentions: Vec<String>,
    broadcast: bool,
    peers: HashMap<String, String>,
    pending: VecDeque<BoundTask>,
    connecting: HashMap<u64, WaitingAssignment>,
    retrying: HashMap<u64, BoundTask>,
    active: HashSet<String>,
    stopping: bool,
    phase: Phase,
}

impl LiveTurn {
    fn is_planning(&self, attempt: u64) -> bool {
        !self.stopping
            && matches!(self.phase, Phase::Planning { attempt: active, .. } if active == attempt)
    }

    fn take_retry(&mut self, ticket: u64) -> Option<BoundTask> {
        if self.stopping {
            None
        } else {
            self.retrying.remove(&ticket)
        }
    }

    fn rebind_pending(&mut self, bound: BoundTask) {
        self.connecting.retain(|_, entry| entry.task.id != bound.id);
        self.retrying.retain(|_, entry| entry.id != bound.id);
        if let Some(queued) = self.pending.iter_mut().find(|entry| entry.id == bound.id) {
            *queued = bound;
        } else {
            self.pending.push_back(bound);
        }
    }
}

#[derive(Clone)]
struct BoundTask {
    id: String,
    binding: String,
}

struct WaitingAssignment {
    task: BoundTask,
    // Directory waits consume no CLI slot. All waits share the same revocable ticket.
    wait: AssignmentWait,
}

enum AssignmentWait {
    Connection(String),
    Checking,
    ReviewingScope { _cancel: oneshot::Sender<()> },
    Writer { run_id: String, detail: String },
}

enum Phase {
    Ready,
    Held,
    Backoff {
        ticket: u64,
        retry: recovery::DecisionRetry,
    },
    Planning {
        retry: recovery::DecisionRetry,
        attempt: u64,
        _cancel: oneshot::Sender<()>,
        bindings: HashMap<String, String>,
        reply: String,
        failure_review: bool,
        revision_stamp: (usize, usize),
    },
}

fn revision_stamp(turn: &MainTurn) -> (usize, usize) {
    (
        turn.request_version(),
        turn.pending_handoff_conflicts().count(),
    )
}

impl Workbench {
    pub(super) fn resume_resource_task(
        &mut self,
        room: &str,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|thread| thread.id == room)
            .context("资源接续会话已不存在")?;
        let task = thread.task(task_id).context("资源接续任务已不存在")?;
        ensure!(
            task.status == TaskStatus::Queued && task.resource_wait.is_none(),
            "资源接续任务仍未就绪"
        );
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|bot| bot.id == task.bot_id)
            .context("资源接续助手已不存在")?;
        let binding = self.assignment_binding(room, bot)?;
        let key = TurnKey {
            room: room.to_owned(),
            turn: task.turn_id.clone(),
        };
        let live = self
            .main_turns
            .get_mut(&key)
            .context("资源接续主轮次已结束")?;
        live.rebind_pending(BoundTask {
            id: task_id.to_owned(),
            binding,
        });
        self.settle_bot_round(&key, window, cx);
        Ok(())
    }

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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let key = TurnKey::new(room, &Uuid::new_v4().to_string());
        let owned_here = self.has_live_bot_round(room);
        let (native, addressed) = self.change_bot_store(
            |store| {
                let thread = store
                    .conversations
                    .iter()
                    .find(|r| r.id == room)
                    .context("找不到该会话。")?;
                ensure!(!thread.archived, "请先恢复已归档的会话。");
                // The persisted execution lease belongs to one window per conversation.
                ensure!(
                    owned_here || !BotStore::room_is_running(thread),
                    "该会话正在另一窗口运行。"
                );
                let addressed = store.addressed_message(thread, prompt, None)?;
                ensure!(
                    addressed.assistants.len() <= MAX_TASKS_PER_TURN,
                    "每轮最多向 {MAX_TASKS_PER_TURN} 位助手派工，请用 @ 指定本轮需要的助手。"
                );
                let mut turn = MainTurn {
                    id: key.turn.clone(),
                    prompt: prompt.trim().to_owned(),
                    model: addressed.model.clone(),
                    status: BotRunStatus::Running,
                    detail: "正在分析任务…".into(),
                    reply: String::new(),
                    events: Vec::new(),
                    finished_at: None,
                    started_at: crate::config::sync_time(),
                };
                if addressed.assistants.is_empty() {
                    turn.begin_coordinator_decision();
                }
                let native = store.begin_native_coordinator(
                    room,
                    &turn.id,
                    addressed.assistants.is_empty() && !owned_here,
                )?;
                let thread = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("找不到该会话。")?;
                if thread.turns.is_empty() && thread.runs.is_empty() && thread.title == "新会话"
                {
                    thread.title = crate::bot::attachments::message_label(&addressed.text)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(36)
                        .collect();
                }
                for bot in &addressed.assistants {
                    let member = store
                        .bots
                        .iter()
                        .find(|b| &b.id == bot)
                        .context("助手已不存在。")?;
                    member.check_project(&thread.project_id)?;
                    if !thread.members.contains(bot) {
                        thread.invite(member)?;
                        turn.record_event(format!("{}加入了会话（由 @ 邀请）", member.name), None);
                    }
                }
                thread.turns.push(turn.into());
                Ok((native, addressed))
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
                    .is_some_and(|r| r.has_member(bot))
            })
            .filter_map(|bot| Some((bot.id.clone(), self.assignment_binding(room, bot).ok()?)))
            .collect();
        self.main_turns.insert(
            key.clone(),
            LiveTurn {
                coordinator_override: None,
                text: addressed.text,
                model: addressed.model,
                broadcast: addressed.assistants.len() > 1 || addressed.everyone,
                mentions: addressed.assistants,
                peers,
                pending: VecDeque::new(),
                connecting: HashMap::new(),
                retrying: HashMap::new(),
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
            self.ask_coordinator(&key, native, window, cx);
        }
        Ok(())
    }

    fn ask_coordinator(
        &mut self,
        key: &TurnKey,
        native: Option<NativeCoordinatorStart>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask_coordinator_attempt(key, native, Default::default(), window, cx);
    }

    fn ask_coordinator_attempt(
        &mut self,
        key: &TurnKey,
        native: Option<NativeCoordinatorStart>,
        retry: recovery::DecisionRetry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let room = key.room.as_str();
        if self.main_turns.get(key).is_none_or(|live| live.stopping) {
            return;
        }
        let saved = self
            .bot_store
            .conversations
            .iter()
            .find(|thread| thread.id == key.room)
            .and_then(|thread| thread.turns.iter().find(|turn| turn.id == key.turn))
            .and_then(|turn| turn.coordinator_checkpoint())
            .is_some_and(|event| event.kind == TurnEventKind::CoordinatorPending);
        if !saved
            && let Err(error) = self.change_bot_store(
                |store| {
                    store
                        .conversations
                        .iter_mut()
                        .find(|thread| thread.id == key.room)
                        .and_then(|thread| thread.turn_mut(&key.turn))
                        .context("对话轮次已不存在。")?
                        .begin_coordinator_decision();
                    Ok(())
                },
                cx,
            )
        {
            self.hold_coordinator_error(key, error.context("无法保存主助手决策进度"), cx);
            return;
        }
        let Some(live) = self.main_turns.get(key) else {
            return;
        };
        let Some(thread) = self.bot_store.conversations.iter().find(|r| r.id == room) else {
            return;
        };
        let mut bindings = HashMap::new();
        let mut assistant_sources = Vec::new();
        let mut bots: Vec<_> = self
            .bot_store
            .bots
            .iter()
            .filter(|b| thread.has_member(b))
            .filter(|b| live.mentions.is_empty() || live.mentions.contains(&b.id))
            .filter_map(|b| {
                let host = if b.profile_id == LOCAL_PROFILE {
                    "本机".to_owned()
                } else if let Some(d) = crate::bot::wsl::distribution(&b.profile_id) {
                    format!("WSL · {d}")
                } else {
                    let profile = self.bot_profile(&b.profile_id)?;
                    format!("{} ({})", profile.name, super::ui::target(profile))
                };
                bindings.insert(b.id.clone(), self.assignment_binding(room, b).ok()?);
                assistant_sources.push(crate::bot::local_agent::AssistantSource {
                    bot_id: b.id.clone(),
                    profile: b.profile_id.clone(),
                    directory: b.working_dir.clone(),
                    connection: if crate::bot::on_device(&b.profile_id) {
                        None
                    } else {
                        self.bot_tab(&b.profile_id).and_then(|tab| tab.connection.clone())
                    },
                });
                let mut profile = format!(
                    "{}\nHost: {}\nTask directory (absolute file target, independent of CLI startup): {}\nRead-only file sandbox: {}\nCLI: {}\nDefault model: {}",
                    b.description,
                    host,
                    if b.coordinates_only() {
                        "Coordination only. Can configure assistants, exchange text and read explicitly shared paths. Assign project edits and evidence_files to project members.".into()
                    } else {
                        self.bot_task_directory(b, Some(thread))
                            .unwrap_or_else(|_| "Unresolved project mapping".into())
                    },
                    b.workspace_read_only,
                    b.cli.label(),
                    b.default_model
                );
                if !thread.read_grants.is_empty() {
                    profile.push('\n');
                    crate::bot::shared_files::append_permissions(&mut profile, thread, b, &self.bot_store.bots);
                }
                Some(CoordinatorBot {
                    needs_project_rule: live.mentions.is_empty() && b.description.trim().is_empty(),
                    id: b.id.clone(),
                    name: b.name.clone(),
                    profile,
                })
            })
            .collect();
        let request = live.text.clone();
        let mut choice = thread.coordinator.clone();
        let instructions = thread.instructions.clone();
        let (profile, working_dir) = if thread.project_id == DEFAULT_PROJECT_ID {
            (choice.profile_id(), thread.working_dir.clone())
        } else if let Some(project) = self.bot_store.project(&thread.project_id) {
            (project.profile_id.clone(), project.working_dir.clone())
        } else {
            self.hold_coordinator_error(key, anyhow::anyhow!("会话所属项目已不存在。"), cx);
            return;
        };
        let mut model = thread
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
        if let Some(route) = retry.route.as_ref().or(live.coordinator_override.as_ref()) {
            choice = match route.coordinator(&choice, &profile) {
                Ok(choice) => choice,
                Err(error) => {
                    self.hold_coordinator_error(key, error, cx);
                    return;
                }
            };
            model = (!route.model.is_empty()).then(|| route.model.clone());
        }
        let remaining_task_slots = thread.remaining_task_slots(&key.turn);
        let turn = thread.turns.iter().find(|t| t.id == key.turn);
        let revising = turn.is_some_and(|t| t.revision_pending());
        let stamp = turn.map_or((0, 0), |t| revision_stamp(t));
        let resolving_handoff = stamp.1 > 0;
        let failure_review = if revising {
            None
        } else {
            thread.failure_review(&key.turn)
        };
        let history_room = thread.clone();
        let (cancel, cancelled) = oneshot::channel();
        let attempt = self.new_id();
        let ssh = !crate::bot::on_device(&profile);
        let waiting = ssh && !self.bot_online(&profile);
        let native = native.filter(|_| !revising && failure_review.is_none());
        let workspace = if native.is_some() {
            match self.bot_store.native_coordinator_workspace(room) {
                Ok(path) => Some(path),
                Err(error) => {
                    self.hold_coordinator_error(key, error, cx);
                    return;
                }
            }
        } else {
            None
        };
        self.main_turns.get_mut(key).unwrap().phase = Phase::Planning {
            retry,
            attempt,
            _cancel: cancel,
            bindings,
            reply: String::new(),
            failure_review: failure_review.is_some(),
            revision_stamp: stamp,
        };
        self.set_chat_progress(
            key,
            if waiting {
                "正在连接项目的 SSH 主机…"
            } else if resolving_handoff {
                "主助手正在核对交接冲突…"
            } else if revising {
                "主助手正在根据插话调整计划…"
            } else if failure_review.is_some() {
                "主助手正在复盘失败任务…"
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
                            result.context("等待项目的 SSH 连接超时").map_err(recovery::preflight_error)?
                                .context("SSH 连接已关闭").map_err(recovery::preflight_error)?
                                .map_err(anyhow::Error::msg).map_err(recovery::preflight_error)?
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
                tokio::select! {
                    biased;
                    _ = &mut cancelled => anyhow::bail!("已停止本轮对话"),
                    loaded = crate::bot::local_agent::load_assistant_profiles(
                        &mut bots,assistant_sources,&profile,connection.as_ref()
                    ) => loaded.map_err(recovery::preflight_error)?,
                }
                coordinate(
                    &choice,
                    connection.as_deref(),
                    &request,
                    &instructions,
                    &working_dir,
                    model.as_deref(),
                    &bots,
                    Some(CoordinatorHistory {
                        room: &history_room,
                        turn: &key.turn,
                        profile: &profile,
                        native: match (native.as_ref(), workspace.as_deref()) {
                            (Some(start), Some(workspace)) => NativeCoordinatorMode::Sequential {
                                previous: start.previous.as_ref(),
                                workspace,
                            },
                            _ => NativeCoordinatorMode::Independent,
                        },
                    }),
                    remaining_task_slots,
                    failure_review.as_deref(),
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
                    result: Box::new(result),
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
            ChatEvent::RetryDecision { key, ticket } => {
                let Some(live) = self.main_turns.get_mut(&key) else {
                    return;
                };
                let Some(retry) = live.take_decision_retry(ticket) else {
                    return;
                };
                self.ask_coordinator_attempt(&key, None, retry, window, cx);
            }
            ChatEvent::WorkspaceChecked {
                key,
                ticket,
                result,
            } => {
                self.after_workspace_check(&key, ticket, result, window, cx);
            }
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
                let result = *result;
                let Some(live) = self
                    .main_turns
                    .get_mut(&key)
                    .filter(|live| live.is_planning(attempt))
                else {
                    return;
                };
                let Phase::Planning {
                    retry,
                    reply,
                    bindings,
                    failure_review,
                    revision_stamp: expected_revision,
                    ..
                } = std::mem::replace(&mut live.phase, Phase::Ready)
                else {
                    return;
                };
                let turn = self
                    .bot_store
                    .conversations
                    .iter()
                    .find(|r| r.id == key.room)
                    .and_then(|r| r.turns.iter().find(|t| t.id == key.turn));
                let revising = turn.is_some_and(|turn| turn.revision_pending());
                if result.is_ok()
                    && turn.is_some_and(|turn| revision_stamp(turn) != expected_revision)
                {
                    // A completed reply may be stale if another worker raised a
                    // dispute while the coordinator was forming this decision.
                    self.settle_bot_round(&key, window, cx);
                    return;
                }
                let result = result.and_then(|(cli, decision)| {
                    ensure!(
                        matches!(decision, CoordinatorDecision::Revise { .. }) == revising,
                        "调度阶段已变化。"
                    );
                    ensure!(
                        !failure_review
                            || !matches!(
                                decision,
                                CoordinatorDecision::Assign { .. }
                                    | CoordinatorDecision::Plan { .. }
                            ),
                        "失败复盘只能重试已有任务或结束本轮。"
                    );
                    Ok((cli, decision))
                });
                if (failure_review
                    || !matches!(&result, Ok((_, CoordinatorDecision::Reply { .. }))))
                    && let Some(room) = self
                        .bot_store
                        .conversations
                        .iter_mut()
                        .find(|r| r.id == key.room)
                {
                    if !failure_review && let Ok((engine, _)) = &result {
                        engine.remember_history_location(room, &key.turn);
                    }
                    room.last_coordinator_usage = result
                        .as_ref()
                        .ok()
                        .map(|(engine, _)| engine.usage_snapshot());
                }
                match result {
                    Ok((
                        engine,
                        CoordinatorDecision::Revise {
                            text,
                            stop_task_ids,
                            accept_handoff_proposal_ids,
                            assignments,
                        },
                    )) => {
                        match self.queue_plan(
                            &key,
                            assignments,
                            Some(text),
                            &bindings,
                            Some(PlanRevision {
                                stop_task_ids: &stop_task_ids,
                                accept_handoff_proposal_ids: &accept_handoff_proposal_ids,
                            }),
                            engine.project_rules_digest.as_deref(),
                            cx,
                        ) {
                            Ok(()) => {
                                self.sync_withdrawals(&key, cx);
                                self.settle_bot_round(&key, window, cx);
                            }
                            Err(error) => self.hold_coordinator_error(&key, error, cx),
                        }
                    }
                    Ok((cli, CoordinatorDecision::Reply { text })) => {
                        let (status, detail) =
                            coordinator_reply_outcome(&cli.label(), failure_review);
                        if failure_review {
                            self.finish_main_turn(&key, status, detail, text, cx);
                        } else {
                            self.finish_coordinator_reply(&key, status, detail, text, cli, cx);
                        }
                    }
                    Ok((_, CoordinatorDecision::Retry { task_id, text })) => {
                        let result = if failure_review {
                            self.queue_coordinator_retry(&key, &task_id, &text, cx)
                        } else {
                            Err(anyhow::anyhow!("当前并非失败复盘，不能自动重试。"))
                        };
                        if let Err(error) = result {
                            self.hold_coordinator_error(&key, error.context("自动重试未执行"), cx);
                        } else {
                            self.settle_bot_round(&key, window, cx);
                        }
                    }
                    Ok((_, CoordinatorDecision::Stop { text })) => {
                        self.finish_main_turn(
                            &key,
                            BotRunStatus::Failed,
                            "主助手复盘后结束本轮，任务未全部完成。".into(),
                            text,
                            cx,
                        );
                    }
                    Ok((
                        engine,
                        CoordinatorDecision::Assign {
                            work_paths,
                            bot_id,
                            task,
                            model,
                            text,
                        },
                    )) => {
                        let binding = bindings.get(&bot_id);
                        let assignment = PlannedAssignment {
                            bot_id,
                            task,
                            model,
                            work_paths,
                            depends_on: Vec::new(),
                            lane: crate::bot::board::TaskLane::Default,
                            resource: None,
                        };
                        if let Err(error) = binding
                            .context("字段「assign.bot_id」指定的助手缺少可用的执行配置")
                            .and_then(|binding| {
                                self.queue_assignment(
                                    &key,
                                    assignment,
                                    text,
                                    binding,
                                    engine.project_rules_digest.as_deref(),
                                    cx,
                                )
                            })
                        {
                            self.hold_coordinator_error(&key, error, cx);
                        } else {
                            self.settle_bot_round(&key, window, cx);
                        }
                    }
                    Ok((engine, CoordinatorDecision::Plan { assignments, text })) => {
                        if let Err(error) = self.queue_plan(
                            &key,
                            assignments,
                            text,
                            &bindings,
                            None,
                            engine.project_rules_digest.as_deref(),
                            cx,
                        ) {
                            self.hold_coordinator_error(&key, error, cx);
                        } else {
                            self.settle_bot_round(&key, window, cx);
                        }
                    }
                    Err(error) => {
                        if !reply.is_empty() || !self.retry_decision(&key, retry, &error, cx) {
                            self.hold_coordinator_error(&key, error, cx);
                        }
                    }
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
                        match &waiting.wait {
                            AssignmentWait::Connection(profile) => Some(profile.as_str()),
                            _ => None,
                        },
                        "等待 SSH 连接超时，请连接助手所在主机后重试。",
                        cx,
                    );
                    self.settle_bot_round(&key, window, cx);
                }
            }
            ChatEvent::RetryReady { key, ticket } => {
                let Some(task) = self
                    .main_turns
                    .get_mut(&key)
                    .and_then(|live| live.take_retry(ticket))
                else {
                    return;
                };
                let row = self
                    .bot_store
                    .conversations
                    .iter()
                    .find(|room| room.id == key.room)
                    .and_then(|room| room.task(&task.id));
                let queued = row
                    .is_some_and(|row| row.turn_id == key.turn && row.status == TaskStatus::Queued);
                let taken_over = self.bot_handoffs.contains_key(&task.id)
                    || row
                        .and_then(|row| row.run_id.as_ref())
                        .is_some_and(|id| self.bot_takeovers.contains_key(id));
                if queued && taken_over {
                    if let Err(error) = self.change_bot_store(
                        |store| {
                            store.finish_task(
                                &key.room,
                                &task.id,
                                TaskStatus::Cancelled,
                                Some("任务已接管，已取消自动重试。".into()),
                            );
                            Ok(())
                        },
                        cx,
                    ) {
                        self.bot_problem = Some(format!("{error:#}"));
                    }
                } else if queued {
                    self.main_turns
                        .get_mut(&key)
                        .unwrap()
                        .pending
                        .push_back(task);
                }
                self.settle_bot_round(&key, window, cx);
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
                        let task_id = store.enqueue_task(
                            room,
                            &turn,
                            id,
                            &text,
                            model.as_deref(),
                            TaskCaller::User,
                        )?;
                        store
                            .conversations
                            .iter_mut()
                            .find(|r| r.id == room)
                            .unwrap()
                            .bind_queued(&task_id, &bindings[id])?;
                        Ok(task_id)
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
        revision: Option<PlanRevision<'_>>,
        rules_digest: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let room = key.room.as_str();
        let live = self.main_turns.get(key).context("主对话已结束。")?;
        ensure!(
            revision.is_some() || !assignments.is_empty(),
            "派工计划不能为空。"
        );
        if let Some(revision) = &revision {
            for id in revision.stop_task_ids {
                self.check_stop_target(key, id)?;
            }
        }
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
                    .assignment_binding(room, bot)
                    .as_ref()
                    .is_ok_and(|current| current == binding)),
                "计划中的助手配置已更改。"
            );
        }
        let proposal_bindings = if revision
            .as_ref()
            .is_some_and(|rev| !rev.accept_handoff_proposal_ids.is_empty())
        {
            self.bot_store
                .bots
                .iter()
                .filter(|bot| live.mentions.is_empty() || live.mentions.contains(&bot.id))
                .filter_map(|bot| {
                    let binding = bindings.get(&bot.id)?;
                    (self.assignment_binding(room, bot).ok()?.as_str() == binding.as_str())
                        .then(|| (bot.id.clone(), binding.clone()))
                })
                .collect::<HashMap<_, _>>()
        } else {
            HashMap::new()
        };
        let (new, reassigned) = self.change_bot_store(
            |store| {
                let mut adopted = HashSet::new();
                if let Some(revision) = &revision {
                    for proposal in revision.accept_handoff_proposal_ids {
                        let id = store.accept_handoff_proposal(room, &key.turn, proposal)?;
                        ensure!(adopted.insert(id), "同一接手任务只能采纳一份交接提案。");
                    }
                }
                let ids = enqueue_plan_tasks(store, key, &assignments)?;
                let room = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("会话已不存在。")?;
                let mut new = Vec::with_capacity(ids.len());
                for (id, assignment) in ids.iter().zip(&assignments) {
                    let binding = bindings[&assignment.bot_id].clone();
                    room.bind_queued(id, &binding)?;
                    new.push(BoundTask {
                        id: id.clone(),
                        binding,
                    });
                }
                let mut message =
                    text.unwrap_or_else(|| format!("本次派工分为 {} 项任务。", ids.len()));
                let mut reassigned = Vec::new();
                if let Some(revision) = &revision {
                    room.withdraw_tasks(&key.turn, revision.stop_task_ids, "主助手调整计划")?;
                    for id in adopted {
                        let task = room
                            .task(&id)
                            .filter(|task| {
                                task.status == TaskStatus::Queued && task.withdrawn.is_none()
                            })
                            .context("不能同时采纳交接并撤下同一任务或其依赖。")?;
                        let binding = proposal_bindings
                            .get(&task.bot_id)
                            .context("接收交接的助手配置已更改或不可用。")?
                            .clone();
                        room.bind_queued(&id, &binding)?;
                        reassigned.push(BoundTask { id, binding });
                    }
                    reassigned.sort_by_key(|bound| room.task(&bound.id).map(|task| task.seq));
                    if !ids.is_empty() {
                        let numbers = ids
                            .iter()
                            .filter_map(|id| room.task(id))
                            .map(|t| format!("#{}", t.seq))
                            .collect::<Vec<_>>();
                        message.push_str(&format!(" · 新增 {}", numbers.join("、")));
                    }
                }
                let turn = room.turn_mut(&key.turn).context("对话轮次已不存在。")?;
                ensure!(
                    revision.is_some() == turn.revision_pending(),
                    "调整计划已过期"
                );
                turn.events.push(TurnEvent {
                    proposal_id: None,
                    kind: if revision.is_some() {
                        TurnEventKind::Revision
                    } else {
                        TurnEventKind::Plan
                    },
                    at: crate::config::sync_time(),
                    message,
                    task_id: None,
                });
                turn.complete_coordinator_decision(rules_digest);
                Ok((new, reassigned))
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(key).unwrap();
        for bound in reassigned {
            live.rebind_pending(bound);
        }
        live.pending.extend(new);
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
        bot.queue_binding(profile.as_ref())
    }

    fn queue_assignment(
        &mut self,
        key: &TurnKey,
        assignment: PlannedAssignment,
        text: Option<String>,
        expected: &str,
        rules_digest: Option<&str>,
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
        let binding = self.assignment_binding(room, bot)?;
        ensure!(
            expected == binding,
            "派工期间助手的执行配置已更改，请重新发送。"
        );
        let turn = key.turn.clone();
        let id = self.change_bot_store(
            |store| {
                let id = store.enqueue_planned(room, &turn, &assignment)?;
                let thread = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("会话已不存在。")?;
                thread.bind_queued(&id, &binding)?;
                let turn = thread.turn_mut(&turn).context("对话轮次已不存在。")?;
                if let Some(text) = text {
                    if turn
                        .events
                        .iter()
                        .any(|event| event.kind == TurnEventKind::Plan)
                    {
                        turn.record_event(text, Some(id.clone()));
                    } else {
                        turn.events.push(TurnEvent {
                            proposal_id: None,
                            kind: TurnEventKind::Plan,
                            at: crate::config::sync_time(),
                            message: text,
                            task_id: Some(id.clone()),
                        });
                    }
                }
                turn.complete_coordinator_decision(rules_digest);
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

    fn queue_coordinator_retry(
        &mut self,
        key: &TurnKey,
        task_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let live = self.main_turns.get(key).context("主对话已结束。")?;
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|room| room.id == key.room)
            .context("会话已不存在。")?;
        let task = thread.task(task_id).context("任务已不存在。")?;
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|bot| bot.id == task.bot_id)
            .context("助手已不存在。")?;
        let binding = self.assignment_binding(&key.room, bot)?;
        let taken_over = self.bot_handoffs.contains_key(task_id)
            || task
                .run_id
                .as_ref()
                .is_some_and(|id| self.bot_takeovers.contains_key(id));
        let bound = validate_coordinator_retry(thread, live, key, task_id, &binding, taken_over)?;
        let delay = if task.coordinator_retries.is_empty() {
            2
        } else {
            5
        };
        if let Some(run) = task
            .run_id
            .as_deref()
            .and_then(|id| thread.runs.iter().find(|run| run.id == id))
        {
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
            let routed = task
                .recovery
                .route
                .as_ref()
                .map(|route| route.worker(bot))
                .transpose()?;
            ensure!(
                run.matches_binding(routed.as_ref().unwrap_or(bot), profile.as_ref())?
                    && run.model == task.model,
                "助手的执行位置、CLI、目录、模型或权限已变化，不能自动重试。"
            );
        }
        self.change_bot_store(
            |store| {
                store.retry_task_by_coordinator(&key.room, &key.turn, task_id, text)?;
                store
                    .conversations
                    .iter_mut()
                    .find(|room| room.id == key.room)
                    .and_then(|room| room.turn_mut(&key.turn))
                    .context("对话轮次已不存在。")?
                    .complete_coordinator_decision(None);
                Ok(())
            },
            cx,
        )?;
        let ticket = self.new_id();
        let live = self.main_turns.get_mut(key).unwrap();
        live.retrying.insert(ticket, bound);
        self.set_chat_progress(key, format!("主助手决定重试，{delay} 秒后重新执行…"), cx);
        self.send_retry_timer(key, ticket, delay);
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
            if live.stopping || !matches!(live.phase, Phase::Ready) {
                return Ok(());
            }
            let thread = self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == room)
                .context("会话已不存在。")?;
            if thread.dispatch_paused(&key.turn) {
                return Ok(());
            }
            let in_flight = live.active.len()
                + live
                    .connecting
                    .values()
                    .filter(|entry| !matches!(entry.wait, AssignmentWait::Writer { .. }))
                    .count();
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

    fn task_host_matches(&self, room: &str, bot: &BotDefinition, profile: &str) -> bool {
        bot.profile_id == profile
            || self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == room)
                .and_then(|r| self.bot_store.project(&r.project_id))
                .is_some_and(|p| p.profile_id == profile)
    }

    fn dispatch_board_task(
        &mut self,
        key: &TurnKey,
        task: BoundTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let room = key.room.as_str();
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .context("会话已不存在。")?;
        let row = thread.task(&task.id).context("任务已不存在。")?;
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == row.bot_id)
            .context("任务指定的助手已删除。")?;
        ensure!(
            self.assignment_binding(room, bot)? == task.binding,
            "等待执行期间助手或项目配置已变化，请重新核验。"
        );
        let source = self
            .bot_store
            .project(&thread.project_id)
            .map(|p| p.profile_id.as_str());
        let Some(profile) = next_offline_host(source, &bot.profile_id, |p| self.bot_online(p))
        else {
            let profile = bot.profile_id.clone();
            self.check_assignment_workspace(key, &task, &profile, cx);
            return Ok(());
        };
        let name = if profile == bot.profile_id {
            format!("@{}", bot.name)
        } else {
            "项目规则".to_owned()
        };
        let profile = profile.to_owned();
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
                wait: AssignmentWait::Connection(profile.clone()),
            },
        );
        self.set_chat_progress(key, format!("正在连接 {name} 的 SSH 主机…"), cx);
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
                // The project rule source and worker may be on different SSH
                // hosts. Re-evaluate both the routes and dependency state.
                self.main_turns
                    .get_mut(&key)
                    .unwrap()
                    .pending
                    .push_back(waiting.task);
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
                    .filter_map(|(&ticket, waiting)| matches!(&waiting.wait,AssignmentWait::Connection(profile) if matches(profile)).then_some(ticket))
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
        if let Some(issue @ StartupIssue::Network) = StartupIssue::before_launch(reason)
            && self.retry_worker_start(key, task, None, issue, cx)
        {
            return;
        }
        let room = key.room.as_str();
        let reconnect = profile
            .filter(|id| !self.bot_online(id))
            .and_then(|id| self.bot_profile(id).map(|host| (id, host.name.clone())));
        let result = self.change_bot_store(
            |store| {
                record_dispatch_failure(
                    store,
                    room,
                    task,
                    reason,
                    reconnect.as_ref().map(|(id, host)| (*id, host.as_str())),
                )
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
        let mut added_peers = HashMap::new();
        let mut changed = false;
        let mut withdrawn = false;
        for action in &actions {
            // A rejected handoff must not leave a second failed child or use a
            // task slot when the source later corrects the same action.
            let before = matches!(
                action,
                WorkerAction::Assign { .. } | WorkerAction::Delegate { .. }
            )
            .then(|| next.clone());
            let allowed = match action {
                WorkerAction::Interrupt { target_task_id, .. } => {
                    self.check_stop_target(key, target_task_id)
                }
                _ => Ok(()),
            };
            let effect = allowed
                .and_then(|_| next.apply_worker_action(room, run_id, action))
                .and_then(|effect| {
                    match effect {
                        WorkerActionEffect::Ignored => return Ok(false),
                        WorkerActionEffect::Updated
                        | WorkerActionEffect::NeedsApproval
                        | WorkerActionEffect::Conflict => {}
                        WorkerActionEffect::Withdrawn => withdrawn = true,
                        WorkerActionEffect::Delegated(id)
                        | WorkerActionEffect::Refresh(id)
                        | WorkerActionEffect::Resumed(id) => {
                            let row = next
                                .conversations
                                .iter()
                                .find(|r| r.id == room)
                                .and_then(|r| r.task(&id))
                                .context("子任务未登记")?;
                            let binding = live.peers.get(&row.bot_id).cloned().or_else(|| {
                                // A member may have been invited after the original plan.
                                // Never replace an established binding for a live task.
                                let thread = next.conversations.iter().find(|r| r.id == room)?;
                                let bot = next.members(thread).find(|bot| bot.id == row.bot_id)?;
                                let binding = self.assignment_binding(room, bot).ok()?;
                                added_peers.insert(bot.id.clone(), binding.clone());
                                Some(binding)
                            });
                            if let Some(stamp) = binding {
                                next.conversations
                                    .iter_mut()
                                    .find(|r| r.id == room)
                                    .unwrap()
                                    .bind_queued(&id, &stamp)?;
                                children.push_back(BoundTask { id, binding: stamp });
                            } else {
                                anyhow::bail!("助手不在本轮可用名单内。");
                            }
                        }
                    }
                    Ok(true)
                });
            match effect {
                Ok(dirty) => {
                    if dirty
                        && matches!(
                            action,
                            WorkerAction::Delegate { .. } | WorkerAction::Assign { .. }
                        )
                    {
                        next.accepted_handoff(room, run_id);
                    }
                    changed |= dirty;
                }
                Err(error) => {
                    if let Some(before) = before {
                        next = before;
                    }
                    if matches!(action, WorkerAction::UpdateScope { .. }) {
                        next.reject_scope_update(room, run_id, &format!("{error:#}"));
                    } else if matches!(
                        action,
                        WorkerAction::Delegate { .. }
                            | WorkerAction::Assign { .. }
                            | WorkerAction::WaitResource { .. }
                            | WorkerAction::ResourceEvent { .. }
                            | WorkerAction::Inspect { .. }
                            | WorkerAction::ReadBoard { .. }
                    ) {
                        next.reject_control(room, run_id, &format!("{error:#}"), action);
                    }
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
        // Reports are covered by the output checkpoint. Dispatch and control
        // actions still have to commit before publishing dependent work.
        if actions
            .iter()
            .all(|action| matches!(action, WorkerAction::Progress { .. }))
        {
            self.bot_store = next;
            cx.notify();
            return;
        }
        match next.save() {
            Ok(()) => {
                self.bot_store = next;
                self.bot_unsaved = false;
                self.bot_save_again = false;
                if let Some(live) = self.main_turns.get_mut(key) {
                    live.peers.extend(added_peers);
                    live.pending.extend(children);
                }
                if withdrawn {
                    self.sync_withdrawals(key, cx);
                }
            }
            Err(error) => {
                let message = format!("保存任务板失败：{error:#}");
                if let Some(action) = actions.iter().find(|a| {
                    matches!(
                        a,
                        WorkerAction::Delegate { .. } | WorkerAction::Assign { .. }
                    )
                }) {
                    self.bot_store
                        .reject_control(room, run_id, &message, action);
                }
                self.bot_problem = Some(message);
            }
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
        if let Some(room) = self
            .bot_store
            .conversations
            .iter()
            .find(|room| room.id == key.room)
        {
            // A read continuation may have been staged before the CLI failed,
            // asked a question or was stopped. Never retain a spurious queue row.
            live.pending.retain(|item| {
                room.task(&item.id).is_some_and(|row| {
                    row.status == TaskStatus::Queued
                        || (row.status == TaskStatus::Running && row.has_pending_continuation())
                })
            });
        }
        if live.stopping {
            if live.active.is_empty() {
                let uncertain = self
                    .bot_store
                    .conversations
                    .iter()
                    .find(|r| r.id == key.room)
                    .is_some_and(|r| {
                        r.tasks
                            .iter()
                            .any(|t| t.turn_id == key.turn && t.status == TaskStatus::Interrupted)
                    });
                self.finish_main_turn(
                    key,
                    if uncertain {
                        BotRunStatus::Interrupted
                    } else {
                        BotRunStatus::Cancelled
                    },
                    if uncertain {
                        "停止后仍有执行状态未确认，请核实目标进程。".into()
                    } else {
                        "已停止本轮对话".into()
                    },
                    String::new(),
                    cx,
                );
            }
            return;
        }
        let failed = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == key.room)
            .and_then(|r| r.task_for_run(id))
            .filter(|t| t.status == TaskStatus::Failed)
            .and_then(|t| t.recovery.startup.map(|issue| (t.id.clone(), issue)));
        if let Some((task, issue)) = failed
            && !self.retry_worker_start(key, &task, Some(id), issue, cx)
            && let Some(row) = self
                .bot_store
                .conversations
                .iter_mut()
                .find(|r| r.id == key.room)
                .and_then(|r| r.task_mut(&task))
        {
            row.recovery.manual_only = true;
        }
        self.settle_bot_round(key, window, cx);
    }

    pub(super) fn settle_bot_round(
        &mut self,
        key: &TurnKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let room = key.room.as_str();
        let Some(live) = self.main_turns.get_mut(key) else {
            return;
        };
        if !live.stopping
            && matches!(live.phase, Phase::Ready)
            && let Some(turn) = self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == room)
                .and_then(|r| {
                    r.turns
                        .iter()
                        .find(|t| t.id == key.turn && t.revision_pending())
                })
        {
            if turn.user_revision_pending() {
                live.recall_connections();
            } else {
                // Only descendants of the disputed handoff are held. Independent
                // branches can finish before requesting an ownership decision.
                if let Err(error) = self.pump_assignments(key, window, cx) {
                    self.bot_problem = Some(format!("{error:#}"));
                    return;
                }
                if self.main_turns.get(key).is_none_or(|live| {
                    live.stopping
                        || !live.active.is_empty()
                        || !live.connecting.is_empty()
                        || !live.retrying.is_empty()
                }) {
                    return;
                }
            }
            self.ask_coordinator(key, None, window, cx);
            return;
        }
        if let Err(error) = self.pump_assignments(key, window, cx) {
            self.bot_problem = Some(format!("{error:#}"));
        }
        let Some(live) = self.main_turns.get(key) else {
            return;
        };
        let Some(thread) = self.bot_store.conversations.iter().find(|r| r.id == room) else {
            return;
        };
        match settled_round(thread, live, &key.turn) {
            SettledRound::Busy => {}
            SettledRound::Waiting => {
                self.set_chat_progress(key, "等待你回答助手的问题。".into(), cx);
            }
            SettledRound::Review | SettledRound::Coordinate => {
                self.ask_coordinator(key, None, window, cx);
            }
            SettledRound::Recoverable => self.finish_main_turn(
                key,
                BotRunStatus::Interrupted,
                "仍有尚未下发的工作，请确认后恢复队列。".into(),
                String::new(),
                cx,
            ),
            SettledRound::Unconfirmed => self.finish_main_turn(
                key,
                BotRunStatus::Interrupted,
                "无法确认任务已停止。请核实进程状态，再从任务菜单撤下或手动重试。".into(),
                String::new(),
                cx,
            ),
            SettledRound::Blocked => self.finish_main_turn(
                key,
                BotRunStatus::Failed,
                "依赖任务未成功，无法继续派工。".into(),
                String::new(),
                cx,
            ),
            SettledRound::Cancelled => self.finish_main_turn(
                key,
                BotRunStatus::Cancelled,
                "任务已停止或接管。".into(),
                String::new(),
                cx,
            ),
            SettledRound::Complete => self.finish_main_turn(
                key,
                BotRunStatus::Succeeded,
                "助手任务已完成".into(),
                String::new(),
                cx,
            ),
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
        self.activate_round(key, change, cx)
    }

    fn activate_round<T>(
        &mut self,
        key: TurnKey,
        change: impl FnOnce(&mut BotStore) -> Result<T>,
        cx: &mut Context<Self>,
    ) -> Result<(TurnKey, T)> {
        let room = key.room.as_str();
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room && !r.archived)
            .context("会话已不存在或已归档。")?;
        if let Some(live) = self.main_turns.get(&key) {
            ensure!(!live.stopping, "本轮正在停止。");
            let held = matches!(live.phase, Phase::Held);
            let result = self.change_bot_store(change, cx)?;
            // A user action changes this round's inputs. Replan after the new work settles.
            if !held {
                self.main_turns.get_mut(&key).unwrap().phase = Phase::Ready;
            }
            return Ok((key, result));
        }
        let turn = thread
            .turns
            .iter()
            .find(|t| t.id == key.turn)
            .context("任务所在轮次已不存在。")?;
        let text = turn.effective_request();
        let model = turn.model.clone();
        let paused_coordinator = turn.coordinator_checkpoint().is_some();
        let mentions = if turn.has_steering() {
            Vec::new()
        } else {
            thread
                .tasks
                .iter()
                .filter(|task| task.turn_id == key.turn && matches!(task.caller, TaskCaller::User))
                .map(|t| t.bot_id.clone())
                .collect::<Vec<_>>()
        };
        let broadcast = mentions.len() > 1;
        let peers = self
            .bot_store
            .bots
            .iter()
            .filter(|bot| thread.has_member(bot))
            .filter_map(|bot| Some((bot.id.clone(), self.assignment_binding(room, bot).ok()?)))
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
                if !turn.reply.is_empty() {
                    let previous_reply = std::mem::take(&mut turn.reply);
                    turn.record_event(format!("上次主助手回复 · {previous_reply}"), None);
                }
                change(store)
            },
            cx,
        )?;
        self.main_turns.insert(
            key.clone(),
            LiveTurn {
                coordinator_override: None,
                text,
                model,
                mentions,
                broadcast,
                peers,
                pending: VecDeque::new(),
                connecting: HashMap::new(),
                retrying: HashMap::new(),
                active: HashSet::new(),
                stopping: false,
                phase: if paused_coordinator {
                    Phase::Held
                } else {
                    Phase::Ready
                },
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
        let bot = bot.clone();
        let base = self.assistant_binding(&bot)?;
        let missing = system_question
            && self
                .bot_store
                .missing_workspace_mapping(thread, &bot.id)
                .is_some();
        let (key, binding) = self.activate_task_round(
            room,
            task_id,
            |store| {
                // An active window may not have seen a mapping added by another window.
                // Resolve only that missing root after the merge, keeping the original bot binding.
                let binding = crate::bot::launch::queue_stamp(
                    if missing { &*store } else { &checked },
                    room,
                    &bot,
                    base,
                )?;
                if answer {
                    store.answer_task(room, task_id, text)
                } else {
                    store.continue_task(room, task_id, text)
                }?;
                store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("会话已不存在。")?
                    .bind_queued(task_id, &binding)?;
                Ok(binding)
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(&key).unwrap();
        live.peers.insert(bot.id, binding.clone());
        live.pending.retain(|row| row.id != task_id);
        live.pending.push_back(BoundTask {
            id: task_id.to_owned(),
            binding,
        });
        if system_question {
            self.finish_manual_retry(&key, window, cx)?;
        } else {
            self.settle_bot_round(&key, window, cx);
        }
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
            self.task_host_matches(room, bot, &profile.id)
                && self.assignment_binding(room, bot)? == binding
                && self
                    .bot_profile(&profile.id)
                    .is_some_and(|current| super::bots::matches_bot_route(current, profile)),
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
                    .find(|b| b.id == row.bot_id && self.task_host_matches(room, b, &profile.id))
                    .context("助手所在的主机已变更。")?;
                let binding = self.assignment_binding(room, bot)?;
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
            .filter_map(|bot| Some((bot.id.clone(), self.assignment_binding(room, bot).ok()?)))
            .collect();
        let (key, tasks) = self.activate_task_round(
            room,
            task_id,
            |store| {
                let mut ids = store.resolve_task_limit(room, task_id, answer)?;
                let thread = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .context("会话已不存在。")?;
                if thread
                    .task(task_id)
                    .is_some_and(|t| t.has_pending_continuation() && t.status == TaskStatus::Queued)
                {
                    ids.push(task_id.to_owned());
                }
                ids.into_iter()
                    .map(|id| {
                        let row = thread.task(&id).context("派工任务已不存在。")?;
                        let binding = bindings
                            .get(&row.bot_id)
                            .context("助手的执行配置不可用。")?;
                        thread.bind_queued(&id, binding)?;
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
        self.retry_task_with_cli(room, task_id, None, window, cx)
    }

    pub(super) fn retry_task_with_cli(
        &mut self,
        room: &str,
        task_id: &str,
        route: Option<RetryCli>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if let Some(task) = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .and_then(|r| r.task(task_id))
            .filter(|t| t.restorable())
        {
            return self.resume_bot_schedule(&TurnKey::new(room, &task.turn_id), window, cx);
        }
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
        let (key, bot_id) = self.activate_task_round(
            room,
            task_id,
            |store| store.retry_using_cli(room, task_id, route),
            cx,
        )?;
        let binding = self
            .bot_store
            .bots
            .iter()
            .find(|bot| bot.id == bot_id)
            .context("助手已不存在。")
            .and_then(|bot| self.assignment_binding(room, bot));
        match binding {
            Ok(binding) => {
                let live = self.main_turns.get_mut(&key).unwrap();
                live.peers.insert(bot_id, binding.clone());
                live.rebind_pending(BoundTask {
                    id: task_id.to_owned(),
                    binding,
                });
            }
            Err(error) => {
                self.record_dispatch_problem(&key, task_id, None, &format!("{error:#}"), cx)
            }
        }
        self.finish_manual_retry(&key, window, cx)?;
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
        let binding = self.assignment_binding(room, bot)?;
        let (key, ()) = self.activate_task_round(
            room,
            task_id,
            |store| {
                store.reassign_task(room, task_id, bot_id)?;
                store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == room)
                    .unwrap()
                    .bind_queued(task_id, &binding)
            },
            cx,
        )?;
        let live = self.main_turns.get_mut(&key).unwrap();
        live.pending.retain(|task| task.id != task_id);
        live.connecting
            .retain(|_, waiting| waiting.task.id != task_id);
        live.retrying.retain(|_, task| task.id != task_id);
        live.peers.insert(bot_id.to_owned(), binding.clone());
        live.pending.push_back(BoundTask {
            id: task_id.to_owned(),
            binding,
        });
        self.finish_manual_retry(&key, window, cx)?;
        self.sync_bot_notices(window, cx);
        Ok(())
    }

    fn finish_manual_retry(
        &mut self,
        key: &TurnKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if self
            .main_turns
            .get(key)
            .is_some_and(|l| matches!(l.phase, Phase::Held))
        {
            self.resume_bot_schedule(key, window, cx)?;
        } else {
            self.settle_bot_round(key, window, cx);
        }
        Ok(())
    }

    pub(super) fn cancel_waiting_bot_task(
        &mut self,
        room: &str,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let owned_here = self.has_live_bot_round(room);
        let key = self.change_bot_store(
            |store| {
                let thread = store
                    .conversations
                    .iter()
                    .find(|r| r.id == room && !r.archived)
                    .context("会话已不存在或已归档。")?;
                ensure!(
                    owned_here || !BotStore::room_is_running(thread),
                    "该会话正在另一窗口运行。"
                );
                let task = thread.task(task_id).context("任务已不存在。")?;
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
            live.retrying.retain(|_, task| task.id != task_id);
            if !matches!(live.phase, Phase::Held) {
                live.phase = Phase::Ready;
            }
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
        live.phase = Phase::Ready;
        let runs: Vec<_> = live.active.iter().cloned().collect();
        live.pending.clear();
        live.retrying.clear();
        live.connecting.clear();
        if let Some(thread) = self
            .bot_store
            .conversations
            .iter_mut()
            .find(|r| r.id == key.room)
        {
            thread.request_turn_stop(&key.turn);
        }
        if runs.is_empty() {
            self.finish_main_turn(
                key,
                BotRunStatus::Cancelled,
                "已停止本轮对话".into(),
                String::new(),
                cx,
            );
        } else {
            // A failed checkpoint must not prevent an explicit user stop.
            self.save_bot_progress(cx);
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
        if status == BotRunStatus::Interrupted {
            if let Some(thread) = self
                .bot_store
                .conversations
                .iter_mut()
                .find(|r| r.id == room)
            {
                for task in thread
                    .tasks
                    .iter_mut()
                    .filter(|t| t.turn_id == key.turn && t.status == TaskStatus::Queued)
                {
                    std::sync::Arc::make_mut(task).interrupt(&detail);
                }
            }
        } else if status != BotRunStatus::Succeeded {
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
                let _ = self.bot_store.cancel_waiting_task(room, &id);
            }
        }
        if let Some(turn) = self
            .bot_store
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .and_then(|r| r.turn_mut(&key.turn))
        {
            turn.complete_coordinator_decision(None);
            turn.status = status;
            turn.finished_at = Some(crate::config::sync_time());
            turn.detail = detail;
            turn.reply = reply;
            self.save_bot_progress(cx);
        }
        cx.notify();
    }

    fn finish_coordinator_reply(
        &mut self,
        key: &TurnKey,
        status: BotRunStatus,
        detail: String,
        reply: String,
        engine: LocalEngine,
        cx: &mut Context<Self>,
    ) {
        let usage = engine.usage_snapshot();
        let saved = self.change_bot_store(
            |store| {
                store.complete_coordinator_reply(
                    &key.room,
                    &key.turn,
                    status,
                    detail.clone(),
                    reply.clone(),
                    usage.clone(),
                    engine.native_thread.clone(),
                )?;
                if let Some(room) = store
                    .conversations
                    .iter_mut()
                    .find(|room| room.id == key.room)
                {
                    engine.remember_history_location(room, &key.turn);
                    if let Some(turn) = room.turn_mut(&key.turn) {
                        turn.complete_coordinator_decision(None);
                    }
                }
                Ok(())
            },
            cx,
        );
        match saved {
            Ok(()) => {
                self.main_turns.remove(key);
            }
            Err(error) => {
                // Keep the reply available in the window if the checkpoint
                // failed. Ordinary saving can still persist it, with no binding.
                if let Some(room) = self
                    .bot_store
                    .conversations
                    .iter_mut()
                    .find(|room| room.id == key.room)
                {
                    engine.remember_history_location(room, &key.turn);
                    room.last_coordinator_usage = Some(usage);
                }
                self.finish_main_turn(key, status, detail, reply, cx);
                self.bot_problem = Some(format!("无法保存主助手续聊状态：{error:#}"));
                cx.notify();
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SettledRound {
    Busy,
    Waiting,
    Review,
    Unconfirmed,
    Recoverable,
    Blocked,
    Cancelled,
    Complete,
    Coordinate,
}

fn settled_round(
    thread: &crate::bot::BotConversation,
    live: &LiveTurn,
    turn: &str,
) -> SettledRound {
    if live.stopping
        || !live.active.is_empty()
        || !live.connecting.is_empty()
        || !live.retrying.is_empty()
        || !matches!(live.phase, Phase::Ready)
    {
        return SettledRound::Busy;
    }
    if thread
        .tasks
        .iter()
        .any(|t| t.turn_id == turn && t.withdrawn.is_some() && t.status == TaskStatus::Interrupted)
    {
        return SettledRound::Unconfirmed;
    }
    if thread
        .tasks
        .iter()
        .any(|task| task.turn_id == turn && task.status == TaskStatus::WaitingUser)
    {
        return SettledRound::Waiting;
    }
    if thread
        .tasks
        .iter()
        .any(|task| task.turn_id == turn && task.restorable())
    {
        return SettledRound::Recoverable;
    }
    if thread.tasks.iter().any(|task| {
        task.turn_id == turn
            && task.withdrawn.is_none()
            && matches!(task.status, TaskStatus::Failed | TaskStatus::Interrupted)
    }) {
        return SettledRound::Review;
    }
    if thread.tasks.iter().any(|task| {
        task.turn_id == turn && task.status == TaskStatus::Cancelled && task.withdrawn.is_none()
    }) {
        return SettledRound::Cancelled;
    }
    if !live.pending.is_empty() {
        return SettledRound::Blocked;
    }
    if live.mentions.len() == 1 || live.broadcast {
        SettledRound::Complete
    } else {
        SettledRound::Coordinate
    }
}

fn coordinator_reply_outcome(label: &str, failure_review: bool) -> (BotRunStatus, String) {
    if failure_review {
        (
            BotRunStatus::Failed,
            "主助手复盘后结束本轮，任务未全部完成。".into(),
        )
    } else {
        (BotRunStatus::Succeeded, format!("{label} · 已完成"))
    }
}

fn record_dispatch_failure(
    store: &mut BotStore,
    room: &str,
    task: &str,
    reason: &str,
    reconnect: Option<(&str, &str)>,
) -> Result<()> {
    ensure!(
        store.finish_task(room, task, TaskStatus::Failed, Some(reason.to_owned())),
        "待执行任务已变化。"
    );
    if let Some((id, host)) = reconnect {
        store.connection_question(room, task, reason, id, host)?;
    }
    if reason.contains("助手已不存在")
        || reason.contains("助手不在当前会话")
        || reason.contains("任务不可接收")
    {
        let _ = store.auto_reassign_failed_task(room, task, reason);
    }
    Ok(())
}

fn validate_coordinator_retry(
    thread: &crate::bot::BotConversation,
    live: &LiveTurn,
    key: &TurnKey,
    task_id: &str,
    binding: &str,
    taken_over: bool,
) -> Result<BoundTask> {
    ensure!(thread.id == key.room && !thread.archived, "会话已变化。");
    ensure!(
        thread
            .turns
            .iter()
            .any(|turn| turn.id == key.turn && turn.status.is_running()),
        "本轮已结束，不能自动重试。"
    );
    ensure!(
        settled_round(thread, live, &key.turn) == SettledRound::Review,
        "本轮状态已变化，不能自动重试。"
    );
    let task = thread.task(task_id).context("重试任务已不存在。")?;
    ensure!(
        task.turn_id == key.turn && task.status == TaskStatus::Failed,
        "只能自动重试本轮已确认失败的任务。"
    );
    ensure!(!taken_over, "此任务正在等待接管或已在接管终端中。");
    ensure!(
        !live.pending.iter().any(|task| task.id == task_id)
            && !live
                .connecting
                .values()
                .any(|waiting| waiting.task.id == task_id)
            && !live.retrying.values().any(|task| task.id == task_id),
        "此任务已排队，不能重复重试。"
    );
    ensure!(
        live.peers
            .get(&task.bot_id)
            .is_some_and(|original| original == binding),
        "助手的原执行配置已变化，不能自动重试。"
    );
    if let Some(run_id) = task.run_id.as_deref() {
        let run = thread
            .runs
            .iter()
            .find(|run| run.id == run_id)
            .context("任务的执行结果未知，不能自动重试。")?;
        ensure!(
            run.task_id.as_deref() == Some(task_id)
                && run.turn_id.as_deref() == Some(key.turn.as_str())
                && run.bot_id == task.bot_id
                && matches!(run.status, BotRunStatus::Failed | BotRunStatus::Succeeded)
                && !live.active.contains(run_id),
            "任务的执行结果未知或尚未退出，不能自动重试。"
        );
    }
    Ok(BoundTask {
        id: task_id.to_owned(),
        binding: binding.to_owned(),
    })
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
        let id = store.enqueue_planned(&key.room, &key.turn, item)?;
        store.set_task_dependencies(&key.room, &id, dependencies)?;
        ids.push(id);
    }
    Ok(ids)
}

fn next_offline_host<'a>(
    source: Option<&'a str>,
    worker: &'a str,
    online: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    source
        .into_iter()
        .chain(std::iter::once(worker))
        .find(|profile| !crate::bot::on_device(profile) && !online(profile))
}

fn is_runnable(thread: &crate::bot::BotConversation, bound: &BoundTask) -> bool {
    thread
        .task(&bound.id)
        .is_some_and(|task| thread.ready_to_start(task))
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
    #[test]
    fn worker_preparation_connects_both_ssh_targets_before_dispatch() {
        assert_eq!(
            next_offline_host(Some("project"), "worker", |_| false),
            Some("project")
        );
        assert_eq!(
            next_offline_host(Some("project"), "worker", |p| p == "project"),
            Some("worker")
        );
        assert_eq!(
            next_offline_host(Some("project"), LOCAL_PROFILE, |_| true),
            None
        );
        assert_eq!(
            next_offline_host(Some("wsl:Ubuntu"), LOCAL_PROFILE, |_| false),
            None
        );
    }

    fn pending(ids: &[&str]) -> VecDeque<BoundTask> {
        ids.iter()
            .map(|id| BoundTask {
                id: (*id).into(),
                binding: String::new(),
            })
            .collect()
    }

    fn round_fixture(
        tasks: Vec<serde_json::Value>,
    ) -> (crate::bot::BotConversation, LiveTurn, TurnKey) {
        let room = serde_json::from_value(json!({
            "id":"room", "title":"fixture", "tasks":tasks,
            "turns":[{"id":"round", "prompt":"work", "status":"running", "started_at":1}]
        }))
        .unwrap();
        let live = LiveTurn {
            coordinator_override: None,
            text: "work".into(),
            model: None,
            mentions: vec!["one".into()],
            broadcast: false,
            peers: HashMap::from([
                ("one".into(), "original".into()),
                ("two".into(), "peer".into()),
            ]),
            pending: VecDeque::new(),
            connecting: HashMap::new(),
            retrying: HashMap::new(),
            active: HashSet::new(),
            stopping: false,
            phase: Phase::Ready,
        };
        (room, live, TurnKey::new("room", "round"))
    }

    #[test]
    fn ordinary_dispatch_failure_goes_to_review_but_ssh_reconnect_waits_for_user() -> Result<()> {
        let (room, mut live, key) = round_fixture(vec![
            task("a", "one", "queued", &[]),
            task("dependent", "two", "queued", &["a"]),
        ]);
        live.pending = pending(&["dependent"]);
        let mut store = BotStore::default();
        store.conversations.push(room);
        record_dispatch_failure(&mut store, &key.room, "a", "CLI executable missing", None)?;
        let room = &store.conversations[0];
        assert_eq!(room.task("a").unwrap().status, TaskStatus::Failed);
        assert!(room.task("a").unwrap().question.is_none());
        assert_eq!(settled_round(room, &live, &key.turn), SettledRound::Review);

        let (room, live, key) = round_fixture(vec![task("a", "one", "queued", &[])]);
        store.conversations = vec![room];
        record_dispatch_failure(
            &mut store,
            &key.room,
            "a",
            "SSH password required",
            Some(("ssh-host", "Host")),
        )?;
        let room = &store.conversations[0];
        assert_eq!(room.task("a").unwrap().status, TaskStatus::WaitingUser);
        assert_eq!(
            room.task("a")
                .unwrap()
                .question
                .as_ref()
                .unwrap()
                .connect_profile
                .as_deref(),
            Some("ssh-host")
        );
        assert_eq!(settled_round(room, &live, &key.turn), SettledRound::Waiting);
        Ok(())
    }

    #[test]
    fn failure_review_waits_for_workers_and_questions_and_precedes_direct_completion() {
        let (mut room, mut live, key) = round_fixture(vec![
            task("a", "one", "failed", &[]),
            task("peer", "two", "running", &[]),
        ]);
        live.active.insert("peer-run".into());
        assert_eq!(settled_round(&room, &live, &key.turn), SettledRound::Busy);
        live.active.clear();
        std::sync::Arc::make_mut(&mut room.tasks[1]).status = TaskStatus::WaitingUser;
        assert_eq!(
            settled_round(&room, &live, &key.turn),
            SettledRound::Waiting
        );
        std::sync::Arc::make_mut(&mut room.tasks[1]).status = TaskStatus::Cancelled;
        assert_eq!(settled_round(&room, &live, &key.turn), SettledRound::Review);
        live.broadcast = true;
        assert_eq!(settled_round(&room, &live, &key.turn), SettledRound::Review);
        std::sync::Arc::make_mut(&mut room.tasks[0]).status = TaskStatus::Succeeded;
        assert_eq!(
            settled_round(&room, &live, &key.turn),
            SettledRound::Cancelled
        );
        std::sync::Arc::make_mut(&mut room.tasks[1]).status = TaskStatus::Succeeded;
        assert_eq!(
            settled_round(&room, &live, &key.turn),
            SettledRound::Complete
        );
        live.mentions.clear();
        live.broadcast = false;
        assert_eq!(
            settled_round(&room, &live, &key.turn),
            SettledRound::Coordinate
        );
    }

    #[test]
    fn automatic_retry_admission_rejects_changed_bindings_duplicates_takeover_and_uncertain_runs() {
        let (mut room, mut live, key) = round_fixture(vec![task("a", "one", "failed", &[])]);
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", false).is_ok());
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "changed", false).is_err());
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", true).is_err());
        let other = TurnKey::new("room", "another-turn");
        assert!(validate_coordinator_retry(&room, &live, &other, "a", "original", false).is_err());
        live.pending = pending(&["a"]);
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", false).is_err());
        live.pending.clear();
        std::sync::Arc::make_mut(&mut room.tasks[0]).run_id = Some("unknown".into());
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", false).is_err());
        room.runs.push(std::sync::Arc::new(
            serde_json::from_value(json!({
                "id":"unknown", "bot_id":"one", "bot_name":"One", "prompt":"work",
                "status":"interrupted", "started_at":1, "task_id":"a", "turn_id":"round"
            }))
            .unwrap(),
        ));
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", false).is_err());
        std::sync::Arc::make_mut(&mut room.runs[0]).status = BotRunStatus::Failed;
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", false).is_ok());
        // A confirmed clean exit can still leave a failed task when the worker
        // reported a blocker or a later continuation failed before launch.
        std::sync::Arc::make_mut(&mut room.runs[0]).status = BotRunStatus::Succeeded;
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", false).is_ok());
        std::sync::Arc::make_mut(&mut room.runs[0]).status = BotRunStatus::Cancelled;
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", false).is_err());
        std::sync::Arc::make_mut(&mut room.tasks[0]).status = TaskStatus::Interrupted;
        assert!(validate_coordinator_retry(&room, &live, &key, "a", "original", false).is_err());
    }

    #[test]
    fn delayed_retry_does_not_block_independent_work_and_ignores_stale_tickets() {
        let (room, mut live, key) = round_fixture(vec![
            task("a", "one", "queued", &[]),
            task("dependent", "two", "queued", &["a"]),
            task("independent", "two", "queued", &[]),
        ]);
        live.pending = pending(&["dependent", "independent"]);
        live.retrying.insert(
            42,
            BoundTask {
                id: "a".into(),
                binding: "original".into(),
            },
        );
        assert_eq!(next_runnable(&room, &live.pending, 0), Some(1));
        assert_eq!(settled_round(&room, &live, &key.turn), SettledRound::Busy);
        assert!(live.take_retry(41).is_none());
        live.stopping = true;
        assert!(live.take_retry(42).is_none());
        live.stopping = false;
        let retry = live.take_retry(42).unwrap();
        assert!(live.take_retry(42).is_none());
        live.pending.push_back(retry);
        live.pending.remove(1);
        assert_eq!(next_runnable(&room, &live.pending, 0), Some(1));
    }

    #[test]
    fn handoff_arbitration_rebinds_one_pending_task_and_retires_its_launch_ticket() {
        let (_, mut live, _) = round_fixture(vec![task("child", "two", "queued", &[])]);
        live.pending = pending(&["child", "independent"]);
        live.connecting.insert(
            10,
            WaitingAssignment {
                task: live.pending[0].clone(),
                wait: AssignmentWait::Checking,
            },
        );
        live.retrying.insert(11, live.pending[0].clone());
        live.rebind_pending(BoundTask {
            id: "child".into(),
            binding: "reviewer".into(),
        });
        assert_eq!(live.pending.len(), 2);
        assert_eq!(live.pending[0].binding, "reviewer");
        assert_eq!(live.pending[1].id, "independent");
        assert!(live.connecting.is_empty());
        assert!(live.retrying.is_empty());
    }

    #[test]
    fn steering_invalidates_ssh_tickets_and_drains_only_withdrawn_work() -> Result<()> {
        let (mut room, mut live, key) = round_fixture(vec![
            task("remote", "one", "queued", &[]),
            task("backoff", "one", "queued", &[]),
            task("waiting", "two", "queued", &["remote"]),
            task("kept", "two", "queued", &[]),
            task("running", "one", "running", &[]),
        ]);
        std::sync::Arc::make_mut(&mut room.tasks[4]).run_id = Some("active".into());
        live.active.insert("active".into());
        live.connecting.insert(
            7,
            WaitingAssignment {
                task: pending(&["remote"]).pop_front().unwrap(),
                wait: AssignmentWait::Connection("ssh".into()),
            },
        );
        live.retrying
            .insert(8, pending(&["backoff"]).pop_front().unwrap());
        live.pending = pending(&["waiting", "kept"]);
        room.turn_mut(&key.turn)
            .unwrap()
            .steer("Retain only the second worker")?;
        live.recall_connections();
        assert!(live.connecting.is_empty());
        assert!(room.dispatch_paused(&key.turn));
        live.phase = Phase::Held;
        assert_eq!(settled_round(&room, &live, &key.turn), SettledRound::Busy);
        room.withdraw_tasks(
            &key.turn,
            &["backoff".into(), "remote".into(), "running".into()],
            "replaced",
        )?;
        assert_eq!(live.reconcile_withdrawals(&room, &key.turn), vec!["active"]);
        assert!(live.take_retry(8).is_none());
        assert_eq!(live.pending.len(), 1);
        assert_eq!(live.pending[0].id, "kept");
        room.turn_mut(&key.turn).unwrap().events.push(TurnEvent {
            proposal_id: None,
            at: 2,
            kind: TurnEventKind::Revision,
            message: "keep".into(),
            task_id: None,
        });
        live.phase = Phase::Ready;
        assert!(room.dispatch_paused(&key.turn));
        live.active.clear();
        std::sync::Arc::make_mut(&mut room.tasks[4]).status = TaskStatus::Interrupted;
        assert_eq!(
            settled_round(&room, &live, &key.turn),
            SettledRound::Unconfirmed
        );
        std::sync::Arc::make_mut(&mut room.tasks[4]).status = TaskStatus::Cancelled;
        assert!(!room.dispatch_paused(&key.turn));
        live.pending.clear();
        std::sync::Arc::make_mut(&mut room.tasks[3]).status = TaskStatus::Succeeded;
        assert_eq!(
            settled_round(&room, &live, &key.turn),
            SettledRound::Complete
        );
        live.mentions.clear();
        assert_eq!(
            settled_round(&room, &live, &key.turn),
            SettledRound::Coordinate
        );
        Ok(())
    }

    #[test]
    fn queue_recovery_validates_the_entire_graph_before_releasing_any_work() -> Result<()> {
        let (mut room, mut live, key) = round_fixture(vec![
            task("first", "one", "queued", &[]),
            task("next", "two", "queued", &["first"]),
            task("unknown", "two", "interrupted", &[]),
        ]);
        room.members = vec!["one".into(), "two".into()];
        room.bind_queued("first", "original")?;
        room.bind_queued("next", "peer")?;
        for row in &mut room.tasks[..2] {
            std::sync::Arc::make_mut(row).interrupt("restart");
        }
        std::sync::Arc::make_mut(&mut room.tasks[2]).run_id = Some("old".into());
        assert!(revision::restore_queue(&mut room, &key.turn, &live.peers).is_err());
        assert!(room.tasks[0].restorable());
        std::sync::Arc::make_mut(&mut room.tasks[2]).status = TaskStatus::Succeeded;
        live.peers.insert("two".into(), "changed".into());
        assert!(revision::restore_queue(&mut room, &key.turn, &live.peers).is_err());
        assert!(room.tasks[0].restorable());
        live.peers.insert("two".into(), "peer".into());
        live.pending
            .extend(revision::restore_queue(&mut room, &key.turn, &live.peers)?);
        assert!(revision::restore_queue(&mut room, &key.turn, &live.peers).is_err());
        assert_eq!(next_runnable(&room, &live.pending, 0), Some(0));
        live.pending.pop_front();
        assert_eq!(next_runnable(&room, &live.pending, 0), None);
        std::sync::Arc::make_mut(&mut room.tasks[0]).status = TaskStatus::Succeeded;
        assert_eq!(next_runnable(&room, &live.pending, 0), Some(0));
        Ok(())
    }

    #[test]
    fn stale_planning_results_are_ignored_and_failure_review_reply_cannot_succeed() {
        let (_, mut live, _) = round_fixture(Vec::new());
        let (cancel, _cancelled) = oneshot::channel();
        live.phase = Phase::Backoff {
            ticket: 42,
            retry: Default::default(),
        };
        assert!(live.take_decision_retry(43).is_none());
        assert!(live.take_decision_retry(42).is_some());
        assert!(live.take_decision_retry(42).is_none());
        live.phase = Phase::Backoff {
            ticket: 43,
            retry: Default::default(),
        };
        live.stopping = true;
        assert!(live.take_decision_retry(43).is_none());
        live.stopping = false;
        live.phase = Phase::Planning {
            retry: Default::default(),
            attempt: 7,
            _cancel: cancel,
            bindings: HashMap::new(),
            reply: String::new(),
            failure_review: true,
            revision_stamp: (0, 0),
        };
        assert!(!live.is_planning(6));
        assert!(live.take_decision_retry(43).is_none());
        assert!(live.is_planning(7));
        live.stopping = true;
        assert!(!live.is_planning(7));
        live.stopping = false;
        live.phase = Phase::Ready;
        assert!(!live.is_planning(7));
        assert_eq!(
            coordinator_reply_outcome("CLI", true).0,
            BotRunStatus::Failed
        );
        assert_eq!(
            coordinator_reply_outcome("CLI", false).0,
            BotRunStatus::Succeeded
        );
    }

    #[test]
    fn admitted_retry_reuses_task_then_unblocks_original_dependency() -> Result<()> {
        let mut store = BotStore::default();
        let bot: BotDefinition = serde_json::from_value(json!({
            "id":"", "name":"Worker", "profile_id":LOCAL_PROFILE, "working_dir":"~"
        }))?;
        let bot_id = store.save_definition(bot)?;
        let room_id = store.create_conversation("fixture")?;
        let (fixture, mut live, _) = round_fixture(Vec::new());
        store.conversations[0].turns = fixture.turns;
        store.conversations[0].members = vec![bot_id.clone()];
        live.peers = HashMap::from([(bot_id.clone(), "original".into())]);
        let key = TurnKey::new(&room_id, "round");
        let assignments = vec![
            PlannedAssignment {
                work_paths: Default::default(),
                bot_id: bot_id.clone(),
                task: "first".into(),
                model: None,
                depends_on: vec![],
                lane: crate::bot::board::TaskLane::Default,
                resource: None,
            },
            PlannedAssignment {
                work_paths: Default::default(),
                bot_id,
                task: "then".into(),
                model: None,
                depends_on: vec![0],
                lane: crate::bot::board::TaskLane::Default,
                resource: None,
            },
        ];
        let ids = enqueue_plan_tasks(&mut store, &key, &assignments)?;
        live.pending = pending(&[&ids[1]]);
        record_dispatch_failure(
            &mut store,
            &room_id,
            &ids[0],
            "temporary local launch error",
            None,
        )?;
        let bound = validate_coordinator_retry(
            &store.conversations[0],
            &live,
            &key,
            &ids[0],
            "original",
            false,
        )?;
        store.retry_task_by_coordinator(
            &room_id,
            &key.turn,
            &ids[0],
            "Verify partial work, then retry the local launch",
        )?;
        assert_eq!(store.conversations[0].tasks.len(), 2);
        assert_eq!(
            store.conversations[0]
                .task(&ids[0])
                .unwrap()
                .coordinator_retries
                .len(),
            1
        );
        live.pending.push_back(bound);
        assert_eq!(
            next_runnable(&store.conversations[0], &live.pending, 0),
            Some(1)
        );
        live.pending.remove(1);
        let invocation = store.begin_task(&room_id, &ids[0], None)?;
        assert!(store.finish_run(&room_id, &invocation.run_id, BotRunStatus::Succeeded, None));
        assert_eq!(
            next_runnable(&store.conversations[0], &live.pending, 0),
            Some(0)
        );
        assert!(store.conversations[0].failure_review(&key.turn).is_none());
        Ok(())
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
                work_paths: Default::default(),
                bot_id: bot_id.clone(),
                task: format!("Review item {index}"),
                model: None,
                depends_on: if index == 16 { vec![0, 15] } else { Vec::new() },
                lane: crate::bot::board::TaskLane::Default,
                resource: None,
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
        let project = tempfile::tempdir()?;
        let task_dir = project.path().join("任务 target");
        std::fs::create_dir(&task_dir)?;
        for file in ["first.txt", "second.txt"] {
            std::fs::write(task_dir.join(file), "project marker")?;
        }
        let skill = dir.path().join(".agents/skills/example");
        std::fs::create_dir_all(&skill)?;
        std::fs::write(skill.join("SKILL.md"), "assistant marker")?;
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
  const records = input.split('\n').filter(line=>line.startsWith('{')).map(JSON.parse);
  const work = records.find(r=>r.kind==='execution_workspace');
  if (!work || fs.realpathSync(work.working_directory)!==fs.realpathSync(process.cwd())) process.exit(6);
  if (work.target_machine || work.task_directory===work.working_directory) process.exit(7);
  if (fs.readFileSync('.agents/skills/example/SKILL.md','utf8')!=='assistant marker') process.exit(8);
  if (work.work_paths.length!==1 || fs.readFileSync(require('path').join(work.project_root, work.work_paths[0]),'utf8')!=='project marker') process.exit(9);
  const id = index >= 0 ? args[index + 1] : records.find(r=>r.kind==='task_context').your_task_id;
  if (index >= 0) {
    if (!work.scope_updates_allowed) process.exit(10);
    let text = 'continued';
    if (work.write_paths.length) {
      if (!input.includes('yes')) process.exit(3);
      const change = {type:'update_scope',task_id:id,read_paths:work.write_paths,write_paths:[]};
      text = 'CAPTERM_ACTION ' + JSON.stringify(change);
    } else if (work.read_paths[0] !== work.work_paths[0]) {
      process.exit(11);
    }
    console.log(JSON.stringify({type:'thread.started',thread_id:id}));
    console.log(JSON.stringify({type:'item.completed',item:{type:'agent_message',text}}));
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
        let project_id = store.create_project(
            "test",
            LOCAL_PROFILE,
            project.path().to_str().unwrap(),
            Default::default(),
        )?;
        let room = store.create_conversation_in_project(&project_id, "fixture")?;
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
            let bot: BotDefinition = serde_json::from_value(
                json!({"id":"","name":name,"profile_id":LOCAL_PROFILE,
                "working_dir":cwd,"workspace_mode":"project_subdirectory","project_subdirectory":"任务 target","cli":"codex","executable":executable}),
            )?;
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
        for (bot, name) in bots.iter().zip(["first", "second"]) {
            let request = format!("fixture\nwork_paths=[\"任务 target/{name}.txt\"]");
            let id = store.enqueue_task(&room, &turn, bot, &request, None, TaskCaller::User)?;
            let thread = &store.conversations[0];
            let checked =
                crate::bot::launch::LaunchSpec::new(&store, thread, thread.task(&id).unwrap())?
                    .check(None, None)
                    .await?;
            assert!(!checked.workspace.work_paths.is_empty());
            assert!(thread.runs.iter().all(|r| {
                !checked
                    .workspace
                    .conflicts_with(r.workspace.as_ref().unwrap())
            }));
            let invocation = store.begin_bound_task(&room, &id, None, &checked)?;
            task_ids.push(id);
            invocations.push(invocation);
        }
        async fn execute(
            invocation: crate::bot::BotInvocation,
        ) -> anyhow::Result<(String, Vec<u8>)> {
            let output = Arc::new(Mutex::new(Vec::new()));
            let capture = output.clone();
            let (_cancel, cancelled) = tokio::sync::oneshot::channel();
            let result = crate::bot::worker::run_local(
                BotCli::Codex,
                &invocation.cli_dir,
                invocation.native,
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
        let (a, b) = tokio::join!(execute(a), execute(b));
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
        let thread = &store.conversations[0];
        let checked = crate::bot::launch::LaunchSpec::new(
            &store,
            thread,
            thread.task(&task_ids[0]).unwrap(),
        )?
        .check(None, None)
        .await?;
        let resumed = store.begin_bound_task(&room, &task_ids[0], None, &checked)?;
        assert!(
            resumed
                .native
                .args
                .windows(2)
                .any(|pair| pair == ["resume", &task_ids[0]])
        );
        let (run_id, output) = execute(resumed).await?;
        let mut parser = BotOutputParser::new(BotCli::Codex);
        let run = store.run_mut(&room, &run_id).unwrap();
        parser.stdout(run, &output);
        parser.finish(run);
        assert_eq!(run.native_session_id(), Some(task_ids[0].as_str()));
        let actions = parser.take_actions();
        assert!(matches!(
            actions.as_slice(),
            [WorkerAction::UpdateScope { .. }]
        ));
        assert_eq!(
            store.apply_worker_action(&room, &run_id, &actions[0])?,
            WorkerActionEffect::Refresh(task_ids[0].clone())
        );
        store.finish_run(&room, &run_id, BotRunStatus::Succeeded, None);
        let thread = &store.conversations[0];
        let task = thread.task(&task_ids[0]).unwrap();
        assert_eq!(task.status, TaskStatus::Queued);
        let checked = crate::bot::launch::LaunchSpec::new(&store, thread, task)?
            .check(None, None)
            .await?;
        assert!(checked.workspace.work_paths.writes().is_empty());
        let resumed = store.begin_bound_task(&room, &task_ids[0], None, &checked)?;
        let (run_id, output) = execute(resumed).await?;
        let mut parser = BotOutputParser::new(BotCli::Codex);
        let run = store.run_mut(&room, &run_id).unwrap();
        parser.stdout(run, &output);
        parser.finish(run);
        assert_eq!(run.native_session_id(), Some(task_ids[0].as_str()));
        assert!(run.output.contains("continued") && parser.take_actions().is_empty());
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
