use super::ui::{Palette, app_logo, chrome_icon_tool, icon, row, ui_text};
use super::{FilePanel, Workbench};
use crate::shortcuts::ShortcutAction;
use gpui_kit::assets::IconName;
#[cfg(not(target_os = "windows"))]
use gpui_kit::component::TitleBar;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;

pub(super) fn wait_badge(count: usize, p: Palette) -> Div {
    let (bg, fg) = if p.base.l > 0.5 {
        (rgb(0xc98500).into(), rgb(0xffffff))
    } else {
        (p.warn, rgb(0x1d1400))
    };
    row()
        .h(px(16.))
        .min_w(px(16.))
        .px(px(4.))
        .justify_center()
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(ui_text(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .child(count.to_string())
}

impl Workbench {
    fn titlebar_identity(&self, width: Pixels, p: Palette, cx: &Context<Self>) -> Div {
        row()
            .gap(px(9.))
            .child(app_logo())
            // Leave room for the mode labels and pending count at larger UI font sizes.
            .when(width >= px(700.), |brand| {
                brand.child(
                    div()
                        .flex_shrink_0()
                        .text_size(ui_text(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.ink)
                        .child("CapTerm"),
                )
            })
            .child(div().ml(px(6.)).flex_shrink_0().child(self.mode_switch(
                width < px(640.),
                p,
                cx,
            )))
    }

    fn mode_switch(&self, compact: bool, p: Palette, cx: &Context<Self>) -> impl IntoElement {
        let bot_view = self.bot_mode;
        let (waiting, working) = if bot_view { (0, 0) } else { self.bot_counts() };
        row()
            .id("workbench-mode")
            .occlude()
            .flex_shrink_0()
            .rounded(px(6.))
            .bg(p.hover)
            .p(px(2.))
            .gap(px(2.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(
                [
                    (false, "终端", IconName::SquareTerminal),
                    (true, "Bot", IconName::Bot),
                ]
                .into_iter()
                .map(|(bot, label, glyph)| {
                    let selected = bot == bot_view;
                    Button::new(if bot { "mode-bot" } else { "mode-terminal" })
                        .ghost()
                        .p_0()
                        .px(px(if compact { 8. } else { 12. }))
                        .h(px(24.))
                        .min_w(px(if compact { 30. } else { 50. }))
                        .rounded(px(4.))
                        .accessibility_label(format!("{label}模式"))
                        .tooltip(if bot && waiting + working > 0 {
                            format!("{working} 位助手工作中 · {waiting} 项等待你")
                        } else {
                            self.settings
                                .shortcuts
                                .with_label(ShortcutAction::ToggleBot, label)
                        })
                        .when(selected, |b| {
                            b.bg(p.raised).border_1().border_color(p.line).shadow_sm()
                        })
                        .child(
                            row()
                                .justify_center()
                                .gap(px(5.))
                                .child(icon(glyph, 14., if selected { p.ink } else { p.muted }))
                                .when(!compact, |r| {
                                    r.child(
                                        div()
                                            .text_size(ui_text(12.))
                                            .text_color(if selected { p.ink } else { p.muted })
                                            .child(label),
                                    )
                                })
                                .when(bot && waiting > 0, |r| r.child(wait_badge(waiting, p)))
                                .when(bot && waiting == 0 && working > 0, |r| {
                                    r.child(div().size(px(6.)).rounded_full().bg(p.accent))
                                }),
                        )
                        .on_click(cx.listener(move |v, _, w, c| v.set_bot_mode(bot, w, c)))
                }),
            )
    }

    fn open_titlebar_palette(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bot_mode {
            self.bot_palette(window, cx);
        } else {
            self.command_palette(window, cx);
        }
    }

    fn titlebar_search(&self, width: Pixels, p: Palette, cx: &Context<Self>) -> impl IntoElement {
        let label = if self.bot_mode {
            "搜索会话、助手、任务和消息"
        } else {
            "搜索会话、命令，或输入 user@host / telnet://host"
        };
        let icon_only = width < px(900.);
        row()
            .id("command-palette-trigger")
            .occlude()
            .h(px(28.))
            .gap(px(8.))
            .when(icon_only, |r| r.w(px(28.)).flex_shrink_0().justify_center())
            .when(!icon_only, |r| {
                r.w(px(460.)).flex_shrink(1.).pl(px(10.)).pr(px(4.))
            })
            .border_1()
            .border_color(p.line)
            .rounded(px(6.))
            .bg(p.input)
            .hover(|s| s.border_color(p.line_strong))
            .tab_index(0)
            .role(Role::Button)
            .aria_label(label)
            .cursor_pointer()
            .tooltip(move |w, c| Tooltip::new(label).build(w, c))
            .child(icon(IconName::Search, 14., p.dim))
            .when(!icon_only, |r| {
                r.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_text(12.5))
                        .text_color(p.dim)
                        .child(label),
                )
            })
            .when(width >= px(1200.), |r| {
                r.child(
                    row().gap(px(3.)).children(
                        self.settings
                            .shortcuts
                            .label(ShortcutAction::Palette)
                            .split('+')
                            .map(|s| {
                                div()
                                    .h(px(19.))
                                    .px(px(5.))
                                    .border_1()
                                    .border_b_2()
                                    .border_color(p.line_strong)
                                    .rounded(px(4.))
                                    .bg(p.raised)
                                    .text_size(ui_text(10.5))
                                    .line_height(px(16.))
                                    .text_color(p.muted)
                                    .child(s.to_owned())
                            }),
                    ),
                )
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, c| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    v.open_titlebar_palette(w, c);
                    w.prevent_default();
                    c.stop_propagation();
                }
            }))
            .on_click(cx.listener(|v, _, w, c| v.open_titlebar_palette(w, c)))
    }

    fn titlebar_actions(&self, p: Palette, cx: &Context<Self>) -> impl IntoElement {
        let (left_on, right_on) = if self.bot_mode {
            let (left, right) = self.bot_panel_buttons();
            (Some(left), right)
        } else {
            let left = match self.file_panel() {
                FilePanel::Unavailable => None,
                FilePanel::Closed => Some(false),
                FilePanel::Docked | FilePanel::Drawer => Some(true),
            };
            (left, self.right_visible)
        };
        let shortcuts = &self.settings.shortcuts;
        let notice = div()
            .relative()
            .child(
                chrome_icon_tool("open-notifications", IconName::Bell, "通知", p).on_click(
                    cx.listener(|v, _, _, c| {
                        v.notifications_open = !v.notifications_open;
                        c.notify();
                    }),
                ),
            )
            .when(self.notifications.iter().any(|n| !n.read), |e| {
                e.child(
                    div()
                        .absolute()
                        .right(px(5.))
                        .top(px(5.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(p.accent),
                )
            });
        row()
            .id("titlebar-actions")
            .occlude()
            .gap(px(2.))
            .pr(px(12.))
            .flex_shrink_0()
            .when_some(left_on, |actions, open| {
                let label = if self.bot_mode {
                    "导航栏"
                } else {
                    "文件面板"
                };
                let action = if open { "收起" } else { "展开" };
                actions.child(
                    chrome_icon_tool(
                        "titlebar-left",
                        IconName::PanelLeft,
                        shortcuts
                            .with_label(ShortcutAction::ToggleFiles, &format!("{action}{label}")),
                        p,
                    )
                    .when(open, |b| b.text_color(p.accent))
                    .on_click(cx.listener(|v, _, _, c| {
                        if v.bot_mode {
                            v.toggle_bot_left(c)
                        } else {
                            v.toggle_left(c)
                        }
                    })),
                )
            })
            .child(
                chrome_icon_tool(
                    "titlebar-right",
                    IconName::PanelRight,
                    shortcuts.with_label(
                        ShortcutAction::ToggleSessions,
                        if self.bot_mode {
                            "右栏"
                        } else {
                            "会话与监控"
                        },
                    ),
                    p,
                )
                .when(right_on, |b| b.text_color(p.accent))
                .on_click(cx.listener(|v, _, _, c| {
                    if v.bot_mode {
                        v.toggle_bot_right(c)
                    } else {
                        v.toggle_right(c)
                    }
                })),
            )
            .child(div().mx(px(4.)).w(px(1.)).h(px(16.)).bg(p.line_strong))
            .child(
                chrome_icon_tool(
                    "theme-toggle",
                    if self.settings.light {
                        IconName::Moon
                    } else {
                        IconName::Sun
                    },
                    shortcuts.with_label(ShortcutAction::ToggleTheme, "切换主题"),
                    p,
                )
                .on_click(cx.listener(|v, _, w, c| v.toggle_theme(w, c))),
            )
            .child(notice)
            .child(
                chrome_icon_tool(
                    "open-settings",
                    IconName::Settings,
                    shortcuts.with_label(ShortcutAction::OpenSettings, "设置"),
                    p,
                )
                .on_click(cx.listener(|v, _, w, c| v.settings_dialog(w, c))),
            )
    }

    pub(super) fn title_bar(&self, p: Palette, window: &Window, cx: &Context<Self>) -> AnyElement {
        let width = window.viewport_size().width;
        let controls = self.titlebar_actions(p, cx);
        #[cfg(target_os = "windows")]
        let caption_width = px(if width < px(640.) { 40. } else { 46. });
        #[cfg(target_os = "windows")]
        let controls = row().h_full().flex_shrink_0().child(controls).children(
            [
                (WindowControlArea::Min, IconName::Minus, "最小化"),
                (
                    WindowControlArea::Max,
                    if window.is_maximized() {
                        IconName::WindowRestore
                    } else {
                        IconName::Square
                    },
                    if window.is_maximized() {
                        "还原"
                    } else {
                        "最大化"
                    },
                ),
                (WindowControlArea::Close, IconName::X, "关闭"),
            ]
            .into_iter()
            .map(|(area, glyph, label)| {
                let close = matches!(area, WindowControlArea::Close);
                row()
                    .id(format!("window-{label}"))
                    .occlude()
                    .window_control_area(area)
                    .h_full()
                    .w(caption_width)
                    .flex_shrink_0()
                    .justify_center()
                    .aria_label(label)
                    .text_color(p.muted)
                    .hover(move |s| {
                        if close {
                            s.bg(rgb(0xc42b1c)).text_color(gpui_kit::white())
                        } else {
                            s.bg(p.hover).text_color(p.ink)
                        }
                    })
                    .child(gpui_kit::component::Icon::new(glyph).size(px(14.)))
            }),
        );

        let content = row()
            .h_full()
            .flex_1()
            .gap(px(12.))
            .child(
                self.titlebar_identity(width, p, cx)
                    .flex_1()
                    .when(width < px(1200.), |r| r.flex_basis(auto()).flex_shrink_0()),
            )
            .child(self.titlebar_search(width, p, cx))
            .child(
                row()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .when(width < px(1200.), |r| r.flex_basis(auto()).flex_shrink_0())
                    .justify_end()
                    .child(controls),
            );
        #[cfg(target_os = "windows")]
        return row()
            .id("workbench-title-bar")
            .h(px(40.))
            .w_full()
            .pl(px(12.))
            .flex_shrink_0()
            .relative()
            .border_b_1()
            .border_color(p.line)
            .bg(p.app)
            // GPUI evaluates registered caption regions in insertion order. Keep
            // the drag surface disjoint from Windows' three caption targets.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right(caption_width * 3.)
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(content)
            .into_any_element();
        #[cfg(not(target_os = "windows"))]
        TitleBar::new()
            .h(px(40.))
            .bg(p.app)
            .border_color(p.line)
            .child(content)
            .into_any_element()
    }
}
