use gpui_kit::component::text::TextViewState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Entity, KeyDownEvent, ListOffset, Window, div, px};

use crate::file_text::PREVIEW_BYTES;
use crate::workbench::markdown;
use crate::workbench::ui::{Palette, col, ui_text};

use super::{EditorState, Rope};
use std::{collections::HashMap, sync::Arc};
mod images;
pub(super) use images::{load_images, load_link_image};

pub(super) struct MarkdownPreview {
    state: Entity<TextViewState>,
    truncated: bool,
    headings: std::sync::Arc<Vec<(String, std::ops::Range<usize>)>>,
    pub(super) image_paths: Vec<String>,
    pub(super) image_generation: u64,
    pub(super) image_loading: Option<tokio::task::AbortHandle>,
    pub(super) image_identity: Arc<()>,
    pub(super) images: Arc<HashMap<String, Arc<gpui_kit::Image>>>,
}

impl Drop for MarkdownPreview {
    fn drop(&mut self) {
        if let Some(task) = self.image_loading.take() {
            task.abort();
        }
    }
}

impl MarkdownPreview {
    pub(super) fn new(source: &Entity<EditorState>, cx: &mut App) -> Self {
        let (text, truncated) = source_prefix(source.read(cx).text());
        let mut preview = Self::from_text(&text, truncated, cx);
        preview.image_paths = image_paths(&text);
        preview
    }

    pub(super) fn from_text(text: &str, truncated: bool, cx: &mut App) -> Self {
        Self {
            state: cx.new(|cx| TextViewState::markdown(text, cx)),
            truncated,
            headings: std::sync::Arc::new(headings(text)),
            image_paths: Vec::new(),
            image_generation: 0,
            image_loading: None,
            image_identity: Arc::new(()),
            images: Arc::new(HashMap::new()),
        }
    }

    pub(super) fn update(&mut self, source: &Rope, cx: &mut App) {
        let (text, truncated) = source_prefix(source);
        self.state.update(cx, |state, cx| state.set_text(&text, cx));
        self.truncated = truncated;
        self.headings = std::sync::Arc::new(headings(&text));
        let paths = image_paths(&text);
        if paths != self.image_paths {
            self.image_paths = paths;
            self.reset_images(cx);
        }
    }

    pub(super) fn reset_images(&mut self, cx: &mut App) {
        if let Some(task) = self.image_loading.take() {
            task.abort();
        }
        self.image_generation = self.image_generation.wrapping_add(1);
        self.images = Arc::new(HashMap::new());
        self.invalidate_images(cx);
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.read(cx).focus_handle().clone().focus(window, cx);
    }

    pub(super) fn invalidate_images(&self, cx: &mut App) {
        self.state
            .update(cx, |state, cx| state.invalidate_inline_layout(cx));
    }

    pub(super) fn render(
        &self,
        id: u64,
        filename: &str,
        palette: Palette,
        open_file: impl Fn(&str, &mut Window, &mut App) + Send + Sync + 'static,
    ) -> impl IntoElement {
        let state = self.state.clone();
        let link_state = self.state.clone();
        let headings = self.headings.clone();
        let images = self.images.clone();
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
                div().flex_1().min_h_0().overflow_hidden().p(px(12.)).child(
                    markdown::render_state(&self.state)
                        .scrollable(true)
                        .image_source(move |uri| {
                            if let Some(image) = images.get(uri.as_ref()) {
                                gpui_kit::ImageSource::Image(image.clone())
                            } else {
                                gpui_kit::ImageSource::Resource(gpui_kit::Resource::Embedded(
                                    gpui_kit::assets::IconName::ImageOff.path(),
                                ))
                            }
                        })
                        .on_link_click(move |destination, event, window, cx| {
                            if !markdown::activate_link(event) {
                                return;
                            }
                            if let Some(fragment) = destination.strip_prefix('#') {
                                let fragment = percent_encoding::percent_decode_str(fragment)
                                    .decode_utf8_lossy();
                                if let Some((_, source)) =
                                    headings.iter().find(|(id, _)| id == &*fragment)
                                {
                                    link_state.update(cx, |state, cx| {
                                        if let Some(range) =
                                            state.rendered_text().range_for_source(source.clone())
                                        {
                                            let _ = state.reveal_range(range, cx);
                                        }
                                    });
                                }
                                return;
                            }
                            if let Some(url) = markdown::web_link(destination) {
                                cx.open_url(url.as_str());
                            } else {
                                open_file(destination, window, cx);
                            }
                        }),
                ),
            )
    }
}

pub(super) fn image_paths(source: &str) -> Vec<String> {
    fn collect(
        node: &::markdown::mdast::Node,
        definitions: &mut HashMap<String, String>,
        references: &mut Vec<String>,
        paths: &mut Vec<String>,
    ) {
        match node {
            ::markdown::mdast::Node::Image(image) => paths.push(image.url.clone()),
            ::markdown::mdast::Node::ImageReference(image) => {
                references.push(image.identifier.to_lowercase())
            }
            ::markdown::mdast::Node::Definition(definition) => {
                definitions
                    .entry(definition.identifier.to_lowercase())
                    .or_insert_with(|| definition.url.clone());
            }
            _ => {}
        }
        if let Some(children) = node.children() {
            for child in children {
                collect(child, definitions, references, paths);
            }
        }
    }
    let mut paths = Vec::new();
    if let Ok(root) = ::markdown::to_mdast(source, &::markdown::ParseOptions::gfm()) {
        let mut definitions = HashMap::new();
        let mut references = Vec::new();
        collect(&root, &mut definitions, &mut references, &mut paths);
        for id in references {
            if let Some(url) = definitions.get(&id) {
                paths.push(url.clone());
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| seen.insert(path.clone()));
    paths.truncate(32);
    paths
}

fn headings(source: &str) -> Vec<(String, std::ops::Range<usize>)> {
    use ::markdown::mdast::Node;
    let Ok(Node::Root(root)) = ::markdown::to_mdast(source, &::markdown::ParseOptions::gfm())
    else {
        return Vec::new();
    };
    let mut counts = std::collections::HashMap::<String, usize>::new();
    let mut used = std::collections::HashSet::new();
    root.children
        .iter()
        .filter_map(|node| {
            let Node::Heading(heading) = node else {
                return None;
            };
            let position = heading.position.as_ref()?;
            let title = node.to_string();
            let slug: String = title
                .to_lowercase()
                .chars()
                .filter_map(|ch| {
                    if ch.is_whitespace() {
                        Some('-')
                    } else if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                        Some(ch)
                    } else {
                        None
                    }
                })
                .collect();
            let count = counts.entry(slug.clone()).or_default();
            let mut id = if *count == 0 {
                slug.clone()
            } else {
                format!("{slug}-{}", *count)
            };
            *count += 1;
            while !used.insert(id.clone()) {
                id = format!("{slug}-{}", *count);
                *count += 1;
            }
            Some((id, position.start.offset..position.end.offset))
        })
        .collect()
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

    #[test]
    fn heading_fragments_handle_formatting_unicode_and_duplicates() {
        let found = headings("# Hello *world*!\n\n## 中文 标题\n\n# Hello world!\n");
        assert_eq!(
            found.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            ["hello-world", "中文-标题", "hello-world-1"]
        );
    }

    #[test]
    fn collects_inline_and_reference_images_without_code_examples() {
        let paths = image_paths(
            "![first](a.png)\n![again][x]\n\n[x]: images/b%20c.jpg\n\n```md\n![no](ignored.png)\n```",
        );
        assert_eq!(paths, ["a.png", "images/b%20c.jpg"]);
    }

    #[tokio::test]
    async fn loads_relative_images_from_the_document_directory() {
        let dir = tempfile::tempdir().unwrap();
        image::RgbaImage::new(3, 2)
            .save(dir.path().join("picture.png"))
            .unwrap();
        let images = load_images(
            super::super::FileSource::Local,
            dir.path().to_string_lossy().into_owned(),
            false,
            vec![
                "picture.png".into(),
                "missing.png".into(),
                "https://example.org/picture.png".into(),
            ],
        )
        .await;
        assert!(images.contains_key("picture.png"));
        assert_eq!(images.len(), 1);
    }
}
