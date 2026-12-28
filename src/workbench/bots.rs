use anyhow::{Context as _, Result, ensure};
use tokio::sync::oneshot;

use super::{bot_chat::TurnKey, *};
use crate::bot::{BotDefinition, BotOutputParser, BotRunStatus, BotStore, LOCAL_PROFILE};
use crate::ssh::{TaskExit, TaskOutput};

#[derive(Clone)]
pub(super) struct BotResume {
    room: String,
    task: String,
    run: String,
    session: String,
    model: Option<String>,
}

pub(super) struct ActiveRun {
    key: TurnKey,
    parser: BotOutputParser,
    connection: Option<Arc<Connection>>,
    cancel: Option<oneshot::Sender<()>>,
}

pub(super) enum RunEvent {
    Output(String, TaskOutput, SemaphorePermit<'static>),
    Finished(String, Result<TaskExit>),
    Evidence(
        String,
        Result<(crate::bot::launch::FileDigests, Vec<String>)>,
    ),
}

impl Workbench {
    pub(super) fn set_bot_mode(&mut self, bot: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.bot_mode == bot {
            return;
        }
        self.release_active_vnc_input(cx);
        self.close_bot_file_preview(cx);
        self.pending_local_link = None;
        self.bot_link_generation = self.bot_link_generation.wrapping_add(1);
        self.bot_mode = bot;
        self.drawer = None;
        self.notifications_open = false;
        window.blur(cx);
        if bot {
            self.refresh_wsl_distributions(false, window, cx);
            if self.bot_store_lock.is_none() {
                match BotStore::open() {
                    Ok((mut store, lock)) => {
                        // A broken starter directory must not lock users out of their other bots.
                        self.bot_problem = store
                            .ensure_capterm_bot()
                            .err()
                            .map(|error| format!("无法添加内置 CapTerm 助手：{error:#}"));
                        let repaired = store.repair_orphaned_profiles(&self.settings.profiles);
                        if !repaired.is_empty()
                            && let Err(error) = store.save()
                        {
                            self.bot_problem =
                                Some(format!("无法保存 SSH 执行环境修复：{error:#}"));
                        }
                        self.bot_store = store;
                        self.bot_store_lock = Some(lock);
                        if !repaired.is_empty() && self.bot_problem.is_none() {
                            self.announce(
                                format!("已恢复 {} 个助手的 SSH 执行环境。", repaired.len()),
                                cx,
                            );
                        }
                        self.start_bot_refresh(window, cx);
                    }
                    Err(error) => {
                        self.bot_problem = Some(format!("无法读取 Bot 工作台：{error:#}"))
                    }
                }
            }
            self.sync_bot_notices(window, cx);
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

    fn can_refresh_bot_store(&self) -> bool {
        self.bot_store_lock.is_some()
            && !self.bot_unsaved
            && self.bot_saving.is_none()
            && self.bot_checkpoint.is_none()
            && self.main_turns.is_empty()
            && self.bot_runs.is_empty()
            && self.bot_handoffs.is_empty()
            && !self.generating_bot_profile()
    }

    fn start_bot_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let runtime = self.runtime.handle().clone();
        self.bot_refresh = Some(cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let Ok(snapshot) = view.update(cx, |view, _| {
                    view.can_refresh_bot_store().then(|| view.bot_store.clone())
                }) else {
                    break;
                };
                let Some(snapshot) = snapshot else { continue };
                let result = runtime
                    .spawn_blocking(move || snapshot.refresh_snapshot())
                    .await
                    .context("后台读取任务已中断")
                    .and_then(|r| r);
                let result = match result {
                    Ok(None) => continue,
                    Ok(Some(refresh)) => Ok(refresh),
                    Err(error) => Err(error),
                };
                if view
                    .update_in(cx, |view, window, cx| {
                        if !view.can_refresh_bot_store() {
                            return;
                        }
                        match result {
                            Ok(refresh) => {
                                if view.bot_store.accept_refresh(refresh) {
                                    view.sync_bot_notices(window, cx);
                                    cx.notify();
                                }
                            }
                            Err(error) => {
                                view.bot_problem = Some(format!("无法刷新 Bot 工作台：{error:#}"));
                                cx.notify();
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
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
            || self.bot_saving.is_some()
            || !self.main_turns.is_empty()
            || !self.bot_runs.is_empty()
            || !self.bot_handoffs.is_empty()
            || self.generating_bot_profile()
        {
            return;
        }
        if self.bot_unsaved || self.bot_checkpoint.is_some() {
            if let Err(error) = self.bot_store.save() {
                self.bot_problem = Some(format!("无法保存 Bot 工作台：{error:#}"));
                return;
            }
            self.bot_unsaved = false;
        }
        self.bot_checkpoint.take();
        self.bot_refresh.take();
        self.cache_bot_counts();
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

    pub(super) fn replace_bot_profile(
        &mut self,
        old: &str,
        replacement: &ConnectionProfile,
        cx: &mut Context<Self>,
    ) -> Result<bool> {
        let replacement = replacement.clone();
        if self.bot_store_lock.is_some() {
            return self.change_bot_store(|store| Ok(store.replace_profile(old, &replacement)), cx);
        }

        let (mut store, lock) = BotStore::open()?;
        let changed = store.transaction(|store| Ok(store.replace_profile(old, &replacement)))?;
        drop(lock);
        Ok(changed)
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
        let result = next.transaction(change)?;
        self.bot_store = next;
        self.bot_unsaved = false;
        self.bot_checkpoint.take();
        self.bot_save_again = false;
        self.bot_problem = None;
        cx.notify();
        Ok(result)
    }

    pub(super) fn new_bot_conversation(&mut self, cx: &mut Context<Self>) -> Result<String> {
        let project = self.bot_store.active_project_id.clone();
        self.change_bot_store(
            |store| store.create_conversation_in_project(&project, "新会话"),
            cx,
        )
    }

    pub(super) fn delete_bot_conversation(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(!self.has_live_bot_round(id), "请先停止此会话中的主助手。");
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
        original: Option<&BotDefinition>,
        definition: BotDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String> {
        let old_avatar = original.and_then(|bot| bot.avatar.clone());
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
        let summarize = original.is_none() && definition.description.trim().is_empty();
        let saved = self
            .bot_store
            .persist_definition(original, definition, quick);
        // This save did not flush pending task output or resolve a task error.
        cx.notify();
        let id = saved?;
        if let Some(image) = old_avatar {
            self.release_unused_avatar(image, cx);
        }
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
        let old_avatar = self
            .bot_store
            .bots
            .iter()
            .find(|bot| bot.id == id)
            .and_then(|bot| bot.avatar.clone());
        self.change_bot_store(|store| store.delete_definition(id), cx)?;
        if let Some(image) = old_avatar {
            self.release_unused_avatar(image, cx);
        }
        self.bot_summaries.remove(id);
        Ok(())
    }

    pub(super) fn release_unused_avatar(&self, image: Arc<Image>, cx: &mut App) {
        let assistant_uses_image = self.bot_store.coordinator_avatar.as_ref() == Some(&image)
            || self
                .bot_store
                .bots
                .iter()
                .any(|bot| bot.avatar.as_ref() == Some(&image));
        let task_uses_image = self.bot_store.conversations.iter().flat_map(|room| &room.tasks).any(|task| {
            matches!(&task.avatar, Some(crate::bot::board::TaskAvatar::Image(used)) if used == &image)
        });
        if !assistant_uses_image && !task_uses_image {
            image.remove_asset(cx);
        }
    }

    pub(super) fn start_addressed_task(
        &mut self,
        thread: &str,
        task_id: &str,
        binding: &str,
        checked: &crate::bot::launch::CheckedLaunch,
        cx: &mut Context<Self>,
    ) -> Result<String> {
        let room = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == thread)
            .context("会话已不存在。")?;
        let task = room.task(task_id).context("任务已不存在。")?;
        let mut attachment_source = room
            .turns
            .iter()
            .find(|turn| turn.id == task.turn_id)
            .map_or_else(String::new, |turn| turn.effective_request());
        if task.pending_coordinator_retry().is_some() {
            // Only user messages on the original task can authorize an image.
            for answer in task
                .answered_questions
                .iter()
                .filter_map(|q| q.answer.as_deref())
            {
                attachment_source.push('\n');
                attachment_source.push_str(answer);
            }
        } else if let Some(continuation) = &task.continuation {
            attachment_source.push('\n');
            attachment_source.push_str(continuation);
        }
        let key = TurnKey::new(thread, &task.turn_id);
        let bot = task.bot_id.clone();
        let definition = self
            .bot_store
            .bots
            .iter()
            .find(|item| item.id == bot)
            .context("请选择接收任务的 Bot。")?;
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
            |store| {
                let queued = store
                    .conversations
                    .iter()
                    .find(|room| room.id == thread)
                    .and_then(|room| room.task(task_id))
                    .context("任务已不存在。")?;
                let current = store
                    .bots
                    .iter()
                    .find(|item| item.id == bot && item.id == queued.bot_id)
                    .context("任务指定的助手已变化。")?;
                ensure!(
                    crate::bot::launch::queue_stamp(
                        store,
                        thread,
                        current,
                        current.queue_binding(profile.as_ref())?
                    )? == binding,
                    "等待执行期间助手的执行配置已更改，请重试任务。"
                );
                store.begin_bound_task(thread, task_id, profile.as_ref(), checked)
            },
            cx,
        )?;
        let directory = invocation.cli_dir;
        let id = invocation.run_id;
        let (cancel, cancelled) = oneshot::channel();
        self.bot_runs.insert(
            id.clone(),
            ActiveRun {
                key,
                parser: BotOutputParser::new(invocation.cli),
                connection: connection.clone(),
                cancel: Some(cancel),
            },
        );
        self.bot_workspace_revisions
            .changed(&checked.workspace.plan.profile_id);
        let events = self.events.clone();
        let run_id = id.clone();
        let disable_python_bytecode = checked.workspace.has_automatic_runtime_reads();
        self.runtime.spawn(async move {
            let output = |bytes| relay_bot_output(&id, &events, bytes);
            let result = async {
                let mut native = invocation.native;
                native.disable_python_bytecode = disable_python_bytecode;
                let input = std::str::from_utf8(&native.input)?;
                let (input, images) = crate::bot::attachments::PreparedImages::prepare(
                    input,
                    &attachment_source,
                    distribution.as_deref(),
                    connection.as_deref(),
                )
                .await?;
                if let std::borrow::Cow::Owned(input) = input {
                    native.input = input.into_bytes();
                }
                native.args.extend(images.args(invocation.cli));
                let result = if let Some(connection) = &connection {
                    connection
                        .run_agent_task(
                            &native.remote_command(&directory),
                            &native.input,
                            cancelled,
                            output,
                        )
                        .await
                } else if let Some(distribution) = &distribution {
                    crate::bot::wsl::run(
                        distribution,
                        &native.remote_command(&directory),
                        &native.input,
                        cancelled,
                        output,
                    )
                    .await
                } else {
                    crate::bot::worker::run_local(
                        invocation.cli,
                        &directory,
                        native,
                        cancelled,
                        output,
                    )
                    .await
                };
                images.cleanup(connection.as_deref()).await;
                result
            }
            .await;
            let _ = events
                .send(Event::Bot(RunEvent::Finished(id, result)))
                .await;
        });
        cx.notify();
        Ok(run_id)
    }

    pub(super) fn open_bot_task_directory(
        &mut self,
        room: &str,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.open_bot_task_terminal(room, task_id, false, window, cx)
    }

    pub(super) fn bot_takeover_label(&self, task: &crate::bot::board::BoardTask) -> &'static str {
        if self.bot_handoffs.contains_key(&task.id) {
            return "打开接管终端";
        }
        match task.run_id.as_deref() {
            Some(id) if self.bot_takeovers.contains_key(id) => "取消等待接管",
            Some(id) if self.bot_runs.contains_key(id) => "结束后在终端接管",
            _ => "在终端中接管",
        }
    }

    pub(super) fn takeover_bot_task(
        &mut self,
        room: &str,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if let Some(&tab) = self.bot_handoffs.get(task_id) {
            self.set_bot_mode(false, window, cx);
            self.select_tab(tab, window, cx);
            return Ok(());
        }
        if let Some(run) = self.bot_takeovers.iter().find_map(|(id, resume)| {
            (resume.room == room && resume.task == task_id).then(|| id.clone())
        }) {
            self.bot_takeovers.remove(&run);
            self.announce("已取消等待接管。", cx);
            return Ok(());
        }
        let resume = self.validate_bot_takeover(room, task_id)?;
        if self.bot_runs.contains_key(&resume.run) {
            self.bot_takeovers.insert(resume.run.clone(), resume);
            self.announce("当前任务继续运行。退出后将在终端中恢复原生会话。", cx);
            Ok(())
        } else {
            self.open_bot_task_terminal(room, task_id, true, window, cx)
        }
    }

    fn open_scheduled_bot_takeover(
        &mut self,
        run_id: &str,
        status: BotRunStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(resume) = self.bot_takeovers.remove(run_id) else {
            return;
        };
        let result = (|| {
            ensure!(
                status != BotRunStatus::Interrupted,
                "无法确认原执行已退出。"
            );
            let current = self.validate_bot_takeover(&resume.room, &resume.task)?;
            ensure!(
                current.run == resume.run && current.session == resume.session,
                "原生会话已变化。"
            );
            self.open_bot_task_terminal(&resume.room, &resume.task, true, window, cx)
        })();
        if let Err(error) = result {
            self.bot_problem = Some(format!("无法在终端中恢复：{error:#}"));
            cx.notify();
        }
    }

    fn validate_bot_takeover(&self, room: &str, task_id: &str) -> Result<BotResume> {
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .context("会话已不存在。")?;
        let task = thread.task(task_id).context("任务已不存在。")?;
        let run = thread
            .runs
            .iter()
            .find(|r| Some(r.id.as_str()) == task.run_id.as_deref())
            .context("任务运行记录已不存在。")?;
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == task.bot_id)
            .context("助手已不存在。")?;
        bot.check_project(&thread.project_id)?;
        let routed = run
            .retry_cli
            .as_ref()
            .map(|route| route.worker(bot))
            .transpose()?;
        let bot = routed.as_ref().unwrap_or(bot);
        let profile = if crate::bot::on_device(&bot.profile_id) {
            None
        } else {
            let mut profile = self
                .bot_profile(&bot.profile_id)
                .context("SSH 配置已不存在。")?
                .clone();
            self.settings.resolve_jump_references(&mut profile);
            Some(profile)
        };
        ensure!(
            run.matches_binding(bot, profile.as_ref())? && run.model == task.model,
            "助手的执行位置、CLI、目录、模型或权限已变化，无法安全恢复原会话。"
        );
        if let Some(workspace) = &run.workspace {
            ensure!(
                !workspace.cli_dir.is_empty() || run.working_dir == bot.working_dir,
                "旧会话的启动目录与助手目录不一致，请在工作台重新启动任务。"
            );
            ensure!(
                workspace.plan == crate::bot::workspace::plan(&self.bot_store, room, task_id)?,
                "项目或目录映射已改变，无法安全恢复原会话。"
            );
        }
        let session = run
            .native_session_id()
            .context("该任务没有可恢复的原生 CLI 会话。")?;
        bot.cli.interactive_resume_args_with_workspace_permissions(
            session,
            run.model.as_deref(),
            bot.bypass_permissions,
            bot.workspace_read_only,
        )?;
        ensure!(
            run.status != BotRunStatus::Interrupted,
            "无法确认原执行已退出。"
        );
        Ok(BotResume {
            room: room.to_owned(),
            task: task_id.to_owned(),
            run: run.id.clone(),
            session: session.to_owned(),
            model: run.model.clone(),
        })
    }

    fn open_bot_task_terminal(
        &mut self,
        room: &str,
        task_id: &str,
        resume: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let resume = resume
            .then(|| self.validate_bot_takeover(room, task_id))
            .transpose()?;
        let thread = self
            .bot_store
            .conversations
            .iter()
            .find(|r| r.id == room)
            .context("会话已不存在。")?;
        let task = thread.task(task_id).context("任务已不存在。")?;
        let mut bot = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == task.bot_id)
            .context("助手已不存在。")?
            .clone();
        bot.check_project(&thread.project_id)?;
        if let Some(run) = thread
            .runs
            .iter()
            .find(|run| Some(&run.id) == task.run_id.as_ref())
        {
            ensure!(
                self.bot_run_link_origin(run).is_some(),
                "执行环境或助手配置已变化，无法定位到原执行目录。"
            );
            if let Some(route) = &run.retry_cli {
                bot = route.worker(&bot)?;
            }
            bot.working_dir = if resume.is_some() {
                run.working_dir.clone()
            } else {
                run.task_directory().to_owned()
            };
        } else {
            bot.working_dir = self.bot_task_directory(&bot, Some(thread))?;
        }
        self.open_bot_terminal(bot, resume, None, window, cx)
    }

    pub(in crate::workbench) fn open_bot_directory_in_room(
        &mut self,
        bot_id: &str,
        room_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let mut bot = self
            .bot_store
            .bots
            .iter()
            .find(|bot| bot.id == bot_id)
            .context("助手已不存在。")?
            .clone();
        let room = room_id
            .map(|id| {
                self.bot_store
                    .conversations
                    .iter()
                    .find(|r| r.id == id)
                    .context("会话已不存在。")
            })
            .transpose()?;
        bot.check_project(room.map_or(&self.bot_store.active_project_id, |room| &room.project_id))?;
        bot.working_dir = self.bot_task_directory(&bot, room)?;
        self.open_bot_terminal(bot, None, None, window, cx)
    }

    pub(in crate::workbench) fn resume_bot_terminal_with_password(
        &mut self,
        bot_id: &str,
        resume: Option<BotResume>,
        binding: &str,
        working_dir: &str,
        expected_profile: &ConnectionProfile,
        password: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let mut bot = self
            .bot_store
            .bots
            .iter()
            .find(|bot| bot.id == bot_id)
            .context("助手已不存在。")?
            .clone();
        ensure!(
            self.assistant_binding(&bot)? == binding,
            "输入密码期间助手配置已变化。"
        );
        let profile = self
            .bot_profile(&bot.profile_id)
            .context("SSH 配置已不存在。")?;
        ensure!(
            matches_bot_route(profile, expected_profile),
            "输入密码期间 SSH 连接配置已变化。"
        );
        bot.working_dir = working_dir.to_owned();
        self.open_bot_terminal(bot, resume, Some(password), window, cx)
    }

    fn open_bot_terminal(
        &mut self,
        bot: BotDefinition,
        resume: Option<BotResume>,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if let Some(origin) = &resume {
            let validated = self.validate_bot_takeover(&origin.room, &origin.task)?;
            let current = self
                .bot_store
                .conversations
                .iter()
                .find(|r| r.id == origin.room)
                .and_then(|r| r.task(&origin.task))
                .context("任务已不存在。")?;
            ensure!(
                validated.run == origin.run
                    && validated.session == origin.session
                    && validated.model == origin.model
                    && !current.status.is_active(),
                "该任务已经重新开始，请使用当前任务的会话。"
            );
            ensure!(
                !self.bot_handoffs.contains_key(&origin.task),
                "正在为该任务打开接管终端。"
            );
        }
        let session = resume.as_ref().map(|r| &r.session);
        let model = resume.as_ref().and_then(|r| r.model.as_ref());
        let permission_env = bot.cli.bypass_env().filter(|_| bot.bypass_permissions);
        let executable = if bot.executable.trim().is_empty() {
            bot.cli.executable()
        } else {
            bot.executable.trim()
        };
        let sq = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let pq = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let unix_path = |path: &str| {
            if path == "~" {
                "\"$HOME\"".to_owned()
            } else if let Some(suffix) = path.strip_prefix("~/") {
                format!("\"$HOME\"/{}", sq(suffix))
            } else {
                sq(path)
            }
        };
        let args = session
            .map(|id| {
                bot.cli.interactive_resume_args_with_workspace_permissions(
                    id,
                    model.map(String::as_str),
                    bot.bypass_permissions,
                    bot.workspace_read_only,
                )
            })
            .transpose()?
            .unwrap_or_default();
        let remote_resume = session.map(|_| {
            unix_resume_command(
                &unix_path(&bot.working_dir),
                &unix_path(executable),
                args.iter().map(|arg| sq(arg)).collect(),
                permission_env,
            )
        });
        let (id, command) = if let Some(distro) = crate::bot::wsl::distribution(&bot.profile_id) {
            ensure!(cfg!(windows), "此平台不支持 WSL。");
            let command = remote_resume.unwrap_or_else(|| {
                format!(
                    "cd -- {} && exec \"${{SHELL:-/bin/sh}}\" -i",
                    unix_path(&bot.working_dir)
                )
            });
            let id = self.start_local_tab(local::LocalShell::PowerShell, window, cx);
            (
                id,
                format!("wsl.exe -d {} -- sh -lc {}\r", pq(distro), pq(&command)),
            )
        } else if bot.profile_id == LOCAL_PROFILE {
            let shell = if cfg!(windows) {
                local::LocalShell::PowerShell
            } else {
                local::LocalShell::Default
            };
            let directory = crate::bot::worker::local_directory(&bot.working_dir)?;
            let path = directory.to_str().context("本机工作目录不是 UTF-8")?;
            let command = if session.is_some() {
                let mut launch = crate::bot::worker::interactive_local_command(
                    bot.cli,
                    &bot.executable,
                    &directory,
                )?;
                launch.extend(args);
                if cfg!(windows) {
                    let call = launch
                        .iter()
                        .map(|arg| pq(arg))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let call = format!(
                        "& {call}; if (-not $?) {{ Write-Warning 'CapTerm: CLI session resume failed.' }}"
                    );
                    let call = if let Some((key, value)) = permission_env {
                        format!(
                            "$captermPreviousPermission = $env:{key}; try {{ $env:{key} = {}; {call} }} finally {{ $env:{key} = $captermPreviousPermission }}",
                            pq(value)
                        )
                    } else {
                        call
                    };
                    format!(
                        "try {{ Set-Location -LiteralPath {} -ErrorAction Stop; {call} }} catch {{ Write-Warning $_ }}\r",
                        pq(path)
                    )
                } else {
                    let mut launch = launch.iter().map(|arg| sq(arg));
                    let executable = launch.next().context("找不到 CLI 可执行文件。")?;
                    let command = unix_resume_command(
                        &sq(path),
                        &executable,
                        launch.collect(),
                        permission_env,
                    );
                    format!("sh -c {}\r", sq(&command))
                }
            } else if cfg!(windows) {
                format!("Set-Location -LiteralPath {}\r", pq(path))
            } else {
                format!("cd -- {}\r", sq(path))
            };
            let id = self.start_local_tab(shell, window, cx);
            (id, command)
        } else {
            let profile = self
                .bot_profile(&bot.profile_id)
                .context("助手的 SSH 配置已不存在。")?
                .clone();
            let password = if profile.auth == AuthMethod::Password {
                match password.or(self.stored_password(&profile)?) {
                    Some(password) => Some(password),
                    None => {
                        let definition = self
                            .bot_store
                            .bots
                            .iter()
                            .find(|b| b.id == bot.id)
                            .context("助手已不存在。")?;
                        let binding = self.assistant_binding(definition)?;
                        self.credential_dialog(
                            profile,
                            dialogs::CredentialTarget::BotTerminal {
                                working_dir: bot.working_dir.clone(),
                                bot_id: bot.id.clone(),
                                resume: resume.clone(),
                                binding,
                            },
                            None,
                            window,
                            cx,
                        );
                        return Ok(());
                    }
                }
            } else {
                None
            };
            let id = self.start_ssh_tab(profile, password, window, cx)?;
            let command = remote_resume
                .map(|command| format!("sh -c {}\r", sq(&command)))
                .unwrap_or_else(|| format!("cd -- {}\r", unix_path(&bot.working_dir)));
            (id, command)
        };
        if let Some(origin) = &resume {
            self.bot_handoffs.insert(origin.task.clone(), id);
        }
        self.set_bot_mode(false, window, cx);
        self.select_tab(id, window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let mut result = Err("等待终端连接超时。");
            for _ in 0..240 {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let attempt = view.update(cx, |v, _| {
                    let Some(tab) = v.tab(id) else {
                        return Some(Err("接管终端已关闭。"));
                    };
                    if matches!(tab.phase, Phase::Failed | Phase::Disconnected) {
                        return Some(Err("终端连接失败。"));
                    }
                    if tab.phase != Phase::Connected {
                        return None;
                    }
                    if let Some(origin) = &resume {
                        let valid = v
                            .bot_store
                            .conversations
                            .iter()
                            .find(|r| r.id == origin.room)
                            .and_then(|r| r.task(&origin.task))
                            .is_some_and(|t| {
                                t.run_id.as_deref() == Some(&origin.run)
                                    && t.status != crate::bot::board::TaskStatus::Running
                            });
                        if !valid {
                            return Some(Err("任务运行记录已变化，接管已取消。"));
                        }
                    }
                    let sent = tab
                        .shell()
                        .is_some_and(|shell| shell.link.send_input(command.clone().into_bytes()));
                    Some(if sent {
                        Ok(())
                    } else {
                        Err("终端输入通道已关闭。")
                    })
                });
                match attempt {
                    Ok(Some(done)) => {
                        result = done;
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => return,
                }
            }
            let _ = view.update(cx, |v, c| {
                if let Err(error) = result {
                    v.release_bot_handoff(id);
                    v.announce(error, c);
                } else if let Some(origin) = resume {
                    let room = origin.room;
                    let task = origin.task;
                    let result = v.change_bot_store(
                        |store| {
                            let thread = store
                                .conversations
                                .iter_mut()
                                .find(|r| r.id == room)
                                .context("会话已不存在。")?;
                            let row = thread.task(&task).context("任务已不存在。")?;
                            let (turn_id, seq) = (row.turn_id.clone(), row.seq);
                            if let Some(turn) = thread.turn_mut(&turn_id) {
                                turn.record_event(
                                    format!("已向终端发送 #{seq} 的会话恢复命令"),
                                    Some(task.clone()),
                                );
                            }
                            Ok(())
                        },
                        c,
                    );
                    if let Err(e) = result {
                        v.announce(format!("无法保存接管记录：{e:#}"), c);
                    }
                }
                v.release_idle_bot_store();
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn release_bot_handoff(&mut self, tab: u64) {
        let original = self.bot_handoffs.len();
        self.bot_handoffs.retain(|_, id| *id != tab);
        if self.bot_handoffs.len() != original {
            self.release_idle_bot_store();
        }
    }

    pub(super) fn can_cancel_bot_run(&self, key: &TurnKey, id: &str) -> bool {
        self.bot_runs
            .get(id)
            .is_some_and(|run| run.key == *key && run.cancel.is_some())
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
        let mut update_notices = matches!(&event, RunEvent::Finished(..) | RunEvent::Evidence(..));
        match event {
            RunEvent::Output(id, output, _budget) => {
                let Some(task) = self.bot_runs.get_mut(&id) else {
                    return;
                };
                let Some(run) = self.bot_store.run_mut(&task.key.room, &id) else {
                    return;
                };
                match output {
                    TaskOutput::Stdout(bytes) => task.parser.stdout(run, &bytes),
                    TaskOutput::Stderr(bytes) => task.parser.stderr(run, &bytes),
                }
                let actions = task.parser.take_actions();
                if task.cancel.is_some() && !actions.is_empty() {
                    update_notices = true;
                    let key = task.key.clone();
                    self.apply_worker_controls(&key, &id, actions, cx);
                    self.settle_bot_round(&key, window, cx);
                }
                if self.bot_checkpoint.is_none() {
                    self.bot_checkpoint = Some(cx.spawn(async |view, cx| {
                        cx.background_executor().timer(Duration::from_secs(5)).await;
                        let _ = view.update(cx, |view, cx| {
                            view.bot_checkpoint.take();
                            view.save_bot_progress(cx);
                        });
                    }));
                }
            }
            RunEvent::Finished(id, result) => {
                let Some(mut task) = self.bot_runs.remove(&id) else {
                    return;
                };
                let Some(run) = self.bot_store.run_mut(&task.key.room, &id) else {
                    return;
                };
                task.parser.finish(run);
                let stop_requested = task.cancel.is_none();
                let startup_safe = task.parser.safe_to_repeat_startup(run);
                let issue = if result
                    .as_ref()
                    .is_err_and(|e| e.is::<crate::ssh::ChannelOpenFailure>())
                {
                    Some(crate::bot::recovery::StartupIssue::Network)
                } else {
                    matches!(&result, Ok(TaskExit::Exited(_)))
                        .then(|| {
                            let failure = task.parser.failure().unwrap_or_default();
                            crate::bot::recovery::StartupIssue::classify(failure).or_else(|| {
                                crate::bot::recovery::StartupIssue::classify(&run.diagnostics)
                            })
                        })
                        .flatten()
                };
                if !stop_requested {
                    self.apply_worker_controls(&task.key, &id, task.parser.take_actions(), cx);
                }
                let (status, mut detail) =
                    worker_run_outcome(result, task.parser.failure(), stop_requested);
                if status == BotRunStatus::Failed
                    && let Some(issue) = issue
                    && let Some(room) = self
                        .bot_store
                        .conversations
                        .iter_mut()
                        .find(|r| r.id == task.key.room)
                    && let Some(task_id) = room.task_for_run(&id).map(|t| t.id.clone())
                    && let Some(row) = room.task_mut(&task_id)
                {
                    let safe = startup_safe
                        && row.reported_status.is_none()
                        && row.recovery.control_error.is_none();
                    row.recovery.startup = safe.then_some(issue);
                    row.recovery.manual_only = !safe;
                    let note = if safe {
                        "启动失败"
                    } else {
                        "可能已有产出，请核对后手动恢复"
                    };
                    detail = Some(format!("{issue} · {note} · {}", detail.unwrap_or_default()));
                }
                if status == BotRunStatus::Succeeded
                    && let Some(room) = self
                        .bot_store
                        .conversations
                        .iter()
                        .find(|r| r.id == task.key.room)
                    && room
                        .task_for_run(&id)
                        .is_some_and(|source| source.can_publish_evidence())
                    && let Some(work) = room
                        .runs
                        .iter()
                        .find(|r| r.id == id)
                        .and_then(|r| r.workspace.clone())
                    && let files = room.outgoing_evidence_files(&id)
                    && let proposals = room.proposal_evidence_files(&id)
                    && (!files.is_empty() || !proposals.is_empty())
                {
                    let mut paths: Vec<_> = files.into_iter().map(str::to_owned).collect();
                    let optional: std::collections::BTreeSet<_> =
                        proposals.into_iter().map(str::to_owned).collect();
                    paths.sort();
                    paths.dedup();
                    let connection = task.connection.clone();
                    let events = self.events.clone();
                    self.bot_runs.insert(id.clone(), task);
                    self.runtime.spawn(async move {
                        let result = async {
                            let mut valid = work.digests(&paths, connection.as_deref()).await?;
                            let mut unavailable = Vec::new();
                            for file in optional {
                                if valid.contains_key(&file) {
                                    continue;
                                }
                                match work
                                    .digests(std::slice::from_ref(&file), connection.as_deref())
                                    .await
                                {
                                    Ok(digests) => valid.extend(digests),
                                    Err(_) => unavailable.push(file),
                                }
                            }
                            Ok((valid, unavailable))
                        }
                        .await;
                        let _ = events
                            .send(Event::Bot(RunEvent::Evidence(id, result)))
                            .await;
                    });
                } else {
                    self.settle_worker_exit(&task.key, &id, status, detail, window, cx);
                }
            }
            RunEvent::Evidence(id, result) => {
                let Some(task) = self.bot_runs.remove(&id) else {
                    return;
                };
                let (status, detail) = match result {
                    _ if task.cancel.is_none() => (BotRunStatus::Cancelled, None),
                    Ok((files, unavailable)) => {
                        if let Some(run) = self.bot_store.run_mut(&task.key.room, &id) {
                            run.produced_files = files;
                            if !unavailable.is_empty() {
                                run.diagnostics.push_str(&format!(
                                    "\n备选交接文件未核验，不能采纳该提案 · {}",
                                    unavailable.join("、")
                                ));
                                let skip = run.diagnostics.ceil_char_boundary(
                                    run.diagnostics.len().saturating_sub(16 * 1024),
                                );
                                run.diagnostics.drain(..skip);
                            }
                        }
                        (BotRunStatus::Succeeded, None)
                    }
                    Err(error) => (
                        BotRunStatus::Failed,
                        Some(format!("交接证据核验失败：{error:#}")),
                    ),
                };
                self.settle_worker_exit(&task.key, &id, status, detail, window, cx);
            }
        }
        if update_notices {
            self.sync_bot_notices(window, cx);
        }
        if self.bot_mode {
            cx.notify();
        }
    }

    fn settle_worker_exit(
        &mut self,
        key: &TurnKey,
        id: &str,
        status: BotRunStatus,
        detail: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile = self
            .bot_store
            .conversations
            .iter()
            .find(|room| room.id == key.room)
            .and_then(|room| room.runs.iter().find(|run| run.id == id))
            .and_then(|run| run.workspace.as_ref())
            .map(|workspace| workspace.plan.profile_id.clone());
        if let Some(profile) = profile {
            self.bot_workspace_revisions.changed(&profile);
        }
        self.bot_store.finish_run(&key.room, id, status, detail);
        let was_live = self.main_turns.contains_key(key);
        self.worker_finished(key, id, window, cx);
        self.release_workspace_waiters(id, status, window, cx);
        // The next launch transaction also persists this completed predecessor.
        if !was_live || self.main_turns.contains_key(key) {
            self.save_bot_progress(cx);
        }
        self.open_scheduled_bot_takeover(id, status, window, cx);
    }

    /// Only one snapshot writes at a time. Coalesce intervening changes into
    /// one fresh snapshot instead of queueing copies of the entire history.
    pub(super) fn save_bot_progress(&mut self, cx: &mut Context<Self>) {
        self.bot_checkpoint.take();
        if self.bot_saving.is_some() {
            self.bot_save_again = true;
            return;
        }
        self.bot_unsaved = true;
        let job = match self.bot_store.start_checkpoint(self.runtime.handle()) {
            Ok(job) => job,
            Err(error) => {
                self.bot_problem = Some(format!("无法保存任务进度：{error:#}"));
                cx.notify();
                return;
            }
        };
        self.bot_saving = Some(cx.spawn(async move |view, cx| {
            let result = job.await.context("后台保存任务已中断").and_then(|r| r);
            let _ = view.update(cx, |view, cx| {
                view.bot_saving.take();
                // A definition-only edit can consume the checkpoint's base
                // without saving task progress. A full commit clears the flag.
                if view.bot_store.finish_checkpoint() || view.bot_unsaved {
                    view.bot_unsaved = result.is_err();
                    if let Err(error) = result {
                        view.bot_problem = Some(format!("无法保存任务进度：{error:#}"));
                        cx.notify();
                    } else if view
                        .bot_problem
                        .as_deref()
                        .is_some_and(|text| text.starts_with("无法保存任务进度："))
                    {
                        view.bot_problem = None;
                        cx.notify();
                    }
                }
                if std::mem::take(&mut view.bot_save_again) {
                    view.save_bot_progress(cx);
                } else if !view.bot_unsaved {
                    view.release_idle_bot_store();
                }
            });
        }));
    }
}

pub(super) fn worker_run_outcome(
    result: Result<TaskExit>,
    parser_failure: Option<&str>,
    stop_requested: bool,
) -> (BotRunStatus, Option<String>) {
    let (status, detail) = match result {
        Ok(TaskExit::Exited(0)) => match parser_failure {
            Some(reason) => (BotRunStatus::Failed, Some(reason.to_owned())),
            None => (BotRunStatus::Succeeded, None),
        },
        Ok(TaskExit::Exited(code)) => (BotRunStatus::Failed, Some(format!("CLI 退出码 {code}"))),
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
        Ok(TaskExit::OutcomeUnknown(reason)) => (
            BotRunStatus::Interrupted,
            Some(format!("无法确认执行进程已退出：{reason}")),
        ),
        Err(error) => (BotRunStatus::Failed, Some(format!("{error:#}"))),
    };
    // The exit and the user's Stop can cross in the event queue.
    // Keep an unconfirmed exit visible, and honor Stop for known exits.
    let status = if stop_requested && status != BotRunStatus::Interrupted {
        BotRunStatus::Cancelled
    } else {
        status
    };
    (status, detail)
}

fn unix_resume_command(
    directory: &str,
    executable: &str,
    args: Vec<String>,
    permission_env: Option<(&str, &str)>,
) -> String {
    let args = args.join(" ");
    let env = permission_env.map_or_else(String::new, |(key, value)| {
        format!("{key}={} ", crate::bot::shell_quote(value))
    });
    format!(
        "if cd -- {directory}; then {env}{executable} {args} || printf '%s\\n' 'CapTerm: CLI session resume failed.' >&2; fi"
    )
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

pub(super) fn matches_bot_route(
    connected: &ConnectionProfile,
    selected: &ConnectionProfile,
) -> bool {
    crate::credentials::same_target(connected, selected)
        && connected.jumps == selected.jumps
        && connected.ssh == selected.ssh
        && connected.auth == selected.auth
        && connected.identity_files == selected.identity_files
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
