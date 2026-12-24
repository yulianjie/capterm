use super::*;
use crate::bot::board::{BoardTask, TaskCaller, TaskStatus};
use gpui_kit::component::resizable::{HandleEdge, resize_handle};

mod attachments;
mod cards;
mod composer;
mod progress;
mod transcript;
mod viewport;
pub(super) use viewport::TranscriptLayout;

#[derive(Clone, Copy)]
struct ComposerDrag;
struct ComposerDragGhost;
impl Render for ComposerDragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Default)]
pub(super) struct FlowUi {
    activity: HashMap<String, bool>,
    handoffs: HashMap<String, bool>,
    pub(super) reply: Option<(String, String, String)>,
    reply_context: Option<(String, composer::ContextIndicator)>,
    pending_scroll: Option<String>,
    pending_round: Option<String>,
    pending_summary: Option<String>,
    dismissed_summary: Option<String>,
    dm_history_open: bool,
    answers: HashMap<String, (Entity<InputState>, Subscription)>,
    highlight: Option<String>,
    highlight_clear: Option<Task<()>>,
    tick: Option<Task<()>>,
    expanded_editor: bool,
    pub(super) mention_index: usize,
    pub(super) mention_dismissed: Option<SharedString>,
    pub(super) mention_scroll: ScrollHandle,
    composer_placeholder: String,
}

fn transcript_page(room: &BotConversation, turn_id: &str) -> Option<usize> {
    room.turns
        .iter()
        .rev()
        .position(|turn| turn.id == turn_id)
        .map(|newer| newer / TRANSCRIPT_PAGE)
}

impl Workbench {
    fn flow_task_scroll_canvas(
        &self,
        task_id: String,
        anchor: ScrollAnchor,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.weak_entity();
        canvas(
            move |_, window, cx| {
                anchor.scroll_to(window, cx);
                // ScrollAnchor sets the offset on the next frame. Repaint then, even
                // when the running task is silent and no output has arrived.
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        if view.bot_ui.flow.pending_scroll.as_deref() == Some(task_id.as_str()) {
                            view.bot_ui.flow.pending_scroll = None;
                            cx.notify();
                        }
                    });
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn flow_pref(&self, key: &str, default: bool) -> bool {
        self.settings
            .bot_layout
            .collapsed_groups
            .get(key)
            .copied()
            .unwrap_or(default)
    }

    fn set_flow_pref(&mut self, key: &str, open: bool, cx: &mut Context<Self>) {
        if self
            .settings
            .bot_layout
            .collapsed_groups
            .insert(key.to_owned(), open)
            != Some(open)
        {
            self.schedule_bot_layout_save(cx);
        }
    }

    fn set_flow_rounds(&mut self, turns: &[String], open: bool, cx: &mut Context<Self>) {
        for id in turns {
            self.settings
                .bot_layout
                .collapsed_groups
                .insert(format!("flow-round:{id}"), open);
        }
        self.schedule_bot_layout_save(cx);
    }

    pub(super) fn sync_bot_flow_inputs(
        &mut self,
        _height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placeholder = self
            .active_bot_conversation()
            .and_then(|room| self.bot_store.direct_bot(room))
            .map_or_else(
                || "输入消息，@ 指定负责人…".to_owned(),
                |bot| format!("给 {} 派活…", bot.name),
            );
        if self.bot_ui.flow.composer_placeholder != placeholder {
            self.bot_ui.flow.composer_placeholder = placeholder.clone();
            self.bot_ui.composer.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
        let waiting = self.active_bot_conversation().map(|room| {
            let tasks = room
                .tasks
                .iter()
                .filter(|task| task.status == TaskStatus::WaitingUser)
                .filter(|task| {
                    task.question
                        .as_ref()
                        .is_some_and(|q| q.allow_text && q.answer.is_none())
                })
                .map(|task| task.id.clone())
                .collect::<Vec<_>>();
            (room.id.clone(), tasks)
        });
        if let Some((room, tasks)) = waiting {
            self.bot_ui.flow.answers.retain(|id, _| tasks.contains(id));
            for task in tasks {
                self.prepare_inline_bot_answer(&room, &task, window, cx);
            }
        } else {
            self.bot_ui.flow.answers.clear();
        }
    }

    fn prepare_inline_bot_answer(
        &mut self,
        room: &str,
        task: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.bot_ui.flow.answers.contains_key(task) {
            let field = cx.new(|cx| InputState::new(window, cx).placeholder("补充说明（可选）"));
            let room_id = room.to_owned();
            let task_id = task.to_owned();
            let events = cx.subscribe_in(&field, window, move |view, field, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        shift: false,
                        secondary: false
                    }
                ) {
                    let text = field.read(cx).value();
                    if !text.trim().is_empty() {
                        if let Err(error) =
                            view.answer_bot_task(&room_id, &task_id, &text, window, cx)
                        {
                            view.show_bot_ui_error(error, cx);
                        }
                    }
                }
            });
            self.bot_ui
                .flow
                .answers
                .insert(task.to_owned(), (field, events));
        }
    }

    pub(super) fn sync_bot_flow_tick(&mut self, cx: &mut Context<Self>) {
        self.sync_resource_bridge_tick(cx);
        let active = self.bot_mode
            && self.active_bot_conversation().is_some_and(|room| {
                room.turns.iter().any(|turn| turn.status.is_running())
                    || room.tasks.iter().any(|task| {
                        task.status.is_active() || task.status == TaskStatus::WaitingUser
                    })
            });
        if active && self.bot_ui.flow.tick.is_none() {
            self.bot_ui.flow.tick = Some(cx.spawn(async move |view, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let keep = view
                        .update(cx, |view, cx| {
                            let active = view.bot_mode
                                && view.active_bot_conversation().is_some_and(|room| {
                                    room.turns.iter().any(|turn| turn.status.is_running())
                                        || room.tasks.iter().any(|task| {
                                            task.status.is_active()
                                                || task.status == TaskStatus::WaitingUser
                                        })
                                });
                            if active {
                                cx.notify();
                            } else {
                                view.bot_ui.flow.tick = None;
                            }
                            active
                        })
                        .unwrap_or(false);
                    if !keep {
                        break;
                    }
                }
            }));
        }
    }
    pub(in crate::workbench) fn focus_bot_round(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        if let Some(room) = self.active_bot_conversation()
            && let Some(page) = transcript_page(room, turn_id)
        {
            self.bot_ui.show_history_page(page);
            self.set_flow_pref(&format!("flow-round:{turn_id}"), true, cx);
            self.bot_ui.flow.pending_summary = None;
            self.bot_ui.flow.pending_scroll = None;
            self.bot_ui.flow.pending_round = Some(turn_id.to_owned());
            cx.notify();
        }
    }
    pub(super) fn focus_bot_task_card(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let Some(room) = self.active_bot_conversation() else {
            return;
        };
        let Some(task) = room.task(task_id) else {
            return;
        };
        let Some(page) = transcript_page(room, &task.turn_id) else {
            return;
        };
        let turn_id = task.turn_id.clone();
        self.bot_ui.show_history_page(page);
        self.set_flow_pref(&format!("flow-round:{turn_id}"), true, cx);
        self.set_flow_pref(&format!("flow-process:{turn_id}"), true, cx);
        self.bot_ui.flow.pending_summary = None;
        self.bot_ui.flow.pending_round = None;
        self.bot_ui.flow.pending_scroll = Some(task_id.to_owned());
        self.bot_ui.flow.highlight = Some(task_id.to_owned());
        let highlight_id = task_id.to_owned();
        self.bot_ui.flow.highlight_clear = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(2))
                .await;
            let _ = view.update(cx, |view, cx| {
                if view.bot_ui.flow.highlight.as_deref() == Some(highlight_id.as_str()) {
                    view.bot_ui.flow.highlight = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
    pub(super) fn bot_flow(
        &self,
        left_hidden: bool,
        right_docked: bool,
        flow_width: Pixels,
        p: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let height = f32::from(viewport.height);
        let thread = self.active_bot_conversation();
        col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(p.base)
            .child(self.bot_thread_header(thread, left_hidden, right_docked, width, height, p, cx))
            .when_some(
                thread.filter(|room| room.direct_bot_id.is_none() && !room.archived),
                |el, room| el.child(self.bot_progress(room, right_docked, width, height, p, cx)),
            )
            .when_some(
                self.bot_ui
                    .error
                    .as_ref()
                    .filter(|error| error.visible_in(thread)),
                |el, error| {
                    el.child(
                        row()
                            .gap(px(8.))
                            .px(px(12.))
                            .py(px(6.))
                            .bg(p.tint)
                            .child(message_text(error.message.clone(), p.danger).flex_1())
                            .child(
                                icon_tool("bot-dismiss-error", IconName::X, "关闭提示", p)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.bot_ui.error = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                },
            )
            .when_some(self.bot_problem.as_ref(), |el, error| {
                el.child(
                    row()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(6.))
                        .bg(p.tint)
                        .child(message_text(error.clone(), p.warn).flex_1())
                        .child(
                            icon_tool("bot-dismiss-problem", IconName::X, "关闭提示", p).on_click(
                                cx.listener(|view, _, _, cx| {
                                    view.bot_problem = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
            })
            .child(self.bot_transcript(thread, width, p, cx))
            .child(self.bot_composer(thread, flow_width, height, p, window, cx))
    }

    fn bot_thread_header(
        &self,
        thread: Option<&BotConversation>,
        left_hidden: bool,
        right_docked: bool,
        width: f32,
        height: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let header = row()
            .h(px(if height < 600. { 44. } else { 48. }))
            .flex_shrink_0()
            .min_w_0()
            .px(px(14.))
            .gap(px(7.))
            .border_b_1()
            .border_color(p.line)
            .when(left_hidden, |header| {
                header.child(
                    icon_tool("bot-left-open", IconName::Menu, "打开导航", p)
                        .on_click(cx.listener(|view, _, _, cx| view.toggle_bot_left(cx))),
                )
            });
        let direct = thread.and_then(|room| self.bot_store.direct_bot(room));
        let header = if let Some(room) = thread.filter(|room| room.archived) {
            let id = room.id.clone();
            header
                .child(
                    selectable_bot_text("bot-room-title", room.title.clone(), |title| {
                        heading(title).text_size(ui_text(14.))
                    })
                    .tooltip(bot_text_tooltip(room.title.clone()))
                    .context_menu({
                        let copy_ids = room_id_menu(room);
                        move |menu, _, _| copy_ids(menu)
                    }),
                )
                .child(flow_dm_chip(IconName::Archive, "已归档".into(), p).flex_shrink_0())
                .child(div().flex_1().min_w_0())
                .child(
                    button("bot-restore-current", "取消归档", p)
                        .h(px(27.))
                        .px(px(8.))
                        .gap(px(6.))
                        .flex_shrink_0()
                        .icon(icon(IconName::ArchiveRestore, 14., p.muted))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.set_bot_room_archived(&id, false, window, cx);
                        })),
                )
        } else if let Some(bot) = direct {
            self.bot_dm_header(header, thread, bot, width, right_docked, p, cx)
        } else if let Some(room) = thread.filter(|room| room.direct_bot_id.is_some()) {
            header
                .child(heading(room.title.clone()).truncate())
                .child(div().flex_1())
        } else {
            self.bot_group_header(header, thread, width, right_docked, p, cx)
        };
        header.children(thread.map(|thread| {
            let id = thread.id.clone();
            let copy_ids = room_id_menu(thread);
            let all_turns: Vec<_> = thread.turns.iter().map(|turn| turn.id.clone()).collect();
            let weak = cx.weak_entity();
            let running = thread.runs.iter().any(|run| run.status.is_running())
                || thread.turns.iter().any(|turn| turn.status.is_running());
            let archived = thread.archived;
            let archive_disabled = !archived && !self.can_archive_bot_room(thread);
            let routes: Vec<_> = self
                .bot_store
                .members(thread)
                .map(|bot| {
                    let label = thread
                        .retries
                        .workers
                        .get(&bot.id)
                        .map_or("未设置", |r| r.cli.label());
                    (format!("{} · {label}", bot.name), bot.id.clone())
                })
                .collect();
            let main = thread
                .retries
                .coordinator
                .as_ref()
                .map_or("未设置", |r| r.cli.label());
            icon_tool("bot-thread-options", IconName::Ellipsis, "会话操作", p).dropdown_menu(
                move |menu, window, cx| {
                    let menu = copy_ids(menu).separator();
                    let id = id.clone();
                    let rename = id.clone();
                    let copy_config = id.clone();
                    let export = id.clone();
                    let archive = id.clone();
                    let collapse = all_turns.clone();
                    let expand = all_turns.clone();
                    let menu = if archived {
                        menu
                    } else {
                        let (routes, owner, room) = (routes.clone(), weak.clone(), id.clone());
                        menu.submenu("失败重试设置", window, cx, move |menu, _, _| {
                            let thread = room.clone();
                            let mut menu = menu
                                .item(menu_action(
                                    format!("主助手 · {main}"),
                                    &owner,
                                    move |view, w, c| {
                                        view.retry_dialog(&thread, RetryTarget::Coordinator, w, c)
                                    },
                                ))
                                .separator();
                            for (label, bot) in &routes {
                                let (thread, bot) = (room.clone(), bot.clone());
                                menu = menu.item(menu_action(
                                    label.clone(),
                                    &owner,
                                    move |view, w, c| {
                                        view.retry_dialog(
                                            &thread,
                                            RetryTarget::Worker(bot.clone()),
                                            w,
                                            c,
                                        )
                                    },
                                ));
                            }
                            menu
                        })
                    };
                    menu.item(menu_action(
                        "重命名…",
                        &weak,
                        move |view, window, cx| view.rename_bot_room(&rename, window, cx),
                    ))
                    .item(menu_action(
                        "复制会话配置…",
                        &weak,
                        move |view, window, cx| view.copy_bot_room_config(&copy_config, window, cx),
                    ))
                    .item(menu_action(
                        "导出 Markdown…",
                        &weak,
                        move |view, window, cx| view.export_bot_room(&export, window, cx),
                    ))
                    .item(
                        menu_action(
                            if archived { "取消归档" } else { "归档" },
                            &weak,
                            move |view, window, cx| {
                                view.set_bot_room_archived(&archive, !archived, window, cx);
                            },
                        )
                        .disabled(archive_disabled),
                    )
                    .item(menu_action(
                        "折叠全部轮次",
                        &weak,
                        move |view, _, cx| {
                            view.set_flow_rounds(&collapse, false, cx);
                        },
                    ))
                    .item(menu_action(
                        "展开全部轮次",
                        &weak,
                        move |view, _, cx| {
                            view.set_flow_rounds(&expand, true, cx);
                        },
                    ))
                    .separator()
                    .item(
                        menu_action("删除会话…", &weak, move |view, window, cx| {
                            view.confirm_bot_removal(&id, Removal::Conversation, window, cx);
                        })
                        .disabled(running),
                    )
                },
            )
        }))
    }

    fn bot_group_header(
        &self,
        header: Div,
        room: Option<&BotConversation>,
        width: f32,
        right_docked: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let limit = if width >= 1200. { 4 } else { 3 };
        let waiting = room.map_or(0, |room| {
            room.tasks
                .iter()
                .filter(|task| task.status == TaskStatus::WaitingUser)
                .count()
        });
        let title = if let Some(room) = room {
            let id = room.id.clone();
            let name = room.title.clone();
            selectable_bot_text("bot-room-title", name.clone(), |text| {
                heading(text).text_size(ui_text(14.))
            })
            .tooltip(bot_text_tooltip(name.clone()))
            .on_click(cx.listener(move |view, event, window, cx| {
                if !selecting_bot_text(event, window, cx) {
                    view.rename_bot_room(&id, window, cx);
                }
            }))
            .context_menu({
                let copy_ids = room_id_menu(room);
                move |menu, _, _| copy_ids(menu)
            })
            .into_any_element()
        } else {
            heading("Bot 工作区")
                .id("bot-room-title")
                .text_size(ui_text(14.))
                .into_any_element()
        };
        header
            .child(title)
            .when_some(room.filter(|_| width >= 640.), |header, room| {
                let members: Vec<_> = self.bot_store.members(room).collect();
                header.when(!members.is_empty(), |header| {
                    header.child(
                        row()
                            .id("bot-header-members")
                            .gap(px(1.))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| view.show_bot_members(cx)))
                            .children(members.iter().take(limit).map(|bot| {
                                bot_avatar(
                                    &bot.name,
                                    avatar_color(&bot.color),
                                    bot.avatar.as_ref(),
                                    24.,
                                    p,
                                )
                            }))
                            .when(members.len() > limit, |group| {
                                group.child(
                                    muted(format!("+{}", members.len() - limit), p).ml(px(3.)),
                                )
                            }),
                    )
                })
            })
            .child(div().flex_1().min_w_0())
            .when(width >= 640., |header| {
                header.child(self.coordinator_picker(room, width, p, cx))
            })
            .when_some(room, |header, room| {
                let id = room.id.clone();
                header.child(
                    icon_tool(
                        "bot-conversation-settings",
                        IconName::Settings,
                        "会话设置",
                        p,
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_conversation_settings(&id, window, cx);
                    })),
                )
            })
            .when(!right_docked, |header| {
                header.child(
                    Button::new("bot-open-panel")
                        .ghost()
                        .h(px(27.))
                        .px(px(5.))
                        .gap(px(5.))
                        .flex_shrink_0()
                        .text_size(ui_text(12.))
                        .text_color(p.muted)
                        .icon(icon(IconName::ListChecks, 16., p.muted))
                        .when(width >= 640., |button| button.label("任务板"))
                        .when(waiting > 0, |button| {
                            button.child(
                                row()
                                    .h(px(16.))
                                    .min_w(px(16.))
                                    .px(px(4.))
                                    .justify_center()
                                    .rounded_full()
                                    .bg(if self.settings.light {
                                        rgb(0xc98500)
                                    } else {
                                        rgb(0x674e27)
                                    })
                                    .text_color(if self.settings.light {
                                        rgb(0xffffff).into()
                                    } else {
                                        p.warn
                                    })
                                    .text_size(ui_text(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(waiting.to_string()),
                            )
                        })
                        .accessibility_label("任务板")
                        .tooltip("任务板 (Ctrl+Shift+B)")
                        .on_click(cx.listener(|view, _, _, cx| view.show_bot_tasks(cx))),
                )
            })
    }

    fn bot_dm_header(
        &self,
        header: Div,
        room: Option<&BotConversation>,
        bot: &BotDefinition,
        width: f32,
        right_docked: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let terminal = bot.id.clone();
        let edit = bot.id.clone();
        let profile = bot.id.clone();
        let room_id = room.map(|room| room.id.clone());
        let terminal_room = room_id.clone();
        let presence = self.bot_presence(bot, room);
        let workspace = self
            .bot_task_directory(bot, room)
            .map(|path| crate::config::display_path(&path))
            .unwrap_or_else(|error| error.to_string());
        let color = presence.color(p);
        let cli = if bot.default_model.is_empty() {
            bot.cli.label().to_owned()
        } else {
            format!("{} · {}", bot.cli.label(), bot.default_model)
        };
        header
            .child(navigation::presence_avatar(
                bot, 32., &presence, p.panel, p, cx,
            ))
            .child(
                col()
                    .min_w_0()
                    .child(
                        selectable_bot_text("bot-dm-name", bot.name.clone(), |name| {
                            heading(name).text_size(ui_text(14.))
                        })
                        .tooltip(bot_text_tooltip(bot.name.clone()))
                        .context_menu({
                            let name = bot.name.clone();
                            let copy_ids = room.map(room_id_menu);
                            move |menu, _, _| {
                                menu.when_some(copy_ids.as_ref(), |menu, copy| copy(menu))
                                    .item(copy_text_item("复制助手名称", name.clone()))
                            }
                        }),
                    )
                    .child(
                        row()
                            .min_w_0()
                            .gap(px(4.))
                            .when(!bot.role.is_empty(), |row| {
                                row.child(muted(format!("{} ·", bot.role), p).truncate())
                            })
                            .child(
                                muted(presence.text, p)
                                    .text_color(color)
                                    .min_w_0()
                                    .truncate(),
                            ),
                    ),
            )
            .when(width >= 900., |header| {
                header.child(
                    row()
                        .min_w_0()
                        .gap(px(5.))
                        .child(
                            flow_dm_chip(IconName::Server, self.flow_bot_location(bot), p)
                                .flex_shrink_0(),
                        )
                        .when(width >= 1200., |meta| {
                            meta.child(
                                flow_dm_chip(IconName::Folder, workspace, p)
                                    .font_family(Theme::global(cx).mono_font_family.clone()),
                            )
                        })
                        .when(width >= 1440., |meta| {
                            meta.child(flow_dm_chip(IconName::Bot, cli, p))
                        }),
                )
            })
            .child(div().flex_1().min_w_0())
            .child(
                icon_tool(
                    "bot-dm-terminal",
                    IconName::SquareTerminal,
                    "在终端中打开",
                    p,
                )
                .flex_shrink_0()
                .on_click(cx.listener(move |view, _, window, cx| {
                    if let Err(error) = view.open_bot_directory_in_room(
                        &terminal,
                        terminal_room.as_deref(),
                        window,
                        cx,
                    ) {
                        view.show_bot_ui_error(error, cx);
                    }
                })),
            )
            .child(
                icon_tool("bot-dm-edit", IconName::SquarePen, "编辑助手", p)
                    .flex_shrink_0()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_bot_form(Some(&edit), window, cx)
                    })),
            )
            .when(!right_docked, |header| {
                header.child(
                    icon_tool("bot-dm-profile", IconName::PanelRight, "助手资料", p)
                        .flex_shrink_0()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.open_bot_inspector(&profile, room_id.as_deref(), None, window, cx);
                        })),
                )
            })
    }

    fn coordinator_picker(
        &self,
        thread: Option<&BotConversation>,
        width: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let chosen = self.selected_coordinator().clone();
        let project = self.active_bot_project();
        let label = self.bot_coordinator_label(&chosen, project);
        let location = self.bot_coordinator_location(&chosen, project);
        let project = project.map(|project| project.id.clone());
        let fixed_location =
            project.is_some() || thread.is_some_and(|r| self.has_live_bot_round(&r.id));
        let busy = thread.is_some_and(|r| !self.can_change_coordinator(&r.id));
        let fallback = thread
            .and_then(|r| r.retries.coordinator.as_ref())
            .map(|r| r.cli.label())
            .unwrap_or("未设置");
        let room = thread.map(|r| r.id.clone());
        let weak = cx.weak_entity();
        let distributions = self.wsl_names.clone();
        Button::new("main-chat-cli")
            .ghost()
            .h(px(27.))
            .min_w_0()
            .max_w(px(220.))
            .px(px(5.))
            .gap(px(5.))
            .when(width >= 900., |button| {
                button
                    .rounded(px(6.))
                    .border_1()
                    .border_color(p.line)
                    .bg(p.raised)
                    .child(self.coordinator_avatar(20., p))
                    .child(heading("主助手").flex_shrink_0())
                    .when(width >= 1200., |button| {
                        button.child(muted(label.clone(), p).truncate())
                    })
                    .dropdown_caret(true)
            })
            .when(width < 900., |button| {
                button.child(self.coordinator_avatar(18., p))
            })
            .tooltip(format!("主助手 · {label}"))
            .accessibility_label(if fixed_location {
                "选择主助手 CLI"
            } else {
                "选择主助手的运行位置和 CLI"
            })
            .disabled(thread.is_some_and(|r| r.archived))
            .dropdown_menu(move |menu, window, cx| {
                let menu = if let Some(id) = &room {
                    let id = id.clone();
                    menu.item(menu_action(
                        format!("主助手备用 CLI · {fallback}…"),
                        &weak,
                        move |view, window, cx| {
                            view.retry_dialog(&id, RetryTarget::Coordinator, window, cx)
                        },
                    ))
                    .separator()
                } else {
                    menu
                };
                if busy {
                    return menu.item(PopupMenuItem::label("决策暂停或本轮结束后可切换主助手"));
                }
                let mut menu = if fixed_location {
                    coordinator_options(
                        menu.item(PopupMenuItem::label(location.clone())),
                        &weak,
                        room.as_deref(),
                        project.as_deref(),
                        chosen.distribution.as_deref(),
                        &chosen,
                    )
                } else {
                    coordinator_options(
                        menu.item(PopupMenuItem::label("本机")),
                        &weak,
                        room.as_deref(),
                        None,
                        None,
                        &chosen,
                    )
                };
                if !fixed_location {
                    for name in &distributions {
                        let (view, room, chosen, distro) =
                            (weak.clone(), room.clone(), chosen.clone(), name.clone());
                        menu = menu.submenu(
                            format!("WSL · {name}"),
                            window,
                            cx,
                            move |menu, _, _| {
                                coordinator_options(
                                    menu,
                                    &view,
                                    room.as_deref(),
                                    None,
                                    Some(&distro),
                                    &chosen,
                                )
                            },
                        );
                    }
                }
                if chosen.cli.is_some_and(BotCli::supports_coordinator_bypass) {
                    let mut choice = chosen.clone();
                    choice.bypass_permissions = !choice.bypass_permissions;
                    menu = menu.separator().item(
                        coordinator_action(
                            "Bypass 权限",
                            &weak,
                            room.as_deref(),
                            project.as_deref(),
                            choice,
                        )
                        .checked(chosen.bypass_permissions),
                    );
                }
                if chosen.cli.is_some() {
                    let room = room.clone();
                    let project = project.clone();
                    let choice = chosen.clone();
                    menu = menu.separator().item(menu_action(
                        "所选 CLI 的程序路径…",
                        &weak,
                        move |view, window, cx| {
                            view.coordinator_path_dialog(
                                room.clone(),
                                project.clone(),
                                choice.clone(),
                                window,
                                cx,
                            );
                        },
                    ));
                }
                if cfg!(windows) && !fixed_location {
                    menu = menu.separator().item(menu_action(
                        "刷新 WSL 发行版",
                        &weak,
                        |view, window, cx| view.refresh_wsl_distributions(true, window, cx),
                    ));
                }
                menu
            })
    }

    fn coordinator_path_dialog(
        &mut self,
        room: Option<String>,
        project: Option<String>,
        choice: CoordinatorChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(choice.executable.clone())
                .placeholder("留空使用环境中的 PATH")
        });
        let p = Palette::new(self.settings.light);
        let label = self.bot_coordinator_label(&choice, self.active_bot_project());
        let view = cx.weak_entity();
        let error = Rc::new(RefCell::new(None::<String>));
        window.open_dialog(cx, move |dialog, window, _| {
            let (room, project, choice, path_value, weak, error_text) = (
                room.clone(),
                project.clone(),
                choice.clone(),
                path.clone(),
                view.clone(),
                error.clone(),
            );
            bot_dialog(dialog, "主对话 CLI 程序路径", window, p)
                .child(
                    col()
                        .p(px(14.))
                        .gap(px(6.))
                        .child(muted(label.clone(), p))
                        .child(input(&path, "所选 CLI 在该环境中的绝对路径", p))
                        .children(
                            error
                                .borrow()
                                .as_ref()
                                .map(|e| muted(e.clone(), p).text_color(p.warn)),
                        ),
                )
                .child(dialog_buttons(p).child(cancel_button(p)).child(
                    primary("save-main-cli-path", "保存", p).on_click(move |_, window, cx| {
                        let mut choice = choice.clone();
                        choice.executable = path_value.read(cx).value().trim().to_owned();
                        let _ = weak.update(cx, |view, cx| {
                            let result = view.change_bot_store(
                                |store| match (&room, &project) {
                                    (None, Some(project)) => {
                                        store.choose_project_coordinator(project, choice)
                                    }
                                    _ => store.choose_coordinator(room.as_deref(), choice),
                                },
                                cx,
                            );
                            match result {
                                Ok(()) => window.close_dialog(cx),
                                Err(e) => {
                                    error_text.replace(Some(e.to_string()));
                                    window.refresh();
                                }
                            }
                        });
                    }),
                ))
        });
    }
}

impl Workbench {
    fn flow_task_avatar(&self, task: &BoardTask, size: f32, p: Palette) -> Div {
        self.task_avatar(task, size, p)
    }

    fn flow_bot_location(&self, bot: &BotDefinition) -> String {
        if let Some(distro) = crate::bot::wsl::distribution(&bot.profile_id) {
            format!("WSL · {distro}")
        } else if crate::bot::on_device(&bot.profile_id) {
            "本机".into()
        } else {
            self.bot_profile(&bot.profile_id)
                .map_or_else(|| bot.profile_id.clone(), |profile| profile.name.clone())
        }
    }

    fn flow_task_run<'a>(&self, room: &'a BotConversation, task: &BoardTask) -> Option<&'a BotRun> {
        room.runs
            .iter()
            .rev()
            .find(|run| run.task_id.as_deref() == Some(task.id.as_str()))
            .map(|run| run.as_ref())
    }

    fn flow_task_chip(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        prefix: &'static str,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let room_id = room.id.clone();
        let task_id = task.id.clone();
        let bot = task.bot_id.clone();
        let title = task.title.clone();
        let sequence = format!("#{}", task.seq);
        row()
            .id(format!("{prefix}-{task_id}"))
            .h(px(20.))
            .px(px(6.))
            .gap(px(5.))
            .min_w_0()
            .max_w(px(300.))
            .rounded(px(4.))
            .bg(p.hover)
            .cursor_pointer()
            .hover(|style| style.bg(p.line))
            .tooltip(bot_text_tooltip(format!("{sequence} {title}")))
            .on_click(cx.listener(move |view, event, window, cx| {
                if !selecting_bot_text(event, window, cx) {
                    cx.stop_propagation();
                    view.open_bot_inspector(&bot, Some(&room_id), Some(&task_id), window, cx);
                }
            }))
            .child(selectable_bot_text(
                "bot-chip-number",
                sequence.clone(),
                |text| {
                    muted(text, p)
                        .font_family(Theme::global(cx).mono_font_family.clone())
                        .flex_shrink_0()
                },
            ))
            .child(selectable_bot_text(
                "bot-chip-title",
                title.clone(),
                |text| {
                    muted(text, p)
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(ui_text(11.5))
                },
            ))
            .context_menu(move |menu, _, _| {
                menu.item(copy_text_item("复制任务标题", title.clone()))
                    .item(copy_text_item("复制任务编号", sequence.clone()))
            })
    }
}

fn flow_card(p: Palette) -> Div {
    col()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(8.))
        .border_1()
        .border_color(p.line)
        .bg(if p.base.l > 0.5 {
            rgb(0xf8f9fb)
        } else {
            rgb(0x171c22)
        })
}

fn flow_dm_chip(glyph: IconName, value: String, p: Palette) -> Div {
    row()
        .h(px(22.))
        .py(px(2.))
        .px(px(6.))
        .gap(px(5.))
        .min_w_0()
        .rounded(px(4.))
        .bg(p.hover)
        .text_color(p.muted)
        .text_size(ui_text(11.5))
        .child(icon(glyph, 12., p.muted))
        .child(div().min_w_0().truncate().child(value))
}

fn flow_card_header() -> Div {
    row()
        .min_w_0()
        .min_h(px(32.))
        .px(px(10.))
        .gap(px(8.))
        .text_size(ui_text(12.))
}

fn flow_message_header(id: &str, name: impl Into<SharedString>, at: u64, p: Palette) -> Div {
    row()
        .h(px(22.))
        .min_w_0()
        .gap(px(8.))
        .child(copyable_text(
            format!("{id}-author"),
            "复制助手名称",
            name,
            |name| heading(name).text_size(ui_text(13.)).flex_shrink_0(),
        ))
        .children(flow_time(at, "%H:%M:%S").map(|time| {
            copyable_text(format!("{id}-time"), "复制时间", time, |time| {
                muted(time, p).flex_shrink_0()
            })
        }))
}

fn flow_id(seq: u64, p: Palette, cx: &Context<Workbench>) -> Div {
    muted(format!("#{seq}"), p)
        .font_family(Theme::global(cx).mono_font_family.clone())
        .flex_shrink_0()
}

fn flow_task_status(status: TaskStatus, label: bool, p: Palette) -> Div {
    let (icon_name, color) = match status {
        TaskStatus::Queued => (IconName::Circle, p.muted),
        TaskStatus::Running => (IconName::LoaderCircle, p.accent),
        TaskStatus::WaitingUser => (IconName::CirclePause, p.warn),
        TaskStatus::Succeeded => (IconName::CircleCheck, p.green),
        TaskStatus::Failed => (IconName::CircleX, p.danger),
        TaskStatus::Cancelled => (IconName::CircleSlash, p.muted),
        TaskStatus::Interrupted => (IconName::Unplug, p.warn),
    };
    row()
        .gap(px(5.))
        .flex_shrink_0()
        .text_size(ui_text(11.5))
        .text_color(color)
        .child(bot_state_icon(icon_name, 13., color))
        .when(label, |element| element.child(status.label()))
}

fn flow_chevron(open: bool, p: Palette) -> gpui_kit::component::Icon {
    icon(
        if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        },
        12.,
        p.muted,
    )
}

fn flow_link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    name: IconName,
    p: Palette,
) -> Button {
    Button::new(id)
        .ghost()
        .label(label)
        .icon(icon(name, 13., p.accent))
        .h(px(24.))
        .px(px(3.))
        .gap(px(5.))
        .text_size(ui_text(12.))
        .text_color(p.accent)
}

fn flow_activity_kind(event: &BotActivity) -> ActivityKind {
    if event.kind != ActivityKind::Note {
        return event.kind;
    }
    let text = event.text.as_str();
    if ["$ ", "> ", "命令", "exec ", "Command: "]
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        ActivityKind::Command
    } else if ["文件：", "修改", "读取"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        ActivityKind::File
    } else if text.starts_with("工具：") {
        ActivityKind::Tool
    } else if text.starts_with("助手报告：") {
        ActivityKind::Report
    } else {
        ActivityKind::Note
    }
}

pub(super) fn flow_activity_text(event: &BotActivity) -> &str {
    if flow_activity_kind(event) == ActivityKind::Command {
        event
            .text
            .strip_prefix("$ ")
            .or_else(|| event.text.strip_prefix("命令："))
            .unwrap_or(&event.text)
    } else {
        &event.text
    }
}

fn flow_running_command(run: &BotRun) -> Option<&BotActivity> {
    if !run.status.is_running() {
        return None;
    }
    run.activity.iter().rev().find(|event| {
        event.running == Some(true) && flow_activity_kind(event) == ActivityKind::Command
    })
}

fn flow_dependencies(room: &BotConversation, task: &BoardTask) -> Option<String> {
    if task.status != TaskStatus::Queued {
        return None;
    }
    let waiting = task
        .depends_on
        .iter()
        .filter_map(|id| room.task(id))
        .filter(|dependency| dependency.status != TaskStatus::Succeeded)
        .map(|dependency| format!("#{}", dependency.seq))
        .collect::<Vec<_>>();
    (!waiting.is_empty()).then(|| format!("等待 {}", waiting.join("、")))
}

fn flow_time(timestamp: u64, format: &str) -> Option<String> {
    let time = chrono::DateTime::from_timestamp(i64::try_from(timestamp).ok()?, 0)?;
    Some(
        time.with_timezone(&chrono::Local)
            .format(format)
            .to_string(),
    )
}

fn flow_task_elapsed(task: &BoardTask, run: Option<&BotRun>) -> String {
    task_seconds(task, run).map_or_else(
        || "—".to_owned(),
        |seconds| format!("{:02}:{:02}", seconds / 60, seconds % 60),
    )
}

pub(super) fn flow_elapsed(start: u64, end: Option<u64>) -> String {
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    let seconds = end.unwrap_or(now).saturating_sub(start);
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn flow_long_elapsed(start: u64, end: Option<u64>) -> String {
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    flow_long_duration(end.unwrap_or(now).saturating_sub(start))
}

pub(super) fn flow_long_duration(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds} 秒")
    } else if seconds < 3600 {
        format!("{} 分 {:02} 秒", seconds / 60, seconds % 60)
    } else {
        format!("{} 小时 {:02} 分", seconds / 3600, seconds / 60 % 60)
    }
}

fn excerpt(text: &str, chars: usize) -> String {
    let mut content: String = text.chars().take(chars).collect();
    if content.len() < text.len() {
        content.push('…');
    }
    content
}

fn summary_steps(reply: &str) -> (&str, Vec<&str>) {
    let mut offset = 0;
    let mut section = None;
    let mut in_fence = false;
    for line in reply.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence
            && matches!(
                line.trim()
                    .trim_start_matches('#')
                    .trim()
                    .trim_end_matches(['：', ':']),
                "下一步" | "Next steps"
            )
        {
            section = Some((offset, offset + line.len()));
        }
        offset += line.len();
    }
    if let Some((start, end)) = section {
        // Keep rich next steps in the Markdown view so their links remain
        // clickable and their formulas are typeset instead of copied as labels.
        if reply[end..].contains(['[', '$'])
            || reply[end..].contains("://")
            || reply[end..].contains(r"\(")
        {
            return (reply, Vec::new());
        }
        let steps = reply[end..]
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let line = line.trim();
                line.strip_prefix("- ")
                    .or_else(|| line.strip_prefix("* "))
                    .map(str::trim)
                    .filter(|text| !text.is_empty() && text.len() <= 1024)
            })
            .collect::<Option<Vec<_>>>();
        if let Some(steps) = steps.filter(|steps| (1..=4).contains(&steps.len())) {
            return (reply[..start].trim_end(), steps);
        }
    }
    (reply, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::{BotConversation, TRANSCRIPT_PAGE, summary_steps, transcript_page};
    use serde_json::json;

    #[test]
    fn task_jump_counts_pages_from_the_latest_turn() {
        let turns: Vec<_> = (0..=TRANSCRIPT_PAGE)
            .map(|i| {
                json!({
                    "id": i.to_string(), "prompt": "work", "started_at": i, "status": "running"
                })
            })
            .collect();
        let room: BotConversation = serde_json::from_value(json!({
            "id":"room", "title":"Room", "turns": turns,
            "tasks":[
                {"id":"older","turn_id":"0","status":"running","request":"first","created_at":0,
                 "bot_id":"bot","bot_name":"Bot","caller":{"kind":"user"}},
                {"id":"newer","turn_id":"1","status":"running","request":"second","created_at":1,
                 "bot_id":"bot","bot_name":"Bot","caller":{"kind":"user"}}
            ]
        }))
        .unwrap();
        assert_eq!(
            transcript_page(&room, &room.task("older").unwrap().turn_id),
            Some(1)
        );
        assert_eq!(
            transcript_page(&room, &room.task("newer").unwrap().turn_id),
            Some(0)
        );
        assert_eq!(transcript_page(&room, "missing"), None);
    }

    #[test]
    fn rich_next_steps_keep_their_markdown_actions() {
        let reply = "完成。\n\n### 下一步\n- [查看报告](docs/result.md)";
        assert_eq!(summary_steps(reply), (reply, Vec::new()));
    }

    #[test]
    fn summary_turns_trailing_suggestions_into_actions_once() {
        let reply = "已完成测试。\n\n### 下一步：\n\n- 发布到测试环境\n* 检查日志";
        assert_eq!(
            summary_steps(reply),
            ("已完成测试。", vec!["发布到测试环境", "检查日志"])
        );
    }

    #[test]
    fn summary_preserves_unstructured_text_and_code() {
        for reply in [
            "已完成测试。\n\n下一步\n- 查看日志\n具体时间待定。",
            "```text\n下一步\n- 保留在代码块内\n```",
            "下一步没有出现在标题中。",
        ] {
            assert_eq!(summary_steps(reply), (reply, Vec::new()));
        }
    }
}
