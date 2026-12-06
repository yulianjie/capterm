use encoding_rs::{Decoder, UTF_8};
use serde_json::Value;
use std::borrow::Cow;

use super::board::{ACTION_PREFIX, WorkerAction};
use super::{BotCli, BotRun, MAX_DIAGNOSTICS_BYTES, MAX_OUTPUT_BYTES, excerpt_head, excerpt_tail};

const MAX_EVENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_ACTIONS_PER_RUN: usize = 32;

#[derive(Default)]
pub(crate) struct AgentOutput {
    pub(crate) text: String,
    pub(crate) diagnostics: String,
    pub(crate) session_id: Option<String>,
}

struct Output<'a> {
    text: &'a mut String,
    diagnostics: &'a mut String,
    session_id: &'a mut Option<String>,
}

impl<'a> From<&'a mut BotRun> for Output<'a> {
    fn from(run: &'a mut BotRun) -> Self {
        Self {
            text: &mut run.output,
            diagnostics: &mut run.diagnostics,
            session_id: &mut run.session_id,
        }
    }
}

impl<'a> From<&'a mut AgentOutput> for Output<'a> {
    fn from(result: &'a mut AgentOutput) -> Self {
        Self {
            text: &mut result.text,
            diagnostics: &mut result.diagnostics,
            session_id: &mut result.session_id,
        }
    }
}

#[derive(Default)]
struct Completion {
    observed: bool,
    failure: Option<String>,
    pi_reply_error: Option<String>,
    dsh_turn_completed: bool,
    actions: Vec<WorkerAction>,
    seen_actions: Vec<WorkerAction>,
    fence: Option<(u8, usize)>,
    saw_assistant_text: bool,
}

pub(crate) struct BotOutputParser {
    cli: BotCli,
    stdout: Lines,
    plain_stdout: TextStream,
    stderr: TextStream,
    completion: Completion,
}

impl BotOutputParser {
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
            return;
        }
        let cli = self.cli;
        let completion = &mut self.completion;
        if self.stdout.push(bytes, MAX_EVENT_BYTES, |line| {
            parse_event(cli, completion, &mut output, line);
        }) {
            diagnostic(&mut output, "CLI 输出的一条结构化事件超过 2 MiB，已省略。");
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
            diagnostic(output, &String::from_utf8_lossy(line));
            return;
        }
    };
    match cli {
        BotCli::Codex => codex_event(&event, completion, output),
        BotCli::Claude => claude_event(&event, completion, output),
        BotCli::OpenCode => opencode_event(&event, completion, output),
        BotCli::Pi => pi_event(&event, completion, output),
        BotCli::Dsh => dsh_event(&event, completion, output),
        BotCli::Custom => {}
    }
}

fn codex_event(event: &Value, completion: &mut Completion, output: &mut Output<'_>) {
    match event["type"].as_str() {
        Some("thread.started") => parse_session_id(BotCli::Codex, output, &event["thread_id"]),
        Some("item.completed") => {
            let item = &event["item"];
            match item["type"].as_str() {
                Some("agent_message") => {
                    if let Some(text) = item["text"].as_str() {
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
            if let Some(content) = event["message"]["content"].as_array() {
                for item in content {
                    match item["type"].as_str() {
                        Some("text") => {
                            if let Some(text) = item["text"].as_str() {
                                reply(output, completion, text);
                            }
                        }
                        Some("tool_use") => {
                            if let Some(name) = item["name"].as_str() {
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

fn opencode_event(event: &Value, completion: &mut Completion, output: &mut Output<'_>) {
    parse_session_id(BotCli::OpenCode, output, &event["sessionID"]);
    match event["type"].as_str() {
        Some("text") => {
            if let Some(text) = event["part"]["text"].as_str() {
                reply(output, completion, text);
                // OpenCode 2 can omit the last `step_finish`; exit status still has to be zero.
                completion.observed = true;
            }
        }
        Some("step_finish") => completion.observed = true,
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
        Some("message_end") if event["message"]["role"] == "assistant" => {
            let message = &event["message"];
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
    append_text(output.text, &text, MAX_OUTPUT_BYTES);
}

fn final_reply(output: &mut Output<'_>, completion: &mut Completion, text: &str) {
    // Claude and DSH can repeat the assistant text in the final summary. Only
    // authorize controls from this fallback when no assistant block was seen.
    let allow_controls = !completion.saw_assistant_text;
    let previous_fence = completion.fence.take();
    let text = assistant_text(output, completion, text, allow_controls);
    completion.fence = previous_fence;
    if !output.text.trim_end().ends_with(text.trim_end()) {
        append_text(output.text, &text, MAX_OUTPUT_BYTES);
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

fn append_raw(target: &mut String, text: &str, limit: usize) {
    let text = excerpt_tail(text, limit);
    target.extend(
        text.chars()
            .filter(|ch| !ch.is_control() || matches!(*ch, '\n' | '\t')),
    );
    if let std::borrow::Cow::Owned(tail) = excerpt_tail(target, limit) {
        *target = tail;
    }
}
