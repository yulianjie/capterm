use gpui_kit::assets::IconName;
use gpui_kit::component::radio::{Radio, RadioGroup};

use super::ui::{Palette, app_logo, col, icon, primary, row, ui_text};
use super::*;

impl Workbench {
    pub(super) fn open_startup_workspace(
        &mut self,
        mode: StartupMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match mode {
            StartupMode::Bot => self.set_bot_mode(true, window, cx),
            StartupMode::Terminal => self.restore_bot_badge(cx),
        }
        self.restore_on_open(window, cx);
    }

    fn confirm_startup_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mode) = self.startup_choice else {
            return;
        };
        let mut settings = self.settings.clone();
        settings.startup_mode = Some(mode);
        if self.persist(settings, cx) {
            self.startup_choice = None;
            self.startup_error = None;
            self.open_startup_workspace(mode, window, cx);
        } else {
            self.startup_error = Some(self.notice.clone());
        }
    }

    pub(super) fn render_startup(
        &self,
        selected: StartupMode,
        p: Palette,
        font: SharedString,
        cx: &Context<Self>,
    ) -> Div {
        let selected_index = StartupMode::OPTIONS
            .iter()
            .position(|mode| *mode == selected);
        col()
            .size_full()
            .font_family(font)
            .text_base()
            .text_color(p.ink)
            .bg(p.app)
            .child(
                TitleBar::new()
                    .h(px(40.))
                    .bg(p.app)
                    .border_color(p.line)
                    .child(
                        row().gap(px(9.)).flex_1().child(app_logo()).child(
                            div()
                                .text_size(ui_text(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("CapTerm"),
                        ),
                    ),
            )
            .child(
                col()
                    .id("startup-content")
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .p(px(16.))
                    .overflow_y_scroll()
                    .child(div().flex_1().min_h_0())
                    .child(
                        col()
                            .w_full()
                            .max_w(px(456.))
                            .flex_shrink_0()
                            .gap(px(16.))
                            .p(px(22.))
                            .border_1()
                            .border_color(p.line)
                            .rounded(px(10.))
                            .bg(p.panel)
                            .child(
                                div()
                                    .text_size(ui_text(20.))
                                    .line_height(ui_text(28.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("选择启动模式"),
                            )
                            .child(
                                RadioGroup::vertical("startup-options")
                                    .w_full()
                                    .gap(px(8.))
                                    .selected_index(selected_index)
                                    .children(
                                        StartupMode::OPTIONS
                                            .map(|mode| startup_option(mode, mode == selected, p)),
                                    )
                                    .on_change(cx.listener(|view, index: &usize, _, cx| {
                                        if let Some(mode) = StartupMode::OPTIONS.get(*index) {
                                            view.startup_choice = Some(*mode);
                                            view.startup_error = None;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .children(self.startup_error.as_ref().map(|error| {
                                div()
                                    .text_size(ui_text(12.))
                                    .text_color(p.danger)
                                    .child(error.clone())
                            }))
                            .child(
                                row()
                                    .justify_between()
                                    .gap(px(12.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(ui_text(12.))
                                            .text_color(p.muted)
                                            .child("以后可在「设置 → 外观」修改。"),
                                    )
                                    .child(
                                        primary("confirm-startup-mode", "继续", p)
                                            .min_w(px(72.))
                                            .flex_shrink_0()
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.confirm_startup_mode(window, cx)
                                            })),
                                    ),
                            ),
                    )
                    .child(div().flex_1().min_h_0()),
            )
    }
}

fn startup_option(mode: StartupMode, selected: bool, p: Palette) -> Radio {
    let (id, glyph, detail) = match mode {
        StartupMode::Bot => (
            "startup-bot",
            IconName::Bot,
            "与主助手对话、派工并查看任务进度。",
        ),
        StartupMode::Terminal => (
            "startup-terminal",
            IconName::SquareTerminal,
            "打开本地终端，或管理 SSH 会话与文件。",
        ),
    };
    Radio::new(id)
        .accessibility_label(mode.label())
        .w_full()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(if selected { p.accent } else { p.line_strong })
        .bg(if selected { p.tint } else { p.raised })
        .child(
            row()
                .w_full()
                .gap(px(10.))
                .child(
                    row()
                        .size(px(30.))
                        .flex_shrink_0()
                        .justify_center()
                        .rounded(px(6.))
                        .bg(p.tint)
                        .child(icon(glyph, 15., p.accent)),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(ui_text(13.))
                                .line_height(ui_text(19.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(mode.label()),
                        )
                        .child(
                            div()
                                .text_size(ui_text(12.))
                                .line_height(ui_text(18.))
                                .text_color(p.muted)
                                .child(detail),
                        ),
                ),
        )
}
