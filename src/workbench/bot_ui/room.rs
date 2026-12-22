mod new_thread;

use super::*;
use crate::bot::BotStore;
use crate::bot::board::TaskStatus;
use anyhow::{Context as _, ensure};

impl Workbench {
    pub(in crate::workbench) fn open_bot_dm(
        &mut self,
        bot_id: &str,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let project_id = self.bot_store.active_project_id.clone();
        if !self
            .bot_store
            .bots_in_project(&project_id)
            .any(|bot| bot.id == bot_id)
        {
            self.show_bot_ui_error("此助手在当前项目中不可用。", c);
            return;
        }
        let id = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.project_id == project_id && r.direct_bot_id.as_deref() == Some(bot_id))
            .map(|r| r.id.clone());
        let result = if let Some(id) = id {
            Ok(id)
        } else {
            self.change_bot_store(
                |s| {
                    let name = s
                        .bots_in_project(&project_id)
                        .find(|b| b.id == bot_id)
                        .context("此助手在当前项目中不可用。")?
                        .name
                        .clone();
                    let id = s.create_conversation_in_project(&project_id, &name)?;
                    let r = s.conversations.last_mut().context("创建私聊失败")?;
                    r.direct_bot_id = Some(bot_id.into());
                    r.members = vec![bot_id.into()];
                    Ok(id)
                },
                c,
            )
        };
        match result {
            Ok(id) => {
                self.select_bot_thread(id.clone(), w, c);
                self.select_bot_profile_tab(bot_id, &id);
            }
            Err(e) => self.show_bot_ui_error(e, c),
        }
    }
    pub(in crate::workbench) fn edit_bot_room(
        &mut self,
        id: &str,
        edit: impl FnOnce(&mut BotConversation),
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = self.change_bot_store(
            |s| {
                let r = s
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == id)
                    .context("会话已不存在")?;
                edit(r);
                Ok(())
            },
            cx,
        ) {
            self.show_bot_ui_error(e, cx);
        }
    }
    pub(in crate::workbench) fn invite_bot_to_active(&mut self, bot: &str, cx: &mut Context<Self>) {
        let Some(id) = self.bot_ui.active.clone() else {
            return;
        };
        if let Err(e) = self.change_bot_store(
            |s: &mut BotStore| {
                let r = s
                    .conversations
                    .iter_mut()
                    .find(|r| r.id == id)
                    .context("会话已不存在")?;
                r.invite(
                    s.bots
                        .iter()
                        .find(|b| b.id == bot)
                        .context("助手已不存在")?,
                )
            },
            cx,
        ) {
            self.show_bot_ui_error(e, cx);
        }
    }
    pub(super) fn can_archive_bot_room(&self, room: &BotConversation) -> bool {
        !self.has_live_bot_round(&room.id) && !room_has_pending_work(room)
    }

    pub(super) fn set_bot_room_archived(
        &mut self,
        id: &str,
        archived: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let main_turn_running = self.has_live_bot_round(id);
        let result = self.change_bot_store(
            |store| {
                let room = store
                    .conversations
                    .iter_mut()
                    .find(|room| room.id == id)
                    .context("会话已不存在")?;
                ensure!(
                    !archived || (!main_turn_running && !room_has_pending_work(room)),
                    "会话仍在执行或等待处理。请先结束本轮。"
                );
                room.archived = archived;
                Ok(())
            },
            cx,
        );
        if let Err(error) = result {
            self.show_bot_ui_error(error, cx);
            return;
        }
        if !archived {
            self.select_bot_thread(id.to_owned(), window, cx);
        }
    }
    pub(in crate::workbench) fn rename_bot_room(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.bot_store.conversations.iter().find(|r| r.id == id) else {
            return;
        };
        let title = cx.new(|c| InputState::new(w, c).default_value(r.title.clone()));
        let id = id.to_owned();
        let weak = cx.weak_entity();
        let p = Palette::new(self.settings.light);
        let focus = Cell::new(true);
        w.open_dialog(cx, move |d, w, c| {
            if focus.replace(false) {
                title.focus_handle(c).focus(w, c);
            }
            let (weak, id, value) = (weak.clone(), id.clone(), title.clone());
            bot_dialog(d, "重命名会话", w, p)
                .child(div().p(px(14.)).child(input(&title, "标题", p)))
                .child(dialog_buttons(p).child(cancel_button(p)).child(
                    primary("save-room-title", "保存", p).on_click(move |_, w, c| {
                        let text = value.read(c).value().trim().to_owned();
                        if !text.is_empty()
                            && text.len() <= 256
                            && !text.chars().any(char::is_control)
                        {
                            let _ =
                                weak.update(c, |v, c| v.edit_bot_room(&id, |r| r.title = text, c));
                            w.close_dialog(c);
                        }
                    }),
                ))
        });
    }
    pub(in crate::workbench) fn export_bot_room(
        &self,
        id: &str,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let Some(r) = self.bot_store.conversations.iter().find(|r| r.id == id) else {
            return;
        };
        let md = Self::bot_room_markdown(r, self.settings.bot_stream_replies);
        self.export_text(md, "capterm-bot.md", "协作会话", w, c);
    }

    pub(super) fn bot_room_markdown(r: &BotConversation, streaming: bool) -> String {
        use std::fmt::Write;
        let mut md = format!("# {}\n", r.title);
        for run in r.runs.iter().filter(|run| run.turn_id.is_none()) {
            let _ = writeln!(
                md,
                "\n## {} · {}\n\n{}\n\n{}\n",
                run.bot_name,
                run.status.label(),
                run.prompt,
                visible_run_reply(run, streaming)
            );
        }
        for (i, t) in r.turns.iter().enumerate() {
            let _ = writeln!(md, "\n## 第 {} 轮\n\n{}\n", i + 1, t.prompt);
            for event in &t.events {
                use crate::bot::conversation::TurnEventKind;
                if !event.kind.visible() {
                    continue;
                }
                let label = match event.kind {
                    TurnEventKind::Steering => "你 · 插话",
                    TurnEventKind::HandoffConflict => "系统 · 交接冲突",
                    TurnEventKind::Revision => "主助手 · 调整计划",
                    TurnEventKind::Plan => "主助手 · 派工",
                    TurnEventKind::CoordinatorPaused | TurnEventKind::CoordinatorUnconfirmed => {
                        "主助手 · 决策暂停"
                    }
                    TurnEventKind::RulesChanged => "系统 · 项目规则变化",
                    TurnEventKind::ScopeRejected => "系统 · 派工范围无效",
                    TurnEventKind::System
                    | TurnEventKind::Stop
                    | TurnEventKind::CoordinatorPending
                    | TurnEventKind::CoordinatorResolved
                    | TurnEventKind::ProjectRules => "系统",
                };
                let _ = writeln!(md, "**{label}**  {}\n", event.message);
            }
            for task in r.tasks.iter().filter(|task| task.turn_id == t.id) {
                let _ = writeln!(
                    md,
                    "\n### #{} {} · {}\n\n{}\n",
                    task.seq,
                    task.bot_name,
                    task.status.label(),
                    task.request
                );
                for q in task.answered_questions.iter().chain(task.question.iter()) {
                    let _ = writeln!(
                        md,
                        "{}\n\n{}\n",
                        q.question,
                        q.answer.as_deref().unwrap_or("等待你")
                    );
                }
                for run in r
                    .runs
                    .iter()
                    .filter(|run| run.task_id.as_deref() == Some(&task.id))
                {
                    let _ = writeln!(md, "{}\n", visible_run_reply(run, streaming));
                }
            }
            for run in r
                .runs
                .iter()
                .filter(|run| run.turn_id.as_deref() == Some(&t.id) && run.task_id.is_none())
            {
                let _ = writeln!(
                    md,
                    "\n### {}\n\n{}\n\n{}\n",
                    run.bot_name,
                    run.prompt,
                    visible_run_reply(run, streaming)
                );
            }
            if !t.reply.is_empty() {
                let _ = writeln!(md, "\n### 主助手\n\n{}", t.reply);
            }
        }
        md
    }
    pub(in crate::workbench) fn jump_bot_task(
        &mut self,
        room: &str,
        id: &str,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        self.set_bot_mode(true, w, c);
        self.select_bot_thread(room.into(), w, c);
        self.focus_bot_task_card(id, c);
        // The expanded graph and a magnified task panel can both cover the transcript.
        while self.dismiss_bot_overlay(c) {}
    }
    pub(in crate::workbench) fn next_bot_question(
        &mut self,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        self.next_bot_question_in(None, w, c);
    }

    pub(super) fn next_project_bot_question(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let project = self.bot_store.active_project_id.clone();
        self.next_bot_question_in(Some(&project), w, c);
    }

    fn next_bot_question_in(
        &mut self,
        project: Option<&str>,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        self.set_bot_mode(true, w, c);
        let items: Vec<_> = self
            .bot_store
            .conversations
            .iter()
            .filter(|r| !r.archived && project.is_none_or(|id| r.project_id == id))
            .flat_map(|r| {
                r.tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::WaitingUser)
                    .map(move |t| (r.id.clone(), t.id.clone()))
            })
            .collect();
        if !items.is_empty() {
            let idx = items
                .iter()
                .position(|(_, id)| Some(id) == self.bot_ui.shell.wait_cursor.as_ref())
                .map_or(0, |i| (i + 1) % items.len());
            let (room, id) = &items[idx];
            self.bot_ui.shell.wait_cursor = Some(id.clone());
            self.jump_bot_task(room, id, w, c);
        }
    }
}

fn room_has_pending_work(room: &BotConversation) -> bool {
    room.turns.iter().any(|turn| turn.status.is_running())
        || room.runs.iter().any(|run| run.status.is_running())
        || room
            .tasks
            .iter()
            .any(|task| task.status.is_active() || task.status == TaskStatus::WaitingUser)
}
