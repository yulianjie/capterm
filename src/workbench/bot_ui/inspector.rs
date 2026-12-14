use std::collections::HashSet;

use crate::bot::ActivityKind;
use crate::bot::board::{BoardTask, TaskCaller, TaskStatus};

use super::*;

const DETAIL_PAGE: usize = 5200;
impl Workbench {
    pub(super) fn open_bot_inspector(
        &mut self,
        bot_id: &str,
        room: Option<&str>,
        focus_task: Option<&str>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_bot_inspector(bot_id, room, focus_task, cx);
    }

    pub(super) fn open_bot_task_logs(
        &mut self,
        bot: &str,
        room: &str,
        task: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_bot_inspector(bot, Some(room), Some(task), cx);
        self.bot_ui.panel.detail.tab.set(DetailTab::Diagnostics);
    }

    fn select_bot_inspector(
        &mut self,
        bot_id: &str,
        room: Option<&str>,
        focus_task: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let selected_room = room
            .map(str::to_owned)
            .or_else(|| self.bot_ui.active.clone());
        if focus_task.is_none() {
            self.bot_ui.panel.all_rooms = selected_room
                .as_ref()
                .and_then(|id| {
                    self.bot_store
                        .conversations
                        .iter()
                        .find(|room| &room.id == id)
                })
                .is_some_and(|room| room.direct_bot_id.is_some());
        }
        self.bot_ui.panel.selected = Some(PanelSelection {
            room: selected_room,
            bot: bot_id.to_owned(),
            task: focus_task.map(str::to_owned),
            turn: None,
        });
        self.bot_ui.panel.tab = PanelTab::Detail;
        self.bot_ui.panel.detail = Rc::new(InspectorState::new(focus_task));
        self.reveal_bot_panel(cx);
        cx.notify();
    }

    pub(super) fn open_bot_turn_inspector(
        &mut self,
        room: &str,
        turn: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bot_ui.panel.selected = Some(PanelSelection {
            room: Some(room.to_owned()),
            bot: String::new(),
            task: None,
            turn: Some(turn.to_owned()),
        });
        self.bot_ui.panel.tab = PanelTab::Detail;
        self.bot_ui.panel.detail = Rc::new(InspectorState::new(None));
        self.reveal_bot_panel(cx);
        cx.notify();
    }
}

fn step_page(page: usize, older: bool, pages: usize) -> usize {
    if older {
        (page + 1).min(pages.saturating_sub(1))
    } else {
        page.saturating_sub(1)
    }
}

fn pager(
    id: &'static str,
    page: usize,
    pages: usize,
    p: Palette,
    newer: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    older: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    row()
        .gap(px(4.))
        .flex_shrink_0()
        .child(
            icon_tool(format!("{id}-newer"), IconName::ChevronLeft, "较新", p)
                .disabled(page == 0)
                .on_click(newer),
        )
        .child(muted(format!("{} / {}", page + 1, pages), p))
        .child(
            icon_tool(format!("{id}-older"), IconName::ChevronRight, "较早", p)
                .disabled(page + 1 >= pages)
                .on_click(older),
        )
}

fn caller_name(caller: &TaskCaller) -> &str {
    match caller {
        TaskCaller::User => "用户",
        TaskCaller::Coordinator => "本地助手",
        TaskCaller::Assistant { bot_name, .. } => bot_name.as_str(),
    }
}

fn task_status(status: TaskStatus, p: Palette) -> Div {
    let color = match status {
        TaskStatus::Queued | TaskStatus::Cancelled => p.dim,
        TaskStatus::Running => p.accent,
        TaskStatus::Succeeded => p.green,
        TaskStatus::Failed => p.danger,
        TaskStatus::Interrupted | TaskStatus::WaitingUser => p.warn,
    };
    row()
        .gap(px(5.))
        .flex_shrink_0()
        .child(status_glyph(status, 14., p))
        .child(panel_text(status.label(), 12., color).font_weight(FontWeight::MEDIUM))
}

pub(super) fn preview(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(max);
    format!("{}…", &text[..end])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DetailTab {
    Message,
    Calls,
    Reply,
    Diagnostics,
}

impl DetailTab {
    fn label(self) -> &'static str {
        match self {
            Self::Message => "请求",
            Self::Calls => "动态",
            Self::Reply => "回复",
            Self::Diagnostics => "CLI 日志",
        }
    }
}

struct InspectorState {
    text_page: Cell<usize>,
    tab: Cell<DetailTab>,
    scroll: ScrollHandle,
    metadata_scroll: ScrollHandle,
}
impl InspectorState {
    fn new(_focus_task: Option<&str>) -> Self {
        Self {
            text_page: Cell::new(0),
            tab: Cell::new(DetailTab::Calls),
            scroll: ScrollHandle::new(),
            metadata_scroll: ScrollHandle::new(),
        }
    }
}

#[derive(Clone, Copy)]
enum HistoryKind<'a> {
    Task(&'a BoardTask),
    Legacy(&'a BotRun),
}

#[derive(Clone, Copy)]
struct HistoryRecord<'a> {
    room: &'a BotConversation,
    kind: HistoryKind<'a>,
}

impl<'a> HistoryRecord<'a> {
    fn started_at(&self) -> u64 {
        match self.kind {
            HistoryKind::Task(task) => task.created_at,
            HistoryKind::Legacy(run) => run.started_at,
        }
    }

    fn id(&self) -> &'a str {
        match self.kind {
            HistoryKind::Task(task) => &task.id,
            HistoryKind::Legacy(run) => &run.id,
        }
    }

    fn request(&self) -> &'a str {
        match self.kind {
            HistoryKind::Task(task) => &task.request,
            HistoryKind::Legacy(run) => &run.prompt,
        }
    }

    fn run(&self) -> Option<&'a BotRun> {
        match self.kind {
            HistoryKind::Task(task) => task.run_id.as_ref().and_then(|id| {
                self.room
                    .runs
                    .iter()
                    .find(|run| run.id == *id)
                    .map(|run| run.as_ref())
            }),
            HistoryKind::Legacy(run) => Some(run),
        }
    }
}

fn bot_history<'a>(
    rooms: &'a [BotConversation],
    bot: &'a str,
    focus_room: Option<&'a str>,
    all_rooms: bool,
) -> impl Iterator<Item = HistoryRecord<'a>> + Clone {
    rooms
        .iter()
        .rev()
        .filter(move |room| all_rooms || focus_room.is_none_or(|id| room.id == id))
        .flat_map(move |room| {
            let tasks = room.tasks.iter().rev().filter_map(move |task| {
                (task.bot_id == bot).then_some(HistoryRecord {
                    room,
                    kind: HistoryKind::Task(task),
                })
            });
            let legacy = room.runs.iter().rev().filter_map(move |run| {
                (run.task_id.is_none() && run.bot_id == bot).then_some(HistoryRecord {
                    room,
                    kind: HistoryKind::Legacy(run),
                })
            });
            tasks.chain(legacy)
        })
}

fn detail_tabs(state: &Rc<InspectorState>, tabs: &[DetailTab], p: Palette) -> Div {
    row()
        .h(px(37.))
        .flex_shrink_0()
        .pt(px(8.))
        .px(px(10.))
        .gap(px(2.))
        .items_stretch()
        .border_b_1()
        .border_color(p.line)
        .children(tabs.iter().copied().enumerate().map(|(index, tab)| {
            let state = state.clone();
            panel_tab(
                ("bot-inspector-detail-tab", index),
                tab.label(),
                None,
                state.tab.get() == tab,
                12.,
                p,
            )
            .on_click(move |_, window, _| {
                if state.tab.get() != tab {
                    state.scroll.set_offset(point(px(0.), px(0.)));
                }
                state.tab.set(tab);
                state.text_page.set(0);
                window.refresh();
            })
        }))
}

fn detail_viewport(
    id: impl Into<ElementId>,
    max_height: Pixels,
    scroll: &ScrollHandle,
    p: Palette,
    content: impl IntoElement,
) -> Div {
    col()
        .relative()
        .min_h_0()
        .child(
            div()
                .id(id)
                .min_h_0()
                .max_h(max_height)
                .overflow_y_scroll()
                .track_scroll(scroll)
                .bg(p.base)
                .px(px(14.))
                .py(px(7.))
                .child(content),
        )
        .child(Scrollbar::vertical(scroll).mode(ScrollbarMode::Always))
}

fn detail_content(
    cache: &markdown::BotMarkdownCache,
    state: &Rc<InspectorState>,
    turn: &MainTurn,
    max_height: Pixels,
    p: Palette,
    owner: WeakEntity<Workbench>,
    origin: Option<crate::workbench::bot_links::LinkOrigin>,
) -> Div {
    let id = &turn.id;
    let (kind, text) = match state.tab.get() {
        DetailTab::Message => ("prompt", turn.prompt.as_str()),
        DetailTab::Reply => ("reply", turn.reply.as_str()),
        DetailTab::Calls | DetailTab::Diagnostics => {
            return detail_text(state, &turn.detail, max_height, p);
        }
    };
    let source = SharedString::from(text);
    col()
        .gap(px(4.))
        .min_h_0()
        .child(detail_viewport(
            format!("bot-inspector-{id}-{kind}"),
            max_height,
            &state.scroll,
            p,
            if source.is_empty() {
                muted("暂无内容。", p).into_any_element()
            } else {
                cache
                    .render(format!("inspector-{id}-{kind}"), text, owner, origin)
                    .into_any_element()
            },
        ))
        .when(!source.is_empty(), |el| {
            el.child(row().justify_end().child(
                icon_tool("copy-bot-markdown", IconName::Copy, "复制原文", p).on_click(
                    move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(source.to_string()));
                    },
                ),
            ))
        })
}

fn detail_text(state: &Rc<InspectorState>, text: &str, max_height: Pixels, p: Palette) -> Div {
    let pages = text.len().div_ceil(DETAIL_PAGE).max(1);
    let page = state.text_page.get().min(pages - 1);
    let start = text.floor_char_boundary(page * DETAIL_PAGE);
    let end = text.floor_char_boundary(((page + 1) * DETAIL_PAGE).min(text.len()));
    let page_text = text[start..end].to_owned();
    let copy = page_text.clone();
    let set_page = |older| {
        let state = state.clone();
        move |_: &ClickEvent, window: &mut Window, _: &mut App| {
            state.text_page.set(step_page(page, older, pages));
            state.scroll.set_offset(point(px(0.), px(0.)));
            window.refresh();
        }
    };
    col()
        .gap(px(4.))
        .min_h_0()
        .child(detail_viewport(
            ("bot-inspector-text", page),
            max_height,
            &state.scroll,
            p,
            if page_text.is_empty() {
                muted("暂无内容。", p).into_any_element()
            } else {
                copyable_text(
                    "bot-inspector-page-text",
                    "复制本页",
                    page_text,
                    |text| message_text(text, p.ink),
                )
                .into_any_element()
            },
        ))
        .when(!copy.is_empty(), |el| {
            el.child(
                row()
                    .gap(px(5.))
                    .justify_end()
                    .when(pages > 1, |row| {
                        row.child(pager(
                            "bot-text",
                            page,
                            pages,
                            p,
                            set_page(false),
                            set_page(true),
                        ))
                    })
                    .child(
                        icon_tool("copy-bot-text-page", IconName::Copy, "复制本页", p).on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            },
                        ),
                    ),
            )
        })
}

include!("inspector_graph.rs");
include!("inspector_panel.rs");
include!("inspector_tasks.rs");
include!("inspector_people.rs");
include!("inspector_detail.rs");
