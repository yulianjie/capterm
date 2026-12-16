use super::*;

#[derive(Clone)]
pub(super) struct ConversationFields {
    directory: Entity<InputState>,
    instructions: Entity<TextareaState>,
    pub(super) grants: Entity<TextareaState>,
}

impl ConversationFields {
    pub(super) fn new(
        directory: &str,
        instructions: &str,
        grants: &str,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Self {
        Self {
            grants: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 4)
                    .placeholder("例：报告 | CapTerm助手 | 远程评审 | /srv/reports")
                    .default_value(grants.to_owned())
            }),
            directory: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("留空时使用临时目录")
                    .default_value(directory.to_owned())
            }),
            instructions: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 6)
                    .placeholder("例如：先列出步骤，再按优先级说明风险。")
                    .default_value(instructions.to_owned())
            }),
        }
    }

    pub(super) fn values(&self, cx: &App) -> (String, String) {
        (
            self.instructions.read(cx).value().to_string(),
            self.directory.read(cx).value().trim().to_owned(),
        )
    }

    pub(super) fn clear_directory(&self, window: &mut Window, cx: &mut App) {
        self.directory
            .update(cx, |input, cx| input.clean(window, cx));
    }

    pub(super) fn render(&self, profile: String, owner: &WeakEntity<Workbench>, p: Palette) -> Div {
        let browse_directory = self.directory.clone();
        let owner = owner.clone();
        col()
            .flex_shrink_0()
            .gap(px(14.))
            .child(
                col()
                    .gap(px(5.))
                    .child(optional_field_label("工作目录", p))
                    .child(
                        row()
                            .gap(px(6.))
                            .child(input(&self.directory, "工作目录", p).flex_1().min_w_0())
                            .child(
                                button("conversation-directory-browse", "浏览…", p).on_click(
                                    move |_, window, cx| {
                                        let target = browse_directory.clone();
                                        let _ = owner.update(cx, |view, cx| {
                                            let value = target.read(cx).value();
                                            let initial = if value.trim().is_empty() {
                                                view.bot_directory(&profile, cx)
                                            } else {
                                                value.trim().to_owned()
                                            };
                                            view.open_bot_folder_picker(
                                                profile.clone(),
                                                initial,
                                                move |path, window, cx| {
                                                    target.update(cx, |input, cx| {
                                                        input.set_value(path, window, cx)
                                                    });
                                                },
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ),
                            ),
                    )
                    .child(muted("切换运行环境时会清空工作目录。", p).text_size(ui_text(11.))),
            )
            .child(self.render_instructions(p))
    }

    pub(super) fn render_instructions(&self, p: Palette) -> Div {
        col()
            .flex_shrink_0()
            .gap(px(5.))
            .child(optional_field_label("默认提示词", p))
            .child(
                Textarea::new(&self.instructions)
                    .aria_label("默认提示词")
                    .w_full()
                    .bg(p.input)
                    .border_color(p.line)
                    .rounded(px(6.)),
            )
            .child(muted("应用于当前会话。留空时使用主助手的内置指令。", p).text_size(ui_text(11.)))
            .child(optional_field_label("跨助手只读授权", p).mt(px(7.)))
            .child(
                Textarea::new(&self.grants).aria_label("跨助手只读授权")
                    .w_full().bg(p.input).border_color(p.line).rounded(px(6.)),
            )
            .child(muted("每行填写「别名 | 读取助手 | 来源助手 | 来源机器上的绝对目录」。读取助手可查看该目录及子目录的文本。删除对应行可撤销。", p).text_size(ui_text(11.)))
    }
}

fn optional_field_label(label: &'static str, p: Palette) -> Div {
    row()
        .gap(px(6.))
        .child(muted(label, p).font_weight(FontWeight::SEMIBOLD))
        .child(muted("可选", p).text_size(ui_text(11.)))
}

impl Workbench {
    pub(super) fn open_conversation_settings(
        &mut self,
        room_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(room) = self
            .bot_store
            .conversations
            .iter()
            .find(|room| room.id == room_id)
        else {
            return;
        };
        if room.archived {
            return;
        }
        let project = self.bot_store.project(&room.project_id).cloned();
        let profile = room.coordinator.profile_id();
        let directory = project
            .as_ref()
            .map_or(room.working_dir.as_str(), |p| &p.working_dir);
        let original = self.bot_store.describe_grants(room);
        let original_grants = room.read_grants.clone();
        let fields = ConversationFields::new(directory, &room.instructions, &original, window, cx);
        let room_id = room_id.to_owned();
        let weak = cx.weak_entity();
        let error = Rc::new(RefCell::new(None::<String>));
        let p = Palette::new(self.settings.light);
        window.open_dialog(cx, move |dialog, window, cx| {
            let save_fields = fields.clone();
            let save_view = weak.clone();
            let save_room = room_id.clone();
            let save_error = error.clone();
            let original = original.clone();
            let original_grants = original_grants.clone();
            let project_scope = weak
                .read_with(cx, |view, _| view.bot_project_scope(project.as_ref(), p))
                .ok();
            bot_dialog(dialog, "会话设置", window, p)
                .child(col().gap(px(14.)).p(px(14.)).children(project_scope).child(
                    if project.is_some() {
                        fields.render_instructions(p)
                    } else {
                        fields.render(profile.clone(), &weak, p)
                    },
                ))
                .footer(
                    col()
                        .children(
                            error
                                .borrow()
                                .as_ref()
                                .map(|e| muted(e.clone(), p).text_color(p.warn).px(px(14.))),
                        )
                        .child(dialog_buttons(p).child(cancel_button(p)).child(
                            primary("save-conversation-settings", "保存", p).on_click(
                                move |_, window, cx| {
                                    let (instructions, directory) = save_fields.values(cx);
                                    let text = save_fields.grants.read(cx).value().to_string();
                                    let _ = save_view.update(cx, |view, cx| {
                                        let grants = if text.trim() != original.trim() {
                                            let Some(room) = view
                                                .bot_store
                                                .conversations
                                                .iter()
                                                .find(|r| r.id == save_room)
                                            else {
                                                return;
                                            };
                                            match view.bot_store.parse_grants(
                                                &text,
                                                &room.members,
                                                |bot| {
                                                    bot.check_project(&room.project_id)?;
                                                    view.assistant_binding(bot)
                                                },
                                            ) {
                                                Ok(grants) => Some(grants),
                                                Err(e) => {
                                                    save_error.replace(Some(e.to_string()));
                                                    window.refresh();
                                                    return;
                                                }
                                            }
                                        } else {
                                            None
                                        };
                                        match view.change_bot_store(
                                            |store| {
                                                store.configure_conversation(
                                                    &save_room,
                                                    instructions,
                                                    directory,
                                                )?;
                                                if let Some(grants) = grants {
                                                    let room = store
                                                        .conversations
                                                        .iter_mut()
                                                        .find(|r| r.id == save_room)
                                                        .context("会话已不存在")?;
                                                    anyhow::ensure!(
                                                        room.read_grants == original_grants,
                                                        "只读授权已变更，请重新打开设置"
                                                    );
                                                    room.set_read_grants(grants)?;
                                                }
                                                Ok(())
                                            },
                                            cx,
                                        ) {
                                            Ok(()) => window.close_dialog(cx),
                                            Err(e) => {
                                                save_error.replace(Some(e.to_string()));
                                                window.refresh();
                                            }
                                        }
                                    });
                                },
                            ),
                        )),
                )
        });
    }
}
