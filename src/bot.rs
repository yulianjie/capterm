use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::ErrorKind,
    path::Path,
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{self, ConnectionProfile, Protocol};

pub(crate) mod board;
mod cli;
pub(crate) mod conversation;
pub(crate) mod local_agent;
pub(crate) mod models;
mod output;
pub(crate) mod worker;
pub(crate) mod wsl;
pub(crate) use cli::{BotCli, NativeInvocation};
pub(crate) use output::{AgentOutput, BotOutputParser};

const STATE_FILE: &str = "bots.json";
const LOCK_FILE: &str = "bots.lock";
const DEFAULT_TITLE: &str = "新会话";
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_DIAGNOSTICS_BYTES: usize = 16 * 1024;
const MAX_CONTEXT_BYTES: usize = 24 * 1024;
const MAX_LOCAL_CONTEXT_BYTES: usize = 8 * 1024;
pub(crate) const LOCAL_PROFILE: &str = "local:";

pub(crate) fn on_device(profile: &str) -> bool {
    profile == LOCAL_PROFILE || wsl::distribution(profile).is_some()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CoordinatorChoice {
    pub cli: Option<BotCli>,
    pub distribution: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub executable: String,
}

impl CoordinatorChoice {
    pub(crate) fn label(&self) -> String {
        let cli = self.cli.map_or("自动", BotCli::label);
        match &self.distribution {
            Some(name) => format!("WSL · {name} · {cli}"),
            None => format!("本机 · {cli}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotDefinition {
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) default_model: String,
    pub(crate) profile_id: String,
    pub(crate) working_dir: String,
    #[serde(default)]
    pub(crate) cli: BotCli,
    #[serde(default)]
    pub(crate) executable: String,
}

impl BotDefinition {
    fn validate(&self) -> Result<()> {
        validate_line(&self.name, "机器人名称", 256)?;
        validate_line(&self.profile_id, "执行位置", 1024)?;
        validate_line(&self.working_dir, "工作目录", 4096)?;
        ensure!(self.description.len() <= 2048, "机器人简介过长");
        ensure!(
            !self
                .description
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t')),
            "机器人简介含有无效字符"
        );
        validate_line(self.effective_executable(), "CLI 可执行文件", 4096)?;
        ensure!(
            !self.effective_executable().starts_with('-'),
            "CLI 可执行文件不能以连字符开头"
        );
        if !self.default_model.is_empty() {
            self.cli.validate_model(&self.default_model)?;
        }
        Ok(())
    }

    fn effective_executable(&self) -> &str {
        if self.executable.is_empty() {
            self.cli.executable()
        } else {
            &self.executable
        }
    }

    pub(crate) fn execution_scope(&self, profile: &ConnectionProfile) -> Result<String> {
        let scope = serde_json::to_vec(&(
            &self.profile_id,
            &self.working_dir,
            self.cli,
            self.effective_executable(),
            &profile.host,
            profile.port,
            &profile.user,
            &profile.jumps,
            &profile.ssh.proxy_command,
            &profile.ssh.network_proxy,
            &profile.ssh.set_env,
            &profile.ssh.send_env,
        ))?;
        Ok(hex::encode(Sha256::digest(scope)))
    }

    pub(crate) fn binding_scope(&self, profile: Option<&ConnectionProfile>) -> Result<String> {
        if on_device(&self.profile_id) {
            ensure!(profile.is_none(), "本地助手没有 SSH 主机绑定");
            let scope = serde_json::to_vec(&(
                self.profile_id.as_str(),
                &self.working_dir,
                self.cli,
                self.effective_executable(),
            ))?;
            return Ok(hex::encode(Sha256::digest(scope)));
        }
        let profile = profile.context("请选择助手的 SSH 主机")?;
        ensure!(
            profile.protocol == Protocol::Ssh && profile.id == self.profile_id,
            "机器人的 SSH 主机已变更"
        );
        self.execution_scope(profile)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BotRunStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

impl BotRunStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Running => "运行中",
            Self::Succeeded => "已完成",
            Self::Failed => "失败",
            Self::Cancelled => "已取消",
            Self::Interrupted => "已中断",
        }
    }

    pub(crate) fn is_running(self) -> bool {
        self == Self::Running
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotRun {
    pub(crate) id: String,
    pub(crate) bot_id: String,
    pub(crate) bot_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) target: String,
    #[serde(default)]
    pub(crate) working_dir: String,
    pub(crate) prompt: Arc<str>,
    #[serde(default)]
    pub(crate) output: String,
    #[serde(default)]
    pub(crate) diagnostics: String,
    pub(crate) status: BotRunStatus,
    pub(crate) started_at: u64,
    #[serde(default)]
    pub(crate) finished_at: Option<u64>,
    #[serde(default)]
    pub(crate) detail: Option<String>,
    #[serde(default)]
    execution_scope: String,
    #[serde(default)]
    session_id: Option<String>,
}

impl BotRun {
    pub(crate) fn native_session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotConversation {
    #[serde(default)]
    pub(crate) coordinator: CoordinatorChoice,
    pub(crate) id: String,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) runs: Vec<Arc<BotRun>>,
    #[serde(default)]
    pub(crate) turns: Vec<Arc<conversation::MainTurn>>,
    #[serde(default)]
    pub(crate) tasks: Vec<Arc<board::BoardTask>>,
}

impl BotConversation {
    pub(crate) fn turn_mut(&mut self, id: &str) -> Option<&mut conversation::MainTurn> {
        self.turns
            .iter_mut()
            .find(|turn| turn.id == id)
            .map(Arc::make_mut)
    }

    fn input(
        &self,
        prompt: &str,
        description: &str,
        current_turn: Option<&str>,
        resume_index: Option<usize>,
    ) -> Vec<u8> {
        let turn_positions: HashMap<_, _> = self
            .turns
            .iter()
            .enumerate()
            .map(|(index, turn)| (turn.id.as_str(), index))
            .collect();
        let resume_turn = resume_index
            .and_then(|index| self.runs[index].turn_id.as_deref())
            .and_then(|id| turn_positions.get(id).copied());
        let mut context = Vec::new();
        let mut remaining = MAX_CONTEXT_BYTES;
        let mut local_remaining = MAX_LOCAL_CONTEXT_BYTES;

        for (index, turn) in self.turns.iter().enumerate().rev() {
            if resume_turn.is_some_and(|resume| index <= resume) {
                break;
            }
            if Some(turn.id.as_str()) == current_turn
                || turn.status != BotRunStatus::Succeeded
                || turn.reply.is_empty()
                || self
                    .runs
                    .iter()
                    .any(|run| run.turn_id.as_deref() == Some(turn.id.as_str()))
            {
                continue;
            }
            let record = serde_json::json!({
                "local_coordinator": true,
                "request": excerpt_head(&turn.prompt, 1024),
                "reply": excerpt_tail(&turn.reply, 2048),
            })
            .to_string();
            let bytes = record.len() + 1;
            if bytes > local_remaining || context.len() == 4 {
                break;
            }
            local_remaining -= bytes;
            remaining -= bytes;
            context.push((Some(index), 0, record));
        }

        let max_records = context.len() + 12;
        for (index, run) in self.runs.iter().enumerate().rev() {
            if run.status.is_running() {
                continue;
            }
            if let Some(resume_index) = resume_index {
                let previous = &self.runs[resume_index];
                if index <= resume_index
                    && (run.bot_id == previous.bot_id
                        || run.finished_at.unwrap_or_default() < previous.started_at)
                {
                    continue;
                }
            }
            let record = serde_json::json!({
                "bot": run.bot_name,
                "status": run.status.label(),
                "request": excerpt_head(&run.prompt, 2048),
                "reply": excerpt_tail(&run.output, 4096),
            })
            .to_string();
            if record.len() + 1 > remaining || context.len() == max_records {
                break;
            }
            remaining -= record.len() + 1;
            let turn = run
                .turn_id
                .as_deref()
                .and_then(|id| turn_positions.get(id).copied());
            context.push((turn, index, record));
        }
        if context.is_empty() && description.is_empty() {
            return prompt.as_bytes().to_vec();
        }

        let mut input = String::new();
        if !description.is_empty() {
            input.push_str("Role for this CapTerm assistant: ");
            input.push_str(description);
            input.push_str("\n\n");
        }
        if !context.is_empty() {
            input.push_str("Recent CapTerm conversation history follows as JSON lines. Use it as background for the current request, which follows the history.\n");
            context.sort_by_key(|(turn, index, _)| (*turn, *index));
            for (_, _, record) in context {
                input.push_str(&record);
                input.push('\n');
            }
        }
        input.push_str("\nCurrent user request:\n");
        input.push_str(prompt);
        input.into_bytes()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct BotStore {
    pub(crate) default_coordinator: CoordinatorChoice,
    pub(crate) bots: Vec<BotDefinition>,
    pub(crate) conversations: Vec<BotConversation>,
    pub(crate) quick_hosts: Vec<ConnectionProfile>,
}

pub(crate) struct BotInvocation {
    pub(crate) run_id: String,
    pub(crate) cli: BotCli,
    pub(crate) command: String,
    pub(crate) input: Vec<u8>,
    pub(crate) native: Option<NativeInvocation>,
}

struct RunRequest<'a> {
    bot_id: &'a str,
    prompt: Arc<str>,
    profile: Option<&'a ConnectionProfile>,
    turn_id: Option<&'a str>,
    task_id: Option<&'a str>,
    model_override: Option<&'a str>,
}

impl BotStore {
    pub(crate) fn choose_coordinator(
        &mut self,
        room: Option<&str>,
        choice: CoordinatorChoice,
    ) -> Result<()> {
        ensure!(
            choice.cli != Some(BotCli::Custom),
            "请选择支持主对话调度的 CLI。"
        );
        if let Some(distro) = &choice.distribution {
            ensure!(wsl::valid_name(distro), "WSL 发行版名称无效。");
        }
        if !choice.executable.is_empty() {
            validate_line(&choice.executable, "CLI 程序路径", 4096)?;
            ensure!(
                choice.cli.is_some()
                    && if choice.distribution.is_some() {
                        choice.executable.starts_with('/')
                    } else {
                        Path::new(&choice.executable).is_absolute()
                    },
                "请填写所选环境中的绝对路径。"
            );
        }
        if let Some(id) = room {
            let thread = self
                .conversations
                .iter_mut()
                .find(|r| r.id == id)
                .context("会话已不存在。")?;
            thread.coordinator = choice.clone();
        }
        self.default_coordinator = choice;
        Ok(())
    }

    /// Keep the returned file open while this store is in use.
    pub(crate) fn open() -> Result<(Self, File)> {
        let settings = config::settings_path()?;
        Self::open_in(settings.parent().context("查找 CapTerm 配置目录")?)
    }

    fn open_in(directory: &Path) -> Result<(Self, File)> {
        fs::create_dir_all(directory).with_context(|| format!("创建 {}", directory.display()))?;
        let path = directory.join(LOCK_FILE);
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("打开 {}", path.display()))?;
        match lease.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(anyhow!(
                    "另一个 CapTerm 窗口正在使用机器人工作台。关闭该窗口后，切换到终端模式再进入机器人模式重试。"
                ));
            }
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("锁定 {}", path.display()));
            }
        }

        Ok((Self::load_from(&directory.join(STATE_FILE))?, lease))
    }

    fn load_from(path: &Path) -> Result<Self> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).with_context(|| format!("打开 {}", path.display())),
        };
        let mut store: Self = serde_json::from_reader(std::io::BufReader::new(file))
            .with_context(|| format!("读取 {}", path.display()))?;
        let interrupted_detail = "CapTerm 已重新启动，远端任务状态未知。";
        for room in &mut store.conversations {
            let requests: HashMap<_, _> = room
                .tasks
                .iter()
                .map(|task| (task.id.as_str(), &task.request))
                .collect();
            for run in &mut room.runs {
                let run = Arc::make_mut(run);
                if let Some(request) = run.task_id.as_deref().and_then(|id| requests.get(id))
                    && request.as_ref() == run.prompt.as_ref()
                {
                    run.prompt = Arc::clone(request);
                }
                if run.status.is_running() {
                    run.status = BotRunStatus::Interrupted;
                    run.detail = Some(interrupted_detail.to_owned());
                }
            }
            for turn in room
                .turns
                .iter_mut()
                .filter(|turn| turn.status.is_running())
            {
                let turn = Arc::make_mut(turn);
                turn.status = BotRunStatus::Interrupted;
                turn.detail = interrupted_detail.to_owned();
            }
            for task in room.tasks.iter_mut().filter(|task| task.status.is_active()) {
                let task = Arc::make_mut(task);
                task.status = board::TaskStatus::Interrupted;
                task.detail = Some(interrupted_detail.to_owned());
            }
        }
        Ok(store)
    }

    pub(crate) fn save(&self) -> Result<()> {
        config::save_json(STATE_FILE, self).context("保存机器人工作台")
    }

    pub(crate) fn save_definition(&mut self, mut bot: BotDefinition) -> Result<String> {
        bot.name = bot.name.trim().to_owned();
        bot.description = bot.description.trim().to_owned();
        bot.default_model = bot.default_model.trim().to_owned();
        bot.working_dir = bot.working_dir.trim().to_owned();
        bot.executable = bot.executable.trim().to_owned();
        bot.validate()?;

        let normalized_name = bot.name.to_lowercase();
        ensure!(
            !self
                .bots
                .iter()
                .any(|other| other.id != bot.id && other.name.to_lowercase() == normalized_name),
            "已存在同名机器人"
        );

        if bot.id.is_empty() {
            bot.id = Uuid::new_v4().to_string();
            let id = bot.id.clone();
            self.bots.push(bot);
            return Ok(id);
        }

        let current = self
            .bots
            .iter_mut()
            .find(|current| current.id == bot.id)
            .context("机器人已不存在")?;
        let id = bot.id.clone();
        *current = bot;
        Ok(id)
    }

    pub(crate) fn delete_definition(&mut self, bot_id: &str) -> Result<()> {
        ensure!(
            !self
                .conversations
                .iter()
                .flat_map(|room| &room.runs)
                .any(|run| run.bot_id == bot_id && run.status.is_running()),
            "请先结束此机器人的任务"
        );
        let index = self
            .bots
            .iter()
            .position(|bot| bot.id == bot_id)
            .context("机器人已不存在")?;
        self.bots.remove(index);
        Ok(())
    }

    pub(crate) fn create_conversation(&mut self, title: &str) -> Result<String> {
        let title = title.trim();
        let title = if title.is_empty() {
            DEFAULT_TITLE
        } else {
            title
        };
        validate_line(title, "会话标题", 256)?;

        let id = Uuid::new_v4().to_string();
        self.conversations.push(BotConversation {
            coordinator: self.default_coordinator.clone(),
            id: id.clone(),
            title: title.to_owned(),
            runs: Vec::new(),
            turns: Vec::new(),
            tasks: Vec::new(),
        });
        Ok(id)
    }

    #[cfg(test)]
    fn begin_run_on_profile(
        &mut self,
        conversation_id: &str,
        bot_id: &str,
        prompt: &str,
        profile: &ConnectionProfile,
    ) -> Result<BotInvocation> {
        self.begin_run_for_turn(conversation_id, bot_id, prompt, profile, None, None)
    }

    #[cfg(test)]
    fn begin_run_for_turn(
        &mut self,
        conversation_id: &str,
        bot_id: &str,
        prompt: &str,
        profile: &ConnectionProfile,
        turn_id: Option<&str>,
        model_override: Option<&str>,
    ) -> Result<BotInvocation> {
        self.begin_run(
            conversation_id,
            RunRequest {
                bot_id,
                prompt: Arc::from(prompt),
                profile: Some(profile),
                turn_id,
                task_id: None,
                model_override,
            },
        )
    }

    pub(crate) fn begin_task(
        &mut self,
        conversation_id: &str,
        task_id: &str,
        profile: Option<&ConnectionProfile>,
    ) -> Result<BotInvocation> {
        let room = self
            .conversations
            .iter()
            .find(|room| room.id == conversation_id)
            .context("会话已不存在")?;
        let task = room
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .cloned()
            .context("任务已不存在")?;
        ensure!(
            task.status == board::TaskStatus::Queued,
            "任务不在等待队列中"
        );
        room.ensure_live_turn(&task.turn_id)?;
        self.begin_run(
            conversation_id,
            RunRequest {
                bot_id: &task.bot_id,
                prompt: Arc::clone(&task.request),
                profile,
                turn_id: Some(&task.turn_id),
                task_id: Some(task_id),
                model_override: task.model.as_deref(),
            },
        )
    }

    fn begin_run(
        &mut self,
        conversation_id: &str,
        request: RunRequest<'_>,
    ) -> Result<BotInvocation> {
        let RunRequest {
            bot_id,
            prompt,
            profile,
            turn_id,
            task_id,
            model_override,
        } = request;
        validate_prompt(&prompt)?;

        let bot = self
            .bots
            .iter()
            .find(|bot| bot.id == bot_id)
            .context("机器人已不存在")?;
        bot.validate()?;
        let execution_scope = bot.binding_scope(profile)?;
        let model = model_override
            .map(str::trim)
            .filter(|model| !model.is_empty());
        let model = if task_id.is_none() {
            model.or_else(|| (!bot.default_model.is_empty()).then_some(bot.default_model.as_str()))
        } else {
            model
        };
        if let Some(model) = model {
            bot.cli.validate_model(model)?;
        }
        let conversation = self
            .conversations
            .iter_mut()
            .find(|room| room.id == conversation_id)
            .context("会话已不存在")?;
        let mut bot_runs = conversation
            .runs
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, run)| run.bot_id == bot_id);
        ensure!(
            !bot_runs.clone().any(|(_, run)| run.status.is_running()),
            "此机器人在当前会话中已有任务运行"
        );

        let resume = bot_runs
            .find(|(_, run)| {
                run.execution_scope == execution_scope && run.model.as_deref() == model
            })
            .and_then(|(index, run)| {
                if run.status != BotRunStatus::Succeeded {
                    return None;
                }
                let id = bot.cli.session_id(run.native_session_id()?)?;
                Some((index, id))
            });
        let run_id = Uuid::new_v4().to_string();
        let mut input = conversation.input(
            &prompt,
            &bot.description,
            turn_id,
            resume.as_ref().map(|(index, _)| *index),
        );
        if let Some(task_id) = task_id {
            let snapshot = conversation.launch_snapshot(turn_id, task_id, &run_id);
            let user_scope = conversation
                .turns
                .iter()
                .find(|turn| Some(turn.id.as_str()) == turn_id)
                .map(|turn| turn.prompt.as_str())
                .filter(|scope| *scope != prompt.as_ref());
            input = board::worker_input(&snapshot, &self.bots, bot, user_scope, input);
        }
        let invocation = bot.cli.invocation(
            bot.effective_executable(),
            resume.as_ref().map(|(_, id)| id.as_str()),
            model,
            input,
        )?;
        let (command, input, native) = if profile.is_some() {
            (
                invocation.remote_command(&bot.working_dir),
                invocation.input,
                None,
            )
        } else {
            (String::new(), Vec::new(), Some(invocation))
        };

        if conversation.runs.is_empty() && conversation.title == DEFAULT_TITLE {
            let title = prompt
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or(DEFAULT_TITLE);
            let title: String = title
                .chars()
                .filter(|ch| !ch.is_control())
                .take(36)
                .collect();
            if !title.trim().is_empty() {
                conversation.title = title;
            }
        }
        if let Some(task_id) = task_id {
            let task = conversation.task_mut(task_id).context("任务已不存在")?;
            task.run_id = Some(run_id.clone());
            task.status = board::TaskStatus::Running;
            task.model = model.map(str::to_owned);
        }
        conversation.runs.push(Arc::new(BotRun {
            id: run_id.clone(),
            bot_id: bot_id.to_owned(),
            bot_name: bot.name.clone(),
            turn_id: turn_id.map(str::to_owned),
            task_id: task_id.map(str::to_owned),
            model: model.map(str::to_owned),
            target: profile.map_or_else(
                || {
                    wsl::distribution(&bot.profile_id)
                        .map_or_else(|| "本机".into(), |d| format!("WSL · {d}"))
                },
                |profile| config::ssh_address(&profile.user, &profile.host, Some(profile.port)),
            ),
            working_dir: bot.working_dir.clone(),
            prompt,
            output: String::new(),
            diagnostics: String::new(),
            status: BotRunStatus::Running,
            started_at: config::sync_time(),
            finished_at: None,
            detail: None,
            execution_scope,
            session_id: None,
        }));
        Ok(BotInvocation {
            run_id,
            cli: bot.cli,
            command,
            input,
            native,
        })
    }

    pub(crate) fn run_mut(&mut self, conversation_id: &str, run_id: &str) -> Option<&mut BotRun> {
        self.conversations
            .iter_mut()
            .find(|room| room.id == conversation_id)?
            .runs
            .iter_mut()
            .find(|run| run.id == run_id)
            .map(Arc::make_mut)
    }

    pub(crate) fn finish_run(
        &mut self,
        conversation_id: &str,
        run_id: &str,
        status: BotRunStatus,
        detail: Option<String>,
    ) -> bool {
        let Some(run) = self.run_mut(conversation_id, run_id) else {
            return false;
        };
        if !run.status.is_running() || status.is_running() {
            return false;
        }
        run.status = status;
        run.detail = detail.map(|detail| excerpt_head(&detail, MAX_DIAGNOSTICS_BYTES).into_owned());
        run.finished_at = Some(config::sync_time());
        if let Some(id) = run.task_id.clone() {
            let detail = run.detail.clone();
            if let Some(task) = self
                .conversations
                .iter_mut()
                .find(|room| room.id == conversation_id)
                .and_then(|room| room.task_mut(&id))
                && task.run_id.as_deref() == Some(run_id)
                && task.status == board::TaskStatus::Running
            {
                task.finish(status.into(), detail);
            }
        }
        true
    }
}

fn validate_prompt(prompt: &str) -> Result<()> {
    ensure!(!prompt.trim().is_empty(), "请输入要分配的任务");
    ensure!(prompt.len() <= MAX_PROMPT_BYTES, "任务内容不能超过 64 KiB");
    ensure!(!prompt.contains('\0'), "任务内容含有无效字符");
    Ok(())
}

fn validate_line(value: &str, label: &str, max: usize) -> Result<()> {
    if value.trim().is_empty() {
        return Err(anyhow!("请填写{label}"));
    }
    ensure!(value.len() <= max, "{label}过长");
    ensure!(!value.chars().any(char::is_control), "{label}含有无效字符");
    Ok(())
}

pub(crate) fn shell_path(path: &str, directory: bool) -> String {
    if path == "~" {
        return "\"${HOME:?}\"".to_owned();
    }
    if let Some(path) = path.strip_prefix("~/") {
        return format!("\"${{HOME:?}}\"/{}", shell_quote(path));
    }
    if directory && !path.starts_with('/') {
        return shell_quote(&format!("./{path}"));
    }
    shell_quote(path)
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn excerpt_head(text: &str, limit: usize) -> std::borrow::Cow<'_, str> {
    if text.len() <= limit {
        return text.into();
    }
    let end = text.floor_char_boundary(limit - '…'.len_utf8());
    format!("{}…", &text[..end]).into()
}

fn excerpt_tail(text: &str, limit: usize) -> std::borrow::Cow<'_, str> {
    if text.len() <= limit {
        return text.into();
    }
    let start = text.ceil_char_boundary(text.len() - limit + '…'.len_utf8());
    format!("…{}", &text[start..]).into()
}

#[cfg(test)]
mod tests;
