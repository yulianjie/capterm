use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{
    BotConversation, BotDefinition, BotProject, BotStore, LOCAL_PROFILE, is_absolute_for,
    is_default_project, validate_line, wsl,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceMode {
    // Legacy setting. All modes now keep the CLI in the assistant directory.
    #[default]
    Fixed,
    Project,
    ProjectSubdirectory,
}

/// Old arrays reserve every path for writing (or reading in a read-only
/// sandbox). A split declaration is complete; never accept a partial list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum PathDeclaration {
    Legacy(Vec<String>),
    Split {
        read_paths: Vec<String>,
        write_paths: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Option<PathDeclaration>")]
pub(crate) struct WorkPaths(PathDeclaration);

impl Default for WorkPaths {
    fn default() -> Self {
        Self(PathDeclaration::Legacy(Vec::new()))
    }
}

impl TryFrom<Option<PathDeclaration>> for WorkPaths {
    type Error = anyhow::Error;
    fn try_from(value: Option<PathDeclaration>) -> Result<Self> {
        match value {
            Some(PathDeclaration::Legacy(paths)) => {
                let checked = Self::split(Vec::new(), paths)?;
                Ok(Self(PathDeclaration::Legacy(checked.writes().to_vec())))
            }
            Some(PathDeclaration::Split {
                read_paths,
                write_paths,
            }) => Self::split(read_paths, write_paths),
            None => Ok(Self::default()),
        }
    }
}

impl WorkPaths {
    pub(crate) fn split(mut read_paths: Vec<String>, mut write_paths: Vec<String>) -> Result<Self> {
        let all = read_paths.iter().chain(&write_paths);
        ensure!(
            read_paths.len() + write_paths.len() <= 16
                && all.map(String::len).sum::<usize>() <= 4096,
            "读写范围合计最多 16 项、4 KiB"
        );
        for paths in [&mut read_paths, &mut write_paths] {
            for path in paths.iter_mut() {
                if path.ends_with('/') {
                    path.pop();
                }
                ensure!(
                    !path.starts_with('~') && !path.contains('\\') && path.len() <= 1024,
                    "范围需使用项目内相对路径"
                );
                relative_subdirectory(path)?;
            }
            paths.sort_unstable();
            paths.dedup();
        }
        read_paths.retain(|p| write_paths.binary_search(p).is_err());
        Ok(Self(if read_paths.is_empty() && write_paths.is_empty() {
            PathDeclaration::Legacy(write_paths)
        } else {
            PathDeclaration::Split {
                read_paths,
                write_paths,
            }
        }))
    }

    // Old arrays carry no access mode. Only these inherit the sandbox's mode.
    pub(super) fn for_sandbox(&self, read_only: bool) -> Result<Self> {
        if read_only && let PathDeclaration::Legacy(paths) = &self.0 {
            return Self::split(paths.clone(), Vec::new());
        }
        Ok(self.clone())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.reads().is_empty() && self.writes().is_empty()
    }

    pub(crate) fn writes(&self) -> &[String] {
        match &self.0 {
            PathDeclaration::Legacy(paths)
            | PathDeclaration::Split {
                write_paths: paths, ..
            } => paths,
        }
    }

    pub(crate) fn reads(&self) -> &[String] {
        match &self.0 {
            PathDeclaration::Legacy(_) => &[],
            PathDeclaration::Split { read_paths, .. } => read_paths,
        }
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = &String> + Clone {
        self.reads().iter().chain(self.writes())
    }

    pub(crate) fn label(&self, sandbox: bool) -> String {
        self.reads()
            .iter()
            .map(|p| format!("读 · {p}"))
            .chain(self.writes().iter().map(|p| {
                if sandbox {
                    format!("读 · {p}")
                } else {
                    format!("写 · {p}")
                }
            }))
            .collect::<Vec<_>>()
            .join("\n")
    }

    // Direct mentions bypass the planner. Only an explicit last-line
    // directive can narrow a user task, never a path mentioned in prose.
    pub(super) fn direct(request: &str) -> Result<Self> {
        request
            .trim_end()
            .lines()
            .next_back()
            .and_then(|line| line.trim().strip_prefix("work_paths="))
            .map(serde_json::from_str)
            .transpose()
            .context("work_paths 格式或路径无效，请修正后重新派工")
            .map(Option::unwrap_or_default)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkspacePlan {
    pub(crate) project_id: String,
    pub(crate) profile_id: String,
    pub(crate) project_root: Option<String>,
    // Keep the persisted key and queue fingerprint of existing project records.
    #[serde(rename = "working_dir")]
    pub(crate) task_dir: String,
    pub(crate) within_project: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) coordination_only: bool,
}

/// Resolve configuration only. The launcher verifies these paths in the target environment.
pub(crate) fn plan(store: &BotStore, room_id: &str, task_id: &str) -> Result<WorkspacePlan> {
    let room = store
        .conversations
        .iter()
        .find(|room| room.id == room_id)
        .context("会话已不存在。")?;
    let task = room.task(task_id).context("任务已不存在。")?;
    let bot = store
        .bots
        .iter()
        .find(|bot| bot.id == task.bot_id)
        .context("任务指定的助手已不存在。")?;
    plan_for_bot(store, room, bot)
}

pub(crate) fn plan_for_bot(
    store: &BotStore,
    room: &BotConversation,
    bot: &BotDefinition,
) -> Result<WorkspacePlan> {
    bot.check_project(&room.project_id)?;
    let root = if bot.coordinates_only() {
        None
    } else if !is_default_project(&room.project_id) {
        let project = store.project(&room.project_id).context("项目已不存在。")?;
        Some(project_root(project, &bot.profile_id)?)
    } else if room.coordinator.profile_id() == bot.profile_id && !room.working_dir.is_empty() {
        validate_line(&room.working_dir, "会话工作目录", 4096)?;
        ensure!(
            is_absolute_for(&bot.profile_id, &room.working_dir),
            "会话工作目录需要执行环境中的绝对路径。"
        );
        Some(room.working_dir.as_str())
    } else {
        None
    };
    let within_project = root.is_some();
    let task_dir = task_directory(
        &bot.profile_id,
        bot.workspace_mode,
        root,
        &bot.working_dir,
        &bot.project_subdirectory,
    )?;
    Ok(WorkspacePlan {
        project_id: room.project_id.clone(),
        profile_id: bot.profile_id.clone(),
        project_root: root.map(str::to_owned),
        task_dir,
        within_project,
        coordination_only: bot.coordinates_only(),
    })
}

pub(crate) fn task_directory(
    profile: &str,
    mode: WorkspaceMode,
    root: Option<&str>,
    assistant_directory: &str,
    project_subdirectory: &str,
) -> Result<String> {
    let task_dir = match (root, mode) {
        (Some(root), WorkspaceMode::Project | WorkspaceMode::Fixed) => root.to_owned(),
        (Some(root), WorkspaceMode::ProjectSubdirectory) => {
            let subdirectory = relative_subdirectory(project_subdirectory)?;
            if profile == LOCAL_PROFILE {
                Path::new(root)
                    .join(Path::new(&subdirectory))
                    .into_os_string()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("本机工作目录不是 UTF-8。"))?
            } else {
                format!("{}/{subdirectory}", root.trim_end_matches('/'))
            }
        }
        (None, _) => assistant_directory.to_owned(),
    };
    validate_line(&task_dir, "任务目标目录", 4096)?;
    Ok(task_dir)
}

pub(crate) fn project_root<'a>(project: &'a BotProject, profile: &str) -> Result<&'a str> {
    let root = if project.profile_id == profile {
        project.working_dir.as_str()
    } else {
        project
            .workspace_roots
            .get(profile)
            .with_context(|| format!("项目「{}」缺少此执行环境的工作目录映射。", project.name))?
    };
    validate_line(root, "项目根目录", 4096)?;
    ensure!(
        is_absolute_for(profile, root),
        "项目「{}」的工作目录映射需要目标环境中的绝对路径。",
        project.name
    );
    Ok(root)
}

pub(super) fn relative_subdirectory(value: &str) -> Result<String> {
    validate_line(value, "项目内相对路径", 4096)?;
    let segments: Vec<_> = value.split(['/', '\\']).collect();
    ensure!(
        segments.iter().all(|segment| {
            !matches!(*segment, "" | "." | "..")
                && !segment.ends_with([' ', '.'])
                && !segment.contains([':', '*', '?', '"', '<', '>', '|'])
        }),
        "请输入项目内的相对路径，例如 operators/cummin，不得包含 .. 或绝对路径。"
    );
    Ok(segments.join("/"))
}

impl BotStore {
    pub(crate) fn missing_workspace_mapping(
        &self,
        room: &BotConversation,
        bot_id: &str,
    ) -> Option<(&BotProject, &BotDefinition)> {
        let project = self.project(&room.project_id)?;
        let bot = self
            .bots_in_project(&room.project_id)
            .find(|bot| bot.id == bot_id)?;
        (!bot.coordinates_only()
            && project.profile_id != bot.profile_id
            && !project.workspace_roots.contains_key(&bot.profile_id))
        .then_some((project, bot))
    }

    pub(crate) fn set_project_workspace_root(
        &mut self,
        project_id: &str,
        profile: &str,
        path: Option<&str>,
    ) -> Result<()> {
        validate_line(profile, "执行环境", 1024)?;
        ensure!(
            !profile.starts_with("wsl:") || wsl::distribution(profile).is_some(),
            "WSL 发行版名称无效。"
        );
        let project = self
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
            .context("项目已不存在。")?;
        ensure!(
            profile != project.profile_id,
            "项目原始环境已绑定到项目文件夹。"
        );
        if let Some(path) = path {
            let path = path.trim();
            validate_line(path, "项目根目录", 4096)?;
            ensure!(
                is_absolute_for(profile, path),
                "请输入目标环境中的绝对文件夹路径。"
            );
            let path = if profile == LOCAL_PROFILE {
                let directory = std::fs::canonicalize(path)
                    .with_context(|| format!("无法访问本机项目文件夹：{path}"))?;
                ensure!(directory.is_dir(), "本机项目路径不是文件夹：{path}");
                directory
                    .into_os_string()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("本机项目文件夹路径不是 UTF-8。"))?
            } else {
                let segments = path
                    .split('/')
                    .filter(|part| !matches!(*part, "" | "."))
                    .collect::<Vec<_>>();
                ensure!(!segments.contains(&".."), "项目根目录不能包含 ..。");
                format!("/{}", segments.join("/"))
            };
            project.workspace_roots.insert(profile.to_owned(), path);
        } else {
            project.workspace_roots.remove(profile);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Result<(BotStore, String, String)> {
        let mut store = BotStore::default();
        let project = store.create_project("Cummin", "host-a", "/srv/bench", Default::default())?;
        let room = store.create_conversation_in_project(&project, "Work")?;
        Ok((store, project, room))
    }

    fn bot(profile: &str, mode: WorkspaceMode) -> BotDefinition {
        serde_json::from_value(serde_json::json!({
            "id":"r", "name":"Reviewer", "profile_id":profile, "working_dir":"/fixed",
            "workspace_mode":mode, "project_subdirectory":"operators/cummin",
        }))
        .unwrap()
    }

    #[test]
    fn missing_mapping_is_specific_to_the_recipient_and_project() -> Result<()> {
        let (mut store, project, room) = fixture()?;
        let local = bot(LOCAL_PROFILE, WorkspaceMode::Project);
        let mut remote = bot("host-a", WorkspaceMode::Project);
        remote.id = "ssh".into();
        store.bots.extend([local.clone(), remote.clone()]);
        let thread = &store.conversations[0];
        let (missing, assistant) = store.missing_workspace_mapping(thread, &local.id).unwrap();
        assert_eq!(missing.id, project);
        assert_eq!(assistant.profile_id, LOCAL_PROFILE);
        assert!(
            store
                .missing_workspace_mapping(thread, &remote.id)
                .is_none()
        );
        let before = super::super::launch::queue_stamp(&store, &room, &local, "binding".into())?;
        let folder = tempfile::tempdir()?;
        store.set_project_workspace_root(&project, LOCAL_PROFILE, folder.path().to_str())?;
        assert!(
            store
                .missing_workspace_mapping(&store.conversations[0], &local.id)
                .is_none()
        );
        let after = super::super::launch::queue_stamp(&store, &room, &local, "binding".into())?;
        assert_ne!(before, after);
        Ok(())
    }

    #[test]
    fn maps_project_and_subdirectory_to_the_selected_environment() -> Result<()> {
        let (mut store, project, room) = fixture()?;
        let receiver = bot("host-b", WorkspaceMode::ProjectSubdirectory);
        assert!(plan_for_bot(&store, &store.conversations[0], &receiver).is_err());
        store.set_project_workspace_root(&project, "host-b", Some("/opt/bench/"))?;
        let plan = plan_for_bot(&store, &store.conversations[0], &receiver)?;
        assert_eq!(plan.project_root.as_deref(), Some("/opt/bench"));
        assert_eq!(plan.task_dir, "/opt/bench/operators/cummin");
        assert!(plan.within_project);
        let same = plan_for_bot(
            &store,
            &store.conversations[0],
            &bot("host-a", WorkspaceMode::Project),
        )?;
        assert_eq!(same.task_dir, "/srv/bench");
        assert_eq!(store.conversations[0].id, room);

        let loaded: BotStore = serde_json::from_value(serde_json::to_value(&store)?)?;
        assert_eq!(
            plan_for_bot(&loaded, &loaded.conversations[0], &receiver)?,
            plan
        );
        store.set_project_workspace_root(&project, "host-b", None)?;
        assert!(plan_for_bot(&store, &store.conversations[0], &receiver).is_err());
        Ok(())
    }

    #[test]
    fn preserves_fixed_directory_and_default_project_fallback() -> Result<()> {
        let (mut store, project, _) = fixture()?;
        let legacy: BotDefinition = serde_json::from_value(serde_json::json!({
            "id":"r", "name":"Reviewer", "profile_id":"host-b", "working_dir":"/legacy"
        }))?;
        assert_eq!(legacy.workspace_mode, WorkspaceMode::Fixed);
        store.set_project_workspace_root(&project, "host-b", Some("/opt/bench"))?;
        let plan = plan_for_bot(&store, &store.conversations[0], &legacy)?;
        assert_eq!(plan.project_root.as_deref(), Some("/opt/bench"));
        assert_eq!(plan.task_dir, "/opt/bench");
        assert_eq!(legacy.working_dir, "/legacy");
        assert!(plan.within_project);
        let room = store.create_conversation("")?;
        let room = store.conversations.iter().find(|r| r.id == room).unwrap();
        assert_eq!(
            plan_for_bot(&store, room, &bot("host-b", WorkspaceMode::Project))?.task_dir,
            "/fixed"
        );
        Ok(())
    }

    #[test]
    fn same_assistant_resolves_each_project_mapping_independently() -> Result<()> {
        let (mut store, first_project, first_room) = fixture()?;
        let second_project =
            store.create_project("Other", "host-a", "/srv/other", Default::default())?;
        let second_room = store.create_conversation_in_project(&second_project, "Work")?;
        store.set_project_workspace_root(&first_project, "wsl:Ubuntu", Some("/mnt/bench"))?;
        store.set_project_workspace_root(&second_project, "wsl:Ubuntu", Some("/mnt/other"))?;
        let receiver = bot("wsl:Ubuntu", WorkspaceMode::ProjectSubdirectory);
        for (room_id, root) in [(first_room, "/mnt/bench"), (second_room, "/mnt/other")] {
            let room = store
                .conversations
                .iter()
                .find(|room| room.id == room_id)
                .unwrap();
            let plan = plan_for_bot(&store, room, &receiver)?;
            assert_eq!(plan.project_root.as_deref(), Some(root));
            assert_eq!(plan.task_dir, format!("{root}/operators/cummin"));
        }
        Ok(())
    }

    #[test]
    fn local_and_default_room_paths_have_their_own_environment() -> Result<()> {
        let (mut store, project, room) = fixture()?;
        let directory = tempfile::tempdir()?;
        let mapped = directory.path().join("项目 空间");
        std::fs::create_dir(&mapped)?;
        store.set_project_workspace_root(&project, LOCAL_PROFILE, mapped.to_str())?;
        let plan = plan_for_bot(
            &store,
            &store.conversations[0],
            &bot(LOCAL_PROFILE, WorkspaceMode::Project),
        )?;
        assert_eq!(Path::new(&plan.task_dir), mapped.canonicalize()?);
        assert_eq!(store.conversations[0].id, room);

        let id = store.create_conversation("")?;
        store.configure_conversation(&id, String::new(), mapped.to_string_lossy().into_owned())?;
        let room = store
            .conversations
            .iter()
            .find(|room| room.id == id)
            .unwrap();
        let local = plan_for_bot(&store, room, &bot(LOCAL_PROFILE, WorkspaceMode::Project))?;
        assert_eq!(Path::new(&local.task_dir), mapped);
        let remote = plan_for_bot(&store, room, &bot("host-b", WorkspaceMode::Project))?;
        assert_eq!(remote.task_dir, "/fixed");
        assert!(remote.project_root.is_none());
        Ok(())
    }

    #[test]
    fn rejects_absolute_mappings_for_the_wrong_platform_and_path_escapes() {
        for path in [
            "../cummin",
            "a/../cummin",
            "/cummin",
            "C:\\cummin",
            "a//b",
            "a\\..\\b",
        ] {
            assert!(relative_subdirectory(path).is_err(), "{path}");
        }
        assert_eq!(
            relative_subdirectory("operators\\cummin").unwrap(),
            "operators/cummin"
        );
        let (mut store, project, _) = fixture().unwrap();
        assert!(
            store
                .set_project_workspace_root(&project, "host-b", Some("C:\\bench"))
                .is_err()
        );
        assert!(
            store
                .set_project_workspace_root(&project, "host-b", Some("/a/../b"))
                .is_err()
        );
        assert!(
            store
                .set_project_workspace_root(&project, "host-a", Some("/other"))
                .is_err()
        );
    }
}
