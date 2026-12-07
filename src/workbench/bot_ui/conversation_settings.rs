use super::*;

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
        let profile = room.coordinator.profile_id();
        let default_dir = self.bot_directory(&profile, cx);
        let directory = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空使用临时目录")
                .default_value(room.working_dir.clone())
        });
        let instructions = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder("为主助手设置此会话的默认指令，可输入多行")
                .default_value(room.instructions.clone())
        });
        let room_id = room_id.to_owned();
        let weak = cx.weak_entity();
        let error = Rc::new(RefCell::new(None::<String>));
        let p = Palette::new(self.settings.light);
        window.open_dialog(cx, move |dialog, window, _| {
            let browse_directory = directory.clone();
            let browse_view = weak.clone();
            let browse_profile = profile.clone();
            let browse_default = default_dir.clone();
            let save_directory = directory.clone();
            let save_instructions = instructions.clone();
            let save_view = weak.clone();
            let save_room = room_id.clone();
            let save_error = error.clone();
            bot_dialog(dialog, "会话设置", window, p)
                .child(
                    col()
                        .id("conversation-settings-fields")
                        .max_h((window.viewport_size().height - px(145.)).max(px(150.)))
                        .overflow_y_scroll()
                        .p(px(14.))
                        .gap(px(12.))
                        .child(
                            col()
                                .gap(px(5.))
                                .child(muted("工作目录", p))
                                .child(
                                    row()
                                        .gap(px(6.))
                                        .child(
                                            input(&directory, "留空使用临时目录", p)
                                                .flex_1()
                                                .min_w_0(),
                                        )
                                        .child(
                                            button("conversation-directory-browse", "浏览…", p)
                                                .on_click(move |_, window, cx| {
                                                    let current = browse_directory
                                                        .read(cx)
                                                        .value()
                                                        .to_string();
                                                    let initial = if current.trim().is_empty() {
                                                        browse_default.clone()
                                                    } else {
                                                        current
                                                    };
                                                    let target = browse_directory.clone();
                                                    let _ = browse_view.update(cx, |view, cx| {
                                                        view.open_bot_folder_picker(
                                                            browse_profile.clone(),
                                                            initial,
                                                            move |path, window, cx| {
                                                                target.update(cx, |input, cx| {
                                                                    input
                                                                        .set_value(path, window, cx)
                                                                });
                                                            },
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        ),
                                )
                                .child(
                                    muted("主助手在此目录中运行；留空时使用临时目录。切换运行环境会清空此设置。", p)
                                        .text_size(ui_text(11.)),
                                ),
                        )
                        .child(
                            col()
                                .gap(px(5.))
                                .child(muted("默认指令", p))
                                .child(
                                    Textarea::new(&instructions)
                                        .aria_label("主会话默认指令")
                                        .w_full()
                                        .bg(p.input)
                                        .border_color(p.line)
                                        .rounded(px(6.)),
                                )
                                .child(
                                    muted("每次主助手处理此会话时都会应用这些指令。", p)
                                        .text_size(ui_text(11.)),
                                ),
                        )
                        .children(
                            error
                                .borrow()
                                .as_ref()
                                .map(|e| muted(e.clone(), p).text_color(p.warn)),
                        ),
                )
                .child(dialog_buttons(p).child(cancel_button(p)).child(
                    primary("save-conversation-settings", "保存", p).on_click(
                        move |_, window, cx| {
                            let directory = save_directory.read(cx).value().trim().to_owned();
                            let instructions = save_instructions.read(cx).value().to_string();
                            let room_id = save_room.clone();
                            let _ = save_view.update(cx, |view, cx| {
                                let result = view.change_bot_store(
                                    |store| {
                                        store.configure_conversation(
                                            &room_id,
                                            instructions,
                                            directory,
                                        )
                                    },
                                    cx,
                                );
                                match result {
                                    Ok(()) => window.close_dialog(cx),
                                    Err(e) => {
                                        save_error.replace(Some(e.to_string()));
                                        window.refresh();
                                    }
                                }
                            });
                        },
                    ),
                ))
        });
    }
}
