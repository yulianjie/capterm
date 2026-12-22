use encoding_rs::{Decoder, UTF_8};
use serde_json::Value;
use std::borrow::Cow;

mod command;

use super::board::{ACTION_PREFIX, WorkerAction};
use super::{
    ActivityKind, BotActivity, BotCli, BotRun, MAX_DIAGNOSTICS_BYTES, MAX_OUTPUT_BYTES,
    ModelContextUsage, excerpt_head, excerpt_tail,
};

const MAX_EVENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_ACTIONS_PER_RUN: usize = 32;

#[derive(Default)]
pub(crate) struct AgentOutput {
    pub(crate) text: String,
    pub(crate) diagnostics: String,
    pub(crate) session_id: Option<String>,
    pub(crate) context_usage: Option<ModelContextUsage>,
}

struct Output<'a> {
    text: &'a mut String,
    diagnostics: &'a mut String,
    session_id: &'a mut Option<String>,
    context_usage: &'a mut Option<ModelContextUsage>,
    activity: Option<&'a mut Vec<BotActivity>>,
}

impl<'a> From<&'a mut BotRun> for Output<'a> {
    fn from(run: &'a mut BotRun) -> Self {
        Self {
            text: &mut run.output,
            diagnostics: &mut run.diagnostics,
            session_id: &mut run.session_id,
            context_usage: &mut run.context_usage,
            activity: Some(&mut run.activity),
        }
    }
}

impl<'a> From<&'a mut AgentOutput> for Output<'a> {
    fn from(result: &'a mut AgentOutput) -> Self {
        Self {
            text: &mut result.text,
            diagnostics: &mut result.diagnostics,
            session_id: &mut result.session_id,
            context_usage: &mut result.context_usage,
            activity: None,
        }
    }
}

#[derive(Default)]
struct Completion {
    work_observed: bool,
    coordinator: bool,
    observed: bool,
    failure: Option<String>,
    pi_reply_error: Option<String>,
    pi_stream: Option<PiStream>,
    claude_usage: Option<(String, u64)>,
    dsh_turn_completed: bool,
    actions: Vec<WorkerAction>,
    seen_actions: Vec<WorkerAction>,
    fence: Option<(u8, usize)>,
    saw_assistant_text: bool,
}

// The live rendering is provisional. At message_end Pi supplies the authoritative
// message, so retain the earlier output and replay that message exactly once.
struct PiStream {
    before: String,
    fence: Option<(u8, usize)>,
    index: Option<u64>,
    block: Option<String>,
    line: String,
    line_emitted: usize,
    skip_line: bool,
    started: bool,
}

pub(crate) struct BotOutputParser {
    cli: BotCli,
    stdout: Lines,
    plain_stdout: TextStream,
    stderr: TextStream,
    completion: Completion,
}

impl BotOutputParser {
    pub(crate) fn coordinator(cli: BotCli) -> Self {
        let mut parser = Self::new(cli);
        parser.completion.coordinator = true;
        parser
    }
    pub(crate) fn new(cli: BotCli) -> Self {
        Self {
            cli,
            stdout: Lines::default(),
            plain_stdout: TextStream::new(),
            stderr: TextStream::new(),
            completion: Completion::default(),
        }
    }

    pub(crate) fn stdout(&mut self, run: &mut BotRun, bytes: &[u8]) {
        self.stdout_with(run.into(), bytes);
    }

    pub(crate) fn stdout_to(&mut self, output: &mut AgentOutput, bytes: &[u8]) {
        self.stdout_with(output.into(), bytes);
    }

    fn stdout_with(&mut self, mut output: Output<'_>, bytes: &[u8]) {
        if self.cli == BotCli::Custom {
            self.plain_stdout
                .push(output.text, bytes, false, MAX_OUTPUT_BYTES);
            if let Some(line) = output
                .text
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(str::to_owned)
            {
                activity(&mut output, &line);
            }
            return;
        }
        let cli = self.cli;
        let completion = &mut self.completion;
        // A coordinator lifecycle event may contain its entire encoded input.
        let limit = if completion.coordinator {
            MAX_EVENT_BYTES + 2 * super::local_agent::MAX_COORDINATOR_PROMPT_BYTES
        } else {
            MAX_EVENT_BYTES
        };
        if self.stdout.push(bytes, limit, |line| {
            parse_event(cli, completion, &mut output, line);
        }) {
            completion.work_observed = true;
            diagnostic(
                &mut output,
                &format!(
                    "CLI 输出的一条结构化事件超过 {} MiB，已省略。",
                    limit / (1024 * 1024)
                ),
            );
        }
    }

    pub(crate) fn stderr(&mut self, run: &mut BotRun, bytes: &[u8]) {
        self.stderr
            .push(&mut run.diagnostics, bytes, false, MAX_DIAGNOSTICS_BYTES);
    }

    pub(crate) fn stderr_to(&mut self, output: &mut AgentOutput, bytes: &[u8]) {
        self.stderr
            .push(&mut output.diagnostics, bytes, false, MAX_DIAGNOSTICS_BYTES);
    }

    pub(crate) fn finish(&mut self, run: &mut BotRun) {
        self.finish_with(run.into());
    }

    pub(crate) fn finish_to(&mut self, output: &mut AgentOutput) {
        self.finish_with(output.into());
    }

    fn finish_with(&mut self, mut output: Output<'_>) {
        if self.cli == BotCli::Custom {
            self.plain_stdout
                .push(output.text, b"", true, MAX_OUTPUT_BYTES);
        } else if let Some(line) = self.stdout.finish() {
            parse_event(self.cli, &mut self.completion, &mut output, &line);
        }
        self.stderr
            .push(output.diagnostics, b"", true, MAX_DIAGNOSTICS_BYTES);
        if self.completion.failure.is_none()
            && let Some(message) = self.completion.pi_reply_error.take()
        {
            set_failure(&mut output, &mut self.completion, &message);
        }
        if self.cli != BotCli::Custom
            && !self.completion.observed
            && self.completion.failure.is_none()
        {
            set_failure(
                &mut output,
                &mut self.completion,
                "CLI 退出时未返回任务完成事件。",
            );
        }
    }

    pub(crate) fn failure(&self) -> Option<&str> {
        self.completion.failure.as_deref()
    }

    pub(crate) fn safe_to_repeat_startup(&self, run: &BotRun) -> bool {
        self.cli != BotCli::Custom
            && !self.completion.work_observed
            && !self.completion.saw_assistant_text
            && self.completion.seen_actions.is_empty()
            && (!self.completion.observed || self.failure().is_some())
            && run.output.trim().is_empty()
            && run.activity.is_empty()
            && run.produced_files.is_empty()
    }

    pub(super) fn observed_completion(&self) -> bool {
        self.completion.observed
    }

    pub(crate) fn take_actions(&mut self) -> Vec<WorkerAction> {
        std::mem::take(&mut self.completion.actions)
    }
}

struct TextStream(Decoder);

impl TextStream {
    fn new() -> Self {
        Self(UTF_8.new_decoder_without_bom_handling())
    }

    fn push(&mut self, target: &mut String, bytes: &[u8], last: bool, limit: usize) {
        // Up to three replacement bytes per input byte, plus an unfinished code point
        // from the previous SSH packet.
        let mut text = String::with_capacity(bytes.len() * 3 + 4);
        let (_, read, _) = self.0.decode_to_string(bytes, &mut text, last);
        debug_assert_eq!(read, bytes.len());
        append_raw(target, &text, limit);
    }
}

#[derive(Default)]
struct Lines {
    pending: Vec<u8>,
    skip_line: bool,
}

impl Lines {
    fn push(&mut self, bytes: &[u8], limit: usize, mut line: impl FnMut(&[u8])) -> bool {
        let mut overflowed = false;
        for slice in bytes.split_inclusive(|byte| *byte == b'\n') {
            let contents = slice.strip_suffix(b"\n");
            let fragment = contents.unwrap_or(slice);
            if !self.skip_line {
                if self.pending.len() + fragment.len() > limit {
                    self.skip_line = true;
                    self.pending.clear();
                    overflowed = true;
                } else {
                    self.pending.extend_from_slice(fragment);
                }
            }
            if contents.is_some() {
                if !self.skip_line {
                    line(self.pending.strip_suffix(b"\r").unwrap_or(&self.pending));
                }
                self.pending.clear();
                self.skip_line = false;
            }
        }
        overflowed
    }

    fn finish(&mut self) -> Option<Vec<u8>> {
        self.skip_line = false;
        (!self.pending.is_empty()).then(|| std::mem::take(&mut self.pending))
    }
}

fn parse_event(cli: BotCli, completion: &mut Completion, output: &mut Output<'_>, line: &[u8]) {
    if line.is_empty() {
        return;
    }
    let event = match serde_json::from_slice::<Value>(line) {
        Ok(event) => event,
        Err(_) => {
            completion.work_observed = true;
            let text = String::from_utf8_lossy(line);
            activity(output, &text);
            diagnostic(output, &text);
            return;
        }
    };
    // Even if the activity list is later truncated, commands, partial replies
    // and unknown events must keep this attempt out of automatic replay.
    completion.work_observed |= match event["type"].as_str() {
        Some("item.completed") if cli == BotCli::Codex && event["item"]["type"] == "error" => false,
        Some(
            "thread.started" | "turn.started" | "session" | "agent_start" | "turn_start" | "error"
            | "turn.failed" | "agent_end" | "agent_settled",
        ) => false,
        Some("message_start")
            if event["message"]["content"]
                .as_array()
                .is_some_and(Vec::is_empty) =>
        {
            false
        }
        Some("message_update")
            if matches!(
                event["assistantMessageEvent"]["type"].as_str(),
                Some("start" | "error")
            ) =>
        {
            false
        }
        Some("turn_end") if event["message"]["stopReason"] == "error" => false,
        Some("message_start" | "message_end") => {
            event["message"]["role"] != "user" && event["message"]["stopReason"] != "error"
        }
        Some("system") => event["subtype"] != "init",
        Some("result") => event["is_error"] != true,
        _ => true,
    };
    if output.activity.is_some() {
        record_cli_activity(cli, &event, output);
    }
    match cli {
        BotCli::Codex => codex_event(&event, completion, output),
        BotCli::Claude => claude_event(&event, completion, output),
        BotCli::OpenCode => opencode_event(&event, completion, output),
        BotCli::Pi => pi_event(&event, completion, output),
        BotCli::Dsh => dsh_event(&event, completion, output),
        BotCli::Custom => {}
    }
}

fn record_cli_activity(cli: BotCli, event: &Value, output: &mut Output<'_>) {
    let ty = event["type"].as_str().unwrap_or_default();
    match (cli, ty) {
        (BotCli::Codex, "item.started" | "item.updated" | "item.completed") => {
            let item = &event["item"];
            let key = item["id"].as_str();
            let running = Some(ty != "item.completed");
            let seconds = item["duration_ms"].as_f64().map(|ms| ms / 1000.);
            match item["type"].as_str() {
                Some("command_execution") => {
                    let index = if let Some(cmd) = item["command"].as_str() {
                        record_activity(
                            output,
                            ActivityKind::Command,
                            &format!("命令：{cmd}"),
                            key,
                            running,
                            seconds,
                        )
                    } else {
                        update_activity(output, key, running, seconds)
                    };
                    command::save(
                        output,
                        index,
                        &item["aggregated_output"],
                        item["exit_code"].as_i64(),
                        item["status"] == "failed",
                    );
                }
                _ if ty == "item.updated" => {}
                Some("mcp_tool_call") => {
                    if let Some(tool) = item["tool"].as_str() {
                        record_activity(
                            output,
                            ActivityKind::Tool,
                            &format!("工具：{tool}"),
                            key,
                            running,
                            seconds,
                        );
                    }
                }
                Some("file_change") => {
                    if let Some(changes) = item["changes"].as_array() {
                        for change in changes {
                            if let Some(path) = change["path"].as_str() {
                                let file_key = key.map(|id| format!("{id}:{path}"));
                                record_activity(
                                    output,
                                    ActivityKind::File,
                                    &format!("文件：{path}"),
                                    file_key.as_deref(),
                                    running,
                                    seconds,
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        (BotCli::Claude, "assistant" | "user") => {
            if let Some(parts) = event["message"]["content"].as_array() {
                for part in parts {
                    match part["type"].as_str() {
                        Some("tool_use") if !event["parent_tool_use_id"].is_null() => {
                            if let Some(name) = part["name"].as_str() {
                                record_tool(
                                    output,
                                    name,
                                    &part["input"],
                                    part["id"].as_str(),
                                    Some(true),
                                    None,
                                );
                            }
                        }
                        Some("tool_result") => {
                            let index = update_activity(
                                output,
                                part["tool_use_id"].as_str(),
                                Some(false),
                                None,
                            );
                            command::save(
                                output,
                                index,
                                &part["content"],
                                None,
                                part["is_error"] == true,
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
        (BotCli::OpenCode, "tool_use") => {
            let part = &event["part"];
            let state = &part["state"];
            let seconds = state["time"]["end"]
                .as_u64()
                .zip(state["time"]["start"].as_u64())
                .map(|(end, start)| end.saturating_sub(start) as f64 / 1000.);
            let running = match state["status"].as_str() {
                Some("running") => Some(true),
                Some("completed" | "error") => Some(false),
                _ => None,
            };
            let index = if let Some(name) = part["tool"].as_str() {
                record_tool(
                    output,
                    name,
                    &state["input"],
                    part["callID"].as_str(),
                    running,
                    seconds,
                )
            } else {
                update_activity(output, part["callID"].as_str(), running, seconds)
            };
            let failed = state["status"] == "error";
            let text = if failed && !state["error"].is_null() {
                &state["error"]
            } else {
                &state["output"]
            };
            command::save(
                output,
                index,
                text,
                state["metadata"]["exit"].as_i64(),
                failed,
            );
        }
        (BotCli::Pi, "tool_execution_start") => {
            if let Some(name) = event["toolName"].as_str() {
                record_tool(
                    output,
                    name,
                    &event["args"],
                    event["toolCallId"].as_str(),
                    Some(true),
                    None,
                );
            }
        }
        (BotCli::Pi, "tool_execution_update" | "tool_execution_end") => {
            let partial = ty == "tool_execution_update";
            let seconds = event["durationMs"].as_f64().map(|ms| ms / 1000.);
            let index =
                update_activity(output, event["toolCallId"].as_str(), Some(partial), seconds);
            let result = &event[if partial { "partialResult" } else { "result" }];
            let text = result.get("content").unwrap_or(result);
            command::save(
                output,
                index,
                text,
                result["details"]["exitCode"].as_i64(),
                event["isError"] == true,
            );
        }
        (BotCli::Dsh, "tool_call") => {
            if let Some(name) = event["tool"].as_str() {
                record_tool(
                    output,
                    name,
                    event.get("input").unwrap_or(&event["arguments"]),
                    event.get("callId").unwrap_or(&event["id"]).as_str(),
                    Some(true),
                    None,
                );
            }
        }
        (BotCli::Dsh, "tool_result") => {
            let key = event.get("callId").unwrap_or(&event["id"]).as_str();
            let index = update_activity(output, key, Some(false), None);
            command::save(
                output,
                index,
                &event["result"],
                None,
                event["status"] == "error",
            );
        }
        _ => {}
    }
}
fn record_tool(
    output: &mut Output<'_>,
    name: &str,
    input: &Value,
    id: Option<&str>,
    running: Option<bool>,
    seconds: Option<f64>,
) -> Option<usize> {
    let command = input["command"].as_str().or_else(|| input["cmd"].as_str());
    let (kind, label) = match name.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "exec_command" | "powershell" if command.is_some() => {
            (ActivityKind::Command, format!("命令：{}", command.unwrap()))
        }
        "write" | "edit" | "multiedit" => {
            match ["file_path", "filePath", "path"]
                .iter()
                .find_map(|key| input[key].as_str())
            {
                Some(path) => (ActivityKind::File, format!("文件：{path}")),
                None => (ActivityKind::Tool, format!("工具：{name}")),
            }
        }
        _ => (ActivityKind::Tool, format!("工具：{name}")),
    };
    record_activity(output, kind, &label, id, running, seconds)
}

fn update_activity(
    output: &mut Output<'_>,
    id: Option<&str>,
    running: Option<bool>,
    seconds: Option<f64>,
) -> Option<usize> {
    let id = id?;
    let entries = output.activity.as_deref_mut()?;
    let index = entries
        .iter()
        .rposition(|e| e.running == Some(true) && e.source_id.as_deref() == Some(id))?;
    let entry = &mut entries[index];
    if running == Some(false) {
        entry.running = Some(false);
        entry.duration_seconds = seconds
            .filter(|s| s.is_finite() && *s >= 0.)
            .or_else(|| Some(super::config::sync_time().saturating_sub(entry.at) as f64));
    }
    Some(index)
}
fn activity(output: &mut Output<'_>, text: &str) {
    record_activity(output, ActivityKind::Note, text, None, None, None);
}
fn record_activity(
    output: &mut Output<'_>,
    kind: ActivityKind,
    text: &str,
    id: Option<&str>,
    running: Option<bool>,
    seconds: Option<f64>,
) -> Option<usize> {
    if let Some(index) = update_activity(output, id, running, seconds) {
        return Some(index);
    }
    let entries = output.activity.as_mut()?;
    let text: String = text
        .trim()
        .chars()
        .filter(|c| !c.is_control() || matches!(*c, '\n' | '\t'))
        .take(1024)
        .collect();
    if text.is_empty()
        || (id.is_none()
            && entries
                .last()
                .is_some_and(|e| e.text == text && e.running == running))
    {
        return None;
    }
    let mut entry = BotActivity::observed(kind, text);
    if matches!(
        kind,
        ActivityKind::Command | ActivityKind::File | ActivityKind::Tool
    ) {
        entry.reply_offset = Some(output.text.len());
    }
    entry.running = running;
    entry.duration_seconds = seconds.filter(|s| s.is_finite() && *s >= 0.);
    entry.source_id = id.filter(|s| s.len() <= 1024).map(str::to_owned);
    BotActivity::append(entries, entry);
    Some(entries.len() - 1)
}

fn codex_event(event: &Value, completion: &mut Completion, output: &mut Output<'_>) {
    match event["type"].as_str() {
        Some("thread.started") => parse_session_id(BotCli::Codex, output, &event["thread_id"]),
        Some("item.completed") => {
            let item = &event["item"];
            match item["type"].as_str() {
                Some("agent_message") => {
                    if let Some(text) = item["text"].as_str() {
                        if completion.coordinator {
                            // The coordinator consumes the final structured decision only.
                            output.text.clear();
                        }
                        reply(output, completion, text);
                    }
                }
                Some("command_execution") => {
                    if let Some(command) = item["command"].as_str() {
                        diagnostic(output, &format!("命令：{command}"));
                    }
                }
                Some("error") => {
                    if let Some(message) = item["message"].as_str() {
                        diagnostic(output, message);
                    }
                }
                _ => {}
            }
        }
        Some("turn.completed") => completion.observed = true,
        Some("turn.failed") => set_failure(
            output,
            completion,
            event["error"]["message"]
                .as_str()
                .unwrap_or("Codex 任务失败"),
        ),
        Some("error") => {
            if let Some(message) = event["message"].as_str() {
                diagnostic(output, message);
            }
        }
        _ => {}
    }
}

fn claude_event(event: &Value, completion: &mut Completion, output: &mut Output<'_>) {
    match event["type"].as_str() {
        Some("system") => {
            if event["subtype"] == "init" {
                parse_session_id(BotCli::Claude, output, &event["session_id"]);
            } else if let Some(message) = event["message"].as_str() {
                diagnostic(output, message);
            }
        }
        Some("assistant") if event["parent_tool_use_id"].is_null() => {
            let message = &event["message"];
            completion.claude_usage = claude_message_usage(message);
            if let Some(content) = message["content"].as_array() {
                for item in content {
                    match item["type"].as_str() {
                        Some("text") => {
                            if let Some(text) = item["text"].as_str() {
                                reply(output, completion, text);
                            }
                        }
                        Some("tool_use") => {
                            if let Some(name) = item["name"].as_str() {
                                record_tool(
                                    output,
                                    name,
                                    &item["input"],
                                    item["id"].as_str(),
                                    Some(true),
                                    None,
                                );
                                diagnostic(output, &format!("工具：{name}"));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Some("result") => {
            parse_session_id(BotCli::Claude, output, &event["session_id"]);
            completion.observed = true;
            *output.context_usage = completion.claude_usage.take().map(|(model, used)| {
                let window = event["modelUsage"][model.as_str()]["contextWindow"]
                    .as_u64()
                    .filter(|&n| n > 0);
                ModelContextUsage::reported(used, window)
            });
            let result = event["result"].as_str();
            if event["is_error"].as_bool().unwrap_or_default() {
                let message = result
                    .or_else(|| event["errors"].as_array()?.first()?.as_str())
                    .unwrap_or("Claude Code 任务失败");
                set_failure(output, completion, message);
            } else if let Some(text) = result {
                final_reply(output, completion, text);
            }
        }
        _ => {}
    }
}

fn claude_message_usage(message: &Value) -> Option<(String, u64)> {
    let model = message["model"].as_str()?;
    let usage = &message["usage"];
    // Claude reports uncached input separately from cache reads and writes.
    let used = usage["input_tokens"]
        .as_u64()?
        .checked_add(usage["output_tokens"].as_u64()?)?
        .checked_add(usage["cache_read_input_tokens"].as_u64().unwrap_or(0))?
        .checked_add(usage["cache_creation_input_tokens"].as_u64().unwrap_or(0))?;
    (used > 0).then(|| (model.to_owned(), used))
}

fn opencode_event(event: &Value, completion: &mut Completion, output: &mut Output<'_>) {
    parse_session_id(BotCli::OpenCode, output, &event["sessionID"]);
    match event["type"].as_str() {
        Some("step_start" | "compaction" | "session.compacted") => *output.context_usage = None,
        Some("text") => {
            if let Some(text) = event["part"]["text"].as_str() {
                reply(output, completion, text);
                // OpenCode 2 can omit the last `step_finish`; exit status still has to be zero.
                completion.observed = true;
            }
        }
        Some("step_finish") => {
            completion.observed = true;
            let tokens = &event["part"]["tokens"];
            let used = tokens["total"].as_u64().or_else(|| {
                tokens["input"]
                    .as_u64()?
                    .checked_add(tokens["output"].as_u64()?)?
                    .checked_add(tokens["reasoning"].as_u64().unwrap_or(0))?
                    .checked_add(tokens["cache"]["read"].as_u64().unwrap_or(0))?
                    .checked_add(tokens["cache"]["write"].as_u64().unwrap_or(0))
            });
            *output.context_usage = used
                .filter(|&n| n > 0)
                .map(|used| ModelContextUsage::reported(used, None));
        }
        Some("tool_use") => {
            if let Some(name) = event["part"]["tool"].as_str() {
                diagnostic(output, &format!("工具：{name}"));
            }
        }
        Some("error") => {
            let error = &event["error"];
            let message = error["message"]
                .as_str()
                .or_else(|| error["data"]["message"].as_str())
                .or_else(|| error.as_str())
                .or_else(|| event["message"].as_str())
                .unwrap_or("OpenCode 任务失败");
            set_failure(output, completion, message);
        }
        _ => {}
    }
}

fn pi_event(event: &Value, completion: &mut Completion, output: &mut Output<'_>) {
    match event["type"].as_str() {
        Some("session") => parse_session_id(BotCli::Pi, output, &event["id"]),
        Some("message_update")
            if event["message"]["role"].is_null() || event["message"]["role"] == "assistant" =>
        {
            let update = &event["assistantMessageEvent"];
            let index = update["contentIndex"].as_u64().unwrap_or(0);
            match update["type"].as_str() {
                Some("text_delta") => {
                    if let Some(delta) = update["delta"].as_str() {
                        pi_stream_delta(completion, output, index, delta);
                    }
                }
                Some("text_end") => {
                    if let Some(text) = update["content"].as_str() {
                        let suffix = completion.pi_stream.as_ref().and_then(|stream| {
                            (stream.index == Some(index))
                                .then_some(stream.block.as_deref())
                                .flatten()
                                .and_then(|block| text.strip_prefix(block))
                        });
                        if let Some(suffix) = suffix.map(str::to_owned) {
                            pi_stream_delta(completion, output, index, &suffix);
                        } else if completion
                            .pi_stream
                            .as_ref()
                            .is_none_or(|stream| stream.index != Some(index))
                        {
                            pi_stream_delta(completion, output, index, text);
                        }
                    }
                }
                _ => {}
            }
        }
        Some("message_end") if event["message"]["role"] == "assistant" => {
            let message = &event["message"];
            *output.context_usage = message["usage"]["totalTokens"]
                .as_u64()
                .filter(|&n| n > 0)
                .map(|used| ModelContextUsage::reported(used, None));
            if let Some(stream) = completion.pi_stream.take() {
                *output.text = stream.before;
            }
            completion.pi_reply_error = match message["stopReason"].as_str() {
                Some("aborted" | "error") => Some(
                    excerpt_head(
                        message["errorMessage"]
                            .as_str()
                            .unwrap_or("Pi 任务中断或失败"),
                        MAX_DIAGNOSTICS_BYTES,
                    )
                    .into_owned(),
                ),
                _ => None,
            };
            if let Some(content) = message["content"].as_array() {
                for item in content.iter().filter(|item| item["type"] == "text") {
                    if let Some(text) = item["text"].as_str() {
                        reply(output, completion, text);
                    }
                }
            }
            if let Some(entries) = output.activity.as_deref_mut() {
                for entry in entries {
                    if let Some(offset) = &mut entry.reply_offset {
                        *offset = output
                            .text
                            .floor_char_boundary((*offset).min(output.text.len()));
                    }
                }
            }
        }
        Some("tool_execution_start") => {
            if let Some(name) = event["toolName"].as_str() {
                diagnostic(output, &format!("工具：{name}"));
            }
        }
        Some("agent_end") if event["willRetry"] != true => completion.observed = true,
        Some("agent_settled") if event["aborted"] == true => {
            set_failure(output, completion, "Pi 任务已中断")
        }
        Some("agent_settled") => completion.observed = true,
        _ => {}
    }
}

// Stream ordinary text as soon as it is distinguishable from a control line.
// Controls are hidden until the authoritative message is received and parsed.
fn pi_stream_delta(completion: &mut Completion, output: &mut Output<'_>, index: u64, delta: &str) {
    let fence = completion.fence;
    let stream = completion.pi_stream.get_or_insert_with(|| PiStream {
        before: output.text.clone(),
        fence,
        index: None,
        block: Some(String::new()),
        line: String::new(),
        line_emitted: 0,
        skip_line: false,
        started: false,
    });
    if stream.index != Some(index) {
        if !stream.line.is_empty() {
            track_fence(&mut stream.fence, stream.line.trim_start());
        }
        stream.index = Some(index);
        stream.block = Some(String::new());
        stream.line.clear();
        stream.line_emitted = 0;
        stream.skip_line = false;
        stream.started = false;
    }
    if let Some(block) = &mut stream.block {
        if block.len().saturating_add(delta.len()) <= MAX_OUTPUT_BYTES {
            block.push_str(delta);
        } else {
            stream.block = None;
        }
    }
    for part in delta.split_inclusive('\n') {
        // Long single lines are completed from message_end rather than retained
        // indefinitely while a process is producing output.
        if stream.skip_line || stream.line.len().saturating_add(part.len()) > MAX_OUTPUT_BYTES {
            stream.skip_line = !part.ends_with('\n');
            if !stream.skip_line {
                stream.line.clear();
                stream.line_emitted = 0;
            }
            continue;
        }
        stream.line.push_str(part);
        let could_be_control = stream.fence.is_none()
            && (ACTION_PREFIX.starts_with(&stream.line) || stream.line.starts_with(ACTION_PREFIX));
        if !could_be_control {
            let visible = &stream.line[stream.line_emitted..];
            if !visible.is_empty() {
                if !stream.started {
                    begin_reply_message(output.text);
                    stream.started = true;
                }
                append_visible_reply(output, visible);
                stream.line_emitted = stream.line.len();
            }
        }
        if part.ends_with('\n') {
            track_fence(&mut stream.fence, stream.line.trim_start());
            stream.line.clear();
            stream.line_emitted = 0;
        }
    }
}

fn dsh_event(event: &Value, completion: &mut Completion, output: &mut Output<'_>) {
    match event["type"].as_str() {
        Some("session") => parse_session_id(BotCli::Dsh, output, &event["sessionId"]),
        Some("text") => {
            if let Some(text) = event["text"].as_str() {
                reply(output, completion, text);
            }
        }
        Some("tool_call") => {
            if let Some(name) = event["tool"].as_str() {
                diagnostic(output, &format!("工具：{name}"));
            }
        }
        Some("status") if event["phase"] == "turn_end" => {
            completion.dsh_turn_completed = event["reason"]["kind"] == "completed";
        }
        Some("final") => {
            parse_session_id(BotCli::Dsh, output, &event["sessionId"]);
            let reason = &event["reason"];
            let completed = event
                .get("reason")
                .map_or(completion.dsh_turn_completed, |_| {
                    reason["kind"] == "completed"
                });
            if !completed {
                let message = reason["error"]["message"]
                    .as_str()
                    .unwrap_or("DeepSeek Harness 任务未完成");
                set_failure(output, completion, message);
            }
            completion.observed = true;
            if let Some(text) = event["text"].as_str() {
                final_reply(output, completion, text);
            }
        }
        Some("error") => set_failure(
            output,
            completion,
            event["message"]
                .as_str()
                .unwrap_or("DeepSeek Harness 任务失败"),
        ),
        _ => {}
    }
}

fn parse_session_id(cli: BotCli, output: &mut Output<'_>, value: &Value) {
    if let Some(id) = value.as_str().and_then(|id| cli.session_id(id)) {
        *output.session_id = Some(id);
    }
}

fn set_failure(output: &mut Output<'_>, completion: &mut Completion, message: &str) {
    diagnostic(output, message);
    completion.failure = Some(excerpt_head(message, MAX_DIAGNOSTICS_BYTES).into_owned());
}

fn reply(output: &mut Output<'_>, completion: &mut Completion, text: &str) {
    completion.saw_assistant_text = true;
    let text = assistant_text(output, completion, text, true);
    append_reply_message(output, &text);
}

fn final_reply(output: &mut Output<'_>, completion: &mut Completion, text: &str) {
    // Claude and DSH can repeat the assistant text in the final summary. Only
    // authorize controls from this fallback when no assistant block was seen.
    let allow_controls = !completion.saw_assistant_text;
    let previous_fence = completion.fence.take();
    let text = assistant_text(output, completion, text, allow_controls);
    completion.fence = previous_fence;
    if !output.text.trim_end().ends_with(text.trim_end()) {
        append_reply_message(output, &text);
    }
}

// Each completed assistant message is a Markdown block. Keep these helpers
// separate from append_raw so a stream of fragments can share one boundary.
fn begin_reply_message(target: &mut String) {
    if !target.is_empty() {
        if !target.ends_with('\n') {
            target.push('\n');
        }
        if !target.ends_with("\n\n") {
            target.push('\n');
        }
    }
}

fn append_reply_message(output: &mut Output<'_>, text: &str) {
    let text = text.trim_end();
    if text.is_empty() {
        return;
    }
    begin_reply_message(output.text);
    append_visible_reply(output, text);
}

fn append_visible_reply(output: &mut Output<'_>, text: &str) {
    if let Some(removed) = append_raw(output.text, text, MAX_OUTPUT_BYTES)
        && let Some(entries) = output.activity.as_deref_mut()
    {
        for entry in entries {
            if let Some(offset) = &mut entry.reply_offset {
                *offset = offset.saturating_sub(removed) + '…'.len_utf8();
            }
        }
    }
}

fn assistant_text<'a>(
    output: &mut Output<'_>,
    completion: &mut Completion,
    text: &'a str,
    allow_controls: bool,
) -> Cow<'a, str> {
    let mut visible = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        track_fence(&mut completion.fence, line.trim_start());
        let control_start = completion.fence.is_none() && line.starts_with(ACTION_PREFIX);
        if control_start {
            visible.get_or_insert_with(|| text[..offset].to_owned());
            if allow_controls {
                match WorkerAction::parse_line(line.trim_end_matches(['\r', '\n'])) {
                    Ok(Some(action))
                        if !completion.seen_actions.contains(&action)
                            && completion.seen_actions.len() < MAX_ACTIONS_PER_RUN =>
                    {
                        completion.seen_actions.push(action.clone());
                        completion.actions.push(action);
                    }
                    Err(error)
                        if serde_json::from_str::<Value>(&line[ACTION_PREFIX.len()..])
                            .is_ok_and(|v| v["type"] == "update_scope") =>
                    {
                        set_failure(
                            output,
                            completion,
                            &format!("读写范围请求格式无效，{error:#}"),
                        );
                    }
                    Err(error)
                        if serde_json::from_str::<Value>(&line[ACTION_PREFIX.len()..])
                            .is_ok_and(|v| {
                                matches!(v["type"].as_str(), Some("delegate" | "assign"))
                            }) =>
                    {
                        set_failure(output, completion, &format!("交接操作格式无效，{error}"))
                    }
                    Err(error) => diagnostic(output, &format!("忽略了无效的任务板操作：{error}")),
                    _ => {}
                }
            }
        } else if let Some(visible) = visible.as_mut() {
            visible.push_str(line);
        }
        offset += line.len();
    }
    visible.map(Cow::Owned).unwrap_or(Cow::Borrowed(text))
}

fn track_fence(fence: &mut Option<(u8, usize)>, line: &str) {
    let Some(marker @ (b'`' | b'~')) = line.as_bytes().first().copied() else {
        return;
    };
    let count = line.bytes().take_while(|byte| *byte == marker).count();
    if count < 3 {
        return;
    }
    match *fence {
        None => *fence = Some((marker, count)),
        Some((opening, length))
            if opening == marker && count >= length && line[count..].trim().is_empty() =>
        {
            *fence = None;
        }
        _ => {}
    }
}

fn diagnostic(output: &mut Output<'_>, text: &str) {
    append_text(output.diagnostics, text, MAX_DIAGNOSTICS_BYTES);
}

fn append_text(target: &mut String, text: &str, limit: usize) {
    let text = text.trim_end();
    if text.is_empty() {
        return;
    }
    if !target.is_empty() && !target.ends_with('\n') {
        target.push('\n');
    }
    append_raw(target, text, limit);
}

fn append_raw(target: &mut String, text: &str, limit: usize) -> Option<usize> {
    let text = excerpt_tail(text, limit);
    target.extend(
        text.chars()
            .filter(|ch| !ch.is_control() || matches!(*ch, '\n' | '\t')),
    );
    if let std::borrow::Cow::Owned(tail) = excerpt_tail(target, limit) {
        let removed = target.len() - tail.len() + '…'.len_utf8();
        *target = tail;
        Some(removed)
    } else {
        None
    }
}

#[cfg(test)]
mod message_boundary_tests {
    use super::*;

    #[test]
    fn last_opencode_step_replaces_usage_and_new_step_invalidates_it() {
        let mut parser = BotOutputParser::coordinator(BotCli::OpenCode);
        let mut output = AgentOutput::default();
        parser.stdout_to(&mut output, br#"{"type":"step_finish","part":{"tokens":{"total":9000}}}
{"type":"step_finish","part":{"tokens":{"input":10,"output":2,"reasoning":1,"cache":{"read":50,"write":5}}}}
"#);
        assert_eq!(
            output.context_usage,
            Some(ModelContextUsage::reported(68, None))
        );
        parser.stdout_to(&mut output, b"{\"type\":\"step_start\"}\n");
        assert_eq!(output.context_usage, None);
    }

    #[test]
    fn coordinator_reads_only_the_final_codex_message() {
        let mut parser = BotOutputParser::coordinator(BotCli::Codex);
        let mut output = AgentOutput::default();
        parser.stdout_to(
            &mut output,
            br#"{"type":"item.completed","item":{"type":"agent_message","text":"Checking."}}
{"type":"item.completed","item":{"type":"agent_message","text":"Final decision"}}
{"type":"turn.completed","usage":{"input_tokens":99999}}
"#,
        );
        parser.finish_to(&mut output);
        assert_eq!(output.text, "Final decision");
        assert_eq!(output.context_usage, None);
    }

    #[test]
    fn claude_context_uses_last_top_level_message_and_its_model_window() {
        let stdout = br#"
{"type":"assistant","message":{"model":"previous","usage":{"input_tokens":140000,"output_tokens":100}}}
{"type":"assistant","message":{"model":"current","usage":{"input_tokens":1000,"output_tokens":30,"cache_read_input_tokens":8000,"cache_creation_input_tokens":2000}}}
{"type":"assistant","parent_tool_use_id":"subagent","message":{"model":"previous","usage":{"input_tokens":92000,"output_tokens":20}}}
{"type":"result","usage":{"input_tokens":400000},"modelUsage":{"previous":{"contextWindow":200000},"current":{"contextWindow":100000}}}
"#;
        let mut parser = BotOutputParser::new(BotCli::Claude);
        let mut output = AgentOutput::default();
        parser.stdout_to(&mut output, stdout);
        parser.finish_to(&mut output);
        assert_eq!(
            output.context_usage,
            Some(ModelContextUsage::reported(11030, Some(100000)))
        );
    }

    #[test]
    fn completed_codex_messages_are_separate_markdown_paragraphs() {
        let mut parser = BotOutputParser::new(BotCli::Codex);
        let mut output = AgentOutput::default();
        parser.stdout_to(&mut output, b"{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Checking files.\\nNext line.\"}}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Done.\"}}\n{\"type\":\"turn.completed\"}\n");
        parser.finish_to(&mut output);
        assert_eq!(output.text, "Checking files.\nNext line.\n\nDone.");
    }

    #[test]
    fn claude_final_summary_does_not_repeat_the_last_message() {
        let mut parser = BotOutputParser::new(BotCli::Claude);
        let mut output = AgentOutput::default();
        parser.stdout_to(&mut output, b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Looking.\"}]}}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Done.\"}]}}\n{\"type\":\"result\",\"result\":\"Done.\"}\n");
        parser.finish_to(&mut output);
        assert_eq!(output.text, "Looking.\n\nDone.");
    }
}
