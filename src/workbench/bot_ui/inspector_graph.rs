const GRAPH_NODE_HEIGHT: f32 = 56.;
const GRAPH_ROW_HEIGHT: f32 = GRAPH_NODE_HEIGHT + 20.;
const GRAPH_HEADER: f32 = 26.;

struct GraphScope<'a> {
    turns: Vec<(usize, &'a MainTurn)>,
    pinned: Option<usize>,
    visible: Vec<(usize, &'a MainTurn)>,
}

impl<'a> GraphScope<'a> {
    fn new(room: &'a BotConversation, focus: Option<&str>) -> Self {
        let mut active = HashMap::new();
        for task in &room.tasks {
            *active.entry(task.turn_id.as_str()).or_insert(false) |=
                task.status.is_active() || task.status == TaskStatus::WaitingUser;
        }
        let turns: Vec<_> = room
            .turns
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, t)| {
                t.status.is_running() || active.contains_key(t.id.as_str()) || t.has_steering()
            })
            .map(|(i, t)| (i, t.as_ref()))
            .collect();
        let pinned = focus.and_then(|id| turns.iter().position(|(_, t)| t.id == id));
        let mut visible = if let Some(page) = pinned {
            vec![turns[page]]
        } else {
            turns
                .iter()
                .copied()
                .filter(|(_, t)| t.status.is_running() || active.get(t.id.as_str()) == Some(&true))
                .collect()
        };
        if visible.is_empty()
            && let Some(last) = turns
                .iter()
                .find(|(_, t)| active.contains_key(t.id.as_str()))
                .or(turns.first())
        {
            visible.push(*last);
        }
        Self {
            turns,
            pinned,
            visible,
        }
    }

    fn current_page(&self) -> usize {
        self.visible
            .first()
            .and_then(|(index, _)| self.turns.iter().position(|(i, _)| i == index))
            .unwrap_or(0)
    }

    fn contains(&self, task: &BoardTask) -> bool {
        self.visible.iter().any(|(_, t)| t.id == task.turn_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GraphLink {
    Dependency,
    Inspect,
    Interrupt,
}

impl GraphLink {
    fn color(self, p: Palette) -> Hsla {
        match self {
            Self::Dependency => p.dim,
            Self::Inspect => p.accent,
            Self::Interrupt => p.danger,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Dependency => "依赖",
            Self::Inspect => "查看",
            Self::Interrupt => "打断",
        }
    }
}

fn graph_links<'a>(tasks: &[&'a BoardTask]) -> Vec<(&'a str, &'a str, GraphLink)> {
    let mut links = Vec::new();
    for &task in tasks {
        for id in &task.depends_on {
            links.push((id.as_str(), task.id.as_str(), GraphLink::Dependency));
        }
        let legacy_inspect = task.parent_task_id().zip(task.inspect_target.as_deref());
        let current_inspections = task
            .inspection_targets()
            .map(|target| (task.id.as_str(), target));
        for (source, target) in current_inspections.chain(legacy_inspect) {
            let link = (source, target, GraphLink::Inspect);
            if !links.contains(&link) {
                links.push(link);
            }
        }
        for id in &task.interrupted_by {
            links.push((id.as_str(), task.id.as_str(), GraphLink::Interrupt));
        }
    }
    links
}

fn graph_task_activity(
    room: &BotConversation,
    task: &BoardTask,
    streaming: bool,
) -> (String, Option<String>) {
    let summary = match task.status {
        TaskStatus::Running if task.withdrawn.is_some() => "正在停止，等待回执".to_owned(),
        TaskStatus::Running | TaskStatus::Queued if task.pending_scope().is_some() => {
            "调整读写范围".to_owned()
        }
        TaskStatus::Running | TaskStatus::Queued if task.has_pending_continuation() => {
            "等待补查".to_owned()
        }
        TaskStatus::Running => {
            let run = task.run_id.as_deref().and_then(|id| {
                room.runs
                    .iter()
                    .rev()
                    .find(|r| r.id == id && r.task_id.as_deref() == Some(&task.id))
            });
            let latest = run.and_then(|run| {
                let mut entries = visible_run_activity(run, streaming).rev().filter(|event| {
                    event.kind != ActivityKind::Report
                        && event.kind != ActivityKind::Handoff
                        && !event.text.trim().is_empty()
                        && event.at >= run.started_at
                });
                entries
                    .clone()
                    .find(|event| event.running == Some(true))
                    .or_else(|| entries.next())
            });
            if let Some(event) = latest {
                let action = event
                    .text
                    .trim()
                    .strip_prefix("$ ")
                    .unwrap_or(event.text.trim());
                return (action.to_owned(), task.progress.clone());
            }
            if let Some(line) = run.and_then(|run| {
                visible_run_reply(run, streaming)
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
            }) {
                return (preview(line.trim(), 480), task.progress.clone());
            }
            task.progress
                .clone()
                .unwrap_or_else(|| task.status.label().into())
        }
        TaskStatus::WaitingUser => task
            .question
            .as_ref()
            .map(|q| q.question.clone())
            .unwrap_or_else(|| "等待你".into()),
        TaskStatus::Queued if task.pending_coordinator_retry().is_some() => "等待重试".into(),
        TaskStatus::Queued => {
            panel_waiting_dependencies(room, task).unwrap_or_else(|| "待执行".into())
        }
        TaskStatus::Succeeded => task.progress.clone().unwrap_or_else(|| "已完成".into()),
        _ => task
            .detail
            .clone()
            .unwrap_or_else(|| task.status.label().into()),
    };
    (summary, None)
}

struct GraphCamera {
    zoom: Cell<Option<f32>>,
    fit_all: Cell<bool>,
    scroll: ScrollHandle,
    pan: Cell<Point<Pixels>>,
    drag: Cell<Option<(Point<Pixels>, Point<Pixels>)>>,
    folded: RefCell<HashSet<String>>,
    click: Cell<u64>,
}

impl Default for GraphCamera {
    fn default() -> Self {
        Self {
            zoom: Cell::new(None),
            fit_all: Cell::new(false),
            scroll: ScrollHandle::new(),
            pan: Cell::new(point(px(0.), px(0.))),
            drag: Cell::new(None),
            folded: RefCell::new(HashSet::new()),
            click: Cell::new(0),
        }
    }
}

impl GraphCamera {
    fn reset(&self) {
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.zoom.set(None);
        self.fit_all.set(false);
        self.click.set(self.click.get().wrapping_add(1));
        self.pan.set(point(px(0.), px(0.)));
    }

    fn toggle_fit(&self) {
        let fit = !self.fit_all.get();
        self.reset();
        self.fit_all.set(fit);
    }

    fn layout(&self, graph: &CallGraph<'_>, size: Size<Pixels>) -> (f32, Pixels) {
        let width_fit = 1.0_f32.min((f32::from(size.width) - 10.).max(1.) / graph.width);
        if self.fit_all.get() {
            let fit = width_fit.min((f32::from(size.height) - 10.).max(1.) / graph.height);
            return (fit, size.height);
        }
        let scale = self.zoom.get().unwrap_or(width_fit.max(0.78));
        (scale, size.height.max(px(graph.height * scale + 10.)))
    }

    fn zoom_by(&self, scale: f32, amount: f32) {
        self.fit_all.set(false);
        self.zoom.set(Some((scale + amount).clamp(0.5, 2.)));
    }
}

struct GraphNode<'a> {
    task: Option<&'a BoardTask>,
    parent: Option<usize>,
    origin: Point<Pixels>,
    width: f32,
}

impl GraphNode<'_> {
    fn anchor(&self, right: bool) -> Point<Pixels> {
        self.origin
            + point(
                px(if right { self.width } else { 0. }),
                px(GRAPH_NODE_HEIGHT / 2.),
            )
    }
}

struct CallGraph<'a> {
    nodes: Vec<GraphNode<'a>>,
    width: f32,
    height: f32,
}

impl<'a> CallGraph<'a> {
    fn new(tasks: &[&'a BoardTask], folded: &HashSet<String>, wide: bool) -> Self {
        let width = if wide { 184. } else { 116. };
        let pad = if wide { 10. } else { 8. };
        let coordinator_x = pad + 26. + if wide { 30. } else { 11. };
        let roots_x = coordinator_x + 26. + if wide { 40. } else { 16. };
        let column = width + 44.;
        let mut graph = Self {
            nodes: vec![
                GraphNode {
                    task: None,
                    parent: None,
                    origin: point(px(pad), px(pad)),
                    width: 26.,
                },
                GraphNode {
                    task: None,
                    parent: Some(0),
                    origin: point(px(coordinator_x), px(pad)),
                    width: 26.,
                },
            ],
            width: roots_x + width + pad,
            height: GRAPH_NODE_HEIGHT + pad * 2.,
        };
        let mut children = HashMap::<&str, Vec<&BoardTask>>::new();
        for &task in tasks {
            if let Some(parent) = task.parent_task_id() {
                children.entry(parent).or_default().push(task);
            }
        }
        let mut roots = tasks
            .iter()
            .copied()
            .filter(|task| {
                task.parent_task_id()
                    .is_none_or(|parent| !tasks.iter().any(|task| task.id == parent))
            })
            .collect::<Vec<_>>();
        roots.sort_by_key(|task| !children.contains_key(task.id.as_str()));
        let mut next_rows = Vec::new();
        let mut placed = HashSet::new();
        let mut stack = roots
            .into_iter()
            .rev()
            .map(|task| (task, usize::from(task.caller != TaskCaller::User), 0, 0))
            .collect::<Vec<_>>();
        while let Some((task, parent, depth, parent_row)) = stack.pop() {
            if !placed.insert(task.id.as_str()) {
                continue;
            }
            if next_rows.len() <= depth {
                next_rows.resize(depth + 1, 0);
            }
            let index = graph.nodes.len();
            let lane = next_rows[depth].max(parent_row);
            next_rows[depth] = lane + 1;
            let x = roots_x + depth as f32 * column;
            let y = pad + lane as f32 * GRAPH_ROW_HEIGHT;
            graph.width = graph.width.max(x + width + pad);
            graph.height = graph.height.max(y + GRAPH_NODE_HEIGHT + pad);
            graph.nodes.push(GraphNode {
                task: Some(task),
                parent: Some(parent),
                origin: point(px(x), px(y)),
                width,
            });
            if !folded.contains(&task.id)
                && let Some(children) = children.get(task.id.as_str())
            {
                stack.extend(
                    children
                        .iter()
                        .rev()
                        .map(|child| (*child, index, depth + 1, lane)),
                );
            }
        }
        if tasks.iter().any(|t| {
            !t.depends_on.is_empty()
                || t.inspect_target.is_some()
                || t.inspection_targets().next().is_some()
                || !t.interrupted_by.is_empty()
        }) {
            graph.width += 34.;
            graph.height += 8.;
        }
        let center = px((graph.height - GRAPH_NODE_HEIGHT) / 2.);
        graph.nodes[0].origin.y = center;
        graph.nodes[1].origin.y = center;
        graph
    }
}

fn graph_colour(status: Option<TaskStatus>, p: Palette) -> Hsla {
    match status {
        Some(TaskStatus::Running) => p.accent.opacity(0.6),
        Some(TaskStatus::WaitingUser) => p.warn.opacity(0.6),
        _ => p.line_strong,
    }
}

fn graph_curve(window: &mut Window, from: Point<Pixels>, to: Point<Pixels>, color: Hsla) {
    let bend = (to.x - from.x) * 0.58;
    let mut path = PathBuilder::stroke(px(1.45));
    path.move_to(from);
    path.cubic_bezier_to(to, from + point(bend, px(0.)), to - point(bend, px(0.)));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

// Route in the gaps between columns and rows. Separate tracks keep a query,
// a subsequent stop and a dependency between the same pair distinguishable.
fn graph_link(
    window: &mut Window,
    from: Point<Pixels>,
    to: Point<Pixels>,
    kind: GraphLink,
    scale: f32,
    p: Palette,
) {
    let track = match kind {
        GraphLink::Dependency => 0.,
        GraphLink::Inspect => 1.,
        GraphLink::Interrupt => 2.,
    };
    let dy = px((track - 1.) * 11. * scale);
    let start = from + point(px(0.), dy + px(3. * scale));
    let end = to + point(px(0.), dy - px(3. * scale));
    let offset = px((12. + track * 9.) * scale);
    let a = start + point(offset, px(0.));
    let b = end + point(offset, px(0.));
    let lane = to.y + px((GRAPH_NODE_HEIGHT * 0.5 + 4. + track * 4.) * scale);
    let route = if a.x == b.x {
        [start, a, a, b, b, end]
    } else {
        [start, a, point(a.x, lane), point(b.x, lane), b, end]
    };
    let mut path = PathBuilder::stroke(px(if kind == GraphLink::Dependency {
        1.
    } else {
        1.5
    }));
    for points in route.windows(2) {
        let (a, b) = (points[0], points[1]);
        if a == b {
            continue;
        }
        let length = f32::from((b.x - a.x).abs() + (b.y - a.y).abs());
        let (count, duty) = match kind {
            GraphLink::Dependency => ((length / 7.).round().max(1.) as usize, 0.58),
            GraphLink::Inspect => ((length / 4.).round().max(1.) as usize, 0.4),
            GraphLink::Interrupt => (1, 1.),
        };
        let count = count.min(120);
        for i in 0..count {
            path.move_to(a + (b - a) * (i as f32 / count as f32));
            path.line_to(a + (b - a) * ((i as f32 + duty) / count as f32));
        }
    }
    let arrow = scale.clamp(0.7, 1.4);
    path.move_to(end + point(px(4. * arrow), px(-3. * arrow)));
    path.line_to(end);
    path.line_to(end + point(px(4. * arrow), px(3. * arrow)));
    if let Ok(path) = path.build() {
        window.paint_path(path, kind.color(p));
    }
}

fn graph_legend(p: Palette) -> Div {
    row()
        .h(px(22.))
        .gap(px(12.))
        .pl(px(10.))
        .flex_shrink_0()
        .child(panel_subtle("─ 派工", p))
        .children(
            [
                (GraphLink::Dependency, "╌"),
                (GraphLink::Inspect, "⋯"),
                (GraphLink::Interrupt, "→"),
            ]
            .into_iter()
            .map(|(kind, line)| {
                panel_text(format!("{line} {}", kind.label()), 11.5, kind.color(p))
            }),
        )
}

impl Workbench {
    fn bot_graph_view(
        &self,
        room: &BotConversation,
        scope: &GraphScope<'_>,
        size: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        if scope.visible.is_empty() {
            return col()
                .h(size.height)
                .flex_shrink_0()
                .justify_center()
                .items_center()
                .child(panel_subtle("此会话暂无调用关系。", p));
        }
        let scroll = &self.bot_ui.panel.graph_scroll;
        let available = (f32::from(size.height) - 22.).max(1.);
        let multi = scope.visible.len() > 1;
        let slot = if multi {
            (available / scope.visible.len() as f32).max(192.)
        } else {
            available
        };
        let body = size.height - px(22.);
        let list = col()
            .id("bot-graph-turns")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .children(scope.visible.iter().map(|&(index, turn)| {
                let id = turn.id.clone();
                let tasks = room
                    .tasks
                    .iter()
                    .filter(|task| task.turn_id == turn.id)
                    .map(|t| t.as_ref())
                    .collect::<Vec<_>>();
                let done = tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Succeeded)
                    .count();
                let cancelled = tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Cancelled)
                    .count();
                let summary = if tasks.is_empty() || turn.revision_pending() {
                    turn.detail.clone()
                } else {
                    let mut summary = format!("已完成 {done}/{}", tasks.len());
                    if cancelled > 0 {
                        summary.push_str(&format!(" · 取消 {cancelled}"));
                    }
                    summary
                };
                let title = format!("第 {} 轮", index + 1);
                let header = row()
                    .h(px(GRAPH_HEADER))
                    .pl(px(9.))
                    .gap(px(6.))
                    .flex_1()
                    .child(
                        panel_text(title, 11.5, if multi { p.accent } else { p.ink })
                            .font_weight(FontWeight::SEMIBOLD)
                            .flex_shrink_0(),
                    )
                    .child(panel_subtle(summary, p).min_w_0().truncate())
                    .when(multi, |line| {
                        line.child(
                            panel_subtle(
                                preview(&crate::bot::attachments::message_label(&turn.prompt), 90),
                                p,
                            )
                            .min_w_0()
                            .flex_1()
                            .truncate(),
                        )
                    });
                let canvas_size = gpui_kit::size(size.width - px(8.), px(slot - GRAPH_HEADER - 8.));
                let header = header.id("graph-heading").when(multi, |header| {
                    header
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .tooltip(bot_text_tooltip("单独查看这一轮"))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.select_graph_turn(Some(id.clone()), cx)
                        }))
                });
                let (graph, controls) = self.bot_call_graph(room, turn, &tasks, canvas_size, p, cx);
                // Scroll the nodes independently so the turn and zoom controls stay in reach.
                let camera = self.bot_ui.panel.graph_camera(&turn.id);
                let graph = col()
                    .relative()
                    .h(canvas_size.height + px(8.))
                    .flex_shrink_0()
                    .child(
                        col()
                            .id("graph-lanes")
                            .min_h_0()
                            .flex_1()
                            .overflow_y_scroll()
                            .track_scroll(&camera.scroll)
                            .child(graph),
                    )
                    .child(Scrollbar::vertical(&camera.scroll).mode(ScrollbarMode::Hover));
                col()
                    .id(format!("bot-graph-{}", turn.id))
                    .flex_shrink_0()
                    .child(
                        row()
                            .pr(px(9.))
                            .flex_shrink_0()
                            .child(header)
                            .child(controls),
                    )
                    .child(graph)
            }));
        col()
            .h(size.height)
            .flex_shrink_0()
            .child(graph_legend(p))
            .child(
                col()
                    .relative()
                    .min_h_0()
                    .h(body)
                    .child(list)
                    .child(Scrollbar::vertical(scroll).mode(ScrollbarMode::Scrolling)),
            )
    }

    fn bot_call_graph(
        &self,
        room: &BotConversation,
        turn: &MainTurn,
        tasks: &[&BoardTask],
        size: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> (Div, Div) {
        let wide = size.width >= px(470.);
        let camera = self.bot_ui.panel.graph_camera(&turn.id);
        let graph = CallGraph::new(tasks, &camera.folded.borrow(), wide);
        let (scale, height) = camera.layout(&graph, size);
        let offset = point(
            ((size.width - px(graph.width * scale)) / 2.).max(px(4.)),
            (height - px(graph.height * scale)) / 2.,
        ) + camera.pan.get();
        let edges = graph
            .nodes
            .iter()
            .filter_map(|node| {
                let parent = &graph.nodes[node.parent?];
                Some((
                    parent.anchor(true) * scale,
                    node.anchor(false) * scale,
                    graph_colour(node.task.map(|task| task.status), p),
                ))
            })
            .collect::<Vec<_>>();
        let nodes: HashMap<_, _> = graph
            .nodes
            .iter()
            .filter_map(|n| Some((n.task?.id.as_str(), n)))
            .collect();
        let links = graph_links(tasks);
        let connections = links
            .iter()
            .filter_map(|&(source, target, kind)| {
                let from = nodes.get(source)?;
                let to = nodes.get(target)?;
                Some((from.anchor(true) * scale, to.anchor(true) * scale, kind))
            })
            .collect::<Vec<_>>();
        let wheel = camera.clone();
        let keys = camera.clone();
        let down = camera.clone();
        let moved = camera.clone();
        let up = camera.clone();
        let zoom_out = camera.clone();
        let zoom_in = camera.clone();
        let fit_camera = camera.clone();
        let drag_surface = div()
            .id("bot-call-graph-canvas")
            .absolute()
            .inset_0()
            .overflow_hidden()
            .rounded(px(6.))
            .cursor_grab()
            .tab_index(0)
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "0" {
                    keys.toggle_fit();
                    window.prevent_default();
                    cx.stop_propagation();
                    window.refresh();
                }
            })
            .on_scroll(move |event: &ScrollEvent, window, cx| {
                if event.modifiers.control {
                    let delta = match event.delta {
                        ScrollDelta::Lines(point) => point.y,
                        ScrollDelta::Pixels(point) => f32::from(point.y),
                    };
                    if delta != 0. {
                        wheel.zoom_by(wheel.zoom.get().unwrap_or(scale), delta.signum() * 0.1);
                        window.prevent_default();
                        cx.stop_propagation();
                        window.refresh();
                    }
                }
            })
            .on_mouse_down(MouseButton::Left, move |event, _, _| {
                down.drag.set(Some((event.position, down.pan.get())));
            })
            .on_mouse_move(move |event: &MouseMoveEvent, window, _| {
                if event.pressed_button == Some(MouseButton::Left) {
                    if let Some((start, pan)) = moved.drag.get() {
                        moved.pan.set(pan + event.position - start);
                        window.refresh();
                    }
                } else {
                    moved.drag.set(None);
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, _| up.drag.set(None))
            .child(
                div()
                    .absolute()
                    .left(offset.x)
                    .top(offset.y)
                    .w(px(graph.width * scale))
                    .h(px(graph.height * scale))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                for &(from, to, color) in &edges {
                                    graph_curve(
                                        window,
                                        bounds.origin + from,
                                        bounds.origin + to,
                                        color,
                                    );
                                }
                                for &(from, to, kind) in &connections {
                                    graph_link(
                                        window,
                                        bounds.origin + from,
                                        bounds.origin + to,
                                        kind,
                                        scale,
                                        p,
                                    );
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .children(graph.nodes.iter().enumerate().map(|(index, node)| {
                        let origin = node.origin * scale;
                        let item = row()
                            .id(format!("bot-graph-node-{index}"))
                            .absolute()
                            .left(origin.x)
                            .top(origin.y)
                            .w(px(node.width * scale))
                            .h(px(GRAPH_NODE_HEIGHT * scale))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                        let Some(task) = node.task else {
                            let room = room.id.clone();
                            let turn = turn.id.clone();
                            return item
                                .justify_center()
                                .cursor_pointer()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(if index == 0 { "你" } else { "主助手" })
                                        .build(window, cx)
                                })
                                .child(if index == 0 {
                                    panel_user_avatar(24. * scale, p)
                                } else {
                                    self.coordinator_avatar(24. * scale, p)
                                })
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.open_bot_turn_inspector(&room, &turn, window, cx);
                                }));
                        };
                        let room_id = room.id.clone();
                        let task_id = task.id.clone();
                        let worker = task.bot_id.clone();
                        let has_children = tasks
                            .iter()
                            .any(|other| other.parent_task_id() == Some(task.id.as_str()));
                        let folded = camera.folded.borrow().contains(&task.id);
                        let descending = if folded {
                            graph_descendant_count(task, tasks)
                        } else {
                            0
                        };
                        let selected = self
                            .bot_ui
                            .panel
                            .selected
                            .as_ref()
                            .is_some_and(|selection| selection.task.as_ref() == Some(&task.id));
                        let click = camera.clone();
                        let (action, progress) =
                            graph_task_activity(room, task, self.settings.bot_stream_replies);
                        let mut label = format!(
                            "#{} {} · {} · {}\n{}",
                            task.seq,
                            task_title(task),
                            task.bot_name,
                            task.status.label(),
                            preview(&action, 480)
                        );
                        if let Some(report) = &progress {
                            label.push_str(&format!("\n{}", preview(report, 360)));
                        }
                        for &(source, target, kind) in &links {
                            if kind == GraphLink::Dependency
                                || (source != task.id && target != task.id)
                            {
                                continue;
                            }
                            if let (Some(from), Some(to)) = (room.task(source), room.task(target)) {
                                label.push_str(&format!(
                                    "\n#{} → #{} · {}请求",
                                    from.seq,
                                    to.seq,
                                    kind.label()
                                ));
                            }
                        }
                        let heading = if wide {
                            format!("{} · {}", task.bot_name, task_title(task))
                        } else {
                            task.bot_name.clone()
                        };
                        let action_color = match task.status {
                            TaskStatus::Running => p.accent,
                            TaskStatus::Failed => p.danger,
                            TaskStatus::WaitingUser | TaskStatus::Interrupted => p.warn,
                            _ => p.muted,
                        };
                        let caption = |text: String, color| {
                            panel_text(
                                text.lines()
                                    .find(|s| !s.trim().is_empty())
                                    .unwrap_or_default()
                                    .to_owned(),
                                11. * scale,
                                color,
                            )
                            .line_height(px(15. * scale))
                            .w_full()
                            .truncate()
                        };
                        let border = match task.status {
                            TaskStatus::Running => p.accent.opacity(0.45),
                            TaskStatus::WaitingUser => p.warn,
                            _ => p.line_strong,
                        };
                        let fill = if task.status == TaskStatus::WaitingUser {
                            panel_caution_fill(p)
                        } else {
                            p.raised
                        };
                        item.rounded(px(6. * scale))
                            .border_1()
                            .border_color(if selected { p.accent } else { border })
                            .bg(fill)
                            .hover(|style| style.border_color(p.accent))
                            .cursor_pointer()
                            .px(px(6. * scale))
                            .child(
                                col()
                                    .flex_1()
                                    .justify_center()
                                    .child(
                                        row()
                                            .w_full()
                                            .h(px(20. * scale))
                                            .gap(px(4. * scale))
                                            .child(self.panel_task_avatar(task, 17. * scale, p))
                                            .child(
                                                panel_mono(
                                                    format!("#{}", task.seq),
                                                    11. * scale,
                                                    p.ink,
                                                )
                                                .flex_shrink_0(),
                                            )
                                            .child(
                                                panel_text(heading, 11. * scale, p.ink)
                                                    .min_w_0()
                                                    .truncate()
                                                    .flex_1(),
                                            )
                                            .child(status_glyph(task.status, 12. * scale, p)),
                                    )
                                    .child(caption(action, action_color))
                                    .children(progress.map(|text| caption(text, p.muted))),
                            )
                            .when(descending > 0, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .right(px(0.))
                                        .bottom(px(-8.))
                                        .px(px(3.))
                                        .rounded(px(5.))
                                        .bg(p.raised)
                                        .text_color(p.accent)
                                        .text_size(ui_text(8.))
                                        .child(format!("+{descending}")),
                                )
                            })
                            .tooltip(bot_text_tooltip(label))
                            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                                let generation = click.click.get().wrapping_add(1);
                                click.click.set(generation);
                                if has_children && event.click_count() >= 2 {
                                    let mut folded = click.folded.borrow_mut();
                                    if !folded.remove(&task_id) {
                                        folded.insert(task_id.clone());
                                    }
                                    cx.notify();
                                } else if has_children {
                                    let timer = cx
                                        .background_executor()
                                        .timer(std::time::Duration::from_millis(500));
                                    let (click, room, bot, task) = (
                                        click.clone(),
                                        room_id.clone(),
                                        worker.clone(),
                                        task_id.clone(),
                                    );
                                    cx.spawn(async move |view, cx| {
                                        timer.await;
                                        if click.click.get() == generation {
                                            let _ = view.update(cx, |view, cx| {
                                                if view.bot_ui.active.as_deref()
                                                    == Some(room.as_str())
                                                {
                                                    view.select_bot_inspector(
                                                        &bot,
                                                        Some(&room),
                                                        Some(&task),
                                                        cx,
                                                    );
                                                }
                                            });
                                        }
                                    })
                                    .detach();
                                } else {
                                    view.select_bot_inspector(
                                        &worker,
                                        Some(&room_id),
                                        Some(&task_id),
                                        cx,
                                    );
                                }
                            }))
                    })),
            );
        let body = div()
            .relative()
            .h(height)
            .flex_shrink_0()
            .mx(px(8.))
            .mb(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(p.line)
            .bg(p.base)
            .child(drag_surface);
        let (fit_icon, fit_label) = if camera.fit_all.get() {
            (IconName::RotateCcw, "恢复默认缩放 (0)")
        } else {
            (IconName::Scan, "适应区域 (0)")
        };
        let controls = row()
            .gap(px(1.))
            .flex_shrink_0()
            .child(
                panel_icon(
                    "bot-graph-smaller",
                    IconName::ZoomOut,
                    "缩小 (Ctrl+滚轮)",
                    14.,
                    22.,
                    p,
                )
                .on_click(move |_, window, _| {
                    zoom_out.zoom_by(scale, -0.1);
                    window.refresh();
                }),
            )
            .child(
                panel_icon(
                    "bot-graph-larger",
                    IconName::ZoomIn,
                    "放大 (Ctrl+滚轮)",
                    14.,
                    22.,
                    p,
                )
                .on_click(move |_, window, _| {
                    zoom_in.zoom_by(scale, 0.1);
                    window.refresh();
                }),
            )
            .child(
                panel_icon("bot-graph-fit", fit_icon, fit_label, 14., 22., p).on_click(
                    move |_, window, _| {
                        fit_camera.toggle_fit();
                        window.refresh();
                    },
                ),
            );
        (body, controls)
    }
}

fn graph_descendant_count(task: &BoardTask, tasks: &[&BoardTask]) -> usize {
    let mut seen = HashSet::from([task.id.as_str()]);
    let mut queue = vec![task.id.as_str()];
    while let Some(id) = queue.pop() {
        for child in tasks
            .iter()
            .filter(|task| task.parent_task_id() == Some(id))
        {
            if seen.insert(child.id.as_str()) {
                queue.push(child.id.as_str());
            }
        }
    }
    seen.len() - 1
}

#[cfg(test)]
mod call_graph_tests {
    use super::{
        BotConversation, CallGraph, GraphCamera, GraphHeight, GraphLink, GraphScope, TaskStatus,
        graph_links, graph_task_activity, px, size,
    };
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn panel_height_grows_with_the_graph_and_keeps_the_task_list_accessible() {
        let large = GraphHeight::new(830., 1, 17);
        assert_eq!(large.resolve(None), 415.);
        assert!(GraphHeight::new(830., 1, 2).auto < large.auto);
        assert!(GraphHeight::new(830., 2, 0).auto >= 360.);
        assert_eq!(large.dragged(535.), Some(535.));
        assert_eq!(large.dragged(410.), None);
        assert_eq!(large.resolve(Some(80.)), 120.);
        assert_eq!(large.resolve(Some(900.)), large.max);
        let short = GraphHeight::new(560., 1, 17);
        assert!(short.resolve(Some(535.)) <= 560. - 210.);
        assert_eq!(large.resolve(Some(535.)), 535.);
        assert_eq!(GraphHeight::new(300., 1, 17).resolve(None), 120.);
    }

    #[test]
    fn tall_graph_scrolls_at_readable_scale_and_can_leave_overview() {
        let tasks: Vec<_> = (1..=17)
            .map(|i| {
                json!({
                    "id": i.to_string(), "turn_id":"turn", "request":"work", "status":"running",
                    "bot_id":"a", "bot_name":"A", "caller":{"kind":"coordinator"}, "created_at":i
                })
            })
            .collect();
        let room: BotConversation = serde_json::from_value(json!({
            "id":"room", "title":"work", "tasks":tasks
        }))
        .unwrap();
        let tasks = room.tasks.iter().map(Arc::as_ref).collect::<Vec<_>>();
        let graph = CallGraph::new(&tasks, &Default::default(), true);
        let camera = GraphCamera::default();
        let viewport = size(px(470.), px(360.));
        let (normal, height) = camera.layout(&graph, viewport);
        assert_eq!(normal, 1.);
        assert!(height > viewport.height);
        camera.toggle_fit();
        let (fit, height) = camera.layout(&graph, viewport);
        assert!(fit < normal);
        assert_eq!(height, viewport.height);
        assert!(camera.layout(&graph, size(px(470.), px(500.))).0 > fit);
        camera.toggle_fit();
        assert_eq!(camera.layout(&graph, viewport).0, normal);
        camera.zoom_by(normal, 0.2);
        assert!(camera.layout(&graph, viewport).1 > px(graph.height));
    }

    fn room() -> BotConversation {
        serde_json::from_value(json!({
            "id":"test","title":"test",
            "turns":[
                {"id":"old","prompt":"past","started_at":0,"status":"succeeded"},
                {"id":"first","prompt":"work","started_at":1,"status":"running"},
                {"id":"second","prompt":"ask","started_at":2,"status":"interrupted"},
                {"id":"planning","prompt":"new","started_at":3,"status":"running"}
            ],
            "tasks":[
                {"id":"past","turn_id":"old","request":"done","status":"succeeded","created_at":0,
                 "bot_id":"a","bot_name":"A","caller":{"kind":"user"}},
                {"id":"sender","turn_id":"first","request":"check","status":"running","created_at":1,
                 "bot_id":"a","bot_name":"A","caller":{"kind":"user"},"run_id":"run","progress":"已完成 2/5"},
                {"id":"target","turn_id":"first","request":"check","status":"queued","created_at":2,
                 "bot_id":"b","bot_name":"B","caller":{"kind":"coordinator"},"depends_on":["sender"],"interrupted_by":["sender"]},
                {"id":"refresh","turn_id":"first","request":"read","status":"queued","created_at":2,
                 "bot_id":"a","bot_name":"A","board_refresh":true,"inspect_target":"target",
                 "caller":{"kind":"assistant","task_id":"sender","run_id":"run","bot_id":"a","bot_name":"A"}},
                {"id":"waiting","turn_id":"second","request":"which","status":"waiting_user","created_at":3,
                 "bot_id":"c","bot_name":"C","caller":{"kind":"user"}}
            ],
            "runs":[{"id":"run","bot_id":"a","bot_name":"A","task_id":"sender","turn_id":"first",
                "prompt":"check","started_at":2,"status":"running","output":"partial reply",
                "activity":[{"at":1,"kind":"command","text":"old"},
                  {"at":2,"kind":"command","text":"$ cargo test","running":true},
                  {"at":3,"kind":"report","text":"已完成 2/5"}]}]
        })).unwrap()
    }

    #[test]
    fn overview_follows_concurrent_planning_and_waiting_turns_and_pins_by_id() {
        let mut room = room();
        let visible = |room: &BotConversation, focus| {
            GraphScope::new(room, focus)
                .visible
                .iter()
                .map(|(_, t)| t.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(visible(&room, None), ["planning", "second", "first"]);
        assert_eq!(visible(&room, Some("old")), ["old"]);
        assert_eq!(visible(&room, Some("first")), ["first"]);
        let mut new = (*room.turns[3]).clone();
        new.id = "another".into();
        room.turns.push(Arc::new(new));
        let pinned = GraphScope::new(&room, Some("first"));
        assert_eq!(pinned.visible[0].1.id, "first");
        assert!(pinned.contains(room.task("sender").unwrap()));
        assert!(!pinned.contains(room.task("waiting").unwrap()));
        assert_eq!(
            visible(&room, Some("missing")),
            ["another", "planning", "second", "first"]
        );
        for t in &mut room.turns {
            Arc::make_mut(t).status = crate::bot::BotRunStatus::Succeeded;
        }
        for t in &mut room.tasks {
            Arc::make_mut(t).status = TaskStatus::Succeeded;
        }
        assert_eq!(visible(&room, None), ["second"]);
        Arc::make_mut(&mut room.turns[1]).status = crate::bot::BotRunStatus::Running;
        let auto = GraphScope::new(&room, None);
        assert_eq!(auto.turns[auto.current_page()].1.id, "first");
    }

    #[test]
    fn peer_edges_preserve_direction_and_coexist_with_dispatch_and_dependency() {
        let room = room();
        let tasks = room
            .tasks
            .iter()
            .filter(|t| t.turn_id == "first")
            .map(Arc::as_ref)
            .collect::<Vec<_>>();
        let links = graph_links(&tasks);
        for kind in [
            GraphLink::Dependency,
            GraphLink::Inspect,
            GraphLink::Interrupt,
        ] {
            assert!(links.contains(&("sender", "target", kind)));
        }
        assert_eq!(links.len(), 3);
        let graph = CallGraph::new(&tasks, &Default::default(), false);
        assert!(
            graph.width * 0.78 + 10. <= 333.,
            "two compact columns and arrows must fit the default sidebar"
        );
        let refresh = graph
            .nodes
            .iter()
            .find(|n| n.task.is_some_and(|t| t.id == "refresh"))
            .unwrap();
        assert_eq!(
            graph.nodes[refresh.parent.unwrap()].task.unwrap().id,
            "sender"
        );
        let folded = CallGraph::new(&tasks, &["sender".to_owned()].into(), true);
        assert!(
            !folded
                .nodes
                .iter()
                .any(|n| n.task.is_some_and(|t| t.id == "refresh"))
        );
    }

    #[test]
    fn same_task_inspections_link_the_original_task_without_a_refresh_node() {
        let mut state = serde_json::to_value(room()).unwrap();
        let tasks = state["tasks"].as_array_mut().unwrap();
        tasks.retain(|task| task["id"] != "refresh");
        let inspecting = tasks
            .iter_mut()
            .find(|task| task["id"] == "sender")
            .unwrap();
        inspecting["inspection_history"] = json!(["target"]);
        inspecting["board_read"] = json!({"run_id":"run","target":"second-peer","queued":true});
        tasks.push(json!({
            "id":"second-peer", "turn_id":"first", "request":"check", "status":"succeeded",
            "created_at":3, "bot_id":"b", "bot_name":"B", "caller":{"kind":"coordinator"}
        }));
        let room: BotConversation = serde_json::from_value(state).unwrap();
        let tasks = room
            .tasks
            .iter()
            .filter(|task| task.turn_id == "first")
            .map(Arc::as_ref)
            .collect::<Vec<_>>();
        let checked = graph_links(&tasks)
            .into_iter()
            .filter(|&(_, _, kind)| kind == GraphLink::Inspect)
            .collect::<Vec<_>>();

        assert_eq!(
            checked,
            [
                ("sender", "target", GraphLink::Inspect),
                ("sender", "second-peer", GraphLink::Inspect)
            ]
        );
        let graph = CallGraph::new(&tasks, &Default::default(), false);
        assert_eq!(
            graph
                .nodes
                .iter()
                .filter(|node| node.task.is_some())
                .count(),
            3
        );
        assert_eq!(
            graph_task_activity(&room, room.task("sender").unwrap(), true).0,
            "等待补查"
        );
    }

    #[test]
    fn live_node_shows_current_activity_and_report_and_respects_streaming() {
        let mut room = room();
        let activity = |r: &BotConversation, streaming| {
            graph_task_activity(r, r.task("sender").unwrap(), streaming)
        };
        assert_eq!(
            activity(&room, false),
            ("cargo test".into(), Some("已完成 2/5".into()))
        );
        Arc::make_mut(&mut room.runs[0]).activity.truncate(1);
        assert_eq!(activity(&room, true).0, "partial reply");
        assert_eq!(activity(&room, false).0, "已完成 2/5");
        Arc::make_mut(&mut room.tasks[1]).withdrawn = Some("stop".into());
        assert!(activity(&room, true).0.contains("等待回执"));
        Arc::make_mut(&mut room.tasks[1]).status = TaskStatus::Cancelled;
        assert_eq!(activity(&room, true).0, "已取消");
    }
}
