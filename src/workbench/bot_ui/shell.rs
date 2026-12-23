use super::*;
mod layout;
use layout::PaneGeometry;
use std::collections::HashSet;
use std::time::Duration;

#[derive(Default)]
pub(super) struct BotShell {
    tier: usize,
    width: f32,
    composer_rows: usize,
    height_tier: usize,
    drag: Option<PaneDrag>,
    pub(super) nav_overlay: bool,
    pub(super) archived_projects: HashSet<String>,
    panel_overlay: bool,
    layout_save: Option<Task<()>>,
    pub(super) wait_cursor: Option<String>,
    pub(super) last_read: HashMap<String, usize>,
    pub(super) notices: super::notices::BotNotices,
}

const BREAKS: [f32; 4] = [640., 900., 1200., 1440.];

fn tier_for(width: f32, previous: Option<usize>) -> usize {
    let raw = BREAKS.partition_point(|b| width >= *b);
    match previous {
        Some(old) if raw > old => old.max(BREAKS.partition_point(|b| width >= *b + 24.)),
        _ => raw,
    }
}

#[derive(Clone, Copy)]
struct PaneDrag {
    side: Side,
    preferred: f32,
    collapse: bool,
    position: Point<Pixels>,
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
    Drawer,
}

struct ResizeGhost;
impl Render for ResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Workbench {
    pub(in crate::workbench) fn schedule_bot_layout_save(&mut self, cx: &mut Context<Self>) {
        self.bot_ui.shell.layout_save = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = weak.update(cx, |view, cx| {
                view.persist(view.settings.clone(), cx);
            });
        }));
        cx.notify();
    }

    fn pane_geometry(&self) -> PaneGeometry {
        let shell = &self.bot_ui.shell;
        PaneGeometry::resolve(
            shell.width,
            shell.tier,
            &self.settings.bot_layout,
            shell.drag,
            self.bot_ui.file_preview.is_some(),
        )
    }
    fn nav_mode(&self) -> u8 {
        self.pane_geometry().left_mode
    }
    fn docked(&self) -> bool {
        self.pane_geometry().docked
    }
    pub(super) fn bot_width_tier(&self, width: Pixels) -> usize {
        let shell = &self.bot_ui.shell;
        tier_for(f32::from(width), (shell.width > 0.).then_some(shell.tier))
    }
    pub(super) fn bot_panel_buttons(&self) -> (bool, bool) {
        (
            self.nav_mode() != 0 || self.bot_ui.shell.nav_overlay,
            self.docked() || self.bot_panel_is_overlay(),
        )
    }
    pub(super) fn bot_panel_is_overlay(&self) -> bool {
        self.bot_ui.shell.panel_overlay || (self.bot_ui.file_preview.is_some() && !self.docked())
    }
    pub(super) fn bot_panel_is_page(&self) -> bool {
        self.bot_panel_is_overlay() && self.bot_ui.shell.tier == 0
    }
    pub(super) fn bot_panel_can_pin(&self) -> bool {
        self.bot_panel_is_overlay() && self.pane_geometry().can_pin
    }
    pub(super) fn pin_bot_panel(&mut self, cx: &mut Context<Self>) {
        if self.bot_panel_can_pin() {
            self.settings.bot_layout.right_open[2] = Some(true);
            self.bot_ui.shell.panel_overlay = false;
            self.schedule_bot_layout_save(cx);
        }
    }
    pub(in crate::workbench) fn toggle_bot_left(&mut self, cx: &mut Context<Self>) {
        let t = self.bot_ui.shell.tier;
        if self.bot_ui.shell.nav_overlay {
            self.bot_ui.shell.nav_overlay = false;
        } else if t == 0 {
            self.close_bot_file_preview(cx);
            self.bot_ui.shell.nav_overlay = true;
            self.bot_ui.shell.panel_overlay = false;
        } else {
            let mode = self.nav_mode();
            self.settings.bot_layout.left_mode[t] = Some(if t == 1 {
                if mode == 0 { 1 } else { 0 }
            } else {
                if mode == 0 { 2 } else { 0 }
            });
            self.schedule_bot_layout_save(cx);
        }
        cx.notify();
    }

    pub(super) fn expand_bot_nav(&mut self, cx: &mut Context<Self>) {
        let tier = self.bot_ui.shell.tier;
        if tier <= 1 {
            self.close_bot_file_preview(cx);
            self.bot_ui.shell.panel_overlay = false;
            self.bot_ui.shell.nav_overlay = true;
            cx.notify();
        } else {
            self.settings.bot_layout.left_mode[tier] = Some(2);
            self.schedule_bot_layout_save(cx);
        }
    }
    pub(in crate::workbench) fn toggle_bot_right(&mut self, cx: &mut Context<Self>) {
        if self.close_bot_file_preview(cx) {
            return;
        }
        let t = self.bot_ui.shell.tier;
        if self.bot_ui.shell.panel_overlay {
            self.bot_ui.shell.panel_overlay = false;
        } else if self.docked() || t >= 3 {
            self.settings.bot_layout.right_open[t] = Some(!self.docked());
            self.schedule_bot_layout_save(cx);
        } else {
            self.bot_ui.shell.panel_overlay = true;
        }
        self.bot_ui.shell.nav_overlay = false;
        cx.notify();
    }
    pub(in crate::workbench) fn reveal_bot_panel(&mut self, cx: &mut Context<Self>) {
        self.close_bot_file_preview(cx);
        if !self.docked() && !self.bot_ui.shell.panel_overlay {
            self.toggle_bot_right(cx);
        }
    }
    pub(in crate::workbench) fn dismiss_bot_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dismiss_bot_panel_zoom() {
            cx.notify();
            return true;
        }
        if self.close_bot_file_preview(cx) {
            return true;
        }
        let shell = &mut self.bot_ui.shell;
        if !(shell.panel_overlay || shell.nav_overlay) {
            return false;
        }
        shell.panel_overlay = false;
        shell.nav_overlay = false;
        cx.notify();
        true
    }
    pub(in crate::workbench) fn bot_magnified_panel(
        &self,
        size: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.bot_panel_zoomed() {
            return None;
        }
        let width = (size.width - px(48.)).min(px(1120.));
        let height = size.height - px(96.);
        let shade = if self.settings.light {
            rgba(0x17202a4d)
        } else {
            rgba(0x04070a9e)
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .id("bot-zoom-shade")
                        .absolute()
                        .inset_0()
                        .bg(shade)
                        .occlude()
                        .on_click(cx.listener(|v, _, _, c| {
                            v.dismiss_bot_overlay(c);
                        })),
                )
                .child(
                    col()
                        .absolute()
                        .left((size.width - width) / 2.)
                        .top(px(48.))
                        .w(width)
                        .h(height)
                        .bg(p.raised)
                        .border_1()
                        .border_color(p.line_strong)
                        .rounded(px(10.))
                        .overflow_hidden()
                        .shadow_lg()
                        .occlude()
                        .child(self.bot_right_panel(
                            self.active_bot_conversation(),
                            gpui_kit::size(width, height),
                            p,
                            cx,
                        )),
                )
                .into_any_element(),
        )
    }

    fn bot_panel_rail(&self, p: Palette, cx: &Context<Self>) -> Div {
        let count = self.bot_counts().0;
        let direct = self
            .active_bot_conversation()
            .is_some_and(|r| r.direct_bot_id.is_some());
        col()
            .w(px(44.))
            .flex_shrink_0()
            .h_full()
            .bg(p.panel)
            .border_l_1()
            .border_color(p.line)
            .pt(px(6.))
            .items_center()
            .gap(px(2.))
            .children(
                [
                    ("tasks", "任务", IconName::ListChecks),
                    ("members", "成员", IconName::Users),
                    ("detail", "详情", IconName::ScanEye),
                ]
                .into_iter()
                .filter(|(key, _, _)| {
                    (*key != "detail" || self.bot_has_panel_detail())
                        && (*key != "members" || !direct)
                })
                .map(|(key, label, glyph)| {
                    let selected = self.bot_ui.file_preview.is_none()
                        && self.bot_panel_is_overlay()
                        && self.bot_panel_current_tab() == key;
                    div()
                        .relative()
                        .child(
                            icon_tool(format!("bot-rail-{key}"), glyph, label, p)
                                .w(px(34.))
                                .h(px(34.))
                                .when(selected, |b| b.bg(p.tint).text_color(p.accent))
                                .on_click(cx.listener(move |v, _, _, c| {
                                    if selected {
                                        v.toggle_bot_right(c);
                                    } else {
                                        match key {
                                            "tasks" => v.show_bot_tasks(c),
                                            "members" => v.show_bot_members(c),
                                            _ => v.show_bot_detail_tab(c),
                                        }
                                    }
                                })),
                        )
                        .when(key == "tasks" && count > 0, |e| {
                            e.child(
                                div()
                                    .absolute()
                                    .top(px(2.))
                                    .right(px(1.))
                                    .child(super::chrome::wait_badge(count, p)),
                            )
                        })
                }),
            )
    }
    fn bot_split(
        &self,
        side: Side,
        min: f32,
        max: f32,
        default: f32,
        current: f32,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let left = side == Side::Left;
        let p = Palette::new(self.settings.light);
        let name = if left {
            "左栏"
        } else if side == Side::Drawer {
            "浮层"
        } else {
            "右栏"
        };
        div()
            .id(if left {
                "bot-left-split"
            } else if side == Side::Drawer {
                "bot-drawer-split"
            } else {
                "bot-right-split"
            })
            .absolute()
            .occlude()
            .tab_index(0)
            .role(Role::Splitter)
            .aria_label(format!("调整{name}宽度"))
            .aria_value(format!("{current:.0} px"))
            .aria_orientation(Orientation::Vertical)
            .cursor_col_resize()
            .group("bot-splitter")
            .top_0()
            .bottom_0()
            .w(px(8.))
            .when(left, |e| e.right_0())
            .when(!left, |e| e.left_0())
            .tooltip(move |w, c| Tooltip::new(format!("{name} {current:.0} px")).build(w, c))
            .child(
                div()
                    .absolute()
                    .h_full()
                    .w(px(1.))
                    .when(left, |e| e.right_0())
                    .when(!left, |e| e.left_0())
                    .bg(if self.bot_ui.shell.drag.is_some_and(|d| d.side == side) {
                        p.accent
                    } else {
                        p.line
                    })
                    .group_hover("bot-splitter", |s| s.bg(p.accent)),
            )
            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    if left {
                        view.settings.bot_layout.left_width = None;
                    } else {
                        view.settings.bot_layout.right_width = None;
                    }
                    view.schedule_bot_layout_save(cx);
                }
            }))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                let step = if event.keystroke.modifiers.shift {
                    32.
                } else {
                    8.
                };
                let step = if left { step } else { -step };
                let value = match event.keystroke.key.as_str() {
                    "left" => current - step,
                    "right" => current + step,
                    "home" => min,
                    "end" => max,
                    "enter" => {
                        if left {
                            view.toggle_bot_left(cx)
                        } else {
                            view.toggle_bot_right(cx)
                        };
                        return;
                    }
                    _ => return,
                };
                if left {
                    view.settings.bot_layout.left_width = Some(value.clamp(min, max));
                } else {
                    view.settings.bot_layout.right_width = Some(value.clamp(min, max));
                }
                view.schedule_bot_layout_save(cx);
                window.prevent_default();
                cx.stop_propagation();
            }))
            .on_drag(side, |_, _, _, cx| cx.new(|_| ResizeGhost))
            .on_drag_move(
                cx.listener(move |view, event: &DragMoveEvent<Side>, window, cx| {
                    if *event.drag(cx) != side {
                        return;
                    }
                    let pos = event.event.position;
                    let rail = if side == Side::Drawer && view.pane_geometry().rail {
                        44.
                    } else {
                        0.
                    };
                    let raw = if left {
                        f32::from(pos.x)
                    } else {
                        f32::from(window.viewport_size().width - pos.x) - rail
                    };
                    let collapse = match side {
                        Side::Left => raw < 168.,
                        Side::Right => raw < 240.,
                        Side::Drawer => false,
                    };
                    let preferred = if (raw - default).abs() <= 8. {
                        default
                    } else {
                        raw.clamp(min, max)
                    };
                    view.bot_ui.shell.drag = Some(PaneDrag {
                        side,
                        preferred,
                        collapse,
                        position: pos,
                    });
                    cx.notify();
                }),
            )
    }
    fn finish_bot_pane_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.bot_ui.shell.drag.take() else {
            return;
        };
        let tier = self.bot_ui.shell.tier;
        if drag.side == Side::Right && drag.collapse && self.close_bot_file_preview(cx) {
            return;
        }
        match (drag.side, drag.collapse) {
            (Side::Left, true) => self.settings.bot_layout.left_mode[tier] = Some(1),
            (Side::Right, true) => self.settings.bot_layout.right_open[tier] = Some(false),
            (Side::Left, false) => self.settings.bot_layout.left_width = Some(drag.preferred),
            _ => self.settings.bot_layout.right_width = Some(drag.preferred),
        }
        self.schedule_bot_layout_save(cx);
    }
    pub(in crate::workbench) fn render_bot_workspace(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.active_bot_conversation().is_none() {
            self.close_bot_file_preview(cx);
            self.bot_ui.active = self.latest_bot_project_thread();
        }
        self.sync_bot_flow_tick(cx);
        let viewport = window.viewport_size();
        let (w, h) = (f32::from(viewport.width), f32::from(viewport.height));
        self.sync_bot_flow_inputs(h, window, cx);
        let shell = &mut self.bot_ui.shell;
        let raw_height = [600., 760.].partition_point(|v| h >= *v);
        let height_tier = if shell.width > 0. && raw_height > shell.height_tier {
            shell
                .height_tier
                .max([600., 760.].partition_point(|v| h >= *v + 24.))
        } else {
            raw_height
        };
        shell.height_tier = height_tier;
        let rows = [4, 6, 8][height_tier];
        if rows != shell.composer_rows {
            shell.composer_rows = rows;
            self.bot_ui
                .composer
                .update(cx, |input, cx| input.set_auto_grow(1, rows, cx));
        }
        let tier = tier_for(w, (shell.width > 0.).then_some(shell.tier));
        if tier != shell.tier {
            shell.nav_overlay = false;
            shell.panel_overlay = false;
            shell.drag = None;
        }
        shell.tier = tier;
        shell.width = w;
        let geometry = self.pane_geometry();
        let nav_mode = geometry.left_mode;
        let left = geometry.left_space();
        let docked = geometry.docked;
        let rail = geometry.rail;
        let rail_width = if rail { 44. } else { 0. };
        let default_left = if tier == 4 { 256. } else { 232. };
        let default_right = layout::default_panel_width(tier, self.bot_ui.file_preview.is_some());
        let default_drawer = if tier == 1 {
            380_f32.min(w - 56.)
        } else {
            default_right
        };
        let pane_width = if docked {
            geometry.panel_width
        } else if tier == 0 {
            w
        } else {
            self.bot_ui
                .shell
                .drag
                .filter(|d| d.side == Side::Drawer)
                .map(|d| d.preferred)
                .or(self.settings.bot_layout.right_width)
                .unwrap_or(default_drawer)
                .clamp(280., (w - 56.).max(280.))
        };
        let nav_overlay = self.bot_ui.shell.nav_overlay;
        let panel_overlay = self.bot_panel_is_overlay();
        let render_panel = || {
            self.bot_right_panel(
                self.active_bot_conversation(),
                size(px(pane_width), px(h - 40.)),
                p,
                cx,
            )
        };
        let draw_nav = |width, rail| self.bot_navigation(width, rail, h, p, cx);
        let mut page = row()
            .relative()
            .items_stretch()
            .size_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden();
        let zoomed = self.bot_panel_zoomed();
        let shade = if self.settings.light {
            rgba(0x17202a4d)
        } else {
            rgba(0x04070a9e)
        };
        page = page
            .capture_any_mouse_up(cx.listener(|v, _, _, c| v.finish_bot_pane_drag(c)))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _, _, c| v.finish_bot_pane_drag(c)),
            );
        if left > 0. {
            let nav = draw_nav(left - 1., nav_mode == 1);
            page = page.child(
                div()
                    .relative()
                    .w(px(left))
                    .bg(p.line)
                    .h_full()
                    .flex_shrink_0()
                    .child(nav)
                    .when(nav_mode == 2, |n| {
                        n.child(self.bot_split(
                            Side::Left,
                            200.,
                            geometry.nav_max,
                            default_left,
                            left - 1.,
                            cx,
                        ))
                    }),
            );
        }
        let reserved = geometry.right_space();
        let flow_size = size(px((w - left - reserved).max(1.)), px((h - 40.).max(1.)));
        if let Some(graph) = self.bot_expanded_graph(flow_size, p, cx) {
            page = page.child(graph);
        } else {
            page = page.child(self.bot_flow(nav_mode == 0, docked, flow_size.width, p, window, cx));
        }
        if docked {
            page = page.child(
                col()
                    .relative()
                    .w(px(pane_width + 1.))
                    .pl(px(1.))
                    .bg(p.line)
                    .h_full()
                    .flex_shrink_0()
                    .when(!zoomed, |el| el.child(render_panel()))
                    .child(self.bot_split(
                        Side::Right,
                        300.,
                        geometry.panel_max,
                        default_right,
                        pane_width,
                        cx,
                    )),
            );
        } else if rail {
            page = page.child(self.bot_panel_rail(p, cx));
        }
        if nav_overlay || panel_overlay {
            page = page.child(
                div()
                    .id("bot-scrim")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right(px(if panel_overlay { rail_width } else { 0. }))
                    .bg(shade)
                    .occlude()
                    .on_click(cx.listener(|v, _, _, c| {
                        v.dismiss_bot_overlay(c);
                    })),
            );
        }
        if nav_overlay {
            page = page.child(
                draw_nav(
                    if tier == 0 {
                        300_f32.min(w - 48.)
                    } else {
                        256.
                    },
                    false,
                )
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .shadow_lg()
                .occlude(),
            );
        } else if panel_overlay {
            page = page.child(
                col()
                    .absolute()
                    .right(px(rail_width))
                    .top_0()
                    .bottom_0()
                    .w(px(pane_width))
                    .bg(p.panel)
                    .shadow_lg()
                    .occlude()
                    .when(!zoomed, |el| el.child(render_panel()))
                    .when(tier > 0, |el| {
                        el.child(self.bot_split(
                            Side::Drawer,
                            280.,
                            w - 56.,
                            default_drawer,
                            pane_width,
                            cx,
                        ))
                    }),
            );
        }
        if let Some(drag) = self.bot_ui.shell.drag {
            let hint = if drag.collapse {
                if drag.side == Side::Left {
                    "松手收成头像栏".into()
                } else {
                    "松手收起右栏".into()
                }
            } else {
                format!(
                    "{} {:.0} px",
                    match drag.side {
                        Side::Left => "左栏",
                        Side::Right => "右栏",
                        Side::Drawer => "浮层",
                    },
                    drag.preferred
                )
            };
            page = page.child(
                div()
                    .absolute()
                    .left((drag.position.x + px(14.)).min(px(w - 120.)))
                    .top((drag.position.y - px(18.)).clamp(px(0.), px(h - 70.)))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(5.))
                    .bg(p.raised)
                    .text_color(p.ink)
                    .text_size(ui_text(11.5))
                    .shadow_md()
                    .child(hint),
            );
        }
        page.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::tier_for;
    #[test]
    fn narrower_tiers_apply_immediately_and_expansion_observes_hysteresis() {
        assert_eq!(tier_for(1200., None), 3);
        assert_eq!(tier_for(1199., Some(3)), 2);
        assert_eq!(tier_for(1223., Some(2)), 2);
        assert_eq!(tier_for(1224., Some(2)), 3);
        assert_eq!(tier_for(500., Some(4)), 0);
    }
}
