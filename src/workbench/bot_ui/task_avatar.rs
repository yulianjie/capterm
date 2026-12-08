use super::*;
use crate::bot::board::{BoardTask, TaskAvatar};

const OPTIONS: [(TaskAvatar, &str, IconName, u32); 4] = [
    (TaskAvatar::Code, "代码", IconName::SquareTerminal, 0x596dde),
    (TaskAvatar::Review, "检查", IconName::ScanEye, 0x198376),
    (TaskAvatar::Document, "文档", IconName::FileText, 0x8456c2),
    (TaskAvatar::Tool, "工具", IconName::Wrench, 0xb3583e),
];

impl Workbench {
    pub(super) fn task_avatar(&self, task: &BoardTask, size: f32, p: Palette) -> Div {
        if let Some((_, _, glyph, color)) = OPTIONS
            .iter()
            .find(|option| Some(&option.0) == task.avatar.as_ref())
        {
            let foreground: Hsla = rgb(*color).into();
            let glyph_color = if p.base.l > 0.5 { foreground } else { p.ink };
            return row()
                .size(px(size))
                .flex_shrink_0()
                .justify_center()
                .rounded(px((size * 0.22).max(3.)))
                .bg(foreground.opacity(if p.base.l > 0.5 { 0.14 } else { 0.35 }))
                .child(icon(*glyph, size * 0.64, glyph_color));
        }
        if let Some(TaskAvatar::Image(image)) = &task.avatar
            && !image.bytes.is_empty()
        {
            let color = self
                .bot_store
                .bots
                .iter()
                .find(|bot| bot.id == task.bot_id)
                .and_then(|bot| avatar_color(&bot.color));
            return bot_avatar(&task.bot_name, color, Some(image), size, p);
        }
        self.saved_assistant_avatar(&task.bot_id, &task.bot_name, size, p)
    }

    fn pick_task_avatar(
        &mut self,
        room: String,
        task: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self
            .bot_store
            .conversations
            .iter()
            .find(|entry| entry.id == room)
            .and_then(|entry| entry.task(&task))
        else {
            return;
        };
        let expected = row.avatar.clone();
        self.choose_bot_avatar_image(
            "选择任务头像图片",
            window,
            cx,
            move |view, loaded, _, cx| {
                let Some(loaded) = loaded else {
                    return;
                };
                let current = view
                    .bot_store
                    .conversations
                    .iter()
                    .find(|entry| entry.id == room)
                    .and_then(|entry| entry.task(&task));
                if current.is_some_and(|row| row.avatar == expected) {
                    match loaded {
                        Ok(image) => {
                            view.save_task_avatar(&room, &task, Some(TaskAvatar::Image(image)), cx)
                        }
                        Err(error) => {
                            view.show_bot_ui_error(format!("无法更换头像：{error:#}"), cx)
                        }
                    }
                }
            },
        );
    }

    fn save_task_avatar(
        &mut self,
        room: &str,
        task: &str,
        avatar: Option<TaskAvatar>,
        cx: &mut Context<Self>,
    ) {
        let previous = self
            .bot_store
            .conversations
            .iter()
            .find(|entry| entry.id == room)
            .and_then(|entry| entry.task(task))
            .and_then(|row| row.avatar.clone());
        if let Err(error) =
            self.change_bot_store(|store| store.set_task_avatar(room, task, avatar), cx)
        {
            self.show_bot_ui_error(error, cx);
        } else if let Some(TaskAvatar::Image(image)) = previous {
            self.release_unused_avatar(image, cx);
        }
    }
}

pub(super) fn build_avatar_menu(
    mut menu: PopupMenu,
    room: String,
    task: String,
    selected: Option<TaskAvatar>,
    owner: WeakEntity<Workbench>,
) -> PopupMenu {
    let (image_room, image_task, image_owner) = (room.clone(), task.clone(), owner.clone());
    menu = menu
        .item(
            PopupMenuItem::new("选择本地图片…")
                .icon(IconName::FolderOpen)
                .checked(
                    matches!(&selected, Some(TaskAvatar::Image(image)) if !image.bytes.is_empty()),
                )
                .on_click(move |_, window, cx| {
                    let _ = image_owner.update(cx, |view, cx| {
                        view.pick_task_avatar(image_room.clone(), image_task.clone(), window, cx);
                    });
                }),
        )
        .separator();
    for (avatar, label, glyph) in OPTIONS
        .iter()
        .map(|(avatar, label, glyph, _)| (Some(avatar.clone()), *label, *glyph))
        .chain(std::iter::once((None, "使用助手头像", IconName::User)))
    {
        let (room, task, owner) = (room.clone(), task.clone(), owner.clone());
        menu = menu.item(
            PopupMenuItem::new(label)
                .icon(glyph)
                .checked(avatar == selected)
                .on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |view, cx| {
                        view.save_task_avatar(&room, &task, avatar.clone(), cx);
                    });
                }),
        );
    }
    menu
}
