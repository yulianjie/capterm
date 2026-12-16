use super::*;
use crate::bot::board::TaskQuestion;
use crate::bot::conversation::TurnEventKind;

impl Workbench {
    pub(super) fn bot_inline_activity(
        &self,
        run: &BotRun,
        index: usize,
        entries: Vec<&BotActivity>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let key = format!("run-{}-inline-activity-{index}", run.id);
        let open = self.flow_pref(&key, false);
        let running =
            run.status.is_running() && entries.iter().any(|event| event.running == Some(true));
        let commands = entries
            .iter()
            .filter(|event| flow_activity_kind(event) == ActivityKind::Command)
            .count();
        let files = entries
            .iter()
            .filter(|event| flow_activity_kind(event) == ActivityKind::File)
            .count();
        let tools = entries.len() - commands - files;
        let summary = [
            (
                commands,
                if running {
                    "条命令（执行中）"
                } else {
                    "条命令"
                },
            ),
            (files, "个文件变更"),
            (tools, "次工具调用"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!("{count} {label}"))
        .collect::<Vec<_>>()
        .join(" · ");
        const PREVIEW_LIMIT: usize = 3;
        let summary = if !open && commands > PREVIEW_LIMIT {
            format!("最近 {PREVIEW_LIMIT} / {summary}")
        } else {
            summary
        };
        let visible = if open {
            entries
        } else {
            entries
                .into_iter()
                .filter(|event| flow_activity_kind(event) == ActivityKind::Command)
                .skip(commands.saturating_sub(PREVIEW_LIMIT))
                .collect()
        };
        let toggle = key.clone();
        let anchor = ScrollAnchor::for_handle(self.bot_ui.scroll.clone());
        let action = if open { "收起详情" } else { "展开详情" };
        let header = Button::new(key.clone())
            .ghost()
            .w_full()
            .h(px(28.))
            .px(px(8.))
            .cursor_pointer()
            .accessibility_label(format!("{summary}，{action}"))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.set_flow_pref(&toggle, !open, cx);
            }))
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.))
                    .child(icon(
                        if running {
                            IconName::LoaderCircle
                        } else {
                            IconName::Terminal
                        },
                        13.,
                        if running { p.accent } else { p.dim },
                    ))
                    .child(muted(summary, p).flex_1().min_w_0().truncate())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text(12.))
                            .text_color(p.accent)
                            .child(action),
                    )
                    .child(icon(
                        if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        },
                        12.,
                        p.accent,
                    )),
            );
        col()
            .min_w_0()
            .child(
                div()
                    .id(format!("{key}-header"))
                    .anchor_scroll(Some(anchor.clone()))
                    .child(header),
            )
            .when(!visible.is_empty(), |body| {
                body.child(flow_activity_lines(
                    &key,
                    visible,
                    open,
                    run.status.is_running(),
                    p,
                    cx,
                ))
            })
            .when(open, |body| {
                body.child(
                    row().child(
                        flow_link(
                            format!("{key}-collapse"),
                            "收起详情",
                            IconName::ChevronUp,
                            p,
                        )
                        .h(px(28.))
                        .px(px(8.))
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                anchor.scroll_to(window, cx);
                                view.set_flow_pref(&key, false, cx);
                            },
                        )),
                    ),
                )
            })
    }

    pub(super) fn bot_flow_plan(
        &self,
        room: &BotConversation,
        turn: &MainTurn,
        tasks: &[&BoardTask],
        width: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let roots: Vec<_> = tasks
            .iter()
            .copied()
            .filter(|task| task.parent_task_id().is_none())
            .collect();
        let dependencies = roots
            .iter()
            .map(|task| task.depends_on.len())
            .sum::<usize>();
        let plan = turn
            .events
            .iter()
            .find(|event| event.kind == TurnEventKind::Plan);
        let start = plan
            .map(|event| event.at)
            .or_else(|| roots.first().map(|task| task.created_at))
            .unwrap_or(turn.started_at);
        col()
            .gap(px(4.))
            .child(flow_message_header(
                &format!("plan-{}", turn.id),
                "主助手",
                start,
                p,
            ))
            .children(plan.map(|event| {
                self.bot_markdown(
                    format!("plan-{}-narrative", turn.id),
                    &event.message,
                    p,
                    cx,
                    self.bot_room_link_origin(room),
                )
            }))
            .child(
                flow_card(p)
                    .child(
                        flow_card_header()
                            .child(icon(IconName::ListChecks, 14., p.muted))
                            .child(heading("派工计划"))
                            .child(muted(
                                if dependencies > 0 {
                                    format!("{} 项 · {dependencies} 个依赖", roots.len())
                                } else {
                                    format!("{} 项", roots.len())
                                },
                                p,
                            )),
                    )
                    .children(roots.into_iter().map(|task| {
                        let room_id = room.id.clone();
                        let task_id = task.id.clone();
                        let bot = task.bot_id.clone();
                        let blocked = flow_dependencies(room, task);
                        let queued = task.status == TaskStatus::Queued;
                        let focus = queued
                            && self.bot_ui.flow.pending_scroll.as_deref() == Some(task.id.as_str());
                        let highlight = queued
                            && self.bot_ui.flow.highlight.as_deref() == Some(task.id.as_str());
                        let anchor = ScrollAnchor::for_handle(self.bot_ui.scroll.clone());
                        row()
                            .id(format!("plan-task-{}", task.id))
                            .anchor_scroll(Some(anchor.clone()))
                            .relative()
                            .h(px(32.))
                            .min_w_0()
                            .px(px(10.))
                            .gap(px(8.))
                            .border_t_1()
                            .border_color(p.line)
                            .when(highlight, |row| row.bg(p.tint).border_color(p.accent))
                            .when(focus, |row| {
                                row.child(self.flow_task_scroll_canvas(task.id.clone(), anchor, cx))
                            })
                            .cursor_pointer()
                            .hover(|style| style.bg(p.hover))
                            .on_click(cx.listener(move |view, event, window, cx| {
                                if !selecting_bot_text(event, window, cx) {
                                    view.open_bot_inspector(
                                        &bot,
                                        Some(&room_id),
                                        Some(&task_id),
                                        window,
                                        cx,
                                    );
                                }
                            }))
                            .child(flow_id(task.seq, p, cx).w(px(29.)))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .flex_shrink_0()
                                    .when(width >= 640., |owner| owner.w(px(100.)))
                                    .child(self.flow_task_avatar(task, 20., p))
                                    .when(width >= 640., |owner| {
                                        owner.child(copyable_text(
                                            format!("plan-task-{}-owner", task.id),
                                            "复制助手名称",
                                            task.bot_name.clone(),
                                            |name| muted(name, p).truncate(),
                                        ))
                                    }),
                            )
                            .child(
                                row()
                                    .gap(px(6.))
                                    .flex_1()
                                    .min_w_0()
                                    .child(copyable_text(
                                        "bot-plan-task-title",
                                        "复制任务标题",
                                        task.title.clone(),
                                        |title| {
                                            div().text_size(ui_text(12.5)).truncate().child(title)
                                        },
                                    ))
                                    .when_some(blocked, |title, note| {
                                        title.child(muted(note, p).min_w_0().truncate())
                                    }),
                            )
                            .child(flow_task_status(task.status, true, p).w(px(68.)))
                            .when(width >= 900., |task_row| {
                                task_row.child(
                                    muted(
                                        flow_task_elapsed(task, self.flow_task_run(room, task)),
                                        p,
                                    )
                                    .text_right()
                                    .w(px(38.))
                                    .flex_shrink_0(),
                                )
                            })
                    })),
            )
    }

    pub(super) fn bot_flow_handoff(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        width: f32,
        initially_open: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let open = self
            .bot_ui
            .flow
            .handoffs
            .get(&task.id)
            .copied()
            .unwrap_or(initially_open);
        let task_id = task.id.clone();
        let (from, origin) = match &task.caller {
            TaskCaller::Assistant {
                bot_id, bot_name, ..
            } => (bot_name.as_str(), Some(bot_id.as_str())),
            _ => ("主助手", None),
        };
        let Some(handoff) = &task.handoff else {
            return div();
        };
        let paths = handoff.evidence_files.join("\n");
        let fields = [
            ("产出", handoff.outputs.as_deref()),
            ("已完成", handoff.completed.as_deref()),
            ("证据", handoff.evidence.as_deref()),
            ("核验文件", (!paths.is_empty()).then_some(paths.as_str())),
            ("待办", handoff.open_items.as_deref()),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value)));
        flow_card(p)
            .child(
                flow_card_header()
                    .id(format!("handoff-{}", task.id))
                    .h(px(34.))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .on_click(cx.listener(move |view, event, window, cx| {
                        if !selecting_bot_text(event, window, cx) {
                            view.bot_ui.flow.handoffs.insert(task_id.clone(), !open);
                            cx.notify();
                        }
                    }))
                    .child(icon(IconName::ArrowRightLeft, 14., p.muted))
                    .child(
                        heading(if task.parallel {
                            "并行派工"
                        } else {
                            "交接"
                        })
                        .flex_shrink_0(),
                    )
                    .when(width >= 640., |header| {
                        header.child(
                            row()
                                .gap(px(5.))
                                .min_w_0()
                                .child(origin.map_or_else(
                                    || self.coordinator_avatar(18., p),
                                    |id| self.saved_assistant_avatar(id, from, 18., p),
                                ))
                                .child(copyable_text(
                                    format!("handoff-{}-from", task.id),
                                    "复制助手名称",
                                    from.to_owned(),
                                    |name| muted(name, p).truncate(),
                                ))
                                .child(icon(IconName::ArrowRight, 11., p.muted))
                                .child(self.flow_task_avatar(task, 18., p))
                                .child(copyable_text(
                                    format!("handoff-{}-to", task.id),
                                    "复制助手名称",
                                    task.bot_name.clone(),
                                    |name| muted(name, p).truncate(),
                                )),
                        )
                    })
                    .child(self.flow_task_chip(room, task, "handoff-task", p, cx))
                    .child(div().flex_1().min_w_0())
                    .child(flow_task_status(task.status, width >= 640., p))
                    .child(flow_chevron(open, p)),
            )
            .when(open, |card| {
                card.child(
                    col()
                        .px(px(12.))
                        .py(px(8.))
                        .gap(px(6.))
                        .border_t_1()
                        .border_color(p.line)
                        .child(flow_handoff_field(
                            &task.id,
                            "请求",
                            task.request.as_ref(),
                            p,
                        ))
                        .children(if width >= 900. {
                            let items = fields.collect::<Vec<_>>();
                            items
                                .chunks(2)
                                .map(|pair| {
                                    row()
                                        .items_start()
                                        .gap(px(12.))
                                        .children(pair.iter().map(|(name, value)| {
                                            flow_handoff_field(&task.id, name, value, p)
                                        }))
                                        .when(pair.len() == 1, |row| row.child(div().flex_1()))
                                })
                                .collect::<Vec<_>>()
                        } else {
                            fields
                                .map(|(name, value)| flow_handoff_field(&task.id, name, value, p))
                                .collect()
                        }),
                )
            })
    }

    pub(super) fn bot_flow_work_card(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        run: Option<&BotRun>,
        width: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let running = task.status == TaskStatus::Running;
        let waiting = task.status == TaskStatus::WaitingUser;
        let live = !room.archived && (running || waiting);
        let show_all = self
            .bot_ui
            .flow
            .activity
            .get(&task.id)
            .copied()
            .unwrap_or(false);
        let streaming = self.settings.bot_stream_replies;
        let entries = run.into_iter().flat_map(|run| {
            visible_run_activity(run, streaming)
                .filter(move |event| inline_activity_offset(run, event, streaming).is_none())
        });
        let entry_count = entries.clone().count();
        let last = entries.clone().next_back();
        let commands = entries
            .clone()
            .filter(|event| flow_activity_kind(event) == ActivityKind::Command)
            .count();
        let files = entries
            .clone()
            .filter(|event| flow_activity_kind(event) == ActivityKind::File)
            .map(|event| event.text.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len();
        let detail = task
            .detail
            .as_deref()
            .or_else(|| run.and_then(|run| run.detail.as_deref()));
        let task_id = task.id.clone();
        let toggle_all = cx.listener(move |view, _, _, cx| {
            view.bot_ui.flow.activity.insert(task_id.clone(), !show_all);
            cx.notify();
        });
        let card_id = format!("work-card-{}", task.id);
        if !live {
            let mut summary = Vec::new();
            if let Some(seconds) = task_seconds(task, run) {
                summary.push(format!("用时 {}", flow_long_duration(seconds)));
            } else if cancelled_before_start(task) {
                summary.push("未启动".to_owned());
            } else if task.status == TaskStatus::Interrupted && !task.restorable() {
                summary.push("用时未知".to_owned());
            }
            if commands > 0 {
                summary.push(format!("{commands} 条命令"));
            }
            if files > 0 {
                summary.push(format!("修改 {files} 个文件"));
            }
            if commands == 0 && files == 0 && entry_count > 0 {
                summary.push(format!("{entry_count} 条动态"));
            }
            return flow_card(p)
                .when(self.bot_panel_task_selected(&task.id), |card| {
                    card.border_color(p.accent)
                })
                .child(
                    flow_card_header()
                        .id(format!("{card_id}-fold"))
                        .min_h(px(30.))
                        .when(entry_count > 0, |head| {
                            head.cursor_pointer()
                                .hover(|style| style.bg(p.hover))
                                .on_click(toggle_all)
                        })
                        .child(flow_task_status(task.status, true, p))
                        .child(muted(summary.join(" · "), p).flex_1().min_w_0())
                        .when(entry_count > 0, |head| {
                            head.child(flow_chevron(show_all, p))
                        }),
                )
                .when_some(
                    detail.filter(|text| !text.trim().is_empty()),
                    |card, text| {
                        let text: SharedString = text.to_owned().into();
                        let color = bot_task_issue_color(task.status, p).unwrap_or(p.muted);
                        card.child(
                            message_text(text.clone(), color)
                                .id(format!("{card_id}-detail"))
                                .px(px(10.))
                                .pb(px(6.))
                                .text_size(ui_text(12.))
                                .line_height(ui_text(18.))
                                .line_clamp(3)
                                .text_ellipsis()
                                .tooltip(bot_text_tooltip(text)),
                        )
                    },
                )
                .when(show_all && entry_count > 0, |card| {
                    card.child(flow_activity_lines(
                        &card_id,
                        entries.collect(),
                        true,
                        false,
                        p,
                        cx,
                    ))
                });
        }
        let (now, command) = if waiting {
            ("等待你回答", false)
        } else if let Some(activity) = last {
            (
                flow_activity_text(activity)
                    .lines()
                    .next()
                    .unwrap_or_default(),
                flow_activity_kind(activity) == ActivityKind::Command,
            )
        } else {
            (task.progress.as_deref().unwrap_or("运行中"), false)
        };
        let waiting_id = task.id.clone();
        let stop_id = run
            .filter(|run| run.status.is_running())
            .map(|run| run.id.clone());
        let takeover_room = room.id.clone();
        let takeover_id = task.id.clone();
        flow_card(p)
            .when(waiting, |card| card.border_color(p.warn.opacity(0.55)))
            .when(
                self.bot_panel_task_selected(&task.id)
                    || self.bot_ui.flow.highlight.as_deref() == Some(task.id.as_str()),
                |card| card.border_color(p.accent),
            )
            .child(
                flow_card_header()
                    .child(flow_task_status(task.status, false, p))
                    .child(
                        div()
                            .id(format!("{card_id}-current"))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if waiting { p.warn } else { p.ink })
                            .when(command, |label| {
                                label.font_family(Theme::global(cx).mono_font_family.clone())
                            })
                            .child(now.to_owned())
                            .tooltip(bot_text_tooltip(now.to_owned())),
                    )
                    .when(waiting, |head| {
                        head.child(
                            flow_link(
                                format!("{card_id}-question"),
                                "跳到问题",
                                IconName::ArrowDown,
                                p,
                            )
                            .on_click(cx.listener(
                                move |view, _, _, cx| view.focus_bot_task_card(&waiting_id, cx),
                            )),
                        )
                    })
                    .when(width >= 640., |head| {
                        head.children(
                            run.filter(|run| !run.target.is_empty() || !run.working_dir.is_empty())
                                .map(|run| {
                                    let target = match self
                                        .bot_store
                                        .bots
                                        .iter()
                                        .find(|bot| bot.id == task.bot_id)
                                    {
                                        Some(bot) => format!(
                                            "{}:{}",
                                            self.bot_host_label(bot),
                                            run.task_directory()
                                        ),
                                        None if run.target.is_empty() => {
                                            run.task_directory().to_owned()
                                        }
                                        None => format!("{}:{}", run.target, run.task_directory()),
                                    };
                                    muted(target.clone(), p)
                                        .id(format!("{card_id}-target"))
                                        .font_family(Theme::global(cx).mono_font_family.clone())
                                        .max_w(px(180.))
                                        .min_w_0()
                                        .truncate()
                                        .tooltip(bot_text_tooltip(target))
                                }),
                        )
                    })
                    .child(muted(flow_task_elapsed(task, run), p).flex_shrink_0()),
            )
            .when(last.is_some(), |card| {
                card.child(flow_activity_lines(
                    &card_id,
                    flow_work_entries(entries, show_all),
                    show_all,
                    running && run.is_some_and(|r| r.status.is_running()),
                    p,
                    cx,
                ))
            })
            .child(
                row()
                    .gap(px(6.))
                    .flex_wrap()
                    .px(px(8.))
                    .pt(px(4.))
                    .pb(px(6.))
                    .when(entry_count > 3, |footer| {
                        footer.child(
                            Button::new(format!("{card_id}-toggle"))
                                .ghost()
                                .h(px(22.))
                                .px(px(3.))
                                .text_size(ui_text(11.5))
                                .text_color(p.muted)
                                .icon(flow_chevron(show_all, p))
                                .label(if show_all {
                                    "只看最近 3 条".to_owned()
                                } else {
                                    format!("展开全部动态（{entry_count} 条）")
                                })
                                .on_click(toggle_all),
                        )
                    })
                    .child(div().flex_1())
                    .when_some(stop_id, |footer, cancel| {
                        footer.child(
                            flow_link(format!("{card_id}-stop"), "停止", IconName::CircleStop, p)
                                .text_color(p.muted)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.cancel_bot_task(&cancel, cx)
                                })),
                        )
                    })
                    .when(run.is_some(), |footer| {
                        footer.child(
                            button(
                                format!("{card_id}-takeover"),
                                self.bot_takeover_label(task),
                                p,
                            )
                            .icon(icon(IconName::SquareTerminal, 13., p.muted))
                            .bg(p.raised)
                            .h(px(22.))
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    if let Err(error) = view.takeover_bot_task(
                                        &takeover_room,
                                        &takeover_id,
                                        window,
                                        cx,
                                    ) {
                                        view.show_bot_ui_error(error, cx);
                                    }
                                },
                            )),
                        )
                    }),
            )
    }

    pub(super) fn bot_flow_question(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        question: &TaskQuestion,
        run: Option<&BotRun>,
        minimal: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        if let Some(answer) = &question.answer {
            let images = crate::bot::attachments::message_images(answer);
            let text = crate::bot::attachments::message_label(answer);
            return row()
                .when(!images.is_empty(), |row| row.items_start())
                .gap(px(8.))
                .min_h(px(30.))
                .py(px(5.))
                .px(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_dashed()
                .border_color(p.line_strong)
                .child(icon(IconName::CircleCheck, 14., p.green))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(5.))
                        .text_size(ui_text(12.))
                        .children(self.bot_image_attachments(
                            &format!("answer-{}", task.id),
                            &images,
                            false,
                            minimal,
                            p,
                            cx,
                        ))
                        .child(format!("你选择了：{}", text.trim())),
                )
                .children(
                    question
                        .answered_at
                        .and_then(|at| flow_time(at, "%H:%M"))
                        .map(|time| muted(time, p)),
                );
        }

        let room_id = room.id.clone();
        let task_id = task.id.clone();
        let bot_id = task.bot_id.clone();
        let logs_room = room.id.clone();
        let logs_task = task.id.clone();
        let terminal_room = room.id.clone();
        let terminal_task = task.id.clone();
        let system = question.system;
        let archived = room.archived;
        let blocker = system
            .then(|| {
                let mut matches = self.bot_store.conversations.iter().flat_map(|other| {
                    other
                        .tasks
                        .iter()
                        .filter(|candidate| {
                            other.needs_exit_check(candidate)
                                && question.blocking_run.as_ref().map_or_else(
                                    || {
                                        question.question.contains(&format!(
                                            "会话「{}」中任务 #{} 的进程退出状态未知",
                                            other.title, candidate.seq
                                        ))
                                    },
                                    |id| candidate.run_id.as_ref() == Some(id),
                                )
                        })
                        .map(|candidate| {
                            (
                                other.id.clone(),
                                candidate.id.clone(),
                                candidate.bot_id.clone(),
                            )
                        })
                });
                let found = matches.next()?;
                matches.next().is_none().then_some(found)
            })
            .flatten();
        let id = format!("ask-{}", task.id);
        let recent = run.and_then(|run| {
            visible_run_activity(run, self.settings.bot_stream_replies).next_back()
        });
        let context = question
            .context
            .as_deref()
            .filter(|text| !text.trim().is_empty());
        let (context, provided_trace) = context.map_or((None, None), |text| {
            split_question_context(text).map_or((Some(text), None), |(body, command)| {
                ((!body.is_empty()).then_some(body), Some(command))
            })
        });
        let log_excerpt = run.and_then(|run| {
            system
                .then(|| {
                    run.diagnostics
                        .lines()
                        .rev()
                        .find(|line| !line.trim().is_empty())
                })
                .flatten()
        });
        let trace = provided_trace.or(log_excerpt).or_else(|| {
            recent
                .filter(|event| flow_activity_kind(event) == ActivityKind::Command)
                .map(flow_activity_text)
        });
        let bot = self.bot_store.bots.iter().find(|bot| bot.id == task.bot_id);
        let (location, directory) = run.map_or_else(
            || {
                bot.map_or_else(
                    || (String::new(), String::new()),
                    |bot| {
                        (
                            self.flow_bot_location(bot),
                            self.bot_task_directory(bot, Some(room)).unwrap_or_default(),
                        )
                    },
                )
            },
            |run| (run.target.clone(), run.task_directory().to_owned()),
        );
        let route = bot.map_or_else(
            || {
                row()
                    .gap(px(6.))
                    .items_start()
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(icon(IconName::Server, 13., p.muted)),
                    )
                    .child(muted(location.clone(), p).flex_1().whitespace_normal())
            },
            |bot| self.bot_route_line(bot, p),
        );
        let waiting_since = question
            .opened_at
            .or_else(|| run.and_then(|run| run.finished_at));
        let field = self
            .bot_ui
            .flow
            .answers
            .get(&task.id)
            .map(|(field, _)| field.clone());
        let headline = if system {
            "等待你处理"
        } else {
            "等待你决定"
        };
        let notice_border = if self.settings.light {
            rgb(0xc98500).into()
        } else {
            p.warn
        };
        flow_card(p)
            .border_color(p.warn.opacity(0.55))
            .bg(p
                .warn
                .opacity(if self.settings.light { 0.09 } else { 0.13 }))
            .relative()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(px(3.))
                    .bg(notice_border),
            )
            .child(
                flow_card_header()
                    .min_h(px(34.))
                    .px(px(12.))
                    .py(px(4.))
                    .child(flow_task_status(TaskStatus::WaitingUser, false, p))
                    .child(heading(headline).text_color(p.warn).flex_shrink_0())
                    .child(
                        question
                            .topic
                            .as_ref()
                            .filter(|topic| !topic.is_empty())
                            .map_or_else(
                                || div().flex_1(),
                                |topic| {
                                    muted(topic.clone(), p)
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                },
                            ),
                    )
                    .children(waiting_since.map(|at| {
                        muted(format!("等待 {}", flow_long_elapsed(at, None)), p).flex_shrink_0()
                    })),
            )
            .child(copyable_text(
                format!("{id}-question"),
                "复制问题",
                question.question.clone(),
                |text| {
                    message_text(text, p.ink)
                        .px(px(12.))
                        .text_size(ui_text(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                },
            ))
            .when_some(blocker, |card, (room, task, bot)| {
                card.child(
                    flow_link(format!("{id}-blocker"), "查看阻塞任务", IconName::Info, p)
                        .mx(px(12.))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.jump_bot_task(&room, &task, window, cx);
                            view.open_bot_inspector(&bot, Some(&room), Some(&task), window, cx);
                        })),
                )
            })
            .when_some(context, |card, text| {
                card.child(div().mx(px(12.)).mt(px(4.)).child(self.bot_markdown(
                    format!("{id}-context"),
                    text,
                    p,
                    cx,
                    run.and_then(|run| self.bot_run_link_origin(run)),
                )))
            })
            .when(
                !location.is_empty() || !directory.is_empty() || trace.is_some(),
                |card| {
                    card.child(
                        flow_card(p)
                            .mx(px(12.))
                            .mt(px(8.))
                            .rounded(px(6.))
                            .bg(p.base)
                            .when(!location.is_empty() || !directory.is_empty(), |context| {
                                context.child(
                                    col()
                                        .min_h(px(26.))
                                        .gap(px(3.))
                                        .py(px(5.))
                                        .px(px(9.))
                                        .when(!location.is_empty(), |meta| meta.child(route))
                                        .when(!directory.is_empty(), |meta| {
                                            meta.child(copyable_text(
                                                format!("{id}-directory"),
                                                "复制工作目录",
                                                directory.to_owned(),
                                                |text| {
                                                    message_text(text, p.muted)
                                                        .font_family(
                                                            Theme::global(cx)
                                                                .mono_font_family
                                                                .clone(),
                                                        )
                                                        .text_size(ui_text(11.5))
                                                        .line_height(ui_text(17.))
                                                },
                                            ))
                                        }),
                                )
                            })
                            .when_some(trace, |body, trace| {
                                body.child(
                                    col()
                                        .px(px(9.))
                                        .py(px(5.))
                                        .border_t_1()
                                        .border_color(p.line)
                                        .when(
                                            provided_trace.is_none() && log_excerpt.is_some(),
                                            |trace| trace.child(muted("CLI 日志", p)),
                                        )
                                        .children(excerpt(trace, 900).lines().enumerate().map(
                                            |(index, line)| {
                                                let note = index == 0
                                                    && (line.starts_with("-- ")
                                                        || line.starts_with("CLI 日志"));
                                                message_text(
                                                    line.to_owned(),
                                                    if note { p.muted } else { p.ink },
                                                )
                                                .when(!note, |line| {
                                                    line.font_family(
                                                        Theme::global(cx).mono_font_family.clone(),
                                                    )
                                                })
                                                .text_size(ui_text(if note { 11.5 } else { 12. }))
                                                .line_height(ui_text(18.))
                                            },
                                        )),
                                )
                            }),
                    )
                },
            )
            .when(!archived, |card| {
                card.child(self.bot_flow_question_options(room, task, question, p, cx))
            })
            .when_some(field.filter(|_| !archived), |card, field| {
                let empty = field.read(cx).value().trim().is_empty();
                card.child(
                    row()
                        .gap(px(6.))
                        .mt(px(8.))
                        .mx(px(12.))
                        .child(
                            input(&field, "补充说明（可选）", p)
                                .prefix(icon(IconName::MessageSquareText, 13., p.muted))
                                .h(px(30.))
                                .flex_1()
                                .min_w_0(),
                        )
                        .child(
                            button(format!("{id}-submit-answer"), "回复", p)
                                .bg(p.raised)
                                .border_color(p.line_strong)
                                .h(px(30.))
                                .disabled(empty)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    let text = field.read(cx).value();
                                    if let Err(error) =
                                        view.answer_bot_task(&room_id, &task_id, &text, window, cx)
                                    {
                                        view.show_bot_ui_error(error, cx);
                                    }
                                })),
                        ),
                )
            })
            .child(
                row()
                    .px(px(12.))
                    .py(px(6.))
                    .gap(px(9.))
                    .flex_wrap()
                    .child(
                        flow_link(
                            format!("{id}-terminal"),
                            if system || archived {
                                "在终端中打开目录"
                            } else {
                                self.bot_takeover_label(task)
                            },
                            IconName::SquareTerminal,
                            p,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                let result = if system || archived {
                                    view.open_bot_task_directory(
                                        &terminal_room,
                                        &terminal_task,
                                        window,
                                        cx,
                                    )
                                } else {
                                    view.takeover_bot_task(
                                        &terminal_room,
                                        &terminal_task,
                                        window,
                                        cx,
                                    )
                                };
                                if let Err(error) = result {
                                    view.show_bot_ui_error(error, cx);
                                }
                            },
                        )),
                    )
                    .child(
                        flow_link(
                            format!("{id}-logs"),
                            "查看 CLI 日志",
                            IconName::ScrollText,
                            p,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.open_bot_task_logs(
                                    &bot_id, &logs_room, &logs_task, window, cx,
                                );
                            },
                        )),
                    )
                    .child(div().flex_1())
                    .when(
                        !archived
                            && !system
                            && run.is_some_and(|run| run.native_session_id().is_some()),
                        |footer| {
                            footer.child(muted(
                                format!("回答后 #{} 在同一原生会话中继续", task.seq),
                                p,
                            ))
                        },
                    ),
            )
    }

    fn bot_flow_question_options(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        question: &TaskQuestion,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let mut options: Vec<_> = question
            .options
            .iter()
            .enumerate()
            .filter(|(_, option)| {
                !question.system
                    || question.limit_approval
                    || (!option.contains("改派") && !option.contains("取消"))
            })
            .collect();
        options.sort_by_key(|(_, option)| question.recommended.as_ref() != Some(*option));
        let id = format!("ask-{}", task.id);
        row()
            .gap(px(6.))
            .px(px(12.))
            .when(!options.is_empty() || question.system, |row| row.pt(px(8.)))
            .flex_wrap()
            .children(
                options
                    .into_iter()
                    .enumerate()
                    .map(|(position, (index, option))| {
                        let room = room.id.clone();
                        let task = task.id.clone();
                        let answer = option.clone();
                        let option_id = format!("{id}-answer-{index}");
                        let recommended = question.recommended.as_ref() == Some(option);
                        let emphasized = recommended || (position == 0 && question.system);
                        Button::new(option_id)
                            .border_1()
                            .when(emphasized, |button| {
                                button
                                    .primary()
                                    .border_color(p.accent)
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!emphasized, |button| {
                                button.ghost().bg(p.raised).border_color(p.line_strong)
                            })
                            .max_w_full()
                            .min_w_0()
                            .min_h(px(30.))
                            .h_auto()
                            .px(px(9.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .accessibility_label(if recommended {
                                format!("推荐：{option}")
                            } else {
                                option.clone()
                            })
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_start()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .whitespace_normal()
                                            .text_size(ui_text(12.))
                                            .line_height(ui_text(18.))
                                            .child(option.clone()),
                                    )
                                    .when(recommended, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .rounded(px(4.))
                                                .px(px(4.))
                                                .bg(p.primary_text.opacity(0.2))
                                                .text_size(ui_text(10.))
                                                .line_height(ui_text(18.))
                                                .child("推荐"),
                                        )
                                    }),
                            )
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let Err(error) =
                                    view.answer_bot_task(&room, &task, &answer, window, cx)
                                {
                                    view.show_bot_ui_error(error, cx);
                                }
                            }))
                    }),
            )
            .when(question.system && !question.limit_approval, |actions| {
                let choices: Vec<_> = room
                    .members
                    .iter()
                    .filter(|id| *id != &task.bot_id)
                    .filter_map(|id| {
                        self.bot_store
                            .bots
                            .iter()
                            .find(|bot| &bot.id == id)
                            .map(|bot| (bot.id.clone(), bot.name.clone()))
                    })
                    .collect();
                let weak = cx.weak_entity();
                let reassign_room = room.id.clone();
                let reassign_task = task.id.clone();
                let cancel_room = room.id.clone();
                let cancel_task = task.id.clone();
                actions
                    .when_some(
                        self.bot_store.missing_workspace_mapping(room, &task.bot_id),
                        |actions, (project, bot)| {
                            let project = project.id.clone();
                            let target = bot.profile_id.clone();
                            actions.child(
                                button(format!("{id}-map"), "工作目录映射", p)
                                    .bg(p.raised)
                                    .h(px(30.))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.open_bot_workspace_roots(
                                            &project,
                                            Some(&target),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        },
                    )
                    .when(!choices.is_empty(), |actions| {
                        actions.child(
                            button(format!("{id}-reassign"), "改派给…", p)
                                .bg(p.raised)
                                .h(px(30.))
                                .dropdown_menu(move |mut menu, _, _| {
                                    for (bot_id, name) in &choices {
                                        let room = reassign_room.clone();
                                        let task = reassign_task.clone();
                                        let bot = bot_id.clone();
                                        menu = menu.item(menu_action(
                                            name.clone(),
                                            &weak,
                                            move |view, window, cx| {
                                                if let Err(error) = view.reassign_bot_task(
                                                    &room, &task, &bot, window, cx,
                                                ) {
                                                    view.show_bot_ui_error(error, cx);
                                                }
                                            },
                                        ));
                                    }
                                    menu
                                }),
                        )
                    })
                    .child(
                        Button::new(format!("{id}-cancel-waiting"))
                            .ghost()
                            .label("取消任务")
                            .h(px(30.))
                            .text_size(ui_text(12.))
                            .text_color(p.muted)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let Err(error) = view.cancel_waiting_bot_task(
                                    &cancel_room,
                                    &cancel_task,
                                    window,
                                    cx,
                                ) {
                                    view.show_bot_ui_error(error, cx);
                                }
                            })),
                    )
            })
    }
}

fn split_question_context(text: &str) -> Option<(&str, &str)> {
    let mut offset = 0;
    let mut opening = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some((start, content, marker, length)) = opening {
            if trimmed.starts_with(marker)
                && trimmed.chars().filter(|ch| *ch == marker).count() >= length
                && trimmed.chars().all(|ch| ch == marker)
                && text.get(offset + line.len()..)?.trim().is_empty()
            {
                return Some((text[..start].trim(), text[content..offset].trim_end()));
            }
        } else if let Some(marker) = trimmed.chars().next().filter(|ch| matches!(ch, '`' | '~')) {
            let length = trimmed.chars().take_while(|ch| *ch == marker).count();
            if length >= 3 {
                opening = Some((offset, offset + line.len(), marker, length));
            }
        }
        offset += line.len();
    }
    None
}

fn flow_handoff_field(task: &str, name: &'static str, value: &str, p: Palette) -> Div {
    row()
        .items_start()
        .flex_1()
        .min_w_0()
        .gap(px(8.))
        .child(
            muted(name, p)
                .text_size(ui_text(12.))
                .w(px(44.))
                .flex_shrink_0(),
        )
        .child(copyable_text(
            format!("handoff-{task}-{name}"),
            "复制文本",
            value.to_owned(),
            |text| {
                message_text(text, p.ink)
                    .flex_1()
                    .text_size(ui_text(12.5))
                    .line_height(ui_text(19.))
            },
        ))
}

fn flow_work_entries<'a>(
    entries: impl DoubleEndedIterator<Item = &'a BotActivity> + Clone,
    timeline: bool,
) -> Vec<&'a BotActivity> {
    if timeline {
        return entries.collect();
    }
    if let Some(active) = entries.clone().rev().find(|event| {
        event.running == Some(true) && flow_activity_kind(event) == ActivityKind::Command
    }) {
        let mut preview = entries
            .clone()
            .rev()
            .filter(|event| event.running != Some(true))
            .filter(|event| {
                event.duration_seconds.is_some()
                    || matches!(
                        flow_activity_kind(event),
                        ActivityKind::Command | ActivityKind::File | ActivityKind::Tool
                    )
            })
            .take(2)
            .collect::<Vec<_>>();
        for event in entries.rev().filter(|event| event.running != Some(true)) {
            if preview.len() == 2 {
                break;
            }
            if !preview.iter().any(|shown| std::ptr::eq(*shown, event)) {
                preview.push(event);
            }
        }
        preview.sort_by_key(|event| event.at);
        preview.push(active);
        return preview;
    }
    let mut preview: Vec<_> = entries.rev().take(3).collect();
    preview.reverse();
    preview
}

pub(super) fn flow_activity_lines(
    id: &str,
    entries: Vec<&BotActivity>,
    timeline: bool,
    live: bool,
    p: Palette,
    cx: &Context<Workbench>,
) -> Div {
    col()
        .border_t_1()
        .border_color(p.line)
        .bg(p.base.opacity(0.5))
        .py(px(3.))
        .children(entries.into_iter().enumerate().map(|(index, event)| {
            let kind = flow_activity_kind(event);
            let running = live && event.running == Some(true);
            let icon_name = if running {
                IconName::LoaderCircle
            } else {
                match kind {
                    ActivityKind::Command => IconName::Terminal,
                    ActivityKind::File => IconName::FileText,
                    ActivityKind::Tool => IconName::Wrench,
                    ActivityKind::Report => IconName::MessageSquareText,
                    ActivityKind::Handoff => IconName::ArrowRightLeft,
                    ActivityKind::Note => IconName::Info,
                }
            };
            let duration = event
                .duration_seconds
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.)
                .map(|seconds| {
                    if running {
                        format!("{:02}:{:02}", seconds as u64 / 60, seconds as u64 % 60)
                    } else if seconds < 1. {
                        format!("{seconds:.1} 秒")
                    } else {
                        flow_long_elapsed(0, Some(seconds as u64))
                    }
                })
                .or_else(|| running.then(|| flow_elapsed(event.at, None)));
            let text = flow_activity_text(event);
            let displayed = if timeline {
                text
            } else {
                text.lines().next().unwrap_or_default()
            };
            row()
                .id(format!("{id}-entry-row-{index}"))
                .px(px(10.))
                .gap(px(8.))
                .min_h(px(24.))
                .flex_shrink_0()
                .when(!timeline, |row| {
                    row.tooltip(bot_text_tooltip(text.to_owned()))
                })
                .when(timeline, |row| {
                    row.child(
                        muted(flow_time(event.at, "%H:%M:%S").unwrap_or_default(), p)
                            .w(px(52.))
                            .flex_shrink_0(),
                    )
                })
                .child(bot_state_icon(
                    icon_name,
                    13.,
                    if running { p.accent } else { p.muted },
                ))
                .child(copyable_display_text(
                    format!("{id}-entry-{index}"),
                    if kind == ActivityKind::Command {
                        "复制命令"
                    } else {
                        "复制文本"
                    },
                    displayed.to_owned(),
                    text.to_owned(),
                    |text| {
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_size(ui_text(12.))
                            .text_color(if running { p.ink } else { p.muted })
                            .when(kind == ActivityKind::Command, |text| {
                                text.font_family(Theme::global(cx).mono_font_family.clone())
                            })
                            .when(!timeline, |text| text.truncate())
                            .child(text)
                    },
                ))
                .children(duration.map(|time| muted(time, p).flex_shrink_0()))
        }))
}
