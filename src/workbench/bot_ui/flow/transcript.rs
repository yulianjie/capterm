use super::cards::flow_activity_lines;
use super::viewport::{Rows, Viewport};
use super::*;
use crate::bot::conversation::TurnEventKind;
use crate::workbench::bot_chat::TurnKey;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};

enum TurnEntry<'a> {
    Work(&'a BoardTask, Option<&'a BotRun>),
    Question(&'a BoardTask, Option<&'a BotRun>),
    PreviousAnswer(&'a BoardTask, usize, &'a crate::bot::board::TaskQuestion),
    Handoff(&'a BoardTask),
    System(usize, &'a crate::bot::conversation::TurnEvent),
    Run(&'a BotRun),
    ReplyPreview(&'a str),
    Reply,
}

impl TurnEntry<'_> {
    fn row_key(&self, turn: &MainTurn) -> String {
        match self {
            Self::Work(task, _) => format!("work-{}", task.id),
            Self::Question(task, _) => format!("question-{}", task.id),
            Self::PreviousAnswer(task, index, _) => format!("answer-{}-{index}", task.id),
            Self::Handoff(task) => format!("handoff-{}", task.id),
            Self::System(index, _) => format!("system-{}-{index}", turn.id),
            Self::Run(run) => format!("run-{}", run.id),
            Self::ReplyPreview(_) | Self::Reply => format!("reply-{}", turn.id),
        }
    }
}

#[derive(Clone, Copy)]
enum TaskPostKind<'a> {
    Work,
    Question,
    Handoff { child_id: &'a str },
}

impl TaskPostKind<'_> {
    fn identity(self, author_task_id: &str) -> (&'static str, String) {
        // Sibling handoffs share an author and reply target, but each child
        // needs its own GPUI subtree, including its hover actions.
        let (kind, id) = match self {
            Self::Work => ("work", author_task_id),
            Self::Question => ("question", author_task_id),
            Self::Handoff { child_id } => ("handoff", child_id),
        };
        (kind, format!("post-{kind}-{id}"))
    }
}

fn prior_task_runs<'a>(
    runs: &'a [std::sync::Arc<BotRun>],
    task_id: &'a str,
    current: Option<&'a BotRun>,
) -> impl Iterator<Item = &'a BotRun> {
    let current_id = current.map(|run| run.id.as_str());
    runs.iter().map(std::sync::Arc::as_ref).filter(move |run| {
        run.task_id.as_deref() == Some(task_id)
            && current_id != Some(run.id.as_str())
            && (!run.output.trim().is_empty() || !run.activity.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::{TaskPostKind, prior_task_runs, visible_run_activity, visible_run_reply};
    use crate::bot::{BotRun, BotRunStatus};

    #[test]
    fn sibling_handoffs_have_distinct_post_and_hover_action_ids() {
        let posts = [
            TaskPostKind::Work,
            TaskPostKind::Question,
            TaskPostKind::Handoff { child_id: "a" },
            TaskPostKind::Handoff { child_id: "b" },
        ];
        let ids = posts.map(|post| post.identity("parent").1);
        assert_eq!(
            ids,
            [
                "post-work-parent",
                "post-question-parent",
                "post-handoff-a",
                "post-handoff-b"
            ]
        );
    }

    #[test]
    fn streaming_off_hides_partial_replies_but_keeps_tool_activity() -> anyhow::Result<()> {
        let mut run = serde_json::from_value::<BotRun>(serde_json::json!({
            "id": "run", "bot_id": "assistant", "bot_name": "Assistant",
            "prompt": "request", "output": "partial reply", "status": "running", "started_at": 1,
            "activity": [
                { "at": 1, "kind": "note", "text": "partial reply" },
                { "at": 2, "kind": "tool", "text": "reading files" }
            ]
        }))?;
        let activity_count = |run: &BotRun, streaming| visible_run_activity(run, streaming).count();

        assert_eq!(visible_run_reply(&run, true), "partial reply");
        assert_eq!(activity_count(&run, true), 2);
        assert_eq!(visible_run_reply(&run, false), "");
        assert_eq!(
            visible_run_activity(&run, false).next().unwrap().text,
            "reading files"
        );
        assert_eq!(activity_count(&run, false), 1);

        run.status = BotRunStatus::Succeeded;
        run.output.push_str(" finished");
        assert_eq!(visible_run_reply(&run, false), "partial reply finished");
        assert_eq!(activity_count(&run, false), 2);
        Ok(())
    }

    #[test]
    fn continuation_keeps_prior_replies_without_duplicating_the_current_run() {
        let run = |id: &str, task: &str, output: &str, status: &str| {
            std::sync::Arc::new(
                serde_json::from_value::<BotRun>(serde_json::json!({
                    "id": id, "bot_id": "assistant", "bot_name": "Assistant",
                    "task_id": task, "prompt": "request", "output": output,
                    "status": status, "started_at": 1
                }))
                .unwrap(),
            )
        };
        let runs = vec![
            run("first", "task", "First answer", "succeeded"),
            run("failed", "task", "Partial answer", "failed"),
            run("empty", "task", "  ", "succeeded"),
            run("other", "other-task", "Other answer", "succeeded"),
            run("current", "task", "Follow-up answer", "succeeded"),
        ];
        let replies: Vec<_> = prior_task_runs(&runs, "task", Some(&runs[4]))
            .map(|run| run.output.as_str())
            .collect();
        assert_eq!(replies, ["First answer", "Partial answer"]);
    }
}

impl Workbench {
    pub(super) fn bot_transcript(
        &self,
        thread: Option<&BotConversation>,
        width: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let direct = thread.and_then(|room| room.direct_bot_id.as_deref());
        let history = direct.and_then(|id| self.bot_dm_history(id, p, cx));
        let avatar_size = if width < 640. { 24. } else { 28. };
        if let Some(thread) = thread
            .filter(|room| history.is_some() || !room.runs.is_empty() || !room.turns.is_empty())
        {
            let legacy = thread.runs.iter().filter(|run| run.turn_id.is_none());
            let legacy_count = legacy.clone().count();
            let count = legacy_count + thread.turns.len();
            let pages = count.div_ceil(TRANSCRIPT_PAGE).max(1);
            let page = self.bot_ui.history_page.min(pages - 1);
            let show_jump = self.bot_ui.can_jump_to_latest(page);
            let follow_end = self.bot_ui.flow.pending_scroll.is_none()
                && self.bot_ui.flow.pending_round.is_none()
                && self.bot_ui.flow.pending_summary.is_none();
            let end = count.saturating_sub(page * TRANSCRIPT_PAGE);
            let start = end.saturating_sub(TRANSCRIPT_PAGE);
            let legacy_start = start.min(legacy_count);
            let legacy_end = end.min(legacy_count);
            let turn_start = start.saturating_sub(legacy_count);
            let turns = &thread.turns[turn_start..end.saturating_sub(legacy_count)];
            let viewport = self.transcript_viewport(width);
            let mut legacy_rows = Rows::default();
            for run in legacy.skip(legacy_start).take(legacy_end - legacy_start) {
                legacy_rows.push(&viewport, format!("legacy-{}", run.id), false, |item| {
                    let target = self.saved_assistant_avatar(&run.bot_id, &run.bot_name, 16., p);
                    item.gap(px(14.))
                        .child(
                            self.bot_user_message(
                                format!("legacy-{}-prompt", run.id),
                                &run.prompt,
                                run.started_at,
                                row()
                                    .gap(px(4.))
                                    .child(target)
                                    .child(muted(format!("@{}", run.bot_name), p)),
                                avatar_size,
                                p,
                                cx,
                            ),
                        )
                        .child(self.bot_transcript_run(thread, run, avatar_size, p, cx))
                });
            }
            return col()
                .relative()
                .flex_1()
                .min_h_0()
                .when(pages > 1, |transcript| {
                    transcript.child(self.bot_flow_pager(page, pages, p, cx))
                })
                .child(
                    col()
                        .when(page == 0, |element| {
                            self.bot_ui
                                .track_transcript_layout(element, follow_end, show_jump)
                        })
                        .id("bot-transcript")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.bot_ui.scroll)
                        .child(
                            col()
                                .flex_shrink_0()
                                .w_full()
                                .max_w(px(908.))
                                .mx_auto()
                                .gap(px(14.))
                                .px(px(if width < 640. {
                                    12.
                                } else if width < 900. {
                                    16.
                                } else {
                                    24.
                                }))
                                .pt(px(14.))
                                .pb(px(20.))
                                .children(history)
                                .children(legacy_rows.finish(&viewport))
                                .children(turns.iter().enumerate().map(|(index, turn)| {
                                    let number = turn_start + index + 1;
                                    self.bot_turn(thread, turn, number, width, &viewport, p, cx)
                                })),
                        ),
                )
                .child(
                    Scrollbar::vertical(&self.bot_ui.scroll)
                        .mode(ScrollbarMode::Always)
                        .styles(|styles| {
                            styles
                                .track(|style| style.width(px(12.)))
                                .thumb(|style| {
                                    style
                                        .bg(p.line_strong)
                                        .width(px(6.))
                                        .inset(px(3.))
                                        .radius(px(3.))
                                })
                                .thumb_hover(|style| style.bg(p.dim))
                                .thumb_active(|style| style.bg(p.muted))
                        }),
                )
                .when(show_jump, |transcript| {
                    transcript.child(
                        row()
                            .absolute()
                            .bottom(px(8.))
                            .left_0()
                            .right_0()
                            .justify_center()
                            .child(
                                icon_tool(
                                    "bot-transcript-latest",
                                    IconName::ArrowDownToLine,
                                    "回到最新消息",
                                    p,
                                )
                                .size(px(32.))
                                .min_w(px(32.))
                                .rounded_full()
                                .bg(p.raised)
                                .border_1()
                                .border_color(p.line_strong)
                                .text_color(p.ink)
                                .shadow_sm()
                                .tab_stop(true)
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.bot_ui.flow.pending_scroll = None;
                                        view.bot_ui.flow.pending_round = None;
                                        view.bot_ui.flow.pending_summary = None;
                                        view.bot_ui.jump_to_latest();
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                });
        }

        let read_only = thread.is_some_and(|room| {
            room.archived
                || (room.direct_bot_id.is_some() && self.bot_store.direct_bot(room).is_none())
        });
        col()
            .flex_1()
            .items_center()
            .justify_center()
            .text_center()
            .gap(px(10.))
            .px(px(16.))
            .child(
                row()
                    .size(px(42.))
                    .justify_center()
                    .rounded(px(10.))
                    .bg(p.tint)
                    .child(icon(IconName::MessageSquare, 22., p.accent)),
            )
            .child(
                heading(if read_only {
                    "暂无消息".to_owned()
                } else {
                    direct
                        .and_then(|id| self.bot_store.bots.iter().find(|bot| bot.id == id))
                        .map_or_else(
                            || "与主助手开始对话".to_owned(),
                            |bot| format!("与 {} 开始私聊", bot.name),
                        )
                })
                .text_size(ui_text(16.)),
            )
            .when(!read_only, |empty| {
                empty.child(muted(
                    if direct.is_some() {
                        "消息将直接交给这位助手处理。"
                    } else {
                        "主助手可以直接回答，也可以把任务交给会话成员。"
                    },
                    p,
                ))
            })
    }

    fn bot_flow_pager(&self, page: usize, pages: usize, p: Palette, cx: &Context<Self>) -> Div {
        row()
            .gap(px(7.))
            .justify_between()
            .px(px(12.))
            .py(px(3.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.line)
            .child(
                flow_link("bot-transcript-older", "较早消息", IconName::ChevronUp, p)
                    .disabled(page + 1 >= pages)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.bot_ui.show_history_page(page + 1);
                        view.bot_ui.scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    })),
            )
            .child(muted(format!("{} / {pages}", page + 1), p))
            .child(
                flow_link("bot-transcript-newer", "较新消息", IconName::ChevronDown, p)
                    .disabled(page == 0)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if page == 1 {
                            view.bot_ui.jump_to_latest();
                        } else {
                            view.bot_ui.show_history_page(page - 1);
                            view.bot_ui.scroll.set_offset(point(px(0.), px(0.)));
                        }
                        cx.notify();
                    })),
            )
    }

    fn bot_dm_history(&self, bot_id: &str, p: Palette, cx: &Context<Self>) -> Option<Div> {
        let mut records: Vec<_> = self
            .bot_store
            .conversations
            .iter()
            .filter(|room| {
                room.project_id == self.bot_store.active_project_id
                    && room.direct_bot_id.as_deref() != Some(bot_id)
            })
            .flat_map(|room| {
                room.tasks
                    .iter()
                    .filter(move |task| task.bot_id == bot_id)
                    .map(move |task| (room, task))
            })
            .collect();
        if records.is_empty() {
            return None;
        }
        records.sort_by_key(|(_, task)| {
            std::cmp::Reverse(task.finished_at.unwrap_or(task.created_at))
        });
        let all = self.bot_ui.flow.dm_history_open;
        let limit = if all { 12 } else { 2 };
        let remaining = records.len() > 2;
        Some(
            col()
                .gap(px(6.))
                .child(flow_divider(muted("其他会话中的任务", p), p))
                .children(records.into_iter().take(limit).rev().map(|(room, task)| {
                    let room_id = room.id.clone();
                    let task_id = task.id.clone();
                    row()
                        .px(px(6.))
                        .gap(px(7.))
                        .min_w_0()
                        .h(px(23.))
                        .child(icon(IconName::MessagesSquare, 14., p.muted))
                        .child(
                            muted(
                                format!(
                                    "在「{}」{} #{} {}",
                                    room.title,
                                    task.status.label(),
                                    task.seq,
                                    task.title
                                ),
                                p,
                            )
                            .min_w_0()
                            .truncate(),
                        )
                        .children(
                            flow_time(task.finished_at.unwrap_or(task.created_at), "%m-%d %H:%M")
                                .map(|time| muted(time, p).flex_shrink_0()),
                        )
                        .child(
                            flow_link(
                                format!("bot-dm-history-{}", task.id),
                                "打开",
                                IconName::ArrowRight,
                                p,
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.select_bot_thread(room_id.clone(), window, cx);
                                    view.focus_bot_task_card(&task_id, cx);
                                },
                            )),
                        )
                }))
                .when(remaining, |history| {
                    history.child(
                        flow_link(
                            "bot-dm-history-toggle",
                            if all {
                                "收起其他任务"
                            } else {
                                "更多相关任务"
                            },
                            IconName::Clock,
                            p,
                        )
                        .self_start()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.bot_ui.flow.dm_history_open = !view.bot_ui.flow.dm_history_open;
                            cx.notify();
                        })),
                    )
                }),
        )
    }

    fn bot_turn(
        &self,
        room: &BotConversation,
        turn: &MainTurn,
        number: usize,
        width: f32,
        viewport: &Viewport,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = format!("bot-turn-{}", turn.id);
        let direct = room.direct_bot_id.is_some();
        let round_key = format!("flow-round:{}", turn.id);
        let process_key = format!("flow-process:{}", turn.id);
        let expanded = self.flow_pref(&round_key, true);
        let tasks: Vec<_> = room
            .tasks
            .iter()
            .filter(|task| task.turn_id == turn.id)
            .map(|task| task.as_ref())
            .collect();
        let active = turn.status.is_running()
            || tasks
                .iter()
                .any(|task| task.status.is_active() || task.status == TaskStatus::WaitingUser);
        // Directly assigned work can be the only reply in a round.
        let process =
            active || direct || self.flow_pref(&process_key, turn.reply.trim().is_empty());
        let plan = !direct
            && tasks.iter().any(|task| task.parent_task_id().is_none())
            && tasks
                .iter()
                .any(|task| matches!(task.caller, TaskCaller::Coordinator));
        let avatar_size = if width < 640. { 24. } else { 28. };
        let inset = avatar_size + 10.;
        let end = flow_turn_end(turn, &tasks);
        let elapsed = end.map(|end| flow_long_elapsed(turn.started_at, Some(end)));
        let done = tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Succeeded)
            .count();
        let waits = tasks
            .iter()
            .filter(|task| task.status == TaskStatus::WaitingUser)
            .count();
        let handoffs = tasks.iter().filter(|task| task.handoff.is_some()).count();
        let answered = tasks
            .iter()
            .map(|task| {
                task.answered_questions.len()
                    + usize::from(task.question.as_ref().is_some_and(|q| q.answer.is_some()))
            })
            .sum::<usize>();
        let coordinator_resume = self.coordinator_resume_label(room, turn);
        let summary = if coordinator_resume.is_some() {
            format!("主助手已暂停 · {done} 项任务完成")
        } else if active {
            if waits == 0 {
                format!("运行中 {}", flow_elapsed(turn.started_at, None))
            } else {
                format!(
                    "运行中 {} · {waits} 项等待你",
                    flow_elapsed(turn.started_at, None)
                )
            }
        } else {
            let tasks_done = if done == tasks.len() && done > 0 {
                format!("{done} 项任务全部完成")
            } else if done > 0 {
                format!("{done} 项任务完成")
            } else {
                turn.status.label().to_owned()
            };
            elapsed.as_ref().map_or_else(
                || tasks_done.clone(),
                |elapsed| format!("{tasks_done} · 用时 {elapsed}"),
            )
        };
        let anchor = ScrollAnchor::for_handle(self.bot_ui.scroll.clone());
        let fold_anchor = anchor.clone();
        let pending = self.bot_ui.flow.pending_round.as_deref() == Some(turn.id.as_str());
        let pending_id = turn.id.clone();
        let weak = cx.weak_entity();
        let fold = cx.listener(move |view, _, window, cx| {
            fold_anchor.scroll_to(window, cx);
            view.set_flow_pref(&round_key, !expanded, cx);
        });
        let attached_anchor = anchor.clone();
        let anchor_id = self.bot_ui.flow.pending_summary.as_deref() == Some(turn.id.as_str());
        let mut entry = col()
            .id(id.clone())
            .anchor_scroll(Some(anchor))
            .gap(px(14.))
            .flex_shrink_0()
            .when(pending, |entry| {
                entry.child(
                    canvas(
                        move |_, window, cx| {
                            attached_anchor.scroll_to(window, cx);
                            let _ = weak.update(cx, |view, _| {
                                if view.bot_ui.flow.pending_round.as_deref()
                                    == Some(pending_id.as_str())
                                {
                                    view.bot_ui.flow.pending_round = None;
                                }
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
            });
        let key = TurnKey::new(&room.id, &turn.id);
        let resume_label = coordinator_resume.or_else(|| {
            if !room.archived && tasks.iter().any(|t| t.restorable()) {
                Some("恢复队列")
            } else if !room.archived
                && turn.revision_pending()
                && turn.status == BotRunStatus::Interrupted
            {
                Some("恢复调整")
            } else {
                None
            }
        });
        let resume = resume_label.map(|label| {
            let key = key.clone();
            flow_link(format!("{id}-resume"), label, IconName::RotateCcw, p).on_click(cx.listener(
                move |view, _, window, cx| {
                    if let Err(error) = view.resume_bot_schedule(&key, window, cx) {
                        view.show_bot_ui_error(BotUiError::action("恢复失败", error), cx);
                    }
                },
            ))
        });
        let switch = coordinator_resume.map(|_| {
            let room = room.id.clone();
            let turn = turn.id.clone();
            flow_link(
                format!("{id}-retry-cli"),
                "换 CLI 继续",
                IconName::SquareTerminal,
                p,
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                view.retry_dialog(&room, RetryTarget::Turn(turn.clone()), window, cx)
            }))
        });
        let stop = self.can_stop_bot_round(&key).then(|| {
            flow_link(format!("{id}-stop"), "停止本轮", IconName::CircleStop, p)
                .on_click(cx.listener(move |view, _, _, cx| view.cancel_main_turn(&key, cx)))
        });
        if !expanded {
            return entry.child(
                flow_card(p).child(
                    row()
                        .id(format!("{id}-round"))
                        .min_h(px(31.))
                        .gap(px(8.))
                        .px(px(8.))
                        .cursor_pointer()
                        .hover(|style| style.bg(p.hover))
                        .on_click(fold)
                        .child(flow_chevron(false, p))
                        .child(heading(format!("第 {number} 轮")).flex_shrink_0())
                        .child(
                            muted(
                                format!(
                                    "你：{}",
                                    preview(
                                        &crate::bot::attachments::message_label(&turn.prompt),
                                        120
                                    )
                                ),
                                p,
                            )
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                        )
                        .when(width >= 640., |line| {
                            line.child(self.flow_participant_avatars(&tasks, p))
                        })
                        .child(
                            muted(summary, p)
                                .max_w(px(if width < 640. { 112. } else { 240. }))
                                .truncate(),
                        )
                        .children(resume)
                        .children(switch)
                        .children(stop),
                ),
            );
        }
        let show_date = if direct {
            let stamp = flow_time(turn.started_at, "%Y-%m-%d");
            number
                .checked_sub(2)
                .and_then(|index| room.turns.get(index))
                .and_then(|earlier| flow_time(earlier.started_at, "%Y-%m-%d"))
                != stamp
        } else {
            true
        };
        entry = entry.when(show_date, |entry| {
            if direct {
                let now = chrono::Local::now().format("%Y-%m-%d").to_string();
                let day = if flow_time(turn.started_at, "%Y-%m-%d").as_deref() == Some(now.as_str())
                {
                    "今天".to_owned()
                } else {
                    flow_time(turn.started_at, "%m-%d").unwrap_or_default()
                };
                entry.child(flow_divider(muted(day, p), p))
            } else {
                entry.child(flow_divider(
                    Button::new(format!("{id}-round"))
                        .ghost()
                        .h(px(22.))
                        .px(px(5.))
                        .text_color(p.muted)
                        .text_size(ui_text(11.5))
                        .icon(flow_chevron(true, p))
                        .label(format!(
                            "第 {number} 轮 · {}",
                            flow_time(turn.started_at, "%H:%M").unwrap_or_default()
                        ))
                        .on_click(fold),
                    p,
                ))
            }
        });
        let mut rows = Rows::default();
        rows.push(viewport, format!("{id}-prompt"), pending, |item| {
            item.child(self.bot_user_message(
                format!("{id}-prompt"),
                &turn.prompt,
                turn.started_at,
                self.flow_recipients(&id, Some(room), &turn.prompt, p),
                avatar_size,
                p,
                cx,
            ))
        });
        if !active && !direct && !tasks.is_empty() {
            let mut details = vec![format!("{} 项任务", tasks.len())];
            if plan {
                details.insert(0, "派工计划".to_owned());
            }
            if handoffs > 0 {
                details.push(format!("{handoffs} 次交接"));
            }
            if answered > 0 {
                details.push(format!("你回答了 {answered} 个问题"));
            }
            let process_anchor = ScrollAnchor::for_handle(self.bot_ui.scroll.clone());
            let attached = process_anchor.clone();
            rows.push(viewport, format!("{id}-process"), false, |item| {
                item.child(
                    flow_card(p).border_dashed().bg(p.base).ml(px(inset)).child(
                        row()
                            .id(format!("{id}-process"))
                            .anchor_scroll(Some(attached))
                            .min_h(px(31.))
                            .gap(px(8.))
                            .px(px(8.))
                            .cursor_pointer()
                            .hover(|style| style.bg(p.hover))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                process_anchor.scroll_to(window, cx);
                                view.set_flow_pref(&process_key, !process, cx);
                            }))
                            .child(flow_chevron(process, p))
                            .child(heading("执行过程").flex_shrink_0())
                            .when(width >= 640., |head| {
                                head.child(self.flow_participant_avatars(&tasks, p))
                            })
                            .child(muted(details.join(" · "), p).flex_1().min_w_0().truncate())
                            .when_some(elapsed.as_ref(), |head, elapsed| {
                                head.child(muted(format!("用时 {elapsed}"), p).flex_shrink_0())
                            }),
                    ),
                )
            });
        }
        let target = self.bot_ui.flow.pending_scroll.as_deref();
        if process && plan {
            rows.push(
                viewport,
                format!("plan-{}", turn.id),
                target.is_some(),
                |row_container| {
                    row_container.child(
                        row()
                            .items_start()
                            .gap(px(10.))
                            .child(self.coordinator_avatar(avatar_size, p))
                            .child(
                                self.bot_flow_plan(room, turn, &tasks, width, p, cx)
                                    .flex_1()
                                    .min_w_0(),
                            ),
                    )
                },
            );
        }
        let mut events = Vec::new();
        if process {
            for task in &tasks {
                let run = self.flow_task_run(room, task);
                // A continuation starts a new run without replacing earlier conversation history.
                for prior in prior_task_runs(&room.runs, &task.id, run) {
                    events.push((prior.started_at, TurnEntry::Run(prior)));
                }
                if task.status != TaskStatus::Queued || !plan || run.is_some() {
                    events.push((
                        run.map_or(task.created_at, |run| run.started_at),
                        TurnEntry::Work(task, run),
                    ));
                }
                if task.handoff.is_some() {
                    events.push((task.created_at, TurnEntry::Handoff(task)));
                }
                for (index, answer) in task.answered_questions.iter().enumerate() {
                    events.push((
                        answer
                            .answered_at
                            .or(answer.opened_at)
                            .unwrap_or(task.created_at),
                        TurnEntry::PreviousAnswer(task, index, answer),
                    ));
                }
                if let Some(question) = &task.question {
                    let recorded = question
                        .opened_at
                        .or_else(|| run.and_then(|run| run.finished_at));
                    let at = recorded.unwrap_or_else(|| {
                        if question.answer.is_none() {
                            u64::MAX
                        } else {
                            task.created_at
                        }
                    });
                    events.push((at, TurnEntry::Question(task, run)));
                }
            }
            for run in room.runs.iter().filter(|run| {
                run.turn_id.as_deref() == Some(turn.id.as_str()) && run.task_id.is_none()
            }) {
                events.push((run.started_at, TurnEntry::Run(run)));
            }
        }
        // Scope controls by the source record, not the task or its position
        // after merging and sorting the live timeline.
        for (index, event) in turn
            .events
            .iter()
            .enumerate()
            .filter(|(_, event)| event.kind != TurnEventKind::Plan && event.kind.visible())
        {
            events.push((event.at, TurnEntry::System(index, event)));
        }
        if !turn.reply.trim().is_empty() {
            let at = if active {
                turn.finished_at.unwrap_or(turn.started_at)
            } else {
                end.unwrap_or(u64::MAX)
            };
            events.push((at, TurnEntry::Reply));
        } else if let Some(text) = self.coordinator_reply_preview(&room.id, &turn.id) {
            events.push((u64::MAX, TurnEntry::ReplyPreview(text)));
        }
        events.sort_by_key(|(t, event)| {
            (
                *t,
                match event {
                    TurnEntry::Handoff(_) => 0,
                    TurnEntry::Work(_, _) | TurnEntry::Run(_) => 1,
                    TurnEntry::Question(_, _) | TurnEntry::PreviousAnswer(..) => 2,
                    TurnEntry::System(..) => 3,
                    TurnEntry::Reply | TurnEntry::ReplyPreview(_) => 4,
                },
            )
        });
        let last_handoff = tasks
            .iter()
            .rev()
            .find(|task| task.handoff.is_some())
            .map(|task| task.id.as_str());
        let mut previous: Option<(&str, u64)> = None;
        for (at, event) in events {
            if let TurnEntry::Work(task, run) = &event
                && task.status == TaskStatus::WaitingUser
                && task.question.as_ref().is_some_and(|q| q.answer.is_none())
                && run.is_none_or(|run| {
                    let streaming = self.settings.bot_stream_replies;
                    visible_run_reply(run, streaming).is_empty()
                        && visible_run_activity(run, streaming).next().is_none()
                })
            {
                // The question is the only post for a paused task with no output.
                previous = None;
                continue;
            }
            let author = match event {
                TurnEntry::Work(task, _) | TurnEntry::Question(task, _) => {
                    Some(task.bot_id.as_str())
                }
                TurnEntry::Handoff(task) => match &task.caller {
                    TaskCaller::Assistant { bot_id, .. } => Some(bot_id.as_str()),
                    _ => Some("coordinator"),
                },
                TurnEntry::Run(run) => Some(run.bot_id.as_str()),
                TurnEntry::Reply | TurnEntry::ReplyPreview(_) => Some("coordinator"),
                TurnEntry::System(..) | TurnEntry::PreviousAnswer(..) => None,
            };
            let continuation = author
                .zip(previous)
                .is_some_and(|(author, (previous, time))| {
                    author == previous && at.saturating_sub(time) <= 120
                });
            previous = author.map(|author| (author, at));
            let force = match &event {
                TurnEntry::Work(task, _) => target == Some(task.id.as_str()),
                TurnEntry::Question(..) => true, // Keep the active answer editor mounted.
                TurnEntry::Reply => anchor_id,
                _ => false,
            };
            rows.push(viewport, event.row_key(turn), force, |entry| match event {
                TurnEntry::Work(task, run) => entry.child(
                    self.bot_task_post(
                        room,
                        task,
                        TaskPostKind::Work,
                        at,
                        continuation,
                        avatar_size,
                        p,
                        cx,
                        col()
                            .gap(px(4.))
                            .children(run.map(|run| self.bot_run_content(run, p, cx)))
                            .child(self.bot_flow_work_card(room, task, run, width, p, cx)),
                    ),
                ),
                TurnEntry::PreviousAnswer(task, index, question) => entry.child(
                    self.bot_flow_question(room, task, question, None, width < 640., p, cx)
                        .id(format!("previous-answer-{}-{index}", task.id))
                        .ml(px(inset)),
                ),
                TurnEntry::Question(task, run) => entry.child(self.bot_task_post(
                    room,
                    task,
                    TaskPostKind::Question,
                    at,
                    continuation,
                    avatar_size,
                    p,
                    cx,
                    self.bot_flow_question(
                        room,
                        task,
                        task.question.as_ref().expect("question entry"),
                        run,
                        width < 640.,
                        p,
                        cx,
                    ),
                )),
                TurnEntry::Handoff(task) => {
                    let parent = task.parent_task_id().and_then(|id| room.task(id));
                    let card = self.bot_flow_handoff(
                        room,
                        task,
                        width,
                        last_handoff == Some(task.id.as_str()),
                        p,
                        cx,
                    );
                    if let Some(parent) = parent {
                        entry.child(self.bot_task_post(
                            room,
                            parent,
                            TaskPostKind::Handoff { child_id: &task.id },
                            at,
                            continuation,
                            avatar_size,
                            p,
                            cx,
                            card,
                        ))
                    } else {
                        entry.child(
                            row()
                                .items_start()
                                .gap(px(10.))
                                .child(self.coordinator_avatar(avatar_size, p))
                                .child(
                                    col()
                                        .min_w_0()
                                        .flex_1()
                                        .gap(px(4.))
                                        .child(flow_message_header(
                                            &format!("handoff-{}", task.id),
                                            "主助手",
                                            at,
                                            p,
                                        ))
                                        .child(card),
                                ),
                        )
                    }
                }
                TurnEntry::Run(run) => {
                    entry.child(self.bot_transcript_run(room, run, avatar_size, p, cx))
                }
                TurnEntry::System(index, event) if event.kind == TurnEventKind::Steering => entry
                    .child(self.bot_user_message(
                        format!("{id}-steering-{index}"),
                        &event.message,
                        event.at,
                        muted("插话 · 主助手", p),
                        avatar_size,
                        p,
                        cx,
                    )),
                TurnEntry::System(index, event) => entry.child(
                    self.bot_turn_system_event(room, event, inset, p, cx)
                        .id(("system-event", index)),
                ),
                TurnEntry::ReplyPreview(text) => entry.child(
                    row()
                        .items_start()
                        .gap(px(10.))
                        .child(self.coordinator_avatar(avatar_size, p))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(4.))
                                .child(flow_message_header(
                                    &format!("synth-{}", turn.id),
                                    "主助手",
                                    turn.started_at,
                                    p,
                                ))
                                .child(self.bot_ui.markdown.render(
                                    format!("synth-{}-block-0", turn.id),
                                    text,
                                    cx.weak_entity(),
                                    self.bot_room_link_origin(room),
                                )),
                        ),
                ),
                TurnEntry::Reply => entry.child(self.bot_turn_reply(
                    room,
                    turn,
                    &tasks,
                    number,
                    active,
                    at,
                    avatar_size,
                    anchor_id,
                    &summary,
                    p,
                    cx,
                )),
            });
        }
        entry = entry.children(rows.finish(viewport));
        let show_detail = !turn.detail.is_empty()
            && turn.status != BotRunStatus::Succeeded
            && (turn.status.is_running()
                || turn.events.is_empty()
                || (matches!(
                    turn.status,
                    BotRunStatus::Failed | BotRunStatus::Interrupted
                ) && !turn.events.iter().any(|event| event.message == turn.detail)));
        entry.when(show_detail || stop.is_some() || resume.is_some(), |entry| {
            entry.child(
                row()
                    .flex_wrap()
                    .ml(px(inset))
                    .gap(px(8.))
                    .when(show_detail, |line| {
                        line.child(icon(IconName::Info, 14., p.muted))
                            .child(message_text(
                                turn.detail.clone(),
                                bot_status_color(turn.status, p),
                            ))
                    })
                    .children(resume)
                    .children(switch)
                    .children(stop),
            )
        })
    }

    fn flow_participant_avatars(&self, tasks: &[&BoardTask], p: Palette) -> Div {
        let mut shown = std::collections::HashSet::new();
        row().gap(px(1.)).flex_shrink_0().children(
            tasks
                .iter()
                .filter_map(|task| {
                    shown
                        .insert(task.bot_id.as_str())
                        .then(|| self.flow_task_avatar(task, 16., p))
                })
                .take(5),
        )
    }

    fn bot_user_message(
        &self,
        id: String,
        text: &str,
        at: u64,
        recipients: impl IntoElement,
        avatar_size: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let images = crate::bot::attachments::message_images(text);
        let text = crate::bot::attachments::message_text(text);
        row()
            .items_start()
            .gap(px(10.))
            .child(
                row()
                    .size(px(avatar_size))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded_full()
                    .bg(p.hover)
                    .text_color(p.muted)
                    .text_size(ui_text(12.))
                    .child("你"),
            )
            .child(
                col()
                    .min_w_0()
                    .flex_1()
                    .gap(px(4.))
                    .child(
                        row()
                            .min_w_0()
                            .gap(px(7.))
                            .h(px(22.))
                            .child(heading("你").text_size(ui_text(13.)).flex_shrink_0())
                            .child(icon(IconName::ArrowRight, 12., p.muted))
                            .child(recipients)
                            .children(
                                flow_time(at, "%H:%M:%S")
                                    .map(|time| muted(time, p).flex_shrink_0()),
                            ),
                    )
                    .child(
                        col()
                            .min_w_0()
                            .gap(px(5.))
                            .rounded(px(8.))
                            .bg(p
                                .accent
                                .opacity(if self.settings.light { 0.10 } else { 0.17 }))
                            .px(px(12.))
                            .pt(px(7.))
                            .pb(px(8.))
                            .children(self.bot_image_attachments(
                                &id,
                                &images,
                                false,
                                avatar_size < 28.,
                                p,
                                cx,
                            ))
                            .when(!text.trim().is_empty(), |bubble| {
                                bubble.child(
                                    self.flow_markdown(
                                        id,
                                        text.trim_end(),
                                        false,
                                        p,
                                        cx,
                                        self.active_bot_conversation()
                                            .and_then(|room| self.bot_room_link_origin(room)),
                                    ),
                                )
                            }),
                    ),
            )
    }

    pub(super) fn flow_recipients(
        &self,
        id: &str,
        room: Option<&BotConversation>,
        text: &str,
        p: Palette,
    ) -> Div {
        if let Some(bot) = room.and_then(|room| self.bot_store.direct_bot(room)) {
            let name = format!("@{}", bot.name);
            return row()
                .gap(px(4.))
                .min_w_0()
                .child(bot_avatar(
                    &bot.name,
                    avatar_color(&bot.color),
                    bot.avatar.as_ref(),
                    16.,
                    p,
                ))
                .child(
                    muted(name.clone(), p)
                        .id(format!("{id}-recipients"))
                        .min_w_0()
                        .truncate()
                        .tooltip(bot_text_tooltip(name)),
                );
        }
        if let Ok(addressed) = self.bot_store.project_message(room, text, None) {
            if addressed.everyone {
                return row()
                    .gap(px(4.))
                    .child(icon(IconName::Users, 13., p.muted))
                    .child(muted("@全体", p));
            }
            if !addressed.assistants.is_empty() {
                let caption = addressed
                    .assistants
                    .iter()
                    .filter_map(|id| self.bot_store.bots.iter().find(|bot| &bot.id == id))
                    .map(|bot| format!("@{}", bot.name))
                    .collect::<Vec<_>>()
                    .join(" ");
                return row().min_w_0().child(
                    muted(caption.clone(), p)
                        .id(format!("{id}-recipients"))
                        .min_w_0()
                        .truncate()
                        .tooltip(bot_text_tooltip(caption)),
                );
            }
        }
        row()
            .gap(px(4.))
            .flex_shrink_0()
            .child(self.coordinator_avatar(16., p))
            .child(muted("主助手", p))
    }

    fn bot_task_post(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        post: TaskPostKind<'_>,
        at: u64,
        continuation: bool,
        avatar_size: f32,
        p: Palette,
        cx: &Context<Self>,
        body: Div,
    ) -> impl IntoElement {
        let (kind, id) = post.identity(&task.id);
        // A resumed task can have both an answered question and a current work post.
        // Only one of them should request a scroll.
        let focusable = if task.question.as_ref().is_some_and(|q| q.answer.is_none()) {
            matches!(post, TaskPostKind::Question)
        } else {
            matches!(post, TaskPostKind::Work)
        };
        let pending =
            focusable && self.bot_ui.flow.pending_scroll.as_deref() == Some(task.id.as_str());
        let highlighted =
            focusable && self.bot_ui.flow.highlight.as_deref() == Some(task.id.as_str());
        let anchor = ScrollAnchor::for_handle(self.bot_ui.scroll.clone());
        row()
            .id(id.clone())
            .group(id.clone())
            .anchor_scroll(Some(anchor.clone()))
            .relative()
            .items_start()
            .gap(px(10.))
            .when(continuation, |row| row.mt(px(-9.)))
            .when(pending, |row| {
                row.child(self.flow_task_scroll_canvas(task.id.clone(), anchor, cx))
            })
            .child(if continuation {
                div().w(px(avatar_size)).flex_shrink_0()
            } else {
                self.flow_task_avatar(task, avatar_size, p)
            })
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .when(!continuation, |content| {
                        content.child(
                            row()
                                .h(px(22.))
                                .min_w_0()
                                .gap(px(8.))
                                .child(
                                    selectable_bot_text(
                                        format!("{id}-author"),
                                        task.bot_name.clone(),
                                        |name| {
                                            heading(name)
                                                .text_size(ui_text(13.))
                                                .max_w(relative(0.58))
                                        },
                                    )
                                    .tooltip(bot_text_tooltip(task.bot_name.clone()))
                                    .context_menu({
                                        let name = task.bot_name.clone();
                                        move |menu, _, _| {
                                            menu.item(copy_text_item("复制助手名称", name.clone()))
                                        }
                                    }),
                                )
                                .child(self.flow_task_chip(room, task, kind, p, cx))
                                .when(at != u64::MAX, |header| {
                                    header.children(flow_time(at, "%H:%M:%S").map(|time| {
                                        copyable_text(
                                            format!("{id}-time"),
                                            "复制时间",
                                            time,
                                            |time| muted(time, p).flex_shrink_0(),
                                        )
                                    }))
                                }),
                        )
                    })
                    .child(body.when(highlighted, |body| {
                        body.rounded(px(8.)).border_1().border_color(p.warn)
                    })),
            )
            .child(self.bot_task_hover_actions(room, task, id, p, cx))
    }

    fn bot_task_hover_actions(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        id: String,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let reply_room = room.id.clone();
        let reply_task = task.id.clone();
        let reply_name = task.bot_name.clone();
        let logs_room = room.id.clone();
        let logs_task = task.id.clone();
        let logs_bot = task.bot_id.clone();
        let takeover_room = room.id.clone();
        let takeover_task = task.id.clone();
        let selected_avatar = task.avatar.clone();
        let task_uuid = task.id.clone();
        let copy = self
            .flow_task_run(room, task)
            .map(|run| visible_run_reply(run, self.settings.bot_stream_replies))
            .filter(|reply| !reply.is_empty())
            .map_or_else(
                || {
                    task.question.as_ref().map_or_else(
                        || task.request.to_string(),
                        |question| question.question.clone(),
                    )
                },
                str::to_owned,
            );
        let weak = cx.weak_entity();
        let choices = self
            .bot_store
            .members(room)
            .filter(|bot| bot.id != task.bot_id)
            .map(|bot| (bot.id.clone(), bot.name.clone()))
            .collect::<Vec<_>>();
        let reassign_room = room.id.clone();
        let reassign_task = task.id.clone();
        let can_reassign = !room.archived
            && task.status == TaskStatus::WaitingUser
            && task
                .question
                .as_ref()
                .is_some_and(|q| q.system && !q.limit_approval);
        row()
            .absolute()
            .right_0()
            .top(px(-3.))
            .gap(px(1.))
            .p(px(2.))
            .rounded(px(6.))
            .bg(p.raised)
            .border_1()
            .border_color(p.line)
            .invisible()
            .group_hover(id.clone(), |style| style.visible())
            .when(!room.archived, |row| {
                row.child(
                    icon_tool(format!("{id}-reply"), IconName::Reply, "回复", p).on_click(
                        cx.listener(move |view, _, window, cx| {
                            view.bot_ui.flow.reply =
                                Some((reply_room.clone(), reply_task.clone(), reply_name.clone()));
                            view.refresh_bot_reply_context(cx);
                            view.focus_bot_composer(window, cx);
                            cx.notify();
                        }),
                    ),
                )
            })
            .child(
                icon_tool(format!("{id}-copy"), IconName::Copy, "复制", p).on_click(
                    move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    },
                ),
            )
            .child(
                icon_tool(
                    format!("{id}-logs"),
                    IconName::ScrollText,
                    "查看 CLI 日志",
                    p,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_bot_task_logs(&logs_bot, &logs_room, &logs_task, window, cx);
                })),
            )
            .child(
                icon_tool(format!("{id}-more"), IconName::Ellipsis, "更多任务操作", p)
                    .dropdown_menu(move |mut menu, window, cx| {
                        let task_id = task_uuid.clone();
                        let room = takeover_room.clone();
                        let task = takeover_task.clone();
                        menu = menu
                            .item(menu_action("复制任务 ID", &weak, move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(task_id.clone()));
                            }))
                            .item(menu_action(
                                "在终端中打开目录",
                                &weak,
                                move |view, window, cx| {
                                    if let Err(error) =
                                        view.open_bot_task_directory(&room, &task, window, cx)
                                    {
                                        view.show_bot_ui_error(error, cx);
                                    }
                                },
                            ));
                        let avatar_room = takeover_room.clone();
                        let avatar_task = takeover_task.clone();
                        let avatar_owner = weak.clone();
                        let selected_avatar = selected_avatar.clone();
                        menu = menu.submenu("更换任务头像", window, cx, move |menu, _, _| {
                            super::super::task_avatar::build_avatar_menu(
                                menu,
                                avatar_room.clone(),
                                avatar_task.clone(),
                                selected_avatar.clone(),
                                avatar_owner.clone(),
                            )
                        });
                        if can_reassign {
                            for (bot, name) in &choices {
                                let room = reassign_room.clone();
                                let task = reassign_task.clone();
                                let bot = bot.clone();
                                menu = menu.item(menu_action(
                                    format!("改派给 {name}"),
                                    &weak,
                                    move |view, window, cx| {
                                        if let Err(error) =
                                            view.reassign_bot_task(&room, &task, &bot, window, cx)
                                        {
                                            view.show_bot_ui_error(error, cx);
                                        }
                                    },
                                ));
                            }
                        }
                        menu
                    }),
            )
    }

    fn bot_turn_reply(
        &self,
        room: &BotConversation,
        turn: &MainTurn,
        tasks: &[&BoardTask],
        number: usize,
        active: bool,
        at: u64,
        avatar_size: f32,
        pending: bool,
        summary: &str,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = format!("synth-{}", turn.id);
        let weak = cx.weak_entity();
        let pending_id = turn.id.clone();
        let anchor = ScrollAnchor::for_handle(self.bot_ui.scroll.clone());
        let attached = anchor.clone();
        let time = if at == u64::MAX { turn.started_at } else { at };
        let (text, steps) = if active || tasks.is_empty() {
            (turn.reply.as_str(), Vec::new())
        } else {
            summary_steps(&turn.reply)
        };
        let inside = self.bot_markdown(id.clone(), text, p, cx, self.bot_room_link_origin(room));
        let raw_reply = turn.reply.clone();
        let mut ordered_tasks = tasks.to_vec();
        ordered_tasks.sort_by_key(|task| task.created_at);
        let status_color = bot_status_color(turn.status, p);
        row()
            .id(id.clone())
            .group(id.clone())
            .anchor_scroll(Some(anchor))
            .relative()
            .items_start()
            .gap(px(10.))
            .when(pending, |row| {
                row.child(
                    canvas(
                        move |_, window, cx| {
                            attached.scroll_to(window, cx);
                            let _ = weak.update(cx, |view, _| {
                                if view.bot_ui.flow.pending_summary.as_deref()
                                    == Some(pending_id.as_str())
                                {
                                    view.bot_ui.flow.pending_summary = None;
                                }
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
            })
            .child(self.coordinator_avatar(avatar_size, p))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(flow_message_header(&id, "主助手", time, p))
                    .child(if active || tasks.is_empty() {
                        col().child(inside)
                    } else {
                        flow_card(p)
                            .border_color(status_color.opacity(0.40))
                            .child(
                                flow_card_header()
                                    .flex_wrap()
                                    .gap_y(px(2.))
                                    .py(px(5.))
                                    .child(flow_task_status(
                                        TaskStatus::from(turn.status),
                                        false,
                                        p,
                                    ))
                                    .child(
                                        heading(format!("第 {number} 轮汇总"))
                                            .flex_shrink_0()
                                            .text_color(status_color),
                                    )
                                    .child(muted(summary.to_owned(), p)),
                            )
                            .child(
                                col()
                                    .px(px(12.))
                                    .pb(px(6.))
                                    .gap(px(3.))
                                    .child(inside)
                                    .children(ordered_tasks.iter().map(|task| {
                                        let room_id = room.id.clone();
                                        let task_id = task.id.clone();
                                        let bot = task.bot_id.clone();
                                        let issue_color = bot_task_issue_color(task.status, p);
                                        let progress = task.progress.as_deref();
                                        let detail = task.detail.as_deref();
                                        let reports = if issue_color.is_some() {
                                            [detail, progress]
                                        } else {
                                            [progress, detail]
                                        };
                                        let result: SharedString = reports
                                            .into_iter()
                                            .flatten()
                                            .find(|text| !text.trim().is_empty())
                                            .or_else(|| {
                                                self.flow_task_run(room, task).and_then(|run| {
                                                    visible_run_reply(
                                                        run,
                                                        self.settings.bot_stream_replies,
                                                    )
                                                    .lines()
                                                    .find(|line| !line.trim().is_empty())
                                                })
                                            })
                                            .unwrap_or(&task.title)
                                            .to_owned()
                                            .into();
                                        row()
                                            .items_start()
                                            .min_h(px(20.))
                                            .gap(px(6.))
                                            .child(
                                                flow_task_status(task.status, false, p).h(px(19.)),
                                            )
                                            .child(
                                                Button::new(format!("result-{task_id}"))
                                                    .ghost()
                                                    .h(px(19.))
                                                    .px(px(0.))
                                                    .accessibility_label(format!(
                                                        "打开 #{} {}",
                                                        task.seq, task.title
                                                    ))
                                                    .tooltip(task.title.clone())
                                                    .child(flow_id(task.seq, p, cx))
                                                    .flex_shrink_0()
                                                    .on_click(cx.listener(
                                                        move |view, _, window, cx| {
                                                            view.open_bot_inspector(
                                                                &bot,
                                                                Some(&room_id),
                                                                Some(&task_id),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id(format!("result-text-{}", task.id))
                                                    .flex_1()
                                                    .text_size(ui_text(12.5))
                                                    .line_height(ui_text(19.))
                                                    .text_color(issue_color.unwrap_or(p.ink))
                                                    .min_w_0()
                                                    .line_clamp(if issue_color.is_some() {
                                                        2
                                                    } else {
                                                        1
                                                    })
                                                    .text_ellipsis()
                                                    .child(result.clone())
                                                    .tooltip(bot_text_tooltip(result)),
                                            )
                                    })),
                            )
                            .when(!steps.is_empty(), |card| {
                                card.child(
                                    col()
                                        .gap(px(5.))
                                        .border_t_1()
                                        .border_color(p.line)
                                        .px(px(12.))
                                        .py(px(8.))
                                        .child(
                                            row()
                                                .gap(px(8.))
                                                .flex_wrap()
                                                .child(heading("下一步"))
                                                .when(!room.archived, |row| {
                                                    row.child(muted("点击填入输入栏", p))
                                                }),
                                        )
                                        .children(steps.into_iter().enumerate().map(
                                            |(index, step)| {
                                                self.bot_summary_step(
                                                    format!("{id}-step-{index}"),
                                                    step,
                                                    room.archived,
                                                    p,
                                                    cx,
                                                )
                                            },
                                        )),
                                )
                            })
                    }),
            )
            .child(
                div()
                    .absolute()
                    .right_0()
                    .top_0()
                    .rounded(px(6.))
                    .bg(p.raised)
                    .invisible()
                    .group_hover(id.clone(), |style| style.visible())
                    .child(
                        icon_tool(format!("{id}-copy"), IconName::Copy, "复制回复原文", p)
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(raw_reply.clone()))
                            }),
                    ),
            )
    }

    fn bot_summary_step(
        &self,
        id: String,
        step: &str,
        archived: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let step: SharedString = step.to_owned().into();
        let label = message_text(step.clone(), p.ink).line_height(ui_text(18.));
        let container = div().id(format!("{id}-preview")).w_full().min_w_0();
        if archived {
            return container.child(label.px(px(10.)).py(px(5.)));
        }

        container.tooltip(bot_text_tooltip(step.clone())).child(
            Button::new(id)
                .ghost()
                .w_full()
                .min_w_0()
                .h_auto()
                .min_h(px(30.))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(p.line)
                .bg(p.raised)
                .cursor_pointer()
                .accessibility_label(format!("填入输入栏：{step}"))
                .child(
                    row()
                        .w_full()
                        .items_start()
                        .gap(px(8.))
                        .child(label.flex_1())
                        .child(div().flex_shrink_0().mt(px(2.)).child(icon(
                            IconName::Pencil,
                            13.,
                            p.accent,
                        ))),
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.bot_ui.composer.update(cx, |input, cx| {
                        let draft = input.value();
                        let end = draft.encode_utf16().count();
                        if draft.trim().is_empty() {
                            input.replace_text_in_range(Some(0..end), &step, window, cx);
                        } else {
                            input.replace_text_in_range(
                                Some(end..end),
                                &format!("\n{step}"),
                                window,
                                cx,
                            );
                        }
                    });
                    view.focus_bot_composer(window, cx);
                })),
        )
    }

    fn bot_turn_system_event(
        &self,
        room: &BotConversation,
        event: &crate::bot::conversation::TurnEvent,
        inset: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let room_id = room.id.clone();
        row()
            .ml(px(inset))
            .gap(px(8.))
            .items_start()
            .min_h(px(20.))
            .child(
                div()
                    .flex_shrink_0()
                    .mt(px(3.))
                    .child(icon(IconName::Info, 14., p.muted)),
            )
            .child(
                message_text(
                    if event.kind == TurnEventKind::Revision {
                        format!("主助手调整计划 · {}", event.message)
                    } else {
                        event.message.clone()
                    },
                    p.muted,
                )
                .flex_1()
                .text_size(ui_text(12.))
                .line_height(ui_text(19.)),
            )
            .when_some(
                event
                    .task_id
                    .as_ref()
                    .and_then(|id| room.task(id))
                    .filter(|task| !room.archived && task.status == TaskStatus::Interrupted),
                |row, task| {
                    let task_id = task.id.clone();
                    row.child(
                        flow_link(
                            format!("retry-system-{task_id}"),
                            if room.needs_exit_check(task) {
                                "核实中断任务"
                            } else if task.restorable() {
                                "恢复队列"
                            } else {
                                "重新运行"
                            },
                            IconName::RotateCcw,
                            p,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                if let Some(bot) = view
                                    .bot_store
                                    .conversations
                                    .iter()
                                    .find(|r| r.id == room_id)
                                    .and_then(|r| {
                                        r.task(&task_id).filter(|t| r.needs_exit_check(t))
                                    })
                                    .map(|t| t.bot_id.clone())
                                {
                                    view.open_bot_inspector(
                                        &bot,
                                        Some(&room_id),
                                        Some(&task_id),
                                        window,
                                        cx,
                                    );
                                    return;
                                }
                                if let Err(error) =
                                    view.retry_bot_task(&room_id, &task_id, window, cx)
                                {
                                    view.show_bot_ui_error(error, cx);
                                }
                            },
                        )),
                    )
                },
            )
    }

    fn bot_transcript_run(
        &self,
        room: &BotConversation,
        run: &BotRun,
        avatar_size: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let activity_key = format!("flow-run-activity:{}", run.id);
        let toggle_activity = activity_key.clone();
        let streaming = self.settings.bot_stream_replies;
        let activity = visible_run_activity(run, streaming)
            .filter(|event| inline_activity_offset(run, event, streaming).is_none());
        let has_activity = activity.clone().next().is_some();
        let activity_open = has_activity && self.flow_pref(&activity_key, run.status.is_running());
        let task_avatar = run
            .task_id
            .as_deref()
            .and_then(|id| room.task(id))
            .filter(|task| task.avatar.is_some());
        row()
            .items_start()
            .gap(px(10.))
            .child(task_avatar.map_or_else(
                || self.saved_assistant_avatar(&run.bot_id, &run.bot_name, avatar_size, p),
                |task| self.task_avatar(task, avatar_size, p),
            ))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(flow_message_header(
                        &format!("run-{}", run.id),
                        run.bot_name.clone(),
                        run.started_at,
                        p,
                    ))
                    .child(self.bot_run_content(run, p, cx))
                    .child(
                        flow_card(p)
                            .child(
                                flow_card_header()
                                    .id(format!("run-{}-activity", run.id))
                                    .when(has_activity, |head| {
                                        head.cursor_pointer()
                                            .hover(|style| style.bg(p.hover))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.set_flow_pref(
                                                    &toggle_activity,
                                                    !activity_open,
                                                    cx,
                                                );
                                            }))
                                    })
                                    .child(flow_task_status(TaskStatus::from(run.status), true, p))
                                    .child(muted(
                                        run_seconds(run).map_or_else(
                                            || "用时未知".to_owned(),
                                            |seconds| {
                                                format!("用时 {}", flow_long_duration(seconds))
                                            },
                                        ),
                                        p,
                                    ))
                                    .children(run.detail.as_ref().map(|detail| {
                                        muted(detail.clone(), p).min_w_0().truncate()
                                    }))
                                    .when(has_activity, |head| {
                                        head.child(div().flex_1())
                                            .child(flow_chevron(activity_open, p))
                                    }),
                            )
                            .when(activity_open, |card| {
                                card.child(flow_activity_lines(
                                    &activity_key,
                                    activity.collect(),
                                    true,
                                    run.status.is_running(),
                                    p,
                                    cx,
                                ))
                            }),
                    ),
            )
    }

    fn bot_run_content(&self, run: &BotRun, p: Palette, cx: &Context<Self>) -> Div {
        let streaming = self.settings.bot_stream_replies;
        let reply = visible_run_reply(run, streaming);
        let mut activities = visible_run_activity(run, streaming)
            .filter_map(|event| {
                inline_activity_offset(run, event, streaming).map(|offset| (offset, event))
            })
            .peekable();
        let mut content = col().min_w_0().gap(px(5.));
        let mut cursor = 0;
        let mut index = 0;
        while let Some((offset, activity)) = activities.next() {
            // Keep the display order even if an older store contains out-of-order offsets.
            let end = cursor.max(offset);
            let text = reply[cursor..end].trim_end();
            if !text.is_empty() {
                content = content.child(self.bot_run_markdown(run, index, text, p, cx));
            }
            let mut group = vec![activity];
            while activities.peek().is_some_and(|(offset, _)| *offset <= end) {
                group.push(activities.next().unwrap().1);
            }
            content = content.child(self.bot_inline_activity(run, index, group, p, cx));
            cursor = end;
            index += 1;
        }
        let tail = reply[cursor..].trim_matches('\n');
        if !tail.is_empty() {
            content = content.child(self.bot_run_markdown(run, index, tail, p, cx));
        }
        content
    }

    fn bot_run_markdown(
        &self,
        run: &BotRun,
        index: usize,
        text: &str,
        p: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = match index {
            0 => format!("run-{}-reply", run.id),
            _ => format!("run-{}-reply-{index}", run.id),
        };
        if run.status.is_running() {
            self.bot_ui
                .markdown
                .render(
                    format!("{id}-block-0"),
                    text,
                    cx.weak_entity(),
                    self.bot_run_link_origin(run),
                )
                .into_any_element()
        } else {
            self.bot_markdown(id, text, p, cx, self.bot_run_link_origin(run))
        }
    }

    pub(super) fn bot_markdown(
        &self,
        id: String,
        text: &str,
        p: Palette,
        cx: &Context<Self>,
        origin: Option<crate::workbench::bot_links::LinkOrigin>,
    ) -> AnyElement {
        self.flow_markdown(
            id,
            text,
            self.settings.bot_expand_replies_by_default,
            p,
            cx,
            origin,
        )
    }

    fn flow_markdown(
        &self,
        id: String,
        text: &str,
        expanded_by_default: bool,
        p: Palette,
        cx: &Context<Self>,
        origin: Option<crate::workbench::bot_links::LinkOrigin>,
    ) -> AnyElement {
        let line_count = text.lines().count();
        let long = text.len() > LONG_MESSAGE_BYTES || line_count > 24;
        let expanded = self.flow_pref(&format!("flow-message:{id}"), expanded_by_default);
        let short;
        let display = if long && !expanded {
            short = text.lines().take(12).collect::<Vec<_>>().join("\n");
            if short.len() > 4096 {
                &short[..short.floor_char_boundary(4096)]
            } else {
                &short
            }
        } else {
            text
        };
        let mut content = col().min_w_0().gap(px(3.));
        if long && !expanded {
            content = content.child(self.bot_ui.markdown.render(
                id.clone(),
                display,
                cx.weak_entity(),
                origin.clone(),
            ));
        } else {
            for (index, (segment, fold)) in flow_markdown_blocks(display).into_iter().enumerate() {
                let block_id = format!("{id}-block-{index}");
                if let Some((preview, remaining)) = fold {
                    let open =
                        self.flow_pref(&format!("flow-message:{block_id}"), expanded_by_default);
                    content = content.child(
                        col()
                            .min_w_0()
                            .child(self.bot_ui.markdown.render(
                                block_id.clone(),
                                if open { segment } else { &preview },
                                cx.weak_entity(),
                                origin.clone(),
                            ))
                            .child(self.flow_expand_link(block_id, open, remaining, p, cx)),
                    );
                } else if !segment.trim().is_empty() {
                    content = content.child(self.bot_ui.markdown.render(
                        block_id,
                        segment,
                        cx.weak_entity(),
                        origin.clone(),
                    ));
                }
            }
        }
        content
            .when(long, |body| {
                body.child(self.flow_expand_link(
                    id,
                    expanded,
                    line_count.saturating_sub(12),
                    p,
                    cx,
                ))
            })
            .into_any_element()
    }

    fn flow_expand_link(
        &self,
        id: String,
        open: bool,
        remaining: usize,
        p: Palette,
        cx: &Context<Self>,
    ) -> Button {
        let label = if open {
            "收起全文".to_owned()
        } else if remaining == 0 {
            "展开全文".to_owned()
        } else {
            format!("展开全文（还有 {remaining} 行）")
        };
        flow_link(
            format!("{id}-toggle"),
            label,
            if open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            },
            p,
        )
        .self_start()
        .on_click(cx.listener(move |view, _, _, cx| {
            view.set_flow_pref(&format!("flow-message:{id}"), !open, cx);
        }))
    }
}

fn flow_divider(label: impl IntoElement, p: Palette) -> Div {
    row()
        .h(px(22.))
        .gap(px(9.))
        .child(div().h(px(1.)).flex_1().bg(p.line))
        .child(label)
        .child(div().h(px(1.)).flex_1().bg(p.line))
}

pub(super) fn flow_turn_end(turn: &MainTurn, tasks: &[&BoardTask]) -> Option<u64> {
    turn.finished_at
        .into_iter()
        .chain(tasks.iter().filter_map(|task| task.finished_at))
        .max()
}

fn flow_markdown_blocks(text: &str) -> Vec<(&str, Option<(String, usize)>)> {
    let mut cursor = 0;
    let mut paragraph = 0;
    let mut fence = None;
    let mut blocks = Vec::new();
    for line in text.split_inclusive('\n') {
        let marker = line.trim_start_matches(' ').chars().next();
        let count = marker.map_or(0, |marker| {
            line.trim_start_matches(' ')
                .chars()
                .take_while(|ch| *ch == marker)
                .count()
        });
        if let Some((opening, symbol, length, code)) = fence {
            if marker == Some(symbol)
                && count >= length
                && line.trim().trim_matches(symbol).is_empty()
            {
                let body: &str = &text[code..cursor];
                let lines = body.lines().count();
                if lines > 20 {
                    let end = cursor + line.len();
                    let prefix = body.split_inclusive('\n').take(10).collect::<String>();
                    let preview = format!("{}{}{}", &text[opening..code], prefix, line);
                    blocks.push((&text[paragraph..opening], None));
                    blocks.push((&text[opening..end], Some((preview, lines - 10))));
                    paragraph = end;
                }
                fence = None;
            }
        } else if matches!(marker, Some('`' | '~'))
            && count >= 3
            && line.len() - line.trim_start_matches(' ').len() < 4
        {
            fence = Some((
                cursor,
                marker.expect("fence marker"),
                count,
                cursor + line.len(),
            ));
        }
        cursor += line.len();
    }
    blocks.push((&text[paragraph..], None));
    blocks
}
