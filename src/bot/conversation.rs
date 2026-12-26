use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{BotConversation, BotDefinition, BotRun, BotRunStatus, excerpt_head, excerpt_tail};

mod coordinator_checkpoint;

pub(super) const FALLBACK_HISTORY_BYTES: usize = 40 * 1024;
const TASK_RESULT_SUMMARY_BYTES: usize = 2048;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MainTurn {
    pub id: String,
    pub prompt: String,
    pub model: Option<String>,
    pub status: BotRunStatus,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub reply: String,
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<TurnEvent>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TurnEventKind {
    #[default]
    System,
    Plan,
    Steering,
    HandoffConflict,
    Revision,
    Stop,
    CoordinatorPending,
    CoordinatorPaused,
    CoordinatorUnconfirmed,
    CoordinatorResolved,
    ProjectRules,
    RulesChanged,
    ScopeRejected,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TurnEvent {
    #[serde(default)]
    pub kind: TurnEventKind,
    pub at: u64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_id: Option<String>,
}

impl MainTurn {
    pub(crate) fn allows_acknowledgement(&self) -> bool {
        !self.status.is_running()
            || self.coordinator_checkpoint().is_some_and(|event| {
                matches!(
                    event.kind,
                    TurnEventKind::CoordinatorPaused | TurnEventKind::CoordinatorUnconfirmed
                )
            })
    }

    fn pending_changes(&self) -> impl Iterator<Item = &TurnEvent> {
        self.events
            .iter()
            .rev()
            .take_while(|e| !matches!(e.kind, TurnEventKind::Revision | TurnEventKind::Stop))
    }

    // Only a coordinator revision or an explicit stop consumes a conflict.
    // An interjection changes user scope but must not erase a pending dispute.
    pub(crate) fn pending_handoff_conflicts(&self) -> impl Iterator<Item = &TurnEvent> {
        self.pending_changes()
            .filter(|e| e.kind == TurnEventKind::HandoffConflict)
    }

    pub(crate) fn user_revision_pending(&self) -> bool {
        self.pending_changes().any(|e| {
            matches!(
                e.kind,
                TurnEventKind::Steering
                    | TurnEventKind::RulesChanged
                    | TurnEventKind::ScopeRejected
            )
        })
    }

    pub(crate) fn revision_pending(&self) -> bool {
        self.user_revision_pending() || self.pending_handoff_conflicts().next().is_some()
    }

    pub(crate) fn rejected_scope(&self) -> Option<&TurnEvent> {
        self.pending_changes()
            .find(|event| event.kind == TurnEventKind::ScopeRejected)
    }

    pub(crate) fn request_version(&self) -> usize {
        self.events
            .iter()
            .filter(|e| {
                matches!(
                    e.kind,
                    TurnEventKind::Steering | TurnEventKind::RulesChanged
                )
            })
            .count()
    }

    pub(crate) fn has_steering(&self) -> bool {
        self.events
            .iter()
            .any(|e| e.kind == TurnEventKind::Steering)
    }

    pub(crate) fn effective_request(&self) -> String {
        let mut request = self.prompt.clone();
        for event in self
            .events
            .iter()
            .filter(|e| e.kind == TurnEventKind::Steering)
        {
            request.push_str("\n\n[User update · takes priority over earlier instructions]\n");
            request.push_str(&event.message);
        }
        request
    }

    pub(crate) fn steer(&mut self, instruction: &str) -> Result<String> {
        ensure!(self.status.is_running(), "本轮已结束。");
        super::validate_prompt(instruction)?;
        self.events.push(TurnEvent {
            proposal_id: None,
            kind: TurnEventKind::Steering,
            at: crate::config::sync_time(),
            message: instruction.trim().to_owned(),
            task_id: None,
        });
        let updated = self.effective_request();
        if let Err(error) = super::validate_prompt(&updated) {
            self.events.pop();
            return Err(error.context("含插话的完整请求过长，请新开一轮"));
        }
        self.detail = "主助手正在根据插话调整计划…".into();
        Ok(updated)
    }

    pub(crate) fn record_event(&mut self, message: String, task_id: Option<String>) {
        self.events.push(TurnEvent {
            proposal_id: None,
            kind: TurnEventKind::System,
            at: crate::config::sync_time(),
            message,
            task_id,
        });
    }
}

pub(crate) struct AddressedMessage {
    pub text: String,
    pub model: Option<String>,
    pub assistants: Vec<String>,
    pub everyone: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModelRecipient {
    Coordinator,
    Assistant(String),
    MultipleAssistants,
}

impl ModelRecipient {
    pub(crate) fn for_message(
        room: Option<&BotConversation>,
        message: Option<&AddressedMessage>,
    ) -> Self {
        if let Some(id) = room.and_then(|room| room.direct_bot_id.as_ref()) {
            return Self::Assistant(id.clone());
        }
        match message {
            Some(message) if message.everyone => Self::MultipleAssistants,
            Some(message) => match message.assistants.as_slice() {
                [] => Self::Coordinator,
                [id] => Self::Assistant(id.clone()),
                _ => Self::MultipleAssistants,
            },
            None => Self::Coordinator,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct ConversationModels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coordinator: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    assistants: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    multiple_assistants: Option<String>,
}

impl ConversationModels {
    pub(super) fn is_empty(&self) -> bool {
        self.coordinator.is_none()
            && self.assistants.is_empty()
            && self.multiple_assistants.is_none()
    }
}

impl BotConversation {
    pub(crate) fn selected_model(&self, recipient: &ModelRecipient) -> Option<&str> {
        match recipient {
            ModelRecipient::Coordinator => self.models.coordinator.as_deref(),
            ModelRecipient::Assistant(id) => self.models.assistants.get(id).map(String::as_str),
            ModelRecipient::MultipleAssistants => self.models.multiple_assistants.as_deref(),
        }
    }

    pub(crate) fn set_selected_model(
        &mut self,
        recipient: &ModelRecipient,
        model: Option<String>,
    ) -> Result<()> {
        ensure!(!self.archived, "请先恢复已归档的会话。");
        if let Some(model) = &model {
            validate_model(model)?;
        }
        match recipient {
            ModelRecipient::Coordinator => self.models.coordinator = model,
            ModelRecipient::Assistant(id) => {
                if let Some(model) = model {
                    self.models.assistants.insert(id.clone(), model);
                } else {
                    self.models.assistants.remove(id);
                }
            }
            ModelRecipient::MultipleAssistants => self.models.multiple_assistants = model,
        }
        Ok(())
    }
}

impl super::BotStore {
    pub(crate) fn project_message(
        &self,
        room: Option<&BotConversation>,
        prompt: &str,
        model: Option<&str>,
    ) -> Result<AddressedMessage> {
        let project = room.map_or(&self.active_project_id, |r| &r.project_id);
        // Resolve the longest name first. A scoped-out name must not redirect
        // to a shorter global name or fall through to automatic dispatch.
        let message = parse_message(prompt, model, &self.bots)?;
        for id in &message.assistants {
            ensure!(
                self.bots_in_project(project).any(|bot| &bot.id == id),
                "当前项目中找不到提及的助手，请从助手列表选择。"
            );
        }
        Ok(message)
    }

    pub(crate) fn addressed_message(
        &self,
        room: &BotConversation,
        prompt: &str,
        model: Option<&str>,
    ) -> Result<AddressedMessage> {
        let mut message = self.project_message(Some(room), prompt, model)?;
        if message.model.is_none() {
            let recipient = ModelRecipient::for_message(Some(room), Some(&message));
            message.model = room.selected_model(&recipient).map(str::to_owned);
        }
        if room.direct_bot_id.is_some() {
            let bot = self
                .direct_bot(room)
                .context("此助手在当前项目中不可用。")?;
            ensure!(
                message.assistants.is_empty() || message.assistants == [bot.id.clone()],
                "私聊只能发送给当前助手。"
            );
            message.assistants = vec![bot.id.clone()];
        } else if message.everyone {
            let mut members = self.members(room).peekable();
            ensure!(members.peek().is_some(), "请先邀请助手加入会话。");
            for bot in members {
                if !message.assistants.contains(&bot.id) {
                    message.assistants.push(bot.id.clone());
                }
            }
        }
        Ok(message)
    }
}

pub(crate) fn mention(name: &str) -> String {
    if name
        .chars()
        .all(|c| c.is_alphanumeric() || "-_.".contains(c))
    {
        format!("@{name}")
    } else {
        format!(
            "@{}",
            serde_json::to_string(name).expect("serialize assistant name")
        )
    }
}

pub(crate) fn parse_message(
    prompt: &str,
    field_model: Option<&str>,
    bots: &[BotDefinition],
) -> Result<AddressedMessage> {
    let text = prompt.trim();
    ensure!(
        !text.is_empty() && text.len() <= 64 * 1024 && !text.contains('\0'),
        "请输入非空文本，消息上限为 64 KiB。"
    );
    let mut addressed = Vec::new();
    let mut everyone = false;
    let mut first_mention_end = None;
    let mut directive = None;
    let mut code_ticks = 0;
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();
        if ch == '`' {
            let count = rest.bytes().take_while(|b| *b == b'`').count();
            if code_ticks == 0 {
                code_ticks = count;
            } else if count == code_ticks {
                code_ticks = 0;
            }
            i += count;
            continue;
        }
        if code_ticks == 0 && rest.starts_with("[model=") {
            let end = rest.find(']').context("模型指令缺少 ]。")?;
            let value = &rest[7..end];
            validate_model(value)?;
            ensure!(
                directive.is_none(),
                "每条主对话消息只能使用一个 [model=…] 指令。"
            );
            directive = Some((i..i + end + 1, value));
            i += end + 1;
            continue;
        }
        if ch == '@'
            && code_ticks == 0
            && !text[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || "._-+\\/".contains(c))
        {
            let tail = &rest[1..];
            if let Some(remaining) = tail.strip_prefix("全体")
                && !remaining
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                everyone = true;
                i += "@全体".len();
                continue;
            }
            // Scoped package names such as @openai/codex are literal text.
            let token = tail
                .split(|c: char| !(c.is_ascii_alphanumeric() || "-_./".contains(c)))
                .next()
                .unwrap_or_default();
            if token.contains('/') {
                i += 1 + token.len();
                continue;
            }
            let (id, consumed) = if tail.starts_with('"') {
                let mut reader = serde_json::Deserializer::from_str(tail).into_iter::<String>();
                let name = reader
                    .next()
                    .context("请填写 @助手 名称。")?
                    .context("带空格的助手名称需要用双引号括起。")?;
                (named_bot(&name, bots)?.id.clone(), reader.byte_offset())
            } else {
                // Match the longest registered name first, including names in Chinese.
                let name = bots
                    .iter()
                    .filter_map(|bot| {
                        let prefix = name_prefix(tail, &bot.name)?;
                        let next = tail[prefix.len()..].chars().next();
                        (!next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                            .then_some(prefix)
                    })
                    .max_by_key(|name| name.len());
                if let Some(name) = name {
                    (named_bot(name, bots)?.id.clone(), name.len())
                } else if tail
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
                {
                    let name: String = tail
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || "-_.".contains(*c))
                        .take(48)
                        .collect();
                    bail!("找不到 @{name}，请从助手列表插入名称。");
                } else {
                    i += 1;
                    continue;
                }
            };
            if !addressed.contains(&id) {
                addressed.push(id);
            }
            i += 1 + consumed;
            first_mention_end.get_or_insert(i);
            continue;
        }
        i += ch.len_utf8();
    }
    let field = field_model.map(str::trim).filter(|name| !name.is_empty());
    if let Some(field) = field {
        validate_model(field)?;
    }
    let mut body = text.to_owned();
    let inline = directive.map(|(range, value)| {
        body.replace_range(range, "");
        value
    });
    ensure!(
        inline.is_none() || field.is_none() || inline == field,
        "消息指令与输入栏指定的模型不同。"
    );
    let body = body.trim();
    ensure!(!body.is_empty(), "请在模型指令后输入任务。");
    let natural_model = if addressed.len() == 1 && field.is_none() && inline.is_none() {
        direct_model(text).or_else(|| direct_model(&text[first_mention_end.unwrap()..]))
    } else {
        None
    };
    Ok(AddressedMessage {
        text: body.to_owned(),
        model: field.or(inline).or(natural_model).map(str::to_owned),
        assistants: addressed,
        everyone,
    })
}

// For an explicitly addressed assistant this common prefix can be resolved without
// starting a second CLI just to extract the model. Multi-assistant prose goes to the planner.
fn direct_model(text: &str) -> Option<&str> {
    static PREFIX: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?ix)^\s*[,，:：]?\s*(?:请\s*)?(?:(?:使用|指定|用)\s*模型\s*[:=：]?\s*|(?:use|using|with)\s+(?:the\s+)?model\s+)[`"']?([a-z0-9][a-z0-9_.@+:/\#-]{0,255})"#).unwrap()
    });
    PREFIX
        .captures(text)?
        .get(1)
        .map(|m| m.as_str().trim_end_matches('.'))
}

fn name_prefix<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    if text.starts_with(name) {
        return Some(&text[..name.len()]);
    }
    let mut lowered = String::new();
    let key = name.to_lowercase();
    for (index, ch) in text.char_indices() {
        lowered.extend(ch.to_lowercase());
        if lowered == key {
            return Some(&text[..index + ch.len_utf8()]);
        }
        if !key.starts_with(&lowered) {
            break;
        }
    }
    None
}

fn named_bot<'a>(name: &str, bots: &'a [BotDefinition]) -> Result<&'a BotDefinition> {
    let key = name.to_lowercase();
    let mut matches = bots.iter().filter(|b| b.name.to_lowercase() == key);
    let bot = matches
        .next()
        .with_context(|| format!("找不到助手 {name}。"))?;
    ensure!(
        matches.next().is_none(),
        "多个助手名为 {name}，请先修改名称。"
    );
    Ok(bot)
}

fn validate_model(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 256
            && !value.starts_with('-')
            && !value.chars().any(|c| c.is_control() || c.is_whitespace()),
        "请输入 CLI 接受的模型标识。"
    );
    Ok(())
}

impl BotConversation {
    pub(super) fn coordinator_location_changed(&mut self) {
        self.last_coordinator_usage = None;
        self.coordinator_history_scope = Some(super::CoordinatorHistoryScope {
            target: None,
            boundary: Some(self.boundary_at(self.turns.len())),
            recorded_turn: self.turns.last().map(|turn| turn.id.clone()),
        });
    }

    pub(crate) fn remember_coordinator_location(
        &mut self,
        turn: &str,
        target: Option<String>,
        boundary: Option<super::CoordinatorHistoryBoundary>,
    ) {
        if self.turns.last().is_none_or(|last| last.id != turn) {
            return;
        }
        let boundary = if target.is_some() {
            boundary
        } else {
            Some(super::CoordinatorHistoryBoundary::Following(
                turn.to_owned(),
            ))
        };
        self.coordinator_history_scope = Some(super::CoordinatorHistoryScope {
            target,
            boundary,
            recorded_turn: Some(turn.to_owned()),
        });
    }

    pub(super) fn same_history_location(&self, target: Option<&str>) -> bool {
        target.is_some()
            && self
                .coordinator_history_scope
                .as_ref()
                .is_none_or(|scope| scope.target.as_deref() == target)
    }

    pub(super) fn history_boundary(
        &self,
        target: Option<&str>,
        current: &str,
        verified_legacy_binding: bool,
    ) -> Option<super::CoordinatorHistoryBoundary> {
        use super::CoordinatorHistoryBoundary::Following;
        let index = self.turn_index(current).unwrap_or(self.turns.len());
        let previous = self.turns[..index].last().map(|turn| turn.id.as_str());
        if let Some(target) = target {
            match &self.coordinator_history_scope {
                None if verified_legacy_binding => return None,
                Some(scope)
                    if (scope.target.is_none() || scope.target.as_deref() == Some(target))
                        && (scope.recorded_turn.as_deref() == previous
                            || scope.recorded_turn.as_deref() == Some(current)) =>
                {
                    if !matches!(&scope.boundary, Some(Following(id)) if self.turn_index(id).is_none())
                    {
                        return scope.boundary.clone();
                    }
                }
                _ => {}
            }
        }
        Some(self.boundary_at(index))
    }

    fn turn_index(&self, id: &str) -> Option<usize> {
        self.turns.iter().position(|turn| turn.id == id)
    }

    fn boundary_at(&self, index: usize) -> super::CoordinatorHistoryBoundary {
        use super::CoordinatorHistoryBoundary::{Beginning, Following};
        self.turns[..index]
            .last()
            .map_or(Beginning, |turn| Following(turn.id.clone()))
    }

    pub(super) fn coordinator_history_start(
        &self,
        boundary: &super::CoordinatorHistoryBoundary,
        current: &str,
    ) -> usize {
        use super::CoordinatorHistoryBoundary::{Beginning, Following};
        match boundary {
            Beginning => 0,
            Following(id) => self.turn_index(id).map_or_else(
                || self.turn_index(current).unwrap_or(self.turns.len()),
                |index| index + 1,
            ),
        }
    }

    /// Budget is measured after the JSONL history is embedded in the JSON request.
    #[cfg(test)]
    pub(crate) fn coordinator_context(&self, current: Option<&str>, budget: usize) -> String {
        self.coordinator_context_after(current, budget, None)
    }

    pub(super) fn coordinator_context_after(
        &self,
        current: Option<&str>,
        budget: usize,
        history_start: Option<usize>,
    ) -> String {
        use std::collections::HashMap;

        if budget == 0 {
            return String::new();
        }
        // Reserve at most half for the board. Its JSONL text can double in size
        // when escaped into the request. Let the snapshot count its omitted rows.
        let mut context = self.coordinator_board(current, budget / 4, history_start);
        let mut remaining = budget.saturating_sub(context.lines().map(history_line_cost).sum());
        // A delegate control line is removed from the worker's visible reply.
        // Preserve the actual transfer for the final summary, tied to the run
        // that made it. A retry, withdrawal or parallel assignment cannot
        // stand in for another run's result.
        let mut handoffs = HashMap::new();
        for next in self.tasks.iter().filter(|task| {
            task.withdrawn.is_none() && task.status != super::board::TaskStatus::Cancelled
        }) {
            for (id, report) in self.incoming_handoffs(next) {
                if report != &super::board::Handoff::default() {
                    handoffs.insert(id, (next, report));
                }
            }
        }
        let mut by_turn = HashMap::<&str, Vec<&BotRun>>::new();
        let mut unassigned = Vec::new();
        let tasks_by_id: HashMap<_, _> = self
            .tasks
            .iter()
            .map(|task| (task.id.as_str(), task.as_ref()))
            .collect();
        for run in self.runs.iter().rev() {
            if run
                .task_id
                .as_deref()
                .and_then(|id| tasks_by_id.get(id))
                .is_some_and(|task| task.run_id.as_deref() != Some(run.id.as_str()))
            {
                continue;
            }
            if let Some(id) = run.turn_id.as_deref() {
                by_turn.entry(id).or_default().push(run);
            } else if history_start.is_none() {
                unassigned.push(run);
            }
        }
        let current_runs = current.and_then(|id| by_turn.get(id)).map_or(0, Vec::len);
        let current_share = remaining.saturating_sub(1024) / current_runs.max(1);
        let end = current
            .and_then(|id| self.turns.iter().rposition(|turn| turn.id == id))
            .map_or(self.turns.len(), |i| i + 1);
        let start = history_start.unwrap_or(0).min(end);
        let mut records = Vec::new();
        // Scale individual excerpts too, so a large window can carry a long recent reply.
        let excerpt_limit = |base: usize| {
            if budget > FALLBACK_HISTORY_BYTES {
                budget
            } else {
                base
            }
        };
        'history: for turn in self.turns[start..end].iter().rev() {
            let is_current = Some(turn.id.as_str()) == current;
            for run in by_turn.get(turn.id.as_str()).into_iter().flatten() {
                // A prior attempt, including a successful process that reported a
                // business failure, cannot represent the current task result.
                let source = run
                    .task_id
                    .as_deref()
                    .and_then(|id| tasks_by_id.get(id).copied());
                let handoff = handoffs
                    .get(run.id.as_str())
                    .filter(|(next, _)| next.turn_id == turn.id);
                let retry = run
                    .task_id
                    .as_deref()
                    .and_then(|id| self.task(id))
                    .and_then(|task| {
                        task.coordinator_retries
                            .iter()
                            .find(|r| r.run_id.as_deref() == Some(&run.id))
                    });
                let share = if is_current {
                    remaining.min(current_share)
                } else {
                    remaining
                };
                let Some((line, cost)) = fit_history_record(share, |limit| {
                    let task = excerpt_limit(1600).min(limit / 4);
                    let result = excerpt_limit(TASK_RESULT_SUMMARY_BYTES).min(limit - limit / 4);
                    let summary =
                        handoff.and_then(|(_, report)| handoff_result_summary(report, result));
                    if share < 512 {
                        return serde_json::json!({
                            "kind":"assistant_task","task_id":run.task_id,
                            "assistant":excerpt_head(&run.bot_name,48),
                            "status":source.map_or(run.status.label(),|t|t.status.label()),
                            "result":summary.map_or_else(||task_result_summary(&run.output,result),|text|text),
                            "current_turn":is_current,
                        }).to_string();
                    }
                    let mut record = serde_json::json!({
                        "kind": "assistant_task",
                        "turn_id": turn.id,
                        "task_id": run.task_id,
                        "run_id": run.id,
                        "assistant": excerpt_head(&run.bot_name, 96),
                        "task": excerpt_head(source.map_or(run.prompt.as_ref(),|t|t.request.as_ref()), task),
                        "status": source.map_or(run.status.label(), |task| task.status.label()),
                        "result": summary.map_or_else(|| task_result_summary(&run.output, result), |text| text),
                        "current_turn": is_current,
                        "coordinator_retry": retry.map(|r| serde_json::json!({
                            "previous_run_id": r.previous_run_id,
                            "cause": r.cause.as_deref().map(|c| excerpt_head(c, task / 4)),
                            "instructions": excerpt_head(&r.instructions, task / 2),
                        })),
                    });
                    if let Some((next, report)) = handoff
                        && limit >= 768
                    {
                        let field = |value: &Option<String>| {
                            value
                                .as_deref()
                                .map(|text| excerpt_head(text, (limit / 8).min(2048)).into_owned())
                        };
                        record["handoff"] = serde_json::json!({
                            "task_id": next.id,
                            "to": excerpt_head(&next.bot_name, 96),
                            "evidence": field(&report.evidence),
                            "evidence_files": report.excerpt((limit/8).min(2048)).evidence_files,
                            "outputs": field(&report.outputs),
                            "open_items": field(&report.open_items),
                        });
                    }
                    record.to_string()
                }) else {
                    break 'history;
                };
                remaining -= cost;
                records.push(line);
            }
            let request = turn.effective_request();
            let Some((line, cost)) = fit_history_record(remaining, |limit| {
                serde_json::json!({
                    "kind": "conversation",
                    "turn_id": turn.id,
                    "status": turn.status.label(),
                    "user": if turn.has_steering() { excerpt_tail(&request, excerpt_limit(2000).min(limit / 2)) } else { excerpt_head(&request, excerpt_limit(2000).min(limit / 2)) },
                    "answer": excerpt_tail(&turn.reply, excerpt_limit(1600).min(limit / 2)),
                    "current_turn": is_current,
                })
                .to_string()
            }) else {
                break;
            };
            remaining -= cost;
            records.push(line);
        }
        for run in unassigned {
            let Some((line, cost)) = fit_history_record(remaining, |limit| {
                serde_json::json!({
                    "kind": "previous_task",
                    "assistant": excerpt_head(&run.bot_name, 96),
                    "request": excerpt_head(&run.prompt, excerpt_limit(1200).min(limit / 3)),
                    "result": task_result_summary(
                        &run.output,
                        excerpt_limit(TASK_RESULT_SUMMARY_BYTES).min(limit - limit / 3),
                    ),
                })
                .to_string()
            }) else {
                break;
            };
            remaining -= cost;
            records.push(line);
        }
        for record in records.into_iter().rev() {
            if !context.is_empty() {
                context.push('\n');
            }
            context.push_str(&record);
        }
        context
    }
}

fn task_result_summary(value: &str, limit: usize) -> String {
    // The record keeps task_id, run_id and assistant beside this bounded text,
    // so the coordinator can match it to the corresponding conversation entry
    // when the summary does not contain enough detail.
    let limit = limit.min(TASK_RESULT_SUMMARY_BYTES);
    if value.len() <= limit {
        return value.to_owned();
    }
    let marker = "…";
    let available = limit.saturating_sub(marker.len());
    let head = available / 2;
    let tail = available - head;
    format!(
        "{}{}{}",
        excerpt_head(value, head),
        marker,
        excerpt_tail(value, tail)
    )
}

fn handoff_result_summary(report: &super::board::Handoff, limit: usize) -> Option<String> {
    report
        .completed
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            report
                .outputs
                .as_deref()
                .filter(|value| !value.trim().is_empty())
        })
        .map(|summary| task_result_summary(summary, limit))
}

// JSONL records already escape control characters. The outer JSON string escapes
// quotes and backslashes once more and encodes a separating newline as two bytes.
fn history_line_cost(line: &str) -> usize {
    line.len() + line.bytes().filter(|b| matches!(b, b'"' | b'\\')).count() + 2
}

fn fit_history_record(budget: usize, render: impl Fn(usize) -> String) -> Option<(String, usize)> {
    let mut limit = budget;
    loop {
        let line = render(limit);
        let cost = history_line_cost(&line);
        if cost <= budget {
            return Some((line, cost));
        }
        if limit == 0 {
            return None;
        }
        limit /= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::BotCli;

    #[test]
    fn coordinator_target_changes_exclude_prior_conversations_and_task_records() -> Result<()> {
        let turn = |id, prompt| serde_json::json!({"id": id, "prompt": prompt, "status": "succeeded", "started_at": 1});
        let mut room: BotConversation = serde_json::from_value(serde_json::json!({
            "id": "room", "title": "Fixture",
            "turns": [turn("one", "first-host-question")],
            "runs": [
                {"id": "run", "turn_id": "one", "bot_id": "worker", "bot_name": "Worker",
                 "prompt": "first-host-work", "output": "first-host-output", "status": "succeeded", "started_at": 1},
                {"id": "standalone", "bot_id": "worker", "bot_name": "Worker",
                 "prompt": "unscoped-work", "output": "unscoped-output", "status": "succeeded", "started_at": 1}
            ],
            "tasks": [{
                "id": "task", "run_id": "run", "seq": 1, "turn_id": "one", "bot_id": "worker",
                "bot_name": "Worker", "request": "first-host-board", "caller": {"kind": "coordinator"},
                "status": "succeeded", "created_at": 1
            }]
        }))?;
        let context = |room: &BotConversation, id, target, verified_legacy_binding| {
            let boundary = room.history_boundary(target, id, verified_legacy_binding);
            let start = boundary
                .as_ref()
                .map(|boundary| room.coordinator_history_start(boundary, id));
            (
                boundary,
                room.coordinator_context_after(Some(id), FALLBACK_HISTORY_BYTES, start),
            )
        };
        // An old record can be reused if its native binding identifies this target.
        let (_, unbound) = context(&room, "two", Some("first host"), false);
        assert!(!unbound.contains("first-host-"));
        let (boundary, verified) = context(&room, "one", Some("first host"), true);
        assert!(verified.contains("first-host-board") && verified.contains("first-host-output"));
        room.remember_coordinator_location("one", Some("first host".into()), boundary);
        room.turns
            .push(serde_json::from_value(turn("two", "second-host-question"))?);
        let (boundary, first_on_second) = context(&room, "two", Some("second host"), false);
        assert!(first_on_second.contains("second-host-question"));
        assert!(!first_on_second.contains("first-host-") && !first_on_second.contains("unscoped-"));
        room.remember_coordinator_location("two", Some("second host".into()), boundary);

        let mut room: BotConversation = serde_json::from_value(serde_json::to_value(&room)?)?;
        room.turns.push(serde_json::from_value(turn(
            "three",
            "second-host-follow-up",
        ))?);
        let (_, same_target) = context(&room, "three", Some("second host"), false);
        assert!(same_target.contains("second-host-question"));
        assert!(!same_target.contains("first-host-"));
        // A failed or interrupted turn has no recorded target.
        room.turns
            .push(serde_json::from_value(turn("four", "verify-target-again"))?);
        let (_, unverified_previous) = context(&room, "four", Some("second host"), false);
        assert!(!unverified_previous.contains("second-host-"));
        room.turns.remove(0);
        let (_, missing_marker) = context(&room, "three", Some("second host"), false);
        assert!(!missing_marker.contains("second-host-question"));
        let (_, unknown_target) = context(&room, "three", None, false);
        assert!(!unknown_target.contains("second-host-question"));
        Ok(())
    }

    #[test]
    fn an_older_round_keeps_its_context_after_later_messages_arrive() -> Result<()> {
        let turns: Vec<_> = (0..25)
            .map(|n| {
                serde_json::json!({
                    "id": n.to_string(), "prompt": format!("request {n}"),
                    "status": "running", "started_at": n,
                })
            })
            .collect();
        let room: BotConversation = serde_json::from_value(serde_json::json!({
            "id": "room", "title": "Fixture", "turns": turns,
            "runs": [{
                "id": "run", "turn_id": "1", "bot_id": "worker", "bot_name": "Worker",
                "prompt": "work", "output": "finished", "status": "succeeded", "started_at": 1,
            }]
        }))?;
        let context = room.coordinator_context(Some("1"), FALLBACK_HISTORY_BYTES);
        let records = context
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<serde_json::Result<Vec<_>>>()?;
        assert!(records.iter().any(|record| record["user"] == "request 0"));
        assert!(
            records
                .iter()
                .any(|record| { record["user"] == "request 1" && record["current_turn"] == true })
        );
        assert!(
            records
                .iter()
                .any(|record| { record["result"] == "finished" && record["turn_id"] == "1" })
        );
        assert!(records.iter().all(|record| record["user"] != "request 2"));
        Ok(())
    }

    #[test]
    fn large_round_keeps_a_result_from_every_task_in_coordinator_context() -> Result<()> {
        use crate::bot::board::MAX_TASKS_PER_TURN;

        let turn = uuid::Uuid::new_v4().to_string();
        let mut tasks = Vec::new();
        let mut runs = Vec::new();
        let request = "Review the \"workspace\"\n".repeat(100);
        let output = "工作结果：\"详情\"\n".repeat(600);
        for index in 0..MAX_TASKS_PER_TURN {
            let task = uuid::Uuid::new_v4().to_string();
            let run = uuid::Uuid::new_v4().to_string();
            tasks.push(serde_json::json!({
                "id": task, "run_id": run, "seq": index + 1, "turn_id": turn, "bot_id": "worker",
                "bot_name": "Worker", "request": request, "caller": {"kind": "coordinator"},
                "status": "succeeded", "created_at": 1
            }));
            runs.push(serde_json::json!({
                "id": run, "task_id": task, "turn_id": turn, "bot_id": "worker", "bot_name": "Worker",
                "prompt": request, "output": format!("{output}Result {index}"),
                "status": "succeeded", "started_at": 1,
            }));
        }
        let room: BotConversation = serde_json::from_value(serde_json::json!({
            "id": "room", "title": "Fixture",
            "turns": [{"id": turn, "prompt": "Review", "status": "running", "started_at": 1}],
            "tasks": tasks, "runs": runs,
        }))?;
        let context = room.coordinator_context(Some(&turn), 32 * 1024);
        assert!(serde_json::to_string(&context)?.len() <= 32 * 1024 + 2);
        let results = context
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<serde_json::Result<Vec<_>>>()?;
        let results = results
            .iter()
            .filter(|record| record["kind"] == "assistant_task");
        assert_eq!(results.clone().count(), MAX_TASKS_PER_TURN);
        for (index, record) in results.enumerate() {
            let result = record["result"].as_str().unwrap();
            assert!(result.len() <= TASK_RESULT_SUMMARY_BYTES);
            assert!(result.ends_with(&format!("Result {index}")));
        }
        Ok(())
    }

    fn bot(name: &str) -> BotDefinition {
        BotDefinition {
            avatar: None,
            id: name.into(),
            name: name.into(),
            role: String::new(),
            color: String::new(),
            hidden: false,
            visible_project_id: None,
            profile_id: "test".into(),
            description: "review".into(),
            default_model: String::new(),
            cli: BotCli::Codex,
            working_dir: "~/test".into(),
            coordination_only: None,
            workspace_mode: Default::default(),
            project_subdirectory: String::new(),
            workspace_read_only: false,
            executable: String::new(),
            bypass_permissions: false,
        }
    }

    #[test]
    fn resolves_mentions_and_model_without_treating_code_or_email_as_routing() {
        let bots = [bot("设计"), bot("设计助手"), bot("QA Team")];
        let addressed = parse_message(
            "请@设计助手 输出给 @\"QA Team\" [model=lab/m1]。示例 `@missing` 和 dev@example.org",
            None,
            &bots,
        )
        .unwrap();
        assert_eq!(addressed.assistants, ["设计助手", "QA Team"]);
        assert_eq!(addressed.model.as_deref(), Some("lab/m1"));
        assert!(!addressed.text.contains("[model="));
        assert_eq!(mention("QA Team"), "@\"QA Team\"");
        assert!(parse_message("@missing 做事", None, &bots).is_err());
        assert!(parse_message("任务 [model=x]", Some("y"), &bots).is_err());
        assert!(
            parse_message("普通问题", None, &bots)
                .unwrap()
                .assistants
                .is_empty()
        );
    }

    #[test]
    fn ambiguous_existing_names_never_route_to_an_arbitrary_machine() {
        assert_eq!(
            parse_message("@ÉQUIPE 检查 @openai/codex", None, &[bot("équipe")])
                .unwrap()
                .assistants,
            ["équipe"]
        );
        assert!(parse_message("@Foo do something", None, &[bot("foo"), bot("Foo")]).is_err());
    }

    #[test]
    fn direct_at_mention_accepts_a_natural_model_prefix_and_respects_field_override() {
        let bots = [bot("校对")];
        let prompt = "请 @校对，使用模型 lab/reviewer 检查说明。";
        assert_eq!(
            parse_message(prompt, None, &bots).unwrap().model.as_deref(),
            Some("lab/reviewer")
        );
        assert_eq!(
            parse_message(prompt, Some("lab/other"), &bots)
                .unwrap()
                .model
                .as_deref(),
            Some("lab/other")
        );
        assert_eq!(
            parse_message("@校对 解释模型迁移", None, &bots)
                .unwrap()
                .model,
            None
        );
    }
}
