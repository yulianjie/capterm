use super::*;

struct MentionOption {
    name: String,
    bot: Option<BotDefinition>,
    member: bool,
}

impl Workbench {
    pub(super) fn bot_composer(
        &self,
        thread: Option<&BotConversation>,
        minimal: bool,
        height: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        if thread.is_some_and(|room| room.archived) {
            return row()
                .h(px(44.))
                .flex_shrink_0()
                .justify_center()
                .gap(px(8.))
                .border_t_1()
                .border_color(p.line)
                .bg(p.base)
                .child(icon(IconName::Archive, 14., p.muted))
                .child(muted("恢复会话后可继续发送消息", p).text_size(ui_text(12.)));
        }
        let input = self.bot_ui.composer.read(cx);
        let value = input.value();
        let direct = thread.and_then(|room| room.direct_bot_id.as_ref());
        let replying = self.bot_ui.flow.reply.as_ref();
        let running = thread.is_some_and(|room| {
            room.turns.iter().any(|turn| turn.status.is_running())
                || room
                    .tasks
                    .iter()
                    .any(|task| task.status.is_active() || task.status == TaskStatus::WaitingUser)
        });
        let show_stop = running && direct.is_none()
            || thread.is_some_and(|room| {
                room.tasks
                    .iter()
                    .any(|task| task.status == TaskStatus::Running)
            });
        let parsed = parse_message(&value, None, &self.bot_store.bots).ok();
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
                .child(muted("回复", p))
                .child(
                    muted(name.clone(), p)
                        .text_color(p.ink)
                        .min_w_0()
                        .truncate(),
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
                    self.flow_recipients(thread, &value, p)
                        .px(px(5.))
                        .h(px(20.))
                        .rounded_full()
                        .bg(p.hover),
                )
                .child(muted(suffix, p).min_w_0().truncate())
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
        let suggestions = self.composer_mentions(thread, cx);
        let mention_open = !suggestions.is_empty();
        let expanded = self.bot_ui.flow.expanded_editor;
        let composer_h = if expanded {
            Some(((height - 40.) * 0.7 - 76.).max(40.))
        } else {
            self.settings
                .bot_layout
                .composer_height
                .map(|h| h.clamp(40., ((height - 40.) * 0.5 - 76.).max(40.)))
        };
        let focused = self.bot_ui.flow.composer_focused;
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
                            .child(destination)
                            .when(replying.is_some(), |row| {
                                row.child(
                                    icon_tool("bot-cancel-reply", IconName::X, "取消回复", p)
                                        .h(px(21.))
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.bot_ui.flow.reply = None;
                                            view.focus_bot_composer(window, cx);
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(div().flex_1())
                            .when(!minimal && height >= 600., |row| {
                                row.child(muted("Enter 发送 · Shift+Enter 换行", p).truncate())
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
                                box_.child(self.bot_composer_mention_menu(
                                    &suggestions,
                                    height,
                                    p,
                                    cx,
                                ))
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
                                    .child(
                                        Textarea::new(&self.bot_ui.composer)
                                            .aria_label("Bot 会话输入栏")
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
                                    .child(div().flex_1())
                                    .when(show_stop, |row| {
                                        let room =
                                            thread.map(|room| room.id.clone()).unwrap_or_default();
                                        let stop = if minimal {
                                            Button::new("bot-stop-round")
                                                .ghost()
                                                .w(px(28.))
                                                .px(px(2.))
                                                .accessibility_label("停止本轮")
                                                .tooltip("停止本轮")
                                                .icon(icon(IconName::CircleStop, 16., p.danger))
                                        } else {
                                            button("bot-stop-round", "停止本轮", p)
                                                .icon(icon(IconName::CircleStop, 13., p.danger))
                                                .text_color(p.danger)
                                                .border_color(p.danger.opacity(0.45))
                                        };
                                        row.child(stop.h(px(28.)).on_click(cx.listener(
                                            move |view, _, _, cx| view.stop_bot_round(&room, cx),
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
                                        .on_click(
                                            cx.listener(|view, _, window, cx| {
                                                view.send_bot_composer(window, cx)
                                            }),
                                        ),
                                    ),
                            ),
                    ),
            )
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
        if !self.bot_ui.flow.composer_focused
            || self.bot_ui.flow.mention_dismissed.as_ref() == Some(&value)
        {
            return Vec::new();
        }
        let selection = input.selected_range();
        let Some((_, query)) = mention_query(&value, &selection) else {
            return Vec::new();
        };
        let query = query.to_lowercase();
        let mut items: Vec<_> = self
            .bot_store
            .bots
            .iter()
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
        suggestions: &[MentionOption],
        height: f32,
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
        col()
            .id("bot-composer-mentions")
            .absolute()
            .bottom_full()
            .left_0()
            .w(px(334.))
            .max_w_full()
            .max_h(px((height * 0.42).min(330.)))
            .overflow_y_scroll()
            .track_scroll(&self.bot_ui.flow.mention_scroll)
            .rounded(px(8.))
            .bg(p.raised)
            .border_1()
            .border_color(p.line_strong)
            .shadow_lg()
            .p(px(4.))
            .children(suggestions.iter().enumerate().map(|(index, item)| {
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
                    .w_full()
                    .px(px(7.))
                    .gap(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .when(selected_item, |row| row.bg(p.hover))
                    .when_some(item.bot.as_ref(), |row, bot| {
                        let (status, color) = self.bot_display_status(bot, p);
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
                            muted(status, p)
                                .text_color(color)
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
                    .when_some(title, |col, title| {
                        col.child(muted(title, p).px(px(7.)).pt(px(5.)))
                    })
                    .child(option)
            }))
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
                    view.bot_ui.composer.update(cx, |input, cx| {
                        let value = input.value();
                        let range = input.selected_range();
                        let start = value[..range.start].encode_utf16().count();
                        let end = value[..range.end].encode_utf16().count();
                        input.replace_text_in_range(Some(start..end), &text, window, cx);
                    });
                    view.focus_bot_composer(window, cx);
                }
                Ok(Err(error)) => view.show_bot_ui_error(error, cx),
                _ => {}
            });
        })
        .detach();
    }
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
