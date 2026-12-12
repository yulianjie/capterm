use super::*;

impl Workbench {
    pub(super) fn bot_progress(
        &self,
        room: &BotConversation,
        right_docked: bool,
        width: f32,
        height: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let running_turns: Vec<_> = room
            .turns
            .iter()
            .enumerate()
            .filter(|(_, turn)| turn.status.is_running())
            .collect();
        let Some((index, turn)) = running_turns
            .last()
            .copied()
            .or_else(|| room.turns.iter().enumerate().next_back())
        else {
            return div();
        };
        let tasks = room
            .tasks
            .iter()
            .filter(|task| {
                task.turn_id == turn.id
                    || running_turns
                        .iter()
                        .any(|(_, round)| task.turn_id == round.id)
            })
            .map(|task| task.as_ref())
            .collect::<Vec<_>>();
        let number = index + 1;
        let parallel = running_turns.len() > 1;
        let label = if parallel {
            format!("{} 轮进行中", running_turns.len())
        } else {
            format!("第 {number} 轮")
        };
        let strip =
            col()
                .flex_shrink_0()
                .border_b_1()
                .border_color(p.line)
                .bg(if self.settings.light {
                    rgb(0xf5f7fa)
                } else {
                    rgb(0x13181d)
                });
        let status_counts = [
            TaskStatus::WaitingUser,
            TaskStatus::Running,
            TaskStatus::Queued,
            TaskStatus::Succeeded,
        ]
        .map(|status| (status, tasks.iter().filter(|t| t.status == status).count()));
        let finished =
            !turn.status.is_running() && status_counts[..3].iter().all(|(_, count)| *count == 0);
        if finished {
            return self.bot_progress_summary(strip, turn, &tasks, number, width, p, cx);
        }

        let state_key = format!("flow-progress:{}", room.id);
        let open = height >= 600.
            && self.flow_pref(&state_key, !right_docked || !self.bot_tasks_tab_active());
        let [(_, waiting), (_, running), (_, queued), _] = status_counts;
        let mut active = tasks
            .iter()
            .copied()
            .filter(|task| task.status.is_active() || task.status == TaskStatus::WaitingUser)
            .collect::<Vec<_>>();
        active.sort_by_key(|task| match task.status {
            TaskStatus::WaitingUser => 0,
            TaskStatus::Running => 1,
            _ => 2,
        });
        let limit = if height >= 760. { 4 } else { 2 };
        let remaining = active.len().saturating_sub(limit);
        let (phase, phase_label, phase_color) =
            if running > 0 || (turn.status.is_running() && waiting + queued == 0) {
                (
                    TaskStatus::Running,
                    format!("运行中 {}", flow_elapsed(turn.started_at, None)),
                    p.accent,
                )
            } else if waiting > 0 {
                (
                    TaskStatus::WaitingUser,
                    format!("{waiting} 项等待你"),
                    p.warn,
                )
            } else {
                (TaskStatus::Queued, format!("{queued} 项待执行"), p.muted)
            };
        let header = row()
            .h(px(36.))
            .gap(px(9.))
            .px(px(14.))
            .min_w_0()
            .when(height < 600., |header| {
                header.child(heading(label.clone()).flex_shrink_0())
            })
            .when(height >= 600., |header| {
                header.child(
                    Button::new("bot-progress-toggle")
                        .ghost()
                        .h(px(24.))
                        .px(px(0.))
                        .gap(px(5.))
                        .text_size(ui_text(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .flex_shrink_0()
                        .icon(flow_chevron(open, p))
                        .label(label)
                        .tooltip(if open {
                            "收起协作进度"
                        } else {
                            "展开协作进度"
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.set_flow_pref(&state_key, !open, cx)
                        })),
                )
            })
            .when(!parallel, |header| {
                header.child(
                    row()
                        .gap(px(5.))
                        .flex_shrink_0()
                        .child(flow_task_status(phase, false, p))
                        .child(
                            muted(phase_label, p)
                                .text_color(phase_color)
                                .text_size(ui_text(12.)),
                        ),
                )
            })
            .children(status_counts.into_iter().filter_map(|(status, count)| {
                let shown_in_heading = !parallel && phase == status && phase != TaskStatus::Running;
                (count > 0 && !shown_in_heading).then(|| {
                    row()
                        .id(format!("bot-progress-count-{}", status.label()))
                        .gap(px(4.))
                        .flex_shrink_0()
                        .child(flow_task_status(status, false, p))
                        .child(
                            muted(
                                if width < 900. {
                                    count.to_string()
                                } else {
                                    format!("{count} {}", status.label())
                                },
                                p,
                            )
                            .text_color(if status == TaskStatus::WaitingUser {
                                p.warn
                            } else {
                                p.muted
                            })
                            .text_size(ui_text(11.5)),
                        )
                        .tooltip(bot_text_tooltip(format!("{count} 项{}", status.label())))
                })
            }));
        strip
            .child(header)
            .when(open && (waiting + running + queued > 0), |strip| {
                strip.child(
                    col()
                        .gap(px(2.))
                        .pb(px(6.))
                        .children(active.into_iter().take(limit).map(|task| {
                            self.bot_progress_lane(room, task, width, right_docked, p, cx)
                        }))
                        .when(remaining > 0, |strip| {
                            strip.child(
                                row().h(px(24.)).pl(px(43.)).child(
                                    flow_link(
                                        "bot-progress-more",
                                        format!("另有 {remaining} 项 · 打开任务板"),
                                        IconName::ArrowRight,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            if parallel {
                                                view.bot_ui.panel.all_turns = true;
                                            }
                                            view.show_bot_tasks(cx);
                                        },
                                    )),
                                ),
                            )
                        }),
                )
            })
    }

    fn bot_progress_summary(
        &self,
        strip: Div,
        turn: &MainTurn,
        tasks: &[&BoardTask],
        number: usize,
        width: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        if self.bot_ui.flow.dismissed_summary.as_deref() == Some(turn.id.as_str()) {
            return div();
        }
        let status = TaskStatus::from(turn.status);
        let color = bot_status_color(turn.status, p);
        let participants = tasks
            .iter()
            .map(|task| &task.bot_id)
            .collect::<std::collections::HashSet<_>>()
            .len()
            + usize::from(
                tasks
                    .iter()
                    .any(|task| matches!(task.caller, TaskCaller::Coordinator)),
            );
        let elapsed = transcript::flow_turn_end(turn, tasks)
            .map(|end| format!(" · 用时 {}", flow_long_elapsed(turn.started_at, Some(end))))
            .unwrap_or_default();
        let id = turn.id.clone();
        let dismiss_id = id.clone();
        strip.child(
            row()
                .h(px(36.))
                .gap(px(7.))
                .px(px(12.))
                .min_w_0()
                .child(flow_task_status(status, false, p))
                .child(
                    muted(format!("第 {number} 轮{}", status.label()), p)
                        .text_color(color)
                        .flex_shrink_0(),
                )
                .when(width >= 640., |row| {
                    row.child(
                        muted(
                            format!("{} 项任务 · {participants} 位助手{elapsed}", tasks.len()),
                            p,
                        )
                        .min_w_0()
                        .truncate(),
                    )
                })
                .child(
                    flow_link("bot-summary-show", "查看汇总", IconName::ArrowDown, p).on_click(
                        cx.listener(move |view, _, _, cx| {
                            view.focus_bot_round(&id, cx);
                            if view
                                .active_bot_conversation()
                                .and_then(|room| room.turns.iter().find(|turn| turn.id == id))
                                .is_some_and(|turn| !turn.reply.trim().is_empty())
                            {
                                view.bot_ui.flow.pending_round = None;
                                view.bot_ui.flow.pending_summary = Some(id.clone());
                            }
                        }),
                    ),
                )
                .child(div().flex_1())
                .child(
                    icon_tool("bot-summary-dismiss", IconName::X, "关闭本轮摘要", p).on_click(
                        cx.listener(move |view, _, _, cx| {
                            view.bot_ui.flow.dismissed_summary = Some(dismiss_id.clone());
                            cx.notify();
                        }),
                    ),
                ),
        )
    }

    fn bot_progress_lane(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        width: f32,
        right_docked: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let waiting = task.status == TaskStatus::WaitingUser;
        let run = self.flow_task_run(room, task);
        let deps = flow_dependencies(room, task);
        let latest = run.and_then(|run| {
            flow_running_command(run)
                .or_else(|| visible_run_activity(run, self.settings.bot_stream_replies).next_back())
        });
        let pending_question = task.question.as_ref().filter(|q| q.answer.is_none());
        let action = if waiting {
            pending_question.map_or_else(
                || "等待你".to_owned(),
                |question| {
                    format!(
                        "等待你：{}",
                        question.topic.as_deref().unwrap_or(&question.question)
                    )
                },
            )
        } else if let Some(action) = latest {
            flow_activity_text(action).to_owned()
        } else {
            deps.or_else(|| task.progress.clone())
                .unwrap_or_else(|| task.status.label().to_owned())
        };
        let mono = latest.is_some_and(|event| flow_activity_kind(event) == ActivityKind::Command);
        let bot_id = task.bot_id.clone();
        let room_id = room.id.clone();
        let task_id = task.id.clone();
        let question_id = task.id.clone();
        let tooltip_action = pending_question
            .filter(|_| waiting)
            .map_or(action.as_str(), |question| question.question.as_str());
        row()
            .id(format!("bot-progress-lane-{}", task.id))
            .h(px(30.))
            .px(px(14.))
            .gap(px(8.))
            .min_w_0()
            .cursor_pointer()
            .hover(|style| style.bg(p.hover))
            .tooltip(bot_text_tooltip(format!(
                "#{} {} · {}\n{}",
                task.seq, task.title, task.bot_name, tooltip_action
            )))
            .on_click(cx.listener(move |view, _, window, cx| {
                if right_docked {
                    view.open_bot_inspector(&bot_id, Some(&room_id), Some(&task_id), window, cx);
                } else {
                    view.focus_bot_task_card(&task_id, cx);
                }
            }))
            .child(self.flow_task_avatar(task, 20., p))
            .when(width >= 640., |lane| {
                lane.child(
                    heading(task.bot_name.clone())
                        .text_size(ui_text(12.))
                        .w(px(77.))
                        .flex_shrink_0()
                        .truncate(),
                )
            })
            .when(width >= 900., |lane| {
                lane.child(
                    row()
                        .w(relative(0.32))
                        .max_w(px(280.))
                        .min_w_0()
                        .gap(px(6.))
                        .child(flow_id(task.seq, p, cx))
                        .child(muted(task.title.clone(), p).min_w_0().truncate()),
                )
            })
            .child(
                row()
                    .min_w_0()
                    .gap(px(6.))
                    .flex_1()
                    .child(flow_task_status(task.status, false, p))
                    .child(
                        muted(action.lines().next().unwrap_or_default().to_owned(), p)
                            .text_size(ui_text(12.))
                            .min_w_0()
                            .truncate()
                            .when(waiting, |text| {
                                text.text_color(p.warn).font_weight(FontWeight::MEDIUM)
                            })
                            .when(mono && !waiting, |text| {
                                text.font_family(Theme::global(cx).mono_font_family.clone())
                            }),
                    ),
            )
            .when(waiting, |lane| {
                lane.child(
                    button(format!("bot-progress-question-{}", task.id), "去处理", p)
                        .h(px(22.))
                        .flex_shrink_0()
                        .px(px(6.))
                        .bg(p.raised)
                        .border_color(p.line_strong)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.focus_bot_task_card(&question_id, cx);
                        })),
                )
            })
            .child(
                muted(flow_task_elapsed(task, run), p)
                    .w(px(38.))
                    .text_right()
                    .flex_shrink_0()
                    .when(waiting, |time| time.text_color(p.warn)),
            )
    }
}
