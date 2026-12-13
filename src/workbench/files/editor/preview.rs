use gpui_kit::component::text::TextViewState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Entity, KeyDownEvent, ListOffset, Window, div, px};

use crate::file_text::PREVIEW_BYTES;
use crate::workbench::markdown;
use crate::workbench::ui::{Palette, col, ui_text};

use super::{EditorState, Rope};

pub(super) struct MarkdownPreview {
    state: Entity<TextViewState>,
    truncated: bool,
}

impl MarkdownPreview {
    pub(super) fn new(source: &Entity<EditorState>, cx: &mut App) -> Self {
        let (text, truncated) = source_prefix(source.read(cx).text());
        Self {
            state: cx.new(|cx| TextViewState::markdown(&text, cx)),
            truncated,
        }
    }

    pub(super) fn update(&mut self, source: &Rope, cx: &mut App) {
        let (text, truncated) = source_prefix(source);
        self.state.update(cx, |state, cx| state.set_text(&text, cx));
        self.truncated = truncated;
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.read(cx).focus_handle().clone().focus(window, cx);
    }

    pub(super) fn render(&self, id: u64, filename: &str, palette: Palette) -> impl IntoElement {
        let state = self.state.clone();
        col()
            .id(("editor-markdown-content", id))
            .size_full()
            .aria_label(format!("Markdown 预览：{filename}"))
            .text_size(ui_text(14.))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let list = state.read(cx).list_state();
                let page = list.viewport_bounds().size.height * 0.9;
                match event.keystroke.key.as_str() {
                    "up" => list.scroll_by(px(-40.)),
                    "down" => list.scroll_by(px(40.)),
                    "pageup" => list.scroll_by(-page),
                    "pagedown" => list.scroll_by(page),
                    "home" => list.scroll_to(ListOffset::default()),
                    "end" => list.scroll_to_end(),
                    _ => return,
                }
                window.refresh();
                window.prevent_default();
                cx.stop_propagation();
            })
            .when(self.truncated, |preview| {
                preview.child(
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .flex_shrink_0()
                        .bg(palette.tint)
                        .text_color(palette.muted)
                        .text_size(ui_text(12.))
                        .child("Markdown 预览显示源码的前 1 MiB。"),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .p(px(12.))
                    .child(markdown::render_state(&self.state).scrollable(true)),
            )
    }
}

fn source_prefix(source: &Rope) -> (String, bool) {
    let limit = PREVIEW_BYTES as usize;
    let end = source.floor_char_boundary(source.len().min(limit));
    let text = source.slice(..end).to_string();
    (
        markdown::normalize_math_delimiters(&text),
        end < source.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_limits_the_prefix_at_a_character_boundary() {
        let text = "a".repeat(PREVIEW_BYTES as usize - 1) + "字尾";
        let rope = Rope::from_str(&text);
        let (preview, truncated) = source_prefix(&rope);
        assert!(truncated);
        assert_eq!(preview.len(), PREVIEW_BYTES as usize - 1);
        assert_eq!(preview, &text[..preview.len()]);
        assert_eq!(rope, text.as_str());
    }

    #[test]
    fn preview_keeps_the_complete_source_at_the_limit() {
        let text = "a".repeat(PREVIEW_BYTES as usize - "字".len()) + "字";
        assert_eq!(source_prefix(&Rope::from_str(&text)), (text, false));
    }
}
