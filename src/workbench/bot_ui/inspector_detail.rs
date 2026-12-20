const TASK_DETAIL_TABS: [DetailTab; 4] = [
    DetailTab::Calls,
    DetailTab::Reply,
    DetailTab::Message,
    DetailTab::Diagnostics,
];

impl Workbench {
    fn bot_task_back(&self, p: Palette, cx: &Context<Self>) -> Button {
        panel_icon(
            "bot-detail-back",
            IconName::ChevronLeft,
            "返回任务列表",
            15.,
            26.,
            p,
        )
        .on_click(cx.listener(|view, _, _, cx| view.show_bot_tasks(cx)))
    }

    fn bot_panel_task_detail(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let state = &self.bot_ui.panel.detail;
        let record = HistoryRecord {
            room,
            kind: HistoryKind::Task(task),
        };
        let run = record.run();
        let avatar_room = room.id.clone();
        let avatar_task = task.id.clone();
        let avatar_owner = cx.weak_entity();
        let selected_avatar = task.avatar.clone();
        let bot = self.bot_store.bots_in_project(&room.project_id).find(|bot| bot.id == task.bot_id);
        let issue_color = bot_task_issue_color(task.status, p);
        let description = task
            .detail
            .as_ref()
            .filter(|detail| issue_color.is_some() && !detail.trim().is_empty())
            .cloned()
            .or_else(|| self.workspace_wait_detail(room, task))
            .or_else(|| {
                task.question
                    .as_ref()
                    .filter(|question| question.answer.is_none())
                    .map(|question| question.question.clone())
            })
            .or_else(|| panel_task_report(task))
            .or_else(|| task.progress.clone())
            .or_else(|| task.detail.clone());
        let path = run
            .filter(|run| !run.target.is_empty() || !run.working_dir.is_empty())
            .map(|run| panel_location(&run.target, run.task_directory()))
            .or_else(|| {
                let bot = bot?;
                let path = self.bot_task_directory(bot, Some(room)).ok()?;
                Some(panel_location(&self.bot_host_label(bot), &path))
            });
        let sandbox = bot.is_some_and(|b| b.workspace_read_only);
        let scope = if task.status == TaskStatus::Queued && !task.work_paths.is_empty() {
            Some(task.work_paths.label(sandbox))
        } else if task.status == TaskStatus::Queued && task.scope_reviewed {
            Some("整个任务目录（未确认更小范围）".to_owned())
        } else if let Some(work) = run.and_then(|r| r.workspace.as_ref()) {
            if !work.work_paths.is_empty() {
                Some(work.work_paths.label(work.read_only))
            } else if work.allows_scope_updates() {
                Some(if work.read_only {"只读 · 整个任务目录"} else {"读写 · 整个任务目录"}.to_owned())
            } else {
                None
            }
        } else {
            None
        };
        let scope = scope.map(|mut scope| {
            if task.status != TaskStatus::Queued && let Some(work) = run.and_then(|run| run.workspace.as_ref()) {
                for path in work.automatic_runtime_reads() {
                    let label = if work.runtime_has_partial_write(path) {
                        "自动共享读取（已声明的写入子路径除外）"
                    } else {
                        "自动共享只读"
                    };
                    scope.push_str(&format!("\n{label} · {path}"));
                }
                if let Some(reason) = work.incomplete_scan() {
                    scope.push_str(&format!("\n同环境读写互斥 · {reason}"));
                } else if let Some(reason) = &work.scan_warning {
                    scope.push_str(&format!("\n{reason}"));
                }
            }
            scope
        });
        let cli_path = run
            .map(|r| r.working_dir.as_str())
            .or_else(|| bot.map(|b| b.working_dir.as_str()))
            .filter(|path| !path.is_empty())
            .map(str::to_owned);
        let model = run.filter(|_| task.status != TaskStatus::Queued)
            .and_then(|run| run.model.as_deref())
            .or(task.model.as_deref())
            .or_else(|| {
                bot.filter(|_| task.recovery.route.is_none())
                    .map(|bot| bot.default_model.as_str())
                    .filter(|model| !model.is_empty())
            });
        let cli = task.recovery.route.as_ref().map(|r| r.cli.label())
            .or_else(|| bot.map(|bot| bot.cli.label()));
        let model_label = match (cli, model) {
            (Some(cli), Some(model)) => format!("{cli} · {model}"),
            (Some(cli), None) => format!("{cli} · 默认模型"),
            (None, Some(model)) => model.to_owned(),
            (None, None) => "默认模型".to_owned(),
        };
        let timing = if cancelled_before_start(task) {
            "未启动".to_owned()
        } else if task.status == TaskStatus::Queued || task.restorable() {
            panel_waiting_dependencies(room, task).map_or_else(
                || "尚未开始".to_owned(),
                |deps| format!("尚未开始 · {deps}"),
            )
        } else {
            let started = run.map_or(task.created_at, |run| run.started_at);
            let elapsed = task_seconds(task, run).map_or_else(|| "用时未知".to_owned(), |seconds| {
                let label = if matches!(task.status, TaskStatus::Running | TaskStatus::WaitingUser) {
                    "已用"
                } else {
                    "用时"
                };
                format!("{label} {}", panel_duration(seconds))
            });
            format!("{} 开始 · {elapsed}", panel_timestamp(started))
        };
        let (retry_room, retry_task) = (room.id.clone(), task.id.clone());
        let stop =
            !room.archived && matches!(task.status, TaskStatus::Queued | TaskStatus::WaitingUser | TaskStatus::Running);
        let (stop_room, stop_task, stop_run) =
            (room.id.clone(), task.id.clone(), task.run_id.clone());
        let run_id = run.and_then(|run| run.native_session_id());
        let title = task_title(task);
        let default_source =
            model.is_some() && bot.is_some_and(|bot| model == Some(bot.default_model.as_str()));
        col()
            .flex_1()
            .min_h_0()
            .bg(p.panel)
            .child(
                row()
                    .h(px(44.))
                    .flex_shrink_0()
                    .pl(px(6.))
                    .pr(px(8.))
                    .gap(px(5.))
                    .child(self.bot_task_back(p, cx))
                    .child(
                        row()
                            .id("bot-detail-heading")
                            .gap(px(6.))
                            .flex_1()
                            .min_w_0()
                            .tooltip(bot_text_tooltip(title.clone()))
                            .child(status_glyph(task.status, 14., p))
                            .child(copyable_text("bot-detail-sequence", "复制任务编号", format!("#{}", task.seq), |text| {
                                panel_mono(text, 12., p.dim).flex_shrink_0()
                            }))
                            .child(copyable_text("bot-detail-title", "复制任务标题", title, |title| {
                                panel_text(title, 13.5, p.ink).font_weight(FontWeight::SEMIBOLD).truncate()
                            })),
                    )
                    .when(stop, |el| {
                        el.child(
                            panel_icon(
                                "bot-detail-stop",
                                IconName::CircleStop,
                                "停止任务",
                                15.,
                                25.,
                                p,
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    if let Some(run) = stop_run
                                        .as_deref()
                                        .filter(|_| task_is_running(view, &stop_room, &stop_task))
                                    {
                                        view.cancel_bot_task(run, cx);
                                    } else if let Err(error) = view
                                        .cancel_waiting_bot_task(&stop_room, &stop_task, window, cx)
                                    {
                                        view.show_bot_ui_error(error, cx);
                                    }
                                },
                            )),
                        )
                    })
                    .when(
                        !room.archived
                            && !room.needs_exit_check(task)
                            && matches!(
                                task.status,
                                TaskStatus::Failed
                                    | TaskStatus::Cancelled
                                    | TaskStatus::Interrupted
                            ),
                        |el| {
                            el.child(
                                panel_icon(
                                    "bot-detail-retry",
                                    IconName::RotateCcw,
                                    self.task_retry_label(room,task),
                                    15.,
                                    25.,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        if let Err(error) = view.retry_bot_task(
                                            &retry_room,
                                            &retry_task,
                                            window,
                                            cx,
                                        ) {
                                            view.show_bot_ui_error(error, cx);
                                        }
                                    },
                                )),
                            )
                        },
                    )
                    .child(self.bot_task_menu(room, task, p, cx)),
            )
            .child({
                let metadata = col()
                    .id("bot-panel-task-meta")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&state.metadata_scroll)
                    .px(px(14.))
                    .pt(px(4.))
                    .pb(px(10.))
                    .gap(px(6.))
                    .border_b_1()
                    .border_color(p.line)
                    .child(panel_metadata(
                        "状态",
                        col()
                            .gap(px(5.))
                            .child(task_status(task.status, p))
                            .when_some(description, |el, description| {
                                el.child(copyable_text("bot-detail-status-description", "复制状态说明", description, |text| {
                                    panel_text(text, 12., p.dim).line_height(px(18.))
                                }))
                            }),
                        52.,
                        p,
                    ))
                    .child(panel_metadata(
                        "负责",
                        row()
                            .gap(px(6.))
                            .flex_wrap()
                            .child(
                                row()
                                    .items_start()
                                    .gap(px(6.))
                                    .max_w_full()
                                    .child(self.panel_task_avatar(task, 16., p).flex_shrink_0())
                                    .child(copyable_text("bot-detail-owner", "复制助手名称", task.bot_name.clone(), |name| {
                                        panel_text(name, 12., p.ink).min_w_0().whitespace_normal()
                                    })),
                            )
                            .child(panel_action("task-avatar-picker", IconName::Pencil, "更换头像", true, p)
                                .dropdown_menu(move |menu, _, _| {
                                    super::task_avatar::build_avatar_menu(menu, avatar_room.clone(), avatar_task.clone(), selected_avatar.clone(), avatar_owner.clone())
                                })),
                        52.,
                        p,
                    ))
                    .child(panel_metadata(
                        "发起",
                        self.bot_task_caller(room, task, p, cx),
                        52.,
                        p,
                    ))
                    .when_some(path, |el, path| {
                        el.child(panel_metadata(
                            "任务目录",
                            copyable_text("bot-detail-location", "复制任务位置", path, |text| panel_mono(text, 11.5, p.ink)),
                            52.,
                            p,
                        ))
                    })
                    .when_some(scope, |el, paths| {
                        el.child(panel_metadata(
                            "读写范围",
                            copyable_text("bot-detail-work-paths", "复制项目相对路径", paths, |text| panel_mono(text, 11.5, p.ink)),
                            52.,
                            p,
                        ))
                    })
                    .when_some(cli_path, |el, directory| {
                        el.child(panel_metadata(
                            "启动目录",
                            copyable_text("bot-detail-cli-directory", "复制 CLI 启动目录", directory, |text| panel_mono(text, 11.5, p.ink)),
                            52.,
                            p,
                        ))
                    })
                    .child(panel_metadata(
                        "模型",
                        row()
                            .min_w_0()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(copyable_text("bot-detail-model", "复制 CLI 与模型", model_label, |text| {
                                panel_text(text, 12., p.ink).min_w_0().max_w_full().whitespace_normal()
                            }))
                            .when(default_source, |el| el.child(panel_subtle("助手默认", p))),
                        52.,
                        p,
                    ))
                    .child(panel_metadata(
                        "时间",
                        copyable_text("bot-detail-timing", "复制时间", timing, |text| panel_text(text, 12., p.ink)),
                        52.,
                        p,
                    ))
                    .when_some(run_id.map(str::to_owned), |el, id| {
                        el.child(panel_metadata("会话", panel_session_id(id, p), 52., p))
                    });
                col()
                    .relative()
                    .mt(px(9.))
                    .mb(px(10.))
                    .min_h_0()
                    .max_h(relative(0.54))
                    .child(metadata)
                    .child(Scrollbar::vertical(&state.metadata_scroll).mode(ScrollbarMode::Always))
            })
            .child(detail_tabs(state, &TASK_DETAIL_TABS, p))
            .child(self.bot_task_detail_body(state, record, p, cx))
            .child(self.bot_task_detail_footer(room, task, p, cx))
    }

    fn bot_task_caller(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        match &task.caller {
            TaskCaller::User => row()
                .gap(px(6.))
                .child(panel_user_avatar(16., p))
                .child(panel_text("你", 12., p.ink)),
            TaskCaller::Coordinator => row()
                .gap(px(6.))
                .child(self.coordinator_avatar(16., p))
                .child(copyable_text("bot-detail-caller", "复制助手名称", "主助手", |name| panel_text(name, 12., p.ink))),
            TaskCaller::Assistant {
                task_id,
                bot_id,
                bot_name,
                ..
            } => {
                let room_id = room.id.clone();
                let parent_bot = bot_id.clone();
                row()
                    .gap(px(5.))
                    .flex_wrap()
                    .child(self.saved_assistant_avatar(bot_id, bot_name, 16., p))
                    .child(copyable_text("bot-detail-caller", "复制助手名称", bot_name.clone(), |name| {
                        panel_text(name, 12., p.ink).min_w_0().max_w_full().whitespace_normal()
                    }))
                    .when_some(room.task(task_id), |el, parent| {
                        let id = parent.id.clone();
                        el.child(panel_subtle("转派自", p)).child(
                            row()
                                .id("bot-detail-parent")
                                .h(px(18.))
                                .px(px(5.))
                                .rounded(px(4.))
                                .bg(p.hover)
                                .cursor_pointer()
                                .child(panel_mono(format!("#{}", parent.seq), 11.5, p.muted))
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.open_bot_inspector(
                                        &parent_bot,
                                        Some(&room_id),
                                        Some(&id),
                                        window,
                                        cx,
                                    )
                                })),
                        )
                    })
            }
        }
    }

    fn bot_task_detail_body(
        &self,
        state: &Rc<InspectorState>,
        record: HistoryRecord<'_>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let tab = state.tab.get();
        let body = col()
            .id(format!("bot-task-detail-{tab:?}-{}", record.id()))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&state.scroll)
            .py(px(6.))
            .bg(p.base);
        let body = match tab {
            DetailTab::Calls => body.children(task_timeline(record, self.settings.bot_stream_replies).into_iter().enumerate().map(|(index, entry)| {
                row()
                    .w_full()
                    .flex_shrink_0()
                    .min_h(px(25.))
                    .pl(px(12.))
                    .pr(px(14.))
                    .gap(px(8.))
                    .items_start()
                    .py(px(3.))
                    .child(
                        panel_mono(
                            entry.at.map_or_else(|| "—".to_owned(), panel_timestamp),
                            11.,
                            p.dim,
                        )
                        .w(px(58.))
                        .flex_shrink_0(),
                    )
                    .child(div().flex_shrink_0().mt(px(2.)).child(icon(
                        entry.glyph,
                        13.,
                        if entry.running { p.accent } else { p.dim },
                    )))
                    .child(
                        col().min_w_0().flex_1().overflow_hidden()
                        .child(copyable_text(
                            ("bot-detail-call", index),
                            if entry.command { "复制命令" } else { "复制文本" },
                            entry.text,
                            |text| (if entry.command { panel_mono(text, 11.5, p.ink) }
                                else { panel_text(text, 12., p.muted) })
                                .w_full().flex_shrink_0().whitespace_normal().line_height(px(18.)),
                        ))
                        .when_some(entry.duration, |el, seconds| {
                        let duration = if entry.running && entry.command {
                            panel_duration(seconds as u64)
                        } else if seconds < 1. {
                            format!("{seconds:.1} 秒")
                        } else if seconds < 60. {
                            format!("{seconds:.0} 秒")
                        } else {
                            panel_duration(seconds as u64)
                        };
                        el.child(panel_text(duration, 11., p.dim).flex_shrink_0())
                        }),
                    )
            })),
            DetailTab::Message => {
                let text = record.request().to_owned();
                body.child(
                    col()
                        .px(px(14.))
                        .py(px(4.))
                        .gap(px(8.))
                        .child(copyable_text("bot-detail-request", "复制请求原文", text.clone(), |text| {
                            panel_mono(text, 12., p.ink).line_height(px(19.))
                        }))
                        .when_some(
                            record.run().and_then(|run| run.board_snapshot_size),
                            |el, size| {
                                el.child(panel_subtle(
                                    format!(
                                        "随任务发送的任务板快照：{} 项 · {:.1} KiB",
                                        size.tasks,
                                        size.bytes as f32 / 1024.
                                    ),
                                    p,
                                ))
                            },
                        ),
                )
                .child(
                    row().px(px(10.)).justify_end().child(
                        panel_icon(
                            "copy-bot-request",
                            IconName::Copy,
                            "复制请求原文",
                            14.,
                            24.,
                            p,
                        )
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                        }),
                    ),
                )
            }
            DetailTab::Reply => {
                let streaming = self.settings.bot_stream_replies;
                let run = record.run();
                let output = run.map_or("", |run| visible_run_reply(run, streaming));
                let text = SharedString::from(output);
                if output.is_empty() {
                    let message = if !streaming && run.is_some_and(|run| run.status.is_running()) {
                        "回复将在任务结束后显示。"
                    } else {
                        "暂无回复。"
                    };
                    body.child(panel_empty(message, p))
                } else {
                    body.child(
                        div()
                            .px(px(14.))
                            .py(px(4.))
                            .child(self.bot_ui.markdown.render(format!("inspector-{}-reply", record.id()), output, cx.weak_entity(), run.and_then(|run| self.bot_run_link_origin(run)))),
                    )
                    .child(
                        row().px(px(10.)).justify_end().child(
                            panel_icon(
                                "copy-bot-reply",
                                IconName::Copy,
                                "复制回复原文",
                                14.,
                                24.,
                                p,
                            )
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()))
                            }),
                        ),
                    )
                }
            }
            DetailTab::Diagnostics => body.child(panel_log(
                state,
                record.run().map_or("", |run| run.diagnostics.as_str()),
                p,
            )),
        };
        col()
            .relative()
            .flex_1()
            .min_h_0()
            .child(body)
            .child(Scrollbar::vertical(&state.scroll).mode(ScrollbarMode::Always))
    }

    fn bot_task_detail_footer(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let copy_id = task.id.clone();
        let (take_room, take_id) = (room.id.clone(), task.id.clone());
        let (dir_room, dir_id) = (room.id.clone(), task.id.clone());
        let retry = (!room.archived && task.withdrawn.is_none() && room.needs_exit_check(task))
            .then(|| (room.id.clone(), task.id.clone(), task.run_id.clone().unwrap()));
        let acknowledge = (!room.archived && task.status == TaskStatus::Interrupted && !task.restorable()
            && room.turns.iter().any(|turn| turn.id == task.turn_id && turn.allows_acknowledgement()))
            .then(|| (room.id.clone(), task.id.clone(), task.run_id.clone()));
        row()
            .flex_shrink_0()
            .gap(px(5.))
            .px(px(10.))
            .py(px(8.))
            .flex_wrap()
            .border_t_1()
            .border_color(p.line)
            .when_some(retry, |footer, (room, task, run)| {
                footer.child(panel_action("bot-detail-resume-stopped", IconName::RotateCcw,
                    "已核实停止，保留依赖并重试", true, p)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Err(error) = view.retry_stopped_task(&room, &task, &run, window, cx) {
                            view.show_bot_ui_error(error,cx);
                        }
                    })))
            })
            .when_some(acknowledge, |footer, (room, task, run)| {
                footer.child(panel_action(
                    "bot-detail-acknowledge",
                    IconName::CircleCheck,
                    "已核实停止，放弃任务及依赖",
                    true,
                    p,
                ).on_click(cx.listener(move |view, _, _, cx| {
                    let result = view.change_bot_store(|store| {
                        let thread = store.conversations.iter_mut().find(|thread| thread.id == room)
                            .context("会话已不存在。")?;
                        thread.acknowledge_interruption(&task, run.as_deref())
                    }, cx);
                    if let Err(error) = result { view.show_bot_ui_error(error, cx); }
                })))
            })
            .child(
                panel_action(
                    "bot-detail-takeover",
                    IconName::SquareTerminal,
                    self.bot_takeover_label(task),
                    false,
                    p,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    if let Err(error) = view.takeover_bot_task(&take_room, &take_id, window, cx) {
                        view.show_bot_ui_error(error, cx);
                    }
                })),
            )
            .child(
                panel_action(
                    "bot-detail-directory",
                    IconName::FolderOpen,
                    "打开目录",
                    true,
                    p,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    if let Err(error) = view.open_bot_task_directory(&dir_room, &dir_id, window, cx)
                    {
                        view.show_bot_ui_error(error, cx);
                    }
                })),
            )
            .child(div().flex_1())
            .child(
                panel_icon(
                    "bot-detail-copy-id",
                    IconName::Copy,
                    "复制任务 ID",
                    15.,
                    25.,
                    p,
                )
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_id.clone()))
                }),
            )
    }

    fn bot_panel_legacy_detail(
        &self,
        room: &BotConversation,
        run: &BotRun,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let state = &self.bot_ui.panel.detail;
        col()
            .flex_1()
            .min_h_0()
            .child(
                row()
                    .h(px(44.))
                    .flex_shrink_0()
                    .pl(px(6.))
                    .pr(px(8.))
                    .gap(px(6.))
                    .child(self.bot_task_back(p, cx))
                    .child(status_glyph(run.status.into(), 14., p))
                    .child(copyable_display_text("bot-legacy-title", "复制请求原文", preview(&run.prompt, 100), run.prompt.as_ref().to_owned(), |text| {
                        panel_text(text, 13.5, p.ink).font_weight(FontWeight::SEMIBOLD).truncate()
                    })),
            )
            .child(
                col()
                    .px(px(14.))
                    .py(px(8.))
                    .gap(px(5.))
                    .border_b_1()
                    .border_color(p.line)
                    .child(panel_metadata(
                        "负责",
                        copyable_text("bot-legacy-owner", "复制助手名称", run.bot_name.clone(), |name| panel_text(name, 12., p.ink)),
                        52.,
                        p,
                    ))
                    .child(panel_metadata(
                        "位置",
                        copyable_text("bot-legacy-location", "复制执行位置", panel_location(&run.target, &run.working_dir), |text| panel_mono(text, 11.5, p.ink)),
                        52.,
                        p,
                    ))
                    .when_some(run.native_session_id().map(str::to_owned), |el, id| {
                        el.child(panel_metadata("会话", panel_session_id(id, p), 52., p))
                    }),
            )
            .child(detail_tabs(state, &TASK_DETAIL_TABS, p))
            .child(self.bot_task_detail_body(
                state,
                HistoryRecord {
                    room,
                    kind: HistoryKind::Legacy(run),
                },
                p,
                cx,
            ))
    }
}

fn task_is_running(view: &Workbench, room: &str, id: &str) -> bool {
    view.bot_store
        .conversations
        .iter()
        .find(|current| current.id == room)
        .and_then(|room| room.task(id))
        .is_some_and(|task| task.status == TaskStatus::Running)
}

fn panel_location(host: &str, path: &str) -> String {
    match (host.is_empty(), path.is_empty()) {
        (false, false) => format!("{host}:{path}"),
        (false, true) => host.to_owned(),
        _ => path.to_owned(),
    }
}

fn panel_timestamp(timestamp: u64) -> String {
    chrono::DateTime::from_timestamp(timestamp as i64, 0).map_or_else(
        || "—".to_owned(),
        |time| {
            time.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        },
    )
}

fn panel_session_id(id: String, p: Palette) -> Div {
    let displayed = if id.chars().count() > 20 {
        let head = id.chars().take(13).collect::<String>();
        let tail = id.chars().skip(id.chars().count() - 5).collect::<String>();
        format!("{head}…{tail}")
    } else {
        id.clone()
    };
    row()
        .gap(px(4.))
        .child(copyable_display_text("bot-native-session-id", "复制原生会话 ID", displayed, id.clone(), |text| panel_mono(text, 11.5, p.ink)))
        .child(
            panel_icon(
                "bot-copy-native-session",
                IconName::Copy,
                "复制原生会话 ID",
                13.,
                19.,
                p,
            )
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(id.clone()))),
        )
}

fn panel_empty(message: &'static str, p: Palette) -> Div {
    panel_subtle(message, p)
        .text_center()
        .w_full()
        .px(px(14.))
        .py(px(22.))
}

fn panel_log(state: &Rc<InspectorState>, text: &str, p: Palette) -> Div {
    if text.is_empty() {
        return panel_empty("暂无 CLI 日志。", p);
    }
    let pages = text.len().div_ceil(DETAIL_PAGE);
    let page = state.text_page.get().min(pages - 1);
    let start = text.floor_char_boundary(page * DETAIL_PAGE);
    let end = text.floor_char_boundary(((page + 1) * DETAIL_PAGE).min(text.len()));
    let shown = text[start..end].to_owned();
    let set_page = |older| {
        let state = state.clone();
        move |_: &ClickEvent, window: &mut Window, _: &mut App| {
            state.text_page.set(step_page(page, older, pages));
            state.scroll.set_offset(point(px(0.), px(0.)));
            window.refresh();
        }
    };
    col()
        .child(copyable_text("bot-detail-log-text", "复制本页日志", shown.clone(), |text| {
            panel_mono(text, 11.5, p.muted)
                .line_height(px(18.))
                .px(px(14.))
        }))
        .child(
            row()
                .justify_end()
                .gap(px(6.))
                .px(px(10.))
                .py(px(4.))
                .when(pages > 1, |el| {
                    el.child(pager(
                        "bot-cli-log",
                        page,
                        pages,
                        p,
                        set_page(false),
                        set_page(true),
                    ))
                })
                .child(
                    panel_icon("copy-bot-log-page", IconName::Copy, "复制本页", 14., 24., p)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(shown.clone()))
                        }),
                ),
        )
}

struct TimelineEntry {
    at: Option<u64>,
    glyph: IconName,
    text: String,
    command: bool,
    running: bool,
    duration: Option<f64>,
}

impl TimelineEntry {
    fn new(at: Option<u64>, glyph: IconName, text: String) -> Self {
        Self {
            at,
            glyph,
            text,
            command: false,
            running: false,
            duration: None,
        }
    }
}

fn task_timeline(record: HistoryRecord<'_>, streaming: bool) -> Vec<TimelineEntry> {
    let runs = record.room.runs.iter().filter(|run| match record.kind {
        HistoryKind::Task(task) => run.task_id.as_deref() == Some(task.id.as_str()),
        HistoryKind::Legacy(legacy) => run.id == legacy.id,
    });
    let observed = runs.clone().flat_map(|run| visible_run_activity(run, streaming));
    let mut entries = Vec::new();
    if let HistoryKind::Task(task) = record.kind {
        let has_handoff = observed
            .clone()
            .any(|event| activity_kind(event.kind, &event.text) == ActivityKind::Handoff);
        if !has_handoff {
            entries.push(TimelineEntry::new(
                Some(task.created_at),
                IconName::ArrowRightLeft,
                format!("收到任务 · {}", caller_name(&task.caller)),
            ));
            if let Some(handoff) = &task.handoff {
                for (label, value) in [
                    ("交接产出", &handoff.outputs),
                    ("交接证据", &handoff.evidence),
                    ("待办", &handoff.open_items),
                ] {
                    if let Some(value) = value {
                        entries.push(TimelineEntry::new(
                            Some(task.created_at),
                            IconName::ArrowRightLeft,
                            format!("{label} · {value}"),
                        ));
                    }
                }
            }
        }
        for (index, retry) in task.coordinator_retries.iter().enumerate() {
            let attempt = index + 1;
            let mut text = format!("主助手决定第 {attempt} 次重试");
            if let Some(cause) = &retry.cause {
                text.push_str(&format!("\n上次失败原因：{cause}"));
            }
            text.push_str(&format!("\n{}", retry.instructions));
            entries.push(TimelineEntry::new(Some(retry.at), IconName::RotateCcw, text));
        }
        if !observed
            .clone()
            .any(|event| activity_kind(event.kind, &event.text) == ActivityKind::Report)
        {
            if let Some(report) = panel_task_report(task) {
                entries.push(TimelineEntry::new(
                    task.finished_at,
                    IconName::MessageSquare,
                    report,
                ));
            }
        }
        if let Some(finished) = task.finished_at {
            entries.push(TimelineEntry::new(
                Some(finished),
                IconName::Info,
                format!("任务{}", task.status.label()),
            ));
        }
    }
    for run in runs {
        for (path,digest) in &run.produced_files {
            let file=run.workspace.as_ref().map_or_else(||path.clone(), |work|work.file_name(path));
            entries.push(TimelineEntry::new(run.finished_at,IconName::Info,format!("交接文件已核验 · {file}\nSHA-256 {digest}")));
        }
        if !run.target.is_empty()
            && !visible_run_activity(run, streaming)
                .any(|event| event.text.starts_with("启动") || event.text.starts_with("连接"))
        {
            entries.push(TimelineEntry::new(
                Some(run.started_at),
                IconName::Info,
                format!("启动 CLI · {} · {}", run.target,run.working_dir),
            ));
        }
        for event in visible_run_activity(run, streaming) {
            let kind = activity_kind(event.kind, &event.text);
            let running = event.running == Some(true) && run.status == BotRunStatus::Running;
            let glyph = if running {
                IconName::LoaderCircle
            } else {
                match kind {
                    ActivityKind::Note => IconName::Info,
                    ActivityKind::Command => IconName::Terminal,
                    ActivityKind::File => IconName::FilePenLine,
                    ActivityKind::Tool => IconName::Wrench,
                    ActivityKind::Report => IconName::MessageSquare,
                    ActivityKind::Handoff => IconName::ArrowRightLeft,
                }
            };
            let command = kind == ActivityKind::Command;
            let text = if command {
                event
                    .text
                    .trim_start_matches("命令：")
                    .trim_start_matches("$ ")
                    .to_owned()
            } else {
                event.text.clone()
            };
            entries.push(TimelineEntry {
                at: Some(event.at),
                glyph,
                text,
                command,
                running,
                duration: event
                    .duration_seconds
                    .filter(|duration| duration.is_finite() && *duration > 0.)
                    .or_else(|| {
                        (running && command)
                            .then(|| crate::config::sync_time().saturating_sub(event.at) as f64)
                    }),
            });
        }
    }
    entries.sort_by_key(|entry| entry.at.unwrap_or(u64::MAX));
    entries
}

fn activity_kind(kind: ActivityKind, text: &str) -> ActivityKind {
    if kind != ActivityKind::Note {
        return kind;
    }
    if text.starts_with("命令：") || text.starts_with("$ ") {
        ActivityKind::Command
    } else if text.starts_with("文件：") {
        ActivityKind::File
    } else if text.starts_with("助手报告") {
        ActivityKind::Report
    } else if text.starts_with("收到交接") || text.starts_with("交接") {
        ActivityKind::Handoff
    } else if text.starts_with("工具：") {
        ActivityKind::Tool
    } else {
        ActivityKind::Note
    }
}

fn panel_task_report(task: &BoardTask) -> Option<String> {
    let reported = task.reported_status?;
    if let Some(progress) = task.progress.as_deref() {
        if progress.starts_with("助手报告") {
            return Some(progress.to_owned());
        }
        return Some(format!("助手报告：{} · {progress}", reported.label()));
    }
    Some(format!("助手报告：{}", reported.label()))
}
