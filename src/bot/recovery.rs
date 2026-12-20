//! Retry policy is local to a conversation. A task keeps the selected route across
//! follow-ups without changing its assistant, launch directory or other conversations.
use super::{
    BotCli, BotConversation, BotDefinition, BotRunStatus, CoordinatorChoice,
    board::{BoardTask, TaskStatus},
    is_absolute_for, validate_line,
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

impl BoardTask {
    pub(crate) fn use_retry_cli(&mut self, route: RetryCli) {
        self.model = (!route.model.is_empty()).then(|| route.model.clone());
        self.recovery.route = Some(route);
        self.fresh_retry = true;
    }
}

impl super::BotStore {
    pub(crate) fn retry_using_cli(
        &mut self,
        room: &str,
        id: &str,
        route: Option<RetryCli>,
    ) -> Result<String> {
        let Some(route) = route else {
            return self.retry_task(room, id);
        };
        let thread = self
            .conversations
            .iter()
            .find(|r| r.id == room)
            .context("会话已不存在")?;
        let task = thread.task(id).context("任务已不存在")?;
        let bot = self
            .members(thread)
            .find(|b| b.id == task.bot_id)
            .context("助手已不在会话中")?;
        route.worker(bot)?;
        let message = format!("#{} 切换到 {} 重试", task.seq, route.label());
        let turn = task.turn_id.clone();
        let bot_id = self.retry_task(room, id)?;
        let thread = self
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .unwrap();
        thread.task_mut(id).unwrap().use_retry_cli(route);
        thread
            .turn_mut(&turn)
            .context("轮次已不存在")?
            .record_event(message, Some(id.to_owned()));
        Ok(bot_id)
    }
}

impl BotConversation {
    pub(crate) fn queue_startup_retry(
        &mut self,
        id: &str,
        failed_run: Option<&str>,
        route: Option<RetryCli>,
        message: &str,
    ) -> Result<()> {
        let task = self.task(id).context("任务已不存在")?;
        self.ensure_live_turn(&task.turn_id)?;
        ensure!(
            !self.archived
                && task.withdrawn.is_none()
                && task.recovery.attempts < DELAYS.len()
                && !task.recovery.manual_only
                && task.question.as_ref().is_none_or(|q| q.answer.is_some()),
            "当前任务不能自动重试"
        );
        let mut retry_prompt = None;
        if let Some(run_id) = failed_run {
            let run = self
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .context("执行记录已不存在")?;
            ensure!(
                task.status == TaskStatus::Failed
                    && task.run_id.as_deref() == Some(run_id)
                    && run.status == BotRunStatus::Failed
                    && run.task_id.as_deref() == Some(id)
                    && run.turn_id.as_deref() == Some(&task.turn_id)
                    && run.bot_id == task.bot_id
                    && run.output.trim().is_empty()
                    && run.activity.is_empty()
                    && run.produced_files.is_empty()
                    && task.reported_status.is_none()
                    && task.recovery.control_error.is_none(),
                "上次执行可能已产生结果，请核对后手动恢复"
            );
            retry_prompt = Some(run.prompt.to_string());
        } else {
            ensure!(task.status == TaskStatus::Queued, "任务已下发");
        }
        let task = self.task_mut(id).unwrap();
        let turn_id = task.turn_id.clone();
        if let Some(prompt) = retry_prompt {
            task.continuation = Some(prompt);
            task.manual_retry_pending = true;
            task.status = TaskStatus::Queued;
            task.finished_at = None;
            task.scope_reviewed = false;
        }
        if let Some(route) = route {
            task.use_retry_cli(route);
        }
        task.recovery.attempts += 1;
        task.detail = Some(message.to_owned());
        if failed_run.is_some() {
            self.require_handoff_confirmation(id);
        }
        self.turn_mut(&turn_id)
            .unwrap()
            .record_event(message.to_owned(), Some(id.to_owned()));
        Ok(())
    }
}

pub(crate) const DELAYS: [u64; 3] = [5, 15, 30];

pub(crate) fn preflight_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<crate::ssh::ChannelOpenFailure>()
        || StartupIssue::before_launch(&format!("{error:#}")) == Some(StartupIssue::Network)
    {
        error.context(StartupIssue::Network)
    } else {
        error
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RetryCli {
    pub cli: BotCli,
    pub profile: String,
    #[serde(default)]
    pub executable: String,
    #[serde(default)]
    pub model: String,
}

impl RetryCli {
    pub fn label(&self) -> String {
        if self.model.is_empty() {
            self.cli.label().into()
        } else {
            format!("{} · {}", self.cli.label(), self.model)
        }
    }

    pub fn validate(&self, profile: &str) -> Result<()> {
        ensure!(
            self.profile == profile,
            "运行位置已改变，请重新选择重试 CLI。"
        );
        ensure!(self.cli != BotCli::Custom, "重试需要内置 CLI。");
        if !self.model.is_empty() {
            self.cli.validate_model(&self.model)?;
        }
        if !self.executable.is_empty() {
            validate_line(&self.executable, "CLI 程序路径", 4096)?;
            ensure!(
                is_absolute_for(profile, &self.executable),
                "请填写当前环境中的绝对路径。"
            );
        }
        Ok(())
    }

    pub fn worker(&self, bot: &BotDefinition) -> Result<BotDefinition> {
        self.validate(&bot.profile_id)?;
        let mut worker = bot.clone();
        worker.cli = self.cli;
        worker.default_model.clone_from(&self.model);
        worker.executable.clone_from(&self.executable);
        worker.validate()?;
        Ok(worker)
    }

    pub fn coordinator(
        &self,
        original: &CoordinatorChoice,
        profile: &str,
    ) -> Result<CoordinatorChoice> {
        self.validate(profile)?;
        let choice = CoordinatorChoice {
            cli: Some(self.cli),
            executable: self.executable.clone(),
            distribution: original.distribution.clone(),
            bypass_permissions: false,
        };
        choice.validate(profile)?;
        Ok(choice)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RetryPolicy {
    pub coordinator: Option<RetryCli>,
    pub workers: HashMap<String, RetryCli>,
}

impl RetryPolicy {
    pub fn is_empty(&self) -> bool {
        self.coordinator.is_none() && self.workers.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Recovery {
    #[serde(skip)]
    pub startup: Option<StartupIssue>,
    pub route: Option<RetryCli>,
    pub attempts: usize,
    pub manual_only: bool,
    pub control_error: Option<String>,
    pub rejected_action: Option<serde_json::Value>,
    pub repair: Option<String>,
    pub repairing: bool,
    pub needs_handoff: bool,
}

impl Recovery {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
    pub fn reset_for_manual(&mut self) {
        self.startup = None;
        self.attempts = 0;
        self.manual_only = false;
        self.repairing = self.repair.is_some();
        self.control_error = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartupIssue {
    Network,
    Model,
}

impl std::fmt::Display for StartupIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Network => "网络连接失败",
            Self::Model => "模型不可用",
        })
    }
}
impl std::error::Error for StartupIssue {}

impl StartupIssue {
    // Use only error channels. Never classify a prompt, tool output, or chat message.
    pub fn classify(diagnostic: &str) -> Option<Self> {
        let d = diagnostic.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| d.contains(word));
        if has(&[
            "unauthorized",
            "forbidden",
            "authentication failed",
            "invalid api key",
            "invalid_api_key",
            "permission denied",
            "content_policy",
            "safety_policy",
            "cyber_policy",
            "certificate verify",
            "host key verification",
            "401 unauthorized",
            "403 forbidden",
            "context length",
            "context_length_exceeded",
        ]) {
            return None;
        }
        if has(&[
            "workspace routing discovery failed",
            "failed to load extension: fetch failed",
            "connection refused",
            "connection reset",
            "connection failed: error sending request",
            "connection timed out",
            "request timed out",
            "network error",
            "network timeout",
            "stream disconnected before completion",
            "connection closed before message completed",
            "tls handshake timeout",
            "socket hang up",
            "os error 10054",
            "os error 10060",
            "os error 10061",
            "os error 10051",
            "os error 10065",
            "unexpected status 502",
            "unexpected status 503",
            "unexpected status 504",
            "http 502",
            "http 503",
            "http 504",
            "connect timeout",
            "connect etimedout",
            "econnreset",
            "econnrefused",
            "eai_again",
            "dns error",
            "temporary failure in name resolution",
            "network is unreachable",
            "network unreachable",
            "failed to connect to",
            "error sending request for url",
            "502 bad gateway",
            "503 service unavailable",
            "504 gateway timeout",
            "fetch failed",
        ]) {
            return Some(Self::Network);
        }
        if has(&[
            "model_not_found",
            "unsupported_model",
            "model unavailable",
            "no models available",
            "free usage limit reached",
            "rate limit exceeded",
            "insufficient_quota",
            "usage_limit_exceeded",
        ]) || (d.contains("model \"") && d.contains("\" not found"))
        {
            return Some(Self::Model);
        }
        None
    }

    pub fn before_launch(diagnostic: &str) -> Option<Self> {
        Self::classify(diagnostic).or_else(|| {
            [
                "等待项目的 SSH 连接超时",
                "等待 SSH 连接超时",
                "TCP 连接失败",
                "SSH 握手超时",
                "SSH 连接已关闭",
                "SSH 已断开",
                "Channel send error",
                "Failed to open channel (ConnectFailed)",
                "连接超时",
                "连接被拒绝",
                "SSH 主助手操作超时",
                "ChannelClosed",
                "SSH 命令通道打开失败",
                "Opening SSH channel timed out",
            ]
            .iter()
            .any(|s| diagnostic.contains(s))
            .then_some(Self::Network)
        })
    }

    pub fn next(self, attempts: usize, fallback: bool) -> Option<(u64, bool)> {
        let delay = *DELAYS.get(attempts)?;
        match self {
            Self::Network => Some((delay, fallback && attempts + 1 == DELAYS.len())),
            Self::Model if fallback => Some((0, true)),
            Self::Model => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StartupIssue;

    #[test]
    fn ssh_preflight_handles_localized_refusal_but_not_login_or_trust_failures() {
        for message in [
            "QA · TCP 连接失败，请检查地址和端口: 由于目标计算机积极拒绝，无法连接。 (os error 10061)",
            "SSH 握手失败: Connection reset by peer (os error 10054)",
            "SSH 握手超时",
            "TCP 连接失败，请检查地址和端口: No route to host",
        ] {
            assert_eq!(
                StartupIssue::before_launch(message),
                Some(StartupIssue::Network)
            );
        }
        for message in [
            "SSH 握手失败: 主机密钥不匹配",
            "SSH authentication failed",
            "Permission denied (publickey)",
        ] {
            assert_eq!(StartupIssue::before_launch(message), None);
        }
    }
}
