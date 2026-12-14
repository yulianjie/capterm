use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use gpui_kit::{Context, Window};
use tokio::sync::oneshot;

use super::{Event, Workbench};
use crate::bot::{
    BotConversation, BotDefinition, local_agent::summarize_agent, on_device, shell_path, workspace,
    wsl,
};
use crate::ssh::{Connection, TaskExit, TaskOutput};

pub(super) enum ProfileEvent {
    Finished(String, u64, Result<String>),
    ConnectionTimeout(String, u64),
}

pub(super) struct SummaryJob {
    ticket: u64,
    profile: String,
    directory: String,
    stage: SummaryStage,
}

enum SummaryStage {
    Waiting,
    Generating { _cancel: oneshot::Sender<()> },
    Failed(String),
}

impl Workbench {
    pub(super) fn bot_workspace_directory(
        &self,
        bot: &BotDefinition,
        room: Option<&BotConversation>,
    ) -> Result<String> {
        if let Some(room) = room {
            return Ok(workspace::plan_for_bot(&self.bot_store, room, bot)?.working_dir);
        }
        let root = self
            .active_bot_project()
            .map(|project| workspace::project_root(project, &bot.profile_id))
            .transpose()?;
        workspace::working_directory(
            &bot.profile_id,
            bot.workspace_mode,
            root,
            &bot.working_dir,
            &bot.project_subdirectory,
        )
    }

    pub(super) fn generating_bot_profile(&self) -> bool {
        self.bot_summaries
            .values()
            .any(|job| !matches!(job.stage, SummaryStage::Failed(_)))
    }

    pub(super) fn bot_summary_status(&self, id: &str) -> Option<&str> {
        self.bot_summaries.get(id).map(|job| match &job.stage {
            SummaryStage::Waiting => "正在连接 SSH 以读取 agent.md…",
            SummaryStage::Generating { .. } => "正在根据 agent.md 生成简介…",
            SummaryStage::Failed(reason) => reason.as_str(),
        })
    }

    pub(super) fn retry_bot_summary(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bot) = self
            .bot_store
            .bots
            .iter()
            .find(|b| b.id == id && b.description.is_empty())
        else {
            return;
        };
        let profile = bot.profile_id.clone();
        let directory = self.bot_workspace_directory(bot, self.active_bot_conversation());
        let ticket = self.new_id();
        let directory = match directory {
            Ok(directory) => directory,
            Err(error) => {
                self.bot_summaries.insert(
                    id.to_owned(),
                    SummaryJob {
                        ticket,
                        profile,
                        directory: String::new(),
                        stage: SummaryStage::Failed(format!("{error:#}")),
                    },
                );
                cx.notify();
                return;
            }
        };
        self.bot_summaries.insert(
            id.to_owned(),
            SummaryJob {
                ticket,
                profile: profile.clone(),
                directory,
                stage: SummaryStage::Waiting,
            },
        );
        if on_device(&profile) || self.bot_online(&profile) {
            self.resume_bot_summaries(cx);
        } else {
            let id = id.to_owned();
            let events = self.events.clone();
            self.runtime.spawn(async move {
                tokio::time::sleep(Duration::from_secs(90)).await;
                let _ = events
                    .send(Event::BotProfile(ProfileEvent::ConnectionTimeout(
                        id, ticket,
                    )))
                    .await;
            });
            if !self.bot_connecting(&profile) {
                self.connect_bot_host(&profile, window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn resume_bot_summaries(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<_> = self
            .bot_summaries
            .iter()
            .filter_map(|(id, job)| {
                if !matches!(job.stage, SummaryStage::Waiting) {
                    return None;
                }
                let connection = if on_device(&job.profile) {
                    None
                } else {
                    Some(self.bot_tab(&job.profile)?.connection.clone()?)
                };
                Some((
                    id.clone(),
                    job.ticket,
                    job.directory.clone(),
                    connection,
                    wsl::distribution(&job.profile).map(str::to_owned),
                ))
            })
            .collect();
        for (id, ticket, directory, connection, distro) in ready {
            let choice = if self
                .active_bot_project()
                .is_some_and(|project| !on_device(&project.profile_id))
            {
                self.bot_store.default_coordinator.clone()
            } else {
                self.selected_coordinator().clone()
            };
            let (cancel, mut cancelled) = oneshot::channel();
            self.bot_summaries.get_mut(&id).unwrap().stage =
                SummaryStage::Generating { _cancel: cancel };
            let events = self.events.clone();
            self.runtime.spawn(async move {
                let document = tokio::select! {
                    _ = &mut cancelled => return,
                    result = tokio::time::timeout(Duration::from_secs(35), async {
                        match connection {
                            Some(connection) => read_instructions(connection, &directory).await,
                            None if distro.is_some() => {
                                let script = instructions_command(&directory);
                                let data = wsl::query(distro.as_deref().unwrap(), &script, 32768).await
                                    .context("无法读取 WSL 工作目录中的 agent.md 或 AGENTS.md")?;
                                Ok(String::from_utf8_lossy(&data).into_owned())
                            }
                            None => read_local_instructions(&directory).await,
                        }
                    }) => {
                        result.context("读取 agent.md 超时").and_then(|r| r)
                    }
                };
                let result = match document {
                    Ok(document) => summarize_agent(&choice, &document, cancelled).await,
                    Err(error) => Err(error),
                };
                let _ = events
                    .send(Event::BotProfile(ProfileEvent::Finished(
                        id, ticket, result,
                    )))
                    .await;
            });
        }
        cx.notify();
    }

    pub(super) fn fail_waiting_summaries(
        &mut self,
        profile: &str,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        for job in self.bot_summaries.values_mut() {
            if job.profile == profile && matches!(job.stage, SummaryStage::Waiting) {
                job.stage = SummaryStage::Failed(reason.to_owned());
            }
        }
        cx.notify();
    }

    pub(super) fn apply_summary_event(&mut self, event: ProfileEvent, cx: &mut Context<Self>) {
        let (id, ticket, result) = match event {
            ProfileEvent::Finished(id, ticket, result) => (id, ticket, result),
            ProfileEvent::ConnectionTimeout(id, ticket) => {
                if let Some(job) = self.bot_summaries.get_mut(&id)
                    && job.ticket == ticket
                    && matches!(job.stage, SummaryStage::Waiting)
                {
                    job.stage =
                        SummaryStage::Failed("连接超时，请连接 SSH 后重试，或填写简介。".into());
                    cx.notify();
                }
                return;
            }
        };
        let Some(job) = self
            .bot_summaries
            .get(&id)
            .filter(|job| job.ticket == ticket)
        else {
            return;
        };
        let profile = job.profile.clone();
        let directory = job.directory.clone();
        let saved = result.and_then(|description| {
            self.change_bot_store(
                |store| {
                    let bot = store
                        .bots
                        .iter_mut()
                        .find(|b| b.id == id)
                        .context("助手已删除。")?;
                    // The transaction may have picked up an edit from another window.
                    if !bot.description.is_empty()
                        || bot.profile_id != profile
                        || bot.working_dir != directory
                    {
                        return Ok(());
                    }
                    ensure!(!description.trim().is_empty(), "本地主助手返回了空简介。");
                    bot.description = description;
                    Ok(())
                },
                cx,
            )
        });
        match saved {
            Ok(()) => {
                self.bot_summaries.remove(&id);
            }
            Err(error) => {
                self.bot_summaries.get_mut(&id).unwrap().stage =
                    SummaryStage::Failed(format!("生成简介失败：{error:#}"))
            }
        }
        cx.notify();
    }
}

async fn read_local_instructions(directory: &str) -> Result<String> {
    use std::io::ErrorKind;
    use tokio::io::AsyncReadExt;
    let directory = crate::folder_picker::local_path(directory)?;
    for name in ["agent.md", "AGENT.md", "AGENTS.md"] {
        let path = directory.join(name);
        let meta = match tokio::fs::metadata(&path).await {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("读取 {}", path.display())),
        };
        if !meta.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        tokio::fs::File::open(path)
            .await?
            .take(32768)
            .read_to_end(&mut bytes)
            .await?;
        let text = String::from_utf8_lossy(&bytes);
        ensure!(!text.trim().is_empty(), "本地助手说明为空，请填写简介。");
        return Ok(text.into_owned());
    }
    bail!("工作目录缺少 agent.md 或 AGENTS.md，请添加说明或手动填写简介。")
}

fn instructions_command(directory: &str) -> String {
    // Use the same login-shell directory rules as worker execution, even on hosts without SFTP.
    let path = shell_path(directory, true);
    format!(
        "CDPATH= cd {path} || exit 3; for f in agent.md AGENT.md AGENTS.md; do if [ -f \"$f\" ]; then exec head -c 32768 \"$f\"; fi; done; exit 4"
    )
}

async fn read_instructions(connection: Arc<Connection>, directory: &str) -> Result<String> {
    let command = instructions_command(directory);
    let (_cancel, cancelled) = oneshot::channel();
    let mut bytes = Vec::new();
    let status = connection
        .run_task(&command, &[], cancelled, |output| {
            if let TaskOutput::Stdout(chunk) = output {
                let room = 32768_usize.saturating_sub(bytes.len());
                bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            std::future::ready(())
        })
        .await?;
    match status {
        TaskExit::Exited(0) => {
            let text = String::from_utf8_lossy(&bytes);
            ensure!(!text.trim().is_empty(), "远端助手说明为空，请填写简介。");
            Ok(text.into_owned())
        }
        TaskExit::Exited(4) => {
            bail!("该工作目录缺少 agent.md 或 AGENTS.md，请添加说明或手动填写简介。")
        }
        TaskExit::Exited(3) => bail!("无法进入助手的远端工作目录。"),
        other => bail!("读取远端助手说明失败（{other:?}）。"),
    }
}
