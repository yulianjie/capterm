//! Resolve the worker's path on the execution host, before opening a native
//! session. Store file digests at the producer's exit, never on first consumer.
use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use super::{
    BotConversation, BotStore, LOCAL_PROFILE,
    board::BoardTask,
    local_agent, shell_path, shell_quote,
    workspace::{self, WorkPaths, WorkspacePlan},
    wsl,
};
use crate::ssh::Connection;

mod access;

pub(crate) type FileDigests = BTreeMap<String, String>;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ResolvedWorkspace {
    pub(crate) plan: WorkspacePlan,
    #[serde(default, skip_serializing_if = "WorkPaths::is_empty")]
    pub(crate) work_paths: WorkPaths,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    input_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    automatic_runtime_reads: Vec<String>,
    #[serde(default)]
    runtime_scanned: Option<bool>,
    // Canonical targets supplement the declared paths; they never grant access.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    alias_reservations: Vec<access::AliasReservation>,
    // Old snapshots predate recursive alias checks and cannot prove completeness.
    #[serde(default)]
    access_scanned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) lock_project: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scan_warning: Option<String>,
    // Old snapshots used working_dir for both the task files and the CLI.
    #[serde(rename = "working_dir")]
    pub(crate) task_dir: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) cli_dir: String,
    pub(crate) project_root: Option<String>,
    account: String,
    // Persist only the fingerprint, never a copy of the personal instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bot_rules_digest: Option<String>,
    #[serde(default)]
    pub(crate) read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LaunchSpec {
    pub(crate) shared_read: Option<super::shared_files::Read>,
    pub(crate) plan: WorkspacePlan,
    pub(crate) inputs: FileDigests,
    work_paths: WorkPaths,
    pub(crate) assistant_dir: String,
    pub(crate) cross_environment: bool,
    pub(crate) version: usize,
    pub(crate) owner: usize,
    pub(crate) read_only: bool,
}

pub(crate) struct CheckedLaunch {
    pub(super) shared_result: Option<serde_json::Value>,
    pub(crate) spec: LaunchSpec,
    pub(crate) workspace: ResolvedWorkspace,
    pub(crate) rules: Option<String>,
    pub(crate) bot_rules: Option<String>,
}

#[derive(Debug)]
pub(crate) struct InvalidScope;

impl std::fmt::Display for InvalidScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("派工范围无效，请修正范围或改派给覆盖该目录的助手")
    }
}

impl LaunchSpec {
    pub(crate) fn new(store: &BotStore, room: &BotConversation, task: &BoardTask) -> Result<Self> {
        let plan = workspace::plan(store, &room.id, &task.id)?;
        let mut inputs = FileDigests::new();
        for (id, report) in room.incoming_handoffs(task) {
            if report.evidence_files.is_empty() {
                continue;
            }
            ensure!(
                !plan.coordination_only,
                "仅协调的助手不能接收项目文件，请交接文字摘要或改派给项目成员。"
            );
            let run = room
                .runs
                .iter()
                .find(|run| run.id == id)
                .context("找不到交接证据来源")?;
            for path in &report.evidence_files {
                let digest = run
                    .produced_files
                    .get(path)
                    .with_context(|| format!("前序执行未核验交接文件 {path}"))?;
                if let Some(old) = inputs.insert(path.clone(), digest.clone()) {
                    ensure!(old == *digest, "前序任务提供的 {path} 版本不一致");
                }
            }
        }
        let turn = room
            .turns
            .iter()
            .find(|t| t.id == task.turn_id)
            .context("找不到任务轮次")?;
        let bot = store
            .bots
            .iter()
            .find(|b| b.id == task.bot_id)
            .context("助手已不存在")?;
        let shared_read = task
            .shared_read()
            .map(|request| request.resolve(store, room, &task.bot_id))
            .transpose()?;
        if shared_read.is_some() {
            ensure!(
                task.request_version == turn.request_version(),
                "任务要求已变化，请重新请求目录读取"
            );
        }
        Ok(Self {
            shared_read,
            plan,
            inputs,
            work_paths: task.work_paths.clone(),
            version: turn.request_version(),
            owner: task.ownership_version,
            read_only: bot.workspace_read_only,
            assistant_dir: bot.working_dir.clone(),
            cross_environment: store
                .project(&room.project_id)
                .is_some_and(|project| project.profile_id != bot.profile_id),
        })
    }

    pub(crate) async fn check(
        self,
        connection: Option<&Connection>,
        rules: Option<String>,
    ) -> Result<CheckedLaunch> {
        let mut workspace =
            ResolvedWorkspace::resolve(&self.plan, &self.assistant_dir, connection).await?;
        workspace.read_only = self.read_only;
        let paths = self.work_paths.for_sandbox(self.read_only)?;
        if !paths.is_empty() && (self.plan.coordination_only || workspace.allows_scope_updates()) {
            workspace.validate_scope(&paths).context(InvalidScope)?;
        }
        let bot_rules = local_agent::read_bot_instructions(
            &self.plan.profile_id,
            &self.assistant_dir,
            connection,
        )
        .await?;
        workspace.bot_rules_digest = bot_rules
            .as_deref()
            .map(|text| local_agent::project_rules_digest(Some(text)));
        workspace.verify(&self.inputs, connection).await?;
        workspace
            .resolve_access(&paths, &self.inputs, connection)
            .await;
        Ok(CheckedLaunch {
            shared_result: None,
            spec: self,
            workspace,
            rules,
            bot_rules,
        })
    }
}

impl CheckedLaunch {
    pub(crate) fn needs_scope_review(&self, task: &BoardTask, blocked: bool) -> bool {
        self.workspace.allows_scope_updates()
            && task.work_paths.is_empty()
            && !task.scope_reviewed
            && !matches!(task.caller, super::board::TaskCaller::User)
            && (blocked || task.run_id.is_some())
    }

    pub(crate) fn scope_review_context(
        &self,
        room: &BotConversation,
        task: &BoardTask,
        request: &str,
    ) -> serde_json::Value {
        let previous = task
            .run_id
            .as_ref()
            .and_then(|id| room.runs.iter().find(|r| &r.id == id));
        let handoffs = room.incoming_handoffs(task);
        serde_json::json!({
            "user_request": request,
            "assignment": task.request,
            "continuation": task.continuation,
            "latest_answer": task.question.as_ref().and_then(|q| q.answer.as_deref()),
            "previous_result": previous.map(|r| super::excerpt_tail(&r.output,4096)),
            "handoffs": handoffs.iter().map(|(_, report)| report).collect::<Vec<_>>(),
            "verified_inputs": self.spec.inputs.keys().collect::<Vec<_>>(),
            "automatic_runtime_reads": self.workspace.automatic_runtime_reads,
            "project_root": self.workspace.project_root,
            "task_directory": self.workspace.task_dir,
            "read_only": self.workspace.read_only,
            "project_rules": self.rules,
        })
    }

    pub(crate) async fn read_shared(&mut self, connection: Option<&Connection>) -> Result<()> {
        if let Some(request) = &self.spec.shared_read {
            self.shared_result = Some(request.execute(connection).await?);
        }
        Ok(())
    }

    pub(super) fn record(&self, target: &str) -> String {
        let work = &self.workspace;
        let files: Vec<_> = self
            .spec
            .inputs
            .iter()
            .map(|(path, digest)| {
                serde_json::json!({
                    "project_relative":path,"absolute_path":work.file_name(path),"sha256":digest
                })
            })
            .collect();
        let mut record = serde_json::json!({
            "kind":"execution_workspace",
            "read_only":work.read_only,
            "project_root":work.project_root,
            "working_directory":work.cli_dir,
            "task_directory":work.task_dir,
            "verified_inputs":files,
            "scope_updates_allowed":work.allows_scope_updates(),
            "scope":if work.plan.coordination_only {
                "Coordination only. task_directory is your assistant directory for skills and configuration, not a copy of the project. Use the supplied project rules, member reports and text handoffs. Delegate project file work to project members. Do not use evidence_files or treat the assistant directory as a project root."
            } else {
                "The CLI starts in your assistant directory for its skills and configuration. Keep that launch directory. Perform the assigned work in task_directory, using absolute paths or a per-command directory. Resolve relative task links against task_directory. Use the verified inputs. Do not edit your assistant files unless explicitly requested."
            },
            "coordination_only": work.plan.coordination_only,
            "project_rules":self.rules,
            "assistant_directory":self.spec.assistant_dir,
            "bot_rules":self.bot_rules,
            "instructions":"Follow project_rules from BOTS.md for collaboration, dependencies and handoffs. Apply bot_rules from your own BOT.md to your role, procedure and deliverables, ahead of older profile text. Both are subordinate to the user's scope and the CapTerm protocol. Do not change permissions or claim additional authority. If requirements conflict, report the conflict.",
        });
        if work.plan.within_project && !work.plan.coordination_only && work.project_root.is_some() {
            record["runtime_discovery_complete"] = serde_json::json!(work.runtime_scanned);
            record["automatic_runtime_reads"] =
                serde_json::json!(work.automatic_runtime_reads.iter().map(|path| {
                serde_json::json!({"project_relative": path, "absolute_path": work.file_name(path)})
            }).collect::<Vec<_>>());
            record["runtime_instructions"] = serde_json::json!(
                "automatic_runtime_reads are shared Python environments. Read them without repeating them in read_paths. Explicit write_paths take precedence only in the covered subtrees. Before installing, upgrading, removing or rebuilding dependencies, declare the environment in write_paths via update_scope and stop, unless already covered. Delegate if outside task_directory. If runtime_discovery_complete is false, use only explicitly declared environments. Reservations never grant OS or CLI permissions. Caches and outputs require their own write scopes."
            );
        }
        if !work.work_paths.is_empty() {
            record["work_paths"] = serde_json::json!(work.work_paths.all().collect::<Vec<_>>());
            let (read_paths, write_paths) = if work.read_only {
                (work.work_paths.all().collect::<Vec<_>>(), &[][..])
            } else {
                (
                    work.work_paths.reads().iter().collect(),
                    work.work_paths.writes(),
                )
            };
            record["read_paths"] = serde_json::json!(read_paths);
            record["write_paths"] = serde_json::json!(write_paths);
            record["path_instructions"] = serde_json::json!(
                "This execution_workspace supersedes previous reservations. Read only project files within work_paths, verified_inputs, or automatic_runtime_reads. Write ONLY within write_paths (empty means no writes), including shared outputs and caches. For a change, request update_scope and end this response before using new paths. Reservations do not grant permissions or change task_directory."
            );
        }
        if self.spec.cross_environment {
            record["target_machine"] = serde_json::json!(target);
        }
        record.to_string()
    }
}

fn local_text(path: &Path) -> Result<String> {
    let s = path.to_str().context("工作区路径不是 UTF-8")?;
    super::validate_line(s, "工作区路径", 8192)?;
    Ok(if cfg!(windows) {
        crate::config::display_path(s)
    } else {
        s.to_owned()
    })
}

async fn local_directory(path: &str) -> Result<std::path::PathBuf> {
    let dir = super::worker::local_directory(path)?;
    tokio::fs::canonicalize(&dir)
        .await
        .with_context(|| format!("无法核验本机目录 {path}"))
}

async fn guest_query(
    profile: &str,
    connection: Option<&Connection>,
    script: &str,
) -> Result<Vec<u8>> {
    if let Some(distro) = wsl::distribution(profile) {
        wsl::query(distro, script, 32768).await
    } else {
        local_agent::workspace_query(
            connection.context("核验工作目录需要已连接的 SSH 主机")?,
            script,
            32768,
        )
        .await
    }
}

// Validate the portable representation before handing the path to a host OS.
pub(super) fn check_evidence_path(path: &str) -> Result<()> {
    ensure!(
        path.len() <= 1024
            && !path.contains('\\')
            && !path.starts_with('~')
            && workspace::relative_subdirectory(path)? == path,
        "交接文件必须使用项目内相对路径"
    );
    Ok(())
}

impl ResolvedWorkspace {
    pub(crate) fn has_automatic_runtime_reads(&self) -> bool {
        !self.automatic_runtime_reads.is_empty()
    }

    pub(crate) fn automatic_runtime_reads(&self) -> &[String] {
        &self.automatic_runtime_reads
    }

    pub(crate) async fn resolve(
        plan: &WorkspacePlan,
        assistant_dir: &str,
        connection: Option<&Connection>,
    ) -> Result<Self> {
        let (cli_dir, task_dir, project_root, account) = if plan.profile_id == LOCAL_PROFILE {
            let assistant = super::worker::local_directory(assistant_dir)
                .with_context(|| format!("无法访问 CLI 启动目录 {assistant_dir}"))?;
            let directory = local_directory(&plan.task_dir).await?;
            let root = match &plan.project_root {
                Some(root) => Some(local_directory(root).await?),
                None => None,
            };
            if plan.within_project {
                ensure!(
                    root.as_ref().is_some_and(|r| directory.starts_with(r)),
                    "任务目标目录解析后超出项目根目录"
                );
            }
            (
                local_text(&assistant)?,
                local_text(&directory)?,
                root.as_deref().map(local_text).transpose()?,
                std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).unwrap_or_default(),
            )
        } else {
            let cli = shell_path(assistant_dir, true);
            let dir = shell_path(&plan.task_dir, true);
            let root = plan
                .project_root
                .as_deref()
                .map(|s| shell_path(s, true))
                .unwrap_or_else(|| dir.clone());
            let script = format!(
                r#"set -e
root=$(CDPATH= cd -P {root} && pwd -P)
task=$(CDPATH= cd -P {dir} && pwd -P)
cli=$(CDPATH= cd {cli} && pwd -L)
printf '%s\000%s\000%s\000%s\000' "$root" "$task" "$cli" "$(id -un)""#
            );
            let buf = guest_query(&plan.profile_id, connection, &script)
                .await
                .with_context(|| {
                    format!(
                        "请检查助手目录 {assistant_dir}、任务目录 {} 和项目根目录",
                        plan.task_dir
                    )
                })?;
            let parts = std::str::from_utf8(&buf)?.split('\0').collect::<Vec<_>>();
            let [root, dir, cli, user, ""] = parts.as_slice() else {
                anyhow::bail!("无法确认目标端工作目录和账号")
            };
            for path in [*root, *dir, *cli] {
                super::validate_line(path, "目标端工作目录", 8192)?;
                ensure!(path.starts_with('/'), "目标端工作目录必须是绝对路径");
            }
            super::validate_line(user, "目标账号", 512)?;
            ensure!(
                !plan.within_project
                    || root == dir
                    || dir.starts_with(&format!("{}/", root.trim_end_matches('/'))),
                "任务目标目录解析后超出项目根目录"
            );
            (
                cli.to_string(),
                dir.to_string(),
                plan.project_root.as_ref().map(|_| root.to_string()),
                user.to_string(),
            )
        };
        Ok(Self {
            plan: plan.clone(),
            work_paths: WorkPaths::default(),
            input_paths: Vec::new(),
            automatic_runtime_reads: Vec::new(),
            runtime_scanned: Some(true),
            alias_reservations: Vec::new(),
            access_scanned: true,
            lock_project: false,
            scan_warning: None,
            cli_dir,
            task_dir,
            project_root,
            account,
            read_only: false,
            bot_rules_digest: None,
        })
    }

    // A new reservation is sent in every continuation. Retain the native
    // conversation only when the underlying execution context still matches.
    pub(super) fn same_session(&self, other: &Self) -> bool {
        self.same_target(other)
            && self.bot_rules_digest == other.bot_rules_digest
            && self.input_paths == other.input_paths
    }

    fn same_target(&self, other: &Self) -> bool {
        !self.cli_dir.is_empty()
            && self.plan == other.plan
            && self.project_root == other.project_root
            && self.cli_dir == other.cli_dir
            && self.task_dir == other.task_dir
            && self.account == other.account
            && self.read_only == other.read_only
    }

    /// Old workers launched inside the target folder. Never resume such a
    /// process in the assistant folder, even when it has the same model.
    pub(super) fn needs_fresh_context(&self, other: &Self) -> bool {
        if self.cli_dir.is_empty() {
            return self.plan.profile_id == other.plan.profile_id
                && self.plan.project_id == other.plan.project_id
                && self.account == other.account
                && self.read_only == other.read_only;
        }
        self.same_target(other) && !self.same_session(other)
    }

    pub(crate) fn file_name(&self, relative: &str) -> String {
        let root = self.project_root.as_deref().unwrap_or(&self.task_dir);
        if relative == "." {
            return root.to_owned();
        }
        if self.plan.profile_id == LOCAL_PROFILE {
            Path::new(root)
                .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR))
                .to_string_lossy()
                .into_owned()
        } else {
            format!("{}/{relative}", root.trim_end_matches('/'))
        }
    }

    pub(crate) async fn digests(
        &self,
        files: &[String],
        connection: Option<&Connection>,
    ) -> Result<FileDigests> {
        ensure!(
            !self.plan.coordination_only || files.is_empty(),
            "仅协调的助手不能核验项目文件，请交接文字摘要。"
        );
        let mut result = FileDigests::new();
        for file in files {
            check_evidence_path(file)?;
            let path = self.file_name(file);
            let digest = if self.plan.profile_id == LOCAL_PROFILE {
                let resolved = tokio::fs::canonicalize(&path)
                    .await
                    .with_context(|| format!("无法读取交接文件 {path}"))?;
                let root = self.project_root.as_deref().unwrap_or(&self.task_dir);
                let base = tokio::fs::canonicalize(root).await?;
                ensure!(
                    resolved.starts_with(&base) && local_text(&base)? == root,
                    "交接文件超出原项目目录 {path}"
                );
                ensure!(
                    tokio::fs::metadata(&resolved).await?.is_file(),
                    "交接证据不是普通文件 {path}"
                );
                let mut input = tokio::fs::File::open(&resolved).await?;
                let mut hash = Sha256::new();
                let mut buf = vec![0u8; 65536];
                loop {
                    let n = input.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                }
                hex::encode(hash.finalize())
            } else {
                let root = shell_quote(self.project_root.as_deref().unwrap_or(&self.task_dir));
                let name = shell_quote(file);
                let script = format!(
                    r#"set -e
CDPATH= cd -P {root}
test "$(pwd -P)" = {root}
file=./{name}
test ! -L "$file" && test -f "$file" || exit 45
parent=$(CDPATH= cd -P "$(dirname "$file")" && pwd -P)
base={root}
case "$parent/" in "${{base%/}}/"*) ;; *) exit 46 ;; esac
if command -v sha256sum >/dev/null 2>&1; then sha256sum < "$file"; else shasum -a 256 < "$file"; fi"#
                );
                let bytes = guest_query(&self.plan.profile_id, connection, &script)
                    .await
                    .with_context(|| {
                        format!("无法核验交接文件 {path}，请检查路径与 SHA-256 工具")
                    })?;
                let sha = std::str::from_utf8(&bytes)?
                    .split_whitespace()
                    .next()
                    .context("目标端未返回摘要")?;
                ensure!(
                    sha.len() == 64 && sha.bytes().all(|c| c.is_ascii_hexdigit()),
                    "目标端返回无效的文件摘要"
                );
                sha.to_ascii_lowercase()
            };
            result.insert(file.clone(), digest);
        }
        Ok(result)
    }

    async fn verify(&self, expected: &FileDigests, connection: Option<&Connection>) -> Result<()> {
        let files = expected.keys().cloned().collect::<Vec<_>>();
        let actual = self.digests(&files, connection).await?;
        for (file, digest) in expected {
            ensure!(
                actual.get(file) == Some(digest),
                "交接文件版本不一致，请核对目标端的 {}",
                self.file_name(file)
            );
        }
        Ok(())
    }
}

pub(crate) struct RuleSource {
    pub(crate) choice: super::CoordinatorChoice,
    pub(crate) root: String,
    pub(crate) connection: Option<Arc<Connection>>,
}

impl RuleSource {
    pub(crate) async fn read(&self) -> Result<Option<String>> {
        local_agent::read_project_instructions(&self.choice, self.connection.as_deref(), &self.root)
            .await
    }
}

/// A missing mapping remains a valid candidate, so the affected task can
/// request a directory instead of silently disappearing from the roster.
pub(crate) fn queue_stamp(
    store: &BotStore,
    room: &str,
    bot: &super::BotDefinition,
    base: String,
) -> Result<String> {
    let room = store
        .conversations
        .iter()
        .find(|r| r.id == room)
        .context("会话已不存在")?;
    bot.check_project(&room.project_id)?;
    if room.project_id == super::DEFAULT_PROJECT_ID
        && room.working_dir.is_empty()
        && !bot.coordinates_only()
        && bot.workspace_mode == workspace::WorkspaceMode::Fixed
    {
        return Ok(base);
    }
    let plan = workspace::plan_for_bot(store, room, bot).ok();
    let digest = Sha256::digest(serde_json::to_vec(&(
        &room.project_id,
        bot.workspace_mode,
        &bot.project_subdirectory,
        plan,
    ))?);
    Ok(format!("{base}:{}", hex::encode(digest)))
}

pub(crate) fn short_problem(message: &str) -> String {
    super::excerpt_head(message, 4096).into_owned()
}
