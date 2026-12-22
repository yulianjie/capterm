use alacritty_terminal::vte::{Parser, Perform};
use serde_json::Value;

use super::{ActivityKind, Output, excerpt_head, excerpt_tail};
use crate::bot::CommandResult;

const PER_COMMAND: usize = 16 * 1024;
const PER_RUN: usize = 128 * 1024;
const OMITTED: &str = "（较早的命令输出已省略）";

// Treat tool results as plain display data. In particular, never feed them to
// the reply/action parser, even if a command prints a CapTerm control line.
pub(super) fn save(
    output: &mut Output<'_>,
    index: Option<usize>,
    content: &Value,
    exit_code: Option<i64>,
    failed: bool,
) {
    let (Some(entries), Some(index)) = (output.activity.as_deref_mut(), index) else {
        return;
    };
    let entry = &mut entries[index];
    if entry.kind != ActivityKind::Command {
        return;
    }
    let text = match content {
        Value::String(text) => text.as_str().into(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .into(),
        _ if exit_code.is_none() && !failed => return,
        _ => std::borrow::Cow::Borrowed(""),
    };
    if text.is_empty() && entry.running == Some(true) {
        return;
    }
    let mut plain = PlainText::default();
    Parser::new().advance(&mut plain, text.as_bytes());
    let mut text = plain.0;
    if text.len() > PER_COMMAND {
        const GAP: &str = "\n（中间输出已省略）\n";
        let half = (PER_COMMAND - GAP.len()) / 2;
        text = format!(
            "{}{GAP}{}",
            excerpt_head(&text, half),
            excerpt_tail(&text, half)
        );
    }
    entry.command_result = Some(CommandResult {
        output: text,
        exit_code,
        failed: failed || exit_code.is_some_and(|code| code != 0),
    });

    // Keep status and exit codes for older commands even on very noisy runs.
    let reserved: usize = entries
        .iter()
        .filter_map(|e| e.command_result.as_ref())
        .map(|r| r.output.len().min(OMITTED.len()))
        .sum();
    let mut remaining = PER_RUN.saturating_sub(reserved);
    for result in entries
        .iter_mut()
        .rev()
        .filter_map(|e| e.command_result.as_mut())
    {
        let extra = result.output.len().saturating_sub(OMITTED.len());
        if extra > remaining {
            result.output = OMITTED.into();
        } else {
            remaining -= extra;
        }
    }
}

#[derive(Default)]
struct PlainText(String);

impl Perform for PlainText {
    fn print(&mut self, c: char) {
        self.0.push(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' | b'\t' => self.0.push(byte.into()),
            _ => {}
        }
    }
}
