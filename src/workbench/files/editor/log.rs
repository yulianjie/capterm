use std::{ops::Range, rc::Rc, sync::LazyLock};

use gpui_kit::{
    Context, HighlightStyle, SharedString, Window,
    component::input::{
        EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, Rope, RopeExt,
    },
};
use regex::{Match, Regex};

pub(super) const LANGUAGE: &str = "log";
pub(super) const LABEL: &str = "日志";
const HEADER_BYTES: usize = 4096;

static FIELDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?x)",
        r"^\s*\[?(?P<time>",
        r"(?:[0-9]{4}[-/][0-9]{2}[-/][0-9]{2}[T\ ]|[A-Z][a-z]{2}\s+[0-9]{1,2}\s+)?",
        r"[0-9]{2}:[0-9]{2}:[0-9]{2}(?:[.,][0-9]+)?(?:Z|[+-][0-9]{2}:?[0-9]{2})?",
        r")",
        r"|\[(?P<bracketed>(?i:TRACE|DEBUG|INFO|NOTICE|WARN(?:ING)?|ERR(?:OR)?|FATAL|CRITICAL|PANIC))\]",
        r#"|"(?i:level|severity)"\s*:\s*"(?P<json>(?i:TRACE|DEBUG|INFO|NOTICE|WARN(?:ING)?|ERR(?:OR)?|FATAL|CRITICAL|PANIC))""#,
        r"|\b(?P<level>TRACE|DEBUG|INFO|NOTICE|WARN(?:ING)?|ERR(?:OR)?|FATAL|CRITICAL|PANIC)\b",
    ))
    .expect("log field pattern is valid")
});

pub(super) fn install(state: &mut EditorState, cx: &mut Context<EditorState>) {
    state.set_highlighter_factory(
        Rc::new(|language| {
            (language == LANGUAGE)
                .then(|| Box::new(LogHighlighter::default()) as Box<dyn InputHighlighter>)
        }),
        cx,
    );
}

#[derive(Default)]
struct LogHighlighter {
    text: Rope,
}

impl InputHighlighter for LogHighlighter {
    fn language(&self) -> SharedString {
        LANGUAGE.into()
    }

    fn update(
        &mut self,
        _: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut Context<EditorState>,
    ) {
        self.text = text.clone();
    }

    fn update_batch(
        &mut self,
        edits: &[(InputEdit, Rope)],
        _: bool,
        _: &mut Window,
        _: &mut Context<EditorState>,
    ) {
        if let Some((_, text)) = edits.last() {
            self.text = text.clone();
        }
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut styles = Vec::new();
        let end = range.end.min(self.text.len());
        let mut offset = range.start;
        if offset < end {
            let first_line = self.text.offset_to_point(offset).row;
            for row in first_line..self.text.lines_len() {
                let line_start = self.text.line_start_offset(row);
                if line_start >= end {
                    break;
                }
                let line = self.text.slice_line(row);
                let header_end =
                    line.char_to_byte_idx(line.byte_to_char_idx(line.len().min(HEADER_BYTES)));
                let header = line.slice(..header_end);
                let header = header
                    .as_str()
                    .map_or_else(|| header.to_string().into(), std::borrow::Cow::Borrowed);
                for (field, syntax) in fields(&header) {
                    let start = (line_start + field.start()).max(offset);
                    let finish = (line_start + field.end()).min(end);
                    if start >= finish {
                        continue;
                    }
                    if start > offset {
                        styles.push((offset..start, HighlightStyle::default()));
                    }
                    styles.push((start..finish, resolver.style(syntax).unwrap_or_default()));
                    offset = finish;
                }
            }
        }
        if offset < range.end {
            styles.push((offset..range.end, HighlightStyle::default()));
        }
        styles
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

fn fields(line: &str) -> impl Iterator<Item = (Match<'_>, &'static str)> {
    FIELDS.captures_iter(line).filter_map(|captures| {
        if let Some(time) = captures.name("time") {
            return Some((time, "property"));
        }
        let level = captures
            .name("bracketed")
            .or_else(|| captures.name("json"))
            .or_else(|| captures.name("level"))?;
        let syntax = match level.as_str().to_ascii_uppercase().as_str() {
            "TRACE" | "DEBUG" => "comment",
            "INFO" | "NOTICE" => "function",
            "WARN" | "WARNING" => "constant",
            _ => "tag",
        };
        Some((level, syntax))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_timestamp_and_log_levels_with_unicode_messages() {
        let examples = [
            (
                "2026-12-04T10:10:57.423Z [Warning] 中文",
                vec![
                    ("2026-12-04T10:10:57.423Z", "property"),
                    ("Warning", "constant"),
                ],
            ),
            (
                "Dec  4 10:10:57 host worker ERROR 中文",
                vec![("Dec  4 10:10:57", "property"), ("ERROR", "tag")],
            ),
            (
                r#"{"level":"debug","message":"中文"}"#,
                vec![("debug", "comment")],
            ),
            ("INFO 中文", vec![("INFO", "function")]),
            ("plain debug message", vec![]),
        ];
        for (line, expected) in examples {
            let actual = fields(line)
                .map(|(field, style)| (field.as_str(), style))
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn style_ranges_include_unstyled_text_and_clip_visible_tokens() {
        struct Resolver;
        impl HighlightStyleResolver for Resolver {
            fn style(&self, _: &str) -> Option<HighlightStyle> {
                Some(HighlightStyle {
                    color: Some(gpui_kit::rgb(0xc98500).into()),
                    ..Default::default()
                })
            }
        }
        let text = "中文 ERROR 中文\nINFO 消息";
        let log = LogHighlighter {
            text: Rope::from_str(text),
        };
        let error = text.find("ERROR").unwrap();
        let next = text.find("INFO").unwrap();
        let styles = log.styles(&(error + 1..next + 2), &Resolver);
        assert_eq!(styles.len(), 3);
        assert_eq!(styles[0].0, error + 1..error + 5);
        assert!(styles[0].1.color.is_some());
        assert_eq!(styles[1], (error + 5..next, HighlightStyle::default()));
        assert_eq!(styles[2].0, next..next + 2);
        assert!(styles[2].1.color.is_some());
    }
}
