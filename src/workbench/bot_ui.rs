mod chrome;
mod conversation_settings;
mod flow;
mod form;
mod inspector;
mod navigation;
mod notices;
mod project;
mod room;
mod shell;
mod task_avatar;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Context as _;
use gpui_kit::assets::IconName;
use gpui_kit::base::{SelectableText, TextSelection};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::{Dialog, DialogEntrance};
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::{ScrollableElement, Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, Theme, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::bot::attachments::{ImageAttachment, image_message};
use crate::bot::board::TaskStatus;
use crate::bot::conversation::{MainTurn, mention, parse_message};
use crate::bot::{
    ActivityKind, BotActivity, BotCli, BotConversation, BotDefinition, BotRun, BotRunStatus,
    CoordinatorChoice,
};

use super::Workbench;
use super::markdown;
use super::ui::{
    Palette, button, col, icon, icon_tool, input, menu_action, primary, row, target, ui_text,
};
use inspector::preview;

use navigation::{avatar_color, bot_avatar};
const TRANSCRIPT_PAGE: usize = 14;
const TRANSCRIPT_JUMP_DISTANCE: Pixels = px(48.);
const LONG_MESSAGE_BYTES: usize = 16 * 1024;

fn visible_run_reply(run: &BotRun, streaming: bool) -> &str {
    if streaming || !run.status.is_running() {
        &run.output
    } else {
        ""
    }
}

fn visible_run_activity(
    run: &BotRun,
    streaming: bool,
) -> impl DoubleEndedIterator<Item = &BotActivity> + Clone {
    let show_notes = streaming || !run.status.is_running();
    // Plain CLI output can also be mirrored as an activity note.
    run.activity
        .iter()
        .filter(move |event| show_notes || event.kind != ActivityKind::Note)
}

fn inline_activity_offset(run: &BotRun, activity: &BotActivity, streaming: bool) -> Option<usize> {
    if !streaming && run.status.is_running() {
        return None;
    }
    activity
        .reply_offset
        .filter(|offset| run.output.is_char_boundary(*offset))
}

pub(super) struct BotWorkspaceUi {
    active: Option<String>,
    composer: Entity<TextareaState>,
    images: Vec<ImageAttachment>,
    model: Entity<InputState>,
    show_model: bool,
    drafts: HashMap<String, BotDraft>,
    history_page: usize,
    room_panels: HashMap<String, inspector::PanelUi>,
    flow: flow::FlowUi,
    panel: inspector::PanelUi,
    shell: shell::BotShell,
    search: Entity<InputState>,
    _search_events: Subscription,
    scroll: ScrollHandle,
    transcript_layout: flow::TranscriptLayout,
    markdown: markdown::BotMarkdownCache,
    scroll_extent: Rc<Cell<Pixels>>,
    error: Option<String>,
    _input_events: [Subscription; 2],
}

#[derive(Default)]
struct BotDraft {
    message: String,
    images: Vec<ImageAttachment>,
    model: String,
    reply: Option<(String, String, String)>,
}

impl BotWorkspaceUi {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder("与主助手对话，输入 @ 指定助手…")
        });
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("留空时使用默认模型"));
        let composer_events =
            cx.subscribe_in(
                &composer,
                window,
                |view, _, event, window, cx| match event {
                    InputEvent::PressEnter {
                        shift: false,
                        secondary: false,
                    } => {
                        view.send_bot_composer(window, cx);
                    }
                    InputEvent::Change => {
                        view.bot_ui.flow.mention_index = 0;
                        view.bot_ui.flow.mention_dismissed = None;
                        view.bot_ui
                            .flow
                            .mention_scroll
                            .set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }
                    InputEvent::Focus | InputEvent::Blur => cx.notify(),
                    _ => {}
                },
            );
        let model_events = cx.subscribe(&model, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索项目、会话和助手"));
        let search_events = cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify());
        Self {
            active: None,
            flow: Default::default(),
            panel: Default::default(),
            shell: Default::default(),
            search,
            _search_events: search_events,
            composer,
            images: Vec::new(),
            model,
            show_model: false,
            drafts: HashMap::new(),
            history_page: 0,
            room_panels: HashMap::new(),
            scroll: ScrollHandle::new(),
            transcript_layout: Default::default(),
            markdown: Default::default(),
            scroll_extent: Rc::new(Cell::new(px(0.))),
            error: None,
            _input_events: [composer_events, model_events],
        }
    }

    fn show_history_page(&mut self, page: usize) {
        self.history_page = page;
        self.scroll_extent.set(px(0.));
    }

    fn jump_to_latest(&mut self) {
        self.show_history_page(0);
        self.scroll
            .set_offset(point(px(0.), -self.scroll.max_offset().y));
        self.scroll.scroll_to_bottom();
    }

    fn can_jump_to_latest(&self, page: usize) -> bool {
        page != 0 || self.scroll.max_offset().y + self.scroll.offset().y > TRANSCRIPT_JUMP_DISTANCE
    }

    fn track_transcript_layout(&self, transcript: Div, follow_end: bool, show_jump: bool) -> Div {
        let scroll = self.scroll.clone();
        let scroll_extent = self.scroll_extent.clone();
        transcript.on_children_prepainted(move |_, window, _| {
            let extent = scroll.max_offset().y;
            let previous = scroll_extent.replace(extent);
            let offset = scroll.offset().y;
            let distance = extent + offset;
            // Streaming and Markdown reflow can increase the extent after rendering.
            let follow =
                follow_end && extent > previous && previous + offset <= px(1.) && distance > px(1.);
            if follow || show_jump != (distance > TRANSCRIPT_JUMP_DISTANCE) {
                let scroll = scroll.clone();
                let scroll_extent = scroll_extent.clone();
                let owner = window.current_view();
                window.on_next_frame(move |_, cx| {
                    if follow && scroll_extent.get() == extent && scroll.offset().y == offset {
                        scroll.scroll_to_bottom();
                    }
                    cx.notify(owner);
                });
            }
        })
    }
}

impl Workbench {
    fn choose_bot_avatar_image(
        &self,
        title: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
        on_done: impl FnOnce(
            &mut Self,
            Option<anyhow::Result<Arc<Image>>>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(title.into()),
        });
        let runtime = self.runtime.handle().clone();
        cx.spawn_in(window, async move |view, cx| {
            let loaded = match prompt.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => Some(
                        runtime
                            .spawn_blocking(move || crate::bot::avatar_image::read_local(&path))
                            .await
                            .context("读取头像图片失败")
                            .and_then(|result| result),
                    ),
                    None => None,
                },
                Ok(Err(error)) => Some(Err(error)),
                _ => None,
            };
            let _ = view.update_in(cx, |view, window, cx| on_done(view, loaded, window, cx));
        })
        .detach();
    }

    pub(super) fn focus_bot_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .active_bot_conversation()
            .is_some_and(|room| room.archived)
        {
            self.bot_ui.composer.focus_handle(cx).focus(window, cx);
        }
    }

    pub(super) fn active_bot_conversation(&self) -> Option<&BotConversation> {
        self.bot_ui.active.as_ref().and_then(|id| {
            self.bot_store.conversations.iter().find(|thread| {
                &thread.id == id && thread.project_id == self.bot_store.active_project_id
            })
        })
    }

    pub(super) fn selected_coordinator(&self) -> &CoordinatorChoice {
        if let Some(room) = self.active_bot_conversation() {
            &room.coordinator
        } else if let Some(project) = self.active_bot_project() {
            &project.coordinator
        } else {
            &self.bot_store.default_coordinator
        }
    }

    pub(super) fn select_bot_thread(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(room) = self
            .bot_store
            .conversations
            .iter()
            .find(|room| room.id == id)
        else {
            return;
        };
        let previous_project = self.bot_store.active_project_id.clone();
        let project = room.project_id.clone();
        let archived = room.archived;
        if project != previous_project
            && let Err(error) = self.change_bot_store(|store| store.select_project(&project), cx)
        {
            self.show_bot_ui_error(error, cx);
            return;
        }
        self.show_bot_project_archives(&project, archived, cx);
        self.activate_bot_thread(Some(id), &previous_project, window, cx);
    }

    pub(super) fn activate_created_bot_thread(
        &mut self,
        id: String,
        previous_project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.bot_store.active_project_id.clone();
        self.show_bot_project_archives(&project, false, cx);
        self.activate_bot_thread(Some(id), previous_project, window, cx);
    }

    fn activate_bot_thread(
        &mut self,
        id: Option<String>,
        previous_project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next_project = &self.bot_store.active_project_id;
        if self.bot_ui.active != id || previous_project != next_project {
            self.bot_link_generation = self.bot_link_generation.wrapping_add(1);
            self.pending_local_link = None;
            let ui = &mut self.bot_ui;
            let previous = std::mem::replace(&mut ui.active, id);
            let next_panel = ui
                .active
                .as_ref()
                .and_then(|id| ui.room_panels.remove(id))
                .unwrap_or_default();
            let prev_panel = std::mem::replace(&mut ui.panel, next_panel);
            if let Some(previous) = &previous {
                ui.room_panels.insert(previous.clone(), prev_panel);
            }
            let draft = BotDraft {
                reply: ui.flow.reply.take(),
                message: ui.composer.read(cx).value().to_string(),
                images: std::mem::take(&mut ui.images),
                model: ui.model.read(cx).value().to_string(),
            };
            let previous_key = previous.unwrap_or_else(|| format!("project:{previous_project}"));
            if draft.message.is_empty()
                && draft.images.is_empty()
                && draft.model.is_empty()
                && draft.reply.is_none()
            {
                ui.drafts.remove(&previous_key);
            } else {
                ui.drafts.insert(previous_key, draft);
            }
            let next_key = ui
                .active
                .clone()
                .unwrap_or_else(|| format!("project:{next_project}"));
            let draft = ui.drafts.remove(&next_key).unwrap_or_default();
            ui.images = draft.images;
            ui.show_model = !draft.model.is_empty();
            ui.composer
                .update(cx, |input, cx| input.set_value(draft.message, window, cx));
            ui.model
                .update(cx, |input, cx| input.set_value(draft.model, window, cx));
            ui.jump_to_latest();
            ui.error = None;
            ui.flow.reply = draft.reply;
            self.refresh_bot_reply_context(cx);
        }
        if let Some(r) = self.active_bot_conversation() {
            let id = r.id.clone();
            let n = r.tasks.len() + r.turns.len() + r.runs.len();
            self.bot_ui.shell.last_read.insert(id, n);
        }
        self.bot_ui.shell.nav_overlay = false;
        self.focus_bot_composer(window, cx);
        cx.notify();
    }

    fn insert_bot_mention(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .active_bot_conversation()
            .is_some_and(|room| room.archived)
        {
            return;
        }
        self.bot_ui.composer.update(cx, |input, cx| {
            if input.marked_text_range(window, cx).is_some() {
                return;
            }
            let value = input.value();
            let selection = input.selected_range();
            let range = mention_query(&value, &selection).map_or(selection, |(range, _)| range);
            let needs_space = value[..range.start]
                .chars()
                .next_back()
                .is_some_and(|ch| !ch.is_whitespace());
            let mention = format!("{} ", mention(name));
            let text = if needs_space {
                format!(" {mention}")
            } else {
                mention
            };
            let start = value[..range.start].encode_utf16().count();
            let end = value[..range.end].encode_utf16().count();
            input.replace_text_in_range(Some(start..end), &text, window, cx);
        });
        self.bot_ui.shell.nav_overlay = false;
        self.focus_bot_composer(window, cx);
        cx.notify();
    }

    fn show_bot_ui_error(&mut self, error: impl std::fmt::Display, cx: &mut Context<Self>) {
        self.bot_ui.error = Some(error.to_string());
        cx.notify();
    }

    fn send_bot_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .active_bot_conversation()
            .is_some_and(|room| room.archived)
        {
            return;
        }
        let value = self.bot_ui.composer.read(cx).value();
        let prompt = image_message(&value, &self.bot_ui.images);
        if prompt.trim().is_empty() {
            self.focus_bot_composer(window, cx);
            return;
        }
        if let Some((room, task, _)) = self.bot_ui.flow.reply.clone() {
            let waiting = self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == room)
                .and_then(|r| r.tasks.iter().find(|t| t.id == task))
                .is_some_and(|t| t.question.as_ref().is_some_and(|q| q.answer.is_none()));
            let result = if waiting {
                self.answer_bot_task(&room, &task, &prompt, window, cx)
            } else {
                self.reply_bot_task(&room, &task, &prompt, window, cx)
            };
            match result {
                Ok(()) => {
                    self.bot_ui.flow.reply = None;
                    self.bot_ui.error = None;
                    self.bot_ui.images.clear();
                    self.bot_ui
                        .composer
                        .update(cx, |input, cx| input.clean(window, cx));
                    self.focus_bot_composer(window, cx);
                    cx.notify();
                }
                Err(error) => self.show_bot_ui_error(format!("发送失败 · {error:#}"), cx),
            }
            return;
        }
        let thread = if let Some(thread) = self.active_bot_conversation() {
            thread.id.clone()
        } else {
            match self.new_bot_conversation(cx) {
                Ok(id) => {
                    self.bot_ui.active = Some(id.clone());
                    id
                }
                Err(error) => {
                    self.show_bot_ui_error(error, cx);
                    return;
                }
            }
        };
        let model = self.bot_ui.model.read(cx).value();
        let model = model.trim();
        match self.submit_main_turn(
            &thread,
            &prompt,
            (!model.is_empty()).then_some(model),
            window,
            cx,
        ) {
            Ok(()) => {
                self.select_graph_turn(None, cx);
                self.bot_ui.error = None;
                self.bot_ui.images.clear();
                self.bot_ui
                    .composer
                    .update(cx, |input, cx| input.clean(window, cx));
                self.bot_ui
                    .model
                    .update(cx, |input, cx| input.clean(window, cx));
                self.bot_ui.show_model = false;
                self.bot_ui.jump_to_latest();
                self.focus_bot_composer(window, cx);
                cx.notify();
            }
            Err(error) => self.show_bot_ui_error(format!("发送失败 · {error:#}"), cx),
        }
    }
}

fn coordinator_options(
    mut menu: PopupMenu,
    owner: &WeakEntity<Workbench>,
    room: Option<&str>,
    project: Option<&str>,
    distro: Option<&str>,
    active: &CoordinatorChoice,
) -> PopupMenu {
    for cli in std::iter::once(None).chain(BotCli::BUILTINS.into_iter().map(Some)) {
        let choice = CoordinatorChoice {
            cli,
            distribution: distro.map(str::to_owned),
            executable: if active.cli == cli && active.distribution.as_deref() == distro {
                active.executable.clone()
            } else {
                String::new()
            },
            bypass_permissions: active.cli == cli
                && active.distribution.as_deref() == distro
                && active.bypass_permissions,
        };
        let selected = &choice == active;
        menu = menu.item(
            coordinator_action(
                cli.map_or("自动选择", BotCli::label),
                owner,
                room,
                project,
                choice,
            )
            .checked(selected),
        );
    }
    menu
}

fn coordinator_action(
    label: &'static str,
    owner: &WeakEntity<Workbench>,
    room: Option<&str>,
    project: Option<&str>,
    choice: CoordinatorChoice,
) -> PopupMenuItem {
    let room = room.map(str::to_owned);
    let project = project.map(str::to_owned);
    menu_action(label, owner, move |view, _, cx| {
        if room.as_ref().is_some_and(|id| view.has_live_bot_round(id)) {
            return;
        }
        let result = view.change_bot_store(
            |store| match (&room, &project) {
                (None, Some(project)) => store.choose_project_coordinator(project, choice.clone()),
                _ => store.choose_coordinator(room.as_deref(), choice.clone()),
            },
            cx,
        );
        if let Err(error) = result {
            view.show_bot_ui_error(error, cx);
        }
    })
}

fn muted(text: impl IntoElement, p: Palette) -> Div {
    div()
        .text_size(ui_text(11.))
        .text_color(p.muted)
        .child(text)
}

fn heading(text: impl IntoElement) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(ui_text(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn copy_text_item(label: &'static str, text: impl Into<SharedString>) -> PopupMenuItem {
    let text = text.into();
    PopupMenuItem::new(label)
        .icon(IconName::Copy)
        .disabled(text.is_empty())
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        })
}

fn copyable_text(
    id: impl Into<ElementId>,
    label: &'static str,
    text: impl Into<SharedString>,
    render: impl FnOnce(SelectableText) -> Div,
) -> impl IntoElement {
    let text = text.into();
    copyable_display_text(id, label, text.clone(), text, render)
}

fn copyable_display_text(
    id: impl Into<ElementId>,
    label: &'static str,
    displayed: impl Into<SharedString>,
    full_text: impl Into<SharedString>,
    render: impl FnOnce(SelectableText) -> Div,
) -> impl IntoElement {
    let full_text = full_text.into();
    selectable_bot_text(id, displayed, render)
        .context_menu(move |menu, _, _| menu.item(copy_text_item(label, full_text.clone())))
}

fn selectable_bot_text(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    render: impl FnOnce(SelectableText) -> Div,
) -> Stateful<Div> {
    let mut element = render(SelectableText::new("bot-text-selection", text));
    // Clip long labels without changing the glyph indices used for selection.
    element.style().text.text_overflow = None;
    element.id(id).cursor_text().focusable().tab_stop(false)
}

fn selecting_bot_text(event: &ClickEvent, window: &mut Window, cx: &mut App) -> bool {
    matches!(event, ClickEvent::Mouse(_)) && TextSelection::has_selection(window, cx)
}

fn bot_state_icon(glyph: IconName, size: f32, color: Hsla) -> AnyElement {
    use gpui_kit::component::{Sizable, spinner::Spinner};
    if glyph == IconName::LoaderCircle {
        Spinner::new()
            .icon(glyph)
            .color(color)
            .with_size(px(size))
            .into_any_element()
    } else {
        icon(glyph, size, color).into_any_element()
    }
}

fn bot_status_color(status: BotRunStatus, p: Palette) -> Hsla {
    match status {
        BotRunStatus::Running => p.accent,
        BotRunStatus::Succeeded => p.green,
        BotRunStatus::Failed => p.danger,
        BotRunStatus::Cancelled | BotRunStatus::Interrupted => p.warn,
    }
}

fn bot_task_issue_color(status: TaskStatus, p: Palette) -> Option<Hsla> {
    match status {
        TaskStatus::Failed => Some(p.danger),
        TaskStatus::Interrupted => Some(p.warn),
        _ => None,
    }
}

fn mention_query<'a>(text: &'a str, selection: &Range<usize>) -> Option<(Range<usize>, &'a str)> {
    if !selection.is_empty() {
        return None;
    }
    let prefix = text.get(..selection.start)?;
    let start = prefix.rfind('@')?;
    if prefix[..start]
        .chars()
        .next_back()
        .is_some_and(|ch| ch.is_ascii_alphanumeric() || "._-+\\/".contains(ch))
    {
        return None;
    }
    let token = &prefix[start + 1..];
    let query = if let Some(quoted) = token.strip_prefix('"') {
        if quoted.contains('"') {
            return None;
        }
        quoted
    } else {
        if !token
            .chars()
            .all(|ch| ch.is_alphanumeric() || "-_.".contains(ch))
        {
            return None;
        }
        token
    };
    Some((start..selection.start, query))
}

fn message_text(text: impl IntoElement, color: Hsla) -> Div {
    div()
        .w_full()
        .min_w_0()
        .whitespace_normal()
        .text_size(ui_text(13.))
        .line_height(ui_text(21.))
        .text_color(color)
        .child(text)
}

fn bot_text_tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |window, cx| {
        let max_width = px(440.).min(window.viewport_size().width - px(48.));
        let text = text.clone();
        Tooltip::element(move |_, _| {
            div()
                .max_w(max_width)
                .whitespace_normal()
                .text_size(ui_text(12.))
                .line_height(ui_text(18.))
                .child(text.clone())
        })
        .px(px(9.))
        .py(px(5.))
        .build(window, cx)
    }
}

#[derive(Clone, Copy)]
enum Removal {
    Bot,
    Conversation,
}

impl Workbench {
    fn confirm_bot_removal(
        &mut self,
        id: &str,
        removal: Removal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, name) = match removal {
            Removal::Bot => (
                "删除助手",
                self.bot_store
                    .bots
                    .iter()
                    .find(|bot| bot.id == id)
                    .map(|bot| &bot.name),
            ),
            Removal::Conversation => (
                "删除会话",
                self.bot_store
                    .conversations
                    .iter()
                    .find(|thread| thread.id == id)
                    .map(|thread| &thread.title),
            ),
        };
        let Some(name) = name else { return };
        let summary = match removal {
            Removal::Bot => format!("删除「{name}」后，仍可在原会话中查看历史任务。"),
            Removal::Conversation => format!("删除「{name}」及其中的任务和回复？"),
        };
        let id = id.to_owned();
        let weak = cx.weak_entity();
        let error = Rc::new(RefCell::new(None::<String>));
        let p = Palette::new(self.settings.light);
        window.open_dialog(cx, move |dialog, window, _| {
            let confirm = button("bot-confirm-delete", "删除", p).danger().on_click({
                let id = id.clone();
                let weak = weak.clone();
                let error = error.clone();
                move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        let result = match removal {
                            Removal::Bot => view.delete_bot_definition(&id, cx),
                            Removal::Conversation => view.delete_bot_conversation(&id, cx),
                        };
                        if let Err(problem) = result {
                            error.replace(Some(format!("{problem:#}")));
                            window.refresh();
                            return;
                        }
                        window.close_dialog(cx);
                        if matches!(removal, Removal::Conversation) {
                            view.bot_ui.drafts.remove(&id);
                            view.bot_ui.room_panels.remove(&id);
                            if view.bot_ui.active.as_ref() == Some(&id) {
                                view.bot_ui.active = None;
                                view.bot_ui
                                    .composer
                                    .update(cx, |input, cx| input.clean(window, cx));
                                view.bot_ui
                                    .model
                                    .update(cx, |input, cx| input.clean(window, cx));
                                view.bot_ui.show_model = false;
                                if let Some(next) = view.latest_bot_project_thread() {
                                    view.select_bot_thread(next, window, cx);
                                } else {
                                    view.focus_bot_composer(window, cx);
                                }
                            }
                        }
                    });
                }
            });
            bot_dialog(dialog, title, window, p)
                .child(
                    col()
                        .gap(px(8.))
                        .p(px(15.))
                        .child(summary.clone())
                        .children(
                            error
                                .borrow()
                                .as_ref()
                                .map(|message| muted(message.clone(), p).text_color(p.warn)),
                        ),
                )
                .child(dialog_buttons(p).child(cancel_button(p)).child(confirm))
        });
    }
}

fn form_field(label: &'static str, p: Palette, control: impl IntoElement) -> Div {
    col()
        .gap(px(4.))
        .flex_shrink_0()
        .child(muted(label, p).text_size(ui_text(12.)))
        .child(control)
}

fn bot_dialog(dialog: Dialog, title: &'static str, window: &Window, p: Palette) -> Dialog {
    bot_dialog_with_close(dialog, title, window, p, |window, cx| {
        window.close_dialog(cx)
    })
}

fn bot_dialog_with_close(
    dialog: Dialog,
    title: &'static str,
    window: &Window,
    p: Palette,
    close: impl Fn(&mut Window, &mut App) + 'static,
) -> Dialog {
    dialog
        .centered()
        .w(px(448.).min(window.viewport_size().width - px(30.)))
        .p_0()
        .gap_0()
        .bg(p.raised)
        .border_color(p.line)
        .rounded(px(9.))
        .shadow_lg()
        .entrance(DialogEntrance::None)
        .close_button(false)
        .overlay_closable(false)
        .text_size(ui_text(13.))
        .text_color(p.ink)
        .child(
            row()
                .justify_between()
                .gap(px(6.))
                .px(px(14.))
                .py(px(9.))
                .border_b_1()
                .border_color(p.line)
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(ui_text(16.))
                        .child(title),
                )
                .child(
                    icon_tool("close-bot-dialog", IconName::X, "关闭", p)
                        .on_click(move |_, window, cx| close(window, cx)),
                ),
        )
}

fn dialog_buttons(p: Palette) -> Div {
    row()
        .justify_end()
        .gap(px(7.))
        .px(px(14.))
        .py(px(9.))
        .flex_shrink_0()
        .border_t_1()
        .border_color(p.line)
}

fn cancel_button(p: Palette) -> Button {
    button("cancel-bot-dialog", "取消", p).on_click(|_, window, cx| window.close_dialog(cx))
}
