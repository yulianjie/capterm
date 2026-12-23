use gpui_kit::assets::IconName;
use gpui_kit::component::Disableable;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Input, Layout, Phase, VncViewer};
use crate::workbench::ui::{Palette, col, icon_tool, row, tool, ui_text};
use crate::workbench::{Drawer, Tab, Workbench};

pub(in crate::workbench) struct Fullscreen {
    tab: u64,
    restore_window: bool,
    native_active: bool,
    show_exit: bool,
}

impl Workbench {
    pub(in crate::workbench) fn toggle_vnc_fullscreen(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vnc_fullscreen.is_some() {
            self.exit_vnc_fullscreen(window, cx);
            return;
        }
        let Some(tab) = self.active_tab().filter(|tab| {
            tab.id == id
                && tab.phase == Phase::Connected
                && tab.vnc().is_some()
                && self.active_file_editor.is_none()
                && !self.bot_mode
        }) else {
            return;
        };
        self.focus_tab(tab, window, cx);
        if self.drawer != Some(Drawer::Files) {
            self.drawer = None;
        }
        self.notifications_open = false;
        let active = window.is_fullscreen();
        self.vnc_fullscreen = Some(Fullscreen {
            tab: id,
            restore_window: !active,
            native_active: active,
            show_exit: false,
        });
        if !active {
            window.toggle_fullscreen();
        }
        cx.notify();
    }

    pub(in crate::workbench) fn exit_vnc_fullscreen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.vnc_fullscreen.take() {
            if state.restore_window && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            cx.notify();
        }
    }

    pub(in crate::workbench) fn fullscreen_viewer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<VncViewer>> {
        let state = self.vnc_fullscreen.as_mut()?;
        // Native fullscreen is asynchronous. Respect an OS-initiated exit once
        // the window manager has actually entered fullscreen.
        let active = window.is_fullscreen();
        let exited = state.native_active && !active;
        state.native_active |= active;
        let id = state.tab;
        if !exited
            && !self.bot_mode
            && self.active_file_editor.is_none()
            && let Some(viewer) = self
                .active_tab()
                .filter(|tab| tab.id == id && tab.phase == Phase::Connected)
                .and_then(Tab::vnc)
        {
            return Some(viewer.clone());
        }
        self.exit_vnc_fullscreen(window, cx);
        None
    }

    pub(in crate::workbench) fn render_fullscreen_vnc(
        &self,
        viewer: Entity<VncViewer>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let show_exit = self
            .vnc_fullscreen
            .as_ref()
            .is_some_and(|state| state.show_exit);
        col().relative().size_full().bg(p.base).child(viewer).child(
            row()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .justify_center()
                .child(
                    row()
                        .id("vnc-fullscreen-edge")
                        .occlude()
                        .justify_center()
                        .w(px(144.))
                        .h(px(if show_exit { 32. } else { 5. }))
                        .bg(if show_exit {
                            p.panel
                        } else {
                            p.muted.opacity(0.5)
                        })
                        .rounded_b_md()
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if let Some(state) = this.vnc_fullscreen.as_mut() {
                                state.show_exit = *hovered;
                                cx.notify();
                            }
                        }))
                        .when(show_exit, |el| {
                            el.child(
                                tool(
                                    "vnc-exit-fullscreen",
                                    "退出全屏  F11",
                                    "退出全屏（Esc 或 F11）",
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.exit_vnc_fullscreen(window, cx),
                                )),
                            )
                        }),
                ),
        )
    }

    pub(in crate::workbench) fn vnc_toolbar(
        &self,
        viewer: &Entity<VncViewer>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let state = viewer.read(cx);
        let enabled = state.phase == Phase::Connected;
        let clipboard = state.share_clipboard;
        let resize = viewer.clone();
        let share = viewer.clone();
        let disconnect = viewer.clone();
        row()
            .gap(px(2.))
            .flex_shrink_0()
            .when_some(state.desktop, |el, (w, h)| {
                el.child(
                    div()
                        .text_color(p.muted)
                        .text_size(ui_text(11.))
                        .child(format!("{w}×{h}")),
                )
            })
            .child(
                icon_tool("vnc-resolution", IconName::Monitor, "远程分辨率", p)
                    .disabled(!enabled)
                    .dropdown_menu(move |mut menu, _, cx| {
                        let state = resize.read(cx);
                        let can_resize = matches!(state.layout, Layout::Single(_));
                        menu = menu.label(match state.layout {
                            Layout::Single(_) => "远程分辨率",
                            Layout::Fixed => "服务端不支持调整，仅等比缩放",
                            Layout::Multiple => "多屏桌面仅等比缩放",
                        });
                        let viewer = resize.clone();
                        menu = menu.item(
                            PopupMenuItem::new("自适应窗口")
                                .checked(state.auto_resize || !can_resize)
                                .disabled(!can_resize || state.auto_resize)
                                .on_click(move |_, window, cx| {
                                    viewer.update(cx, |viewer, cx| {
                                        viewer.focus(window, cx);
                                        viewer.select_resolution(None, cx);
                                    })
                                }),
                        );
                        let mut sizes = vec![
                            ("1080p", 1920, 1080),
                            ("2K", 2560, 1440),
                            ("4K", 3840, 2160),
                        ];
                        if let Some((w, h)) = state.original_size
                            && !sizes.iter().any(|&(_, x, y)| (x, y) == (w, h))
                        {
                            sizes.insert(0, ("初始", w, h));
                        }
                        for (label, width, height) in sizes {
                            let selected = can_resize
                                && !state.auto_resize
                                && state.desktop == Some((width, height));
                            let viewer = resize.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("{label} · {width} × {height}"))
                                    .checked(selected)
                                    .disabled(selected || !can_resize)
                                    .on_click(move |_, window, cx| {
                                        viewer.update(cx, |viewer, cx| {
                                            viewer.focus(window, cx);
                                            viewer.select_resolution(Some((width, height)), cx);
                                        })
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                icon_tool(
                    "vnc-clipboard",
                    if clipboard {
                        IconName::Clipboard
                    } else {
                        IconName::ClipboardX
                    },
                    "共享文本剪贴板",
                    p,
                )
                .disabled(!enabled)
                .dropdown_menu(move |menu, _, cx| {
                    let enabled = share.read(cx).share_clipboard;
                    let toggle = share.clone();
                    let send = share.clone();
                    menu.item(
                        PopupMenuItem::new("共享文本剪贴板")
                            .checked(enabled)
                            .on_click(move |_, window, cx| {
                                toggle.update(cx, |viewer, cx| {
                                    viewer.share_clipboard = !viewer.share_clipboard;
                                    viewer.send_control(
                                        Input::ResetClipboard {
                                            enabled: viewer.share_clipboard,
                                        },
                                        cx,
                                    );
                                    viewer.focus(window, cx);
                                    cx.emit(super::ViewerEvent::Changed);
                                })
                            }),
                    )
                    .item(
                        PopupMenuItem::new("发送本地剪贴板到远程")
                            .disabled(!enabled)
                            .on_click(move |_, window, cx| {
                                send.update(cx, |viewer, cx| {
                                    viewer.focus(window, cx);
                                    if viewer.share_clipboard && viewer.send_clipboard(cx) {
                                        viewer.show_notice("已发送本地剪贴板文本", cx);
                                    }
                                })
                            }),
                    )
                }),
            )
            .child(
                icon_tool("vnc-fullscreen", IconName::Expand, "VNC 全屏（F11）", p)
                    .disabled(!enabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(id) = this.active {
                            this.toggle_vnc_fullscreen(id, window, cx);
                        }
                    })),
            )
            .child(
                icon_tool("disconnect-vnc", IconName::X, "断开 VNC 连接", p).on_click(
                    move |_, _, cx| disconnect.update(cx, |viewer, cx| viewer.disconnect(cx)),
                ),
            )
    }
}
