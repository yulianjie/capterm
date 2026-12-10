impl Workbench {
    pub(super) fn bot_route_line(&self, bot: &BotDefinition, p: Palette) -> Div {
        if crate::bot::on_device(&bot.profile_id) {
            return row()
                .h(px(16.))
                .gap(px(4.))
                .child(icon(IconName::Laptop, 11., p.dim))
                .child(panel_subtle(self.bot_host_label(bot), p));
        }
        let mut hops = vec![("本机".to_owned(), false)];
        if let Some(profile) = self.bot_profile(&bot.profile_id) {
            hops.extend(profile.jumps.iter().filter_map(|jump| {
                jump.reference
                    .as_deref()
                    .and_then(|id| self.bot_profile(id))
                    .map(|profile| profile.name.clone())
                    .or_else(|| (!jump.host.is_empty()).then(|| jump.host.clone()))
                    .map(|name| (name, false))
            }));
            hops.push((profile.name.clone(), true));
        } else if bot.profile_id != crate::bot::LOCAL_PROFILE {
            hops.push((self.bot_host_label(bot), true));
        }
        row()
            .min_w_0()
            .flex_wrap()
            .gap(px(4.))
            .children(hops.into_iter().enumerate().map(|(index, (name, target))| {
                row()
                    .h(px(16.))
                    .gap(px(4.))
                    .flex_shrink_0()
                    .when(index == 0, |el| {
                        el.child(icon(IconName::Laptop, 11., p.dim))
                    })
                    .when(index > 0, |el| {
                        el.child(div().w(px(14.)).h(px(1.5)).bg(p.route)).child(
                            div()
                                .size(px(if target { 9. } else { 7. }))
                                .rounded_full()
                                .bg(if target { p.panel } else { p.route })
                                .when(target, |el| {
                                    el.border_1()
                                        .border_color(p.route)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(div().size(px(3.)).rounded_full().bg(p.route))
                                }),
                        )
                    })
                    .child(
                        if index == 0 {
                            panel_subtle(name, p)
                        } else {
                            panel_mono(name, 11., if target { p.ink } else { p.muted })
                        }
                        .when(target, |el| el.font_weight(FontWeight::SEMIBOLD)),
                    )
            }))
    }

    fn bot_panel_members(&self, room: &BotConversation, p: Palette, cx: &Context<Self>) -> Div {
        let invite_room = room.id.clone();
        let coordinator_key = format!("bot-member-{}-coordinator", room.id);
        let coordinator_expanded = self
            .settings
            .bot_layout
            .collapsed_groups
            .get(&coordinator_key)
            .copied()
            .unwrap_or(false);
        let location = self.bot_coordinator_location(
            &room.coordinator,
            self.bot_store.project(&room.project_id),
        );
        let cli = room.coordinator.cli.map_or("自动", BotCli::label);
        let status = room
            .turns
            .last()
            .filter(|turn| turn.status == BotRunStatus::Running)
            .map_or("待命", |_| "工作中");
        let others = self
            .bot_store
            .bots
            .iter()
            .filter(|bot| !bot.hidden && !room.members.contains(&bot.id));
        col().flex_1().min_h_0().child(
            col()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .id("bot-panel-member-list")
                .py(px(6.))
                .child(
                    div().px(px(10.)).pt(px(4.)).pb(px(8.)).child(
                        panel_action("bot-panel-invite", IconName::UserPlus, "邀请助手", false, p)
                            .w_full()
                            .h(px(28.))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.invite_bot_members(&invite_room, window, cx)
                            })),
                    ),
                )
                .child(
                    col()
                        .when(coordinator_expanded, |el| {
                            el.bg(p.raised).border_y_1().border_color(p.line)
                        })
                        .child(
                            panel_member_row(
                                "bot-panel-coordinator-member",
                                self.coordinator_avatar(28., p),
                                "主助手",
                                format!("{status} · {location} · {cli}"),
                                coordinator_expanded,
                                p.dim,
                                p,
                            )
                            .on_click(cx.listener(
                                move |view, event, window, cx| {
                                    if !selecting_bot_text(event, window, cx) {
                                        view.settings
                                            .bot_layout
                                            .collapsed_groups
                                            .insert(coordinator_key.clone(), !coordinator_expanded);
                                        view.schedule_bot_layout_save(cx);
                                    }
                                },
                            )),
                        )
                        .when(coordinator_expanded, |el| {
                            el.child(
                                col()
                                    .pl(px(50.))
                                    .pr(px(12.))
                                    .pb(px(12.))
                                    .gap(px(5.))
                                    .child(panel_metadata(
                                        "位置",
                                        panel_text(location, 12., p.ink),
                                        52.,
                                        p,
                                    ))
                                    .child(panel_metadata(
                                        "CLI",
                                        panel_text(cli, 12., p.ink),
                                        52.,
                                        p,
                                    ))
                                    .when(!room.archived, |details| {
                                        let room_id = room.id.clone();
                                        details.child(
                                            panel_action(
                                                "bot-member-coordinator-settings",
                                                IconName::Settings,
                                                "会话设置",
                                                true,
                                                p,
                                            )
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.open_conversation_settings(&room_id, window, cx);
                                            })),
                                        )
                                    }),
                            )
                        }),
                )
                .children(
                    room.members
                        .iter()
                        .filter_map(|id| self.bot_store.bots.iter().find(|bot| &bot.id == id))
                        .map(|bot| self.bot_member_details(room, bot, false, p, cx)),
                )
                .when(others.clone().next().is_some(), |el| {
                    el.child(
                        panel_subtle("其他助手 · @ 后自动邀请", p)
                            .font_weight(FontWeight::SEMIBOLD)
                            .px(px(12.))
                            .pt(px(12.))
                            .pb(px(4.)),
                    )
                    .children(others.map(|bot| self.bot_member_details(room, bot, true, p, cx)))
                }),
        )
    }

    fn bot_member_details(
        &self,
        room: &BotConversation,
        bot: &BotDefinition,
        other: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let key = format!("bot-member-{}-{}", room.id, bot.id);
        let expanded = self
            .settings
            .bot_layout
            .collapsed_groups
            .get(&key)
            .copied()
            .unwrap_or(false);
        let presence = self.bot_presence(bot);
        let description = if bot.role.is_empty() {
            presence.text.clone()
        } else {
            format!("{} · {}", presence.text, bot.role)
        };
        let ids = room
            .tasks
            .iter()
            .filter(|task| task.bot_id == bot.id)
            .map(|task| format!("#{}", task.seq))
            .collect::<Vec<_>>();
        let dm = bot.id.clone();
        let mention = bot.name.clone();
        let directory = bot.id.clone();
        let (room_id, member_id) = (room.id.clone(), bot.id.clone());
        col()
            .when(expanded, |el| {
                el.bg(p.raised).border_y_1().border_color(p.line)
            })
            .child(
                panel_member_row(
                    format!("bot-member-{}", bot.id),
                    self.bot_assistant_avatar(bot, 28., p, cx),
                    &bot.name,
                    description,
                    expanded,
                    presence.text_color(p),
                    p,
                )
                .on_click(cx.listener(move |view, event, window, cx| {
                    if !selecting_bot_text(event, window, cx) {
                        view.settings
                            .bot_layout
                            .collapsed_groups
                            .insert(key.clone(), !expanded);
                        view.schedule_bot_layout_save(cx);
                    }
                })),
            )
            .when(expanded, |el| {
                el.child(
                    col()
                        .pl(px(50.))
                        .pr(px(12.))
                        .pt(px(7.))
                        .pb(px(12.))
                        .gap(px(5.))
                        .child(panel_metadata("位置", self.bot_route_line(bot, p), 52., p))
                        .when(!bot.working_dir.is_empty(), |el| {
                            el.child(panel_metadata(
                                "目录",
                                copyable_text(format!("member-{}-directory", bot.id), "复制工作目录", bot.working_dir.clone(), |path| panel_mono(path, 11.5, p.ink)),
                                52.,
                                p,
                            ))
                        })
                        .child(panel_metadata(
                            "CLI",
                            panel_text(bot_model_label(bot), 12., p.ink),
                            52.,
                            p,
                        ))
                        .when(!other && !ids.is_empty(), |el| {
                            el.child(panel_metadata(
                                "本会话",
                                panel_text(
                                    format!("{} 项任务 · {}", ids.len(), ids.join(" ")),
                                    12.,
                                    p.ink,
                                ),
                                52.,
                                p,
                            ))
                        })
                        .when(!bot.description.is_empty(), |el| {
                            el.child(
                                copyable_text(format!("member-{}-description", bot.id), "复制简介", bot.description.clone(), |text| {
                                    panel_text(text, 12., p.muted).line_height(px(19.)).mt(px(3.))
                                }),
                            )
                        })
                        .child(
                            row()
                                .mt(px(4.))
                                .gap(px(5.))
                                .flex_wrap()
                                .child(
                                    panel_action(
                                        format!("member-dm-{}", bot.id),
                                        IconName::MessageSquare,
                                        "私聊",
                                        false,
                                        p,
                                    )
                                    .h(px(22.))
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.open_bot_dm(&dm, window, cx)
                                        },
                                    )),
                                )
                                .child(
                                    panel_action(
                                        format!("member-mention-{}", bot.id),
                                        IconName::AtSign,
                                        "提及",
                                        false,
                                        p,
                                    )
                                    .h(px(22.))
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.insert_bot_mention(&mention, window, cx)
                                        },
                                    )),
                                )
                                .child(
                                    panel_action(
                                        format!("member-dir-{}", bot.id),
                                        IconName::SquareTerminal,
                                        "在终端中打开",
                                        false,
                                        p,
                                    )
                                    .h(px(22.))
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            if let Err(error) =
                                                view.open_bot_directory(&directory, window, cx)
                                            {
                                                view.show_bot_ui_error(error, cx);
                                            }
                                        },
                                    )),
                                )
                                .child(
                                    Button::new(format!("member-participation-{}", bot.id))
                                        .ghost()
                                        .h(px(22.))
                                        .px(px(7.))
                                        .child(panel_text(
                                            if other {
                                                "邀请到会话"
                                            } else {
                                                "移出会话"
                                            },
                                            11.5,
                                            p.muted,
                                        ))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            if other {
                                                view.invite_bot_to_active(&member_id, cx);
                                            } else {
                                                view.remove_bot_member(&room_id, &member_id, cx);
                                            }
                                        })),
                                ),
                        ),
                )
            })
    }

    fn bot_profile_detail(
        &self,
        bot: &BotDefinition,
        room: Option<&BotConversation>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let dm = room.is_some_and(|room| room.direct_bot_id.as_deref() == Some(bot.id.as_str()));
        let presence = self.bot_presence(bot);
        let waiting = self
            .bot_store
            .conversations
            .iter()
            .flat_map(|room| room.tasks.iter().map(move |task| (room, task)))
            .filter(|(_, task)| task.bot_id == bot.id && task.status == TaskStatus::WaitingUser)
            .max_by_key(|(_, task)| task.created_at);
        let status = waiting
            .and_then(|(_, task)| task.question.as_ref())
            .and_then(|question| question.topic.as_deref())
            .map_or_else(
                || presence.text.clone(),
                |topic| format!("等待你 · {topic}"),
            );
        let waiting = waiting.map(|(room, task)| (room.id.clone(), task.id.clone()));
        let running = presence.text.starts_with("工作中");
        let (edit_intro, edit, dm_bot, directory) = (
            bot.id.clone(),
            bot.id.clone(),
            bot.id.clone(),
            bot.id.clone(),
        );
        let week = bot_week_stats(&self.bot_store.conversations, &bot.id);
        let all_rooms = self.bot_ui.panel.all_rooms;
        let mut records = bot_history(
            &self.bot_store.conversations,
            &bot.id,
            room.map(|room| room.id.as_str()),
            all_rooms,
        )
        .collect::<Vec<_>>();
        records.sort_by_key(|record| std::cmp::Reverse(record.started_at()));
        col()
            .flex_1()
            .min_h_0()
            .child(
                col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .id("bot-profile-detail")
                    .child(
                        col()
                            .px(px(14.))
                            .pt(px(14.))
                            .pb(px(12.))
                            .gap(px(10.))
                            .border_b_1()
                            .border_color(p.line)
                            .child(
                                row()
                                    .gap(px(12.))
                                    .child(self.bot_assistant_avatar(bot, 40., p, cx))
                                    .child(
                                        col()
                                            .gap(px(3.))
                                            .min_w_0()
                                            .child(copyable_text("bot-profile-name", "复制助手名称", bot.name.clone(), |name| {
                                                panel_text(name, 15., p.ink).font_weight(FontWeight::SEMIBOLD).truncate()
                                            }))
                                            .when(!bot.role.is_empty(), |el| {
                                                el.child(
                                                    copyable_text("bot-profile-role", "复制角色", bot.role.clone(), |role| panel_subtle(role, p).truncate()),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                row()
                                    .min_h(px(34.))
                                    .px(px(9.))
                                    .gap(px(7.))
                                    .rounded(px(6.))
                                    .bg(if waiting.is_some() {
                                        panel_caution_fill(p)
                                    } else {
                                        p.base
                                    })
                                    .when(waiting.is_some() || running, |el| {
                                        el.child(status_glyph(
                                            if waiting.is_some() {
                                                TaskStatus::WaitingUser
                                            } else {
                                                TaskStatus::Running
                                            },
                                            14.,
                                            p,
                                        ))
                                    })
                                    .child(
                                        panel_text(
                                            status,
                                            12.,
                                            if waiting.is_some() { p.warn } else { p.muted },
                                        )
                                        .flex_1()
                                        .min_w_0()
                                        .truncate(),
                                    )
                                    .when_some(waiting, |el, (room, task)| {
                                        el.child(
                                            panel_link("bot-profile-go-wait", "去处理", p)
                                                .on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        if view.bot_ui.active.as_deref()
                                                            != Some(&room)
                                                        {
                                                            view.select_bot_thread(
                                                                room.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                        view.focus_bot_task_card(&task, cx);
                                                    },
                                                )),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        panel_profile_section(p)
                            .child(panel_profile_label("执行位置", p))
                            .child(self.bot_route_line(bot, p))
                            .when(!bot.working_dir.is_empty(), |el| {
                                el.child(copyable_text("bot-profile-directory", "复制工作目录", bot.working_dir.clone(), |path| panel_mono(path, 11.5, p.dim)))
                            }),
                    )
                    .child(
                        panel_profile_section(p)
                            .child(panel_profile_label("CLI 与模型", p))
                            .child(copyable_text("bot-profile-model", "复制 CLI 与模型", bot_model_label(bot), |text| panel_text(text, 12., p.muted)))
                            .when(bot.bypass_permissions, |el| {
                                let label = if matches!(bot.cli, BotCli::Pi | BotCli::Custom) {
                                    "执行权限 · Bypass 请求"
                                } else {
                                    "执行权限 · Bypass"
                                };
                                el.child(panel_text(label, 12., p.warn))
                            }),
                    )
                    .when(!bot.description.is_empty(), |el| {
                        el.child(
                            panel_profile_section(p)
                                .child(row().child(panel_profile_label("简介", p).flex_1()).child(
                                    panel_link("bot-profile-edit-intro", "编辑", p).on_click(
                                        cx.listener(move |view, _, window, cx| {
                                            view.open_bot_form(Some(&edit_intro), window, cx)
                                        }),
                                    ),
                                ))
                                .child(copyable_text("bot-profile-description", "复制简介", bot.description.clone(), |text| {
                                    panel_text(text, 12., p.muted).line_height(px(19.))
                                })),
                        )
                    })
                    .child(
                        panel_profile_section(p)
                            .child(panel_profile_label("本周", p))
                            .child(
                                row().gap(px(8.)).items_stretch().children(
                                    [
                                        (week.0.to_string(), "任务"),
                                        (week.1.to_string(), "完成"),
                                        (week.2, "平均用时"),
                                    ]
                                    .into_iter()
                                    .map(|(value, label)| {
                                        col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.))
                                            .rounded(px(6.))
                                            .px(px(8.))
                                            .py(px(6.))
                                            .bg(p.base)
                                            .child(
                                                panel_text(value, 15., p.ink)
                                                    .font_weight(FontWeight::SEMIBOLD),
                                            )
                                            .child(panel_subtle(label, p))
                                    }),
                                ),
                            ),
                    )
                    .child(
                        panel_profile_section(p)
                            .child(
                                row()
                                    .gap(px(6.))
                                    .child(panel_profile_label("历史任务", p).flex_1())
                                    .child(panel_segment(
                                        [
                                            panel_segment_item(
                                                "bot-profile-history-room",
                                                "本会话",
                                                !all_rooms,
                                                p,
                                            )
                                            .on_click(
                                                cx.listener(|view, _, _, cx| {
                                                    view.bot_ui.panel.all_rooms = false;
                                                    cx.notify();
                                                }),
                                            ),
                                            panel_segment_item(
                                                "bot-profile-history-all",
                                                "所有会话",
                                                all_rooms,
                                                p,
                                            )
                                            .on_click(
                                                cx.listener(|view, _, _, cx| {
                                                    view.bot_ui.panel.all_rooms = true;
                                                    cx.notify();
                                                }),
                                            ),
                                        ],
                                        p,
                                    )),
                            )
                            .children(
                                records
                                    .into_iter()
                                    .take(60)
                                    .map(|record| self.panel_history_row(record, p, cx)),
                            ),
                    ),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(8.))
                    .flex_wrap()
                    .border_t_1()
                    .border_color(p.line)
                    .when(!dm, |el| {
                        el.child(
                            panel_action(
                                "bot-profile-dm",
                                IconName::MessageSquare,
                                "私聊",
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| view.open_bot_dm(&dm_bot, window, cx),
                            )),
                        )
                    })
                    .child(
                        panel_action("bot-profile-edit", IconName::SquarePen, "编辑", true, p)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.open_bot_form(Some(&edit), window, cx)
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        panel_action(
                            "bot-profile-directory",
                            IconName::SquareTerminal,
                            "在终端中打开",
                            true,
                            p,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                if let Err(error) = view.open_bot_directory(&directory, window, cx)
                                {
                                    view.show_bot_ui_error(error, cx);
                                }
                            },
                        )),
                    ),
            )
    }

    fn panel_history_row(
        &self,
        record: HistoryRecord<'_>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let room = record.room.id.clone();
        let id = record.id().to_owned();
        let (status, title, elapsed, bot) = match record.kind {
            HistoryKind::Task(task) => (
                task.status,
                format!("#{} {}", task.seq, task_title(task)),
                task_elapsed(record.room, task),
                task.bot_id.clone(),
            ),
            HistoryKind::Legacy(run) => (
                run.status.into(),
                preview(&run.prompt, 100),
                panel_duration(
                    run.finished_at
                        .unwrap_or_else(crate::config::sync_time)
                        .saturating_sub(run.started_at),
                ),
                run.bot_id.clone(),
            ),
        };
        row()
            .id(format!("bot-profile-history-{id}"))
            .min_h(px(36.))
            .gap(px(8.))
            .items_start()
            .py(px(3.))
            .hover(|el| el.bg(p.hover))
            .cursor_pointer()
            .child(
                div()
                    .mt(px(2.))
                    .w(px(16.))
                    .flex_shrink_0()
                    .child(status_glyph(status, 14., p)),
            )
            .child(
                col()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(panel_text(title, 12., p.ink).truncate())
                    .child(panel_subtle(record.room.title.clone(), p).truncate()),
            )
            .child(panel_subtle(elapsed, p).flex_shrink_0())
            .on_click(cx.listener(move |view, _, window, cx| {
                view.open_bot_inspector(&bot, Some(&room), Some(&id), window, cx);
            }))
    }
}

fn bot_model_label(bot: &BotDefinition) -> String {
    let model = if bot.default_model.is_empty() {
        "默认模型"
    } else {
        &bot.default_model
    };
    format!("{} · {model}", bot.cli.label())
}

fn bot_week_stats(rooms: &[BotConversation], bot: &str) -> (usize, usize, String) {
    use chrono::Datelike as _;
    let now = chrono::Local::now();
    let week =
        now.date_naive() - chrono::Days::new(u64::from(now.weekday().num_days_from_monday()));
    let in_week = |timestamp: u64| {
        chrono::DateTime::from_timestamp(timestamp as i64, 0)
            .is_some_and(|date| date.with_timezone(&chrono::Local).date_naive() >= week)
    };
    let mut total = 0;
    let mut done = 0;
    let mut seconds = 0;
    let mut timed = 0;
    for record in bot_history(rooms, bot, None, true) {
        let (started, end, status) = match record.kind {
            HistoryKind::Task(task) => (task.created_at, task.finished_at, task.status),
            HistoryKind::Legacy(run) => (run.started_at, run.finished_at, run.status.into()),
        };
        if in_week(started) {
            total += 1;
            done += usize::from(status == TaskStatus::Succeeded);
            if let Some(end) = end {
                timed += 1;
                seconds += end.saturating_sub(started);
            }
        }
    }
    (
        total,
        done,
        if timed > 0 {
            panel_duration(seconds / timed)
        } else {
            "—".to_owned()
        },
    )
}

fn panel_profile_section(p: Palette) -> Div {
    col()
        .px(px(14.))
        .pt(px(10.))
        .pb(px(12.))
        .gap(px(8.))
        .border_b_1()
        .border_color(p.line)
}

fn panel_profile_label(label: &'static str, p: Palette) -> Div {
    panel_text(label, 11.5, p.dim).font_weight(FontWeight::SEMIBOLD)
}

fn panel_link(id: &'static str, label: &'static str, p: Palette) -> Stateful<Div> {
    row()
        .id(id)
        .min_h(px(18.))
        .px(px(3.))
        .rounded(px(4.))
        .cursor_pointer()
        .hover(|el| el.bg(p.tint))
        .child(panel_text(label, 11.5, p.accent).font_weight(FontWeight::SEMIBOLD))
}

fn panel_metadata(label: &'static str, value: impl IntoElement, width: f32, p: Palette) -> Div {
    row()
        .min_h(px(18.))
        .gap(px(8.))
        .items_start()
        .child(panel_text(label, 12., p.dim).w(px(width)).flex_shrink_0())
        .child(div().min_w_0().flex_1().child(value))
}

fn panel_member_row(
    id: impl Into<ElementId>,
    avatar: Div,
    name: &str,
    subtitle: String,
    expanded: bool,
    color: Hsla,
    p: Palette,
) -> Stateful<Div> {
    row()
        .id(id)
        .w_full()
        .h(px(51.))
        .pl(px(12.))
        .pr(px(8.))
        .gap(px(10.))
        .cursor_pointer()
        .when(!expanded, |el| el.hover(|el| el.bg(p.hover)))
        .child(avatar)
        .child(
            col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(copyable_text("bot-member-name", "复制助手名称", name.to_owned(), |name| {
                    panel_text(name, 13., p.ink).font_weight(FontWeight::MEDIUM).truncate()
                }))
                .child(panel_text(subtitle, 11.5, color).truncate()),
        )
        .child(icon(
            if expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            14.,
            p.dim,
        ))
}
