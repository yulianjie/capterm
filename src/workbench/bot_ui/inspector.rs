use std::{borrow::Cow, collections::HashSet};

use crate::bot::board::{BoardTask, TaskCaller, TaskStatus};

use super::*;

const TABLE_PAGE: usize = 10;
const INSPECT_PAGE: usize = 7;
const DETAIL_PAGE: usize = 5200;
const GRAPH_NODE_WIDTH: f32 = 144.;
const GRAPH_NODE_HEIGHT: f32 = 42.;
const GRAPH_COLUMN: f32 = 198.;
const GRAPH_ROW: f32 = 55.;
const GRAPH_INSET: f32 = 12.;

#[derive(Default)]
pub(super) struct InsightState {
    table_open: bool,
    graph_open: bool,
    table_page: usize,
    graph_turn: usize,
}

impl Workbench {
    pub(super) fn bot_inspection_panels(
        &self,
        room: &BotConversation,
        viewport: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let default = InsightState::default();
        let state = self.bot_ui.insights.get(&room.id).unwrap_or(&default);
        let room_id = room.id.clone();
        let graph_id = room.id.clone();
        let panel_height = (viewport.height * 0.34).min(px(275.)).max(px(118.));
        let panel_height = if state.table_open && state.graph_open {
            panel_height * 0.64
        } else {
            panel_height
        };
        col()
            .flex_shrink_0()
            .bg(p.panel)
            .child(
                row()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(5.))
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        button(
                            "bot-task-table-toggle",
                            format!("任务 · {}", room.tasks.len()),
                            p,
                        )
                        .h(px(27.))
                        .icon(icon(IconName::ListChecks, 13., p.accent))
                        .when(state.table_open, |el| el.bg(p.tint).text_color(p.accent))
                        .accessibility_label(if state.table_open {
                            "收起任务表"
                        } else {
                            "展开任务表"
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let state = view.bot_ui.insights.entry(room_id.clone()).or_default();
                            state.table_open = !state.table_open;
                            cx.notify();
                        })),
                    )
                    .child(
                        button("bot-call-graph-toggle", "调用图", p)
                            .h(px(27.))
                            .icon(icon(IconName::GitBranch, 13., p.accent))
                            .when(state.graph_open, |el| el.bg(p.tint).text_color(p.accent))
                            .accessibility_label(if state.graph_open {
                                "隐藏调用图"
                            } else {
                                "显示调用图"
                            })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let state =
                                    view.bot_ui.insights.entry(graph_id.clone()).or_default();
                                state.graph_open = !state.graph_open;
                                cx.notify();
                            })),
                    ),
            )
            .when(state.table_open, |el| {
                el.child(self.bot_task_table(
                    room,
                    state.table_page,
                    panel_height,
                    viewport.width < px(880.),
                    p,
                    cx,
                ))
            })
            .when(state.graph_open, |el| {
                el.child(self.bot_call_graph(room, state.graph_turn, panel_height, p, cx))
            })
    }

    fn bot_task_table(
        &self,
        room: &BotConversation,
        page: usize,
        height: Pixels,
        compact: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let pages = room.tasks.len().div_ceil(TABLE_PAGE).max(1);
        let page = page.min(pages - 1);
        let room_id = room.id.clone();
        let mono = Theme::global(cx).mono_font_family.clone();
        let id_width = if compact { px(78.) } else { px(242.) };
        let set_page = |older: bool| {
            let room_id = room_id.clone();
            cx.listener(move |view, _, _, cx| {
                view.bot_ui
                    .insights
                    .entry(room_id.clone())
                    .or_default()
                    .table_page = step_page(page, older, pages);
                cx.notify();
            })
        };
        col()
            .id("bot-task-table")
            .border_b_1()
            .border_color(p.line)
            .max_h(height)
            .min_h_0()
            .child(
                row()
                    .gap(px(7.))
                    .justify_between()
                    .px(px(11.))
                    .h(px(27.))
                    .border_b_1()
                    .border_color(p.line)
                    .flex_shrink_0()
                    .child(heading("会话任务"))
                    .when(pages > 1, |header| {
                        header.child(pager(
                            "board",
                            page,
                            pages,
                            p,
                            set_page(false),
                            set_page(true),
                        ))
                    }),
            )
            .when(room.tasks.is_empty(), |table| {
                table.child(muted("此会话暂无任务记录。", p).px(px(12.)).py(px(7.)))
            })
            .when(!room.tasks.is_empty(), |table| {
                table.child(
                    col()
                        .id("bot-task-table-rows")
                        .overflow_y_scroll()
                        .min_h_0()
                        .child(
                            row()
                                .gap(px(7.))
                                .px(px(11.))
                                .h(px(24.))
                                .flex_shrink_0()
                                .child(muted("任务 ID", p).w(id_width).flex_shrink_0())
                                .child(muted("状态", p).w(px(58.)).flex_shrink_0())
                                .child(muted("调用方", p).flex_1())
                                .child(muted("执行助手", p).flex_1()),
                        )
                        .children(
                            room.tasks
                                .iter()
                                .rev()
                                .skip(page * TABLE_PAGE)
                                .take(TABLE_PAGE)
                                .map(|task| {
                                    let room_id = room_id.clone();
                                    let worker = task.bot_id.clone();
                                    let id = task.id.clone();
                                    Button::new(format!("bot-board-task-{id}"))
                                        .ghost()
                                        .w_full()
                                        .h(px(27.))
                                        .rounded(px(0.))
                                        .px(px(11.))
                                        .tooltip(format!(
                                            "{} · {}",
                                            task.id,
                                            preview(&task.request, 220)
                                        ))
                                        .accessibility_label(format!(
                                            "任务 {}，{}，{} 调用 {}",
                                            task.id,
                                            task.status.label(),
                                            caller_name(&task.caller),
                                            task.bot_name
                                        ))
                                        .child(
                                            row()
                                                .w_full()
                                                .gap(px(7.))
                                                .child(
                                                    muted(
                                                        if compact {
                                                            short_id(&task.id)
                                                        } else {
                                                            task.id.clone()
                                                        },
                                                        p,
                                                    )
                                                    .font_family(mono.clone())
                                                    .w(id_width)
                                                    .flex_shrink_0()
                                                    .truncate(),
                                                )
                                                .child(task_status(task.status, p).w(px(58.)))
                                                .child(
                                                    muted(caller_name(&task.caller), p)
                                                        .truncate()
                                                        .flex_1(),
                                                )
                                                .child(heading(task.bot_name.clone()).flex_1()),
                                        )
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.open_bot_inspector(
                                                &worker,
                                                Some(&room_id),
                                                Some(&id),
                                                window,
                                                cx,
                                            );
                                        }))
                                }),
                        ),
                )
            })
    }

    fn bot_call_graph(
        &self,
        room: &BotConversation,
        page: usize,
        height: Pixels,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let task_turns = room
            .tasks
            .iter()
            .map(|task| task.turn_id.as_str())
            .collect::<HashSet<_>>();
        let turns = room
            .turns
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, turn)| task_turns.contains(turn.id.as_str()));
        let count = turns.clone().count().max(1);
        let page = page.min(count - 1);
        let selected = turns.into_iter().nth(page);
        let room_id = room.id.clone();
        let set_page = |older| {
            let room_id = room_id.clone();
            cx.listener(move |view, _, _, cx| {
                view.bot_ui
                    .insights
                    .entry(room_id.clone())
                    .or_default()
                    .graph_turn = step_page(page, older, count);
                cx.notify();
            })
        };
        col()
            .max_h(height)
            .min_h_0()
            .border_b_1()
            .border_color(p.line)
            .child(
                row()
                    .justify_between()
                    .gap(px(7.))
                    .h(px(27.))
                    .px(px(11.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(p.line)
                    .child(heading(selected.map_or_else(
                        || "调用图".to_owned(),
                        |(index, _)| format!("调用图 · 第 {} 轮", index + 1),
                    )))
                    .when(count > 1, |header| {
                        header.child(pager(
                            "graph",
                            page,
                            count,
                            p,
                            set_page(false),
                            set_page(true),
                        ))
                    }),
            )
            .child(if let Some((_, turn)) = selected {
                self.bot_call_graph_canvas(room, turn, p, cx)
                    .into_any_element()
            } else {
                muted("此会话暂无调用关系。", p)
                    .px(px(12.))
                    .py(px(7.))
                    .into_any_element()
            })
    }

    fn bot_call_graph_canvas(
        &self,
        room: &BotConversation,
        turn: &MainTurn,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let tasks = room
            .tasks
            .iter()
            .filter(|task| task.turn_id == turn.id)
            .map(|task| task.as_ref())
            .collect::<Vec<_>>();
        let layout = graph_layout(&tasks);
        let track_width = (layout.columns.saturating_sub(1) as f32) * GRAPH_COLUMN
            + GRAPH_NODE_WIDTH
            + GRAPH_INSET * 2.;
        let track_height = (layout.rows.saturating_sub(1) as f32) * GRAPH_ROW
            + GRAPH_NODE_HEIGHT
            + GRAPH_INSET * 2.;
        let edges = layout
            .nodes
            .iter()
            .filter_map(|node| {
                node.parent
                    .map(|parent| (layout.nodes[parent].position(), node.position()))
            })
            .collect::<Vec<_>>();
        let room_id = room.id.clone();
        let turn_id = turn.id.clone();
        let root_status = turn.status;
        let details_room = room_id.clone();
        div()
            .id("bot-call-graph-canvas")
            .min_h_0()
            .overflow_x_scroll()
            .overflow_y_scroll()
            .bg(p.base)
            .child(
                div()
                    .relative()
                    .w(px(track_width))
                    .h(px(track_height))
                    .flex_shrink_0()
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                for &(from, to) in &edges {
                                    paint_edge(bounds.origin + from, bounds.origin + to, p, window);
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .children(layout.nodes.iter().enumerate().map(|(index, node)| {
                        let origin = node.position();
                        let action = button(format!("bot-graph-node-{index}"), "", p)
                            .absolute()
                            .left(origin.x)
                            .top(origin.y)
                            .w(px(GRAPH_NODE_WIDTH))
                            .h(px(GRAPH_NODE_HEIGHT))
                            .items_center()
                            .justify_start()
                            .bg(p.raised)
                            .border_color(p.line_strong);
                        if let Some(task) = node.task {
                            let worker = task.bot_id.clone();
                            let id = task.id.clone();
                            let room = room_id.clone();
                            action
                                .accessibility_label(format!(
                                    "{}，由 {} 调用，{}，任务 {}",
                                    task.bot_name,
                                    caller_name(&task.caller),
                                    task.status.label(),
                                    task.id
                                ))
                                .tooltip(format!("{} · {}", caller_name(&task.caller), task.id))
                                .child(
                                    col()
                                        .gap(px(2.))
                                        .w_full()
                                        .child(heading(if task.board_refresh {
                                            format!("{} · 更新任务表", task.bot_name)
                                        } else {
                                            task.bot_name.clone()
                                        }))
                                        .child(task_status(task.status, p)),
                                )
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.open_bot_inspector(
                                        &worker,
                                        Some(&room),
                                        Some(&id),
                                        window,
                                        cx,
                                    );
                                }))
                        } else {
                            let room = details_room.clone();
                            let turn = turn_id.clone();
                            action
                                .bg(p.tint)
                                .accessibility_label(format!("主会话，{}", root_status.label()))
                                .child(
                                    col()
                                        .gap(px(2.))
                                        .w_full()
                                        .child(heading("主会话"))
                                        .child(bot_status(root_status, p)),
                                )
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.open_bot_turn_inspector(&room, &turn, window, cx);
                                }))
                        }
                    })),
            )
    }

    pub(super) fn open_bot_inspector(
        &mut self,
        bot_id: &str,
        room: Option<&str>,
        focus_task: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = Rc::new(InspectorState::new(focus_task));
        let room = room
            .map(str::to_owned)
            .or_else(|| self.bot_ui.active.clone());
        let bot_id = bot_id.to_owned();
        let p = Palette::new(self.settings.light);
        let weak = cx.weak_entity();
        window.open_dialog(cx, move |dialog, window, cx| {
            let body = weak
                .upgrade()
                .map(|entity| {
                    let view = entity.read(cx);
                    let history = bot_history(
                        &view.bot_store.conversations,
                        &bot_id,
                        room.as_deref(),
                        state.all_rooms.get(),
                    );
                    let keep_task = state.focus_task.borrow().clone();
                    if let Some(ref id) = keep_task {
                        if let Some(item) = history.clone().position(|item| item.id() == id) {
                            state.page.set(item / INSPECT_PAGE);
                            state.selected.replace(Some(id.clone()));
                        }
                        state.focus_task.replace(None);
                    }
                    let count = history.clone().count();
                    let pages = count.div_ceil(INSPECT_PAGE).max(1);
                    let page = state.page.get().min(pages - 1);
                    let items = history
                        .skip(page * INSPECT_PAGE)
                        .take(INSPECT_PAGE)
                        .collect::<Vec<_>>();
                    let selected = state.selected.borrow();
                    let record = items
                        .iter()
                        .find(|item| selected.as_deref() == Some(item.id()))
                        .or_else(|| items.first());
                    let name = view
                        .bot_store
                        .bots
                        .iter()
                        .find(|bot| bot.id == bot_id)
                        .map(|bot| bot.name.as_str())
                        .or_else(|| record.map(HistoryRecord::worker))
                        .unwrap_or("历史助手");
                    render_history(
                        name,
                        count,
                        &items,
                        record,
                        &state,
                        room.is_some(),
                        page,
                        pages,
                        window,
                        p,
                    )
                })
                .unwrap_or_else(|| muted("工作台已关闭。", p));
            bot_dialog(dialog, "助手会话", window, p)
                .w(px(765.).min(window.viewport_size().width - px(28.)))
                .child(body)
                .child(
                    dialog_buttons(p).child(
                        button("close-bot-inspector", "关闭", p)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    pub(super) fn open_bot_turn_inspector(
        &self,
        room: &str,
        turn: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let room = room.to_owned();
        let turn_id = turn.to_owned();
        let p = Palette::new(self.settings.light);
        let view = cx.weak_entity();
        let state = Rc::new(InspectorState::new(None));
        window.open_dialog(cx, move |dialog, window, cx| {
            let body = view
                .upgrade()
                .and_then(|entity| {
                    let view = entity.read(cx);
                    let turn = view
                        .bot_store
                        .conversations
                        .iter()
                        .find(|thread| thread.id == room)?
                        .turns
                        .iter()
                        .find(|turn| turn.id == turn_id)?;
                    let text = match state.tab.get() {
                        DetailTab::Reply => turn.reply.as_str(),
                        DetailTab::Calls => turn.detail.as_str(),
                        _ => turn.prompt.as_str(),
                    };
                    Some(
                        col()
                            .gap(px(8.))
                            .p(px(12.))
                            .child(detail_tabs(
                                &state,
                                &[DetailTab::Message, DetailTab::Calls, DetailTab::Reply],
                                p,
                            ))
                            .child(detail_content(
                                &state,
                                &format!("turn-{}", turn.id),
                                text,
                                (window.viewport_size().height * 0.55).max(px(116.)),
                                p,
                            )),
                    )
                })
                .unwrap_or_else(|| muted("会话记录已删除。", p));
            bot_dialog(dialog, "本地对话详情", window, p)
                .w(px(685.).min(window.viewport_size().width - px(28.)))
                .child(body)
                .child(
                    dialog_buttons(p).child(
                        button("close-bot-turn-inspector", "关闭", p)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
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
        TaskStatus::Queued => p.muted,
        TaskStatus::Running => p.accent,
        TaskStatus::Succeeded => p.green,
        TaskStatus::Failed => p.danger,
        TaskStatus::Cancelled | TaskStatus::Interrupted => p.warn,
    };
    row()
        .gap(px(4.))
        .flex_shrink_0()
        .text_color(color)
        .text_size(ui_text(11.))
        .child(div().size(px(5.)).rounded_full().bg(color))
        .child(status.label())
}

fn short_id(id: &str) -> String {
    id.chars().take(10).collect()
}

pub(super) fn preview(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(max);
    format!("{}…", &text[..end])
}

struct GraphNode<'a> {
    task: Option<&'a BoardTask>,
    parent: Option<usize>,
    depth: usize,
    row: usize,
}

impl GraphNode<'_> {
    fn position(&self) -> Point<Pixels> {
        point(
            px(GRAPH_INSET + self.depth as f32 * GRAPH_COLUMN),
            px(GRAPH_INSET + self.row as f32 * GRAPH_ROW),
        )
    }
}

struct GraphLayout<'a> {
    nodes: Vec<GraphNode<'a>>,
    rows: usize,
    columns: usize,
}

fn graph_layout<'a>(tasks: &[&'a BoardTask]) -> GraphLayout<'a> {
    let mut nodes = vec![GraphNode {
        task: None,
        parent: None,
        depth: 0,
        row: 0,
    }];
    let mut indices = HashMap::<&str, usize>::new();
    let mut next_rows = vec![1];
    for &task in tasks {
        let parent = match &task.caller {
            TaskCaller::Assistant { task_id, .. } => indices.get(task_id.as_str()).copied(),
            TaskCaller::Coordinator | TaskCaller::User => Some(0),
        };
        let (depth, parent_row) = parent.map_or((0, 0), |index| {
            let parent = &nodes[index];
            (parent.depth + 1, parent.row)
        });
        if next_rows.len() <= depth {
            next_rows.resize(depth + 1, 0);
        }
        let row = next_rows[depth].max(parent_row);
        next_rows[depth] = row + 1;
        indices.insert(&task.id, nodes.len());
        nodes.push(GraphNode {
            task: Some(task),
            parent,
            depth,
            row,
        });
    }
    GraphLayout {
        nodes,
        rows: next_rows.iter().copied().max().unwrap_or(1),
        columns: next_rows.len(),
    }
}

fn paint_edge(from: Point<Pixels>, to: Point<Pixels>, p: Palette, window: &mut Window) {
    let from = from + point(px(GRAPH_NODE_WIDTH), px(GRAPH_NODE_HEIGHT / 2.));
    let to = to + point(px(0.), px(GRAPH_NODE_HEIGHT / 2.));
    let mid_x = from.x + (to.x - from.x) / 2.;
    let mut path = PathBuilder::stroke(px(1.25));
    path.move_to(from);
    path.line_to(point(mid_x, from.y));
    path.line_to(point(mid_x, to.y));
    path.line_to(to);
    path.move_to(to - point(px(6.), px(4.)));
    path.line_to(to);
    path.line_to(to - point(px(6.), px(-4.)));
    if let Ok(path) = path.build() {
        window.paint_path(path, p.muted.opacity(0.72));
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum DetailTab {
    Message,
    Calls,
    Reply,
    Diagnostics,
}

impl DetailTab {
    fn label(self) -> &'static str {
        match self {
            Self::Message => "任务内容",
            Self::Calls => "调用详情",
            Self::Reply => "回复",
            Self::Diagnostics => "CLI 日志",
        }
    }
}

struct InspectorState {
    all_rooms: Cell<bool>,
    page: Cell<usize>,
    text_page: Cell<usize>,
    tab: Cell<DetailTab>,
    selected: RefCell<Option<String>>,
    focus_task: RefCell<Option<String>>,
}

impl InspectorState {
    fn new(focus_task: Option<&str>) -> Self {
        Self {
            all_rooms: Cell::new(false),
            page: Cell::new(0),
            text_page: Cell::new(0),
            tab: Cell::new(DetailTab::Message),
            selected: RefCell::new(None),
            focus_task: RefCell::new(focus_task.map(str::to_owned)),
        }
    }

    fn select_page(&self, page: usize) {
        self.page.set(page);
        self.selected.replace(None);
        self.text_page.set(0);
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
    outgoing: bool,
}

impl<'a> HistoryRecord<'a> {
    fn id(&self) -> &'a str {
        match self.kind {
            HistoryKind::Task(task) => &task.id,
            HistoryKind::Legacy(run) => &run.id,
        }
    }

    fn worker(&self) -> &'a str {
        match self.kind {
            HistoryKind::Task(task) => &task.bot_name,
            HistoryKind::Legacy(run) => &run.bot_name,
        }
    }

    fn request(&self) -> &'a str {
        match self.kind {
            HistoryKind::Task(task) => &task.request,
            HistoryKind::Legacy(run) => &run.prompt,
        }
    }

    fn status(&self, p: Palette) -> Div {
        match self.kind {
            HistoryKind::Task(task) => task_status(task.status, p),
            HistoryKind::Legacy(run) => bot_status(run.status, p),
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

    fn text(&self, tab: DetailTab) -> Cow<'a, str> {
        match tab {
            DetailTab::Message => Cow::Borrowed(self.request()),
            DetailTab::Reply => Cow::Borrowed(self.run().map_or("", |run| run.output.as_str())),
            DetailTab::Diagnostics => {
                Cow::Borrowed(self.run().map_or("", |run| run.diagnostics.as_str()))
            }
            DetailTab::Calls => {
                let lines = match self.kind {
                    HistoryKind::Task(task) => {
                        let mut lines = vec![
                            format!("任务 ID · {}", task.id),
                            format!("调用方 · {}", caller_name(&task.caller)),
                            format!("执行助手 · {}", task.bot_name),
                            format!("任务状态 · {}", task.status.label()),
                        ];
                        if let TaskCaller::Assistant { task_id, .. } = &task.caller {
                            lines.push(format!("上游任务 ID · {task_id}"));
                        }
                        if let Some(reported) = task.reported_status {
                            lines.push(format!("助手报告 · {}", reported.label()));
                        }
                        if let Some(progress) = &task.progress {
                            lines.push(progress.clone());
                        }
                        if let Some(detail) = &task.detail {
                            lines.push(detail.clone());
                        }
                        lines
                    }
                    HistoryKind::Legacy(run) => vec![
                        format!("历史运行 ID · {}", run.id),
                        format!("执行助手 · {}", run.bot_name),
                        format!("运行状态 · {}", run.status.label()),
                    ],
                };
                let mut text = lines.join("\n");
                if let Some(run) = self.run() {
                    for (label, value) in [
                        ("主机", run.target.as_str()),
                        ("工作目录", run.working_dir.as_str()),
                        ("模型", run.model.as_deref().unwrap_or("")),
                        ("CLI 会话 ID", run.native_session_id().unwrap_or("")),
                        ("运行详情", run.detail.as_deref().unwrap_or("")),
                    ] {
                        if !value.is_empty() {
                            use std::fmt::Write as _;
                            let _ = write!(text, "\n{label} · {value}");
                        }
                    }
                }
                Cow::Owned(text)
            }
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
                let outgoing =
                    matches!(&task.caller, TaskCaller::Assistant { bot_id, .. } if bot_id == bot);
                (task.bot_id == bot || outgoing).then_some(HistoryRecord {
                    room,
                    kind: HistoryKind::Task(task),
                    outgoing,
                })
            });
            let legacy = room.runs.iter().rev().filter_map(move |run| {
                (run.task_id.is_none() && run.bot_id == bot).then_some(HistoryRecord {
                    room,
                    kind: HistoryKind::Legacy(run),
                    outgoing: false,
                })
            });
            tasks.chain(legacy)
        })
}

#[allow(clippy::too_many_arguments)]
fn render_history(
    name: &str,
    count: usize,
    items: &[HistoryRecord<'_>],
    record: Option<&HistoryRecord<'_>>,
    state: &Rc<InspectorState>,
    has_room: bool,
    page: usize,
    pages: usize,
    window: &Window,
    p: Palette,
) -> Div {
    let compact = window.viewport_size().width < px(675.);
    let height = (window.viewport_size().height - px(250.)).clamp(px(165.), px(580.));
    let control = state.clone();
    let set_page = |older| {
        let state = state.clone();
        move |_: &ClickEvent, window: &mut Window, _: &mut App| {
            state.select_page(step_page(page, older, pages));
            window.refresh();
        }
    };
    let list = col()
        .min_w_0()
        .gap(px(5.))
        .when(!compact, |el| el.w(px(222.)).flex_shrink_0())
        .child(
            row()
                .justify_between()
                .gap(px(5.))
                .child(muted(format!("{} 条记录", count), p))
                .when(pages > 1, |el| {
                    el.child(pager(
                        "bot-history",
                        page,
                        pages,
                        p,
                        set_page(false),
                        set_page(true),
                    ))
                }),
        )
        .child(
            col()
                .id("bot-inspector-history")
                .gap(px(4.))
                .min_h_0()
                .overflow_y_scroll()
                .max_h(if compact { px(118.) } else { height - px(29.) })
                .children(items.iter().map(|item| {
                    let id = item.id().to_owned();
                    let selected = record.is_some_and(|record| record.id() == id);
                    let state = state.clone();
                    let title = preview(item.request(), 120);
                    Button::new(format!("bot-inspector-history-{id}"))
                        .ghost()
                        .w_full()
                        .h(px(43.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(if selected {
                            p.accent.opacity(0.5)
                        } else {
                            p.line
                        })
                        .when(selected, |el| el.bg(p.tint))
                        .accessibility_label(format!("{} · {}", short_id(&id), title))
                        .child(
                            col()
                                .w_full()
                                .min_w_0()
                                .gap(px(2.))
                                .items_start()
                                .child(heading(title).w_full())
                                .child(
                                    row()
                                        .w_full()
                                        .gap(px(5.))
                                        .child(item.status(p))
                                        .child(
                                            muted(if item.outgoing { "发起" } else { "执行" }, p)
                                                .flex_shrink_0(),
                                        )
                                        .child(
                                            muted(item.room.title.clone(), p).truncate().flex_1(),
                                        ),
                                ),
                        )
                        .on_click(move |_, window, _| {
                            state.selected.replace(Some(id.clone()));
                            state.text_page.set(0);
                            window.refresh();
                        })
                })),
        )
        .when(items.is_empty(), |el| {
            el.child(muted("当前范围暂无记录。", p))
        });
    let detail = record.map(|record| {
        let text = record.text(state.tab.get());
        let full_id = record.id().to_owned();
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(7.))
            .child(
                row()
                    .gap(px(6.))
                    .justify_between()
                    .child(
                        heading(if record.outgoing {
                            format!("调用 {}", record.worker())
                        } else {
                            format!("{} 的任务", record.worker())
                        })
                        .flex_1(),
                    )
                    .child(
                        icon_tool("copy-bot-task-id", IconName::Copy, "复制全局任务 ID", p)
                            .tooltip(full_id.clone())
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(full_id.clone()))
                            }),
                    ),
            )
            .child(detail_tabs(
                state,
                &[
                    DetailTab::Message,
                    DetailTab::Calls,
                    DetailTab::Reply,
                    DetailTab::Diagnostics,
                ],
                p,
            ))
            .child(detail_content(
                state,
                &format!("task-{}", record.id()),
                &text,
                if compact {
                    (height - px(185.)).max(px(90.))
                } else {
                    height - px(65.)
                },
                p,
            ))
    });
    col()
        .gap(px(8.))
        .p(px(12.))
        .max_h(height + px(38.))
        .child(
            row()
                .gap(px(7.))
                .justify_between()
                .child(heading(name.to_owned()).flex_1())
                .when(has_room, |el| {
                    el.child(
                        button(
                            "bot-inspector-scope",
                            if state.all_rooms.get() {
                                "全部会话"
                            } else {
                                "当前会话"
                            },
                            p,
                        )
                        .h(px(25.))
                        .icon(icon(IconName::MessageSquare, 12., p.accent))
                        .tooltip("切换当前会话与全部会话")
                        .on_click(move |_, window, _| {
                            control.all_rooms.set(!control.all_rooms.get());
                            control.select_page(0);
                            window.refresh();
                        }),
                    )
                }),
        )
        .child(if compact {
            col()
                .gap(px(8.))
                .min_h_0()
                .child(list)
                .children(detail)
                .into_any_element()
        } else {
            row()
                .items_start()
                .gap(px(12.))
                .min_h_0()
                .items_stretch()
                .child(list)
                .children(detail)
                .into_any_element()
        })
}

fn detail_tabs(state: &Rc<InspectorState>, tabs: &[DetailTab], p: Palette) -> Div {
    row()
        .gap(px(4.))
        .flex_wrap()
        .children(tabs.iter().copied().enumerate().map(|(index, tab)| {
            let state = state.clone();
            button(("bot-inspector-detail-tab", index), tab.label(), p)
                .h(px(24.))
                .when(state.tab.get() == tab, |el| {
                    el.bg(p.tint).text_color(p.accent)
                })
                .on_click(move |_, window, _| {
                    state.tab.set(tab);
                    state.text_page.set(0);
                    window.refresh();
                })
        }))
}

fn detail_viewport(id: impl Into<ElementId>, max_height: Pixels, p: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .max_h(max_height)
        .overflow_y_scroll()
        .bg(p.base)
        .border_1()
        .border_color(p.line)
        .rounded(px(5.))
        .p(px(8.))
}

fn detail_content(
    state: &Rc<InspectorState>,
    id: &str,
    text: &str,
    max_height: Pixels,
    p: Palette,
) -> Div {
    let kind = match state.tab.get() {
        DetailTab::Message => "prompt",
        DetailTab::Reply => "reply",
        DetailTab::Calls | DetailTab::Diagnostics => {
            return detail_text(state, text, max_height, p);
        }
    };
    let source = SharedString::from(text);
    col()
        .gap(px(4.))
        .min_h_0()
        .child(
            detail_viewport(format!("bot-inspector-{id}-{kind}"), max_height, p).child(
                if source.is_empty() {
                    muted("暂无内容。", p).into_any_element()
                } else {
                    markdown::render("bot-inspector-markdown", source.clone()).into_any_element()
                },
            ),
        )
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
            window.refresh();
        }
    };
    col()
        .gap(px(4.))
        .min_h_0()
        .child(
            detail_viewport(("bot-inspector-text", page), max_height, p).child(
                if page_text.is_empty() {
                    muted("暂无内容。", p)
                } else {
                    message_text(page_text, p.ink)
                },
            ),
        )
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
