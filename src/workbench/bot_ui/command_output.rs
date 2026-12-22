use super::*;
use crate::bot::CommandResult;

impl Workbench {
    pub(super) fn bot_command_row(
        &self,
        scope: &str,
        run: &BotRun,
        event: &BotActivity,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        // The three-line preview and the expanded history use different row
        // indices. Anchor disclosure to the command in the original run.
        let index = run
            .activity
            .iter()
            .position(|e| std::ptr::eq(e, event))
            .unwrap();
        let id = format!("{scope}-cmd-{}-{index}-{}", run.id, event.at);
        let scroll = self.bot_ui.expanded_commands.get(&id);
        let open = scroll.is_some();
        let toggle = id.clone();
        let command = flow::flow_activity_text(event);
        let result = event.command_result.as_ref();
        let running = run.status.is_running() && event.running == Some(true);
        let failed = result.is_some_and(|r| r.failed);
        let (status, color) = if running {
            (
                format!("运行中 {}", flow::flow_elapsed(event.at, None)),
                p.accent,
            )
        } else if failed {
            ("命令执行失败".to_owned(), p.danger)
        } else if let Some(seconds) = event.duration_seconds {
            let time = if seconds < 1. {
                format!("{seconds:.1} 秒")
            } else {
                flow::flow_long_duration(seconds as u64)
            };
            (format!("已运行 {time}"), p.muted)
        } else {
            (
                if result.is_some() {
                    "已运行"
                } else {
                    "命令"
                }
                .into(),
                p.muted,
            )
        };
        let header = row()
            .id(format!("{id}-toggle"))
            .cursor_pointer()
            .w_full()
            .min_h(px(26.))
            .rounded(px(4.))
            .px(px(4.))
            .gap(px(6.))
            .hover(|style| style.bg(p.hover))
            .tooltip(bot_text_tooltip(if open {
                "收起命令输出"
            } else {
                "查看命令和输出"
            }))
            .on_click(cx.listener(move |view, event, window, cx| {
                if !selecting_bot_text(event, window, cx) {
                    let expanded = &mut view.bot_ui.expanded_commands;
                    if expanded.remove(&toggle).is_none() {
                        expanded.insert(toggle.clone(), ScrollHandle::new());
                    }
                    cx.notify();
                }
            }))
            .child(bot_state_icon(
                if running {
                    IconName::LoaderCircle
                } else {
                    IconName::Terminal
                },
                13.,
                color,
            ))
            .child(muted(status, p).text_color(color).flex_shrink_0())
            .child(copyable_display_text(
                format!("{id}-command"),
                "复制命令",
                command.lines().next().unwrap_or_default().to_owned(),
                command.to_owned(),
                |text| {
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(ui_text(12.))
                        .text_color(p.muted)
                        .child(text)
                },
            ))
            .child(muted("输出", p).flex_shrink_0())
            .child(icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                12.,
                p.dim,
            ));
        col()
            .flex_1()
            .min_w_0()
            .child(header)
            .when_some(scroll, |body, scroll| {
                body.child(command_detail(&id, command, result, running, scroll, p, cx))
            })
    }
}

fn command_detail(
    id: &str,
    command: &str,
    result: Option<&CommandResult>,
    running: bool,
    scroll: &ScrollHandle,
    p: Palette,
    cx: &Context<Workbench>,
) -> Div {
    let output = result.map_or("", |r| r.output.as_str());
    let label = match result.and_then(|r| r.exit_code) {
        Some(code) => format!("输出 · 退出码 {code}"),
        None => "输出".into(),
    };
    let mono = Theme::global(cx).mono_font_family.clone();
    let block = |text| {
        div()
            .min_w_0()
            .w_full()
            .flex_shrink_0()
            .font_family(mono.clone())
            .text_size(ui_text(12.))
            .line_height(ui_text(18.))
            .text_color(p.ink)
            .whitespace_normal()
            .child(text)
    };
    col()
        .flex_shrink_0()
        .mx(px(4.))
        .mb(px(5.))
        .px(px(10.))
        .py(px(7.))
        .gap(px(4.))
        .rounded(px(6.))
        .bg(p.tint)
        .child(copyable_text(
            format!("{id}-full"),
            "复制命令",
            command.to_owned(),
            block,
        ))
        .child(
            row()
                .border_t_1()
                .border_color(p.line)
                .pt(px(4.))
                .justify_between()
                .child(
                    muted(label, p).when(result.is_some_and(|r| r.failed), |el| {
                        el.text_color(p.danger)
                    }),
                )
                .when(!output.is_empty(), |line| {
                    let copy = output.to_owned();
                    line.child(
                        icon_tool(format!("{id}-copy"), IconName::Copy, "复制命令输出", p)
                            .size(px(22.))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            }),
                    )
                }),
        )
        .child(if output.is_empty() {
            muted(
                if running {
                    "等待输出…"
                } else if result.is_some() {
                    "无输出"
                } else {
                    "这条记录未保存输出"
                },
                p,
            )
            .into_any_element()
        } else {
            let inner = scroll.clone();
            div()
                .relative()
                .on_scroll(move |event, window, cx| {
                    // GPUI has already applied the wheel delta to the inner
                    // scroll handle. Bubble only when it was at that edge.
                    let dy = event.delta.pixel_delta(window.line_height()).y;
                    let before = inner.offset().y - dy;
                    if dy < px(0.) && before > -inner.max_offset().y
                        || dy > px(0.) && before < px(0.)
                    {
                        cx.stop_propagation();
                    }
                })
                .child(
                    div()
                        .id(format!("{id}-scroll"))
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .pr(px(10.))
                        .child(copyable_text(
                            format!("{id}-output"),
                            "复制命令输出",
                            output.to_owned(),
                            block,
                        )),
                )
                .child(Scrollbar::vertical(scroll).mode(ScrollbarMode::Always))
                .into_any_element()
        })
}
