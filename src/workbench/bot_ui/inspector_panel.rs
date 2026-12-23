#[derive(Clone, Copy)]
struct GraphResize {
    origin: Pixels,
    height: f32,
}
struct GraphResizeGhost;
impl Render for GraphResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

// State belongs to the workbench, so selecting a task never blocks the chat.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PanelTab {
    #[default]
    Tasks,
    Members,
    Detail,
}

struct PanelSelection {
    room: Option<String>,
    bot: String,
    task: Option<String>,
    turn: Option<String>,
}

pub(super) struct PanelUi {
    tab: PanelTab,
    selected: Option<PanelSelection>,
    detail: Rc<InspectorState>,
    pub(super) all_turns: bool,
    tree: bool,
    all_rooms: bool,
    zoomed: bool,
    graph_expanded: bool,
    graph_resize: Option<GraphResize>,
    graph_turn: Option<String>,
    graph_scroll: ScrollHandle,
    status_filter: usize,
    owner_filter: Option<String>,
    task_scroll: ScrollHandle,
    tree_folds: HashMap<String, bool>,
    cameras: RefCell<HashMap<String, Rc<GraphCamera>>>,
}

impl Default for PanelUi {
    fn default() -> Self {
        Self {
            tab: PanelTab::Tasks,
            selected: None,
            detail: Rc::new(InspectorState::new(None)),
            all_turns: false,
            tree: false,
            all_rooms: false,
            zoomed: false,
            graph_expanded: false,
            graph_resize: None,
            graph_turn: None,
            graph_scroll: ScrollHandle::new(),
            status_filter: 0,
            owner_filter: None,
            task_scroll: ScrollHandle::new(),
            tree_folds: HashMap::new(),
            cameras: RefCell::new(HashMap::new()),
        }
    }
}

impl PanelUi {
    fn graph_camera(&self, turn: &str) -> Rc<GraphCamera> {
        self.cameras
            .borrow_mut()
            .entry(turn.to_owned())
            .or_default()
            .clone()
    }
}

impl Workbench {
    pub(super) fn select_bot_profile_tab(&mut self, bot_id: &str, room: &str) {
        self.bot_ui.panel.selected = Some(PanelSelection {
            room: Some(room.to_owned()),
            bot: bot_id.to_owned(),
            task: None,
            turn: None,
        });
        self.bot_ui.panel.tab = PanelTab::Detail;
        self.bot_ui.panel.all_rooms = true;
        self.bot_ui.panel.detail = Rc::new(InspectorState::new(None));
    }
    pub(super) fn show_bot_tasks(&mut self, cx: &mut Context<Self>) {
        self.bot_ui.panel.tab = PanelTab::Tasks;
        self.reveal_bot_panel(cx);
        cx.notify();
    }
    pub(super) fn show_bot_members(&mut self, cx: &mut Context<Self>) {
        self.bot_ui.panel.tab = PanelTab::Members;
        self.reveal_bot_panel(cx);
        cx.notify();
    }
    pub(super) fn bot_tasks_tab_active(&self) -> bool {
        self.bot_ui.panel.tab == PanelTab::Tasks
    }

    pub(super) fn bot_panel_current_tab(&self) -> &'static str {
        match self.bot_ui.panel.tab {
            PanelTab::Tasks => "tasks",
            PanelTab::Members => "members",
            PanelTab::Detail => "detail",
        }
    }

    pub(super) fn bot_has_panel_detail(&self) -> bool {
        self.bot_ui.panel.selected.is_some()
    }

    pub(super) fn bot_panel_task_selected(&self, task_id: &str) -> bool {
        let state = &self.bot_ui.panel;
        state.tab == PanelTab::Detail
            && state
                .selected
                .as_ref()
                .and_then(|selected| selected.task.as_deref())
                == Some(task_id)
    }

    pub(super) fn show_bot_detail_tab(&mut self, cx: &mut Context<Self>) {
        self.bot_ui.panel.tab = PanelTab::Detail;
        self.reveal_bot_panel(cx);
        cx.notify();
    }

    pub(super) fn bot_panel_zoomed(&self) -> bool {
        self.bot_ui
            .file_preview
            .as_ref()
            .map_or(self.bot_ui.panel.zoomed, |preview| preview.zoomed)
    }
    pub(super) fn dismiss_bot_panel_zoom(&mut self) -> bool {
        if let Some(preview) = &mut self.bot_ui.file_preview {
            return std::mem::take(&mut preview.zoomed);
        }
        if self.bot_ui.panel.graph_expanded {
            self.bot_ui.panel.graph_expanded = false;
            return true;
        }
        let zoomed = self.bot_ui.panel.zoomed;
        self.bot_ui.panel.zoomed = false;
        zoomed
    }

    pub(super) fn bot_expanded_graph(
        &self,
        viewport: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.bot_ui.panel.graph_expanded {
            return None;
        }
        let room = self.active_bot_conversation()?;
        let scope = GraphScope::new(room, self.bot_ui.panel.graph_turn.as_deref());
        Some(
            col()
                .w_full()
                .h_full()
                .min_h_0()
                .bg(p.base)
                .child(
                    row()
                        .h(px(40.))
                        .flex_shrink_0()
                        .px(px(12.))
                        .gap(px(8.))
                        .border_b_1()
                        .border_color(p.line)
                        .child(icon(IconName::Workflow, 14., p.dim))
                        .child(panel_text("调用图", 13., p.ink).font_weight(FontWeight::SEMIBOLD))
                        .child(
                            panel_subtle("双击节点折叠子树", p)
                                .min_w_0()
                                .truncate()
                                .flex_1(),
                        )
                        .child(self.bot_graph_pager(&scope, p, cx))
                        .child(
                            panel_action(
                                "bot-expanded-graph-back",
                                IconName::Shrink,
                                "返回协作流",
                                true,
                                p,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.bot_ui.panel.graph_expanded = false;
                                cx.notify();
                            })),
                        ),
                )
                .child(
                    self.bot_graph_view(
                        room,
                        &scope,
                        size(
                            (viewport.width - px(34.)).max(px(1.)),
                            (viewport.height - px(68.)).max(px(100.)),
                        ),
                        p,
                        cx,
                    )
                    .mx(px(16.))
                    .mt(px(12.)),
                )
                .into_any_element(),
        )
    }

    pub(super) fn bot_right_panel(
        &self,
        room: Option<&BotConversation>,
        viewport: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        if let Some(preview) = &self.bot_ui.file_preview {
            return self.bot_file_preview_panel(preview, viewport, p, cx);
        }
        let state = &self.bot_ui.panel;
        let direct = room.and_then(|room| room.direct_bot_id.as_deref());
        let members = room.map_or(0, |room| self.bot_store.members(room).count() + 1);
        let tasks = direct.map_or_else(
            || {
                room.map_or(0, |room| {
                    if state.all_turns {
                        room.tasks.len()
                    } else {
                        let scope = GraphScope::new(room, state.graph_turn.as_deref());
                        room.tasks
                            .iter()
                            .filter(|task| scope.contains(task))
                            .count()
                    }
                })
            },
            |bot| {
                bot_history(&self.bot_store.conversations, bot, None, true)
                    .filter(|record| record.room.project_id == self.bot_store.active_project_id)
                    .filter(|record| matches!(record.kind, HistoryKind::Task(_)))
                    .count()
            },
        );
        let page = self.bot_panel_is_page();
        let overlay = self.bot_panel_is_overlay();
        let selected = if direct.is_some() && state.tab == PanelTab::Members {
            PanelTab::Detail
        } else {
            state.tab
        };
        let head = if state.zoomed {
            row()
                .h(px(48.))
                .px(px(14.))
                .gap(px(8.))
                .flex_shrink_0()
                .border_b_1()
                .border_color(p.line)
                .child(
                    panel_text(
                        match selected {
                            PanelTab::Tasks => "任务板",
                            PanelTab::Members => "成员",
                            PanelTab::Detail => "详情",
                        },
                        15.,
                        p.ink,
                    )
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_1(),
                )
                .child(
                    panel_icon(
                        "bot-panel-zoom-close",
                        IconName::X,
                        "关闭 (Esc)",
                        16.,
                        26.,
                        p,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.bot_ui.panel.zoomed = false;
                        cx.notify();
                    })),
                )
                .into_any_element()
        } else {
            row()
                .h(px(if viewport.height < px(560.) { 44. } else { 48. }))
                .pl(px(8.))
                .pr(px(6.))
                .gap(px(2.))
                .items_stretch()
                .flex_shrink_0()
                .border_b_1()
                .border_color(p.line)
                .when(page, |el| {
                    el.child(
                        row().pr(px(2.)).child(
                            panel_icon(
                                "bot-panel-page-back",
                                IconName::ArrowLeft,
                                "返回协作流",
                                16.,
                                28.,
                                p,
                            )
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_bot_right(cx))),
                        ),
                    )
                })
                .child(
                    panel_tab(
                        "bot-panel-tasks",
                        "任务",
                        Some(tasks),
                        selected == PanelTab::Tasks,
                        12.5,
                        p,
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.show_bot_tasks(cx))),
                )
                .when(direct.is_none(), |el| {
                    el.child(
                        panel_tab(
                            "bot-panel-members",
                            "成员",
                            Some(members),
                            selected == PanelTab::Members,
                            12.5,
                            p,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.show_bot_members(cx))),
                    )
                })
                .when(state.selected.is_some() || direct.is_some(), |el| {
                    el.child(
                        panel_tab(
                            "bot-panel-detail",
                            "详情",
                            None,
                            selected == PanelTab::Detail,
                            12.5,
                            p,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.show_bot_detail_tab(cx))),
                    )
                })
                .child(div().flex_1())
                .when(!page, |el| {
                    el.child(
                        row()
                            .gap(px(1.))
                            .when(overlay && self.bot_panel_can_pin(), |el| {
                                el.child(
                                    panel_icon(
                                        "bot-panel-pin",
                                        IconName::Pin,
                                        "固定为停靠",
                                        16.,
                                        27.,
                                        p,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| view.pin_bot_panel(cx))),
                                )
                            })
                            .child(
                                panel_icon(
                                    "bot-panel-zoom",
                                    IconName::Maximize2,
                                    "放大",
                                    16.,
                                    27.,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.bot_ui.panel.zoomed = true;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                panel_icon(
                                    "bot-panel-close",
                                    if overlay {
                                        IconName::X
                                    } else {
                                        IconName::PanelRightClose
                                    },
                                    if overlay {
                                        "关闭 (Esc)"
                                    } else {
                                        "收起 (Ctrl+Shift+B)"
                                    },
                                    16.,
                                    27.,
                                    p,
                                )
                                .on_click(cx.listener(|view, _, _, cx| view.toggle_bot_right(cx))),
                            ),
                    )
                })
                .into_any_element()
        };
        col()
            .id("bot-right-panel")
            .w_full()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(p.panel)
            .when(!state.zoomed && !page, |el| {
                el.border_l_1().border_color(p.line)
            })
            .child(head)
            .child(match (selected, room) {
                (PanelTab::Tasks, Some(room)) if direct.is_some() => self
                    .bot_panel_dm_tasks(direct.unwrap_or(""), room, p, cx)
                    .into_any_element(),
                (PanelTab::Tasks, Some(room)) => self
                    .bot_panel_tasks(room, viewport, p, cx)
                    .into_any_element(),
                (PanelTab::Members, Some(room)) => {
                    self.bot_panel_members(room, p, cx).into_any_element()
                }
                (PanelTab::Detail, _) => self.bot_panel_detail(viewport, p, cx).into_any_element(),
                _ => panel_subtle("选择会话以查看协作面板。", p)
                    .p(px(12.))
                    .into_any_element(),
            })
            .into_any_element()
    }

    pub(super) fn select_graph_turn(&mut self, turn: Option<String>, cx: &mut Context<Self>) {
        let panel = &mut self.bot_ui.panel;
        if let Some(previous) = &panel.graph_turn {
            panel.graph_camera(previous).reset();
        }
        if let Some(id) = &turn {
            panel.graph_camera(id).reset();
            panel.tab = PanelTab::Tasks;
        }
        panel.graph_turn = turn;
        panel.graph_scroll.set_offset(point(px(0.), px(0.)));
        panel.task_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn bot_graph_pager(&self, scope: &GraphScope<'_>, p: Palette, cx: &Context<Self>) -> Div {
        if scope.turns.is_empty() {
            return row();
        }
        let selected = scope.pinned;
        let label = match (selected, scope.visible.as_slice()) {
            (Some(_), [(i, _)]) => format!("第 {} 轮", i + 1),
            (_, [(i, _)]) => format!("自动 · 第 {} 轮", i + 1),
            _ => format!("自动 · {} 轮", scope.visible.len()),
        };
        let choices = scope
            .turns
            .iter()
            .map(|(i, t)| (t.id.clone(), *i + 1))
            .collect::<Vec<_>>();
        let weak = cx.weak_entity();
        let page = scope.current_page();
        row()
            .flex_shrink_0()
            .child(
                Button::new("bot-graph-turn")
                    .ghost()
                    .h(px(22.))
                    .px(px(5.))
                    .text_size(ui_text(11.5))
                    .text_color(p.accent)
                    .child(row().gap(px(3.)).child(label).child(icon(
                        IconName::ChevronDown,
                        11.,
                        p.accent,
                    )))
                    .tooltip("自动显示正在进行的轮次，或选择一轮单独查看")
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.item(
                            menu_action("自动跟随进行中的轮次", &weak, |view, _, cx| {
                                view.select_graph_turn(None, cx);
                            })
                            .checked(selected.is_none()),
                        );
                        for (page, (id, number)) in choices.iter().enumerate() {
                            let id = id.clone();
                            menu = menu.item(
                                menu_action(
                                    format!("第 {number} 轮"),
                                    &weak,
                                    move |view, _, cx| {
                                        view.select_graph_turn(Some(id.clone()), cx);
                                    },
                                )
                                .checked(selected == Some(page)),
                            );
                        }
                        menu
                    }),
            )
            .when(scope.turns.len() > 1, |el| {
                el.children(
                    [
                        (false, IconName::ChevronLeft, "较新一轮"),
                        (true, IconName::ChevronRight, "较早一轮"),
                    ]
                    .into_iter()
                    .map(|(older, glyph, title)| {
                        let next = step_page(page, older, scope.turns.len());
                        let id = scope.turns[next].1.id.clone();
                        panel_icon(
                            ("bot-graph-page", usize::from(older)),
                            glyph,
                            title,
                            12.,
                            19.,
                            p,
                        )
                        .disabled(next == page)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.select_graph_turn(Some(id.clone()), cx)
                        }))
                    }),
                )
            })
    }

    fn bot_panel_detail(&self, viewport: Size<Pixels>, p: Palette, cx: &Context<Self>) -> Div {
        let Some(selected) = self.bot_ui.panel.selected.as_ref() else {
            return col().child(muted("请选择任务或成员。", p).p(px(12.)));
        };
        let room = selected
            .room
            .as_ref()
            .and_then(|id| self.bot_store.conversations.iter().find(|r| &r.id == id));
        if let (Some(room), Some(task_id)) = (room, selected.task.as_ref()) {
            if let Some(task) = room.tasks.iter().find(|task| &task.id == task_id) {
                return self.bot_panel_task_detail(room, task, p, cx);
            }
            if let Some(run) = room
                .runs
                .iter()
                .find(|run| &run.id == task_id && run.task_id.is_none())
            {
                return self.bot_panel_legacy_detail(room, run, p, cx);
            }
        }
        if let (Some(room), Some(turn_id)) = (room, selected.turn.as_ref()) {
            if let Some(turn) = room.turns.iter().find(|turn| &turn.id == turn_id) {
                let state = &self.bot_ui.panel.detail;
                return col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        row()
                            .h(px(44.))
                            .px(px(7.))
                            .gap(px(6.))
                            .child(self.bot_task_back(p, cx))
                            .child(copyable_text("bot-coordinator-detail-name", "复制助手名称", "主助手", |name| {
                                panel_text(name, 13.5, p.ink).font_weight(FontWeight::SEMIBOLD)
                            })),
                    )
                    .child(detail_tabs(
                        state,
                        &[DetailTab::Message, DetailTab::Calls, DetailTab::Reply],
                        p,
                    ))
                    .child(detail_content(
                        &self.bot_ui.markdown,
                        state,
                        turn,
                        (viewport.height - px(170.)).max(px(100.)),
                        p,
                        cx.weak_entity(),
                        self.bot_room_link_origin(room),
                    ));
            }
        }
        if let Some(bot) = self
            .bot_store
            .bots_in_project(&self.bot_store.active_project_id)
            .find(|bot| bot.id == selected.bot)
        {
            return self.bot_profile_detail(bot, room, p, cx);
        }
        col().child(muted("详情已不存在。", p).p(px(12.)))
    }
}

fn panel_text(text: impl IntoElement, size: f32, color: Hsla) -> Div {
    div()
        .text_size(ui_text(size))
        .text_color(color)
        .child(text)
}

fn panel_subtle(text: impl IntoElement, p: Palette) -> Div {
    panel_text(text, 11.5, p.dim)
}

fn panel_mono(text: impl IntoElement, size: f32, color: Hsla) -> Div {
    panel_text(text, size, color).font_family("Cascadia Mono")
}

fn panel_icon(
    id: impl Into<ElementId>,
    glyph: IconName,
    label: impl Into<SharedString>,
    glyph_size: f32,
    hit: f32,
    p: Palette,
) -> Button {
    let label = label.into();
    Button::new(id)
        .ghost()
        .size(px(hit))
        .p_0()
        .rounded(px(6.))
        .child(icon(glyph, glyph_size, p.dim))
        .tooltip(label.clone())
        .accessibility_label(label)
}

fn panel_action(
    id: impl Into<ElementId>,
    glyph: IconName,
    label: &'static str,
    flat: bool,
    p: Palette,
) -> Button {
    Button::new(id)
        .ghost()
        .h(px(26.))
        .px(px(7.))
        .rounded(px(5.))
        .when(!flat, |el| el.border_1().border_color(p.line).bg(p.raised))
        .child(
            row()
                .gap(px(5.))
                .child(icon(glyph, 13., p.muted))
                .child(panel_text(label, 11.5, p.ink)),
        )
}

fn panel_tab(
    id: impl Into<ElementId>,
    label: &'static str,
    badge: Option<usize>,
    selected: bool,
    size: f32,
    p: Palette,
) -> Stateful<Div> {
    row()
        .id(id)
        .relative()
        .h_full()
        .flex_shrink_0()
        .px(px(8.))
        .gap(px(6.))
        .cursor_pointer()
        .hover(|el| el.text_color(p.ink))
        .child(
            panel_text(label, size, if selected { p.ink } else { p.muted })
                .when(selected, |el| el.font_weight(FontWeight::SEMIBOLD)),
        )
        .when_some(badge, |el, count| {
            el.child(
                row()
                    .min_w(px(18.))
                    .h(px(16.))
                    .px(px(5.))
                    .justify_center()
                    .rounded_full()
                    .bg(p.hover)
                    .child(
                        panel_text(count.to_string(), 10.5, p.muted)
                            .font_weight(FontWeight::MEDIUM),
                    ),
            )
        })
        .when(selected, |el| {
            el.child(
                div()
                    .absolute()
                    .left(px(8.))
                    .right(px(8.))
                    .bottom_0()
                    .h(px(2.))
                    .rounded(px(1.))
                    .bg(p.accent),
            )
        })
}

fn panel_segment(items: impl IntoIterator<Item = Stateful<Div>>, p: Palette) -> Div {
    row()
        .flex_shrink_0()
        .gap(px(1.))
        .p(px(2.))
        .rounded(px(6.))
        .bg(p.hover)
        .children(items)
}

fn panel_segment_item(
    id: &'static str,
    text: &'static str,
    selected: bool,
    p: Palette,
) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(20.))
        .px(px(7.))
        .rounded(px(4.))
        .cursor_pointer()
        .when(selected, |el| {
            el.bg(p.raised)
                .shadow_sm()
                .font_weight(FontWeight::SEMIBOLD)
        })
        .child(panel_text(
            text,
            11.5,
            if selected { p.ink } else { p.muted },
        ))
}

fn panel_group_heading(
    id: impl Into<ElementId>,
    label: &'static str,
    count: usize,
    collapsed: bool,
    p: Palette,
) -> Stateful<Div> {
    row()
        .id(id)
        .h(TASK_HEADER_HEIGHT)
        .w_full()
        .flex_shrink_0()
        .pl(px(8.))
        .pr(px(10.))
        .gap(px(6.))
        .bg(p.panel)
        .cursor_pointer()
        .child(icon(
            if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            },
            12.,
            p.dim,
        ))
        .child(panel_text(label, 12., p.muted).font_weight(FontWeight::SEMIBOLD))
        .child(panel_subtle(count.to_string(), p).font_weight(FontWeight::MEDIUM))
}

fn panel_caution_fill(p: Palette) -> Hsla {
    if p.base.l > 0.5 {
        rgb(0xf1e8d2).into()
    } else {
        rgb(0x30291d).into()
    }
}

fn panel_user_avatar(size: f32, p: Palette) -> Div {
    row()
        .size(px(size))
        .justify_center()
        .rounded_full()
        .bg(p.hover)
        .text_size(ui_text(size * 0.46))
        .text_color(p.muted)
        .font_weight(FontWeight::SEMIBOLD)
        .child("你")
}

fn status_glyph(status: TaskStatus, size: f32, p: Palette) -> impl IntoElement {
    let (glyph, color) = match status {
        TaskStatus::Queued => (IconName::Circle, p.dim),
        TaskStatus::Running => (IconName::LoaderCircle, p.accent),
        TaskStatus::WaitingUser => (IconName::CirclePause, p.warn),
        TaskStatus::Succeeded => (IconName::CircleCheck, p.green),
        TaskStatus::Failed => (IconName::CircleX, p.danger),
        TaskStatus::Cancelled => (IconName::CircleSlash, p.dim),
        TaskStatus::Interrupted => (IconName::CircleAlert, p.warn),
    };
    bot_state_icon(glyph, size, color)
}
