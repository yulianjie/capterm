use super::*;
use crate::bot::{HistoryUsage, ModelContextUsage};
use crate::workbench::bot_chat::TurnKey;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};

struct MentionOption {
    name: String,
    bot: Option<BotDefinition>,
    member: bool,
}

impl Workbench {
    fn send_bot_update(&mut self, key: &TurnKey, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .active_bot_conversation()
            .is_none_or(|room| room.id != key.room)
            || self.bot_ui.flow.reply.is_some()
        {
            return;
        }
        let value = self.bot_ui.composer.read(cx).value();
        let prompt = image_message(&value, &self.bot_ui.images);
        if prompt.trim().is_empty() {
            self.show_bot_ui_error("请先输入要插入的消息。", cx);
            self.focus_bot_composer(window, cx);
            return;
        }
        match self.steer_bot_round(key, &prompt, window, cx) {
            Ok(()) => {
                self.bot_ui.images.clear();
                self.bot_ui.error = None;
                self.bot_ui
                    .composer
                    .update(cx, |input, cx| input.clean(window, cx));
                self.select_graph_turn(Some(key.turn.clone()), cx);
                self.focus_bot_round(&key.turn, cx);
                self.focus_bot_composer(window, cx);
                cx.notify();
            }
            Err(error) => self.show_bot_ui_error(format!("插话失败 · {error:#}"), cx),
        }
    }

    pub(super) fn bot_composer(
        &self,
        thread: Option<&BotConversation>,
        minimal: bool,
        height: f32,
        p: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let unavailable = thread.is_some_and(|room| {
            room.direct_bot_id.is_some() && self.bot_store.direct_bot(room).is_none()
        });
        if unavailable || thread.is_some_and(|room| room.archived) {
            return row()
                .h(px(44.))
                .flex_shrink_0()
                .justify_center()
                .gap(px(8.))
                .border_t_1()
                .border_color(p.line)
                .bg(p.base)
                .child(icon(IconName::Archive, 14., p.muted))
                .child(
                    muted(
                        if unavailable {
                            "此助手在当前项目中不可用，仅可查看历史记录。"
                        } else {
                            "恢复会话后可继续发送消息"
                        },
                        p,
                    )
                    .text_size(ui_text(12.)),
                );
        }
        let input = self.bot_ui.composer.read(cx);
        let paste_owner = cx.weak_entity();
        let value = input.value();
        let direct = thread.and_then(|room| room.direct_bot_id.as_ref());
        let replying = self.bot_ui.flow.reply.as_ref();
        let steerable = thread
            .filter(|_| direct.is_none() && replying.is_none())
            .map(|room| {
                room.turns
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, turn)| turn.status.is_running())
                    .filter_map(|(i, turn)| {
                        let key = TurnKey::new(&room.id, &turn.id);
                        self.can_stop_bot_round(&key).then(|| {
                            (
                                key,
                                format!(
                                    "插入第 {} 轮 · {}",
                                    i + 1,
                                    preview(
                                        &crate::bot::attachments::message_label(&turn.prompt),
                                        32
                                    )
                                ),
                            )
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let running_rounds = thread.map_or(0, |room| {
            room.turns
                .iter()
                .filter(|turn| turn.status.is_running())
                .count()
        });
        let show_stop = thread.is_some_and(|room| self.has_live_bot_round(&room.id));
        let stop_label = if running_rounds > 1 {
            "停止全部"
        } else {
            "停止本轮"
        };
        let parsed = self.bot_store.project_message(thread, &value, None).ok();
        let selected_task = replying.and_then(|(room, task, _)| {
            self.bot_store
                .conversations
                .iter()
                .find(|r| &r.id == room)?
                .task(task)
        });
        let destination = if let Some((_, _, name)) = replying {
            row()
                .min_w_0()
                .gap(px(6.))
                .child(muted("回复", p).flex_shrink_0())
                .child(
                    muted(name.clone(), p)
                        .id("bot-composer-reply-recipient")
                        .text_color(p.ink)
                        .min_w_0()
                        .truncate()
                        .tooltip(bot_text_tooltip(name.clone())),
                )
                .children(selected_task.map(|task| flow_id(task.seq, p, cx)))
        } else {
            let suffix = if direct.is_some() {
                "（直接执行，不经过主助手）"
            } else if parsed
                .as_ref()
                .is_some_and(|message| message.everyone || !message.assistants.is_empty())
            {
                "· 各自执行"
            } else {
                "（自动分派）"
            };
            row()
                .gap(px(6.))
                .min_w_0()
                .child(muted("发送给", p).flex_shrink_0())
                .child(
                    self.flow_recipients("bot-composer", thread, &value, p)
                        .px(px(5.))
                        .h(px(20.))
                        .rounded_full()
                        .bg(p.hover),
                )
                .child(
                    muted(suffix, p)
                        .id("bot-composer-routing")
                        .min_w_0()
                        .max_w(relative(0.45))
                        .truncate()
                        .tooltip(bot_text_tooltip(suffix)),
                )
        };
        let model_value = self.bot_ui.model.read(cx).value();
        let model_bot = direct.cloned().or_else(|| {
            parsed.as_ref().and_then(|message| {
                (message.assistants.len() == 1 && !message.everyone)
                    .then(|| message.assistants[0].clone())
            })
        });
        let coordinator_model = replying.is_none()
            && direct.is_none()
            && (value.trim().is_empty()
                || parsed
                    .as_ref()
                    .is_some_and(|message| !message.everyone && message.assistants.is_empty()));
        let context = thread.map(|thread| {
            if replying.is_some() {
                let run = selected_task
                    .and_then(|task| task.run_id.as_deref())
                    .and_then(|id| thread.runs.iter().find(|run| run.id == id));
                run.map_or(ContextIndicator::Model(None, None), |run| {
                    if let Some(usage) = run.context_usage {
                        ContextIndicator::Model(Some(usage), None)
                    } else {
                        self.bot_ui
                            .flow
                            .reply_context
                            .as_ref()
                            .filter(|(id, _)| id == &run.id)
                            .map_or(
                                ContextIndicator::Model(None, None),
                                |(_, usage)| match usage {
                                    Some(usage) => ContextIndicator::Model(Some(*usage), None),
                                    None => ContextIndicator::Loading,
                                },
                            )
                    }
                })
            } else if direct.is_none()
                && parsed
                    .as_ref()
                    .is_none_or(|message| !message.everyone && message.assistants.is_empty())
            {
                let snapshot = thread.last_coordinator_usage.as_ref();
                let requested = model_value.trim();
                let usage = snapshot
                    .filter(|s| {
                        !matches!(s.cli, BotCli::OpenCode | BotCli::Dsh)
                            || (requested.is_empty()
                                || s.requested_model.as_deref() == Some(requested))
                                && thread
                                    .turns
                                    .iter()
                                    .rev()
                                    .find(|turn| turn.status.is_running())
                                    .is_none_or(|turn| turn.model == s.requested_model)
                    })
                    .and_then(|s| s.usage);
                ContextIndicator::Model(usage, snapshot.map(|s| s.cli))
            } else {
                ContextIndicator::History(thread.worker_history_usage())
            }
        });
        // Startup can focus the composer before the first focus event arrives.
        let focused = self.bot_ui.composer.focus_handle(cx).is_focused(window);
        let suggestions = if focused {
            self.composer_mentions(thread, cx)
        } else {
            Vec::new()
        };
        let mention_open = !suggestions.is_empty();
        let expanded = self.bot_ui.flow.expanded_editor;
        let compact_images = minimal || height < 600. || window.viewport_size().width < px(640.);
        let images = &self.bot_ui.images;
        let image_band = if images.is_empty() {
            0.
        } else {
            f32::from(super::attachments::attachment_height(compact_images)) + 8.
        };
        let composer_h = if expanded {
            Some(((height - 40.) * 0.7 - 76. - image_band).max(40.))
        } else {
            self.settings
                .bot_layout
                .composer_height
                .map(|h| h.clamp(40., ((height - 40.) * 0.5 - 76. - image_band).max(40.)))
        };
        let mention_h = (height * 0.42)
            .min(330.)
            .min((height - composer_h.unwrap_or(100.) - 124.).max(74.));
        let grip = resize_handle("bot-composer-resize", Axis::Vertical)
            .inside(HandleEdge::Leading)
            .tab_stop(true)
            .on_click(cx.listener(|view, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    view.settings.bot_layout.composer_height = None;
                    view.bot_ui.flow.expanded_editor = false;
                    view.schedule_bot_layout_save(cx);
                }
            }))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                let current = view.settings.bot_layout.composer_height.unwrap_or(40.);
                let step = if event.keystroke.modifiers.shift {
                    32.
                } else {
                    8.
                };
                let maximum = ((height - 40.) * 0.5 - 76.).max(40.);
                let value = match event.keystroke.key.as_str() {
                    "up" => current + step,
                    "down" => current - step,
                    "home" => 40.,
                    "end" => maximum,
                    _ => return,
                };
                view.settings.bot_layout.composer_height = Some(value.clamp(40., maximum));
                view.bot_ui.flow.expanded_editor = false;
                view.schedule_bot_layout_save(cx);
                window.prevent_default();
                cx.stop_propagation();
            }))
            .on_drag(ComposerDrag, |_, _, _, cx| cx.new(|_| ComposerDragGhost))
            .on_drag_move(cx.listener(
                move |view, event: &DragMoveEvent<ComposerDrag>, window, cx| {
                    let height = f32::from(window.viewport_size().height);
                    let raw = height - f32::from(event.event.position.y) - 76.;
                    view.settings.bot_layout.composer_height =
                        Some(raw.clamp(40., ((height - 40.) * 0.5 - 76.).max(40.)));
                    view.bot_ui.flow.expanded_editor = false;
                    view.schedule_bot_layout_save(cx);
                },
            ));
        col()
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.line)
            .bg(p.base)
            .child(grip)
            .child(
                col()
                    .w_full()
                    .max_w(px(908.))
                    .mx_auto()
                    .px(px(if minimal { 10. } else { 24. }))
                    .pt(px(5.))
                    .pb(px(if minimal { 10. } else { 12. }))
                    .child(
                        row()
                            .min_w_0()
                            .h(px(24.))
                            .gap(px(6.))
                            .child(destination.overflow_hidden())
                            .when(replying.is_some(), |row| {
                                row.child(
                                    icon_tool("bot-cancel-reply", IconName::X, "取消回复", p)
                                        .h(px(21.))
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.bot_ui.flow.reply = None;
                                            view.bot_ui.flow.reply_context = None;
                                            view.focus_bot_composer(window, cx);
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(div().flex_1())
                            .when(!steerable.is_empty(), |row| {
                                let weak = cx.weak_entity();
                                row.child(
                                    button("bot-steer", "插话", p)
                                        .h(px(22.))
                                        .px(px(6.))
                                        .flex_shrink_0()
                                        .tooltip(
                                            "选择轮次，发送草稿给该轮主助手调整计划，沿用原模型",
                                        )
                                        .dropdown_menu(move |mut menu, _, _| {
                                            for (key, label) in &steerable {
                                                let key = key.clone();
                                                menu = menu.item(menu_action(
                                                    label.clone(),
                                                    &weak,
                                                    move |view, window, cx| {
                                                        view.send_bot_update(&key, window, cx);
                                                    },
                                                ));
                                            }
                                            menu
                                        }),
                                )
                            })
                            .when(!minimal && height >= 600., |row| {
                                row.child(
                                    muted("Enter 发送 · Shift+Enter 换行", p)
                                        .max_w(relative(0.36))
                                        .min_w_0()
                                        .truncate(),
                                )
                            }),
                    )
                    .child(
                        col()
                            .id("bot-composer-box")
                            .relative()
                            .min_w_0()
                            .w_full()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(if focused { p.accent } else { p.line_strong })
                            .bg(p.input)
                            .when(mention_open, |box_| {
                                box_.child(deferred(self.bot_composer_mention_menu(
                                    thread,
                                    &suggestions,
                                    mention_h,
                                    p,
                                    cx,
                                )))
                            })
                            .when(self.bot_ui.show_model && replying.is_none(), |box_| {
                                box_.child(self.bot_composer_model_field(
                                    model_bot,
                                    coordinator_model,
                                    &model_value,
                                    p,
                                    cx,
                                ))
                            })
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .min_w_0()
                                    .children(self.bot_image_attachments(
                                        "bot-composer",
                                        images,
                                        true,
                                        compact_images,
                                        p,
                                        cx,
                                    ))
                                    .child(
                                        Textarea::new(&self.bot_ui.composer)
                                            .aria_label("Bot 会话输入栏")
                                            .on_paste(move |clipboard, _, cx| {
                                                let Some(image) = clipboard
                                                    .entries
                                                    .iter()
                                                    .find_map(|entry| match entry {
                                                        ClipboardEntry::Image(image)
                                                            if !image.bytes.is_empty() =>
                                                        {
                                                            Some(image)
                                                        }
                                                        _ => None,
                                                    })
                                                else {
                                                    return false;
                                                };
                                                paste_owner
                                                    .update(cx, |view, cx| {
                                                        match crate::bot::attachments::save_image(
                                                            image,
                                                        ) {
                                                            Ok(image) => {
                                                                view.bot_ui.images.push(image);
                                                                view.bot_ui.error = None;
                                                                cx.notify();
                                                            }
                                                            Err(error) => view.show_bot_ui_error(
                                                                format!("粘贴图片失败 · {error:#}"),
                                                                cx,
                                                            ),
                                                        }
                                                    })
                                                    .is_ok()
                                            })
                                            .appearance(false)
                                            .bordered(false)
                                            .w_full()
                                            .min_w_0()
                                            .px(px(3.))
                                            .pr(px(32.))
                                            .py(px(0.))
                                            .text_size(ui_text(13.))
                                            .line_height(ui_text(20.))
                                            .when_some(composer_h, |area, h| area.h(px(h))),
                                    )
                                    .child(
                                        div().absolute().top_1().right_1().child(
                                            icon_tool(
                                                "bot-expand-editor",
                                                if expanded {
                                                    IconName::Minimize2
                                                } else {
                                                    IconName::Maximize2
                                                },
                                                if expanded {
                                                    "收起编辑器"
                                                } else {
                                                    "展开编辑器"
                                                },
                                                p,
                                            )
                                            .on_click(
                                                cx.listener(|view, _, _, cx| {
                                                    view.bot_ui.flow.expanded_editor =
                                                        !view.bot_ui.flow.expanded_editor;
                                                    cx.notify();
                                                }),
                                            ),
                                        ),
                                    ),
                            )
                            .child(
                                row()
                                    .gap(px(4.))
                                    .min_w_0()
                                    .flex_wrap()
                                    .px(px(6.))
                                    .pt(px(3.))
                                    .pb(px(6.))
                                    .when(minimal, |tools| {
                                        tools.child(self.bot_compact_composer_tools(
                                            replying.is_none(),
                                            p,
                                            cx,
                                        ))
                                    })
                                    .when(!minimal, |tools| {
                                        tools
                                            .child(
                                                composer_tool(
                                                    "bot-mention",
                                                    IconName::AtSign,
                                                    "成员",
                                                    p,
                                                )
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.open_composer_mentions(window, cx)
                                                })),
                                            )
                                            .when(replying.is_none(), |tools| {
                                                tools.child(
                                                    composer_tool(
                                                        "bot-model-toggle",
                                                        IconName::Sparkles,
                                                        if model_value.is_empty() {
                                                            "模型：默认".to_owned()
                                                        } else {
                                                            format!("模型：{model_value}")
                                                        },
                                                        p,
                                                    )
                                                    .dropdown_caret(true)
                                                    .max_w(px(160.))
                                                    .min_w_0()
                                                    .when(self.bot_ui.show_model, |tool| {
                                                        tool.bg(p.hover)
                                                    })
                                                    .on_click(cx.listener(|view, _, window, cx| {
                                                        view.toggle_composer_model(window, cx)
                                                    })),
                                                )
                                            })
                                            .child(
                                                composer_tool(
                                                    "bot-attachment",
                                                    IconName::Paperclip,
                                                    "附件",
                                                    p,
                                                )
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.pick_bot_attachment(window, cx)
                                                })),
                                            )
                                    })
                                    .child(
                                        row()
                                            .gap(px(4.))
                                            .ml_auto()
                                            .flex_shrink_0()
                                            .when_some(context, |row, context| {
                                                row.child(context.render(p))
                                            })
                                            .when(show_stop, |row| {
                                                let room = thread
                                                    .map(|room| room.id.clone())
                                                    .unwrap_or_default();
                                                let stop = if minimal {
                                                    Button::new("bot-stop-round")
                                                        .ghost()
                                                        .w(px(28.))
                                                        .px(px(2.))
                                                        .accessibility_label(stop_label)
                                                        .tooltip(stop_label)
                                                        .icon(icon(
                                                            IconName::CircleStop,
                                                            16.,
                                                            p.danger,
                                                        ))
                                                } else {
                                                    button("bot-stop-round", stop_label, p)
                                                        .icon(icon(
                                                            IconName::CircleStop,
                                                            13.,
                                                            p.danger,
                                                        ))
                                                        .text_color(p.danger)
                                                        .border_color(p.danger.opacity(0.45))
                                                };
                                                row.child(stop.h(px(28.)).on_click(cx.listener(
                                                    move |view, _, _, cx| {
                                                        view.stop_bot_rounds(&room, cx)
                                                    },
                                                )))
                                            })
                                            .child(
                                                primary(
                                                    "send-bot-task",
                                                    if minimal { "" } else { "发送" },
                                                    p,
                                                )
                                                .icon(icon(
                                                    IconName::Send,
                                                    if minimal { 15. } else { 13. },
                                                    p.primary_text,
                                                ))
                                                .h(px(28.))
                                                .when(minimal, |button| button.w(px(40.)))
                                                .accessibility_label("发送")
                                                .flex_shrink_0()
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.send_bot_composer(window, cx)
                                                })),
                                            ),
                                    ),
                            ),
                    ),
            )
    }

    pub(in crate::workbench) fn refresh_bot_reply_context(&mut self, cx: &mut Context<Self>) {
        self.bot_ui.flow.reply_context = None;
        let Some((room, task, _)) = &self.bot_ui.flow.reply else {
            return;
        };
        let Some(thread) = self
            .bot_store
            .conversations
            .iter()
            .find(|item| &item.id == room)
        else {
            return;
        };
        let Some(task) = thread.task(task) else {
            return;
        };
        let Some(bot) = self
            .bot_store
            .bots_in_project(&thread.project_id)
            .find(|bot| bot.id == task.bot_id)
        else {
            return;
        };
        let Some(run) = task
            .run_id
            .as_deref()
            .and_then(|id| thread.runs.iter().find(|run| run.id == id))
            .filter(|run| !run.status.is_running() && bot.cli == BotCli::Codex)
        else {
            return;
        };
        let profile = self.bot_profile(&bot.profile_id);
        let Some(session) = run
            .native_session_id()
            .filter(|_| run.matches_binding(bot, profile).unwrap_or(false))
        else {
            return;
        };
        let distribution = crate::bot::wsl::distribution(&bot.profile_id).map(str::to_owned);
        let connection = if crate::bot::on_device(&bot.profile_id) {
            None
        } else {
            let Some(connection) = self
                .bot_tab(&bot.profile_id)
                .and_then(|tab| tab.connection.clone())
            else {
                return;
            };
            Some(connection)
        };
        let reply = self.bot_ui.flow.reply.clone();
        let id = run.id.clone();
        let session = session.to_owned();
        self.bot_ui.flow.reply_context = Some((id.clone(), None));
        let usage = self.runtime.spawn(async move {
            crate::bot::context_usage::codex_usage(
                &session,
                distribution.as_deref(),
                connection.as_deref(),
            )
            .await
        });
        cx.spawn(async move |view, cx| {
            let usage = usage.await.ok().flatten();
            let _ = view.update(cx, |view, cx| {
                let flow = &mut view.bot_ui.flow;
                if flow.reply == reply
                    && flow
                        .reply_context
                        .as_ref()
                        .is_some_and(|(run, _)| run == &id)
                {
                    flow.reply_context = usage.map(|usage| (id, Some(usage)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn bot_compact_composer_tools(
        &self,
        show_model: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.weak_entity();
        icon_tool("bot-compact-tools", IconName::Plus, "输入工具", p).dropdown_menu(
            move |menu, _, _| {
                menu.item(menu_action("@ 成员", &weak, |view, window, cx| {
                    view.open_composer_mentions(window, cx)
                }))
                .when(show_model, |menu| {
                    menu.item(menu_action("模型…", &weak, |view, window, cx| {
                        view.toggle_composer_model(window, cx)
                    }))
                })
                .item(menu_action("附件…", &weak, |view, window, cx| {
                    view.pick_bot_attachment(window, cx)
                }))
            },
        )
    }

    fn bot_composer_model_field(
        &self,
        bot: Option<String>,
        coordinator: bool,
        value: &str,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let label = if coordinator {
            "主助手模型"
        } else {
            "本轮任务模型"
        };
        row()
            .gap(px(6.))
            .px(px(8.))
            .pt(px(6.))
            .min_w_0()
            .child(muted(label, p).flex_shrink_0())
            .child(input(&self.bot_ui.model, label, p).flex_1().min_w_0())
            .when(bot.is_some() || coordinator, |row| {
                row.child(
                    composer_tool(
                        "bot-turn-discover-models",
                        IconName::ListChecks,
                        "选择模型",
                        p,
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_composer_model_picker(bot.as_deref(), window, cx)
                    })),
                )
            })
            .when(!value.is_empty(), |row| {
                row.child(
                    icon_tool("clear-bot-model", IconName::RotateCcw, "恢复默认模型", p).on_click(
                        cx.listener(|view, _, window, cx| {
                            view.bot_ui
                                .model
                                .update(cx, |input, cx| input.clean(window, cx));
                            view.focus_bot_composer(window, cx);
                        }),
                    ),
                )
            })
            .child(
                icon_tool("close-bot-model", IconName::X, "关闭模型输入", p).on_click(
                    cx.listener(|view, _, window, cx| view.toggle_composer_model(window, cx)),
                ),
            )
    }

    fn composer_mentions(&self, room: Option<&BotConversation>, cx: &App) -> Vec<MentionOption> {
        let input = self.bot_ui.composer.read(cx);
        let value = input.value();
        if self.bot_ui.flow.mention_dismissed.as_ref() == Some(&value) {
            return Vec::new();
        }
        let selection = input.selected_range();
        let Some((_, query)) = mention_query(&value, &selection) else {
            return Vec::new();
        };
        let query = query.to_lowercase();
        let mut items: Vec<_> = self
            .bot_store
            .bots_in_project(room.map_or(&self.bot_store.active_project_id, |r| &r.project_id))
            .filter_map(|bot| {
                let name = bot.name.to_lowercase();
                let member = room.is_some_and(|room| room.members.contains(&bot.id));
                (name.starts_with(&query) && (!bot.hidden || member)).then(|| MentionOption {
                    bot: Some(bot.clone()),
                    name: bot.name.clone(),
                    member,
                })
            })
            .collect();
        items.sort_by_key(|item| !item.member);
        if "全体".starts_with(&query) {
            items.push(MentionOption {
                name: "全体".into(),
                bot: None,
                member: false,
            });
        }
        items
    }

    fn bot_composer_mention_menu(
        &self,
        room: Option<&BotConversation>,
        suggestions: &[MentionOption],
        max_height: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let selected = self
            .bot_ui
            .flow
            .mention_index
            .min(suggestions.len().saturating_sub(1));
        let first_other = suggestions
            .iter()
            .position(|item| !item.member && item.bot.is_some());
        let first_member = suggestions.first().is_some_and(|item| item.member);
        let scroll = &self.bot_ui.flow.mention_scroll;
        let options = suggestions.iter().enumerate().map(|(index, item)| {
            let title = if index == 0 && first_member {
                Some("成员")
            } else if Some(index) == first_other {
                Some("其他助手（发送后邀请）")
            } else {
                None
            };
            let name = item.name.clone();
            let selected_item = index == selected;
            let option = row()
                .id(("mention-option", index))
                .h(px(37.))
                .flex_shrink_0()
                .w_full()
                .px(px(7.))
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|style| style.bg(p.hover))
                .when(selected_item, |row| row.bg(p.hover))
                .when_some(item.bot.as_ref(), |row, bot| {
                    let presence = self.bot_presence(bot, room);
                    let color = presence.color(p);
                    row.child(bot_avatar(
                        &bot.name,
                        avatar_color(&bot.color),
                        bot.avatar.as_ref(),
                        22.,
                        p,
                    ))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(heading(bot.name.clone()))
                            .when(!bot.role.is_empty(), |row| {
                                row.child(muted(bot.role.clone(), p).truncate())
                            }),
                    )
                    .child(
                        muted(presence.text, p)
                            .text_color(color)
                            .flex_shrink_0()
                            .max_w(px(112.))
                            .truncate(),
                    )
                })
                .when(item.bot.is_none(), |row| {
                    row.child(icon(IconName::Users, 15., p.muted))
                        .child(heading("@全体"))
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.insert_bot_mention(&name, window, cx)
                }));
            col()
                .flex_shrink_0()
                .when_some(title, |col, title| {
                    col.child(muted(title, p).px(px(7.)).pt(px(5.)))
                })
                .child(option)
        });
        col()
            .absolute()
            .bottom_full()
            .left_0()
            .w(px(334.))
            .max_w_full()
            .rounded(px(8.))
            .bg(p.raised)
            .border_1()
            .border_color(p.line_strong)
            .shadow_lg()
            .child(
                col()
                    .id("bot-composer-mentions")
                    .occlude()
                    .max_h(px(max_height))
                    .overflow_y_scroll()
                    .track_scroll(scroll)
                    .rounded(px(8.))
                    .pl(px(4.))
                    .pr(px(9.))
                    .py(px(4.))
                    .children(options),
            )
            .child(Scrollbar::vertical(scroll).mode(ScrollbarMode::Always))
    }

    pub(in crate::workbench) fn handle_composer_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = keystroke.key.as_str();
        if self
            .active_bot_conversation()
            .is_some_and(|room| room.archived)
            || keystroke.modifiers.modified()
            || !matches!(key, "up" | "down" | "enter" | "tab" | "escape")
        {
            return false;
        }
        if !self.bot_ui.composer.focus_handle(cx).is_focused(window)
            || self.bot_ui.composer.update(cx, |input, cx| {
                input.marked_text_range(window, cx).is_some()
            })
        {
            return false;
        }
        let options = self.composer_mentions(self.active_bot_conversation(), cx);
        if options.is_empty() {
            if key == "escape" && self.bot_ui.flow.expanded_editor {
                self.bot_ui.flow.expanded_editor = false;
                cx.notify();
                return true;
            }
            return false;
        }
        let index = self.bot_ui.flow.mention_index.min(options.len() - 1);
        match key {
            "up" | "down" => {
                let step = if key == "up" { options.len() - 1 } else { 1 };
                let next = (index + step) % options.len();
                self.bot_ui.flow.mention_index = next;
                self.bot_ui.flow.mention_scroll.scroll_to_item(next);
            }
            "enter" | "tab" => self.insert_bot_mention(&options[index].name, window, cx),
            "escape" => {
                self.bot_ui.flow.mention_dismissed = Some(self.bot_ui.composer.read(cx).value())
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    fn open_composer_mentions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bot_ui.composer.update(cx, |input, cx| {
            if input.marked_text_range(window, cx).is_some() {
                return;
            }
            let value = input.value();
            let selection = input.selected_range();
            if mention_query(&value, &selection).is_none() {
                let start = value[..selection.start].encode_utf16().count();
                let end = value[..selection.end].encode_utf16().count();
                let space = selection.start > 0
                    && value[..selection.start]
                        .chars()
                        .next_back()
                        .is_some_and(|ch| !ch.is_whitespace());
                input.replace_text_in_range(
                    Some(start..end),
                    if space { " @" } else { "@" },
                    window,
                    cx,
                );
            }
        });
        self.bot_ui.flow.mention_dismissed = None;
        self.focus_bot_composer(window, cx);
        cx.notify();
    }

    fn toggle_composer_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bot_ui.show_model = !self.bot_ui.show_model;
        if self.bot_ui.show_model {
            self.bot_ui.model.focus_handle(cx).focus(window, cx);
        } else {
            self.focus_bot_composer(window, cx);
        }
        cx.notify();
    }

    fn pick_bot_attachment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要插入的文件".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = prompt.await;
            let _ = view.update_in(cx, |view, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    let text = paths
                        .iter()
                        .map(|path| format!("\"{}\"", path.display()))
                        .collect::<Vec<_>>()
                        .join(" ");
                    view.insert_bot_attachment(&text, window, cx);
                }
                Ok(Err(error)) => view.show_bot_ui_error(error, cx),
                _ => {}
            });
        })
        .detach();
    }

    fn insert_bot_attachment(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.bot_ui.composer.update(cx, |input, cx| {
            let value = input.value();
            let range = input.selected_range();
            let start = value[..range.start].encode_utf16().count();
            let end = value[..range.end].encode_utf16().count();
            let before = value[..range.start]
                .chars()
                .next_back()
                .is_some_and(|ch| !ch.is_whitespace());
            let after = value[range.end..]
                .chars()
                .next()
                .is_some_and(|ch| !ch.is_whitespace());
            let text = format!(
                "{}{text}{}",
                if before { " " } else { "" },
                if after { " " } else { "" }
            );
            input.replace_text_in_range(Some(start..end), &text, window, cx);
        });
        self.focus_bot_composer(window, cx);
    }
}

enum ContextIndicator {
    History(HistoryUsage),
    Model(Option<ModelContextUsage>, Option<BotCli>),
    Loading,
}

impl ContextIndicator {
    fn render(self, p: Palette) -> impl IntoElement {
        let coordinator = match &self {
            Self::Model(_, Some(cli)) => Some(format!("最近一次主助手调用 · {}", cli.label())),
            _ => None,
        };
        let (title, detail, meter, percentages, loading) = match self {
            Self::History(HistoryUsage { used, budget }) => (
                "会话历史预算",
                format!("已用 {used} / 共 {budget} 字节"),
                Some((used as u64, budget as u64)),
                Some(format!(
                    "已用 {}% · 剩余 {}%",
                    100 - remaining_percent(used as u64, budget as u64),
                    remaining_percent(used as u64, budget as u64),
                )),
                false,
            ),
            Self::Model(Some(sample), cli) => {
                let used = sample.used;
                let window = sample.window.filter(|&window| window > 0);
                let remaining = sample.remaining.or_else(|| {
                    (!sample.estimated && cli != Some(BotCli::Claude))
                        .then(|| {
                            window
                                .zip(used)
                                .map(|(window, used)| window.saturating_sub(used))
                        })
                        .flatten()
                });
                let request_usage = cli == Some(BotCli::OpenCode);
                let occupied = if sample.estimated {
                    "估算已用"
                } else if request_usage || cli == Some(BotCli::Pi) {
                    "上次请求用量"
                } else {
                    "已用"
                };
                let available = if sample.estimated {
                    "估算剩余"
                } else if request_usage {
                    "推算剩余"
                } else {
                    "剩余"
                };
                let used_label = used.map_or("用量未知".to_owned(), |used| {
                    format!("{occupied} {used} token")
                });
                let window_label = window.map_or("窗口大小未知".to_owned(), |window| {
                    format!("窗口 {window} token")
                });
                let remaining_label = remaining.map_or("剩余未知".to_owned(), |remaining| {
                    format!("{available} {remaining} token")
                });
                let meter = window
                    .zip(remaining)
                    .map(|(window, free)| (window.saturating_sub(free), window));
                let percentages = meter.map(|(used, capacity)| {
                    let percent = remaining_percent(used, capacity);
                    if sample.estimated || sample.remaining.is_some() {
                        format!("{available} {percent}%")
                    } else {
                        format!("已用 {}% · 剩余 {percent}%", 100 - percent)
                    }
                });
                (
                    "模型上下文",
                    format!("{used_label} · {window_label} · {remaining_label}"),
                    meter,
                    percentages,
                    false,
                )
            }
            Self::Model(None, _) => (
                "上下文未知",
                "CLI 尚未提供完整的用量和窗口大小".to_owned(),
                None,
                None,
                false,
            ),
            Self::Loading => (
                "读取上下文…",
                "正在读取该任务的原生 CLI 会话用量".to_owned(),
                None,
                None,
                true,
            ),
        };
        let progress = meter
            .map(|(used, capacity)| {
                let color = if remaining_percent(used, capacity) <= 20 {
                    p.warn
                } else {
                    p.muted
                };
                (used.min(capacity) as f32 / capacity as f32, color)
            })
            .or_else(|| loading.then(|| (0.25, p.muted.opacity(0.55))));

        row()
            .id("bot-context-remaining")
            .flex_shrink_0()
            .size(px(24.))
            .justify_center()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        let center = bounds.center();
                        if let Some((used, color)) = progress {
                            paint_context_arc(window, center, 1., p.muted.opacity(0.26), false);
                            if used > 0. {
                                paint_context_arc(window, center, used, color, false);
                            }
                        } else {
                            paint_context_arc(window, center, 1., p.muted, true);
                        }
                    },
                )
                .size(px(14.)),
            )
            .tooltip(move |window, cx| {
                let percentages = percentages.clone();
                let detail = detail.clone();
                let coordinator = coordinator.clone();
                Tooltip::element(move |_, _| {
                    col()
                        .gap(px(3.))
                        .text_size(ui_text(12.))
                        .child(muted(title, p))
                        .when_some(coordinator.clone(), |tip, source| {
                            tip.child(muted(source, p))
                        })
                        .when_some(percentages.clone(), |tip, percentages| {
                            tip.child(div().font_weight(FontWeight::SEMIBOLD).child(percentages))
                        })
                        .child(detail.clone())
                })
                .py(px(6.))
                .px(px(9.))
                .build(window, cx)
            })
    }
}

fn paint_context_arc(
    window: &mut Window,
    center: Point<Pixels>,
    fraction: f32,
    color: Hsla,
    dashed: bool,
) {
    let mut path = PathBuilder::stroke(px(1.5));
    if dashed {
        path = path.dash_array(&[px(2.5), px(2.)]);
    }
    let segments = (32. * fraction).ceil() as u32;
    path.move_to(center + point(px(0.), px(-6.)));
    for segment in 1..=segments {
        let angle = std::f32::consts::TAU * fraction * segment as f32 / segments as f32;
        let (sin, cos) = angle.sin_cos();
        path.line_to(center + point(px(6. * sin), px(-6. * cos)));
    }
    if fraction == 1. {
        path.close();
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn remaining_percent(used: u64, capacity: u64) -> u8 {
    (u128::from(capacity.saturating_sub(used)) * 100 / u128::from(capacity)) as u8
}

fn composer_tool(
    id: &'static str,
    glyph: IconName,
    label: impl Into<SharedString>,
    p: Palette,
) -> Button {
    Button::new(id)
        .ghost()
        .label(label)
        .icon(icon(glyph, 13., p.muted))
        .h(px(26.))
        .px(px(8.))
        .gap(px(5.))
        .text_color(p.muted)
        .text_size(ui_text(12.))
}
