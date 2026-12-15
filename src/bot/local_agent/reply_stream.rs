use super::{AgentOutput, BotCli, BotOutputParser, MAX_REPLY_BYTES};
use std::time::{Duration, Instant};

pub(super) struct ReplyStream {
    parser: BotOutputParser,
    output: AgentOutput,
    previous: String,
    last_update: Option<Instant>,
}

impl Default for ReplyStream {
    fn default() -> Self {
        Self {
            parser: BotOutputParser::new(BotCli::Pi),
            output: AgentOutput::default(),
            previous: String::new(),
            last_update: None,
        }
    }
}

impl ReplyStream {
    pub(super) fn push(&mut self, bytes: &[u8], callback: &mut (dyn FnMut(String) + Send)) {
        self.parser.stdout_to(&mut self.output, bytes);
        if self
            .last_update
            .is_some_and(|t| t.elapsed() < Duration::from_millis(50))
        {
            return;
        }
        let Some(text) = reply_prefix(&self.output.text) else {
            return;
        };
        if text != self.previous {
            self.previous = text.clone();
            self.last_update = Some(Instant::now());
            callback(text);
        }
    }
}

// Only inspect top-level fields, and never display anything unless action was
// already explicitly identified as reply. Unknown or incomplete syntax fails closed.
fn reply_prefix(json: &str) -> Option<String> {
    let mut rest = json.trim_start();
    if let Some(after) = rest
        .strip_prefix("```json\n")
        .or_else(|| rest.strip_prefix("```json\r\n"))
    {
        rest = after.trim_start();
    }
    rest = rest.strip_prefix('{')?;
    let mut reply = false;
    loop {
        rest = rest.trim_start();
        let mut parser = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let key = parser.next()?.ok()?;
        rest = rest
            .get(parser.byte_offset()..)?
            .trim_start()
            .strip_prefix(':')?
            .trim_start();
        if key == "text" {
            if !reply {
                return None;
            }
            rest = rest.strip_prefix('"')?;
            let mut escaped = false;
            let mut end = rest.len();
            for (index, ch) in rest.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    end = index;
                    break;
                }
            }
            let text: String = serde_json::from_str(&format!("\"{}\"", &rest[..end])).ok()?;
            if text.len() > MAX_REPLY_BYTES
                || text
                    .chars()
                    .any(|c| c.is_control() && !"\r\n\t".contains(c))
            {
                return None;
            }
            let text = text.trim_start().to_owned();
            return (!text.is_empty()).then_some(text);
        }
        let mut parser = serde_json::Deserializer::from_str(rest).into_iter::<serde_json::Value>();
        let value = parser.next()?.ok()?;
        match key.as_str() {
            "action" if !reply && value == "reply" => reply = true,
            "bot_id" | "task" | "model" | "assignments" if value.is_null() => {}
            "work_paths" if value.is_null() || value.as_array().is_some_and(Vec::is_empty) => {}
            _ => return None,
        }
        rest = rest
            .get(parser.byte_offset()..)?
            .trim_start()
            .strip_prefix(',')?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_reply_text_and_decodes_partial_escapes() {
        let prefix = r##"{"action":"reply","work_paths":[],"bot_id":null,"task":null,"model":null,"assignments":null,"text":""##;
        assert_eq!(
            reply_prefix(&format!("{prefix}你好\\n")),
            Some("你好\n".into())
        );
        assert_eq!(reply_prefix(&format!("{prefix}a\\u4")), None);
        assert_eq!(
            reply_prefix(&format!("{prefix}a\\u4f60")),
            Some("a你".into())
        );
        assert_eq!(
            reply_prefix(&format!("{}hidden", prefix.replace("reply", "plan"))),
            None
        );
        assert_eq!(
            reply_prefix(&format!("{}hidden", prefix.replace("null", "\"job\""))),
            None
        );
        assert_eq!(
            reply_prefix("```json\n{\"action\":\"reply\",\"text\":\"hello"),
            Some("hello".into())
        );
        assert_eq!(
            reply_prefix("{\"text\":\"hidden\",\"action\":\"reply\"}"),
            None
        );
    }

    #[test]
    fn streams_text_after_thinking_block_without_exposing_dispatch() {
        let mut stream = ReplyStream::default();
        let mut seen = Vec::new();
        let thinking = serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"private"}});
        let reply = serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":1,"delta":"{\"action\":\"reply\",\"text\":\"hello"}});
        stream.push(format!("{thinking}\n{reply}\n").as_bytes(), &mut |text| {
            seen.push(text)
        });
        assert_eq!(seen, ["hello"]);

        let mut stream = ReplyStream::default();
        let mut seen = Vec::new();
        let assignment = serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"{\"action\":\"plan\",\"text\":\"dispatch details"}});
        stream.push(format!("{assignment}\n").as_bytes(), &mut |text| {
            seen.push(text)
        });
        assert!(seen.is_empty());
    }

    #[test]
    fn incomplete_escape_keeps_previous_preview() {
        let mut stream = ReplyStream::default();
        let mut seen = Vec::new();
        let first = serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"{\"action\":\"reply\",\"text\":\"a"}});
        stream.push(format!("{first}\n").as_bytes(), &mut |text| seen.push(text));
        stream.last_update = None;
        let partial = serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"\\u4"}});
        stream.push(format!("{partial}\n").as_bytes(), &mut |text| {
            seen.push(text)
        });
        assert_eq!(seen, ["a"]);
        stream.last_update = None;
        let rest = serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"f60"}});
        stream.push(format!("{rest}\n").as_bytes(), &mut |text| seen.push(text));
        assert_eq!(seen, ["a", "a你"]);
    }
}
