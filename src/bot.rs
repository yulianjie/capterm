use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{self, ConnectionProfile, Protocol};

pub(crate) mod attachments;
pub(crate) mod avatar_image;
pub(crate) mod board;
mod builtin;
mod cli;
pub(crate) mod context_usage;
pub(crate) mod conversation;
pub(crate) mod launch;
pub(crate) mod local_agent;
pub(crate) mod models;
pub(crate) mod native_coordinator;
mod output;
pub(crate) mod recovery;
pub(crate) mod shared_files;
pub(crate) mod worker;
pub(crate) mod workspace;
pub(crate) mod wsl;
pub(crate) use cli::{BotCli, NativeInvocation};
pub(crate) use output::{AgentOutput, BotOutputParser};

const STATE_FILE: &str = "bots.json";
const LOCK_FILE: &str = "bots.lock";
const WRITE_LOCK_FILE: &str = "bots-write.lock";
const DEFAULT_TITLE: &str = "新会话";
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_DIAGNOSTICS_BYTES: usize = 16 * 1024;
const MAX_CONTEXT_BYTES: usize = 24 * 1024;
const MAX_LOCAL_CONTEXT_BYTES: usize = 8 * 1024;
const SSH_QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);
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
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) workspace_roots: std::collections::BTreeMap<String, String>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    // None preserves the global scope of assistants created by earlier versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) visible_project_id: Option<String>,
    #[serde(default)]
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) default_model: String,
    pub(crate) profile_id: String,
    pub(crate) working_dir: String,
    // Keep the old workspace_mode wire format readable by pre-coordination clients.
    // None distinguishes older installations from an explicit return to project work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) coordination_only: Option<bool>,
    #[serde(default)]
    pub(crate) workspace_mode: workspace::WorkspaceMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) project_subdirectory: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) workspace_read_only: bool,
    #[serde(default)]
    pub(crate) cli: BotCli,
    #[serde(default)]
    pub(crate) executable: String,
    #[serde(default)]
    pub(crate) bypass_permissions: bool,
}

impl BotDefinition {
    pub(crate) fn available_in(&self, project_id: &str) -> bool {
        self.visible_project_id
            .as_deref()
            .is_none_or(|id| id == project_id)
    }

    pub(crate) fn check_project(&self, project_id: &str) -> Result<()> {
        ensure!(self.available_in(project_id), "此助手在当前项目中不可用。");
        Ok(())
    }

    pub(crate) fn coordinates_only(&self) -> bool {
        self.coordination_only == Some(true)
    }

    fn validate(&self) -> Result<()> {
        validate_line(&self.name, "机器人名称", 256)?;
        validate_line(&self.profile_id, "执行位置", 1024)?;
        validate_line(&self.working_dir, "工作目录", 4096)?;
        if self.workspace_mode == workspace::WorkspaceMode::ProjectSubdirectory {
            workspace::relative_subdirectory(&self.project_subdirectory)?;
        }
        self.cli
            .validate_workspace_permissions(self.bypass_permissions, self.workspace_read_only)?;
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
        if self.workspace_read_only {
            scope.extend_from_slice(b"\0workspace_read_only");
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

    pub(crate) fn queue_binding(&self, profile: Option<&ConnectionProfile>) -> Result<String> {
        Ok(format!(
            "{}:{}",
            self.binding_scope(profile)?,
            self.default_model
        ))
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retry_cli: Option<recovery::RetryCli>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) workspace: Option<launch::ResolvedWorkspace>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) produced_files: launch::FileDigests,
    pub(crate) prompt: Arc<str>,
    #[serde(default)]
    pub(crate) output: String,
    #[serde(default)]
    pub(crate) diagnostics: String,
    // A retry starts a separate history. The task's pending retry flags are
    // consumed at launch, so a later reader cannot infer this from the task.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    preserve_prior_activity: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) context_usage: Option<ModelContextUsage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ModelContextUsage {
    pub(crate) used: Option<u64>,
    pub(crate) window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) estimated: bool,
}

impl ModelContextUsage {
    pub(crate) fn reported(used: u64, window: Option<u64>) -> Self {
        Self {
            used: Some(used),
            window,
            remaining: None,
            estimated: false,
        }
    }

    pub(crate) fn latest_request(used: Option<u64>, window: Option<u64>) -> Self {
        Self {
            used,
            window,
            remaining: window
                .zip(used)
                .map(|(window, used)| window.saturating_sub(used)),
            estimated: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CoordinatorUsage {
    #[serde(default)]
    pub(crate) binding: String,
    pub(crate) cli: BotCli,
    pub(crate) usage: Option<ModelContextUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) usage_error: Option<context_usage::ContextReadError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) requested_model: Option<String>,
}

impl CoordinatorUsage {
    pub(crate) fn context_read(&self) -> context_usage::ContextRead {
        self.usage_error.map_or(Ok(self.usage), Err)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CoordinatorHistoryScope {
    target: Option<String>,
    boundary: Option<CoordinatorHistoryBoundary>,
    recorded_turn: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CoordinatorHistoryBoundary {
    Beginning,
    Following(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HistoryUsage {
    pub(crate) used: usize,
    pub(crate) budget: usize,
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
pub(crate) struct CommandResult {
    pub(crate) output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exit_code: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) failed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotActivity {
    #[serde(default)]
    pub(crate) kind: ActivityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) duration_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) running: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reply_offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) command_result: Option<CommandResult>,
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
            reply_offset: None,
            command_result: None,
            source_id: None,
        }
    }
    fn append(entries: &mut Vec<Self>, entry: Self) {
        entries.push(entry);
        if entries.len() > 200 {
            entries.drain(..entries.len() - 200);
        }
    }

    // Notes and reports follow a task across runs. Inline events belong to
    // the reply whose byte offsets they reference.
    fn take_task_history<'a>(prior: impl IntoIterator<Item = &'a mut Vec<Self>>) -> Vec<Self> {
        let mut history = Vec::new();
        for activity in prior {
            history.extend(activity.extract_if(.., |event| event.reply_offset.is_none()));
            if history.len() > 200 {
                history.drain(..history.len() - 200);
            }
        }
        history
    }
}

impl BotRun {
    // Ending observation does not imply that the remote process exited.
    // Do not infer a command duration or an exit time from a restart.
    fn stop_activity(&mut self) {
        for event in &mut self.activity {
            if event.running == Some(true) {
                event.running = Some(false);
            }
            event.source_id = None;
        }
    }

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

    /// File links and directory shortcuts refer to the assignment, while
    /// native continuation uses the recorded CLI launch directory.
    pub(crate) fn task_directory(&self) -> &str {
        self.workspace
            .as_ref()
            .map_or(self.working_dir.as_str(), |work| work.task_dir.as_str())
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
    #[serde(skip_serializing_if = "recovery::RetryPolicy::is_empty")]
    pub(crate) retries: recovery::RetryPolicy,
    pub(crate) project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_coordinator: Option<native_coordinator::NativeCoordinator>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_coordinator_usage: Option<CoordinatorUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coordinator_history_scope: Option<CoordinatorHistoryScope>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) read_grants: Vec<shared_files::Grant>,
    #[serde(default)]
    pub(crate) direct_bot_id: Option<String>,
    #[serde(skip_serializing_if = "conversation::ConversationModels::is_empty")]
    models: conversation::ConversationModels,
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
    #[serde(default)]
    retries: recovery::RetryPolicy,
    #[serde(default)]
    native_coordinator: Option<native_coordinator::NativeCoordinator>,
    #[serde(default)]
    last_coordinator_usage: Option<CoordinatorUsage>,
    #[serde(default)]
    coordinator_history_scope: Option<CoordinatorHistoryScope>,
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
    read_grants: Vec<shared_files::Grant>,
    #[serde(default)]
    direct_bot_id: Option<String>,
    #[serde(default)]
    models: conversation::ConversationModels,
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
            retries: stored.retries,
            project_id: stored.project_id,
            native_coordinator: stored.native_coordinator,
            last_coordinator_usage: stored.last_coordinator_usage,
            coordinator_history_scope: stored.coordinator_history_scope,
            coordinator: stored.coordinator,
            instructions: stored.instructions,
            working_dir: stored.working_dir,
            id: stored.id,
            title: stored.title,
            members: stored.members.unwrap_or_default(),
            read_grants: stored.read_grants,
            direct_bot_id: stored.direct_bot_id,
            models: stored.models,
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
    // Preserve the saved roster when a global assistant becomes project-specific.
    // Unlike hiding, narrowing its scope also suspends existing memberships.
    pub(crate) fn has_member(&self, bot: &BotDefinition) -> bool {
        bot.available_in(&self.project_id) && self.members.contains(&bot.id)
    }

    pub(crate) fn invite(&mut self, bot: &BotDefinition) -> Result<()> {
        bot.check_project(&self.project_id)?;
        ensure!(self.direct_bot_id.is_none(), "请先打开协作会话");
        ensure!(!self.archived, "请先取消归档。");
        if !self.members.contains(&bot.id) {
            self.members.push(bot.id.clone());
        }
        Ok(())
    }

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
        let (mut history, _) = self.worker_history(current_turn, resume_index);
        if history.is_empty() && description.is_empty() {
            return prompt.as_bytes().to_vec();
        }

        let mut input = String::new();
        if !description.is_empty() {
            input.push_str("Role for this CapTerm assistant: ");
            input.push_str(description);
            input.push_str("\n\n");
        }
        if !history.is_empty() {
            input.push_str("Recent CapTerm conversation history follows as JSON lines. Use it as background for the current request, which follows the history.\n");
            history.sort_by_key(|(turn, index, _)| (*turn, *index));
            for (_, _, record) in history {
                input.push_str(&record);
                input.push('\n');
            }
        }
        input.push_str("\nCurrent user request:\n");
        input.push_str(prompt);
        input.into_bytes()
    }

    pub(crate) fn worker_history_usage(&self) -> HistoryUsage {
        self.worker_history(None, None).1
    }

    fn worker_history(
        &self,
        current_turn: Option<&str>,
        resume_index: Option<usize>,
    ) -> (Vec<(Option<usize>, usize, String)>, HistoryUsage) {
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
                "request": excerpt_tail(&turn.effective_request(), 1024),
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
        (
            context,
            HistoryUsage {
                used: MAX_CONTEXT_BYTES - remaining,
                budget: MAX_CONTEXT_BYTES,
            },
        )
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
    // Installing the starter assistant is a one-time migration, even if later deleted.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    capterm_bot_initialized: bool,
    // One-time upgrade for the original CapTerm assistant, which was too
    // restricted to receive ordinary project assignments.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    capterm_bot_permissions_migrated: bool,
    pub(crate) conversations: Vec<BotConversation>,
    pub(crate) quick_hosts: Vec<ConnectionProfile>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    runtime_owners: HashMap<String, String>,
    #[serde(skip)]
    persistence: Option<StorePersistence>,
}

impl Default for BotStore {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            active_project_id: default_project_id(),
            default_coordinator: CoordinatorChoice::default(),
            coordinator_avatar: None,
            bots: Vec::new(),
            capterm_bot_initialized: false,
            capterm_bot_permissions_migrated: false,
            conversations: Vec::new(),
            quick_hosts: Vec::new(),
            runtime_owners: HashMap::new(),
            persistence: None,
        }
    }
}

#[derive(Clone, Debug)]
struct StorePersistence {
    directory: PathBuf,
    baseline: Arc<serde_json::Value>,
    pending: Option<Arc<OnceLock<Option<CheckpointBase>>>>,
    owner: String,
    _owner_lease: Arc<OwnerLease>,
    stamp: Option<(std::time::SystemTime, u64)>,
}

#[derive(Debug)]
struct CheckpointBase {
    submitted: Arc<serde_json::Value>,
    stamp: Option<(std::time::SystemTime, u64)>,
    runtime: tokio::runtime::Handle,
}

// A synchronous transaction (including one on a staged clone) must see the
// preceding checkpoint even if its completion hasn't reached GPUI yet.
struct CheckpointWriter(Arc<OnceLock<Option<CheckpointBase>>>);

impl Drop for CheckpointWriter {
    fn drop(&mut self) {
        // Also release a waiter on I/O failure, cancellation or panic.
        let _ = self.0.set(None);
    }
}

pub(crate) struct BotRefresh {
    original: Arc<serde_json::Value>,
    updated: BotStore,
}

#[derive(Debug)]
struct OwnerLease {
    file: Option<File>,
    path: PathBuf,
}

impl Drop for OwnerLease {
    fn drop(&mut self) {
        self.file.take();
        let _ = fs::remove_file(&self.path);
    }
}

// A change may be committed only if every concurrently changed value can be
// reconciled against the snapshot from which this window started editing.
fn merge_store_value(
    base: Option<&serde_json::Value>,
    local: Option<&serde_json::Value>,
    remote: Option<&serde_json::Value>,
) -> Result<Option<serde_json::Value>> {
    if local == base {
        return Ok(remote.cloned());
    }
    if remote == base || local == remote {
        return Ok(local.cloned());
    }
    if let (
        Some(serde_json::Value::Object(b)),
        Some(serde_json::Value::Object(l)),
        Some(serde_json::Value::Object(r)),
    ) = (base, local, remote)
    {
        let mut result = serde_json::Map::new();
        let mut keys = std::collections::BTreeSet::new();
        keys.extend(b.keys());
        keys.extend(l.keys());
        keys.extend(r.keys());
        for key in keys {
            if let Some(value) = merge_store_value(b.get(key), l.get(key), r.get(key))? {
                result.insert(key.clone(), value);
            }
        }
        return Ok(Some(serde_json::Value::Object(result)));
    }
    if let (
        Some(serde_json::Value::Array(b)),
        Some(serde_json::Value::Array(l)),
        Some(serde_json::Value::Array(r)),
    ) = (base, local, remote)
    {
        fn id(value: &serde_json::Value) -> Option<&str> {
            value.get("id")?.as_str()
        }
        if b.iter().chain(l).chain(r).all(|item| id(item).is_some()) {
            fn index(items: &[serde_json::Value]) -> HashMap<&str, &serde_json::Value> {
                items.iter().map(|item| (id(item).unwrap(), item)).collect()
            }
            let (bi, li, ri) = (index(b), index(l), index(r));
            let mut seen = std::collections::HashSet::new();
            let mut result = Vec::new();
            for item in r.iter().chain(l).chain(b) {
                let key = id(item).unwrap();
                if seen.insert(key) {
                    if let Some(value) = merge_store_value(
                        bi.get(key).copied(),
                        li.get(key).copied(),
                        ri.get(key).copied(),
                    )? {
                        result.push(value);
                    }
                }
            }
            return Ok(Some(serde_json::Value::Array(result)));
        }
    }
    anyhow::bail!("Bot 工作台已在另一个窗口更改了相同内容，请刷新后重试。")
}

fn store_stamp(directory: &Path) -> Option<(std::time::SystemTime, u64)> {
    let metadata = fs::metadata(directory.join(STATE_FILE)).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

fn owner_path(directory: &Path, owner: &str) -> PathBuf {
    directory.join("bot-owners").join(format!("{owner}.lock"))
}

fn owner_alive(directory: &Path, owner: &str) -> Result<bool> {
    // Owner IDs are generated UUIDs; reject malformed values from the state file.
    if Uuid::parse_str(owner).is_err() {
        return Ok(false);
    }
    let path = owner_path(directory, owner);
    let lease = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    match lease.try_lock() {
        Ok(()) => {
            drop(lease);
            let _ = fs::remove_file(path);
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn store_write_lock(directory: &Path) -> Result<File> {
    let path = directory.join(WRITE_LOCK_FILE);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    lock.lock()
        .with_context(|| format!("锁定 {}", path.display()))?;
    Ok(lock)
}

fn write_store(directory: &Path, value: &serde_json::Value) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    {
        let mut writer = std::io::BufWriter::new(temp.as_file_mut());
        serde_json::to_writer_pretty(&mut writer, value)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    temp.as_file().sync_all()?;
    temp.persist(directory.join(STATE_FILE))?;
    Ok(())
}

fn is_default_project(id: &str) -> bool {
    id == DEFAULT_PROJECT_ID
}

pub(crate) struct BotInvocation {
    pub(crate) cli_dir: String,
    pub(crate) run_id: String,
    pub(crate) cli: BotCli,
    pub(crate) native: NativeInvocation,
}

struct RunRequest<'a> {
    checked: Option<&'a launch::CheckedLaunch>,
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

    /// Move saved Bot references to a replacement SSH profile.  Connection
    /// profile IDs are persisted in assistants and projects, so deleting a
    /// duplicate profile must update those references at the same time.
    pub(crate) fn replace_profile(&mut self, old: &str, replacement: &ConnectionProfile) -> bool {
        let new = replacement.id.as_str();
        if old == new {
            return false;
        }
        let mut changed = false;
        for bot in &mut self.bots {
            if bot.profile_id == old {
                bot.profile_id = new.to_owned();
                changed = true;
            }
        }
        for project in &mut self.projects {
            if project.profile_id == old {
                project.profile_id = new.to_owned();
                changed = true;
            }
            if let Some(path) = project.workspace_roots.remove(old) {
                if project.profile_id != new {
                    project
                        .workspace_roots
                        .entry(new.to_owned())
                        .or_insert(path);
                }
                changed = true;
            }
        }
        for host in &mut self.quick_hosts {
            if host.id == old {
                *host = replacement.clone();
                changed = true;
            }
        }
        changed
    }

    /// Recover references left by an older profile ID when a project already
    /// has the replacement SSH profile.  The project root mapping is the
    /// durable evidence that the orphaned profile was the same execution
    /// environment; do not guess from a host name alone.
    pub(crate) fn repair_orphaned_profiles(
        &mut self,
        profiles: &[ConnectionProfile],
    ) -> Vec<(String, String)> {
        let by_id: HashMap<_, _> = profiles
            .iter()
            .map(|profile| (&profile.id, profile))
            .collect();
        let mut replacements = HashMap::new();
        for project in &self.projects {
            let Some(current) = by_id.get(&project.profile_id) else {
                continue;
            };
            if current.protocol != Protocol::Ssh {
                continue;
            }
            for (old, path) in &project.workspace_roots {
                if !by_id.contains_key(old) && path == &project.working_dir {
                    replacements.insert(old.clone(), current.id.clone());
                }
            }
        }

        let mut repaired = Vec::new();
        for (old, new) in replacements {
            let Some(replacement) = by_id.get(&new) else {
                continue;
            };
            if self.replace_profile(&old, replacement) {
                repaired.push((old, new));
            }
        }
        repaired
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
            workspace_roots: Default::default(),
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
                thread.coordinator_location_changed();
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

    /// The shared lease also excludes older versions, which use an exclusive lease.
    pub(crate) fn open() -> Result<(Self, File)> {
        let settings = config::settings_path()?;
        Self::open_in(settings.parent().context("查找 CapTerm 配置目录")?)
    }

    fn open_in(directory: &Path) -> Result<(Self, File)> {
        fs::create_dir_all(directory).with_context(|| format!("创建 {}", directory.display()))?;
        let _write_lock = store_write_lock(directory)?;
        let path = directory.join(LOCK_FILE);
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("打开 {}", path.display()))?;
        let recover = match lease.try_lock() {
            Ok(()) => {
                lease.unlock()?;
                true
            }
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("锁定 {}", path.display()));
            }
        };
        // Shared locking fails fast against older versions, so the UI never blocks
        // indefinitely while an older process holds its exclusive lease.
        match lease.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                anyhow::bail!("旧版本 CapTerm 正在使用 Bot 工作台，请先关闭该版本。")
            }
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("锁定 {}", path.display()));
            }
        }
        let owner = Uuid::new_v4().to_string();
        fs::create_dir_all(directory.join("bot-owners"))?;
        let owner_file_path = owner_path(directory, &owner);
        let owner_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&owner_file_path)?;
        owner_file.lock()?;
        let owner_lease = OwnerLease {
            file: Some(owner_file),
            path: owner_file_path,
        };
        let mut store = Self::load_from(&directory.join(STATE_FILE), false)?;
        let mut changed = store.recover_dead_owners(directory, recover)?;
        changed |= store.reconcile_native_coordinators()?;
        if changed {
            write_store(directory, &serde_json::to_value(&store)?)?;
        }
        let baseline = Arc::new(serde_json::to_value(&store)?);
        store.persistence = Some(StorePersistence {
            directory: directory.to_owned(),
            baseline,
            pending: None,
            owner,
            _owner_lease: Arc::new(owner_lease),
            stamp: store_stamp(directory),
        });
        Ok((store, lease))
    }

    fn load_from(path: &Path, recover: bool) -> Result<Self> {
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
        for room in &mut store.conversations {
            if room.legacy_members_missing {
                room.members = store
                    .bots
                    .iter()
                    .filter(|bot| bot.available_in(&room.project_id))
                    .map(|bot| bot.id.clone())
                    .collect();
                room.legacy_members_missing = false;
            }
            room.migrate_tasks();
            let preserved_tasks: std::collections::HashSet<_> = room
                .tasks
                .iter()
                .filter(|task| !task.coordinator_retries.is_empty())
                .map(|task| task.id.as_str())
                .collect();
            let mut task_runs: HashMap<_, Vec<_>> = HashMap::new();
            for run in &mut room.runs {
                let run = Arc::make_mut(run);
                // Clear stale flags before moving old notes into a later run.
                if !run.status.is_running() {
                    run.stop_activity();
                }
                if let Some(id) = run.task_id.as_deref()
                    && !preserved_tasks.contains(id)
                {
                    let history = task_runs.entry(id).or_default();
                    // An older attempt owns its reports. Moving them on reload
                    // would look like a concurrent edit of the new activity list.
                    if run.preserve_prior_activity {
                        history.clear();
                    }
                    history.push(&mut run.activity);
                }
            }
            // Migrate only older runs. Reordering the latest run's own reports
            // would look like a concurrent edit on the very next checkpoint.
            for mut runs in task_runs.into_values() {
                let latest = runs.pop().expect("at least one run per task");
                let mut history = BotActivity::take_task_history(runs);
                if !history.is_empty() {
                    history.append(latest);
                    *latest = history;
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
            }
        }
        if recover {
            store.recover_interrupted();
        }
        Ok(store)
    }

    fn recover_interrupted_room(room: &mut BotConversation) -> bool {
        let detail = "CapTerm 已重新启动，上次执行的最终状态未知。";
        let interrupted_coordinator = room.interrupt_native_coordinator();
        let mut changed = interrupted_coordinator.is_some();
        for run in &mut room.runs {
            let run = Arc::make_mut(run);
            if run.status.is_running() {
                run.status = BotRunStatus::Interrupted;
                run.stop_activity();
                run.detail = Some(detail.to_owned());
                changed = true;
            }
        }
        for turn in room
            .turns
            .iter_mut()
            .filter(|turn| turn.status.is_running())
        {
            let turn = Arc::make_mut(turn);
            turn.status = BotRunStatus::Interrupted;
            turn.detail = match turn.coordinator_checkpoint() {
                Some(event) if event.kind == conversation::TurnEventKind::CoordinatorPending => {
                    "CapTerm 已重新启动，上次主助手决策的完成状态未知。".into()
                }
                Some(event) => event.message.clone(),
                None if interrupted_coordinator.as_deref() == Some(turn.id.as_str()) => {
                    "主助手上次请求的送达状态未知，已中断。".into()
                }
                None => "CapTerm 已重新启动，执行状态未知。".into(),
            };
            changed = true;
        }
        for task in room.tasks.iter_mut().filter(|task| task.status.is_active()) {
            Arc::make_mut(task).interrupt(detail);
            changed = true;
        }
        changed
    }

    fn recover_interrupted(&mut self) {
        for room in &mut self.conversations {
            Self::recover_interrupted_room(room);
        }
    }

    fn recover_dead_owners(&mut self, directory: &Path, recover_legacy: bool) -> Result<bool> {
        let mut changed = false;
        let bots = self.bots.clone();
        for room in &mut self.conversations {
            let dead = match self.runtime_owners.get(&room.id) {
                Some(owner) => !owner_alive(directory, owner)?,
                None => recover_legacy,
            };
            if dead {
                changed |= Self::recover_interrupted_room(room);
                let reassignment: Vec<_> = room
                    .tasks
                    .iter()
                    .filter_map(|task| {
                        let replacement = task
                            .resource_wait
                            .as_ref()
                            .and_then(|wait| wait.replacement_bot_id.clone())?;
                        matches!(
                            task.status,
                            board::TaskStatus::Interrupted | board::TaskStatus::Failed
                        )
                        .then(|| (task.id.clone(), replacement))
                    })
                    .collect();
                for (id, replacement) in reassignment {
                    if room
                        .reassign_stale_task_with_bots(
                            &bots,
                            &id,
                            &replacement,
                            "原 K 任务失效，恢复后自动重派",
                        )
                        .is_ok()
                    {
                        changed = true;
                    }
                }
                changed |= self.runtime_owners.remove(&room.id).is_some();
            }
        }
        Ok(changed)
    }

    pub(crate) fn room_is_running(room: &BotConversation) -> bool {
        room.turns.iter().any(|turn| turn.status.is_running())
            || room.runs.iter().any(|run| run.status.is_running())
    }

    pub(crate) fn refresh_snapshot(mut self) -> Result<Option<BotRefresh>> {
        let original = self
            .persistence
            .as_ref()
            .context("Bot 工作台尚未打开")?
            .baseline
            .clone();
        Ok(self.refresh_if_changed()?.then_some(BotRefresh {
            original,
            updated: self,
        }))
    }

    pub(crate) fn accept_refresh(&mut self, refresh: BotRefresh) -> bool {
        // A foreground transaction or a newly queued write supersedes a read
        // that was started against the previous baseline.
        if self
            .persistence
            .as_ref()
            .is_some_and(|p| p.pending.is_none() && Arc::ptr_eq(&p.baseline, &refresh.original))
        {
            *self = refresh.updated;
            true
        } else {
            false
        }
    }

    pub(crate) fn refresh_if_changed(&mut self) -> Result<bool> {
        self.finish_checkpoint();
        let persistence = self.persistence.clone().context("Bot 工作台尚未打开")?;
        // Even without file changes, an owning process may have exited.
        let _lock = store_write_lock(&persistence.directory)?;
        let stamp = store_stamp(&persistence.directory);
        if stamp == persistence.stamp {
            let mut dead = false;
            for owner in self.runtime_owners.values() {
                if !owner_alive(&persistence.directory, owner)? {
                    dead = true;
                    break;
                }
            }
            if !dead {
                return Ok(false);
            }
        }
        let mut remote = Self::load_from(&persistence.directory.join(STATE_FILE), false)?;
        let mut recovered = remote.recover_dead_owners(&persistence.directory, false)?;
        recovered |= remote.reconcile_native_coordinators()?;
        if recovered {
            write_store(&persistence.directory, &serde_json::to_value(&remote)?)?;
        }
        if !recovered && stamp == persistence.stamp {
            return Ok(false);
        }
        let baseline = Arc::new(serde_json::to_value(&remote)?);
        let selected = self.active_project_id.clone();
        if is_default_project(&selected) || remote.project(&selected).is_some() {
            remote.active_project_id = selected;
        }
        remote.persistence = Some(StorePersistence {
            baseline,
            stamp: store_stamp(&persistence.directory),
            ..persistence
        });
        *self = remote;
        Ok(true)
    }

    pub(crate) fn save(&mut self) -> Result<()> {
        self.transaction(|_| Ok(()))
    }

    pub(crate) fn start_checkpoint(
        &mut self,
        runtime: &tokio::runtime::Handle,
    ) -> Result<tokio::task::JoinHandle<Result<()>>> {
        let mut snapshot = self.clone();
        let persistence = self.persistence.as_mut().context("Bot 工作台尚未打开")?;
        ensure!(persistence.pending.is_none(), "上次保存仍在进行中");
        let writer = CheckpointWriter(Arc::default());
        persistence.pending = Some(writer.0.clone());
        let handle = runtime.clone();
        Ok(runtime.spawn_blocking(move || {
            let ((), submitted) = snapshot.commit(|_| Ok(()))?;
            let saved = snapshot
                .persistence
                .as_ref()
                .context("Bot 工作台尚未打开")?;
            // The writer may have merged edits from another window. Only the
            // submitted state is a valid base for subsequent live edits here.
            let stamp = if submitted == *saved.baseline {
                saved.stamp
            } else {
                None
            };
            let _ = writer.0.set(Some(CheckpointBase {
                submitted: Arc::new(submitted),
                stamp,
                runtime: handle,
            }));
            Ok(())
        }))
    }

    pub(crate) fn finish_checkpoint(&mut self) -> bool {
        let Some(persistence) = self.persistence.as_mut() else {
            return false;
        };
        let Some(pending) = persistence.pending.take() else {
            return false;
        };
        if let Some(saved) = pending.wait() {
            let old = std::mem::replace(&mut persistence.baseline, saved.submitted.clone());
            persistence.stamp = saved.stamp;
            // Destroying a large JSON tree can itself take several milliseconds.
            saved.runtime.spawn_blocking(move || drop(old));
        }
        true
    }

    pub(crate) fn transaction<T>(
        &mut self,
        change: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.commit(change).map(|(result, _)| result)
    }

    fn commit<T>(
        &mut self,
        change: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<(T, serde_json::Value)> {
        self.finish_checkpoint();
        let persistence = self.persistence.clone().context("Bot 工作台尚未打开")?;
        let _lock = store_write_lock(&persistence.directory)?;
        let mut remote = Self::load_from(&persistence.directory.join(STATE_FILE), false)?;
        remote.recover_dead_owners(&persistence.directory, false)?;
        let mut remote = serde_json::to_value(remote)?;
        let mut local = serde_json::to_value(&*self)?;
        let mut baseline = (*persistence.baseline).clone();
        // The current project is a window preference. Unrelated edits must not
        // change another window's choice or write our stale choice to disk.
        let disk_project = remote
            .as_object_mut()
            .and_then(|map| map.remove("active_project_id"));
        let local_project = local.as_object_mut().unwrap().remove("active_project_id");
        baseline
            .as_object_mut()
            .unwrap()
            .remove("active_project_id");
        let merged = merge_store_value(Some(&baseline), Some(&local), Some(&remote))?
            .context("Bot 工作台数据已被删除")?;
        let mut next: Self = serde_json::from_value(merged)?;
        next.reconcile_native_coordinators()?;
        if is_default_project(&self.active_project_id)
            || next.project(&self.active_project_id).is_some()
        {
            next.active_project_id.clone_from(&self.active_project_id);
        }
        let selected = next.active_project_id.clone();
        // Parser activity identifiers are intentionally not persisted, but must
        // survive a checkpoint while this window is still receiving output.
        for room in &mut next.conversations {
            if self.runtime_owners.get(&room.id) != Some(&persistence.owner) {
                continue;
            }
            if let Some(previous) = self.conversations.iter().find(|old| old.id == room.id) {
                for run in &mut room.runs {
                    let run = Arc::make_mut(run);
                    if let Some(old) = previous.runs.iter().find(|old| old.id == run.id) {
                        for (event, old_event) in run.activity.iter_mut().zip(&old.activity) {
                            if old_event.source_id.is_some()
                                && serde_json::to_value(&*event)?
                                    == serde_json::to_value(old_event)?
                            {
                                event.source_id.clone_from(&old_event.source_id);
                            }
                        }
                    }
                }
            }
        }
        let result = change(&mut next)?;
        next.reconcile_native_coordinators()?;
        for room in &next.conversations {
            if Self::room_is_running(room) {
                next.runtime_owners
                    .entry(room.id.clone())
                    .or_insert_with(|| persistence.owner.clone());
            } else {
                next.runtime_owners.remove(&room.id);
            }
        }
        next.runtime_owners
            .retain(|id, _| next.conversations.iter().any(|room| &room.id == id));
        let mut saved = serde_json::to_value(&next)?;
        if next.active_project_id == selected {
            let map = saved.as_object_mut().unwrap();
            if let Some(project) = disk_project {
                map.insert("active_project_id".into(), project);
            } else {
                map.remove("active_project_id");
            }
        }
        write_store(&persistence.directory, &saved).context("保存机器人工作台")?;
        next.persistence = Some(StorePersistence {
            stamp: store_stamp(&persistence.directory),
            baseline: Arc::new(saved),
            ..persistence
        });
        *self = next;
        if let Some(project) = local_project {
            local["active_project_id"] = project;
        }
        Ok((result, local))
    }

    /// The editor only owns the assistant definitions and their saved SSH hosts.
    /// Pending task output stays in memory, even if it currently conflicts with
    /// a checkpoint in another window.
    pub(crate) fn persist_definition(
        &mut self,
        original: Option<&BotDefinition>,
        bot: BotDefinition,
        quick_host: Option<ConnectionProfile>,
    ) -> Result<String> {
        self.finish_checkpoint();
        let persistence = self.persistence.as_mut().context("Bot 工作台尚未打开")?;
        let directory = &persistence.directory;
        let _lock = store_write_lock(directory)?;
        let stamp = store_stamp(directory);
        let path = directory.join(STATE_FILE);
        let mut disk: serde_json::Value = match File::open(&path) {
            Ok(file) => serde_json::from_reader(std::io::BufReader::new(file))
                .with_context(|| format!("读取 {}", path.display()))?,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                serde_json::to_value(Self::default())?
            }
            Err(error) => return Err(error).with_context(|| format!("打开 {}", path.display())),
        };
        ensure!(disk.is_object(), "Bot 工作台数据格式错误");
        let mut registry = Self::default();
        if bot.visible_project_id.is_some()
            && let Some(projects) = disk.get("projects")
        {
            registry.projects = serde_json::from_value(projects.clone())?;
        }
        if let Some(bots) = disk.get_mut("bots") {
            registry.bots = serde_json::from_value(bots.take())?;
        }
        if let Some(hosts) = disk.get_mut("quick_hosts") {
            registry.quick_hosts = serde_json::from_value(hosts.take())?;
        }
        let current = registry.bots.iter().find(|b| b.id == bot.id);
        let result = match (original, current) {
            (Some(_), None) => Err(anyhow!("助手已被删除。")),
            (Some(original), Some(current)) if current != original => {
                Err(anyhow!("此助手的配置已更改，请重新打开编辑窗口后再试。"))
            }
            _ => {
                let id = registry.save_definition(bot)?;
                if let Some(host) = quick_host {
                    registry.quick_hosts.retain(|p| p.id != host.id);
                    registry.quick_hosts.push(host);
                }
                registry.prune_quick_hosts();
                Ok(id)
            }
        };
        disk["bots"] = serde_json::to_value(&registry.bots)?;
        disk["quick_hosts"] = serde_json::to_value(&registry.quick_hosts)?;
        if result.is_ok() {
            write_store(directory, &disk).context("保存助手配置")?;
            if stamp == persistence.stamp {
                persistence.stamp = store_stamp(directory);
            }
        }

        // Adopt the current definitions even on a stale edit: live runs suspend
        // full refresh, but reopening the form must show the new configuration.
        // Keep the previous baseline for all uncommitted conversation changes.
        let baseline = Arc::make_mut(&mut persistence.baseline);
        baseline["bots"] = disk["bots"].take();
        baseline["quick_hosts"] = disk["quick_hosts"].take();
        self.bots = registry.bots;
        self.quick_hosts = registry.quick_hosts;
        result
    }

    fn prune_quick_hosts(&mut self) {
        self.quick_hosts
            .retain(|host| self.bots.iter().any(|bot| bot.profile_id == host.id));
    }

    pub(crate) fn save_definition(&mut self, mut bot: BotDefinition) -> Result<String> {
        if let Some(id) = bot.visible_project_id.as_deref() {
            ensure!(
                is_default_project(id) || self.project(id).is_some(),
                "助手所属项目已不存在。"
            );
        }
        bot.name = bot.name.trim().to_owned();
        bot.role = bot.role.trim().to_owned();
        ensure!(
            bot.role.len() <= 256 && !bot.role.chars().any(char::is_control),
            "助手角色无效"
        );
        bot.description = bot.description.trim().to_owned();
        bot.default_model = bot.default_model.trim().to_owned();
        bot.working_dir = bot.working_dir.trim().to_owned();
        bot.project_subdirectory = if !bot.coordinates_only()
            && bot.workspace_mode == workspace::WorkspaceMode::ProjectSubdirectory
        {
            workspace::relative_subdirectory(bot.project_subdirectory.trim())?
        } else {
            String::new()
        };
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
        self.prune_quick_hosts();
        for room in &mut self.conversations {
            room.remove_member(bot_id);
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
        if room.working_dir != working_dir {
            room.coordinator_location_changed();
        }
        room.working_dir = working_dir;
        room.instructions = instructions;
        Ok(())
    }

    pub(crate) fn bots_in_project(
        &self,
        project_id: &str,
    ) -> impl Iterator<Item = &BotDefinition> + Clone {
        self.bots
            .iter()
            .filter(move |bot| bot.available_in(project_id))
    }

    pub(crate) fn visible_bots(
        &self,
        project_id: &str,
    ) -> impl Iterator<Item = &BotDefinition> + Clone {
        self.bots_in_project(project_id).filter(|bot| !bot.hidden)
    }

    pub(crate) fn members(&self, room: &BotConversation) -> impl Iterator<Item = &BotDefinition> {
        room.members.iter().filter_map(move |id| {
            self.bots_in_project(&room.project_id)
                .find(|bot| &bot.id == id)
        })
    }

    pub(crate) fn direct_bot(&self, room: &BotConversation) -> Option<&BotDefinition> {
        let id = room.direct_bot_id.as_deref()?;
        self.bots_in_project(&room.project_id)
            .find(|bot| bot.id == id)
    }

    pub(crate) fn new_conversation_members(
        &self,
        project_id: &str,
        selected: Option<&[String]>,
    ) -> Vec<String> {
        let visible = self.visible_bots(project_id).map(|bot| &bot.id);
        let Some(selected) = selected else {
            return visible.cloned().collect();
        };
        // Keep the source order and an explicit empty selection. A bot may have been
        // hidden or deleted in another window while the form was open.
        let mut available: std::collections::HashSet<_> = visible.collect();
        selected
            .iter()
            .filter(|id| available.remove(*id))
            .cloned()
            .collect()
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
        self.create_conversation_with_members(project_id, title, None)
    }

    pub(crate) fn create_conversation_with_members(
        &mut self,
        project_id: &str,
        title: &str,
        selected: Option<&[String]>,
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
            retries: Default::default(),
            last_coordinator_usage: None,
            coordinator_history_scope: None,
            native_coordinator: None,
            project_id: project_id.to_owned(),
            coordinator,
            instructions: String::new(),
            working_dir,
            id: id.clone(),
            title: title.to_owned(),
            members: self.new_conversation_members(project_id, selected),
            read_grants: Vec::new(),
            direct_bot_id: None,
            models: Default::default(),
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
                checked: None,
                bot_id,
                prompt: Arc::from(prompt),
                profile: Some(profile),
                turn_id,
                task_id: None,
                model_override,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn begin_task(
        &mut self,
        conversation_id: &str,
        task_id: &str,
        profile: Option<&ConnectionProfile>,
    ) -> Result<BotInvocation> {
        self.begin_task_inner(conversation_id, task_id, profile, None)
    }

    pub(crate) fn begin_bound_task(
        &mut self,
        conversation_id: &str,
        task_id: &str,
        profile: Option<&ConnectionProfile>,
        checked: &launch::CheckedLaunch,
    ) -> Result<BotInvocation> {
        let room = self
            .conversations
            .iter()
            .find(|room| room.id == conversation_id)
            .context("会话已不存在")?;
        let task = room.task(task_id).context("任务已不存在")?;
        ensure!(
            launch::LaunchSpec::new(self, room, task)? == checked.spec,
            "执行目标、输入或任务版本已变化，请重新核验。"
        );
        ensure!(
            checked.spec.shared_read.is_some() == checked.shared_result.is_some(),
            "授权读取结果尚未就绪"
        );
        self.begin_task_inner(conversation_id, task_id, profile, Some(checked))
    }

    fn begin_task_inner(
        &mut self,
        conversation_id: &str,
        task_id: &str,
        profile: Option<&ConnectionProfile>,
        checked: Option<&launch::CheckedLaunch>,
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
        ensure!(room.ready_to_start(&task), "任务仍在等待前置工作完成");
        ensure!(
            !room.dispatch_paused(&task.turn_id),
            "计划调整中或尚未确认旧任务退出，暂缓下发"
        );
        room.ensure_live_turn(&task.turn_id)?;
        self.begin_run(
            conversation_id,
            RunRequest {
                checked,
                bot_id: &task.bot_id,
                prompt: if task.recovery.repair.is_some() && !task.has_pending_continuation()
                    && (task.continuation.is_none() || task.pending_coordinator_retry().is_some()) {
                    Arc::from("Correct only the rejected handoff or board request using the existing results. Do not rerun the original assignment.")
                } else if task.pending_coordinator_retry().is_some() {
                    Arc::clone(&task.request)
                } else {
                    task.continuation
                        .as_deref()
                        .map(Arc::from)
                        .unwrap_or_else(|| Arc::clone(&task.request))
                },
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
            checked,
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
        let retry_cli = task_id.and_then(|id| {
            self.conversations
                .iter()
                .find(|room| room.id == conversation_id)?
                .task(id)?
                .recovery
                .route
                .clone()
        });
        let override_cli = retry_cli
            .as_ref()
            .map(|route| route.worker(bot))
            .transpose()?;
        let bot = override_cli.as_ref().unwrap_or(bot);
        bot.validate()?;
        let execution_scope = bot.binding_scope(profile)?;
        let target = profile.map_or_else(
            || {
                wsl::distribution(&bot.profile_id)
                    .map_or_else(|| "本机".into(), |d| format!("WSL · {d}"))
            },
            |profile| config::ssh_address(&profile.user, &profile.host, Some(profile.port)),
        );
        let workspace = checked.map(|c| &c.workspace);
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
        bot.check_project(&conversation.project_id)?;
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

        let task = task_id.and_then(|id| conversation.task(id));
        let pending_continuation = task.is_some_and(board::BoardTask::has_pending_continuation);
        let manual_retry = task.is_some_and(|task| task.manual_retry_pending);
        let coordinator_retry = task.and_then(|task| task.pending_coordinator_retry());
        let preserve_task_runs = task.is_some_and(|task| {
            !task.coordinator_retries.is_empty()
                || !task.recovery.is_empty()
                || task.manual_retry_pending
                || task.fresh_retry
        });
        let continuation_run = task
            .filter(|task| !task.fresh_retry && (manual_retry || task.continuation.is_some()))
            .and_then(|task| task.run_id.as_deref());
        let fresh_retry = task.is_some_and(|task| {
            task.fresh_retry
                || task
                    .question
                    .as_ref()
                    .is_some_and(|question| question.system && question.answer.is_some())
        }) && continuation_run.is_none();
        let fresh_context = continuation_run
            .and_then(|id| conversation.runs.iter().rev().find(|run| run.id == id))
            .filter(|run| {
                run.execution_scope == execution_scope
                    && run.model.as_deref() == model
                    && run
                        .workspace
                        .as_ref()
                        .zip(workspace)
                        .is_some_and(|(old, new)| old.needs_fresh_context(new))
            });
        let resume = bot_runs
            .find(|(_, run)| {
                !fresh_retry
                    && (task_id.is_none() || continuation_run.is_some())
                    && run.execution_scope == execution_scope
                    && (run.workspace.as_ref() == workspace
                        || (continuation_run.is_some()
                            && run
                                .workspace
                                .as_ref()
                                .zip(workspace)
                                .is_some_and(|(old, new)| old.same_session(new))))
                    && run.model.as_deref() == model
                    && continuation_run.is_none_or(|id| run.id == id)
                    && (!manual_retry
                        || (run.task_id.as_deref() == task_id && run.turn_id.as_deref() == turn_id))
            })
            .and_then(|(index, run)| {
                if continuation_run.is_none() && run.status != BotRunStatus::Succeeded {
                    return None;
                }
                let id = bot.cli.session_id(run.native_session_id()?)?;
                Some((index, id))
            });
        ensure!(
            continuation_run.is_none()
                || resume.is_some()
                || manual_retry
                || pending_continuation
                || fresh_context.is_some()
                || coordinator_retry.is_some(),
            "无法恢复该任务的原生会话，请检查 CLI、工作目录和模型是否改变"
        );
        let run_id = Uuid::new_v4().to_string();
        let resume_prompt = (manual_retry && resume.is_some()).then(|| {
            format!("Continue the interrupted or failed task. Original request:\n{prompt}")
        });
        let input_prompt = resume_prompt.as_deref().unwrap_or(&prompt);
        let mut input = if task.is_none_or(|task| matches!(task.caller, board::TaskCaller::User)) {
            conversation.input(
                input_prompt,
                if task.is_some() { "" } else { &bot.description },
                turn_id,
                resume.as_ref().map(|(index, _)| *index),
            )
        } else {
            input_prompt.as_bytes().to_vec()
        };
        let board_snapshot_size = if let Some(task) = task {
            let turn = conversation
                .turns
                .iter()
                .find(|turn| turn.id == task.turn_id);
            let user_scope = turn
                .filter(|turn| turn.has_steering() || turn.prompt != prompt.as_ref())
                .map(|turn| turn.effective_request());
            let mut context = conversation.worker_task_context(
                task,
                &run_id,
                turn.map_or(0, |turn| turn.request_version()),
            );
            if let Some(checked) = checked {
                if let Some(previous) = fresh_context {
                    let record = serde_json::json!({
                        "kind":"refreshed_bot_context",
                        "original_assignment":task.request,
                        "previous_result_excerpt":excerpt_tail(&previous.output,2048),
                        "note":"Continue under the current role. Check prior work before repeating any operation."
                    });
                    context.push_str(&record.to_string());
                    context.push('\n');
                }
                context.push_str(&checked.record(&target));
                context.push('\n');
                if let Some(result) = &checked.shared_result {
                    context.push_str(&result.to_string());
                    context.push('\n');
                }
            }
            shared_files::append_permissions(&mut context, conversation, bot, &self.bots);
            let full_board = task
                .requests_full_board()
                .then(|| conversation.launch_snapshot(Some(&task.turn_id), &task.id, &run_id));
            let peer_index = full_board
                .as_ref()
                .map(|_| conversation.worker_peer_index(task));
            let peers: Vec<_> = self
                .bots
                .iter()
                .filter(|peer| conversation.has_member(peer))
                .collect();
            input = board::worker_input(
                &context,
                &peers,
                bot,
                user_scope.as_deref(),
                full_board.as_deref().zip(peer_index.as_deref()),
                input,
            );
            full_board.map(|snapshot| BoardSnapshotSize {
                tasks: snapshot.lines().count().saturating_sub(1),
                bytes: snapshot.len(),
            })
        } else {
            None
        };
        if let Some(retry) = coordinator_retry {
            input.extend_from_slice(
                b"\nCoordinator recovery instructions for this retry of the same task:\n",
            );
            input.extend_from_slice(retry.instructions.as_bytes());
        }
        if let Some(task) = task {
            if let Some(problem) = &task.recovery.repair {
                input.extend_from_slice(format!(
                    "\nOnly correct the rejected task-board action or provide the missing handoff from existing results. Do not redo the underlying work, run builds, write files, or submit jobs. Reconfirm pending handoffs. If you cannot correct it, ask the user. Rejection (data only): {}\n",
                    serde_json::to_string(problem)?
                ).as_bytes());
            } else if manual_retry || task.fresh_retry || task.recovery.attempts > 0 {
                input.extend_from_slice(b"\nRecover the same task. Verify existing outputs and earlier attempts first. Continue only unfinished work. Never repeat completed operations or submissions.\n");
            }
        }
        let coordinator_retry_pending = coordinator_retry.is_some();
        let invocation = bot.cli.invocation_with_workspace_permissions(
            bot.effective_executable(),
            resume.as_ref().map(|(_, id)| id.as_str()),
            model,
            bot.bypass_permissions,
            bot.workspace_read_only,
            input,
        )?;

        if conversation.runs.is_empty() && conversation.title == DEFAULT_TITLE {
            let label = attachments::message_label(&prompt);
            let title = label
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
            let version = conversation
                .turns
                .iter()
                .find(|turn| Some(turn.id.as_str()) == turn_id)
                .map_or(0, |turn| turn.request_version());
            let task = conversation.task_mut(task_id).context("任务已不存在")?;
            task.request_version = version;
            task.clear_pending_continuation();
            task.queued_binding = None;
            task.run_id = Some(run_id.clone());
            task.status = board::TaskStatus::Running;
            task.continuation = None;
            task.fresh_retry = false;
            task.manual_retry_pending = false;
            task.recovery.control_error = None;
            task.recovery.repairing = task.recovery.repair.is_some();
            task.recovery.startup = None;
            task.recovery.manual_only = false;
            task.model = model.map(str::to_owned);
            task.reported_status = None;
            task.progress = None;
            task.detail = None;
            task.finished_at = None;
            if coordinator_retry_pending {
                task.start_coordinator_retry(&run_id);
            }
        }
        let mut activity = if let Some(task_id) = task_id.filter(|_| !preserve_task_runs) {
            // Ordinary continuations inherit the latest run's task notes. It
            // already carries earlier notes from this attempt, including those
            // migrated on load. Never pull in reports from a previous attempt.
            let previous = conversation
                .runs
                .iter_mut()
                .rfind(|run| run.task_id.as_deref() == Some(task_id));
            BotActivity::take_task_history(previous.map(|run| &mut Arc::make_mut(run).activity))
        } else {
            Vec::new()
        };
        if let Some(checked) = checked
            && let (Some(read), Some(result)) = (&checked.spec.shared_read, &checked.shared_result)
        {
            BotActivity::append(
                &mut activity,
                BotActivity::observed(ActivityKind::Tool, read.activity(result)),
            );
        }
        let cli_dir = workspace.map_or_else(|| bot.working_dir.clone(), |w| w.cli_dir.clone());
        conversation.runs.push(Arc::new(BotRun {
            retry_cli,
            id: run_id.clone(),
            bot_id: bot_id.to_owned(),
            bot_name: bot.name.clone(),
            turn_id: turn_id.map(str::to_owned),
            task_id: task_id.map(str::to_owned),
            model: model.map(str::to_owned),
            target,
            working_dir: cli_dir.clone(),
            workspace: workspace.cloned(),
            produced_files: launch::FileDigests::new(),
            prompt,
            output: String::new(),
            diagnostics: String::new(),
            preserve_prior_activity: preserve_task_runs,
            activity,
            board_snapshot_size,
            status: BotRunStatus::Running,
            started_at: config::sync_time(),
            finished_at: None,
            detail: None,
            execution_scope,
            session_id: resume.as_ref().map(|(_, id)| id.clone()),
            context_usage: None,
        }));
        Ok(BotInvocation {
            cli_dir,
            run_id,
            cli: bot.cli,
            native: invocation,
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
        let status = if !matches!(status, BotRunStatus::Running | BotRunStatus::Interrupted)
            && self
                .conversations
                .iter()
                .find(|room| room.id == conversation_id)
                .and_then(|room| room.task_for_run(run_id))
                .is_some_and(|t| t.withdrawn.is_some())
        {
            BotRunStatus::Cancelled
        } else {
            status
        };
        let Some(run) = self.run_mut(conversation_id, run_id) else {
            return false;
        };
        if !run.status.is_running() || status.is_running() {
            return false;
        }
        run.status = status;
        run.stop_activity();
        run.detail = detail.map(|detail| excerpt_head(&detail, MAX_DIAGNOSTICS_BYTES).into_owned());
        run.finished_at = Some(config::sync_time());
        if let Some(id) = run.task_id.clone() {
            let detail = run.detail.clone();
            if let Some(conversation) = self
                .conversations
                .iter_mut()
                .find(|room| room.id == conversation_id)
            {
                conversation.finish_task_run(&id, run_id, status, detail);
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
    if limit < '…'.len_utf8() {
        return text[..text.floor_char_boundary(limit)].into();
    }
    let end = text.floor_char_boundary(limit - '…'.len_utf8());
    format!("{}…", &text[..end]).into()
}

fn excerpt_tail(text: &str, limit: usize) -> std::borrow::Cow<'_, str> {
    if text.len() <= limit {
        return text.into();
    }
    if limit < '…'.len_utf8() {
        return text[text.ceil_char_boundary(text.len() - limit)..].into();
    }
    let start = text.ceil_char_boundary(text.len() - limit + '…'.len_utf8());
    format!("…{}", &text[start..]).into()
}

#[cfg(test)]
mod failure_review_tests;
#[cfg(test)]
mod tests;
