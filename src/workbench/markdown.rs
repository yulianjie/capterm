use gpui_kit::assets::IconName;
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::{
    ClickEvent, ElementId, Entity, ImageSource, MouseButton, Overflow, Resource, SharedString,
    StyleRefinement, Styled,
};
use reqwest::Url;

/// Use a stable ID so GPUI can retain parsing and selection state across renders.
pub(super) fn render(id: impl Into<ElementId>, source: impl Into<SharedString>) -> TextView {
    configure(TextView::markdown(id, source))
}

pub(super) fn render_bot(id: impl Into<ElementId>, source: &str) -> TextView {
    render(id, bot_display_markdown(source))
}

/// Use an existing Markdown state when the caller owns focus and scroll state.
pub(super) fn render_state(state: &Entity<TextViewState>) -> TextView {
    configure(TextView::new(state))
}

fn configure(view: TextView) -> TextView {
    let mut table = StyleRefinement::default();
    table.overflow.x = Some(Overflow::Scroll);

    view.min_w_0()
        .style(TextViewStyle::default().table(table))
        .image_source(|_| {
            // Bot and SFTP documents may reference private files or remote URLs.
            // Use the bundled placeholder during both measurement and paint.
            ImageSource::Resource(Resource::Embedded(IconName::ImageOff.path()))
        })
        .on_link_click(|destination, event, _, cx| {
            let activate = match event {
                ClickEvent::Mouse(click) => {
                    matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
                }
                ClickEvent::Keyboard(_) => true,
                ClickEvent::Touch(click) => !click.long_press,
            };
            if activate && let Some(url) = web_link(destination) {
                cx.open_url(url.as_str());
            }
        })
}

fn web_link(destination: &str) -> Option<Url> {
    let (scheme, _) = destination.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let url = Url::parse(destination).ok()?;
    (url.has_host() && url.username().is_empty() && url.password().is_none()).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::web_link;

    #[test]
    fn only_explicit_web_links_are_opened() {
        assert_eq!(
            web_link("HTTPS://example.org/文档#install")
                .unwrap()
                .as_str(),
            "https://example.org/%E6%96%87%E6%A1%A3#install"
        );
        assert!(web_link("http://127.0.0.1:8080/").is_some());

        for destination in [
            "javascript:alert(1)",
            "file:///C:/Windows",
            "data:text/html,example",
            "vscode://file/c:/README.md",
            "//example.org/",
            "#install",
            "../README.md",
            "https:example.org",
            "http://",
            "https://example.org@another.example/",
        ] {
            assert!(web_link(destination).is_none(), "{destination}");
        }
    }
}

// Older transcripts joined separate CLI messages with one newline. Render
// ordinary prose line breaks explicitly, while leaving Markdown code and
// other structural syntax untouched. Stored text and copy-button output stay intact.
fn bot_display_markdown(source: &str) -> String {
    if !source.contains('\n') {
        return source.to_owned();
    }
    fn collect(node: &::markdown::mdast::Node, source: &str, breaks: &mut Vec<usize>) {
        if let ::markdown::mdast::Node::Text(text) = node {
            if let Some(position) = &text.position {
                let start = position.start.offset;
                let end = position.end.offset;
                if let Some(slice) = source.get(start..end) {
                    for (offset, _) in slice.match_indices('\n') {
                        let at = start + offset;
                        breaks.push(if at > 0 && source.as_bytes()[at - 1] == b'\r' {
                            at - 1
                        } else {
                            at
                        });
                    }
                }
            }
        } else if let Some(children) = node.children() {
            for child in children {
                collect(child, source, breaks);
            }
        }
    }

    let Ok(root) = ::markdown::to_mdast(source, &::markdown::ParseOptions::gfm()) else {
        return source.to_owned();
    };
    let mut breaks = Vec::new();
    collect(&root, source, &mut breaks);
    breaks.sort_unstable();
    breaks.dedup();
    let mut result = String::with_capacity(source.len() + breaks.len() * 2);
    let mut start = 0;
    for offset in breaks {
        result.push_str(&source[start..offset]);
        result.push_str("  ");
        start = offset;
    }
    result.push_str(&source[start..]);
    result
}

#[cfg(test)]
mod display_line_break_tests {
    use super::bot_display_markdown;

    #[test]
    fn preserves_prose_lines_without_altering_code_or_structures() {
        let source =
            "First line\nSecond **bold** line\n\n```text\ncode\nmore\n```\n\n- item\n- next\n";
        assert_eq!(
            bot_display_markdown(source),
            "First line  \nSecond **bold** line\n\n```text\ncode\nmore\n```\n\n- item\n- next\n"
        );
    }

    #[test]
    fn preserves_list_and_quote_prefixes_and_existing_hard_breaks() {
        let source = "> first\n> second\n\n- item\n  continuation\n- next\n\nline  \nbreak\n\n    indented\n    code";
        assert_eq!(
            bot_display_markdown(source),
            "> first  \n> second\n\n- item  \n  continuation\n- next\n\nline  \nbreak\n\n    indented\n    code"
        );
    }
}
