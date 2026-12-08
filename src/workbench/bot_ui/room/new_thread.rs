use super::super::conversation_settings::ConversationFields;
use super::*;

use gpui_kit::component::{Placement, checkbox::Checkbox};

struct NewRoomForm {
    title: Entity<InputState>,
    filter: Entity<InputState>,
    first: Entity<TextareaState>,
    conversation: ConversationFields,
    members: RefCell<Vec<String>>,
    coordinator: RefCell<CoordinatorChoice>,
    error: RefCell<Option<String>>,
    show_hidden: Cell<bool>,
    fullscreen: bool,
    _changes: [Subscription; 2],
}

impl NewRoomForm {
    fn close(&self, window: &mut Window, cx: &mut App) {
        if self.fullscreen {
            window.close_sheet(cx);
        } else {
            window.close_dialog(cx);
        }
    }
}

fn room_field_label(title: &'static str, help: impl Into<SharedString>, p: Palette) -> Div {
    row()
        .gap(px(6.))
        .mb(px(7.))
        .child(
            div()
                .text_color(p.muted)
                .text_size(ui_text(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(muted(help, p).text_size(ui_text(10.5)).text_color(p.dim))
}

fn room_dialog_heading(p: Palette) -> Div {
    col()
        .gap(px(4.))
        .flex_1()
        .child(
            div()
                .text_size(ui_text(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .child("新建协作会话"),
        )
        .child(
            muted(
                "主助手只在会话成员之间派工。发送时 @ 其他助手会自动邀请。",
                p,
            )
            .text_size(ui_text(12.))
            .text_color(p.dim),
        )
}

impl Workbench {
    pub(in crate::workbench) fn open_new_bot_thread(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("例如：准备下一版发布"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("搜索助手、角色或主机"));
        let first = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .placeholder("描述目标，@ 指定负责人")
        });
        let members = self
            .bot_store
            .conversations
            .iter()
            .rev()
            .find(|r| r.direct_bot_id.is_none())
            .map(|r| {
                r.members
                    .iter()
                    .filter(|id| self.bot_store.bots.iter().any(|b| &b.id == *id))
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let fullscreen = window.viewport_size().width < px(640.);
        let form = Rc::new(NewRoomForm {
            _changes: [
                cx.subscribe_in(&filter, window, |_, _, _: &InputEvent, w, _| w.refresh()),
                cx.subscribe_in(&first, window, |_, _, _: &InputEvent, w, _| w.refresh()),
            ],
            title,
            filter,
            first,
            conversation: ConversationFields::new("", "", window, cx),
            members: RefCell::new(members),
            coordinator: RefCell::new(self.bot_store.default_coordinator.clone()),
            error: RefCell::new(None),
            show_hidden: Cell::new(false),
            fullscreen,
        });
        let weak = cx.weak_entity();
        let p = Palette::new(self.settings.light);
        if fullscreen {
            window.open_sheet_at(Placement::Bottom, cx, move |sheet, w, cx| {
                let Some(owner) = weak.upgrade() else {
                    return sheet;
                };
                let view = owner.read(cx);
                sheet
                    .size(relative(1.))
                    .p_0()
                    .bg(p.raised)
                    .text_color(p.ink)
                    .resizable(false)
                    .overlay_closable(false)
                    .title(room_dialog_heading(p))
                    .child(view.new_room_fields(&form, &weak, w, cx, p))
                    .footer(view.new_room_actions(&form, &weak, cx, p))
            });
        } else {
            window.open_dialog(cx, move |dialog, w, cx| {
                let Some(owner) = weak.upgrade() else {
                    return dialog;
                };
                let view = owner.read(cx);
                dialog
                    .centered()
                    .w(px(560.).min(w.viewport_size().width - px(32.)))
                    .p_0()
                    .gap_0()
                    .bg(p.raised)
                    .text_color(p.ink)
                    .text_size(ui_text(13.))
                    .border_color(p.line)
                    .rounded(px(10.))
                    .shadow_lg()
                    .entrance(DialogEntrance::None)
                    .close_button(false)
                    .overlay_closable(false)
                    .child(
                        row()
                            .items_start()
                            .px(px(20.))
                            .pt(px(14.))
                            .pb(px(12.))
                            .flex_shrink_0()
                            .gap(px(8.))
                            .border_b_1()
                            .border_color(p.line)
                            .child(room_dialog_heading(p))
                            .child(
                                icon_tool("close-new-room", IconName::X, "关闭 (Esc)", p)
                                    .on_click(|_, w, cx| w.close_dialog(cx)),
                            ),
                    )
                    .child(view.new_room_fields(&form, &weak, w, cx, p))
                    .footer(view.new_room_actions(&form, &weak, cx, p))
            });
        }
    }

    fn new_room_fields(
        &self,
        form: &Rc<NewRoomForm>,
        weak: &WeakEntity<Workbench>,
        w: &Window,
        cx: &App,
        p: Palette,
    ) -> Div {
        col()
            .flex_shrink_0()
            .gap(px(14.))
            .px(px(20.))
            .pt(px(16.))
            .pb(px(10.))
            .child(
                col()
                    .flex_shrink_0()
                    .child(room_field_label("标题", "可留空，用第一条消息生成", p))
                    .child(
                        input(&form.title, "标题", p)
                            .h(px(32.))
                            .text_size(ui_text(13.)),
                    ),
            )
            .child(
                col()
                    .flex_shrink_0()
                    .child(room_field_label("主助手", "负责拆解、分派和汇总", p))
                    .child(self.new_room_coordinator(form, w, p)),
            )
            .child(
                form.conversation
                    .render(form.coordinator.borrow().profile_id(), weak, p),
            )
            .child(self.new_room_members(form, weak, w, cx, p))
            .child(
                col()
                    .flex_shrink_0()
                    .child(room_field_label("第一条消息", "可选", p))
                    .child(
                        Textarea::new(&form.first)
                            .h(px(64.))
                            .w_full()
                            .aria_label("第一条消息")
                            .border_color(p.line)
                            .bg(p.input)
                            .rounded(px(6.))
                            .text_size(ui_text(13.)),
                    ),
            )
    }

    fn new_room_members(
        &self,
        form: &Rc<NewRoomForm>,
        weak: &WeakEntity<Workbench>,
        w: &Window,
        cx: &App,
        p: Palette,
    ) -> Div {
        let members = form.members.borrow();
        let hidden_count = self
            .bot_store
            .bots
            .iter()
            .filter(|b| b.hidden && !members.contains(&b.id))
            .count();
        let query = form.filter.read(cx).value().trim().to_lowercase();
        let mut list = col()
            .id("room-members-list")
            .max_h(px(230.))
            .overflow_y_scroll();
        let mut shown = 0;
        for bot in &self.bot_store.bots {
            let selected = members.contains(&bot.id);
            let host = self.bot_host_label(bot);
            if (bot.hidden && !form.show_hidden.get() && !selected)
                || !(query.is_empty()
                    || [bot.name.as_str(), bot.role.as_str(), host.as_str()]
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query)))
            {
                continue;
            }
            shown += 1;
            let presence = self.bot_presence(bot);
            let tone = presence.text_color(p);
            let avatar = navigation::presence_avatar(bot, 28., &presence, p.input, p, cx);
            let id = bot.id.clone();
            let form = form.clone();
            let compact = w.viewport_size().width < px(540.);
            list = list.child(
                Checkbox::new(format!("choose-{id}"))
                    .checked(selected)
                    .accessibility_label(format!("{} · {}", bot.name, presence.text))
                    .w_full()
                    .h(px(46.))
                    .px(px(12.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(0.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(p.line)
                    .hover(|e| e.bg(p.hover))
                    .cursor_pointer()
                    .child(
                        row()
                            .flex_1()
                            .gap(px(10.))
                            .child(avatar)
                            .child(
                                col()
                                    .flex_1()
                                    .child(
                                        row()
                                            .gap(px(6.))
                                            .child(
                                                heading(bot.name.clone())
                                                    .text_size(ui_text(13.))
                                                    .truncate(),
                                            )
                                            .child(
                                                muted(presence.text, p)
                                                    .min_w_0()
                                                    .text_size(ui_text(11.5))
                                                    .text_color(tone)
                                                    .truncate(),
                                            ),
                                    )
                                    .child(
                                        muted(bot.role.clone(), p)
                                            .text_size(ui_text(11.5))
                                            .text_color(p.dim)
                                            .truncate(),
                                    ),
                            )
                            .when(!compact, |r| {
                                r.child(
                                    muted(host, p)
                                        .flex_shrink_0()
                                        .max_w(px(126.))
                                        .text_size(ui_text(11.5))
                                        .text_color(p.dim)
                                        .truncate(),
                                )
                            }),
                    )
                    .on_change(move |selected, w, _| {
                        let mut members = form.members.borrow_mut();
                        if !selected {
                            members.retain(|member| member != &id);
                            form.error.replace(None);
                        } else if members.len() < 8 {
                            members.push(id.clone());
                            form.error.replace(None);
                        } else {
                            form.error.replace(Some("每个会话最多 8 位助手。".into()));
                        }
                        w.refresh();
                    }),
            );
        }
        if shown == 0 {
            list = list.child(
                div()
                    .px(px(12.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(p.line)
                    .child(muted(
                        if self.bot_store.bots.is_empty() {
                            "还没有助手"
                        } else {
                            "没有匹配的助手"
                        },
                        p,
                    )),
            );
        }
        let more = form.clone();
        let new_bot = weak.clone();
        let footer = row()
            .gap(px(8.))
            .min_h(px(32.))
            .px(px(12.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.line)
            .bg(p.panel)
            .when(hidden_count > 0, |r| {
                r.child(
                    Button::new("new-room-hidden")
                        .ghost()
                        .h(px(26.))
                        .p_0()
                        .text_color(p.dim)
                        .text_size(ui_text(12.))
                        .child(
                            row()
                                .gap(px(7.))
                                .child(icon(
                                    if form.show_hidden.get() {
                                        IconName::Eye
                                    } else {
                                        IconName::EyeOff
                                    },
                                    14.,
                                    p.dim,
                                ))
                                .child(if form.show_hidden.get() {
                                    "收起已隐藏的助手".into()
                                } else {
                                    format!("还有 {hidden_count} 位已隐藏的助手")
                                }),
                        )
                        .on_click(move |_, w, _| {
                            more.show_hidden.set(!more.show_hidden.get());
                            w.refresh();
                        }),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("new-room-new-assistant")
                    .ghost()
                    .h(px(26.))
                    .p_0()
                    .text_size(ui_text(12.))
                    .text_color(p.accent)
                    .child(
                        row()
                            .gap(px(5.))
                            .child(icon(IconName::UserPlus, 12., p.accent))
                            .child("新建助手"),
                    )
                    .on_click(move |_, w, cx| {
                        let _ = new_bot.update(cx, |v, cx| v.open_bot_form_from_room(w, cx));
                    }),
            );
        col()
            .flex_shrink_0()
            .child(room_field_label(
                "成员",
                format!("已选 {} 位，最多 8 位 · 默认勾选上次的成员", members.len()),
                p,
            ))
            .child(
                col()
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(p.input)
                    .child(
                        input(&form.filter, "搜索助手、角色或主机", p)
                            .bordered(false)
                            .h(px(31.))
                            .text_size(ui_text(13.))
                            .prefix(icon(IconName::Search, 14., p.dim)),
                    )
                    .child(list)
                    .child(footer),
            )
    }

    fn new_room_coordinator(&self, form: &Rc<NewRoomForm>, w: &Window, p: Palette) -> Div {
        let field_width = if form.fullscreen {
            ((w.viewport_size().width - px(54.)) / 2.).max(px(96.))
        } else {
            px(254.)
        };
        let choice = form.coordinator.borrow().clone();
        let mut locations = self.wsl_names.clone();
        if let Some(current) = choice
            .distribution
            .as_ref()
            .filter(|d| !locations.contains(d))
        {
            locations.push(current.clone());
        }
        let host_form = form.clone();
        let cli_form = form.clone();
        row()
            .gap(px(10.))
            .child(
                Button::new("new-room-host")
                    .ghost()
                    .h(px(32.))
                    .w(field_width)
                    .px(px(8.))
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(6.))
                    .min_w_0()
                    .bg(p.input)
                    .dropdown_caret(true)
                    .accessibility_label("主助手运行位置")
                    .child(
                        row()
                            .flex_1()
                            .gap(px(6.))
                            .child(icon(IconName::Laptop, 14., p.muted))
                            .child(
                                div().truncate().text_size(ui_text(13.)).child(
                                    choice
                                        .distribution
                                        .as_ref()
                                        .map_or_else(|| "本机".into(), |d| format!("WSL · {d}")),
                                ),
                            ),
                    )
                    .dropdown_menu(move |mut menu, _, _| {
                        for location in
                            std::iter::once(None).chain(locations.iter().cloned().map(Some))
                        {
                            let form = host_form.clone();
                            menu = menu.item(
                                PopupMenuItem::new(
                                    location
                                        .as_ref()
                                        .map_or_else(|| "本机".into(), |d| format!("WSL · {d}")),
                                )
                                .checked(location == choice.distribution)
                                .on_click(move |_, w, cx| {
                                    let mut choice = form.coordinator.borrow_mut();
                                    if choice.distribution != location {
                                        choice.distribution.clone_from(&location);
                                        choice.executable.clear();
                                        form.conversation.clear_directory(w, cx);
                                        form.error.replace(None);
                                    }
                                    w.refresh();
                                }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                Button::new("new-room-cli")
                    .ghost()
                    .h(px(32.))
                    .w(field_width)
                    .px(px(8.))
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(6.))
                    .min_w_0()
                    .bg(p.input)
                    .dropdown_caret(true)
                    .accessibility_label("主助手 CLI")
                    .child(
                        row()
                            .flex_1()
                            .gap(px(6.))
                            .child(icon(IconName::Bot, 14., p.muted))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(ui_text(13.))
                                    .child(choice.cli.map_or("自动选择 CLI", BotCli::label)),
                            ),
                    )
                    .dropdown_menu(move |mut menu, _, _| {
                        for option in
                            std::iter::once(None).chain(BotCli::BUILTINS.into_iter().map(Some))
                        {
                            let form = cli_form.clone();
                            menu = menu.item(
                                PopupMenuItem::new(option.map_or("自动选择 CLI", BotCli::label))
                                    .checked(option == choice.cli)
                                    .on_click(move |_, w, _| {
                                        let mut choice = form.coordinator.borrow_mut();
                                        if choice.cli != option {
                                            choice.cli = option;
                                            choice.executable.clear();
                                        }
                                        w.refresh();
                                    }),
                            );
                        }
                        menu
                    }),
            )
    }

    fn new_room_actions(
        &self,
        form: &Rc<NewRoomForm>,
        weak: &WeakEntity<Workbench>,
        cx: &App,
        p: Palette,
    ) -> Div {
        let create = |send| {
            let form = form.clone();
            let weak = weak.clone();
            move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                let _ = weak.update(cx, |view, cx| {
                    view.create_room_from_dialog(&form, send, w, cx)
                });
            }
        };
        let cancel = form.clone();
        let actions = row()
            .flex_shrink_0()
            .w_full()
            .gap(px(8.))
            .justify_end()
            .when(!form.fullscreen, |r| {
                r.px(px(16.)).py(px(12.)).border_t_1().border_color(p.line)
            })
            .when(!form.fullscreen, |r| {
                r.child(
                    row()
                        .gap(px(6.))
                        .flex_1()
                        .child(icon(IconName::Info, 13., p.muted))
                        .child(
                            muted("成员可以随时在会话头邀请或移出", p)
                                .text_size(ui_text(12.))
                                .truncate(),
                        ),
                )
            })
            .child(
                button("cancel-new-room", "取消", p)
                    .border_color(p.line_strong)
                    .h(px(28.))
                    .px(px(12.))
                    .on_click(move |_, w, cx| cancel.close(w, cx)),
            )
            .child(
                button("create-collaboration", "创建会话", p)
                    .h(px(28.))
                    .px(px(12.))
                    .on_click(create(false)),
            )
            .child(
                primary("create-collaboration-send", "创建并发送", p)
                    .h(px(28.))
                    .px(px(12.))
                    .disabled(form.first.read(cx).value().trim().is_empty())
                    .on_click(create(true)),
            );
        col()
            .w_full()
            .children(
                form.error
                    .borrow()
                    .as_ref()
                    .map(|text| muted(text.clone(), p).text_color(p.warn).px(px(16.))),
            )
            .child(actions)
    }

    fn create_room_from_dialog(
        &mut self,
        form: &NewRoomForm,
        send: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut title = form.title.read(cx).value().trim().to_owned();
        let first = form.first.read(cx).value().to_string();
        if send && first.trim().is_empty() {
            return;
        }
        if title.is_empty() {
            title = first
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default()
                .chars()
                .filter(|ch| !ch.is_control())
                .take(36)
                .collect();
        }
        let choice = form.coordinator.borrow().clone();
        let members = form.members.borrow().clone();
        let (instructions, directory) = form.conversation.values(cx);
        match self.change_bot_store(
            |store| {
                let id = store.create_conversation(&title)?;
                store.choose_coordinator(Some(&id), choice)?;
                store.configure_conversation(&id, instructions, directory)?;
                let members = members
                    .into_iter()
                    .filter(|id| store.bots.iter().any(|b| &b.id == id))
                    .take(8)
                    .collect();
                let room = store
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == id)
                    .context("会话已不存在")?;
                room.members = members;
                Ok(id)
            },
            cx,
        ) {
            Ok(id) => {
                form.close(w, cx);
                self.select_bot_thread(id, w, cx);
                if !first.trim().is_empty() {
                    self.bot_ui
                        .composer
                        .update(cx, |input, cx| input.set_value(first, w, cx));
                    if send {
                        self.send_bot_composer(w, cx);
                    }
                }
            }
            Err(error) => {
                form.error.replace(Some(error.to_string()));
                w.refresh();
            }
        }
    }
}
