use gpui_kit::assets::IconName;
use gpui_kit::{AppContext, RenderOnce};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::OnceLock;

use gpui_kit::component::text::{
    InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
    MarkdownPlugin, TextView, TextViewState, TextViewStyle,
};
use gpui_kit::{
    App, ClickEvent, Entity, ImageSource, InteractiveElement, IntoElement, MouseButton, Overflow,
    ParentElement, Resource, Rgba, SharedString, StatefulInteractiveElement, StyleRefinement,
    Styled, Window, div, img,
};
use reqwest::Url;

// Keep parsed documents across viewport eviction. The state also contains the
// selection, so two messages with identical text must never share an entity.
#[derive(Clone, Default)]
pub(super) struct BotMarkdownCache(Rc<RefCell<Documents<Entity<TextViewState>>>>);

struct Document<T> {
    id: SharedString,
    source: SharedString,
    state: T,
}

struct Documents<T>(VecDeque<Document<T>>);

impl<T> Default for Documents<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<T: Clone> Documents<T> {
    fn resolve(
        &mut self,
        id: SharedString,
        source: SharedString,
        update: impl FnOnce(Option<T>, &str) -> T,
    ) -> T {
        const MAX_DOCUMENTS: usize = 128;
        const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;
        let previous = self
            .0
            .iter()
            .position(|doc| doc.id == id)
            .and_then(|index| self.0.remove(index));
        let state = match previous {
            Some(doc) if doc.source == source => doc.state,
            previous => update(
                previous.map(|doc| doc.state),
                &bot_display_markdown(&source),
            ),
        };
        if source.len() <= MAX_SOURCE_BYTES {
            self.0.push_front(Document {
                id,
                source,
                state: state.clone(),
            });
            let mut bytes = 0;
            let keep = self
                .0
                .iter()
                .take(MAX_DOCUMENTS)
                .take_while(|doc| {
                    bytes += doc.source.len();
                    bytes <= MAX_SOURCE_BYTES
                })
                .count();
            self.0.truncate(keep);
        }
        state
    }
}

#[cfg(test)]
mod cache_tests {
    use super::Documents;

    #[test]
    fn repeated_frames_reuse_documents_but_streams_and_selections_stay_independent() {
        let mut cache = Documents::default();
        let mut updates = 0;
        let mut render = |id: &'static str, text: &'static str| {
            cache.resolve(id.into(), text.into(), |old, display| {
                updates += 1;
                (
                    old.unwrap_or((updates, String::new())).0,
                    display.to_owned(),
                )
            })
        };
        let first = render("first", "line\ntwo");
        assert_eq!(first, render("first", "line\ntwo"));
        assert_ne!(first.0, render("second", "line\ntwo").0);
        let changed = render("first", "line\nnew");
        assert_eq!(changed, (first.0, "line  \nnew".to_owned()));
        assert_eq!(updates, 3);
    }

    #[test]
    fn cache_evicts_oldest_and_does_not_keep_oversized_sources() {
        let mut cache = Documents::default();
        for i in 0..150 {
            cache.resolve(i.to_string().into(), "reply".into(), |_, _| ());
        }
        assert_eq!(cache.0.len(), 128);
        assert_eq!(cache.0.front().unwrap().id.as_str(), "149");
        cache.resolve(
            "long".into(),
            "x".repeat(2 * 1024 * 1024 + 1).into(),
            |_, _| (),
        );
        assert_eq!(cache.0.len(), 128);
        assert!(cache.0.iter().all(|doc| doc.id != "long"));
    }
}

#[derive(IntoElement)]
pub(super) struct BotDocument {
    cache: BotMarkdownCache,
    id: SharedString,
    source: SharedString,
    owner: gpui_kit::WeakEntity<super::Workbench>,
    origin: Option<super::bot_links::LinkOrigin>,
}

impl BotMarkdownCache {
    pub(super) fn render(
        &self,
        id: impl Into<SharedString>,
        source: &str,
        owner: gpui_kit::WeakEntity<super::Workbench>,
        origin: Option<super::bot_links::LinkOrigin>,
    ) -> BotDocument {
        BotDocument {
            cache: self.clone(),
            id: id.into(),
            source: source.into(),
            owner,
            origin,
        }
    }
}

impl RenderOnce for BotDocument {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            cache,
            id,
            source,
            owner,
            origin,
        } = self;
        let state = cache
            .0
            .borrow_mut()
            .resolve(id, source, |existing, display| {
                if let Some(state) = existing {
                    state.update(cx, |state, cx| state.set_text(display, cx));
                    state
                } else {
                    cx.new(|cx| TextViewState::markdown(display, cx))
                }
            });
        // Link destinations depend on the current run and working directory.
        render_state(&state).on_link_click(move |destination, event, window, cx| {
            if !activate_link(event) {
                return;
            }
            if let Some(url) = web_link(destination) {
                cx.open_url(url.as_str());
            } else {
                let _ = owner.update(cx, |view, cx| {
                    view.open_bot_file_link(origin.clone(), destination, window, cx)
                });
            }
        })
    }
}

pub(super) fn activate_link(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(click) => {
            matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
        }
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    }
}

/// Use an existing Markdown state when the caller owns focus and scroll state.
pub(super) fn render_state(state: &Entity<TextViewState>) -> TextView {
    configure(TextView::new(state))
}

fn configure(view: TextView) -> TextView {
    let mut table = StyleRefinement::default();
    table.overflow.x = Some(Overflow::Scroll);

    view.min_w_0()
        .markdown_extensions(math_extensions())
        .style(TextViewStyle::default().table(table))
        .image_source(|_| {
            // Bot and SFTP documents may reference private files or remote URLs.
            // Use the bundled placeholder during both measurement and paint.
            ImageSource::Resource(Resource::Embedded(IconName::ImageOff.path()))
        })
        .on_link_click(|destination, event, _, cx| {
            if activate_link(event)
                && let Some(url) = web_link(destination)
            {
                cx.open_url(url.as_str());
            }
        })
}

fn math_extensions() -> MarkdownExtensions {
    static EXTENSIONS: OnceLock<MarkdownExtensions> = OnceLock::new();
    EXTENSIONS
        .get_or_init(|| {
            MarkdownExtensions::default()
                .plugin(MathPlugin(false))
                .plugin(MathPlugin(true))
                .plugin(MermaidPlugin)
        })
        .clone()
}

struct MermaidDiagram {
    image: std::sync::Arc<gpui_kit::Image>,
    width: f32,
    height: f32,
}

fn render_mermaid(source: &str) -> Option<MermaidDiagram> {
    if source.is_empty() || source.len() > 4096 || source.lines().count() > 100 {
        return None;
    }
    std::panic::catch_unwind(|| {
        let parsed = mermaid_rs_renderer::parse_mermaid(source).ok()?;
        let theme = mermaid_rs_renderer::Theme::modern();
        let config = mermaid_rs_renderer::LayoutConfig::default();
        let layout = mermaid_rs_renderer::compute_layout(&parsed.graph, &theme, &config);
        let size = mermaid_rs_renderer::measure_svg_dimensions(&layout, &config, None);
        if !size.width.is_finite()
            || !size.height.is_finite()
            || size.width <= 0.
            || size.height <= 0.
            || size.width > 4096.
            || size.height > 4096.
        {
            return None;
        }
        let svg = mermaid_rs_renderer::render_svg(&layout, &theme, &config);
        if svg.len() > 2 * 1024 * 1024 {
            return None;
        }
        let scale = (720. / size.width).min(1.);
        Some(MermaidDiagram {
            image: std::sync::Arc::new(gpui_kit::Image::from_bytes(
                gpui_kit::ImageFormat::Svg,
                svg.into_bytes(),
            )),
            width: size.width * scale,
            height: size.height * scale,
        })
    })
    .ok()
    .flatten()
}

struct MermaidPlugin;
impl MarkdownPlugin for MermaidPlugin {
    fn is_block(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "capterm-mermaid"
    }
    fn parse(
        &self,
        node: &::markdown::mdast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let ::markdown::mdast::Node::Code(code) = node else {
            return None;
        };
        if !code
            .lang
            .as_deref()
            .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
        {
            return None;
        }
        let diagram = render_mermaid(&code.value)?;
        let source = cx.node_source(node)?;
        Some(
            MarkdownNode::new(self.name().to_owned(), diagram)
                .text(source.to_owned())
                .markdown(source.to_owned()),
        )
    }
    fn render(&self, node: &MarkdownNode, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Some(diagram) = node.data::<MermaidDiagram>() else {
            return div().child(node.as_text().to_owned()).into_any_element();
        };
        div()
            .id((
                "mermaid-block",
                node.source_range().map_or(0, |range| range.start),
            ))
            .overflow_x_scroll()
            .child(
                img(diagram.image.clone())
                    .w(gpui_kit::px(diagram.width))
                    .h(gpui_kit::px(diagram.height))
                    .flex_shrink_0(),
            )
            .into_any_element()
    }
}

struct MathPlugin(bool);

impl MarkdownPlugin for MathPlugin {
    fn is_block(&self) -> bool {
        self.0
    }
    fn name(&self) -> &str {
        if self.0 {
            "capterm-math-block"
        } else {
            "capterm-math-inline"
        }
    }

    fn parse(
        &self,
        node: &::markdown::mdast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        use ::markdown::mdast::Node;
        let source = cx.node_source(node)?;
        let value = match (self.0, node) {
            (false, Node::InlineMath(value)) => &value.value,
            (true, Node::Math(value)) => &value.value,
            (true, Node::Code(code)) if code.lang.as_deref() == Some("math") => &code.value,
            (true, Node::Paragraph(p)) if source.starts_with("$$") && source.ends_with("$$") => {
                let [Node::InlineMath(math)] = p.children.as_slice() else {
                    return None;
                };
                &math.value
            }
            _ => return None,
        };
        if !self.0
            && node.position().is_some_and(|position| {
                looks_like_currency_pair(source, cx.source(), position.end.offset)
            })
        {
            // A pair of prices such as "$5 and $10" must remain prose.
            return None;
        }
        let formula = super::math::render(value, self.0);
        if formula.is_none() && !self.0 {
            return None;
        }
        Some(
            MarkdownNode::new(self.name().to_owned(), formula)
                .text(source.to_owned())
                .markdown(source.to_owned()),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, _: &mut App) -> impl IntoElement {
        let Some(Some(formula)) = node.data::<Option<super::math::Formula>>() else {
            return div().child(node.as_text().to_owned()).into_any_element();
        };
        let style = window.text_style();
        let size = style.font_size.to_pixels(window.rem_size());
        let color = color_bytes(style.color.into());
        div()
            .id(("math-block", node.source_range().map_or(0, |r| r.start)))
            .overflow_x_scroll()
            .child(
                img(formula.image(color))
                    .w(size * formula.width)
                    .h(size * formula.height)
                    .flex_shrink_0(),
            )
            .into_any_element()
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        _: &mut Window,
        _: &mut App,
    ) -> Option<InlineElement> {
        let formula = node.data::<Option<super::math::Formula>>()?.as_ref()?;
        let size = context.font_size();
        let color = color_bytes(context.text_style().color.into());
        Some(
            InlineElement::new(
                img(formula.image(color))
                    .w(size * formula.width)
                    .h(size * formula.height),
            )
            .with_baseline(size * formula.baseline),
        )
    }
}

fn looks_like_currency_pair(literal: &str, source: &str, end: usize) -> bool {
    literal.starts_with('$')
        && literal.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
        && source.as_bytes().get(end).is_some_and(u8::is_ascii_digit)
}

fn color_bytes(color: Rgba) -> [u8; 3] {
    [color.r, color.g, color.b].map(|component| (component.clamp(0., 1.) * 255.).round() as u8)
}

pub(super) fn web_link(destination: &str) -> Option<Url> {
    let (scheme, _) = destination.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let url = Url::parse(destination).ok()?;
    (url.has_host() && url.username().is_empty() && url.password().is_none()).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::{render_mermaid, web_link};

    #[test]
    fn mermaid_renders_offline_and_rejects_oversized_sources() {
        let diagram = render_mermaid("flowchart LR\nA[Start] --> B[Done]").unwrap();
        assert!(diagram.width > 0. && diagram.height > 0.);
        assert!(diagram.image.bytes.starts_with(b"<svg"));
        assert!(render_mermaid(&"x".repeat(4097)).is_none());
    }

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

    #[test]
    fn currency_pairs_are_not_claimed_as_inline_math() {
        fn candidate(source: &str) -> Option<(&str, usize)> {
            let mut options = ::markdown::ParseOptions::gfm();
            options.constructs.math_text = true;
            let tree = ::markdown::to_mdast(source, &options).unwrap();
            fn find(node: &::markdown::mdast::Node) -> Option<std::ops::Range<usize>> {
                if matches!(node, ::markdown::mdast::Node::InlineMath(_)) {
                    let position = node.position()?;
                    return Some(position.start.offset..position.end.offset);
                }
                node.children()?.iter().find_map(find)
            }
            let range = find(&tree)?;
            Some((&source[range.clone()], range.end))
        }
        let prices = "$5 and $10";
        let (literal, end) = candidate(prices).unwrap();
        assert!(super::looks_like_currency_pair(literal, prices, end));
        let formula = "$5 + 3$ total";
        let (literal, end) = candidate(formula).unwrap();
        assert!(!super::looks_like_currency_pair(literal, formula, end));
    }
}

// Older transcripts joined separate CLI messages with one newline. Render
// ordinary prose line breaks explicitly, while leaving Markdown code and
// other structural syntax untouched. Stored text and copy-button output stay intact.
fn bot_display_markdown(source: &str) -> String {
    let normalized = normalize_math_delimiters(source);
    let source = normalized.as_str();
    if !source.contains('\n') {
        return normalized;
    }
    fn collect(node: &::markdown::mdast::Node, source: &str, breaks: &mut Vec<usize>) {
        if let Some(position) = node.position()
            && (matches!(node, ::markdown::mdast::Node::Text(_))
                || (matches!(node, ::markdown::mdast::Node::InlineMath(_))
                    && looks_like_currency_pair(
                        &source[position.start.offset..position.end.offset],
                        source,
                        position.end.offset,
                    )))
        {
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
        } else if let Some(children) = node.children() {
            for child in children {
                collect(child, source, breaks);
            }
        }
    }

    let mut options = ::markdown::ParseOptions::gfm();
    options.constructs.math_text = true;
    options.constructs.math_flow = true;
    let Ok(root) = ::markdown::to_mdast(source, &options) else {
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

// CLI replies also commonly use LaTeX's \( ... \) and \[ ... \]
// delimiters. Normalize just those delimiters, never code, links or an
// already-recognized dollar formula. Stored and copy-button text stays intact.
pub(super) fn normalize_math_delimiters(source: &str) -> String {
    if !source.contains("\\(") && !source.contains("\\[") {
        return source.to_owned();
    }
    let mut options = ::markdown::ParseOptions::gfm();
    options.constructs.math_text = true;
    options.constructs.math_flow = true;
    let Ok(root) = ::markdown::to_mdast(source, &options) else {
        return source.to_owned();
    };
    fn protect(node: &::markdown::mdast::Node, ranges: &mut Vec<std::ops::Range<usize>>) {
        use ::markdown::mdast::Node;
        if matches!(
            node,
            Node::Code(_)
                | Node::InlineCode(_)
                | Node::Math(_)
                | Node::InlineMath(_)
                | Node::Link(_)
                | Node::LinkReference(_)
                | Node::Image(_)
                | Node::ImageReference(_)
                | Node::Definition(_)
                | Node::Html(_)
        ) {
            if let Some(pos) = node.position() {
                ranges.push(pos.start.offset..pos.end.offset);
            }
        } else if let Some(children) = node.children() {
            for child in children {
                protect(child, ranges);
            }
        }
    }
    let mut ranges = Vec::new();
    protect(&root, &mut ranges);
    let mut protected = ranges.into_iter().peekable();
    let mut opening = None;
    let mut changes = Vec::new();
    let mut line_start = 0;
    let mut slashes = 0;
    for (i, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            line_start = i + 1;
            if matches!(opening, Some((_, false))) {
                opening = None;
            }
        }
        if byte == b'\\' {
            slashes += 1;
            continue;
        }
        let escaped = slashes % 2 == 1;
        slashes = 0;
        if !escaped || !matches!(byte, b'(' | b'[' | b')' | b']') {
            continue;
        }
        let at = i - 1;
        while protected.peek().is_some_and(|r| r.end <= at) {
            let range = protected.next().unwrap();
            if opening.is_some_and(|(start, _)| start < range.end) {
                opening = None;
            }
        }
        if protected.peek().is_some_and(|r| r.contains(&at)) {
            continue;
        }
        if matches!(byte, b'(' | b'[') {
            let block = byte == b'[';
            if !block || source[line_start..at].trim().is_empty() {
                opening = Some((at, block));
            }
            continue;
        }
        let Some((start, block)) = opening else {
            continue;
        };
        if block != (byte == b']') {
            continue;
        }
        opening = None;
        let body = &source[start + 2..at];
        if body.trim().is_empty() || body.contains('$') {
            continue;
        }
        if block
            && !source[i + 1..]
                .split('\n')
                .next()
                .unwrap_or_default()
                .trim()
                .is_empty()
        {
            continue;
        }
        if block {
            changes.push((
                start,
                if body.starts_with('\n') || body.starts_with("\r\n") {
                    "$$"
                } else {
                    "$$\n"
                },
            ));
            changes.push((at, if body.ends_with('\n') { "$$" } else { "\n$$" }));
        } else {
            changes.push((start, "$"));
            changes.push((at, "$"));
        }
    }
    let mut output = String::with_capacity(source.len());
    let mut last = 0;
    for (at, replacement) in changes {
        output.push_str(&source[last..at]);
        output.push_str(replacement);
        last = at + 2;
    }
    output.push_str(&source[last..]);
    output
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

    #[test]
    fn currency_does_not_swallow_prose_line_breaks() {
        assert_eq!(bot_display_markdown("$5\nand $10"), "$5  \nand $10");
        assert_eq!(
            bot_display_markdown("Cost $5\nor $10.\n\n$x^2$"),
            "Cost $5  \nor $10.\n\n$x^2$"
        );
    }

    #[test]
    fn prose_line_breaks_do_not_change_multiline_formulas() {
        let source = "before\nnext\n\n$$\n\\frac{1}{2}\n+ x^2\n$$\n\n`$x$`";
        assert_eq!(
            bot_display_markdown(source),
            "before  \nnext\n\n$$\n\\frac{1}{2}\n+ x^2\n$$\n\n`$x$`"
        );
    }

    #[test]
    fn normalizes_latex_delimiters_without_touching_code_or_links() {
        let source = "Inline \\(x^2\\) and `\\(code\\)` plus [link](file\\(x\\)).\n\n\\[\n\\frac{1}{2}\n\\]\n\n```text\n\\(code\\)\n```";
        assert_eq!(
            super::normalize_math_delimiters(source),
            "Inline $x^2$ and `\\(code\\)` plus [link](file\\(x\\)).\n\n$$\n\\frac{1}{2}\n$$\n\n```text\n\\(code\\)\n```"
        );
        assert_eq!(
            super::normalize_math_delimiters(r"escaped \\(x\\)"),
            r"escaped \\(x\\)"
        );
    }

    #[test]
    fn normalized_reply_parses_as_inline_and_display_math() {
        let text = bot_display_markdown("Value \\(x^2\\).\n\n\\[\\frac{1}{2}\\]");
        let mut options = ::markdown::ParseOptions::gfm();
        options.constructs.math_text = true;
        options.constructs.math_flow = true;
        let tree = ::markdown::to_mdast(&text, &options).unwrap();
        use ::markdown::mdast::Node;
        let [Node::Paragraph(p), Node::Math(block)] = tree.children().unwrap().as_slice() else {
            panic!("expected a paragraph and a display formula")
        };
        assert!(matches!(&p.children[1], Node::InlineMath(math) if math.value == "x^2"));
        assert_eq!(block.value, r"\frac{1}{2}");
    }
}
