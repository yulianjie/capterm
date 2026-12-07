mod form;
mod inspector;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::{Dialog, DialogEntrance};
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, Theme, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::bot::conversation::{MainTurn, mention, parse_message};
use crate::bot::{BotCli, BotConversation, BotDefinition, BotRun, BotRunStatus, CoordinatorChoice};

use super::Workbench;
use super::markdown;
use super::ui::{
    Palette, button, col, icon, icon_tool, input, menu_action, primary, row, target, ui_text,
};
use inspector::{InsightState, preview};

const ROSTER_BREAKPOINT: Pixels = px(1040.);
const TRANSCRIPT_PAGE: usize = 14;
const LONG_MESSAGE_BYTES: usize = 16 * 1024;

pub(super) struct BotWorkspaceUi {
    active: Option<String>,
    composer: Entity<TextareaState>,
    model: Entity<InputState>,
    show_model: bool,
    drafts: HashMap<String, BotDraft>,
    insights: HashMap<String, InsightState>,
    history_page: usize,
    message_expansion: HashMap<String, bool>,
    roster_open: bool,
    scroll: ScrollHandle,
    scroll_extent: Rc<Cell<Pixels>>,
    error: Option<String>,
    _input_events: [Subscription; 2],
}

#[derive(Default)]
struct BotDraft {
    message: String,
    model: String,
}

impl BotWorkspaceUi {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .submit_on_enter(true)
                .placeholder("与主助手对话，输入 @ 指定助手…")
        });
        let model =
            cx.new(|cx| InputState::new(window, cx).placeholder("留空时使用任务助手的默认模型"));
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
                    InputEvent::Change | InputEvent::Focus | InputEvent::Blur => cx.notify(),
                    _ => {}
                },
            );
        let model_events = cx.subscribe(&model, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            active: None,
            composer,
            model,
            show_model: false,
            drafts: HashMap::new(),
            insights: HashMap::new(),
            history_page: 0,
            message_expansion: HashMap::new(),
            roster_open: false,
            scroll: ScrollHandle::new(),
            scroll_extent: Rc::new(Cell::new(px(0.))),
            error: None,
            _input_events: [composer_events, model_events],
        }
    }

    fn show_history_page(&mut self, page: usize) {
        self.history_page = page;
        self.message_expansion.clear();
        self.scroll_extent.set(px(0.));
    }

    fn follow_transcript_end(&self, transcript: Div) -> Div {
        let scroll = self.scroll.clone();
        let scroll_extent = self.scroll_extent.clone();
        transcript.on_children_prepainted(move |_, window, _| {
            let extent = scroll.max_offset().y;
            let previous = scroll_extent.replace(extent);
            let offset = scroll.offset().y;
            // Markdown can reflow after its background parser finishes.
            if extent > previous && previous + offset < px(32.) && extent + offset >= px(1.) {
                let scroll = scroll.clone();
                let scroll_extent = scroll_extent.clone();
                window.on_next_frame(move |window, _| {
                    if scroll_extent.get() == extent && scroll.offset().y == offset {
                        scroll.scroll_to_bottom();
                        window.refresh();
                    }
                });
            }
        })
    }
}

impl Workbench {
    pub(super) fn focus_bot_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.bot_ui.composer.focus_handle(cx).focus(window, cx);
    }

    fn active_bot_conversation(&self) -> Option<&BotConversation> {
        self.bot_ui.active.as_ref().and_then(|id| {
            self.bot_store
                .conversations
                .iter()
                .find(|thread| &thread.id == id)
        })
    }

    pub(super) fn selected_coordinator(&self) -> &CoordinatorChoice {
        self.active_bot_conversation()
            .map_or(&self.bot_store.default_coordinator, |room| {
                &room.coordinator
            })
    }

    fn select_bot_thread(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.bot_ui.active.as_ref() != Some(&id) {
            let ui = &mut self.bot_ui;
            let previous = ui.active.replace(id.clone()).unwrap_or_default();
            let draft = BotDraft {
                message: ui.composer.read(cx).value().to_string(),
                model: ui.model.read(cx).value().to_string(),
            };
            if draft.message.is_empty() && draft.model.is_empty() {
                ui.drafts.remove(&previous);
            } else {
                ui.drafts.insert(previous, draft);
            }
            let draft = ui.drafts.remove(&id).unwrap_or_default();
            ui.show_model = !draft.model.is_empty();
            ui.composer
                .update(cx, |input, cx| input.set_value(draft.message, window, cx));
            ui.model
                .update(cx, |input, cx| input.set_value(draft.model, window, cx));
            ui.scroll.scroll_to_bottom();
            ui.show_history_page(0);
            ui.error = None;
        }
        self.focus_bot_composer(window, cx);
        cx.notify();
    }

    fn open_new_bot_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.new_bot_conversation(cx) {
            Ok(id) => self.select_bot_thread(id, window, cx),
            Err(error) => self.show_bot_ui_error(error, cx),
        }
    }

    fn insert_bot_mention(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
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
        self.bot_ui.roster_open = false;
        self.focus_bot_composer(window, cx);
        cx.notify();
    }

    fn show_bot_ui_error(&mut self, error: impl std::fmt::Display, cx: &mut Context<Self>) {
        self.bot_ui.error = Some(error.to_string());
        cx.notify();
    }

    fn send_bot_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.bot_ui.composer.read(cx).value();
        if prompt.trim().is_empty() {
            return;
        }
        let thread = if let Some(thread) = self.active_bot_conversation() {
            if thread.turns.iter().any(|turn| turn.status.is_running()) {
                return;
            }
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
                self.bot_ui.error = None;
                self.bot_ui
                    .composer
                    .update(cx, |input, cx| input.clean(window, cx));
                self.bot_ui
                    .model
                    .update(cx, |input, cx| input.clean(window, cx));
                self.bot_ui.show_model = false;
                self.bot_ui.show_history_page(0);
                self.bot_ui.scroll.scroll_to_bottom();
                self.focus_bot_composer(window, cx);
                cx.notify();
            }
            Err(error) => self.show_bot_ui_error(format!("发送失败 · {error:#}"), cx),
        }
    }

    pub(super) fn render_bot_workspace(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.active_bot_conversation().is_none() {
            self.bot_ui.active = self
                .bot_store
                .conversations
                .last()
                .map(|thread| thread.id.clone());
            self.bot_ui.show_history_page(0);
            self.bot_ui.scroll.scroll_to_bottom();
        }
        let viewport = window.viewport_size();
        let narrow = viewport.width < ROSTER_BREAKPOINT;
        let list_width = if viewport.width < px(620.) {
            146.
        } else {
            212.
        };
        let mono = Theme::global(cx).mono_font_family.clone();
        let thread = self.active_bot_conversation();
        let page = col()
            .flex_1()
            .bg(p.base)
            .child(self.bot_thread_header(thread, narrow, p, cx))
            .children(thread.map(|thread| self.bot_inspection_panels(thread, viewport, p, cx)))
            .children(
                self.bot_ui
                    .error
                    .as_deref()
                    .or(self.bot_problem.as_deref())
                    .map(|error| {
                        row()
                            .gap(px(8.))
                            .px(px(12.))
                            .py(px(5.))
                            .border_b_1()
                            .border_color(p.warn.opacity(0.24))
                            .bg(p.warn.opacity(0.10))
                            .child(icon(IconName::CircleAlert, 14., p.warn))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(ui_text(12.))
                                    .text_color(p.warn)
                                    .line_clamp(3)
                                    .child(error.to_owned()),
                            )
                            .child(
                                icon_tool("dismiss-bot-error", IconName::X, "关闭消息", p)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.bot_ui.error = None;
                                        view.bot_problem = None;
                                        cx.notify();
                                    })),
                            )
                    }),
            )
            .child(self.bot_transcript(thread, &mono, p, cx))
            .child(self.bot_composer(thread, narrow, p, cx));
        row()
            .relative()
            .items_stretch()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .child(self.bot_thread_list(list_width, p, cx))
            .child(page)
            .when(!narrow, |layout| {
                layout.child(self.bot_roster(false, p, cx))
            })
            .when(narrow && self.bot_ui.roster_open, |layout| {
                layout
                    .child(
                        div()
                            .id("hide-bot-roster-backdrop")
                            .absolute()
                            .inset_0()
                            .bg(hsla(0., 0., 0., 0.38))
                            .occlude()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.bot_ui.roster_open = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        self.bot_roster(true, p, cx)
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom_0()
                            .occlude()
                            .shadow_lg(),
                    )
            })
            .into_any_element()
    }

    fn bot_thread_list(&self, width: f32, p: Palette, cx: &Context<Self>) -> Div {
        let conversations = &self.bot_store.conversations;
        col()
            .w(px(width))
            .flex_shrink_0()
            .bg(p.panel)
            .border_r_1()
            .border_color(p.line)
            .child(
                row()
                    .h(px(51.))
                    .px(px(12.))
                    .justify_between()
                    .gap(px(6.))
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        div()
                            .text_size(ui_text(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("会话"),
                    )
                    .child(
                        icon_tool(
                            "new-bot-session",
                            IconName::MessageSquarePlus,
                            "新建会话",
                            p,
                        )
                        .on_click(
                            cx.listener(|view, _, window, cx| view.open_new_bot_thread(window, cx)),
                        ),
                    ),
            )
            .child(
                col()
                    .id("bot-thread-list")
                    .p(px(7.))
                    .gap(px(4.))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(conversations.is_empty(), |list| {
                        list.child(muted("暂无会话", p).px(px(5.)).pt(px(6.)))
                    })
                    .children(conversations.iter().rev().map(|thread| {
                        let id = thread.id.clone();
                        let selected = self.bot_ui.active.as_ref() == Some(&id);
                        let running = thread
                            .runs
                            .iter()
                            .filter(|run| run.status.is_running())
                            .count();
                        let summary = if let Some(turn) = thread.turns.last() {
                            if turn.status.is_running() && !turn.detail.is_empty() {
                                turn.detail.clone()
                            } else {
                                format!("本地助手 · {}", turn.status.label())
                            }
                        } else if running != 0 {
                            format!("{running} 个任务运行中")
                        } else {
                            thread.runs.last().map_or_else(
                                || "暂无任务".into(),
                                |run| format!("{} · {}", run.bot_name, run.status.label()),
                            )
                        };
                        Button::new(format!("bot-thread-{id}"))
                            .ghost()
                            .w_full()
                            .h(px(50.))
                            .min_w_0()
                            .px(px(7.))
                            .rounded(px(6.))
                            .justify_start()
                            .border_1()
                            .border_color(if selected {
                                p.accent.opacity(0.34)
                            } else {
                                p.panel
                            })
                            .when(selected, |el| el.bg(p.tint))
                            .accessibility_label(thread.title.clone())
                            .child(
                                row()
                                    .w_full()
                                    .gap(px(7.))
                                    .child(icon(
                                        IconName::MessageSquare,
                                        14.,
                                        if selected { p.accent } else { p.dim },
                                    ))
                                    .child(
                                        col()
                                            .flex_1()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(ui_text(12.))
                                                    .text_color(p.ink)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(thread.title.clone()),
                                            )
                                            .child(muted(summary, p).truncate()),
                                    ),
                            )
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.select_bot_thread(id.clone(), window, cx);
                            }))
                    })),
            )
    }

    fn bot_thread_header(
        &self,
        thread: Option<&BotConversation>,
        narrow: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        row()
            .h(px(51.))
            .flex_shrink_0()
            .px(px(14.))
            .gap(px(9.))
            .justify_between()
            .border_b_1()
            .border_color(p.line)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        thread
                            .map_or_else(|| "Bot 工作区".to_owned(), |thread| thread.title.clone()),
                    ),
            )
            .child(self.coordinator_picker(thread, p, cx))
            .children(thread.map(|thread| {
                let id = thread.id.clone();
                let weak = cx.weak_entity();
                let running = thread.runs.iter().any(|run| run.status.is_running())
                    || thread.turns.iter().any(|turn| turn.status.is_running());
                icon_tool("bot-thread-options", IconName::Ellipsis, "会话操作", p).dropdown_menu(
                    move |menu, _, _| {
                        let id = id.clone();
                        menu.item(
                            menu_action("删除会话…", &weak, move |view, window, cx| {
                                view.confirm_bot_removal(&id, Removal::Conversation, window, cx);
                            })
                            .disabled(running),
                        )
                    },
                )
            }))
            .when(narrow, |header| {
                header.child(
                    button("open-bot-roster", "助手", p)
                        .h(px(27.))
                        .flex_shrink_0()
                        .icon(icon(IconName::Bot, 14., p.accent))
                        .accessibility_label("管理助手")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.bot_ui.roster_open = !view.bot_ui.roster_open;
                            cx.notify();
                        })),
                )
            })
    }

    fn coordinator_picker(
        &self,
        thread: Option<&BotConversation>,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let chosen = thread
            .map_or(&self.bot_store.default_coordinator, |room| {
                &room.coordinator
            })
            .clone();
        let room = thread.map(|r| r.id.clone());
        let weak = cx.weak_entity();
        let distributions = self.wsl_names.clone();
        button(
            "main-chat-cli",
            format!("主对话 CLI · {}", chosen.label()),
            p,
        )
        .h(px(27.))
        .max_w(px(270.))
        .min_w_0()
        .dropdown_caret(true)
        .accessibility_label("选择主对话的运行环境和 CLI")
        .disabled(thread.is_some_and(|r| self.main_turns.contains_key(&r.id)))
        .dropdown_menu(move |menu, window, cx| {
            let mut menu = coordinator_options(
                menu.item(PopupMenuItem::label("本机")),
                &weak,
                room.as_deref(),
                None,
                &chosen,
            );
            for name in &distributions {
                let (view, room, chosen, distro) =
                    (weak.clone(), room.clone(), chosen.clone(), name.clone());
                menu = menu.submenu(format!("WSL · {name}"), window, cx, move |menu, _, _| {
                    coordinator_options(menu, &view, room.as_deref(), Some(&distro), &chosen)
                });
            }
            if chosen.cli.is_some() {
                let room = room.clone();
                let choice = chosen.clone();
                menu = menu.separator().item(menu_action(
                    "所选 CLI 的程序路径…",
                    &weak,
                    move |view, window, cx| {
                        view.coordinator_path_dialog(room.clone(), choice.clone(), window, cx);
                    },
                ));
            }
            if cfg!(windows) {
                menu = menu.separator().item(menu_action(
                    "刷新 WSL 发行版",
                    &weak,
                    |view, window, cx| view.refresh_wsl_distributions(true, window, cx),
                ));
            }
            menu
        })
    }

    fn coordinator_path_dialog(
        &mut self,
        room: Option<String>,
        choice: CoordinatorChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(choice.executable.clone())
                .placeholder("留空使用环境中的 PATH")
        });
        let p = Palette::new(self.settings.light);
        let view = cx.weak_entity();
        let error = Rc::new(RefCell::new(None::<String>));
        window.open_dialog(cx, move |dialog, window, _| {
            let (room, choice, path_value, weak, error_text) = (
                room.clone(),
                choice.clone(),
                path.clone(),
                view.clone(),
                error.clone(),
            );
            bot_dialog(dialog, "主对话 CLI 程序路径", window, p)
                .child(
                    col()
                        .p(px(14.))
                        .gap(px(6.))
                        .child(muted(choice.label(), p))
                        .child(input(&path, "所选 CLI 在该环境中的绝对路径", p))
                        .children(
                            error
                                .borrow()
                                .as_ref()
                                .map(|e| muted(e.clone(), p).text_color(p.warn)),
                        ),
                )
                .child(dialog_buttons(p).child(cancel_button(p)).child(
                    primary("save-main-cli-path", "保存", p).on_click(move |_, window, cx| {
                        let mut choice = choice.clone();
                        choice.executable = path_value.read(cx).value().trim().to_owned();
                        let _ = weak.update(cx, |view, cx| {
                            let result = view.change_bot_store(
                                |store| store.choose_coordinator(room.as_deref(), choice),
                                cx,
                            );
                            match result {
                                Ok(()) => window.close_dialog(cx),
                                Err(e) => {
                                    error_text.replace(Some(e.to_string()));
                                    window.refresh();
                                }
                            }
                        });
                    }),
                ))
        });
    }

    fn bot_transcript(
        &self,
        thread: Option<&BotConversation>,
        mono: &SharedString,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        if let Some(thread) =
            thread.filter(|thread| !thread.runs.is_empty() || !thread.turns.is_empty())
        {
            let legacy = thread.runs.iter().filter(|run| run.turn_id.is_none());
            let legacy_count = legacy.clone().count();
            let count = legacy_count + thread.turns.len();
            let pages = count.div_ceil(TRANSCRIPT_PAGE).max(1);
            let page = self.bot_ui.history_page.min(pages - 1);
            let end = count.saturating_sub(page * TRANSCRIPT_PAGE);
            let start = end.saturating_sub(TRANSCRIPT_PAGE);
            let legacy_start = start.min(legacy_count);
            let legacy_end = end.min(legacy_count);
            let turns =
                &thread.turns[start.saturating_sub(legacy_count)..end.saturating_sub(legacy_count)];
            return col()
                .flex_1()
                .min_h_0()
                .when(pages > 1, |el| {
                    el.child(
                        row()
                            .gap(px(7.))
                            .justify_between()
                            .px(px(12.))
                            .py(px(3.))
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(p.line)
                            .child(
                                button("bot-transcript-older", "较早会话", p)
                                    .h(px(24.))
                                    .disabled(page + 1 >= pages)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.bot_ui.show_history_page(page + 1);
                                        view.bot_ui.scroll.set_offset(point(px(0.), px(0.)));
                                        cx.notify();
                                    })),
                            )
                            .child(muted(format!("{} / {}", page + 1, pages), p))
                            .child(
                                button("bot-transcript-newer", "较新会话", p)
                                    .h(px(24.))
                                    .disabled(page == 0)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.bot_ui.show_history_page(page.saturating_sub(1));
                                        if page == 1 {
                                            view.bot_ui.scroll.scroll_to_bottom();
                                        } else {
                                            view.bot_ui.scroll.set_offset(point(px(0.), px(0.)));
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                })
                .child(
                    col()
                        .when(page == 0, |el| self.bot_ui.follow_transcript_end(el))
                        .id("bot-transcript")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.bot_ui.scroll)
                        .child(
                            col()
                                .flex_shrink_0()
                                .w_full()
                                .max_w(px(900.))
                                .mx_auto()
                                .gap(px(20.))
                                .px(px(16.))
                                .py(px(18.))
                                .children(
                                    legacy
                                        .enumerate()
                                        .skip(legacy_start)
                                        .take(legacy_end - legacy_start)
                                        .map(|(index, run)| {
                                            let newest = thread.turns.is_empty()
                                                && index + 1 == legacy_count;
                                            col()
                                                .gap(px(7.))
                                                .flex_shrink_0()
                                                .child(bot_user_post(
                                                    self.bot_markdown(
                                                        format!("bot-run-{}-prompt", run.id),
                                                        &run.prompt,
                                                        newest,
                                                        p,
                                                        cx,
                                                    ),
                                                    run.started_at,
                                                    mono,
                                                    p,
                                                ))
                                                .child(self.bot_transcript_run(
                                                    run, false, newest, mono, p, cx,
                                                ))
                                        }),
                                )
                                .children(turns.iter().map(|turn| {
                                    let newest =
                                        thread.turns.last().is_some_and(|last| last.id == turn.id);
                                    self.bot_turn(thread, turn, newest, mono, p, cx)
                                })),
                        ),
                );
        }
        col()
            .flex_1()
            .items_center()
            .justify_center()
            .text_center()
            .gap(px(10.))
            .px(px(16.))
            .child(
                row()
                    .size(px(43.))
                    .justify_center()
                    .rounded(px(10.))
                    .bg(p.tint)
                    .child(icon(IconName::MessageSquare, 22., p.accent)),
            )
            .child(
                div()
                    .text_size(ui_text(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("与本地助手开始对话"),
            )
            .child(muted(
                "主助手可以直接回答，也可以把任务交给已注册的助手。",
                p,
            ))
    }

    fn bot_turn(
        &self,
        thread: &BotConversation,
        turn: &MainTurn,
        newest: bool,
        mono: &SharedString,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = format!("bot-turn-{}", turn.id);
        let thread_id = thread.id.clone();
        let turn_id = turn.id.clone();
        let details_thread = thread.id.clone();
        let details_turn = turn.id.clone();
        let tasks = thread
            .runs
            .iter()
            .filter(|run| run.turn_id.as_deref() == Some(turn.id.as_str()));
        let extra_tasks = tasks.clone().count().saturating_sub(8);
        col()
            .id(id.clone())
            .gap(px(7.))
            .flex_shrink_0()
            .child(bot_user_post(
                self.bot_markdown(format!("{id}-prompt"), &turn.prompt, newest, p, cx),
                turn.started_at,
                mono,
                p,
            ))
            .child(
                col()
                    .w_full()
                    .gap(px(7.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(p.line)
                    .bg(p.panel)
                    .child(
                        row()
                            .gap(px(6.))
                            .child(icon(IconName::BotMessageSquare, 15., p.accent))
                            .child(heading("本地助手").flex_1())
                            .child(bot_status(turn.status, p))
                            .child(
                                icon_tool(
                                    format!("{id}-details"),
                                    IconName::ListChecks,
                                    "查看主会话详情",
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.open_bot_turn_inspector(
                                            &details_thread,
                                            &details_turn,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .when(turn.status.is_running(), |header| {
                                header.child(
                                    icon_tool(
                                        format!("{id}-stop"),
                                        IconName::CircleStop,
                                        "停止本轮任务",
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        move |view, _, _, cx| view.cancel_main_turn(&thread_id, cx),
                                    )),
                                )
                            })
                            .when(!turn.reply.is_empty(), |header| {
                                header.child(
                                    icon_tool(
                                        format!("{id}-copy"),
                                        IconName::Copy,
                                        "复制本地助手回复",
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            if let Some(turn) = view
                                                .bot_store
                                                .conversations
                                                .iter()
                                                .flat_map(|thread| &thread.turns)
                                                .find(|turn| turn.id == turn_id)
                                            {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    turn.reply.clone(),
                                                ));
                                            }
                                        },
                                    )),
                                )
                            }),
                    )
                    .children(
                        turn.model
                            .as_ref()
                            .map(|model| muted(format!("本轮任务模型 · {model}"), p)),
                    )
                    .when(!turn.detail.is_empty(), |reply| {
                        reply.child(message_text(
                            turn.detail.clone(),
                            if turn.status == BotRunStatus::Failed {
                                p.danger
                            } else {
                                p.muted
                            },
                        ))
                    })
                    .children(tasks.take(8).map(|run| {
                        self.bot_transcript_run(
                            run,
                            &*run.prompt != turn.prompt.as_str(),
                            newest,
                            mono,
                            p,
                            cx,
                        )
                    }))
                    .when(extra_tasks > 0, |reply| {
                        reply.child(muted(format!("任务表还有 {extra_tasks} 项记录。"), p))
                    })
                    .when(!turn.reply.is_empty(), |reply| {
                        reply.child(self.bot_markdown(
                            format!("{id}-reply"),
                            &turn.reply,
                            newest || turn.status.is_running(),
                            p,
                            cx,
                        ))
                    }),
            )
    }

    fn bot_transcript_run(
        &self,
        run: &BotRun,
        show_task: bool,
        newest: bool,
        mono: &SharedString,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = format!("bot-run-{}", run.id);
        let cancel_id = run.id.clone();
        let copy_id = run.id.clone();
        let trace_id = run.task_id.clone().unwrap_or_else(|| run.id.clone());
        let bot_id = run.bot_id.clone();
        let room = self.bot_ui.active.clone();
        col()
            .id(id.clone())
            .w_full()
            .gap(px(6.))
            .px(px(10.))
            .py(px(8.))
            .flex_shrink_0()
            .rounded(px(8.))
            .border_1()
            .border_color(p.line)
            .bg(p.raised)
            .child(
                row()
                    .gap(px(6.))
                    .child(icon(IconName::Bot, 14., p.accent))
                    .child(heading(run.bot_name.clone()).flex_1())
                    .child(bot_status(run.status, p))
                    .child(
                        icon_tool(
                            format!("{id}-details"),
                            IconName::ListChecks,
                            "查看助手任务详情",
                            p,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.open_bot_inspector(
                                    &bot_id,
                                    room.as_deref(),
                                    Some(&trace_id),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .when(run.status.is_running(), |header| {
                        header.child(
                            icon_tool(format!("{id}-stop"), IconName::CircleStop, "停止任务", p)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.cancel_bot_task(&cancel_id, cx)
                                })),
                        )
                    })
                    .when(!run.output.is_empty(), |header| {
                        header.child(
                            icon_tool(format!("{id}-copy"), IconName::Copy, "复制回复", p)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(run) = view
                                        .bot_store
                                        .conversations
                                        .iter()
                                        .flat_map(|thread| &thread.runs)
                                        .find(|run| run.id == copy_id)
                                    {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            run.output.clone(),
                                        ));
                                    }
                                })),
                        )
                    }),
            )
            .when(
                !run.target.is_empty() || !run.working_dir.is_empty() || run.model.is_some(),
                |reply| {
                    let location = [
                        Some(run.target.as_str()),
                        Some(run.working_dir.as_str()),
                        run.model.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                    reply.child(
                        row()
                            .id(format!("{id}-location"))
                            .gap(px(5.))
                            .child(icon(IconName::Server, 12., p.dim))
                            .child(
                                muted(location.clone(), p)
                                    .truncate()
                                    .font_family(mono.clone()),
                            )
                            .tooltip(move |window, cx| {
                                Tooltip::new(location.clone()).build(window, cx)
                            }),
                    )
                },
            )
            .when(show_task, |reply| {
                reply.child(
                    col()
                        .gap(px(3.))
                        .child(muted("派工", p))
                        .child(self.bot_markdown(
                            format!("{id}-prompt"),
                            &run.prompt,
                            newest,
                            p,
                            cx,
                        )),
                )
            })
            .when(!run.output.is_empty(), |reply| {
                reply.child(self.bot_markdown(
                    format!("{id}-reply"),
                    &run.output,
                    newest || run.status.is_running(),
                    p,
                    cx,
                ))
            })
            .when(run.output.is_empty() && run.detail.is_none(), |reply| {
                reply.child(muted(
                    if run.status.is_running() {
                        "正在等待助手回复…"
                    } else {
                        "未返回内容"
                    },
                    p,
                ))
            })
            .children(
                run.detail
                    .as_ref()
                    .map(|detail| message_text(detail.clone(), bot_status_color(run.status, p))),
            )
    }

    fn bot_markdown(
        &self,
        id: String,
        text: impl AsRef<str> + Into<SharedString>,
        expand_long: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        if text.as_ref().len() <= LONG_MESSAGE_BYTES {
            return markdown::render(id, text).into_any_element();
        }
        let expanded = self
            .bot_ui
            .message_expansion
            .get(&id)
            .copied()
            .unwrap_or(expand_long);
        let control = format!("{id}-toggle");
        col()
            .min_w_0()
            .gap(px(4.))
            .child(
                button(
                    control,
                    if expanded {
                        "收起全文"
                    } else {
                        "展开全文"
                    },
                    p,
                )
                .h(px(24.))
                .self_start()
                .on_click(cx.listener({
                    let id = id.clone();
                    move |view, _, _, cx| {
                        view.bot_ui.message_expansion.insert(id.clone(), !expanded);
                        cx.notify();
                    }
                })),
            )
            .child(if expanded {
                markdown::render(id, text).into_any_element()
            } else {
                message_text(preview(text.as_ref(), 400), p.muted)
                    .line_clamp(4)
                    .into_any_element()
            })
            .into_any_element()
    }

    fn bot_composer(
        &self,
        thread: Option<&BotConversation>,
        narrow: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let value = self.bot_ui.composer.read(cx).value();
        let running =
            thread.is_some_and(|thread| thread.turns.iter().any(|turn| turn.status.is_running()));
        let can_send = !running && !value.trim().is_empty();
        let bots = self
            .bot_store
            .bots
            .iter()
            .map(|bot| {
                (
                    bot.name.clone(),
                    format!("{} · {}", bot.name, bot.working_dir),
                )
            })
            .collect::<Vec<_>>();
        let selection = self.bot_ui.composer.read(cx).selected_range();
        let suggestions = mention_query(&value, &selection)
            .map(|(_, query)| {
                let query = query.to_lowercase();
                bots.iter()
                    .filter(|(name, _)| {
                        let name = name.to_lowercase();
                        name.starts_with(&query) && name != query
                    })
                    .take(if narrow { 2 } else { 5 })
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let weak = cx.weak_entity();
        let mentions = button("bot-mention", "@ 助手", p)
            .h(px(27.))
            .dropdown_caret(true)
            .accessibility_label("在消息中插入助手的 @ 名称")
            .tooltip("本地助手派工时可附带本会话的近期消息与回复。")
            .dropdown_menu(move |mut menu, _, _| {
                for (name, label) in &bots {
                    let name = name.clone();
                    menu = menu.item(menu_action(
                        label.clone(),
                        &weak,
                        move |view, window, cx| {
                            view.insert_bot_mention(&name, window, cx);
                        },
                    ));
                }
                if !bots.is_empty() {
                    menu = menu.separator();
                }
                menu.item(menu_action("新建助手…", &weak, |view, window, cx| {
                    view.open_bot_form(None, window, cx)
                }))
            });
        let model_value = self.bot_ui.model.read(cx).value();
        let model_bot = if self.bot_ui.show_model {
            parse_message(&value, None, &self.bot_store.bots)
                .ok()
                .and_then(|mut addressed| {
                    (addressed.assistants.len() == 1).then(|| addressed.assistants.remove(0))
                })
        } else {
            None
        };
        let model_label = if model_value.is_empty() {
            "指定模型".to_owned()
        } else {
            format!("模型 · {model_value}")
        };
        let model_button = button("bot-model-toggle", model_label, p)
            .h(px(27.))
            .min_w_0()
            .max_w(px(170.))
            .when(self.bot_ui.show_model, |btn| {
                btn.bg(p.tint).text_color(p.accent)
            })
            .on_click(cx.listener(|view, _, window, cx| {
                view.bot_ui.show_model = !view.bot_ui.show_model;
                if view.bot_ui.show_model {
                    view.bot_ui.model.focus_handle(cx).focus(window, cx);
                } else {
                    view.focus_bot_composer(window, cx);
                }
                cx.notify();
            }));
        col()
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.line)
            .bg(p.panel)
            .child(
                col()
                    .w_full()
                    .max_w(px(900.))
                    .mx_auto()
                    .gap(px(7.))
                    .px(px(12.))
                    .py(px(9.))
                    .child(
                        row()
                            .justify_between()
                            .gap(px(6.))
                            .child(row().gap(px(6.)).child(mentions).child(model_button))
                            .when(!narrow, |header| {
                                header.child(muted("Enter 发送 · Shift+Enter 换行", p))
                            }),
                    )
                    .when(self.bot_ui.show_model, |composer| {
                        composer.child(
                            row()
                                .gap(px(6.))
                                .child(muted("本轮任务模型", p).flex_shrink_0())
                                .child(input(&self.bot_ui.model, "本轮任务模型", p).flex_1())
                                .when_some(model_bot, |row, bot| {
                                    row.child(
                                        icon_tool(
                                            "bot-turn-discover-models",
                                            IconName::ListChecks,
                                            "查看此助手可用的模型",
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(move |view, _, window, cx| {
                                                view.open_composer_model_picker(&bot, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    icon_tool(
                                        "clear-bot-model",
                                        IconName::X,
                                        "清除本轮任务模型",
                                        p,
                                    )
                                    .disabled(model_value.is_empty())
                                    .on_click(cx.listener(
                                        |view, _, window, cx| {
                                            view.bot_ui
                                                .model
                                                .update(cx, |input, cx| input.clean(window, cx));
                                            view.focus_bot_composer(window, cx);
                                        },
                                    )),
                                ),
                        )
                    })
                    .when(!suggestions.is_empty(), |composer| {
                        composer.child(
                            row().gap(px(5.)).flex_wrap().children(
                                suggestions.into_iter().enumerate().map(
                                    |(index, (name, label))| {
                                        button(
                                            ("bot-mention-suggestion", index),
                                            format!("@{name}"),
                                            p,
                                        )
                                        .h(px(25.))
                                        .max_w(px(160.))
                                        .tooltip(label)
                                        .on_click(
                                            cx.listener(move |view, _, window, cx| {
                                                view.insert_bot_mention(&name, window, cx);
                                            }),
                                        )
                                    },
                                ),
                            ),
                        )
                    })
                    .child(
                        Textarea::new(&self.bot_ui.composer)
                            .aria_label("发送给本地助手")
                            .w_full()
                            .min_w_0()
                            .bg(p.input)
                            .border_color(p.line)
                            .rounded(px(7.)),
                    )
                    .child(
                        row()
                            .gap(px(7.))
                            .justify_between()
                            .child(muted("使用 @ 点名；主助手也可以按任务选择助手。", p).flex_1())
                            .child(
                                primary(
                                    "send-bot-task",
                                    if running { "处理中" } else { "发送" },
                                    p,
                                )
                                .icon(icon(IconName::ArrowUp, 14., p.primary_text))
                                .flex_shrink_0()
                                .disabled(!can_send)
                                .on_click(cx.listener(
                                    |view, _, window, cx| view.send_bot_composer(window, cx),
                                )),
                            ),
                    ),
            )
    }

    fn bot_roster(&self, drawer: bool, p: Palette, cx: &Context<Self>) -> Div {
        col()
            .w(px(260.))
            .flex_shrink_0()
            .border_l_1()
            .border_color(p.line)
            .bg(p.panel)
            .child(
                row()
                    .h(px(51.))
                    .justify_between()
                    .gap(px(6.))
                    .px(px(11.))
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        row()
                            .gap(px(7.))
                            .child(icon(IconName::Bot, 15., p.accent))
                            .child(heading("助手")),
                    )
                    .child(
                        row()
                            .gap(px(4.))
                            .child(
                                button("new-roster-bot", "新建助手", p)
                                    .icon(icon(IconName::Plus, 12., p.accent))
                                    .h(px(26.))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.open_bot_form(None, window, cx)
                                    })),
                            )
                            .when(drawer, |actions| {
                                actions.child(
                                    icon_tool("close-bot-roster", IconName::X, "关闭助手列表", p)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.bot_ui.roster_open = false;
                                            view.focus_bot_composer(window, cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .child(
                col()
                    .id("bot-roster")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(8.))
                    .gap(px(6.))
                    .when(self.bot_store.bots.is_empty(), |list| {
                        list.child(muted("暂无助手", p).p(px(4.)))
                    })
                    .children(
                        self.bot_store
                            .bots
                            .iter()
                            .map(|bot| self.bot_roster_row(bot, p, cx)),
                    ),
            )
    }

    fn bot_roster_row(&self, bot: &BotDefinition, p: Palette, cx: &Context<Self>) -> Div {
        let host = self.bot_profile(&bot.profile_id);
        let online = self.bot_online(&bot.profile_id);
        let connecting = self.bot_connecting(&bot.profile_id);
        let (status, color) = if online {
            ("已连接", p.green)
        } else if connecting {
            ("连接中", p.warn)
        } else {
            ("未连接", p.dim)
        };
        let local = crate::bot::on_device(&bot.profile_id);
        let address = if let Some(distro) = crate::bot::wsl::distribution(&bot.profile_id) {
            format!("WSL · {distro}")
        } else if local {
            "本机".to_owned()
        } else {
            host.map_or_else(|| "SSH 主机不可用".to_owned(), target)
        };
        let id = format!("bot-roster-{}", bot.id);
        let edit = bot.id.clone();
        let remove = bot.id.clone();
        let summarize = bot.id.clone();
        let profile = bot.profile_id.clone();
        let name = bot.name.clone();
        let inspect = bot.id.clone();
        let weak = cx.weak_entity();
        let introduction = self.bot_summary_status(&bot.id);
        let needs_description = bot.description.is_empty();
        col()
            .gap(px(5.))
            .p(px(7.))
            .flex_shrink_0()
            .rounded(px(7.))
            .bg(p.raised)
            .border_1()
            .border_color(p.line)
            .child(
                row()
                    .gap(px(5.))
                    .child(icon(IconName::Bot, 14., p.muted))
                    .child(heading(bot.name.clone()).flex_1())
                    .child(
                        icon_tool(
                            format!("{id}-inspect"),
                            IconName::MessageSquare,
                            format!("查看 {} 的会话", bot.name),
                            p,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.open_bot_inspector(&inspect, None, None, window, cx);
                            },
                        )),
                    )
                    .child(
                        icon_tool(
                            format!("{id}-actions"),
                            IconName::Ellipsis,
                            format!("管理 {}", bot.name),
                            p,
                        )
                        .dropdown_menu(move |menu, _, _| {
                            let edit = edit.clone();
                            let remove = remove.clone();
                            let summarize = summarize.clone();
                            let menu = menu.item(menu_action(
                                "编辑助手…",
                                &weak,
                                move |view, window, cx| view.open_bot_form(Some(&edit), window, cx),
                            ));
                            let menu = if needs_description {
                                menu.item(menu_action(
                                    "从 agent.md 生成介绍",
                                    &weak,
                                    move |view, window, cx| {
                                        view.retry_bot_summary(&summarize, window, cx)
                                    },
                                ))
                            } else {
                                menu
                            };
                            menu.item(menu_action(
                                "删除助手…",
                                &weak,
                                move |view, window, cx| {
                                    view.confirm_bot_removal(&remove, Removal::Bot, window, cx)
                                },
                            ))
                        }),
                    ),
            )
            .children(
                introduction
                    .map(|text| muted(text.to_owned(), p).text_color(p.accent).line_clamp(2)),
            )
            .when(!bot.description.is_empty(), |roster| {
                roster.child(
                    row()
                        .id(format!("{id}-description"))
                        .child(muted(bot.description.clone(), p).line_clamp(3))
                        .tooltip({
                            let description = bot.description.clone();
                            move |window, cx| Tooltip::new(description.clone()).build(window, cx)
                        }),
                )
            })
            .child(
                muted(
                    if bot.default_model.is_empty() {
                        format!("{} · 默认模型", bot.cli.label())
                    } else {
                        format!("{} · {}", bot.cli.label(), bot.default_model)
                    },
                    p,
                )
                .truncate(),
            )
            .child(
                row()
                    .id(format!("{id}-location"))
                    .gap(px(4.))
                    .child(icon(
                        if local {
                            IconName::Monitor
                        } else {
                            IconName::Server
                        },
                        11.,
                        p.dim,
                    ))
                    .child(muted(address.clone(), p).truncate())
                    .tooltip({
                        let tooltip = format!("{address} · {}", bot.working_dir);
                        move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)
                    }),
            )
            .child(
                muted(bot.working_dir.clone(), p)
                    .truncate()
                    .font_family(Theme::global(cx).mono_font_family.clone()),
            )
            .child(
                row()
                    .gap(px(5.))
                    .justify_between()
                    .child(
                        row()
                            .gap(px(4.))
                            .text_color(color)
                            .text_size(ui_text(11.))
                            .flex_1()
                            .child(div().size(px(5.)).rounded_full().bg(color))
                            .child(status),
                    )
                    .when(
                        !local && !online && !connecting && host.is_some(),
                        |actions| {
                            actions.child(
                                button(format!("{id}-connect"), "连接", p)
                                    .h(px(23.))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.connect_bot_host(&profile, window, cx)
                                    })),
                            )
                        },
                    )
                    .child(
                        button(format!("{id}-mention"), "@ 提及", p)
                            .h(px(23.))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.insert_bot_mention(&name, window, cx)
                            })),
                    ),
            )
    }
}

fn coordinator_options(
    mut menu: PopupMenu,
    owner: &WeakEntity<Workbench>,
    room: Option<&str>,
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
        };
        let selected = &choice == active;
        let room = room.map(str::to_owned);
        menu = menu.item(
            menu_action(
                cli.map_or("自动选择", BotCli::label),
                owner,
                move |view, _, cx| {
                    if room
                        .as_ref()
                        .is_some_and(|id| view.main_turns.contains_key(id))
                    {
                        return;
                    }
                    let result = view.change_bot_store(
                        |store| store.choose_coordinator(room.as_deref(), choice.clone()),
                        cx,
                    );
                    if let Err(error) = result {
                        view.show_bot_ui_error(error, cx);
                    }
                },
            )
            .checked(selected),
        );
    }
    menu
}

fn muted(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .text_size(ui_text(11.))
        .text_color(p.muted)
        .child(text.into())
}

fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(ui_text(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

fn bot_status_color(status: BotRunStatus, p: Palette) -> Hsla {
    match status {
        BotRunStatus::Running => p.accent,
        BotRunStatus::Succeeded => p.green,
        BotRunStatus::Failed => p.danger,
        BotRunStatus::Cancelled | BotRunStatus::Interrupted => p.warn,
    }
}

fn bot_status(status: BotRunStatus, p: Palette) -> Div {
    let color = bot_status_color(status, p);
    row()
        .flex_shrink_0()
        .gap(px(4.))
        .text_color(color)
        .text_size(ui_text(11.))
        .child(div().size(px(5.)).rounded_full().bg(color))
        .child(status.label())
}

fn bot_user_post(body: AnyElement, started_at: u64, mono: &SharedString, p: Palette) -> Div {
    col()
        .w_full()
        .gap(px(6.))
        .rounded(px(8.))
        .px(px(10.))
        .py(px(8.))
        .bg(p.tint)
        .child(
            row()
                .gap(px(6.))
                .child(icon(IconName::UserRound, 13., p.accent))
                .child(heading("你").flex_1())
                .children(
                    bot_run_time(started_at).map(|time| muted(time, p).font_family(mono.clone())),
                ),
        )
        .child(body)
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

fn message_text(text: String, color: Hsla) -> Div {
    div()
        .w_full()
        .min_w_0()
        .whitespace_normal()
        .text_size(ui_text(13.))
        .line_height(ui_text(21.))
        .text_color(color)
        .child(text)
}

fn bot_run_time(timestamp: u64) -> Option<String> {
    let time = chrono::DateTime::from_timestamp(i64::try_from(timestamp).ok()?, 0)?;
    Some(
        time.with_timezone(&chrono::Local)
            .format("%m-%d %H:%M")
            .to_string(),
    )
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
                            if view.bot_ui.active.as_ref() == Some(&id) {
                                view.bot_ui.active = None;
                                view.bot_ui
                                    .composer
                                    .update(cx, |input, cx| input.clean(window, cx));
                                view.bot_ui
                                    .model
                                    .update(cx, |input, cx| input.clean(window, cx));
                                view.bot_ui.show_model = false;
                                if let Some(next) = view.bot_store.conversations.last() {
                                    view.select_bot_thread(next.id.clone(), window, cx);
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
