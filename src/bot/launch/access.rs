//! Scheduling reservations only. Never use these paths to select the CLI's
//! working directory, expand file permissions or change the task target.
use super::*;
use crate::bot::DEFAULT_PROJECT_ID;

fn covers(parent: &str, path: &str) -> bool {
    parent == path
        || path
            .strip_prefix(parent.trim_end_matches('/'))
            .is_some_and(|rest| rest.starts_with('/'))
}

impl BotStore {
    pub(crate) fn workspace_blocker(
        &self,
        candidate: &ResolvedWorkspace,
        live: impl Fn(&str) -> bool,
    ) -> Option<(&BotConversation, &crate::bot::BotRun, String)> {
        for room in &self.conversations {
            for run in &room.runs {
                if run.status.is_running()
                    && live(&run.id)
                    && let Some(work) = &run.workspace
                    && let Some(path) = candidate.conflict_path(work)
                {
                    return Some((room, run, path));
                }
            }
        }
        None
    }
}

impl ResolvedWorkspace {
    fn key(&self, path: &str) -> String {
        if cfg!(windows) && self.plan.profile_id == LOCAL_PROFILE {
            path.replace('\\', "/").to_lowercase()
        } else if cfg!(target_os = "macos") && self.plan.profile_id == LOCAL_PROFILE {
            path.to_lowercase()
        } else {
            path.to_owned()
        }
    }

    pub(crate) fn allows_scope_updates(&self) -> bool {
        self.plan.project_id != DEFAULT_PROJECT_ID
            && self.plan.within_project
            && !self.plan.coordination_only
            && self.project_root.is_some()
    }

    pub(crate) fn validate_scope(&self, paths: &WorkPaths) -> Result<()> {
        ensure!(
            self.allows_scope_updates(),
            "只有文件夹项目的文件任务可以调整范围"
        );
        ensure!(!paths.is_empty(), "请列出下一阶段需要的文件或目录");
        ensure!(
            !self.read_only || paths.writes().is_empty(),
            "只读沙箱不能申请写入"
        );
        let task = self.key(&self.task_dir);
        ensure!(
            paths
                .all()
                .all(|p| covers(&task, &self.key(&self.file_name(p)))),
            "申请路径超出了任务目录"
        );
        Ok(())
    }

    pub(super) async fn resolve_access(
        &mut self,
        paths: &WorkPaths,
        inputs: &FileDigests,
        connection: Option<&Connection>,
    ) {
        let Some(root) = &self.project_root else {
            return;
        };
        if self.plan.project_id == DEFAULT_PROJECT_ID {
            return;
        }
        let task = self.key(&self.task_dir);
        if paths.is_empty() && (inputs.is_empty() || task == self.key(root)) {
            return;
        }
        // A declaration cannot redirect a subdirectory assistant. Evidence
        // elsewhere in the project is an additional shared read reservation.
        let files = paths.all().chain(inputs.keys());
        if paths
            .all()
            .any(|path| !covers(&task, &self.key(&self.file_name(path))))
            || files.clone().map(String::len).sum::<usize>() > 16384
        {
            self.lock_project = true;
            return;
        }
        let files: Vec<_> = files.cloned().collect();
        let direct = if self.plan.profile_id == LOCAL_PROFILE {
            let root = root.clone();
            tokio::task::spawn_blocking(move || files.iter().all(|p| local_direct(&root, p)))
                .await
                .unwrap_or(false)
        } else {
            let script = guest_check(root, &files);
            guest_query(&self.plan.profile_id, connection, &script)
                .await
                .is_ok_and(|bytes| bytes == b"ok")
        };
        // A link, alias or failed check must never split two locks on the
        // same files. Keep the original launch and reserve the entire project.
        if !direct {
            // A wider scheduler reservation never broadens the worker's declared access.
            self.work_paths = paths.clone();
            self.lock_project = true;
            return;
        }
        self.work_paths = paths.clone();
        self.input_paths = inputs.keys().cloned().collect();
    }

    fn reservations(&self) -> Vec<(String, bool)> {
        let mut paths = Vec::new();
        if self.lock_project {
            paths.push((
                self.key(self.project_root.as_deref().unwrap_or(&self.task_dir)),
                self.read_only,
            ));
        } else if self.work_paths.is_empty() {
            paths.push((self.key(&self.task_dir), self.read_only));
        } else {
            paths.extend(
                self.work_paths
                    .reads()
                    .iter()
                    .map(|p| (self.key(&self.file_name(p)), true)),
            );
            paths.extend(
                self.work_paths
                    .writes()
                    .iter()
                    .map(|p| (self.key(&self.file_name(p)), self.read_only)),
            );
        }
        paths.extend(
            self.input_paths
                .iter()
                .map(|p| (self.key(&self.file_name(p)), true)),
        );
        paths
    }

    pub(crate) fn conflicts_with(&self, other: &Self) -> bool {
        self.conflict_path(other).is_some()
    }

    pub(super) fn conflict_path(&self, other: &Self) -> Option<String> {
        if (self.read_only && other.read_only)
            || self.plan.profile_id != other.plan.profile_id
            || self.plan.project_id == DEFAULT_PROJECT_ID
            || other.plan.project_id == DEFAULT_PROJECT_ID
        {
            return None;
        }
        let right = other.reservations();
        for (a, read_a) in self.reservations() {
            for (b, read_b) in &right {
                if read_a && *read_b {
                    continue;
                }
                if covers(&a, b) {
                    return Some(b.clone());
                }
                if covers(b, &a) {
                    return Some(a);
                }
            }
        }
        None
    }
}

// New outputs need not exist yet. Check existing components, including the
// last one, so links (even dangling links) cannot hide an overlapping path.
fn local_direct(root: &str, relative: &str) -> bool {
    let mut path = Path::new(root).to_owned();
    for part in relative.split('/') {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.is_symlink() {
                    return false;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                        return false;
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
        if std::fs::canonicalize(&path)
            .ok()
            .and_then(|p| local_text(&p).ok())
            .is_none_or(|s| Path::new(&s) != path)
        {
            return false;
        }
    }
    true
}

// One POSIX shell check for the whole set, including on SSH and WSL.
fn guest_check(root: &str, files: &[String]) -> String {
    let paths = files
        .iter()
        .map(|p| shell_quote(p))
        .collect::<Vec<_>>()
        .join(" ");
    let root = shell_quote(root);
    format!(
        r#"set -ef
CDPATH= cd -P {root}
test "$(pwd -P)" = {root}
IFS=/
for path in {paths}; do
    current=.
    for part in $path; do
        test -d "$current" && test -x "$current" || exit 1
        current="$current/$part"
        test ! -L "$current" || exit 1
        test -e "$current" || break
    done
done
printf ok"#
    )
}
