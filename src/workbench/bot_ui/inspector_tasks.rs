const TASK_GROUPS: [&str; 5] = ["等待你", "运行中", "待执行", "已完成", "失败与中断"];
const TASK_HEADER_HEIGHT: Pixels = px(30.);
const TASK_ROW_HEIGHT: Pixels = px(51.);
const GRAPH_GRIP_HEIGHT: f32 = 14.;
const GRAPH_MIN_HEIGHT: f32 = 120.;

#[derive(Clone, Copy)]
struct GraphHeight {
    auto: f32,
    max: f32,
}

impl GraphHeight {
    fn new(panel: f32, turns: usize, tasks: usize) -> Self {
        // Leave space for the tabs, filters, graph title, and at least one task row.
        let reserved = 48.
            + 36.
            + 30.
            + GRAPH_GRIP_HEIGHT
            + f32::from(TASK_HEADER_HEIGHT + TASK_ROW_HEIGHT)
            + 3.;
        let max = (panel - reserved)
            .min(panel * 0.8)
            .floor()
            .max(GRAPH_MIN_HEIGHT);
        let half = (panel * 0.5).round();
        let auto = match turns {
            0 => GRAPH_MIN_HEIGHT,
            1 => (80. + tasks as f32 * GRAPH_ROW_HEIGHT).clamp(224., half.max(224.)),
            _ => half.max(360.),
        };
        Self {
            auto: auto.min(max),
            max,
        }
    }

    fn resolve(self, preferred: Option<f32>) -> f32 {
        preferred
            .unwrap_or(self.auto)
            .clamp(GRAPH_MIN_HEIGHT, self.max)
    }

    fn dragged(self, height: f32) -> Option<f32> {
        ((height - self.auto).abs() > 8.).then(|| self.resolve(Some(height)))
    }
}

fn task_group(status: TaskStatus) -> usize {
    match status {
        TaskStatus::WaitingUser => 0,
        TaskStatus::Running => 1,
        TaskStatus::Queued => 2,
        TaskStatus::Succeeded => 3,
        TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Interrupted => 4,
    }
}

fn task_title(task: &BoardTask) -> String {
    if task.title.is_empty() {
        preview(&task.request, 100)
    } else {
        task.title.clone()
    }
}

fn task_elapsed(room: &BotConversation, task: &BoardTask) -> String {
    if task.status == TaskStatus::Queued {
        return String::new();
    }
    let record = HistoryRecord {
        room,
        kind: HistoryKind::Task(task),
    };
    task_seconds(task,record.run()).map(panel_duration).unwrap_or_default()
}

fn panel_duration(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

impl Workbench {
    fn bot_panel_tasks(
        &self,
        room: &BotConversation,
        viewport: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let state = &self.bot_ui.panel;
        let graph_open = !self
            .settings
            .bot_layout
            .collapsed_groups
            .get("graph")
            .copied()
            .unwrap_or(viewport.height < px(560.));
        let scope = GraphScope::new(room, state.graph_turn.as_deref());
        let visible = room
            .tasks
            .iter()
            .map(|task| task.as_ref())
            .filter(|task| {
                (state.all_turns || scope.contains(task))
                    && (state.status_filter == 0
                        || task_group(task.status) + 1 == state.status_filter)
                    && state
                        .owner_filter
                        .as_ref()
                        .is_none_or(|owner| *owner == task.bot_id)
            })
            .collect::<Vec<_>>();
        col()
            .flex_1()
            .min_h_0()
            .child(self.bot_task_toolbar(room, scope.visible.len() > 1, p, cx))
            .child(
                row()
                    .h(px(30.))
                    .flex_shrink_0()
                    .pl(px(8.))
                    .pr(px(6.))
                    .gap(px(4.))
                    .child(
                        row()
                            .id("bot-panel-graph-toggle")
                            .h_full()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.))
                            .cursor_pointer()
                            .child(icon(
                                if graph_open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                12.,
                                p.dim,
                            ))
                            .child(
                                panel_text("调用图", 12., p.muted)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .flex_shrink_0(),
                            )
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.settings
                                    .bot_layout
                                    .collapsed_groups
                                    .insert("graph".into(), graph_open);
                                view.schedule_bot_layout_save(cx);
                            })),
                    )
                    .child(self.bot_graph_pager(&scope, p, cx))
                    .when(!state.zoomed, |el| {
                        el.child(
                            panel_icon(
                                "bot-graph-expand",
                                IconName::Expand,
                                "在协作流中展开",
                                14.,
                                22.,
                                p,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.bot_ui.panel.graph_expanded = true;
                                cx.notify();
                            })),
                        )
                    }),
            )
            .when(graph_open && !state.graph_expanded, |el| {
                let tasks = match scope.visible.as_slice() {
                    [(_, turn)] => room
                        .tasks
                        .iter()
                        .filter(|task| task.turn_id == turn.id)
                        .count(),
                    _ => 0,
                };
                let limits =
                    GraphHeight::new(f32::from(viewport.height), scope.visible.len(), tasks);
                let graph_height = limits.resolve(match state.graph_resize {
                    Some(drag) => limits.dragged(drag.height),
                    None => self.settings.bot_layout.graph_height,
                });
                el.child(self.bot_graph_view(
                    room,
                    &scope,
                    size((viewport.width - px(19.)).max(px(1.)), px(graph_height)),
                    p,
                    cx,
                ))
                .child(self.bot_graph_resize(limits, graph_height, p, cx))
            })
            .child(self.bot_task_list(room, &visible, false, p, cx))
    }

    fn bot_graph_resize(
        &self,
        limits: GraphHeight,
        graph_height: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let finish =
            move |view: &mut Self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
                if event.button != MouseButton::Left {
                    return;
                }
                if let Some(drag) = view.bot_ui.panel.graph_resize.take()
                    && cx.has_active_drag()
                {
                    let height = f32::from(event.position.y - drag.origin);
                    if height < 96. {
                        view.settings
                            .bot_layout
                            .collapsed_groups
                            .insert("graph".into(), true);
                    } else {
                        view.settings.bot_layout.graph_height = limits.dragged(height);
                    }
                    view.schedule_bot_layout_save(cx);
                }
            };
        // This splitter must occupy its own row between the two scroll areas.
        row()
            .id("bot-graph-resize")
            .group("graph-splitter")
            .w_full()
            .h(px(GRAPH_GRIP_HEIGHT))
            .px(px(8.))
            .gap(px(6.))
            .flex_shrink_0()
            .occlude()
            .cursor_row_resize()
            .tab_index(0)
            .role(Role::Splitter)
            .aria_orientation(Orientation::Horizontal)
            .aria_label("调整调用图高度")
            .aria_value(format!("{graph_height:.0} px"))
            .tooltip(move |w, c| {
                Tooltip::new(format!(
                    "上下拖动调整调用图高度 · {graph_height:.0} px · 双击恢复自动高度"
                ))
                .build(w, c)
            })
            .child(div().flex_1().h(px(1.)).bg(p.line))
            .child(
                div()
                    .w(px(42.))
                    .h(px(4.))
                    .rounded_full()
                    .bg(if self.bot_ui.panel.graph_resize.is_some() {
                        p.accent
                    } else {
                        p.dim
                    })
                    .group_hover("graph-splitter", |s| s.bg(p.accent)),
            )
            .child(div().flex_1().h(px(1.)).bg(p.line))
            .on_click(cx.listener(|view, e: &ClickEvent, _, cx| {
                if e.click_count() == 2 {
                    view.settings.bot_layout.graph_height = None;
                    view.schedule_bot_layout_save(cx);
                }
            }))
            .on_key_down(cx.listener(move |view, e: &KeyDownEvent, w, cx| {
                let step = if e.keystroke.modifiers.shift { 32. } else { 8. };
                let height = match e.keystroke.key.as_str() {
                    "up" => graph_height - step,
                    "down" => graph_height + step,
                    "home" => GRAPH_MIN_HEIGHT,
                    "end" => limits.max,
                    "enter" => {
                        view.settings
                            .bot_layout
                            .collapsed_groups
                            .insert("graph".into(), true);
                        view.schedule_bot_layout_save(cx);
                        return;
                    }
                    _ => return,
                };
                view.settings.bot_layout.graph_height = Some(limits.resolve(Some(height)));
                view.schedule_bot_layout_save(cx);
                w.prevent_default();
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, _, _| {
                    view.bot_ui.panel.graph_resize = Some(GraphResize {
                        origin: event.position.y - px(graph_height),
                        height: graph_height,
                    });
                }),
            )
            .on_drag(GraphResizeGhost, |_, _, _, cx| cx.new(|_| GraphResizeGhost))
            .on_drag_move(
                cx.listener(|view, event: &DragMoveEvent<GraphResizeGhost>, _, cx| {
                    if let Some(drag) = &mut view.bot_ui.panel.graph_resize {
                        drag.height = f32::from(event.event.position.y - drag.origin);
                        cx.notify();
                    }
                }),
            )
            .capture_any_mouse_up(cx.listener(finish))
            .on_mouse_up_out(MouseButton::Left, cx.listener(finish))
    }

    fn bot_task_toolbar(
        &self,
        room: &BotConversation,
        parallel: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let state = &self.bot_ui.panel;
        let scoped = state.all_turns;
        let focused = if parallel { "进行中" } else { "本轮" };
        let status = state.status_filter;
        let owner = state.owner_filter.clone();
        let filters_active = status > 0 || owner.is_some();
        let mut owners = room
            .tasks
            .iter()
            .map(|task| (task.bot_name.clone(), task.bot_id.clone()))
            .collect::<Vec<_>>();
        owners.sort_unstable();
        owners.dedup_by(|a, b| a.1 == b.1);
        let weak = cx.weak_entity();
        let filters = weak.clone();
        row()
            .h(px(36.))
            .pl(px(10.))
            .pr(px(8.))
            .gap(px(6.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.line)
            .child(
                Button::new("bot-panel-scope")
                    .ghost()
                    .h(px(26.))
                    .pl(px(8.))
                    .pr(px(6.))
                    .rounded(px(6.))
                    .bg(p.input)
                    .border_1()
                    .border_color(p.line)
                    .text_color(p.ink)
                    .text_size(ui_text(12.))
                    .child(
                        row()
                            .gap(px(6.))
                            .child(if scoped { "全部轮次" } else { focused })
                            .child(icon(IconName::ChevronDown, 12., p.dim)),
                    )
                    .dropdown_menu(move |mut menu, _, _| {
                        for (all, name) in [(false, focused), (true, "全部轮次")] {
                            menu = menu.item(
                                menu_action(name, &weak, move |view, _, cx| {
                                    view.bot_ui.panel.all_turns = all;
                                    view.bot_ui
                                        .panel
                                        .task_scroll
                                        .set_offset(point(px(0.), px(0.)));
                                    cx.notify();
                                })
                                .checked(all == scoped),
                            );
                        }
                        menu
                    }),
            )
            .child(
                panel_icon(
                    "bot-panel-task-filters",
                    IconName::ListFilter,
                    "筛选：负责人、状态",
                    14.,
                    26.,
                    p,
                )
                .when(filters_active, |el| el.bg(p.tint).text_color(p.accent))
                .dropdown_menu(move |mut menu, _, _| {
                    menu = menu.label("状态");
                    for (index, label) in ["全部状态"].into_iter().chain(TASK_GROUPS).enumerate()
                    {
                        menu = menu.item(
                            menu_action(label, &filters, move |view, _, cx| {
                                view.bot_ui.panel.status_filter = index;
                                view.bot_ui
                                    .panel
                                    .task_scroll
                                    .set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            })
                            .checked(status == index),
                        );
                    }
                    menu = menu.separator().label("负责人").item(
                        menu_action("全部负责人", &filters, |view, _, cx| {
                            view.bot_ui.panel.owner_filter = None;
                            view.bot_ui
                                .panel
                                .task_scroll
                                .set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        })
                        .checked(owner.is_none()),
                    );
                    for (name, id) in &owners {
                        let bot = id.clone();
                        menu = menu.item(
                            menu_action(name.clone(), &filters, move |view, _, cx| {
                                view.bot_ui.panel.owner_filter = Some(bot.clone());
                                view.bot_ui
                                    .panel
                                    .task_scroll
                                    .set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            })
                            .checked(owner.as_ref() == Some(id)),
                        );
                    }
                    menu.max_h(px(370.)).scrollable(true)
                }),
            )
            .child(div().flex_1())
            .child(panel_segment(
                [
                    panel_segment_item("bot-panel-list", "列表", !state.tree, p).on_click(
                        cx.listener(|view, _, _, cx| {
                            view.bot_ui.panel.tree = false;
                            view.bot_ui
                                .panel
                                .task_scroll
                                .set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        }),
                    ),
                    panel_segment_item("bot-panel-tree", "树", state.tree, p).on_click(
                        cx.listener(|view, _, _, cx| {
                            view.bot_ui.panel.tree = true;
                            view.bot_ui
                                .panel
                                .task_scroll
                                .set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        }),
                    ),
                ],
                p,
            ))
    }

    fn bot_task_list(
        &self,
        room: &BotConversation,
        visible: &[&BoardTask],
        direct: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let state = &self.bot_ui.panel;
        let scroll = &state.task_scroll;
        let list = col()
            .id("bot-panel-task-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll);
        if visible.is_empty() {
            return col()
                .flex_1()
                .min_h_0()
                .child(list.child(panel_subtle("此范围暂无任务。", p).px(px(14.)).py(px(22.))));
        }
        if state.tree && !direct {
            return col()
                .relative()
                .flex_1()
                .min_h_0()
                .child(panel_group_heading(
                    "bot-task-tree-heading",
                    "按转派关系",
                    visible.len(),
                    false,
                    p,
                ))
                .child(
                    list.children(bot_task_tree(visible, &state.tree_folds).into_iter().map(
                        |entry| {
                            self.bot_panel_task_row(room, entry.task, Some(entry), false, p, cx)
                        },
                    )),
                )
                .child(Scrollbar::vertical(scroll).mode(ScrollbarMode::Always));
        }
        let mut groups: [Vec<&BoardTask>; 5] = std::array::from_fn(|_| Vec::new());
        for &task in visible {
            groups[task_group(task.status)].push(task);
        }
        let mut top = px(0.);
        let offset = -scroll.offset().y;
        let mut sticky = None;
        let mut list_groups = list;
        for (label, tasks) in TASK_GROUPS
            .into_iter()
            .zip(groups)
            .filter(|(_, tasks)| !tasks.is_empty())
        {
            let key = format!("bot-task-{}-{label}", room.id);
            let closed = self
                .settings
                .bot_layout
                .collapsed_groups
                .get(&key)
                .copied()
                .unwrap_or(label == "已完成" && tasks.len() > 5);
            let height = TASK_HEADER_HEIGHT
                + if closed {
                    px(0.)
                } else {
                    TASK_ROW_HEIGHT * tasks.len() as f32
                };
            let heading = |id: String| {
                let key = key.clone();
                panel_group_heading(id, label, tasks.len(), closed, p).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.settings
                            .bot_layout
                            .collapsed_groups
                            .insert(key.clone(), !closed);
                        view.schedule_bot_layout_save(cx);
                    },
                ))
            };
            if offset > top && offset < top + height {
                let y = (top + height - offset - TASK_HEADER_HEIGHT).min(px(0.));
                sticky = Some(
                    heading(format!("bot-task-group-sticky-{label}"))
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(y),
                );
            }
            list_groups = list_groups.child(
                col()
                    .flex_shrink_0()
                    .child(heading(format!("bot-task-group-{label}")))
                    .when(!closed, |el| {
                        el.children(tasks.iter().map(|task| {
                            let task_room = if direct {
                                self.bot_store
                                    .conversations
                                    .iter()
                                    .find(|candidate| {
                                        candidate
                                            .tasks
                                            .iter()
                                            .any(|candidate| candidate.id == task.id)
                                    })
                                    .unwrap_or(room)
                            } else {
                                room
                            };
                            self.bot_panel_task_row(task_room, task, None, direct, p, cx)
                        }))
                    }),
            );
            top += height;
        }
        col()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(list_groups)
            .children(sticky)
            .child(Scrollbar::vertical(scroll).mode(ScrollbarMode::Always))
    }

    fn bot_panel_dm_tasks(
        &self,
        bot: &str,
        room: &BotConversation,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let tasks = bot_history(&self.bot_store.conversations, bot, None, true)
            .filter(|record| record.room.project_id == room.project_id)
            .filter_map(|record| match record.kind {
                HistoryKind::Task(task) => Some(task),
                _ => None,
            })
            .collect::<Vec<_>>();
        self.bot_task_list(room, &tasks, true, p, cx)
    }

    fn bot_panel_task_row(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        entry: Option<TaskTreeEntry<'_>>,
        direct: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = task.id.clone();
        let room_id = room.id.clone();
        let bot_id = task.bot_id.clone();
        let title = task_title(task);
        let issue_color = bot_task_issue_color(task.status, p);
        let detail = task
            .detail
            .as_ref()
            .filter(|detail| issue_color.is_some() && !detail.trim().is_empty())
            .cloned()
            .or_else(|| self.workspace_wait_detail(room, task))
            .or_else(|| {
                task.resource_wait.as_ref().map(|wait| {
                    let state = match wait.state {
                        crate::bot::board::ResourceEventState::Heartbeat => "等待资源",
                        crate::bot::board::ResourceEventState::Reserved => "资源已预约",
                        crate::bot::board::ResourceEventState::Released => "资源已释放",
                        crate::bot::board::ResourceEventState::Expired => "资源租约已过期",
                        crate::bot::board::ResourceEventState::Failed => "资源等待失败",
                    };
                    format!("{state}：{}", wait.resource)
                })
            })
            .or_else(|| {
                task.question
                    .as_ref()
                    .filter(|question| question.answer.is_none())
                    .map(|question| {
                        format!(
                            "等待你：{}",
                            question.topic.as_deref().unwrap_or(&question.question)
                        )
                    })
            })
            .or_else(|| match &task.caller {
                TaskCaller::Assistant { bot_name, .. } if task.parallel => Some(format!("由 {bot_name} 并行派工")),
                TaskCaller::Assistant { bot_name, .. } => Some(format!("由 {bot_name} 转派")),
                _ => None,
            })
            .or_else(|| panel_waiting_dependencies(room, task))
            .or_else(|| panel_task_report(task))
            .or_else(|| task.progress.clone())
            .or_else(|| task.detail.clone())
            .unwrap_or_default();
        let selected = self
            .bot_ui
            .panel
            .selected
            .as_ref()
            .is_some_and(|selection| selection.task.as_ref() == Some(&id));
        let nested = entry.map_or(0, |entry| entry.depth.min(4));
        let weak = cx.weak_entity();
        let action_menu = self.bot_task_menu(room, task, p, cx);
        let profile_room = room_id.clone();
        let profile_bot = bot_id.clone();
        let label = if direct {
            room.title.clone()
        } else {
            task.bot_name.clone()
        };
        let elapsed = task_elapsed(room, task);
        let status = task.status;
        let mut tooltip = format!("#{} {title}\n{label} · {}\n{detail}", task.seq, status.label());
        if status == TaskStatus::Running {
            tooltip.push_str("\n点击定位到会话中的任务");
        }
        row()
            .id(format!("bot-panel-task-{id}"))
            .group("bot-task-row")
            .relative()
            .h(TASK_ROW_HEIGHT)
            .w_full()
            .flex_shrink_0()
            .items_start()
            .pt(px(6.))
            .pl(px(12. + nested as f32 * 18.))
            .pr(px(10.))
            .gap(px(8.))
            .when(selected, |el| el.bg(p.tint))
            .hover(|style| style.bg(if selected { p.tint } else { p.hover }))
            .cursor_pointer()
            .tooltip(bot_text_tooltip(tooltip))
            .when(nested > 0, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(px(1. + nested as f32 * 18.))
                        .top_0()
                        .w(px(8.))
                        .h(px(14.))
                        .border_l_1()
                        .border_b_1()
                        .rounded_bl(px(4.))
                        .border_color(p.line_strong),
                )
            })
            .child(
                div()
                    .w(px(16.))
                    .mt(px(2.))
                    .flex_shrink_0()
                    .child(status_glyph(task.status, 14., p)),
            )
            .child(
                col()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(
                        row()
                            .h(px(19.))
                            .min_w_0()
                            .gap(px(6.))
                            .child(
                                panel_mono(format!("#{}", task.seq), 11.5, p.dim).flex_shrink_0(),
                            )
                            .child(copyable_text("bot-task-row-title", "复制任务标题", title, |title| {
                                panel_text(title, 12.5, p.ink).min_w_0().truncate()
                            })),
                    )
                    .child(
                        row()
                            .h(px(17.))
                            .min_w_0()
                            .gap(px(5.))
                            .when(!direct, |el| {
                                el.child(
                                    row()
                                        .id(format!("bot-task-owner-{id}"))
                                        .gap(px(5.))
                                        .max_w(relative(if detail.is_empty() { 1. } else { 0.48 }))
                                        .child(self.panel_task_avatar(task, 16., p))
                                        .child(copyable_text("bot-task-row-owner", "复制助手名称", label.clone(), |name| panel_text(name, 11.5, p.muted).min_w_0().truncate()))
                                        .on_click(move |event, window, cx| {
                                            if !selecting_bot_text(event, window, cx) {
                                                cx.stop_propagation();
                                                let _ = weak.update(cx, |view, cx| {
                                                    view.open_bot_inspector(
                                                        &profile_bot,
                                                        Some(&profile_room),
                                                        None,
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            }
                                        }),
                                )
                            })
                            .when(direct, |el| {
                                el.child(copyable_display_text("bot-task-row-room", "复制会话 ID", label, room.id.clone(), |title| panel_text(title, 11.5, p.muted).min_w_0().max_w(relative(if detail.is_empty() { 1. } else { 0.48 })).truncate()))
                            })
                            .when(!detail.is_empty(), |el| {
                                el.child(panel_subtle("·", p)).child(
                                    panel_text(
                                        detail,
                                        11.5,
                                        if status == TaskStatus::WaitingUser {
                                            p.warn
                                        } else {
                                            issue_color.unwrap_or(p.dim)
                                        },
                                    )
                                    .min_w_0()
                                    .truncate(),
                                )
                            }),
                    ),
            )
            .child(panel_text(elapsed, 11.5, p.dim).mt(px(2.)).flex_shrink_0())
            .when_some(entry.filter(|entry| entry.has_children), |el, entry| {
                let id = id.clone();
                let closed = entry.closed;
                el.child(
                    panel_icon(
                        format!("bot-task-tree-fold-{id}"),
                        if closed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                        if closed {
                            "展开子任务"
                        } else {
                            "折叠子任务"
                        },
                        11.,
                        14.,
                        p,
                    )
                    .absolute()
                    .left(px(nested as f32 * 18. + 1.))
                    .top(px(30.))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.bot_ui.panel.tree_folds.insert(id.clone(), !closed);
                        cx.notify();
                    })),
                )
            })
            .child(
                row()
                    .absolute()
                    .right(px(6.))
                    .top(px(3.))
                    .gap(px(2.))
                    .bg(if selected { p.tint } else { p.hover })
                    .invisible()
                    .group_hover("bot-task-row", |style| style.visible())
                    .children(
                        task.run_id
                            .as_ref()
                            .filter(|_| !room.archived && status == TaskStatus::Running)
                            .map(|run| {
                                let run = run.clone();
                                panel_icon(
                                    format!("bot-task-stop-{id}"),
                                    IconName::CircleStop,
                                    "停止任务",
                                    14.,
                                    22.,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        cx.stop_propagation();
                                        view.cancel_bot_task(&run, cx);
                                    },
                                ))
                            }),
                    )
                    .when(
                        !room.archived
                            && !room.needs_exit_check(task)
                            && matches!(
                                status,
                                TaskStatus::Failed
                                    | TaskStatus::Cancelled
                                    | TaskStatus::Interrupted
                            ),
                        |el| {
                            let retry_label = self.task_retry_label(room,task);
                            let (room, task) = (room_id.clone(), id.clone());
                            el.child(
                                panel_icon(
                                    format!("bot-task-retry-{id}"),
                                    IconName::RotateCcw,
                                    retry_label,
                                    14.,
                                    22.,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        if let Err(error) =
                                            view.retry_bot_task(&room, &task, window, cx)
                                        {
                                            view.show_bot_ui_error(error, cx);
                                        }
                                    },
                                )),
                            )
                        },
                    )
                    .child(action_menu),
            )
            .on_click(cx.listener(move |view, event, window, cx| {
                if selecting_bot_text(event, window, cx) {
                    return;
                }
                if status == TaskStatus::Running {
                    let overlay = view.bot_panel_is_overlay();
                    view.jump_bot_task(&room_id, &id, window, cx);
                    if overlay {
                        return;
                    }
                }
                view.open_bot_inspector(&bot_id, Some(&room_id), Some(&id), window, cx);
            }))
    }

    fn bot_task_menu(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.weak_entity();
        let alternatives = if !room.archived
            && task.withdrawn.is_none()
            && matches!(task.status, TaskStatus::Queued | TaskStatus::WaitingUser | TaskStatus::Failed)
        {
            self.bot_store.members(room)
                .filter(|bot| bot.id != task.bot_id)
                .map(|bot| (format!("{} · {}", bot.name, bot.cli.label()), bot.id.clone()))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let retry = task.run_id.clone().filter(|_| !room.archived && task.withdrawn.is_none() && room.needs_exit_check(task));
        let acknowledge = (!room.archived && task.status == TaskStatus::Interrupted && !task.restorable()
            && room.turns.iter().any(|t| t.id == task.turn_id && t.allows_acknowledgement()))
            .then(|| task.run_id.clone());
        let selected_avatar = task.avatar.clone();
        let failed = matches!(task.status, TaskStatus::Failed | TaskStatus::Interrupted)
            && !task.restorable() && !room.needs_exit_check(task) && task.withdrawn.is_none();
        let config = (!room.archived).then(|| {
            let label = room.retries.workers.get(&task.bot_id).map_or("未设置", |r| r.cli.label());
            (task.bot_id.clone(), label)
        });
        let paused = room.turns.iter()
            .any(|t| t.id == task.turn_id && self.coordinator_resume_label(room, t).is_some());
        let (room, task) = (room.id.clone(), task.id.clone());
        panel_icon(
            format!("bot-task-actions-{task}"),
            IconName::Ellipsis,
            "更多任务操作",
            15.,
            24.,
            p,
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
            let id = task.clone();
            let (room, task) = (room.clone(), task.clone());
            let destination_room = room.clone();
            let destination_task = task.clone();
            let menu = menu
                .item(menu_action("复制任务 ID", &weak, move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(id.clone()))
                }))
                .item(menu_action(
                    "打开目录",
                    &weak,
                    move |view, window, cx| {
                        if let Err(error) = view.open_bot_task_directory(&room, &task, window, cx) {
                            view.show_bot_ui_error(error, cx);
                        }
                    },
                ));
            let avatar_room = destination_room.clone();
            let avatar_task = destination_task.clone();
            let avatar_owner = weak.clone();
            let selected_avatar = selected_avatar.clone();
            let menu = menu.submenu("更换任务头像", window, cx, move |menu, _, _| {
                super::task_avatar::build_avatar_menu(menu, avatar_room.clone(), avatar_task.clone(), selected_avatar.clone(), avatar_owner.clone())
            });
            let menu = if let Some(run_id) = retry.clone() {
                let (key, source, previous) = (destination_room.clone(), destination_task.clone(), run_id.clone());
                let room = destination_room.clone();
                let task = destination_task.clone();
                menu.item(menu_action("已核实停止，保留依赖并重试", &weak, move |view, window, cx| {
                    if let Err(error) = view.retry_stopped_task(&room, &task, &run_id, window, cx) {
                        view.show_bot_ui_error(error, cx);
                    }
                })).item(menu_action("核实停止后换 CLI…", &weak, move |view, window, cx| {
                    view.retry_dialog(&key, RetryTarget::Stopped(source.clone(), previous.clone()), window, cx);
                }))
            } else { menu };
            let menu = if let Some(run_id) = acknowledge.clone() {
                let room = destination_room.clone();
                let task = destination_task.clone();
                menu.item(menu_action("已核实停止，放弃任务及依赖", &weak, move |view, _, cx| {
                    let result = view.change_bot_store(|store| {
                        let thread = store.conversations.iter_mut().find(|r| r.id == room)
                            .context("会话已不存在。")?;
                        thread.acknowledge_interruption(&task, run_id.as_deref())
                    }, cx);
                    if let Err(error) = result { view.show_bot_ui_error(error, cx); }
                }))
            } else { menu };
            let menu = if let Some((bot, label)) = &config {
                let room = destination_room.clone();
                let bot = bot.clone();
                let menu = menu.item(menu_action(format!("此助手的备用 CLI · {label}…"), &weak, move |view, window, cx| {
                    view.retry_dialog(&room, RetryTarget::Worker(bot.clone()), window, cx)
                }));
                if failed {
                    let room = destination_room.clone();
                    let id = destination_task.clone();
                    menu.item(menu_action("换 CLI 重试…", &weak, move |view, window, cx| {
                        view.retry_dialog(&room, RetryTarget::Task(id.clone()), window, cx)
                    }))
                } else { menu }
            } else { menu };
            if alternatives.is_empty() {
                menu
            } else {
                let alternatives = alternatives.clone();
                let weak = weak.clone();
                let action = if paused { "核对后改派并恢复本轮" } else if failed { "改派并重试" } else { "改派给" };
                menu.submenu(action, window, cx, move |mut menu, _, _| {
                    for (name, bot) in &alternatives {
                        let (room, task, bot) = (
                            destination_room.clone(),
                            destination_task.clone(),
                            bot.clone(),
                        );
                        menu =
                            menu.item(menu_action(name.clone(), &weak, move |view, window, cx| {
                                if let Err(error) =
                                    view.reassign_bot_task(&room, &task, &bot, window, cx)
                                {
                                    view.show_bot_ui_error(error, cx);
                                }
                            }));
                    }
                    menu
                })
            }
        })
    }

    fn panel_task_avatar(&self, task: &BoardTask, size: f32, p: Palette) -> Div {
        self.task_avatar(task, size, p)
    }
}

fn panel_waiting_dependencies(room: &BotConversation, task: &BoardTask) -> Option<String> {
    if task.status != TaskStatus::Queued {
        return None;
    }
    let ids = task
        .depends_on
        .iter().map(String::as_str)
        .chain(task.parent_task_id().filter(|_| !task.parallel))
        .filter_map(|id| room.task(id))
        .filter(|task| task.status != TaskStatus::Succeeded)
        .map(|dependency| format!("#{}", dependency.seq))
        .collect::<Vec<_>>();
    (!ids.is_empty()).then(|| format!("等待 {}", ids.join("、")))
}

#[derive(Clone, Copy)]
struct TaskTreeEntry<'a> {
    task: &'a BoardTask,
    depth: usize,
    has_children: bool,
    closed: bool,
}

fn bot_task_tree<'a>(
    tasks: &[&'a BoardTask],
    folds: &HashMap<String, bool>,
) -> Vec<TaskTreeEntry<'a>> {
    let mut children = HashMap::<&str, Vec<&BoardTask>>::new();
    for &task in tasks {
        if let Some(parent) = task.parent_task_id() {
            children.entry(parent).or_default().push(task);
        }
    }
    let mut active = HashSet::new();
    for &task in tasks
        .iter()
        .filter(|task| matches!(task.status, TaskStatus::Running | TaskStatus::WaitingUser))
    {
        let mut parent = task.parent_task_id();
        while let Some(id) = parent {
            if !active.insert(id) {
                break;
            }
            parent = tasks
                .iter()
                .find(|task| task.id == id)
                .and_then(|task| task.parent_task_id());
        }
    }
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let mut stack = tasks
        .iter()
        .rev()
        .copied()
        .filter(|task| {
            task.parent_task_id()
                .is_none_or(|parent| !tasks.iter().any(|task| task.id == parent))
        })
        .map(|task| (task, 0))
        .collect::<Vec<_>>();
    while let Some((task, depth)) = stack.pop() {
        if !seen.insert(task.id.as_str()) {
            continue;
        }
        let has_children = children.contains_key(task.id.as_str());
        let closed = has_children
            && folds
                .get(&task.id)
                .copied()
                .unwrap_or(!active.contains(task.id.as_str()));
        rows.push(TaskTreeEntry {
            task,
            depth,
            has_children,
            closed,
        });
        if !closed {
            if let Some(children) = children.get(task.id.as_str()) {
                stack.extend(children.iter().rev().map(|child| (*child, depth + 1)));
            }
        }
    }
    rows
}
