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

pub(crate) mod avatar_image;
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
pub(crate) const DEFAULT_PROJECT_ID: &str = "default";

fn default_project_id() -> String {
    DEFAULT_PROJECT_ID.to_owned()
}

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
    pub bypass_permissions: bool,
}

impl CoordinatorChoice {
    pub(crate) fn profile_id(&self) -> String {
        self.distribution
            .as_ref()
            .map_or_else(|| LOCAL_PROFILE.to_owned(), |d| format!("wsl:{d}"))
    }

    pub(crate) fn label(&self) -> String {
        let cli = self.cli.map_or("自动", BotCli::label);
        match &self.distribution {
            Some(name) => format!("WSL · {name} · {cli}"),
            None => format!("本机 · {cli}"),
        }
    }

    fn validate(&self, profile: &str) -> Result<()> {
        ensure!(
            self.cli != Some(BotCli::Custom),
            "请选择支持主对话调度的 CLI。"
        );
        ensure!(
            !self.bypass_permissions || self.cli.is_some_and(BotCli::supports_coordinator_bypass),
            "请先选择支持 Bypass 的主助手 CLI。"
        );
        if let Some(distribution) = &self.distribution {
            ensure!(wsl::valid_name(distribution), "WSL 发行版名称无效。");
        }
        if !self.executable.is_empty() {
            validate_line(&self.executable, "CLI 程序路径", 4096)?;
            ensure!(
                self.cli.is_some() && is_absolute_for(profile, &self.executable),
                "请填写所选环境中的绝对路径。"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotProject {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) profile_id: String,
    pub(crate) working_dir: String,
    #[serde(default)]
    pub(crate) coordinator: CoordinatorChoice,
}

fn is_absolute_for(profile: &str, path: &str) -> bool {
    if profile == LOCAL_PROFILE {
        Path::new(path).is_absolute()
    } else {
        path.starts_with('/')
    }
}

fn same_project_directory(profile: &str, lhs: &str, rhs: &str) -> bool {
    if cfg!(windows) && profile == LOCAL_PROFILE {
        config::display_path(lhs).to_lowercase() == config::display_path(rhs).to_lowercase()
    } else {
        lhs == rhs
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotDefinition {
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) role: String,
    #[serde(default)]
    pub(crate) color: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "avatar_image::optional"
    )]
    pub(crate) avatar: Option<Arc<gpui_kit::Image>>,
    #[serde(default)]
    pub(crate) hidden: bool,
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
    #[serde(default)]
    pub(crate) bypass_permissions: bool,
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
        Ok(self.binding_digest(scope))
    }

    fn binding_digest(&self, mut scope: Vec<u8>) -> String {
        if self.bypass_permissions {
            // Preserve the scope of saved runs launched with default permissions.
            scope.extend_from_slice(b"\0bypass_permissions");
        }
        hex::encode(Sha256::digest(scope))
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
            return Ok(self.binding_digest(scope));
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
    #[serde(default)]
    pub(crate) activity: Vec<BotActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) board_snapshot_size: Option<BoardSnapshotSize>,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ActivityKind {
    #[default]
    Note,
    Command,
    File,
    Tool,
    Report,
    Handoff,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotActivity {
    #[serde(default)]
    pub(crate) kind: ActivityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) duration_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) running: Option<bool>,
    #[serde(skip)]
    source_id: Option<String>,
    pub(crate) at: u64,
    pub(crate) text: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct BoardSnapshotSize {
    pub(crate) tasks: usize,
    pub(crate) bytes: usize,
}

impl BotActivity {
    fn observed(kind: ActivityKind, text: String) -> Self {
        Self {
            kind,
            text,
            at: config::sync_time(),
            duration_seconds: None,
            running: None,
            source_id: None,
        }
    }
    fn append(entries: &mut Vec<Self>, entry: Self) {
        entries.push(entry);
        if entries.len() > 200 {
            entries.drain(..entries.len() - 200);
        }
    }
}

impl BotRun {
    pub(crate) fn cli_issue(&self) -> Option<&'static str> {
        if self.status != BotRunStatus::Failed {
            return None;
        }
        let detail = self.detail.as_deref().unwrap_or_default();
        let diagnostics = self.diagnostics.to_ascii_lowercase();
        let failure = detail.to_ascii_lowercase();
        if [
            "未登录",
            "请登录",
            "not logged in",
            "authentication needed",
            "authentication required",
            "status 401",
        ]
        .iter()
        .any(|hint| failure.contains(hint) || diagnostics.contains(hint))
        {
            Some("CLI 未登录")
        } else if detail.starts_with("找不到本机可执行文件")
            || detail.starts_with("无法启动本机 CLI")
            || matches!(detail, "CLI 退出码 126" | "CLI 退出码 127")
        {
            Some("CLI 不可用")
        } else {
            None
        }
    }

    pub(crate) fn native_session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub(crate) fn matches_binding(
        &self,
        bot: &BotDefinition,
        profile: Option<&ConnectionProfile>,
    ) -> Result<bool> {
        Ok(self.bot_id == bot.id
            && !self.execution_scope.is_empty()
            && self.execution_scope == bot.binding_scope(profile)?)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "StoredBotConversation")]
pub(crate) struct BotConversation {
    pub(crate) project_id: String,
    #[serde(default)]
    pub(crate) coordinator: CoordinatorChoice,
    #[serde(default)]
    pub(crate) instructions: String,
    #[serde(default)]
    pub(crate) working_dir: String,
    pub(crate) id: String,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) members: Vec<String>,
    #[serde(default)]
    pub(crate) direct_bot_id: Option<String>,
    #[serde(default)]
    pub(crate) pinned: bool,
    #[serde(default)]
    pub(crate) archived: bool,
    #[serde(default)]
    pub(crate) next_task_seq: u64,
    #[serde(default)]
    pub(crate) task_limits: HashMap<String, usize>,
    #[serde(default)]
    pub(crate) pending_delegations: Vec<board::PendingDelegation>,
    #[serde(default)]
    pub(crate) runs: Vec<Arc<BotRun>>,
    #[serde(default)]
    pub(crate) turns: Vec<Arc<conversation::MainTurn>>,
    #[serde(default)]
    pub(crate) tasks: Vec<Arc<board::BoardTask>>,
    #[serde(skip)]
    legacy_members_missing: bool,
}

#[derive(Deserialize)]
struct StoredBotConversation {
    #[serde(default = "default_project_id")]
    project_id: String,
    #[serde(default)]
    coordinator: CoordinatorChoice,
    #[serde(default)]
    instructions: String,
    #[serde(default)]
    working_dir: String,
    id: String,
    title: String,
    #[serde(default)]
    members: Option<Vec<String>>,
    #[serde(default)]
    direct_bot_id: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    next_task_seq: u64,
    #[serde(default)]
    task_limits: HashMap<String, usize>,
    #[serde(default)]
    pending_delegations: Vec<board::PendingDelegation>,
    #[serde(default)]
    runs: Vec<Arc<BotRun>>,
    #[serde(default)]
    turns: Vec<Arc<conversation::MainTurn>>,
    #[serde(default)]
    tasks: Vec<Arc<board::BoardTask>>,
}

impl From<StoredBotConversation> for BotConversation {
    fn from(stored: StoredBotConversation) -> Self {
        let legacy_members_missing = stored.members.is_none();
        Self {
            project_id: stored.project_id,
            coordinator: stored.coordinator,
            instructions: stored.instructions,
            working_dir: stored.working_dir,
            id: stored.id,
            title: stored.title,
            members: stored.members.unwrap_or_default(),
            direct_bot_id: stored.direct_bot_id,
            pinned: stored.pinned,
            archived: stored.archived,
            next_task_seq: stored.next_task_seq,
            task_limits: stored.task_limits,
            pending_delegations: stored.pending_delegations,
            runs: stored.runs,
            turns: stored.turns,
            tasks: stored.tasks,
            legacy_members_missing,
        }
    }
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct BotStore {
    pub(crate) projects: Vec<BotProject>,
    #[serde(
        default = "default_project_id",
        skip_serializing_if = "is_default_project"
    )]
    pub(crate) active_project_id: String,
    pub(crate) default_coordinator: CoordinatorChoice,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "avatar_image::optional"
    )]
    pub(crate) coordinator_avatar: Option<Arc<gpui_kit::Image>>,
    pub(crate) bots: Vec<BotDefinition>,
    pub(crate) conversations: Vec<BotConversation>,
    pub(crate) quick_hosts: Vec<ConnectionProfile>,
}

impl Default for BotStore {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            active_project_id: default_project_id(),
            default_coordinator: CoordinatorChoice::default(),
            coordinator_avatar: None,
            bots: Vec::new(),
            conversations: Vec::new(),
            quick_hosts: Vec::new(),
        }
    }
}

fn is_default_project(id: &str) -> bool {
    id == DEFAULT_PROJECT_ID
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
    pub(crate) fn project(&self, id: &str) -> Option<&BotProject> {
        self.projects.iter().find(|project| project.id == id)
    }

    pub(crate) fn create_project(
        &mut self,
        name: &str,
        profile_id: &str,
        working_dir: &str,
        mut coordinator: CoordinatorChoice,
    ) -> Result<String> {
        validate_line(profile_id, "运行位置", 1024)?;
        ensure!(
            !profile_id.starts_with("wsl:") || wsl::distribution(profile_id).is_some(),
            "WSL 发行版名称无效。"
        );
        validate_line(working_dir, "项目文件夹", 4096)?;
        ensure!(
            is_absolute_for(profile_id, working_dir),
            "请输入所选环境中的绝对文件夹路径。"
        );
        let local = profile_id == LOCAL_PROFILE;
        let working_dir = if local {
            let directory = fs::canonicalize(working_dir)
                .with_context(|| format!("无法访问本机项目文件夹：{working_dir}"))?;
            ensure!(directory.is_dir(), "本机项目路径不是文件夹：{working_dir}");
            directory
                .into_os_string()
                .into_string()
                .map_err(|_| anyhow!("本机项目文件夹路径不是 UTF-8"))?
        } else {
            let components = working_dir
                .split('/')
                .filter(|part| !matches!(*part, "" | "."))
                .collect::<Vec<_>>()
                .join("/");
            format!("/{components}")
        };
        ensure!(
            !self.projects.iter().any(|project| {
                project.profile_id == profile_id
                    && same_project_directory(profile_id, &project.working_dir, &working_dir)
            }),
            "此文件夹已创建项目。"
        );
        let name = name.trim();
        let name = if name.is_empty() {
            if local {
                Path::new(&working_dir)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&working_dir)
            } else {
                working_dir
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("/")
            }
        } else {
            name
        };
        validate_line(name, "项目名称", 256)?;
        coordinator.distribution = wsl::distribution(profile_id).map(str::to_owned);
        coordinator.validate(profile_id)?;
        let id = Uuid::new_v4().to_string();
        self.projects.push(BotProject {
            id: id.clone(),
            name: name.to_owned(),
            profile_id: profile_id.to_owned(),
            working_dir,
            coordinator,
        });
        Ok(id)
    }

    pub(crate) fn select_project(&mut self, id: &str) -> Result<()> {
        ensure!(
            is_default_project(id) || self.project(id).is_some(),
            "项目已不存在。"
        );
        self.active_project_id = id.to_owned();
        Ok(())
    }

    pub(crate) fn choose_project_coordinator(
        &mut self,
        project_id: &str,
        mut choice: CoordinatorChoice,
    ) -> Result<()> {
        if is_default_project(project_id) {
            return self.choose_coordinator(None, choice);
        }
        let project = self
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
            .context("项目已不存在。")?;
        choice.distribution = wsl::distribution(&project.profile_id).map(str::to_owned);
        choice.validate(&project.profile_id)?;
        project.coordinator = choice;
        Ok(())
    }

    pub(crate) fn choose_coordinator(
        &mut self,
        room: Option<&str>,
        mut choice: CoordinatorChoice,
    ) -> Result<()> {
        if let Some(id) = room {
            let index = self
                .conversations
                .iter()
                .position(|r| r.id == id)
                .context("会话已不存在。")?;
            let project_id = &self.conversations[index].project_id;
            if !is_default_project(project_id) {
                let project = self.project(project_id).context("会话所属项目已不存在。")?;
                choice.distribution = wsl::distribution(&project.profile_id).map(str::to_owned);
                choice.validate(&project.profile_id)?;
                self.conversations[index].coordinator = choice;
                return Ok(());
            }
            choice.validate(&choice.profile_id())?;
            let thread = &mut self.conversations[index];
            if thread.coordinator.distribution != choice.distribution {
                thread.working_dir.clear();
            }
            thread.coordinator = choice.clone();
            // Room-specific permission changes must not elevate new conversations.
            choice.bypass_permissions = self.default_coordinator.bypass_permissions
                && self.default_coordinator.cli == choice.cli
                && self.default_coordinator.distribution == choice.distribution
                && self.default_coordinator.executable == choice.executable;
        } else {
            choice.validate(&choice.profile_id())?;
        }
        self.default_coordinator = choice;
        Ok(())
    }

    // The terminal-mode badge is visible before anyone opens Bot. Load only task
    // states, without allocating run output, taking the writer lease or starting workers.
    pub(crate) fn saved_waiting_count() -> Result<usize> {
        #[derive(Deserialize)]
        struct Index {
            #[serde(default)]
            conversations: Vec<Room>,
        }
        #[derive(Deserialize)]
        struct Room {
            #[serde(default)]
            tasks: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            status: board::TaskStatus,
        }
        let path = config::settings_path()?.with_file_name(STATE_FILE);
        let file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let index: Index = serde_json::from_reader(std::io::BufReader::new(file))?;
        Ok(index
            .conversations
            .into_iter()
            .flat_map(|r| r.tasks)
            .filter(|t| t.status == board::TaskStatus::WaitingUser)
            .count())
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
        if !is_default_project(&store.active_project_id)
            && store.project(&store.active_project_id).is_none()
        {
            store.active_project_id = default_project_id();
        }
        let legacy_members: Vec<_> = store.bots.iter().map(|bot| bot.id.clone()).collect();
        let interrupted_detail = "CapTerm 已重新启动，远端任务状态未知。";
        for room in &mut store.conversations {
            if room.legacy_members_missing {
                room.members = legacy_members.clone();
                room.legacy_members_missing = false;
            }
            room.migrate_tasks();
            let mut task_activity: HashMap<String, Vec<BotActivity>> = HashMap::new();
            for run in &mut room.runs {
                let run = Arc::make_mut(run);
                if let Some(id) = &run.task_id {
                    let events = task_activity.entry(id.clone()).or_default();
                    events.append(&mut run.activity);
                    if events.len() > 200 {
                        events.drain(..events.len() - 200);
                    }
                }
            }
            for run in room.runs.iter_mut().rev() {
                let run = Arc::make_mut(run);
                if let Some(events) = run.task_id.as_ref().and_then(|id| task_activity.remove(id)) {
                    run.activity = events;
                }
            }
            let requests: HashMap<_, _> = room
                .tasks
                .iter()
                .map(|task| (task.id.as_str(), &task.request))
                .collect();
            for run in &mut room.runs {
                let run = Arc::make_mut(run);
                if run.activity.len() > 200 {
                    run.activity.drain(..run.activity.len() - 200);
                }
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
        bot.role = bot.role.trim().to_owned();
        ensure!(
            bot.role.len() <= 256 && !bot.role.chars().any(char::is_control),
            "助手角色无效"
        );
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
        ensure!(
            !self
                .conversations
                .iter()
                .flat_map(|room| &room.tasks)
                .any(|task| task.bot_id == bot_id
                    && matches!(
                        task.status,
                        board::TaskStatus::Queued
                            | board::TaskStatus::Running
                            | board::TaskStatus::WaitingUser
                    )),
            "请先停止或改派此助手尚未结束的任务"
        );
        ensure!(
            !self
                .conversations
                .iter()
                .flat_map(|room| &room.pending_delegations)
                .any(|pending| pending.bot_id == bot_id),
            "请先处理等待批准的派工"
        );
        let index = self
            .bots
            .iter()
            .position(|bot| bot.id == bot_id)
            .context("机器人已不存在")?;
        self.bots.remove(index);
        for room in &mut self.conversations {
            room.members.retain(|member| member != bot_id);
            if room.direct_bot_id.as_deref() == Some(bot_id) {
                room.direct_bot_id = None;
            }
        }
        Ok(())
    }

    pub(crate) fn configure_conversation(
        &mut self,
        id: &str,
        instructions: String,
        working_dir: String,
    ) -> Result<()> {
        ensure!(
            instructions.len() <= 64 * 1024,
            "默认提示词不能超过 64 KiB。"
        );
        ensure!(!instructions.contains('\0'), "默认提示词含有无效字符。");
        ensure!(working_dir.len() <= 4096, "工作目录过长。");
        ensure!(
            !working_dir.chars().any(char::is_control),
            "工作目录不能包含控制字符。"
        );
        let index = self
            .conversations
            .iter()
            .position(|room| room.id == id)
            .context("会话已不存在")?;
        let room = &self.conversations[index];
        let working_dir = if is_default_project(&room.project_id) {
            ensure!(
                working_dir.is_empty()
                    || is_absolute_for(&room.coordinator.profile_id(), &working_dir),
                "请输入当前运行环境中的绝对路径。"
            );
            working_dir
        } else {
            let project = self
                .project(&room.project_id)
                .context("会话所属项目已不存在。")?;
            ensure!(
                working_dir.is_empty() || working_dir == project.working_dir,
                "请使用项目文件夹。"
            );
            project.working_dir.clone()
        };
        let room = &mut self.conversations[index];
        room.working_dir = working_dir;
        room.instructions = instructions;
        Ok(())
    }

    pub(crate) fn default_conversation_members(&self) -> Vec<String> {
        self.bots.iter().map(|bot| bot.id.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn create_conversation(&mut self, title: &str) -> Result<String> {
        self.create_conversation_in_project(DEFAULT_PROJECT_ID, title)
    }

    pub(crate) fn create_conversation_in_project(
        &mut self,
        project_id: &str,
        title: &str,
    ) -> Result<String> {
        let title = title.trim();
        let title = if title.is_empty() {
            DEFAULT_TITLE
        } else {
            title
        };
        validate_line(title, "会话标题", 256)?;

        let (coordinator, working_dir) = if is_default_project(project_id) {
            (self.default_coordinator.clone(), String::new())
        } else {
            let project = self.project(project_id).context("项目已不存在。")?;
            (project.coordinator.clone(), project.working_dir.clone())
        };

        let id = Uuid::new_v4().to_string();
        self.conversations.push(BotConversation {
            project_id: project_id.to_owned(),
            coordinator,
            instructions: String::new(),
            working_dir,
            id: id.clone(),
            title: title.to_owned(),
            members: self.default_conversation_members(),
            direct_bot_id: None,
            pinned: false,
            archived: false,
            next_task_seq: 1,
            task_limits: HashMap::new(),
            pending_delegations: Vec::new(),
            legacy_members_missing: false,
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
        ensure!(room.dependencies_ready(&task), "任务仍在等待依赖完成");
        room.ensure_live_turn(&task.turn_id)?;
        self.begin_run(
            conversation_id,
            RunRequest {
                bot_id: &task.bot_id,
                prompt: task
                    .continuation
                    .as_deref()
                    .map(Arc::from)
                    .unwrap_or_else(|| Arc::clone(&task.request)),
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
            !bot_runs.clone().any(|(_, run)| run.status.is_running()
                && (task_id.is_none()
                    || run.task_id.is_none()
                    || run.task_id.as_deref() == task_id)),
            "该任务的原生会话正在运行。"
        );

        let continuation_run = task_id
            .and_then(|id| conversation.task(id))
            .filter(|task| task.continuation.is_some())
            .and_then(|task| task.run_id.as_deref());
        let fresh_retry = task_id
            .and_then(|id| conversation.task(id))
            .is_some_and(|task| {
                task.fresh_retry
                    || task
                        .question
                        .as_ref()
                        .is_some_and(|question| question.system && question.answer.is_some())
            })
            && continuation_run.is_none();
        let resume = bot_runs
            .find(|(_, run)| {
                !fresh_retry
                    && (task_id.is_none() || continuation_run.is_some())
                    && run.execution_scope == execution_scope
                    && run.model.as_deref() == model
                    && continuation_run.is_none_or(|id| run.id == id)
            })
            .and_then(|(index, run)| {
                if continuation_run.is_none() && run.status != BotRunStatus::Succeeded {
                    return None;
                }
                let id = bot.cli.session_id(run.native_session_id()?)?;
                Some((index, id))
            });
        ensure!(
            continuation_run.is_none() || resume.is_some(),
            "无法恢复该任务的原生会话，请检查 CLI、工作目录和模型是否改变"
        );
        let run_id = Uuid::new_v4().to_string();
        let mut input = conversation.input(
            &prompt,
            &bot.description,
            turn_id,
            resume.as_ref().map(|(index, _)| *index),
        );
        let board_snapshot_size = if let Some(task_id) = task_id {
            let snapshot = conversation.launch_snapshot(turn_id, task_id, &run_id);
            let user_scope = conversation
                .turns
                .iter()
                .find(|turn| Some(turn.id.as_str()) == turn_id)
                .map(|turn| turn.prompt.as_str())
                .filter(|scope| *scope != prompt.as_ref());
            let peers: Vec<_> = self
                .bots
                .iter()
                .filter(|peer| conversation.members.contains(&peer.id))
                .cloned()
                .collect();
            input = board::worker_input(&snapshot, &peers, bot, user_scope, input);
            Some(BoardSnapshotSize {
                tasks: snapshot.lines().count().saturating_sub(1),
                bytes: snapshot.len(),
            })
        } else {
            None
        };
        let invocation = bot.cli.invocation(
            bot.effective_executable(),
            resume.as_ref().map(|(_, id)| id.as_str()),
            model,
            bot.bypass_permissions,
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
            task.continuation = None;
            task.fresh_retry = false;
            task.model = model.map(str::to_owned);
        }
        let mut activity = Vec::new();
        if let Some(task_id) = task_id {
            for prior in conversation
                .runs
                .iter_mut()
                .filter(|run| run.task_id.as_deref() == Some(task_id))
            {
                activity.append(&mut Arc::make_mut(prior).activity);
            }
            if activity.len() > 200 {
                activity.drain(..activity.len() - 200);
            }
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
            activity,
            board_snapshot_size,
            status: BotRunStatus::Running,
            started_at: config::sync_time(),
            finished_at: None,
            detail: None,
            execution_scope,
            session_id: resume.as_ref().map(|(_, id)| id.clone()),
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
        for entry in &mut run.activity {
            if entry.running == Some(true) {
                entry.running = Some(false);
            }
            entry.source_id = None;
        }
        run.detail = detail.map(|detail| excerpt_head(&detail, MAX_DIAGNOSTICS_BYTES).into_owned());
        run.finished_at = Some(config::sync_time());
        if let Some(id) = run.task_id.clone() {
            let detail = run.detail.clone();
            if let Some(conversation) = self
                .conversations
                .iter_mut()
                .find(|room| room.id == conversation_id)
            {
                if status != BotRunStatus::Succeeded {
                    conversation
                        .pending_delegations
                        .retain(|pending| pending.run_id != run_id);
                }
                if let Some(task) = conversation.task_mut(&id)
                    && task.run_id.as_deref() == Some(run_id)
                    && task.status == board::TaskStatus::Running
                {
                    let interrupted = status == BotRunStatus::Interrupted;
                    let event = interrupted.then(|| {
                        (
                            task.turn_id.clone(),
                            format!(
                                "{} · #{} 已中断",
                                detail.as_deref().unwrap_or("执行连接中断"),
                                task.seq
                            ),
                        )
                    });
                    if status == BotRunStatus::Succeeded
                        && task.question.as_ref().is_some_and(|q| q.answer.is_none())
                    {
                        task.status = board::TaskStatus::WaitingUser;
                        task.detail = None;
                    } else {
                        if task.question.as_ref().is_some_and(|q| q.limit_approval) {
                            task.clear_question();
                        }
                        task.finish(status.into(), detail);
                    }
                    if let Some((turn_id, message)) = event
                        && let Some(turn) = conversation.turn_mut(&turn_id)
                    {
                        turn.record_event(message, Some(id));
                    }
                }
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

pub(crate) fn shell_quote(value: &str) -> String {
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
