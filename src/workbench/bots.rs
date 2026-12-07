use anyhow::{Context as _, Result, ensure};
use tokio::sync::oneshot;

use super::*;
use crate::bot::{BotDefinition, BotOutputParser, BotRunStatus, BotStore, LOCAL_PROFILE};
use crate::ssh::{TaskExit, TaskOutput};

pub(super) struct ActiveRun {
    conversation: String,
    parser: BotOutputParser,
    cancel: Option<oneshot::Sender<()>>,
}

pub(super) enum RunEvent {
    Output(String, TaskOutput, SemaphorePermit<'static>),
    Finished(String, Result<TaskExit>),
}

impl Workbench {
    pub(super) fn set_bot_mode(&mut self, bot: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.bot_mode == bot {
            return;
        }
        self.release_active_vnc_input(cx);
        self.bot_mode = bot;
        self.drawer = None;
        self.notifications_open = false;
        window.blur(cx);
        if bot {
            self.refresh_wsl_distributions(false, window, cx);
            if self.bot_store_lock.is_none() {
                match BotStore::open() {
                    Ok((store, lock)) => {
                        self.bot_store = store;
                        self.bot_store_lock = Some(lock);
                        self.bot_problem = None;
                    }
                    Err(error) => {
                        self.bot_problem = Some(format!("无法读取 Bot 工作台：{error:#}"))
                    }
                }
            }
            self.focus_bot_composer(window, cx);
        } else if let Some(editor) = self.active_file_editor {
            self.activate_file_editor(editor, window, cx);
        } else if let Some(tab) = self.active_tab() {
            self.focus_tab(tab, window, cx);
        }
        self.set_monitored_tab(self.active);
        self.release_idle_bot_store();
        cx.notify();
    }

    pub(super) fn refresh_wsl_distributions(
        &mut self,
        report: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !cfg!(windows) || self.wsl_scanning {
            return;
        }
        self.wsl_scanning = true;
        let task = self.runtime.spawn(crate::bot::wsl::installed());
        cx.spawn_in(window, async move |view, cx| {
            let names = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.wsl_scanning = false;
                match names {
                    Ok(Ok(names)) => {
                        if names.is_empty() && report {
                            view.bot_problem = Some("没有检测到已安装的 WSL 发行版。".into());
                        }
                        view.wsl_names = names;
                    }
                    _ if report => {
                        view.bot_problem = Some(
                            "无法列出 WSL 发行版。请确认 wsl --list --quiet 可以正常运行。".into(),
                        )
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn release_idle_bot_store(&mut self) {
        if self.bot_mode
            || self.bot_store_lock.is_none()
            || !self.main_turns.is_empty()
            || !self.bot_runs.is_empty()
            || self.generating_bot_profile()
        {
            return;
        }
        if self.bot_unsaved {
            if let Err(error) = self.bot_store.save() {
                self.bot_problem = Some(format!("无法保存 Bot 工作台：{error:#}"));
                return;
            }
            self.bot_unsaved = false;
        }
        self.bot_checkpoint.take();
        self.bot_store = BotStore::default();
        self.bot_summaries.clear();
        self.bot_discovery.release_catalogs();
        self.bot_store_lock.take();
    }

    pub(super) fn bot_profile(&self, id: &str) -> Option<&ConnectionProfile> {
        self.settings
            .profiles
            .iter()
            .filter(|p| p.protocol == Protocol::Ssh)
            .chain(self.active_tab().and_then(Tab::ssh_profile))
            .chain(self.tabs.iter().filter_map(Tab::ssh_profile))
            .chain(&self.recent_ssh)
            .chain(&self.bot_store.quick_hosts)
            .find(|p| p.id == id)
    }

    pub(super) fn bot_hosts(&self) -> Vec<ConnectionProfile> {
        let saved: HashMap<_, _> = self
            .settings
            .profiles
            .iter()
            .filter(|profile| profile.protocol == Protocol::Ssh)
            .map(|profile| (profile.id.as_str(), profile))
            .collect();
        let mut ids = HashSet::new();
        self.active_tab()
            .and_then(Tab::ssh_profile)
            .into_iter()
            .chain(
                self.tabs
                    .iter()
                    .filter(|t| t.phase == Phase::Connected)
                    .filter_map(Tab::ssh_profile),
            )
            .chain(&self.recent_ssh)
            .chain(
                self.settings
                    .profiles
                    .iter()
                    .filter(|p| p.protocol == Protocol::Ssh),
            )
            .chain(&self.bot_store.quick_hosts)
            .filter(|p| ids.insert(&p.id))
            .map(|p| saved.get(p.id.as_str()).copied().unwrap_or(p).clone())
            .collect()
    }

    pub(super) fn bot_tab(&self, profile_id: &str) -> Option<&Tab> {
        let mut profile = std::borrow::Cow::Borrowed(self.bot_profile(profile_id)?);
        if profile.jumps.iter().any(|hop| hop.reference.is_some()) {
            self.settings.resolve_jump_references(profile.to_mut());
        }
        self.tabs
            .iter()
            .filter(|tab| {
                tab.ssh_profile()
                    .is_some_and(|p| matches_bot_route(p, &profile))
            })
            .max_by_key(|tab| {
                (
                    tab.phase == Phase::Connected,
                    tab.phase == Phase::Connecting,
                    Some(tab.id) == self.active,
                )
            })
    }

    pub(super) fn bot_online(&self, profile_id: &str) -> bool {
        if let Some(distro) = crate::bot::wsl::distribution(profile_id) {
            return self.wsl_names.iter().any(|name| name == distro);
        }
        profile_id == LOCAL_PROFILE
            || self
                .bot_tab(profile_id)
                .is_some_and(|tab| tab.phase == Phase::Connected && tab.connection.is_some())
    }

    pub(super) fn bot_connecting(&self, profile_id: &str) -> bool {
        self.bot_tab(profile_id)
            .is_some_and(|tab| tab.phase == Phase::Connecting)
    }

    pub(super) fn bot_directory(&self, profile_id: &str, cx: &App) -> String {
        if crate::bot::wsl::distribution(profile_id).is_some() {
            return "~".into();
        }
        if profile_id == LOCAL_PROFILE {
            return dirs::home_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
        }
        self.bot_tab(profile_id)
            .and_then(|tab| {
                tab.files.bot_directory().or_else(|| {
                    tab.terminal().and_then(|term| {
                        let terminal = term.read(cx);
                        terminal.cwd().filter(|cwd| {
                            terminal.allows_directory_follow() && cwd.starts_with('/')
                        })
                    })
                })
            })
            .unwrap_or("~")
            .to_owned()
    }

    pub(super) fn connect_bot_host(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::bot::on_device(id) {
            return;
        }
        if let Some(tab) = self.bot_tab(id) {
            let tab_id = tab.id;
            if tab.can_reconnect() {
                self.bot_problem = None;
                self.request_reconnect(tab_id, window, cx);
            }
        } else if let Some(profile) = self.bot_profile(id).cloned() {
            self.bot_problem = None;
            self.connect_new(profile, None, window, cx);
        } else {
            self.bot_problem = Some("找不到此 SSH 会话，请编辑 Bot 并重新选择机器。".into());
        }
        cx.notify();
    }

    // Persist the assignment before contacting the CLI. A failed save leaves the
    // composer retryable and cannot start the same remote task in the background.
    pub(super) fn change_bot_store<T>(
        &mut self,
        change: impl FnOnce(&mut BotStore) -> Result<T>,
        cx: &mut Context<Self>,
    ) -> Result<T> {
        ensure!(
            self.bot_store_lock.is_some(),
            "{}",
            self.bot_problem
                .as_deref()
                .unwrap_or("请重新打开 Bot 模式。")
        );
        let mut next = self.bot_store.clone();
        let result = change(&mut next)?;
        next.save()?;
        self.bot_store = next;
        self.bot_unsaved = false;
        self.bot_problem = None;
        cx.notify();
        Ok(result)
    }

    pub(super) fn new_bot_conversation(&mut self, cx: &mut Context<Self>) -> Result<String> {
        self.change_bot_store(|store| store.create_conversation("新会话"), cx)
    }

    pub(super) fn delete_bot_conversation(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(
            !self.main_turns.contains_key(id),
            "请先停止此会话中的主助手。"
        );
        self.change_bot_store(
            |store| {
                let index = store
                    .conversations
                    .iter()
                    .position(|room| room.id == id)
                    .context("会话已不存在。")?;
                ensure!(
                    !store.conversations[index]
                        .turns
                        .iter()
                        .any(|turn| turn.status.is_running())
                        && !store.conversations[index]
                            .runs
                            .iter()
                            .any(|run| run.status.is_running()),
                    "请先结束此会话中的任务。"
                );
                store.conversations.remove(index);
                Ok(())
            },
            cx,
        )
    }

    pub(super) fn save_bot_definition(
        &mut self,
        definition: BotDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String> {
        let quick = if crate::bot::on_device(&definition.profile_id) {
            None
        } else {
            let profile = self
                .bot_profile(&definition.profile_id)
                .context("请选择一台 SSH 机器。")?;
            (!self
                .settings
                .profiles
                .iter()
                .any(|saved| saved.id == profile.id))
            .then(|| profile.clone())
        };
        let summarize = definition.description.trim().is_empty();
        let id = self.change_bot_store(
            move |store| {
                let id = store.save_definition(definition)?;
                if let Some(profile) = quick {
                    store.quick_hosts.retain(|p| p.id != profile.id);
                    store.quick_hosts.push(profile);
                }
                prune_quick_hosts(store);
                Ok(id)
            },
            cx,
        )?;
        self.bot_summaries.remove(&id);
        if summarize {
            // The creation dialog closes after this method returns. Let any SSH
            // password prompt open on the next pass, above the workspace.
            let assistant = id.clone();
            let view = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.retry_bot_summary(&assistant, window, cx)
                });
            });
        }
        Ok(id)
    }

    pub(super) fn delete_bot_definition(&mut self, id: &str, cx: &mut Context<Self>) -> Result<()> {
        self.change_bot_store(
            |store| {
                store.delete_definition(id)?;
                prune_quick_hosts(store);
                Ok(())
            },
            cx,
        )?;
        self.bot_summaries.remove(id);
        Ok(())
    }

    pub(super) fn start_addressed_task(
        &mut self,
        thread: &str,
        task_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<String> {
        let task = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == thread)
            .and_then(|r| r.task(task_id))
            .context("任务已不存在。")?;
        let bot = &task.bot_id;
        let definition = self
            .bot_store
            .bots
            .iter()
            .find(|item| &item.id == bot)
            .context("请选择接收任务的 Bot。")?;
        let directory = definition.working_dir.clone();
        let distribution = crate::bot::wsl::distribution(&definition.profile_id).map(str::to_owned);
        let (profile, connection) = if crate::bot::on_device(&definition.profile_id) {
            (None, None)
        } else {
            let tab = self
                .bot_tab(&definition.profile_id)
                .context("请先连接助手的 SSH 机器。")?;
            (
                tab.ssh_profile().cloned(),
                Some(tab.connection.clone().context("SSH 已断开。")?),
            )
        };
        let invocation = self.change_bot_store(
            |store| store.begin_task(thread, task_id, profile.as_ref()),
            cx,
        )?;
        let id = invocation.run_id;
        let (cancel, cancelled) = oneshot::channel();
        self.bot_runs.insert(
            id.clone(),
            ActiveRun {
                conversation: thread.to_owned(),
                parser: BotOutputParser::new(invocation.cli),
                cancel: Some(cancel),
            },
        );
        let events = self.events.clone();
        let run_id = id.clone();
        self.runtime.spawn(async move {
            let output = |bytes| relay_bot_output(&id, &events, bytes);
            let result = match (connection, invocation.native) {
                (Some(connection), None) => {
                    connection
                        .run_agent_task(&invocation.command, &invocation.input, cancelled, output)
                        .await
                }
                (None, Some(native)) if distribution.is_some() => {
                    crate::bot::wsl::run(
                        distribution.as_deref().unwrap(),
                        &native.remote_command(&directory),
                        &native.input,
                        cancelled,
                        output,
                    )
                    .await
                }
                (None, Some(native)) => {
                    crate::bot::worker::run_local(
                        invocation.cli,
                        &directory,
                        native,
                        cancelled,
                        output,
                    )
                    .await
                }
                _ => Err(anyhow::anyhow!("助手的执行位置与任务不一致。")),
            };
            let _ = events
                .send(Event::Bot(RunEvent::Finished(id, result)))
                .await;
        });
        cx.notify();
        Ok(run_id)
    }

    pub(super) fn cancel_bot_task(&mut self, run_id: &str, cx: &mut Context<Self>) {
        if let Some(run) = self.bot_runs.get_mut(run_id)
            && let Some(cancel) = run.cancel.take()
        {
            let _ = cancel.send(());
            cx.notify();
        }
    }

    pub(super) fn apply_bot_event(
        &mut self,
        event: RunEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RunEvent::Output(id, output, _budget) => {
                let Some(task) = self.bot_runs.get_mut(&id) else {
                    return;
                };
                let Some(run) = self.bot_store.run_mut(&task.conversation, &id) else {
                    return;
                };
                match output {
                    TaskOutput::Stdout(bytes) => task.parser.stdout(run, &bytes),
                    TaskOutput::Stderr(bytes) => task.parser.stderr(run, &bytes),
                }
                let actions = task.parser.take_actions();
                if !actions.is_empty() {
                    let room = task.conversation.clone();
                    self.apply_worker_controls(&room, &id, actions, cx);
                }
                if self.bot_checkpoint.is_none() {
                    self.bot_checkpoint = Some(cx.spawn(async |view, cx| {
                        cx.background_executor().timer(Duration::from_secs(5)).await;
                        let _ = view.update(cx, |view, cx| {
                            view.bot_checkpoint.take();
                            if let Err(error) = view.bot_store.save() {
                                view.bot_unsaved = true;
                                view.bot_problem = Some(format!("无法保存进行中的任务：{error:#}"));
                                cx.notify();
                            }
                        });
                    }));
                }
            }
            RunEvent::Finished(id, result) => {
                let Some(mut task) = self.bot_runs.remove(&id) else {
                    return;
                };
                let Some(run) = self.bot_store.run_mut(&task.conversation, &id) else {
                    return;
                };
                task.parser.finish(run);
                self.apply_worker_controls(&task.conversation, &id, task.parser.take_actions(), cx);
                let (status, detail) = match result {
                    Ok(TaskExit::Exited(0)) => match task.parser.failure() {
                        Some(reason) => (BotRunStatus::Failed, Some(reason.to_owned())),
                        None => (BotRunStatus::Succeeded, None),
                    },
                    Ok(TaskExit::Exited(code)) => {
                        (BotRunStatus::Failed, Some(format!("CLI 退出码 {code}")))
                    }
                    Ok(TaskExit::Signaled(signal)) => {
                        (BotRunStatus::Failed, Some(format!("助手进程收到 {signal}")))
                    }
                    Ok(TaskExit::Cancelled) => (BotRunStatus::Cancelled, None),
                    Ok(TaskExit::CancellationUnconfirmed) => (
                        BotRunStatus::Interrupted,
                        Some("已关闭任务通道，无法确认远端进程已停止。".into()),
                    ),
                    Ok(TaskExit::ChannelClosed) => (
                        BotRunStatus::Interrupted,
                        Some("SSH 通道已关闭，远端进程的退出状态未知。".into()),
                    ),
                    Err(error) => (BotRunStatus::Failed, Some(format!("{error:#}"))),
                };
                self.bot_store
                    .finish_run(&task.conversation, &id, status, detail);
                self.bot_checkpoint.take();
                if let Err(error) = self.bot_store.save() {
                    self.bot_unsaved = true;
                    self.bot_problem = Some(format!("无法保存任务结果：{error:#}"));
                }
                self.worker_finished(&task.conversation, &id, window, cx);
            }
        }
        if self.bot_mode {
            cx.notify();
        }
    }
}

async fn relay_bot_output(id: &str, events: &async_channel::Sender<Event>, output: TaskOutput) {
    let (bytes, stderr) = match output {
        TaskOutput::Stdout(bytes) => (bytes, false),
        TaskOutput::Stderr(bytes) => (bytes, true),
    };
    // Share the terminal pump's byte budget across all SSH and local workers.
    if bytes.is_empty() {
        return;
    }
    async fn send(
        id: &str,
        events: &async_channel::Sender<Event>,
        bytes: Vec<u8>,
        stderr: bool,
    ) -> bool {
        let Ok(permit) = SHELL_OUTPUT_BUDGET.acquire_many(bytes.len() as u32).await else {
            return false;
        };
        let output = if stderr {
            TaskOutput::Stderr(bytes)
        } else {
            TaskOutput::Stdout(bytes)
        };
        events
            .send(Event::Bot(RunEvent::Output(id.to_owned(), output, permit)))
            .await
            .is_ok()
    }
    if bytes.len() <= SHELL_OUTPUT_BUDGET_BYTES {
        send(id, events, bytes, stderr).await;
    } else {
        for chunk in bytes.chunks(SHELL_OUTPUT_BUDGET_BYTES) {
            if !send(id, events, chunk.to_vec(), stderr).await {
                break;
            }
        }
    }
}

fn matches_bot_route(connected: &ConnectionProfile, selected: &ConnectionProfile) -> bool {
    crate::credentials::same_target(connected, selected)
        && connected.jumps == selected.jumps
        && connected.ssh == selected.ssh
        && connected.auth == selected.auth
        && connected.identity_files == selected.identity_files
}

fn prune_quick_hosts(store: &mut BotStore) {
    store
        .quick_hosts
        .retain(|host| store.bots.iter().any(|bot| bot.profile_id == host.id));
}

#[cfg(test)]
mod tests {
    use super::{ConnectionProfile, matches_bot_route};

    #[test]
    fn rejects_same_private_address_reached_through_a_different_route() {
        let tab: ConnectionProfile = serde_json::from_value(serde_json::json!({
            "id": "worker", "name": "worker", "user": "dev", "host": "10.0.0.4", "port": 22,
            "jumps": [{"host": "gateway-a", "user": "dev", "port": 22}]
        }))
        .unwrap();
        let mut selected = tab.clone();
        selected.name = "New display name".into();
        assert!(matches_bot_route(&tab, &selected));
        selected.jumps[0].host = "gateway-b".into();
        assert!(!matches_bot_route(&tab, &selected));
    }
}
