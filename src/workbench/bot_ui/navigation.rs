use super::*;
use crate::bot::board::{BoardTask, TaskStatus};
use chrono::{Datelike, Local, Weekday};
use gpui_kit::component::hover_card::HoverCard;
use gpui_kit::component::menu::ContextMenuExt;
use std::{cmp::Reverse, time::Duration};

mod presence;
mod projects;

pub(super) use presence::{COLORS, avatar_color, bot_avatar, presence_avatar};

fn elapsed_label(at: u64, now: u64) -> String {
    let elapsed = now.saturating_sub(at);
    match elapsed {
        0..=2 => "刚刚".into(),
        3..=59 => format!("{elapsed} 秒"),
        60..=3599 => format!("{} 分钟", elapsed / 60),
        3600..=86399 => format!("{} 小时", elapsed / 3600),
        _ => format!("{} 天", elapsed / 86400),
    }
}

fn room_activity_time(at: u64) -> Option<String> {
    let at = chrono::DateTime::from_timestamp(i64::try_from(at).ok()?, 0)?.with_timezone(&Local);
    let today = Local::now().date_naive();
    Some(match (today - at.date_naive()).num_days() {
        0 => at.format("%H:%M").to_string(),
        1 => "昨天".into(),
        2..=5 => match at.weekday() {
            Weekday::Mon => "周一",
            Weekday::Tue => "周二",
            Weekday::Wed => "周三",
            Weekday::Thu => "周四",
            Weekday::Fri => "周五",
            Weekday::Sat => "周六",
            Weekday::Sun => "周日",
        }
        .into(),
        _ => at.format("%m-%d").to_string(),
    })
}

fn question_topic(task: &BoardTask) -> &str {
    let Some(question) = task.question.as_ref() else {
        return &task.title;
    };
    question
        .topic
        .as_deref()
        .filter(|topic| !topic.trim().is_empty())
        .unwrap_or(&question.question)
}

fn waiting_since(room: &BotConversation, task: &BoardTask) -> u64 {
    task.question
        .as_ref()
        .and_then(|q| q.opened_at)
        .or(task.finished_at)
        .or_else(|| {
            task.run_id.as_ref().and_then(|id| {
                room.runs
                    .iter()
                    .find(|run| &run.id == id)
                    .and_then(|run| run.finished_at)
            })
        })
        .unwrap_or(task.created_at)
}

fn navigation_text(text: impl Into<SharedString>, color: Hsla, size: f32) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(ui_text(size))
        .text_color(color)
        .child(text.into())
}

fn room_status_mark(status: TaskStatus, id: String, p: Palette, cx: &App) -> AnyElement {
    let glyph = match status {
        TaskStatus::WaitingUser => icon(IconName::CirclePause, 12., p.warn),
        TaskStatus::Failed => icon(IconName::CircleX, 12., p.danger),
        _ => icon(IconName::LoaderCircle, 12., p.accent),
    };
    if status == TaskStatus::Running && !cx.reduce_motion() {
        glyph
            .with_animation(
                id,
                Animation::new(Duration::from_millis(1100))
                    .repeat()
                    .with_max_fps(24.),
                |glyph, phase| glyph.rotate(Radians(std::f32::consts::TAU * phase)),
            )
            .into_any_element()
    } else {
        glyph.into_any_element()
    }
}

fn current_room_tasks(room: &BotConversation) -> impl Iterator<Item = &BoardTask> {
    let turn = room.turns.last();
    room.tasks.iter().filter_map(move |task| {
        turn.is_none_or(|turn| task.turn_id == turn.id)
            .then_some(task.as_ref())
    })
}

fn current_room_runs(room: &BotConversation) -> impl Iterator<Item = &BotRun> {
    let turn = room.turns.last();
    room.runs.iter().filter_map(move |run| {
        turn.is_none_or(|turn| {
            run.turn_id
                .as_ref()
                .map_or(run.started_at >= turn.started_at, |id| id == &turn.id)
        })
        .then_some(run.as_ref())
    })
}

fn run_activity(run: &BotRun) -> u64 {
    run.activity
        .iter()
        .map(|event| event.at)
        .chain(run.finished_at)
        .fold(run.started_at, u64::max)
}

fn room_latest_activity(room: &BotConversation) -> Option<u64> {
    let turn = room.turns.last();
    let task_activity = current_room_tasks(room)
        .filter(|task| task.status != TaskStatus::Queued)
        .flat_map(|task| {
            let question = task.question.as_ref();
            [
                Some(task.created_at),
                task.finished_at,
                question.and_then(|q| q.opened_at),
                question.and_then(|q| q.answered_at),
            ]
            .into_iter()
            .flatten()
        });
    current_room_runs(room)
        .map(run_activity)
        .chain(task_activity)
        .chain(turn.map(|turn| turn.started_at))
        .chain(turn.and_then(|turn| turn.finished_at))
        .chain(
            turn.into_iter()
                .flat_map(|turn| turn.events.iter().map(|event| event.at)),
        )
        .max()
}

fn room_preview(
    room: &BotConversation,
    streaming: bool,
) -> (Option<TaskStatus>, String, Option<u64>) {
    let snippet = |text: &str| {
        preview(
            text.lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default(),
            60,
        )
    };
    let turn = room.turns.last();
    let waiting = room
        .tasks
        .iter()
        .filter(|task| task.status == TaskStatus::WaitingUser)
        .max_by_key(|task| waiting_since(room, task));
    let at = room_latest_activity(room);
    if let Some(task) = waiting {
        let message = task
            .question
            .as_ref()
            .map_or(task.title.as_str(), |question| question.question.as_str());
        return (
            Some(TaskStatus::WaitingUser),
            format!("{}：{}", task.bot_name, snippet(message)),
            at,
        );
    }
    let running = room
        .tasks
        .iter()
        .any(|task| task.status == TaskStatus::Running)
        || room.turns.iter().any(|turn| turn.status.is_running());
    let failed = current_room_tasks(room)
        .filter(|task| task.status == TaskStatus::Failed)
        .max_by_key(|task| task.finished_at.unwrap_or(task.created_at));
    let status = if running {
        Some(TaskStatus::Running)
    } else if failed.is_some() || turn.is_some_and(|turn| turn.status == BotRunStatus::Failed) {
        Some(TaskStatus::Failed)
    } else {
        None
    };
    let text = if let Some(task) =
        failed.filter(|_| !running && turn.is_none_or(|turn| turn.reply.trim().is_empty()))
    {
        let detail = task.detail.as_deref().unwrap_or(&task.title);
        format!("{}：{}", task.bot_name, snippet(detail))
    } else if let Some(run) = current_room_runs(room)
        .filter(|run| !visible_run_reply(run, streaming).trim().is_empty())
        .max_by_key(|run| run_activity(run))
        .filter(|run| {
            turn.is_none_or(|turn| {
                turn.reply.trim().is_empty()
                    || turn
                        .finished_at
                        .is_some_and(|finished| run_activity(run) > finished)
            })
        })
    {
        format!(
            "{}：{}",
            run.bot_name,
            snippet(visible_run_reply(run, streaming))
        )
    } else if let Some(turn) = turn {
        if turn.reply.trim().is_empty() {
            format!(
                "你：{}",
                snippet(&crate::bot::attachments::message_label(&turn.prompt))
            )
        } else {
            format!("主助手：{}", snippet(&turn.reply))
        }
    } else {
        "暂无消息".into()
    };
    (status, text, at)
}

impl Workbench {
    fn group_avatar(&self, room: &BotConversation, sz: f32, p: Palette) -> Div {
        let members: Vec<_> = self.bot_store.members(room).take(4).collect();
        let group = row()
            .size(px(sz))
            .flex_shrink_0()
            .justify_center()
            .rounded(px(if sz > 28. { 8. } else { 7. }))
            .bg(p.hover);
        let cell = (sz - 8.) / 2.;
        let avatar = |index: usize, width: f32, height: f32| {
            let member = members[index];
            bot_avatar(
                &member.name,
                avatar_color(&member.color),
                member.avatar.as_ref(),
                width,
                p,
            )
            .h(px(height))
            .rounded(px(3.))
            .text_size(px(if sz > 28. { 9. } else { 8. }))
        };
        match members.len() {
            0 => group.child(icon(IconName::Users, sz * 0.55, p.muted)),
            1 => group.child(avatar(0, sz - 6., sz - 6.)),
            2 => group
                .gap(px(2.))
                .child(avatar(0, cell, sz - 6.))
                .child(avatar(1, cell, sz - 6.)),
            3 => group.gap(px(2.)).child(avatar(0, cell, sz - 6.)).child(
                col()
                    .gap(px(2.))
                    .child(avatar(1, cell, cell))
                    .child(avatar(2, cell, cell)),
            ),
            _ => group
                .gap(px(2.))
                .child(
                    col()
                        .gap(px(2.))
                        .child(avatar(0, cell, cell))
                        .child(avatar(2, cell, cell)),
                )
                .child(
                    col()
                        .gap(px(2.))
                        .child(avatar(1, cell, cell))
                        .child(avatar(3, cell, cell)),
                ),
        }
    }

    fn nav_section(
        &self,
        key: &'static str,
        label: &'static str,
        count: usize,
        rail: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> (bool, AnyElement) {
        if rail {
            return (
                true,
                div()
                    .my(px(4.))
                    .h(px(1.))
                    .w(px(24.))
                    .flex_shrink_0()
                    .bg(p.line)
                    .into_any_element(),
            );
        }
        let folded = self
            .settings
            .bot_layout
            .collapsed_groups
            .get(key)
            .copied()
            .unwrap_or(key == "hidden");
        let header = Button::new(format!("bot-section-{key}"))
            .ghost()
            .w_full()
            .h(px(28.))
            .px(px(2.))
            .flex_shrink_0()
            .accessibility_label(format!("{label} {count}"))
            .child(
                row()
                    .w_full()
                    .gap(px(4.))
                    .child(icon(
                        if folded {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                        12.,
                        p.dim,
                    ))
                    .child(navigation_text(label, p.muted, 12.).font_weight(FontWeight::SEMIBOLD))
                    .child(navigation_text(
                        count.to_string(),
                        if key == "wait" && count > 0 {
                            p.warn
                        } else {
                            p.dim
                        },
                        11.5,
                    )),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.settings
                    .bot_layout
                    .collapsed_groups
                    .insert(key.into(), !folded);
                view.schedule_bot_layout_save(cx);
            }));
        (!folded, header.into_any_element())
    }

    pub(super) fn bot_navigation(
        &self,
        width: f32,
        rail: bool,
        height: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let query = self.bot_ui.search.read(cx).value().trim().to_lowercase();
        let matches = |s: &str| rail || s.to_lowercase().contains(&query);
        let project_id = &self.bot_store.active_project_id;
        let weak = cx.weak_entity();
        let add = row()
            .h(px(28.))
            .flex_shrink_0()
            .rounded(px(6.))
            .overflow_hidden()
            .border_1()
            .border_color(p.line_strong)
            .bg(p.raised)
            .child(
                icon_tool(
                    "bot-new-room",
                    IconName::SquarePen,
                    "新建协作会话 (Ctrl+Shift+N)",
                    p,
                )
                .h_full()
                .w(px(28.))
                .min_w_0()
                .p_0()
                .rounded(px(0.))
                .on_click(cx.listener(|v, _, w, c| v.open_new_bot_thread(w, c))),
            )
            .child(
                icon_tool("bot-new-menu", IconName::ChevronDown, "新建…", p)
                    .h_full()
                    .w(px(18.))
                    .min_w_0()
                    .p_0()
                    .rounded(px(0.))
                    .border_l_1()
                    .border_color(p.line)
                    .dropdown_menu(move |menu, _, _| {
                        menu.item(menu_action("新建协作会话…", &weak, |v, w, c| {
                            v.open_new_bot_thread(w, c)
                        }))
                        .item(menu_action("新建助手…", &weak, |v, w, c| {
                            v.open_bot_form(None, w, c)
                        }))
                        .item(menu_action(
                            "私聊…",
                            &weak,
                            |v, w, c| v.bot_dm_picker(w, c),
                        ))
                    }),
            );
        let top = row()
            .h(px(if height < 600. { 44. } else { 48. }))
            .flex_shrink_0()
            .gap(px(6.))
            .pl(px(10.))
            .pr(px(8.))
            .border_b_1()
            .border_color(p.line)
            .when(rail, |r| {
                r.px_0().justify_center().child(
                    icon_tool(
                        "bot-expand-nav",
                        IconName::PanelLeftOpen,
                        "展开导航 (Ctrl+Shift+E)",
                        p,
                    )
                    .size(px(40.))
                    .on_click(cx.listener(|v, _, _, c| v.expand_bot_nav(c))),
                )
            })
            .when(!rail, |r| {
                r.child(div().flex_1().min_w_0().child(
                    input(&self.bot_ui.search, "搜索项目、会话和助手", p).prefix(icon(
                        IconName::Search,
                        14.,
                        p.dim,
                    )),
                ))
                .child(add)
            })
            .when(!rail && self.bot_ui.shell.nav_overlay, |r| {
                r.child(
                    icon_tool("bot-close-nav", IconName::X, "关闭导航 (Esc)", p).on_click(
                        cx.listener(|v, _, _, c| {
                            v.dismiss_bot_overlay(c);
                        }),
                    ),
                )
            });
        let mut list = col()
            .flex_1()
            .min_h_0()
            .px(px(6.))
            .pt(px(6.))
            .pb(px(10.))
            .when(rail, |list| list.items_center().gap(px(4.)));
        let waiting: Vec<_> = self
            .bot_store
            .conversations
            .iter()
            .filter(|room| !room.archived && &room.project_id == project_id)
            .flat_map(|room| {
                room.tasks
                    .iter()
                    .filter(|task| task.status == TaskStatus::WaitingUser)
                    .map(move |task| (room, task))
            })
            .collect();
        if rail {
            list = list
                .child(
                    icon_tool("bot-rail-projects", IconName::Folder, "展开项目列表", p)
                        .size(px(40.))
                        .on_click(cx.listener(|v, _, _, c| v.expand_bot_nav(c))),
                )
                .child(
                    icon_tool(
                        "bot-rail-new",
                        IconName::SquarePen,
                        "新建协作会话 (Ctrl+Shift+N)",
                        p,
                    )
                    .size(px(40.))
                    .on_click(cx.listener(|v, _, w, c| v.open_new_bot_thread(w, c))),
                );
            if !waiting.is_empty() {
                let count = waiting.len();
                list = list.child(
                    row()
                        .relative()
                        .size(px(40.))
                        .child(
                            icon_tool(
                                "bot-wait-inbox",
                                IconName::Inbox,
                                format!("等待你 · {count} 项"),
                                p,
                            )
                            .size(px(40.))
                            .on_click(cx.listener(|v, _, w, c| v.next_project_bot_question(w, c))),
                        )
                        .child(
                            row()
                                .absolute()
                                .top(px(3.))
                                .right(px(2.))
                                .h(px(15.))
                                .min_w(px(15.))
                                .px(px(3.))
                                .justify_center()
                                .rounded_full()
                                .bg(if p.base.l > 0.5 {
                                    rgb(0xBE7900).into()
                                } else {
                                    p.warn
                                })
                                .text_color(rgb(if p.base.l > 0.5 { 0xFFFFFF } else { 0x1D1400 }))
                                .text_size(ui_text(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(count.to_string()),
                        ),
                );
            }
        } else if !waiting.is_empty() {
            let (open, header) = self.nav_section("wait", "等待你", waiting.len(), false, p, cx);
            list = list.child(header);
            if open {
                let now = crate::config::sync_time();
                for (room, task) in waiting {
                    let (rid, tid) = (room.id.clone(), task.id.clone());
                    let label = question_topic(task);
                    let full_question = task
                        .question
                        .as_ref()
                        .map_or(label, |q| q.question.as_str());
                    let full_label = format!("{} · {label}", task.bot_name);
                    list = list.child(
                        Button::new(format!("wait-{tid}"))
                            .ghost()
                            .h(px(40.))
                            .w_full()
                            .px(px(8.))
                            .flex_shrink_0()
                            .accessibility_label(full_label.clone())
                            .tooltip(format!("{} · {full_question}", task.bot_name))
                            .child(
                                row()
                                    .w_full()
                                    .gap(px(9.))
                                    .child(self.task_avatar(task, 20., p))
                                    .child(
                                        col()
                                            .flex_1()
                                            .child(navigation_text(full_label, p.ink, 12.5))
                                            .child(navigation_text(
                                                if room.direct_bot_id.is_some() {
                                                    "私聊".to_owned()
                                                } else {
                                                    room.title.clone()
                                                },
                                                p.dim,
                                                11.5,
                                            )),
                                    )
                                    .child(
                                        navigation_text(
                                            elapsed_label(waiting_since(room, task), now),
                                            p.warn,
                                            11.,
                                        )
                                        .flex_shrink_0(),
                                    ),
                            )
                            .on_click(
                                cx.listener(move |v, _, w, c| v.jump_bot_task(&rid, &tid, w, c)),
                            ),
                    );
                }
            }
            list = list.child(div().h(px(6.)).flex_shrink_0());
        }

        if rail {
            let mut rooms: Vec<_> = self
                .bot_store
                .conversations
                .iter()
                .rev()
                .filter(|room| {
                    &room.project_id == project_id && !room.archived && room.direct_bot_id.is_none()
                })
                .collect();
            rooms.sort_by_key(|room| (!room.pinned, Reverse(room_latest_activity(room))));
            let (_, divider) = self.nav_section("rooms", "协作会话", rooms.len(), true, p, cx);
            list = list.child(divider).children(
                rooms
                    .into_iter()
                    .map(|room| self.bot_nav_room(room, true, p, cx)),
            );
        } else {
            list = list.child(self.bot_project_groups(&query, p, cx));
        }
        let active_room = self.active_bot_conversation();
        for hidden in [false, true] {
            if hidden && rail {
                continue;
            }
            let mut bots: Vec<_> = self
                .bot_store
                .bots_in_project(&self.bot_store.active_project_id)
                .filter(|b| {
                    b.hidden == hidden
                        && (matches(&b.name)
                            || matches(&b.role)
                            || matches(&self.bot_host_label(b)))
                })
                .collect();
            bots.sort_by_key(|b| !self.settings.bot_layout.pinned_bots.contains(&b.id));
            if hidden && !rail {
                list = list.child(div().h(px(6.)).flex_shrink_0());
            }
            let (key, label, count) = if hidden {
                ("hidden", "已隐藏", bots.len())
            } else {
                ("bots", "助手", bots.len() + usize::from(matches("主助手")))
            };
            let (open, header) = self.nav_section(key, label, count, rail, p, cx);
            list = list.child(header);
            if open && !hidden && matches("主助手") {
                let active_group = active_room.filter(|room| room.direct_bot_id.is_none());
                let working = active_group.is_some_and(|room| {
                    room.turns
                        .last()
                        .is_some_and(|turn| turn.status.is_running())
                        && !room.tasks.iter().any(|task| {
                            matches!(task.status, TaskStatus::Running | TaskStatus::WaitingUser)
                        })
                });
                let status = format!(
                    "{} · {}",
                    if working { "工作中" } else { "待命" },
                    self.bot_coordinator_label(
                        self.selected_coordinator(),
                        self.active_bot_project()
                    )
                );
                let tooltip = format!("会话设置 · {status}");
                let settings_room = active_group.filter(|room| !room.archived);
                let entry_height = px(if rail { 40. } else { 44. });
                let entry_width = px(if rail { 40. } else { width - 13. });
                let entry = row()
                    .h(entry_height)
                    .w(entry_width)
                    .flex_shrink_0()
                    .gap(px(9.))
                    .px(px(if rail { 4. } else { 8. }))
                    .child(self.coordinator_avatar(if rail { 32. } else { 28. }, p))
                    .when(!rail, |row| {
                        row.child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(navigation_text("主助手", p.ink, 13.))
                                .child(navigation_text(status, p.dim, 11.5)),
                        )
                        .when(settings_room.is_some(), |row| {
                            row.child(icon(IconName::Settings, 12., p.dim))
                        })
                    });
                list = if let Some(room) = settings_room {
                    let room_id = room.id.clone();
                    list.child(
                        Button::new("bot-nav-coordinator")
                            .ghost()
                            .h(entry_height)
                            .w(entry_width)
                            .flex_shrink_0()
                            .p_0()
                            .rounded(px(6.))
                            .accessibility_label("主助手 · 会话设置")
                            .tooltip(tooltip)
                            .child(entry)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.open_conversation_settings(&room_id, window, cx);
                            })),
                    )
                } else {
                    list.child(entry)
                };
            }
            if open {
                for bot in bots {
                    list = list.child(self.bot_nav_assistant(bot, active_room, rail, p, cx));
                }
            }
        }
        col()
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .bg(p.panel)
            .border_r_1()
            .border_color(p.line)
            .child(top)
            .child(list.overflow_y_scrollbar().id("bot-navigation-list"))
    }

    fn bot_nav_room(
        &self,
        room: &BotConversation,
        rail: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = room.id.clone();
        let menu_id = id.clone();
        let weak = cx.weak_entity();
        let pinned = room.pinned;
        let archived = room.archived;
        let archive_disabled = !archived && !self.can_archive_bot_room(room);
        let (status, preview, at) = room_preview(room, self.settings.bot_stream_replies);
        let selected = self.bot_ui.active.as_ref() == Some(&id);
        let unread = !archived
            && !selected
            && self
                .bot_ui
                .shell
                .last_read
                .get(&id)
                .is_some_and(|n| *n < room.tasks.len() + room.runs.len() + room.turns.len());
        let title = room.title.clone();
        let copy_title = title.clone();
        let tooltip = if preview.is_empty() {
            title.clone()
        } else {
            format!("{title}\n{preview}")
        };
        let avatar = div().relative().flex_shrink_0().child(self.group_avatar(
            room,
            if rail { 32. } else { 28. },
            p,
        ));
        let mark_id = format!("room-mark-{id}");
        row()
            .id(format!("bot-room-{id}"))
            .relative()
            .h(px(if rail { 40. } else { 50. }))
            .flex_shrink_0()
            .gap(px(9.))
            .rounded(px(6.))
            .hover(|s| s.bg(p.hover))
            .cursor_pointer()
            .when(rail, |r| r.w(px(40.)).justify_center())
            .when(!rail, |r| r.px(px(8.)))
            .when(selected, |e| e.bg(p.tint))
            .child(avatar.when(rail, |avatar| {
                avatar.when_some(status, |avatar, status| {
                    avatar.child(
                        row()
                            .absolute()
                            .right(px(-4.))
                            .bottom(px(-4.))
                            .size(px(14.))
                            .justify_center()
                            .rounded_full()
                            .bg(if selected { p.tint } else { p.panel })
                            .child(room_status_mark(status, mark_id.clone(), p, cx)),
                    )
                })
            }))
            .when(!rail, |e| {
                e.child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            row()
                                .gap(px(6.))
                                .child(navigation_text(title.clone(), p.ink, 13.).font_weight(
                                    if unread {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    },
                                ))
                                .when(pinned, |line| line.child(icon(IconName::Pin, 11., p.dim)))
                                .child(div().flex_1())
                                .children(
                                    at.and_then(room_activity_time)
                                        .map(|at| navigation_text(at, p.dim, 11.).flex_shrink_0()),
                                ),
                        )
                        .child(
                            row()
                                .gap(px(5.))
                                .children(
                                    status.map(|status| {
                                        room_status_mark(status, mark_id.clone(), p, cx)
                                    }),
                                )
                                .child(navigation_text(
                                    preview,
                                    if status == Some(TaskStatus::WaitingUser) {
                                        p.warn
                                    } else {
                                        p.dim
                                    },
                                    11.5,
                                )),
                        ),
                )
            })
            .when(archived && !rail, |el| {
                let restore = id.clone();
                el.child(
                    Button::new(format!("bot-restore-room-{id}"))
                        .ghost()
                        .h(px(26.))
                        .px(px(4.))
                        .flex_shrink_0()
                        .text_size(ui_text(12.))
                        .text_color(p.route)
                        .label("恢复")
                        .accessibility_label(format!("恢复会话 {title}"))
                        .tooltip(format!("取消归档 · {title}"))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.set_bot_room_archived(&restore, false, window, cx);
                        })),
                )
            })
            .tooltip(bot_text_tooltip(tooltip))
            .on_click(cx.listener(move |v, _, w, c| v.select_bot_thread(id.clone(), w, c)))
            .context_menu(move |m, _, _| {
                let a = menu_id.clone();
                let b = a.clone();
                let copy_config = a.clone();
                let d = a.clone();
                let e = a.clone();
                m.item(copy_text_item("复制会话名称", copy_title.clone()))
                    .item(menu_action(
                        "复制会话配置…",
                        &weak,
                        move |v, w, c| v.copy_bot_room_config(&copy_config, w, c),
                    ))
                    .item(menu_action("重命名", &weak, move |v, w, c| {
                        v.rename_bot_room(&a, w, c)
                    }))
                    .item(menu_action(
                        if pinned { "取消置顶" } else { "置顶" },
                        &weak,
                        move |v, _, c| v.edit_bot_room(&b, |r| r.pinned = !pinned, c),
                    ))
                    .item(
                        menu_action(
                            if archived { "取消归档" } else { "归档" },
                            &weak,
                            move |v, w, c| v.set_bot_room_archived(&d, !archived, w, c),
                        )
                        .disabled(archive_disabled),
                    )
                    .item(menu_action("删除", &weak, move |v, w, c| {
                        v.confirm_bot_removal(&e, Removal::Conversation, w, c)
                    }))
            })
    }

    fn bot_nav_assistant(
        &self,
        b: &BotDefinition,
        room: Option<&BotConversation>,
        rail: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let presence = self.bot_presence(b, room);
        let weak = cx.weak_entity();
        let id = b.id.clone();
        let menu_id = id.clone();
        let name = b.name.clone();
        let hidden = b.hidden;
        let to_mention = name.clone();
        let group = room.filter(|room| !room.archived && room.direct_bot_id.is_none());
        let can_mention = group.is_some();
        let joined = group.is_some_and(|room| room.has_member(b));
        let pinned = self.settings.bot_layout.pinned_bots.contains(&id);
        let profile_id = b.profile_id.clone();
        let ssh = !crate::bot::on_device(&profile_id);
        let connected = ssh && self.bot_online(&b.profile_id);
        let connecting = ssh && self.bot_connecting(&b.profile_id);
        let scope = b.visible_project_id.as_deref().map(|project_id| {
            let name = self
                .bot_store
                .project(project_id)
                .map_or("默认项目", |p| p.name.as_str());
            format!("仅「{name}」可见")
        });
        let selected = room.and_then(|r| r.direct_bot_id.as_deref()) == Some(id.as_str());
        let surface = if selected { p.tint } else { p.panel };
        let profile = b.clone();
        let path = self.bot_host_label(b);
        let status_text = presence.text.clone();
        let status_color = presence.text_color(p);
        let summary = self.bot_summary_status(&b.id).map(str::to_owned);
        let avatar = HoverCard::new(format!("bot-nav-profile-{id}"))
            .anchor(Anchor::TopLeft)
            .w(px(244.))
            .p(px(12.))
            .bg(p.raised)
            .border_color(p.line)
            .trigger(presence_avatar(
                b,
                if rail { 32. } else { 28. },
                &presence,
                surface,
                p,
                cx,
            ))
            .content(move |_, _, _| {
                col()
                    .gap(px(8.))
                    .child(
                        row()
                            .gap(px(10.))
                            .child(bot_avatar(
                                &profile.name,
                                avatar_color(&profile.color),
                                profile.avatar.as_ref(),
                                40.,
                                p,
                            ))
                            .child(
                                col()
                                    .flex_1()
                                    .child(heading(profile.name.clone()).truncate())
                                    .child(navigation_text(profile.role.clone(), p.muted, 12.)),
                            ),
                    )
                    .when_some(scope.clone(), |card, label| {
                        card.child(navigation_text(label, p.accent, 12.))
                    })
                    .child(navigation_text(status_text.clone(), status_color, 12.))
                    .child(navigation_text(path.clone(), p.muted, 12.))
                    .child(navigation_text(profile.working_dir.clone(), p.dim, 11.5))
                    .child(navigation_text(
                        format!(
                            "{} · {}",
                            profile.cli.label(),
                            if profile.default_model.is_empty() {
                                "默认模型"
                            } else {
                                &profile.default_model
                            }
                        ),
                        p.muted,
                        12.,
                    ))
                    .when(!profile.description.is_empty(), |card| {
                        card.child(muted(profile.description.clone(), p).line_clamp(4))
                    })
                    .children(
                        summary
                            .as_ref()
                            .map(|text| muted(text.clone(), p).line_clamp(3)),
                    )
            });
        row()
            .group("bot-nav-assistant")
            .id(format!("bot-nav-{}", b.id))
            .relative()
            .h(px(if rail { 40. } else { 44. }))
            .gap(px(9.))
            .flex_shrink_0()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(p.hover))
            .when(rail, |r| r.w(px(40.)).justify_center())
            .when(!rail, |r| r.px(px(8.)))
            .when(selected, |r| r.bg(p.tint))
            .child(avatar)
            .when(!rail, |r| {
                r.child(
                    col()
                        .min_w_0()
                        .flex_1()
                        .child(
                            row()
                                .gap(px(5.))
                                .child(navigation_text(name.clone(), p.ink, 13.))
                                .when(b.visible_project_id.is_some(), |line| {
                                    line.child(icon(IconName::Folder, 12., p.accent))
                                }),
                        )
                        .child(navigation_text(
                            presence.text.clone(),
                            presence.text_color(p),
                            11.5,
                        )),
                )
            })
            .when(!rail && can_mention, |r| {
                r.child(
                    div()
                        .absolute()
                        .right(px(6.))
                        .top(px(10.))
                        .invisible()
                        .group_hover("bot-nav-assistant", |s| s.visible())
                        .rounded(px(6.))
                        .bg(p.hover)
                        .child(
                            icon_tool(
                                format!("bot-nav-mention-{}", b.id),
                                IconName::AtSign,
                                "在当前会话提及",
                                p,
                            )
                            .on_click(cx.listener(
                                move |v, _, w, c| {
                                    c.stop_propagation();
                                    v.insert_bot_mention(&to_mention, w, c);
                                },
                            )),
                        ),
                )
            })
            .on_click(cx.listener(move |v, _, w, c| v.open_bot_dm(&id, w, c)))
            .context_menu(move |m, _, _| {
                let id = menu_id.clone();
                let edit = id.clone();
                let hide = id.clone();
                let remove = id.clone();
                let invite = id.clone();
                let summarize = id.clone();
                let mention = name.clone();
                let dir = id.clone();
                let pin = id.clone();
                let profile = profile_id.clone();
                let delete_view = weak.clone();
                m.min_w(px(188.))
                    .item(
                        menu_action("私聊", &weak, move |v, w, c| v.open_bot_dm(&id, w, c))
                            .icon(IconName::MessageSquare),
                    )
                    .item(
                        menu_action("提及", &weak, move |v, w, c| {
                            v.insert_bot_mention(&mention, w, c)
                        })
                        .icon(IconName::AtSign)
                        .disabled(!can_mention),
                    )
                    .item(
                        menu_action(
                            if joined {
                                "已在当前会话"
                            } else {
                                "邀请到当前会话"
                            },
                            &weak,
                            move |v, _, c| v.invite_bot_to_active(&invite, c),
                        )
                        .icon(IconName::UserPlus)
                        .disabled(!can_mention || joined),
                    )
                    .separator()
                    .item(
                        menu_action("编辑助手", &weak, move |v, w, c| {
                            v.open_bot_form(Some(&edit), w, c)
                        })
                        .icon(IconName::SquarePen),
                    )
                    .item(
                        menu_action("从助手目录生成简介", &weak, move |v, w, c| {
                            v.retry_bot_summary(&summarize, w, c)
                        })
                        .icon(IconName::Sparkle),
                    )
                    .item(copy_text_item("复制助手名称", name.clone()))
                    .separator()
                    .item(
                        menu_action("在终端中打开目录", &weak, move |v, w, c| {
                            let room = v.active_bot_conversation().map(|room| room.id.clone());
                            if let Err(e) =
                                v.open_bot_directory_in_room(&dir, room.as_deref(), w, c)
                            {
                                v.show_bot_ui_error(e, c);
                            }
                        })
                        .icon(IconName::SquareTerminal),
                    )
                    .when(ssh, |menu| {
                        let label = if connected {
                            "断开主机"
                        } else if connecting {
                            "正在连接…"
                        } else {
                            "连接主机"
                        };
                        menu.item(
                            menu_action(label, &weak, move |v, w, c| {
                                if connected {
                                    if let Some(link) =
                                        v.bot_tab(&profile).and_then(|t| t.connection.clone())
                                    {
                                        v.disconnect(link);
                                    }
                                } else if !v.bot_online(&profile) && !v.bot_connecting(&profile) {
                                    v.connect_bot_host(&profile, w, c);
                                }
                            })
                            .icon(IconName::Plug)
                            .disabled(connecting),
                        )
                    })
                    .separator()
                    .item(
                        menu_action(
                            if pinned { "取消置顶" } else { "置顶" },
                            &weak,
                            move |v, _, c| {
                                let list = &mut v.settings.bot_layout.pinned_bots;
                                if pinned {
                                    list.retain(|id| id != &pin);
                                } else if !list.contains(&pin) {
                                    list.push(pin.clone());
                                }
                                v.schedule_bot_layout_save(c);
                            },
                        )
                        .icon(if pinned {
                            IconName::PinOff
                        } else {
                            IconName::Pin
                        }),
                    )
                    .item(
                        menu_action(
                            if hidden { "取消隐藏" } else { "隐藏" },
                            &weak,
                            move |v, _, c| {
                                if let Err(e) = v.change_bot_store(
                                    |s| {
                                        if let Some(b) = s.bots.iter_mut().find(|b| b.id == hide) {
                                            b.hidden = !hidden;
                                        }
                                        Ok(())
                                    },
                                    c,
                                ) {
                                    v.show_bot_ui_error(e, c);
                                }
                            },
                        )
                        .icon(if hidden {
                            IconName::Eye
                        } else {
                            IconName::EyeOff
                        }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::element(move |_, _| {
                            div().text_color(p.danger).child("删除助手")
                        })
                        .icon(icon(IconName::Trash, 14., p.danger))
                        .on_click(move |_, w, c| {
                            let _ = delete_view.update(c, |v, c| {
                                v.confirm_bot_removal(&remove, Removal::Bot, w, c)
                            });
                        }),
                    )
            })
    }
}
