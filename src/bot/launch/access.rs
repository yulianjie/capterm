//! Scheduling reservations only. Never use these paths to select the CLI's
//! working directory, expand file permissions or change the task target.
use super::*;
use crate::bot::DEFAULT_PROJECT_ID;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct AliasReservation {
    path: String,
    read_only: bool,
}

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
            !self.plan.coordination_only,
            "仅协调的助手不能接收项目读写范围"
        );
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
        self.alias_reservations.clear();
        self.input_paths.clear();
        self.automatic_runtime_reads.clear();
        self.runtime_scanned = Some(false);
        self.lock_project = false;
        self.scan_warning = None;
        self.access_scanned = true;
        self.work_paths = WorkPaths::default();
        let Some(root) = &self.project_root else {
            self.runtime_scanned = Some(true);
            return;
        };
        if self.plan.project_id == DEFAULT_PROJECT_ID {
            self.runtime_scanned = Some(true);
            return;
        }
        let task = self.key(&self.task_dir);
        if !paths.is_empty() && self.validate_scope(paths).is_err() {
            self.scan_warning = Some("任务范围无效".into());
            self.lock_project = true;
            return;
        }
        self.work_paths = paths.clone();
        self.input_paths = inputs.keys().cloned().collect();
        // Discovery adds optional reads. If it fails, grant none and still
        // verify the declared paths, evidence and any unscoped task directory.
        match self.discover_runtimes(root, connection).await {
            Ok(mut found) => {
                self.runtime_scanned = Some(true);
                if !self.read_only {
                    found.retain(|env| {
                        let env = self.key(&self.file_name(env));
                        !paths
                            .writes()
                            .iter()
                            .any(|p| covers(&self.key(&self.file_name(p)), &env))
                    });
                }
                self.automatic_runtime_reads = found;
            }
            Err(error) => self.scan_warning = Some(format!("未自动添加虚拟环境 · {error}")),
        }
        if paths
            .all()
            .chain(inputs.keys())
            .map(String::len)
            .sum::<usize>()
            > 16384
        {
            self.scan_warning = Some("声明和交接路径合计超过 16 KiB".into());
            self.lock_project = true;
            return;
        }
        let mut files: Vec<(String, bool)> = paths
            .reads()
            .iter()
            .map(|p| (p.clone(), true))
            .chain(paths.writes().iter().map(|p| (p.clone(), self.read_only)))
            .chain(inputs.keys().map(|p| (p.clone(), true)))
            .chain(
                self.automatic_runtime_reads
                    .iter()
                    .map(|p| (p.clone(), true)),
            )
            .collect();
        if paths.is_empty() {
            let relative = if task == self.key(root) {
                Some(".".to_owned())
            } else if self.plan.profile_id == LOCAL_PROFILE {
                Path::new(&self.task_dir)
                    .strip_prefix(root)
                    .ok()
                    .and_then(Path::to_str)
                    .map(|p| p.replace('\\', "/"))
            } else {
                self.task_dir
                    .strip_prefix(&format!("{}/", root.trim_end_matches('/')))
                    .map(str::to_owned)
            };
            let Some(relative) = relative else {
                self.scan_warning = Some("无法定位任务子目录".into());
                self.lock_project = true;
                return;
            };
            files.push((relative, self.read_only));
        }
        // An explicit write takes precedence over any automatic read of the
        // same directory; scan it only once and keep the stronger reservation.
        let mut unique = std::collections::BTreeMap::<String, bool>::new();
        for (path, read_only) in files {
            unique
                .entry(path)
                .and_modify(|read| *read &= read_only)
                .or_insert(read_only);
        }
        // A recursive parent scan already visits children, including links.
        // Keep a stronger nested write under a read-only parent.
        let mut files: Vec<(String, bool)> = Vec::new();
        for (path, read) in unique {
            if !files.iter().any(|(parent, parent_read)| {
                (read || !*parent_read) && (parent == "." || covers(parent, &path))
            }) {
                files.push((path, read));
            }
        }
        let names: Vec<_> = files.iter().map(|(path, _)| path.clone()).collect();
        let resolved = if self.plan.profile_id == LOCAL_PROFILE {
            let root = root.clone();
            let names = names.clone();
            tokio::task::spawn_blocking(move || local_scan(&root, &names))
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("本机链接核验中断")))
        } else {
            let script = guest_resolve(root, &names);
            self.scan_guest(connection, &script)
                .await
                .and_then(|bytes| {
                    parse_guest_paths(&bytes, files.len()).context("目标端链接核验结果不完整")
                })
        };
        let resolved = match resolved {
            Ok(resolved) => resolved,
            Err(error) => {
                self.scan_warning = Some(error.to_string());
                self.access_scanned = false;
                self.lock_project = true;
                return;
            }
        };
        let mut aliases = Vec::new();
        for ((relative, read_only), targets) in files.iter().zip(resolved) {
            let declared = self.file_name(relative);
            for path in targets {
                if self.key(&declared) != self.key(&path) {
                    aliases.push(AliasReservation {
                        path,
                        read_only: *read_only,
                    });
                }
            }
        }
        self.alias_reservations = aliases;
    }

    async fn discover_runtimes(
        &self,
        root: &str,
        connection: Option<&Connection>,
    ) -> Result<Vec<String>> {
        let ancestors = self
            .runtime_ancestors()
            .context("任务层级超过限制或无法定位")?;
        if self.plan.profile_id == LOCAL_PROFILE {
            let root = root.to_owned();
            tokio::task::spawn_blocking(move || local_virtual_envs(&root, &ancestors))
                .await
                .context("本机环境检查中断")?
                .context("目录不可读或超出发现限额")
        } else {
            let bytes = self
                .scan_guest(connection, &guest_virtual_envs(root, &ancestors))
                .await?;
            parse_virtual_envs(&bytes, &ancestors).context("目标端环境列表不完整")
        }
    }

    async fn scan_guest(&self, connection: Option<&Connection>, command: &str) -> Result<Vec<u8>> {
        // Preserve a small, fixed diagnostic across adapters that discard
        // stderr. Never accept partial JSON after an unsuccessful exit.
        let script = format!("{command} || printf '\\n!%d' \"$?\"");
        let bytes = guest_query(&self.plan.profile_id, connection, &script)
            .await
            .context("目标端扫描超时或连接中断")?;
        if let Some(code) = bytes
            .rsplit(|&b| b == b'\n')
            .next()
            .and_then(|line| line.strip_prefix(b"!"))
        {
            let reason = match code {
                b"10" | b"127" => "目标端需要 Python 3.10 或更高版本",
                b"11" => "项目根目录已变化",
                b"12" => "目标端目录不可访问",
                b"13" => "链接悬空或目标已消失",
                b"14" => "扫描超过 9 秒",
                b"15" => "虚拟环境发现超过 4096 个目录项",
                b"16" => "虚拟环境超过 192 个",
                b"17" => "扫描超过 10 万个目录项",
                b"18" => "单项扫描超过 200 个链接路径",
                b"19" => "扫描结果超过 24 KB",
                _ => "目标端无法完成目录扫描",
            };
            anyhow::bail!("{reason}");
        }
        Ok(bytes)
    }

    fn may_write(&self) -> bool {
        !self.read_only && (self.work_paths.is_empty() || !self.work_paths.writes().is_empty())
    }

    pub(crate) fn runtime_has_partial_write(&self, path: &str) -> bool {
        let path = self.key(&self.file_name(path));
        !self.read_only
            && self
                .work_paths
                .writes()
                .iter()
                .any(|p| covers(&path, &self.key(&self.file_name(p))))
    }

    pub(crate) fn incomplete_scan(&self) -> Option<&str> {
        // Older snapshots had no discovery status. A new failed discovery
        // explicitly reserves no implicit inputs and still checks all aliases.
        (self.lock_project || !self.access_scanned || self.runtime_scanned.is_none()).then(|| {
            self.scan_warning
                .as_deref()
                .unwrap_or("旧记录缺少完整核验结果")
        })
    }

    fn reservations(&self) -> Vec<(String, bool)> {
        let mut paths = Vec::new();
        if self.work_paths.is_empty() {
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
        paths.extend(
            self.automatic_runtime_reads
                .iter()
                .map(|p| (self.key(&self.file_name(p)), true)),
        );
        paths.extend(
            self.alias_reservations
                .iter()
                .map(|alias| (self.key(&alias.path), alias.read_only || self.read_only)),
        );
        paths
    }

    fn runtime_ancestors(&self) -> Option<Vec<String>> {
        if !self.plan.within_project || self.plan.coordination_only {
            return Some(Vec::new());
        }
        let root = self.project_root.as_deref()?;
        let mut relative = if self.key(root) == self.key(&self.task_dir) {
            String::new()
        } else if self.plan.profile_id == LOCAL_PROFILE {
            Path::new(&self.task_dir)
                .strip_prefix(root)
                .ok()?
                .to_str()?
                .replace('\\', "/")
        } else {
            self.task_dir
                .strip_prefix(&format!("{}/", root.trim_end_matches('/')))?
                .to_owned()
        };
        let mut ancestors = Vec::new();
        loop {
            ancestors.push(if relative.is_empty() {
                ".".to_owned()
            } else {
                relative.clone()
            });
            if ancestors.len() > 64 {
                return None;
            }
            if relative.is_empty() {
                break;
            }
            relative = relative
                .rsplit_once('/')
                .map_or(String::new(), |(parent, _)| parent.to_owned());
        }
        Some(ancestors)
    }

    pub(crate) fn conflicts_with(&self, other: &Self) -> bool {
        self.conflict_path(other).is_some()
    }

    pub(super) fn conflict_path(&self, other: &Self) -> Option<String> {
        if (!self.may_write() && !other.may_write())
            || self.plan.profile_id != other.plan.profile_id
            || self.plan.project_id == DEFAULT_PROJECT_ID
            || other.plan.project_id == DEFAULT_PROJECT_ID
        {
            return None;
        }
        if let Some(reason) = self.incomplete_scan().or_else(|| other.incomplete_scan()) {
            return Some(format!("同一执行环境中的路径（{reason}）"));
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
fn local_resolve(root: &str, relative: &str) -> Option<String> {
    let mut path = Path::new(root).to_owned();
    let mut missing = false;
    for part in relative.split('/') {
        path.push(part);
        if missing {
            continue;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                path = std::fs::canonicalize(&path).ok()?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if !path.parent().is_some_and(Path::is_dir) {
                    return None;
                }
                missing = true;
            }
            Err(_) => return None,
        }
    }
    local_text(&path).ok()
}

const MAX_SCAN_ENTRIES: usize = 100_000;
const MAX_SCAN_ALIASES: usize = 200;
const MAX_SCAN_BYTES: usize = 24_000;
const SCAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(9);

fn local_virtual_envs(root: &str, ancestors: &[String]) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let mut count = 0usize;
    let started = std::time::Instant::now();
    let is_environment = |dir: &Path| -> Option<bool> {
        let marker = dir.join("pyvenv.cfg");
        match std::fs::symlink_metadata(&marker) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(false),
            Err(_) => return None,
        }
        Some(std::fs::metadata(marker).ok()?.is_file())
    };
    for parent in ancestors {
        let dir = Path::new(root).join(parent.replace('/', std::path::MAIN_SEPARATOR_STR));
        if is_environment(&dir)? && !found.contains(parent) {
            found.push(parent.clone());
        }
        for entry in std::fs::read_dir(&dir).ok()? {
            count += 1;
            if count > 4096 || started.elapsed() > SCAN_TIMEOUT {
                return None;
            }
            let entry = entry.ok()?;
            let metadata = std::fs::symlink_metadata(entry.path()).ok()?;
            if metadata.is_file() {
                continue;
            }
            let target = match std::fs::metadata(entry.path()) {
                Ok(target) => target,
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && metadata.file_type().is_symlink() =>
                {
                    continue;
                }
                Err(_) => return None,
            };
            if !target.is_dir() {
                continue;
            }
            if is_environment(&entry.path())? {
                let name = entry.file_name().into_string().ok()?;
                let relative = if parent == "." {
                    name
                } else {
                    format!("{parent}/{name}")
                };
                if workspace::relative_subdirectory(&relative).ok().as_deref()
                    != Some(relative.as_str())
                {
                    return None;
                }
                if !found.contains(&relative) {
                    found.push(relative);
                }
            }
            if found.len() > 192 || found.iter().map(String::len).sum::<usize>() > MAX_SCAN_BYTES {
                return None;
            }
        }
    }
    found.sort_unstable();
    Some(found)
}

fn parse_virtual_envs(bytes: &[u8], ancestors: &[String]) -> Option<Vec<String>> {
    let result: Vec<String> = serde_json::from_slice(bytes).ok()?;
    let mut seen = std::collections::HashSet::new();
    (result.len() <= 192
        && result.iter().map(String::len).sum::<usize>() <= MAX_SCAN_BYTES
        && result.iter().all(|path| {
            let valid = path == "."
                || workspace::relative_subdirectory(path).ok().as_deref() == Some(path.as_str());
            let parent = path.rsplit_once('/').map_or(".", |(parent, _)| parent);
            valid
                && (ancestors.contains(path) || ancestors.iter().any(|a| a == parent))
                && seen.insert(path)
        }))
    .then_some(result)
}

fn python_scan(body: &str, args: &str) -> String {
    let body = body.replace('\n', "\n    ");
    let python = format!(
        r#"import json, os, stat, sys, time
if sys.version_info < (3, 10): sys.exit(10)
root = sys.argv[1]
try:
    if os.path.realpath(root, strict=True) != root: sys.exit(11)
    {body}
except PermissionError:
    sys.exit(12)
except FileNotFoundError:
    sys.exit(13)"#
    );
    format!("python3 -I -B -c {} {args}", shell_quote(&python))
}

fn guest_virtual_envs(root: &str, ancestors: &[String]) -> String {
    let args = std::iter::once(root)
        .chain(ancestors.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    let python = r#"found = []
start = time.monotonic()
count = 0
def is_environment(directory):
    marker = os.path.join(directory, 'pyvenv.cfg')
    try:
        os.lstat(marker)
    except FileNotFoundError:
        return False
    return stat.S_ISREG(os.stat(marker).st_mode)
for parent in sys.argv[2:]:
    directory = os.path.join(root, parent)
    if is_environment(directory) and parent not in found:
        found.append(parent)
    with os.scandir(directory) as entries:
        for entry in entries:
            count += 1
            if count > 4096: sys.exit(15)
            if time.monotonic() - start > 9: sys.exit(14)
            try:
                metadata = entry.stat(follow_symlinks=True)
            except FileNotFoundError:
                if entry.is_symlink(): continue
                raise
            if stat.S_ISDIR(metadata.st_mode) and is_environment(entry.path):
                relative = entry.name if parent == '.' else parent + '/' + entry.name
                if relative not in found: found.append(relative)
            if len(found) > 192:
                sys.exit(16)
result = json.dumps(sorted(found), ensure_ascii=True)
if len(result.encode('utf-8')) > 24000:
    sys.exit(19)
print(result, end='')"#;
    python_scan(python, &args)
}

fn local_scan(root: &str, files: &[String]) -> Result<Vec<Vec<String>>> {
    use std::collections::HashSet;
    let start = std::time::Instant::now();
    let mut count = 0usize;
    let mut total = 0usize;
    let mut result = Vec::new();
    for file in files {
        let target = local_resolve(root, file).context("无法解析声明路径或其链接目标")?;
        let mut aliases = vec![target.clone()];
        let mut pending = vec![std::path::PathBuf::from(&target)];
        let mut seen = HashSet::new();
        while let Some(dir) = pending.pop() {
            ensure!(start.elapsed() <= SCAN_TIMEOUT, "链接扫描超过 9 秒");
            let metadata = match std::fs::metadata(&dir) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err).context("无法读取扫描目录属性"),
            };
            if !metadata.is_dir() || !seen.insert(dir.clone()) {
                continue;
            }
            for entry in std::fs::read_dir(dir).context("无法列出扫描目录")? {
                ensure!(start.elapsed() <= SCAN_TIMEOUT, "链接扫描超过 9 秒");
                ensure!(count < MAX_SCAN_ENTRIES, "扫描超过 10 万个目录项");
                count += 1;
                let path = entry?.path();
                let metadata = std::fs::symlink_metadata(&path)?;
                #[cfg(windows)]
                let link = {
                    use std::os::windows::fs::MetadataExt;
                    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                };
                #[cfg(not(windows))]
                let link = metadata.file_type().is_symlink();
                if link {
                    let resolved =
                        std::fs::canonicalize(&path).context("链接悬空或目标不可访问")?;
                    aliases.push(local_text(&path)?);
                    aliases.push(local_text(&resolved)?);
                    if std::fs::metadata(&resolved)?.is_dir() {
                        pending.push(resolved);
                    }
                } else if metadata.is_dir() {
                    pending.push(path);
                }
                ensure!(
                    aliases.len() <= MAX_SCAN_ALIASES,
                    "单项扫描超过 200 个链接路径"
                );
            }
        }
        aliases.sort_unstable();
        aliases.dedup();
        total += aliases.iter().map(String::len).sum::<usize>();
        ensure!(total <= MAX_SCAN_BYTES, "链接结果超过 24 KB");
        result.push(aliases);
    }
    Ok(result)
}

fn parse_guest_paths(bytes: &[u8], expected: usize) -> Option<Vec<Vec<String>>> {
    if bytes.len() > 32768 {
        return None;
    }
    let paths: Vec<Vec<String>> = serde_json::from_slice(bytes).ok()?;
    (paths.len() == expected
        && paths.iter().all(|group| {
            !group.is_empty()
                && group.len() <= MAX_SCAN_ALIASES
                && group.iter().all(|path| {
                    path.starts_with('/')
                        && (path == "/" || path[1..].split('/').all(|part| !part.is_empty()))
                        && path.split('/').all(|part| part != "." && part != "..")
                        && super::super::validate_line(path, "调度路径", 8192).is_ok()
                })
        }))
    .then_some(paths)
}

fn guest_resolve(root: &str, files: &[String]) -> String {
    let args = std::iter::once(root)
        .chain(files.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    let python = r#"out = []
start = time.monotonic()
count = 0
for name in sys.argv[2:]:
    current = root
    missing = False
    for part in name.split('/'):
        if not missing and (not stat.S_ISDIR(os.stat(current).st_mode) or not os.access(current, os.X_OK)):
            sys.exit(12)
        current = os.path.join(current, part)
        if not missing:
            try:
                os.lstat(current)
            except FileNotFoundError:
                missing = True
            else:
                current = os.path.realpath(current, strict=True)
    aliases = {current}
    pending = [current] if not missing and stat.S_ISDIR(os.stat(current).st_mode) else []
    seen = set()
    while pending:
        if time.monotonic() - start > 9:
            sys.exit(14)
        directory = pending.pop()
        if directory in seen:
            continue
        seen.add(directory)
        with os.scandir(directory) as entries:
            for entry in entries:
                count += 1
                if count > 100000: sys.exit(17)
                if time.monotonic() - start > 9: sys.exit(14)
                if entry.is_symlink():
                    target = os.path.realpath(entry.path, strict=True)
                    aliases.update((entry.path, target))
                    if stat.S_ISDIR(os.stat(target).st_mode):
                        pending.append(target)
                elif entry.is_dir(follow_symlinks=False):
                    pending.append(entry.path)
                if len(aliases) > 200:
                    sys.exit(18)
    out.append(sorted(aliases))
result = json.dumps(out, ensure_ascii=True)
if len(result.encode('utf-8')) > 24000:
    sys.exit(19)
print(result, end='')"#;
    python_scan(python, &args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_response_must_be_complete_absolute_and_normalized() {
        assert_eq!(
            parse_guest_paths(br#"[["/usr/bin/python"], ["/tmp/new"]]"#, 2)
                .unwrap()
                .len(),
            2
        );
        for data in [
            br#"[["relative"]]"#.as_slice(),
            br#"[["/tmp/../etc"]]"#,
            br#"[["/tmp//file"]]"#,
            br#"[["/a"], ["/b"]]"#,
            br#"[["/a\nname"]]"#,
            br#"[[]]"#,
        ] {
            assert!(parse_guest_paths(data, 1).is_none());
        }
        let candidates = vec![".".to_owned()];
        assert_eq!(
            parse_virtual_envs(br#"[".venv"]"#, &candidates).unwrap(),
            [".venv"]
        );
        assert!(parse_virtual_envs(br#"["../outside"]"#, &candidates).is_none());
        assert!(parse_virtual_envs(br#"[".venv", ".venv"]"#, &candidates).is_none());
    }

    #[tokio::test]
    async fn alias_targets_preserve_read_write_modes_and_survive_reload() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().to_str().unwrap();
        let plan = WorkspacePlan {
            project_id: "project".into(),
            profile_id: LOCAL_PROFILE.into(),
            project_root: Some(root.into()),
            task_dir: root.into(),
            within_project: true,
            coordination_only: false,
        };
        let base = ResolvedWorkspace::resolve(&plan, root, None).await?;
        let mut first = base.clone();
        first.work_paths = WorkPaths::split(vec!["venv".into()], vec!["out/a".into()])?;
        let mut second = base.clone();
        second.work_paths = WorkPaths::split(vec!["venv/python".into()], vec!["out/b".into()])?;
        let target = base.file_name("shared/python");
        second.alias_reservations.push(AliasReservation {
            path: target.clone(),
            read_only: true,
        });
        let mut writer = base.clone();
        writer.work_paths = WorkPaths::split(Vec::new(), vec!["shared/python".into()])?;
        assert!(!first.conflicts_with(&second));
        assert!(second.conflicts_with(&writer));
        let loaded: ResolvedWorkspace = serde_json::from_slice(&serde_json::to_vec(&second)?)?;
        assert!(loaded.conflicts_with(&writer));
        let mut old = serde_json::to_value(&base)?;
        old.as_object_mut().unwrap().remove("alias_reservations");
        assert!(serde_json::from_value::<ResolvedWorkspace>(old)?.conflicts_with(&second));
        second.read_only = true;
        writer.read_only = true;
        assert!(!second.conflicts_with(&writer));
        let mut unknown = base.clone();
        unknown.lock_project = true;
        let mut separate = base.clone();
        separate.task_dir = base.file_name("independent");
        separate.project_root = Some(separate.task_dir.clone());
        separate.work_paths = WorkPaths::split(vec![], vec!["out".into()])?;
        assert!(unknown.conflicts_with(&separate));
        unknown.read_only = true;
        assert!(unknown.conflicts_with(&separate));
        separate.read_only = true;
        assert!(!unknown.conflicts_with(&separate));
        unknown.read_only = false;
        unknown.lock_project = false;
        let mut legacy = serde_json::to_value(&unknown)?;
        legacy.as_object_mut().unwrap().remove("access_scanned");
        separate.read_only = false;
        assert!(serde_json::from_value::<ResolvedWorkspace>(legacy)?.conflicts_with(&separate));
        Ok(())
    }

    #[test]
    #[ignore = "requires CAPTERM_TEST_SSH_HOST and an authenticated SSH client"]
    fn real_ssh_scans_nested_aliases_and_fails_closed() -> Result<()> {
        use base64::Engine;
        use std::io::Write;
        use std::process::{Command, Stdio};
        let host = std::env::var("CAPTERM_TEST_SSH_HOST")?;
        let scan = guest_resolve(
            "__CAPTERM_ROOT__",
            &["read".into(), "alias".into(), ".venv".into()],
        );
        let discover = guest_virtual_envs("__CAPTERM_ROOT__", &[".".into()]);
        let dangling = guest_resolve("__CAPTERM_ROOT__", &["broken".into()]);
        let encode = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let driver = format!(
            r#"import base64, json, os, subprocess, tempfile
scan = base64.b64decode('{scan}').decode()
broken = base64.b64decode('{broken}').decode()
discover = base64.b64decode('{discover}').decode()
with tempfile.TemporaryDirectory(prefix='capterm-alias-test-') as temp:
    root = os.path.join(temp, 'project')
    external = os.path.join(temp, 'external')
    os.makedirs(os.path.join(root, 'read', 'nested'))
    os.makedirs(external)
    target = os.path.join(external, 'shared')
    with open(target, 'w') as f: f.write('fixture')
    os.makedirs(os.path.join(root, '.venv', 'bin'))
    with open(os.path.join(root, '.venv', 'pyvenv.cfg'), 'w') as f: f.write('home = python\n')
    os.symlink(target, os.path.join(root, '.venv', 'bin', 'python'))
    os.makedirs(os.path.join(root, 'venv'))
    os.makedirs(os.path.join(root, 'python-3.12'))
    with open(os.path.join(root, 'python-3.12', 'pyvenv.cfg'), 'w') as f: f.write('home = python\n')
    os.makedirs(os.path.join(external, 'folder'))
    os.symlink(target, os.path.join(external, 'folder', 'bridge'))
    os.symlink(os.path.join(root, 'read'), os.path.join(external, 'folder', 'cycle'))
    os.symlink(os.path.join(external, 'folder'), os.path.join(root, 'read', 'nested', 'dirlink'))
    os.symlink(target, os.path.join(root, 'alias'))
    os.makedirs(os.path.join(root, 'broken'))
    os.symlink(os.path.join(temp, 'missing'), os.path.join(root, 'broken', 'dangling'))
    result = subprocess.run(['sh', '-c', scan.replace('__CAPTERM_ROOT__', root)], capture_output=True, text=True, check=True)
    failed = subprocess.run(['sh', '-c', broken.replace('__CAPTERM_ROOT__', root)], capture_output=True, text=True)
    found = subprocess.run(['sh', '-c', discover.replace('__CAPTERM_ROOT__', root)], capture_output=True, text=True, check=True)
    print(json.dumps({{'root': root, 'target': target, 'paths': json.loads(result.stdout), 'found': json.loads(found.stdout), 'broken_rejected': failed.returncode != 0}}))
"#,
            scan = encode(&scan),
            broken = encode(&dangling),
            discover = encode(&discover)
        );
        let mut child = Command::new("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=8",
                &host,
                "python3",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(driver.as_bytes())?;
        let result = child.wait_with_output()?;
        ensure!(
            result.status.success(),
            "SSH fixture failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        let root = output["root"].as_str().context("fixture root")?;
        let target = output["target"].as_str().context("fixture target")?;
        assert_eq!(output["broken_rejected"], true);
        let found = parse_virtual_envs(&serde_json::to_vec(&output["found"])?, &[".".into()])
            .context("invalid runtime discovery")?;
        assert_eq!(found, [".venv", "python-3.12"]);
        let groups = parse_guest_paths(&serde_json::to_vec(&output["paths"])?, 3)
            .context("invalid scan output")?;
        assert!(groups[0].contains(&target.to_owned()));
        assert!(groups[1].contains(&target.to_owned()));
        assert!(groups[2].contains(&target.to_owned()));
        let plan = WorkspacePlan {
            project_id: "ssh-project".into(),
            profile_id: "ssh-test".into(),
            project_root: Some(root.into()),
            task_dir: root.into(),
            within_project: true,
            coordination_only: false,
        };
        let base = ResolvedWorkspace {
            plan,
            work_paths: WorkPaths::default(),
            input_paths: vec![],
            automatic_runtime_reads: vec![],
            runtime_scanned: Some(true),
            alias_reservations: vec![],
            access_scanned: true,
            lock_project: false,
            scan_warning: None,
            task_dir: root.into(),
            cli_dir: root.into(),
            project_root: Some(root.into()),
            account: "fixture".into(),
            bot_rules_digest: None,
            read_only: false,
        };
        let mut reader = base.clone();
        reader.work_paths = WorkPaths::split(vec![], vec!["out/a".into()])?;
        reader.automatic_runtime_reads = found;
        reader.alias_reservations = groups[2]
            .iter()
            .cloned()
            .map(|path| AliasReservation {
                path,
                read_only: true,
            })
            .collect();
        let mut writer = base.clone();
        writer.work_paths = WorkPaths::split(vec![], vec!["alias".into()])?;
        writer.alias_reservations = groups[1]
            .iter()
            .cloned()
            .map(|path| AliasReservation {
                path,
                read_only: false,
            })
            .collect();
        assert!(reader.conflicts_with(&writer));
        writer.work_paths = WorkPaths::split(vec!["alias".into()], vec!["out/b".into()])?;
        for alias in &mut writer.alias_reservations {
            alias.read_only = true;
        }
        assert!(!reader.conflicts_with(&writer));
        if let Ok(project) = std::env::var("CAPTERM_TEST_SSH_PROJECT") {
            let candidates = vec![".".to_owned()];
            let discovery = guest_virtual_envs(&project, &candidates);
            let mut child = Command::new("ssh")
                .args([
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=8",
                    &host,
                    "sh",
                    "-s",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(discovery.as_bytes())?;
            let found = child.wait_with_output()?;
            ensure!(
                found.status.success(),
                "SSH runtime discovery failed: {}",
                String::from_utf8_lossy(&found.stderr)
            );
            ensure!(
                parse_virtual_envs(&found.stdout, &candidates)
                    .is_some_and(|v| v.contains(&".venv".to_owned())),
                "project virtual environment was not discovered"
            );
            let script = guest_resolve(&project, &[".venv".into()]);
            let mut child = Command::new("ssh")
                .args([
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=8",
                    &host,
                    "sh",
                    "-s",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            child.stdin.take().unwrap().write_all(script.as_bytes())?;
            let output = child.wait_with_output()?;
            ensure!(
                output.status.success(),
                "SSH project scan failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let paths =
                parse_guest_paths(&output.stdout, 1).context("invalid project scan output")?;
            ensure!(
                paths[0]
                    .iter()
                    .any(|path| path.ends_with("/.venv/bin/python")),
                "Python link not found"
            );
            if let Ok(expected) = std::env::var("CAPTERM_TEST_SSH_TARGET") {
                ensure!(
                    paths[0].contains(&expected),
                    "expected interpreter target not found"
                );
            }
            eprintln!("verified {} aliases in {project}/.venv", paths[0].len());
        }
        Ok(())
    }
}
