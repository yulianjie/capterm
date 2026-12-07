const GRAPH_NODE_HEIGHT: f32 = 26.;

struct GraphCamera {
    zoom: Cell<Option<f32>>,
    pan: Cell<Point<Pixels>>,
    drag: Cell<Option<(Point<Pixels>, Point<Pixels>)>>,
    folded: RefCell<HashSet<String>>,
    click: Cell<u64>,
}

impl Default for GraphCamera {
    fn default() -> Self {
        Self {
            zoom: Cell::new(None),
            pan: Cell::new(point(px(0.), px(0.))),
            drag: Cell::new(None),
            folded: RefCell::new(HashSet::new()),
            click: Cell::new(0),
        }
    }
}

impl GraphCamera {
    fn reset(&self) {
        self.zoom.set(None);
        self.pan.set(point(px(0.), px(0.)));
    }

    fn zoom_by(&self, scale: f32, amount: f32) {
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
        let width = if wide { 184. } else { 70. };
        let pad = if wide { 10. } else { 8. };
        let row = if wide { 34. } else { 32. };
        let coordinator_x = pad + 26. + if wide { 30. } else { 20. };
        let roots_x = coordinator_x + 26. + if wide { 40. } else { 24. };
        let column = width + if wide { 44. } else { 30. };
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
            width: roots_x + width * 2. + column - width + pad,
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
            let y = pad + lane as f32 * row;
            graph.width = graph.width.max(x + width + pad);
            graph.height = graph.height.max(y + GRAPH_NODE_HEIGHT + pad);
            graph.nodes.push(GraphNode {
                task: Some(task),
                parent: Some(parent),
                origin: point(px(x), px(y)),
                width,
            });
            if !folded.contains(&task.id) {
                if let Some(children) = children.get(task.id.as_str()) {
                    stack.extend(
                        children
                            .iter()
                            .rev()
                            .map(|child| (*child, index, depth + 1, lane)),
                    );
                }
            }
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

fn graph_dependency(window: &mut Window, from: Point<Pixels>, to: Point<Pixels>, p: Palette) {
    let bend = px(9.) + (to.y - from.y).abs() * 0.14;
    let right = point(bend, px(0.));
    let (a, b) = (from + right, to + right);
    let at = |t: f32| {
        let s = 1. - t;
        from * (s * s * s) + a * (3. * s * s * t) + b * (3. * s * t * t) + to * (t * t * t)
    };
    let dashes = ((f32::from((to.y - from.y).abs()) + f32::from((to.x - from.x).abs())) / 6.)
        .round()
        .clamp(3., 120.) as usize;
    let mut path = PathBuilder::stroke(px(1.));
    for index in 0..dashes {
        let fraction = index as f32 / dashes as f32;
        let end = fraction + 0.55 / dashes as f32;
        path.move_to(at(fraction));
        path.line_to(at(end));
    }
    path.move_to(to + point(px(4.), px(-2.)));
    path.line_to(to);
    path.line_to(to + point(px(4.), px(2.)));
    if let Ok(path) = path.build() {
        window.paint_path(path, p.dim);
    }
}

impl Workbench {
    fn bot_call_graph(
        &self,
        room: &BotConversation,
        turn: Option<&MainTurn>,
        size: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let Some(turn) = turn else {
            return col()
                .h(size.height)
                .mx(px(8.))
                .mb(px(8.))
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_1()
                .border_color(p.line)
                .bg(p.base)
                .child(panel_subtle("此会话暂无调用关系。", p));
        };
        let wide = size.width >= px(470.);
        let camera = self.bot_ui.panel.graph_camera(&room.id);
        let tasks = room
            .tasks
            .iter()
            .filter(|task| task.turn_id == turn.id)
            .map(|task| task.as_ref())
            .collect::<Vec<_>>();
        let graph = CallGraph::new(&tasks, &camera.folded.borrow(), wide);
        let fit = 1.0_f32
            .min((f32::from(size.width) - 10.).max(1.) / graph.width)
            .min((f32::from(size.height) - 10.).max(1.) / graph.height);
        let scale = camera.zoom.get().unwrap_or(fit);
        let offset = point(
            (size.width - px(graph.width * scale)) / 2.,
            (size.height - px(graph.height * scale)) / 2.,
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
        let dependencies = graph
            .nodes
            .iter()
            .filter_map(|node| node.task.map(|task| (node, task)))
            .flat_map(|(node, task)| {
                task.depends_on.iter().filter_map(|id| {
                    let source = graph
                        .nodes
                        .iter()
                        .find(|other| other.task.is_some_and(|task| &task.id == id))?;
                    let from = source.anchor(true) + point(px(1.), px(5.));
                    let to = node.anchor(true) + point(px(1.), px(-5.));
                    Some((from * scale, to * scale))
                })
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
                    keys.reset();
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
                        wheel.zoom_by(wheel.zoom.get().unwrap_or(fit), delta.signum() * 0.1);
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
                                for &(from, to) in &dependencies {
                                    graph_dependency(
                                        window,
                                        bounds.origin + from,
                                        bounds.origin + to,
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
                                    super::navigation::coordinator_avatar(24. * scale, p)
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
                            graph_descendant_count(task, &tasks)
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
                        let label = format!(
                            "#{} {} · {} · {}",
                            task.seq,
                            task_title(task),
                            task.bot_name,
                            task.status.label()
                        );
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
                            .pl(px(4. * scale))
                            .pr(px(5. * scale))
                            .gap(px(4. * scale))
                            .text_size(ui_text(11. * scale))
                            .text_color(p.muted)
                            .child(self.panel_task_avatar(task, 18. * scale, p))
                            .child(
                                panel_mono(format!("#{}", task.seq), 11. * scale, p.muted)
                                    .flex_shrink_0(),
                            )
                            .when(wide, |el| {
                                el.child(
                                    div().min_w_0().truncate().flex_1().child(task_title(task)),
                                )
                            })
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
                            .child(
                                div()
                                    .ml_auto()
                                    .child(status_glyph(task.status, 12. * scale, p)),
                            )
                            .tooltip(move |window, cx| {
                                Tooltip::new(label.clone()).build(window, cx)
                            })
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
        div()
            .relative()
            .h(size.height)
            .flex_shrink_0()
            .mx(px(8.))
            .mb(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(p.line)
            .bg(p.base)
            .child(drag_surface)
            .child(
                row()
                    .absolute()
                    .right(px(6.))
                    .bottom(px(6.))
                    .gap(px(1.))
                    .p(px(2.))
                    .bg(p.raised)
                    .rounded(px(6.))
                    .shadow_sm()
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
                        panel_icon("bot-graph-fit", IconName::Scan, "适应区域 (0)", 14., 22., p)
                            .on_click(move |_, window, _| {
                                fit_camera.reset();
                                window.refresh();
                            }),
                    ),
            )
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
