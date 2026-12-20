use super::*;
use crate::bot::recovery::RetryCli;
use crate::workbench::bot_chat::TurnKey;
use anyhow::{Result, ensure};

#[derive(Clone)]
pub(super) enum RetryTarget {
    Coordinator,
    Worker(String),
    Turn(String),
    Task(String),
    Stopped(String, String),
}

impl Workbench {
    pub(super) fn retry_dialog(
        &mut self,
        room_id: &str,
        target: RetryTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(room) = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room_id && !r.archived)
        else {
            return;
        };
        let (title, action, hint, worker) = match &target {
            RetryTarget::Stopped(id, _) => (
                "中断后换 CLI 重试",
                "已核实停止，继续",
                "请先核实原进程已停止并检查已有产出。重试将保留任务依赖。",
                room.task(id).map(|t| t.bot_id.as_str()),
            ),
            RetryTarget::Task(id) => (
                "换 CLI 重试",
                "重试并恢复本轮",
                "保留任务编号和依赖。请先核对已完成的操作，本次将启动新会话。",
                room.task(id).map(|t| t.bot_id.as_str()),
            ),
            RetryTarget::Turn(_) => (
                "切换本轮主助手",
                "核对后继续",
                "核对已有结果后继续当前阶段。保留本轮已完成的任务。",
                None,
            ),
            RetryTarget::Coordinator => (
                "主助手备用 CLI",
                "保存",
                "仅用于当前会话。网络连续失败时最后一次改用备用 CLI，模型不可用时直接切换。",
                None,
            ),
            RetryTarget::Worker(id) => (
                "执行助手备用 CLI",
                "保存",
                "仅用于本会话的这位助手。网络连续失败时最后一次切换，模型不可用时直接切换。",
                Some(id.as_str()),
            ),
        };
        let saving = matches!(target, RetryTarget::Coordinator | RetryTarget::Worker(_));
        let bot = worker.and_then(|id| self.bot_store.members(room).find(|b| b.id == id));
        if worker.is_some() && bot.is_none() {
            self.show_bot_ui_error(anyhow::anyhow!("助手已不在本会话中"), cx);
            return;
        }
        let profile = bot
            .map(|b| b.profile_id.clone())
            .or_else(|| {
                self.bot_store
                    .project(&room.project_id)
                    .map(|p| p.profile_id.clone())
            })
            .unwrap_or_else(|| room.coordinator.profile_id());
        let current = match worker {
            Some(id) => room.retries.workers.get(id),
            None => room.retries.coordinator.as_ref(),
        }
        .filter(|r| r.profile == profile);
        let original = bot.map(|b| b.cli).or(room.coordinator.cli);
        let options: Vec<_> = BotCli::BUILTINS
            .into_iter()
            .filter(|cli| {
                bot.is_none_or(|b| !b.workspace_read_only || cli.supports_workspace_read_only())
            })
            .collect();
        let default = options
            .iter()
            .copied()
            .find(|cli| Some(*cli) != original && *cli == BotCli::Pi)
            .or_else(|| options.iter().copied().find(|cli| Some(*cli) != original))
            .unwrap_or(BotCli::Codex);
        let selected = Rc::new(Cell::new(
            current.map(|r| r.cli).or((!saving).then_some(default)),
        ));
        let model = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(current.map_or("", |r| r.model.as_str()).to_owned())
                .placeholder("留空使用 CLI 默认模型")
        });
        let path = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(current.map_or("", |r| r.executable.as_str()).to_owned())
                .placeholder("留空使用 PATH，或填写绝对路径")
        });
        let title_line = bot.map_or_else(
            || {
                self.bot_coordinator_location(
                    &room.coordinator,
                    self.bot_store.project(&room.project_id),
                )
            },
            |b| format!("{} · {}", b.name, self.bot_host_label(b)),
        );
        let mut seen = std::collections::HashSet::new();
        let templates: Vec<_> = self
            .bot_store
            .members(room)
            .filter(|b| {
                b.profile_id == profile
                    && options.contains(&b.cli)
                    && (!b.executable.is_empty() || !b.default_model.is_empty())
                    && seen.insert((b.cli.label(), b.default_model.clone(), b.executable.clone()))
            })
            .map(|b| {
                (
                    b.name.clone(),
                    b.cli,
                    b.default_model.clone(),
                    b.executable.clone(),
                )
            })
            .collect();
        let p = Palette::new(self.settings.light);
        let room_id = room_id.to_owned();
        let weak = cx.weak_entity();
        let error = Rc::new(RefCell::new(None::<String>));
        window.open_dialog(cx, move |dialog, window, _| {
            let choice = selected.get();
            let (pick, model_field, path_field, options, templates) = (
                selected.clone(),
                model.clone(),
                path.clone(),
                options.clone(),
                templates.clone(),
            );
            let picker = button("retry-cli", choice.map_or("不自动切换", BotCli::label), p)
                .w_full()
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    for cli in saving
                        .then_some(None)
                        .into_iter()
                        .chain(options.iter().copied().map(Some))
                    {
                        let (pick, m, f) = (pick.clone(), model_field.clone(), path_field.clone());
                        menu = menu.item(
                            PopupMenuItem::new(cli.map_or("不自动切换", BotCli::label))
                                .checked(cli == choice)
                                .on_click(move |_, window, cx| {
                                    if pick.replace(cli) != cli {
                                        m.update(cx, |m, cx| m.set_value("", window, cx));
                                        f.update(cx, |f, cx| f.set_value("", window, cx));
                                    }
                                    window.refresh();
                                }),
                        );
                    }
                    if !templates.is_empty() {
                        menu = menu
                            .separator()
                            .item(PopupMenuItem::label("复用同一环境的 CLI 路径和模型"))
                    }
                    for (name, cli, model, path) in &templates {
                        let (pick, m, f, cli, model, path) = (
                            pick.clone(),
                            model_field.clone(),
                            path_field.clone(),
                            *cli,
                            model.clone(),
                            path.clone(),
                        );
                        menu = menu.item(
                            PopupMenuItem::new(format!("{} · {name}", cli.label())).on_click(
                                move |_, window, cx| {
                                    pick.set(Some(cli));
                                    m.update(cx, |m, cx| m.set_value(model.clone(), window, cx));
                                    f.update(cx, |f, cx| f.set_value(path.clone(), window, cx));
                                    window.refresh();
                                },
                            ),
                        );
                    }
                    menu
                });
            let (m, f, view, err, room, target, profile) = (
                model.clone(),
                path.clone(),
                weak.clone(),
                error.clone(),
                room_id.clone(),
                target.clone(),
                profile.clone(),
            );
            bot_dialog(dialog, title, window, p)
                .child(
                    col()
                        .p(px(14.))
                        .gap(px(8.))
                        .child(heading(title_line.clone()))
                        .child(muted(hint, p))
                        .child(picker)
                        .when(choice.is_some(), |el| {
                            el.child(muted("模型", p))
                                .child(input(&model, "重试模型", p))
                                .child(muted("程序路径", p))
                                .child(input(&path, "重试 CLI 程序路径", p))
                        })
                        .children(
                            error
                                .borrow()
                                .as_ref()
                                .map(|e| muted(e.clone(), p).text_color(p.warn)),
                        ),
                )
                .child(dialog_buttons(p).child(cancel_button(p)).child(
                    primary("apply-retry", action, p).on_click(move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            let route = choice.map(|cli| RetryCli {
                                cli,
                                profile: profile.clone(),
                                model: m.read(cx).value().trim().to_owned(),
                                executable: f.read(cx).value().trim().to_owned(),
                            });
                            match view.apply_retry_route(&room, &target, route, window, cx) {
                                Ok(()) => window.close_dialog(cx),
                                Err(e) => {
                                    err.replace(Some(format!("{e:#}")));
                                    window.refresh();
                                }
                            }
                        });
                    }),
                ))
        });
    }

    fn apply_retry_route(
        &mut self,
        room: &str,
        target: &RetryTarget,
        route: Option<RetryCli>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        match target {
            RetryTarget::Stopped(id, run) => {
                self.retry_stopped_with_cli(room, id, run, route, window, cx)
            }
            RetryTarget::Task(id) => self.retry_task_with_cli(room, id, route, window, cx),
            RetryTarget::Turn(turn) => {
                self.resume_bot_schedule_with_cli(&TurnKey::new(room, turn), route, window, cx)
            }
            _ => self.change_bot_store(
                |store| {
                    let thread = store
                        .conversations
                        .iter()
                        .find(|r| r.id == room && !r.archived)
                        .context("会话已不可用")?;
                    if let Some(choice) = &route {
                        if let RetryTarget::Worker(id) = target {
                            let bot = store
                                .members(thread)
                                .find(|b| b.id == *id)
                                .context("助手已不在会话中")?;
                            choice.worker(bot)?;
                            ensure!(
                                choice.cli != bot.cli
                                    || choice.model != bot.default_model
                                    || choice.executable != bot.executable,
                                "请选择与当前配置不同的 CLI 或模型"
                            );
                        } else {
                            let profile = store
                                .project(&thread.project_id)
                                .map(|p| p.profile_id.clone())
                                .unwrap_or_else(|| thread.coordinator.profile_id());
                            choice.coordinator(&thread.coordinator, &profile)?;
                        }
                    }
                    let settings = &mut store
                        .conversations
                        .iter_mut()
                        .find(|r| r.id == room)
                        .unwrap()
                        .retries;
                    if let RetryTarget::Worker(id) = target {
                        if let Some(route) = route {
                            settings.workers.insert(id.clone(), route);
                        } else {
                            settings.workers.remove(id);
                        }
                    } else {
                        settings.coordinator = route;
                    }
                    Ok(())
                },
                cx,
            ),
        }
    }
}
