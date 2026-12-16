use std::{
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::oneshot,
    time::timeout,
};

use crate::ssh::{TaskExit, TaskInput, TaskOutput};

use super::{BotCli, NativeInvocation};

#[cfg(windows)]
#[path = "worker/windows.rs"]
mod windows;

const OUTPUT_CHUNK: usize = 16 * 1024;
const EXIT_DRAIN: Duration = Duration::from_secs(2);

pub(crate) async fn run_local<F>(
    cli: BotCli,
    working_dir: &str,
    invocation: NativeInvocation,
    mut cancel: oneshot::Receiver<()>,
    on_output: impl FnMut(TaskOutput) -> F,
) -> Result<TaskExit>
where
    F: Future<Output = ()>,
{
    if cancellation_requested(&mut cancel) {
        return Ok(TaskExit::Cancelled);
    }
    let directory = local_directory(working_dir)?;
    let mut command = native_command(cli, &invocation.executable, &directory)?;
    let patch = if let Some(content) = &invocation.dsh_model_patch {
        let mut version_command = native_command(cli, &invocation.executable, &directory)?;
        version_command.arg("--version");
        let version = capture_local(
            version_command,
            &[],
            &mut cancel,
            Duration::from_secs(12),
            8192,
        )
        .await?;
        if matches!(version.exit, TaskExit::Cancelled) {
            return Ok(TaskExit::Cancelled);
        }
        ensure!(
            version.exit == TaskExit::Exited(0),
            "无法读取本机 DeepSeek Harness 版本"
        );
        let version = String::from_utf8_lossy(&version.stdout);
        let version = version.trim().trim_start_matches('v');
        let minimum = semver::Version::parse("0.2.1-rc.5")?;
        ensure!(
            semver::Version::parse(version).is_ok_and(|version| version >= minimum),
            "DeepSeek Harness 指定模型需要 0.2.1-rc.5 或更新版"
        );
        let patch = tempfile::NamedTempFile::with_suffix(".patch.yml")
            .context("创建 DeepSeek Harness 模型配置")?;
        tokio::fs::write(patch.path(), content)
            .await
            .context("写入 DeepSeek Harness 模型配置")?;
        command.arg("--patch").arg(patch.path());
        Some(patch)
    } else {
        None
    };
    command.args(&invocation.args);
    if invocation.disable_python_bytecode {
        command.env("PYTHONDONTWRITEBYTECODE", "1");
    }
    if let Some((key, value)) = invocation.permission_env {
        command.env(key, value);
    }
    if cli == BotCli::Custom {
        if let Some(model) = &invocation.custom_model {
            command.env("CAPTERM_BOT_MODEL", model);
        } else {
            command.env_remove("CAPTERM_BOT_MODEL");
        }
    }

    let result = run_process(command, &invocation.input, &mut cancel, on_output).await;
    drop(patch);
    result.with_context(|| format!("运行本机 {}", cli.label()))
}

pub(super) struct CapturedProcess {
    pub(super) exit: TaskExit,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

pub(super) async fn capture_local(
    command: Command,
    input: &[u8],
    cancel: &mut oneshot::Receiver<()>,
    duration: Duration,
    max_output: usize,
) -> Result<CapturedProcess> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exceeded = false;
    let result = timeout(
        duration,
        run_process(command, input, cancel, |output| {
            let (buffer, content) = match output {
                TaskOutput::Stdout(content) => (&mut stdout, content),
                TaskOutput::Stderr(content) => (&mut stderr, content),
            };
            if buffer.len() + content.len() <= max_output {
                buffer.extend_from_slice(&content);
            } else {
                exceeded = true;
            }
            std::future::ready(())
        }),
    )
    .await
    .context("等待本机 CLI 超时")??;
    ensure!(!exceeded, "本机 CLI 探测输出过长");
    Ok(CapturedProcess {
        exit: result,
        stdout,
        stderr,
    })
}

pub(crate) fn local_directory(directory: &str) -> Result<PathBuf> {
    let path = expand_home(directory)?;
    let path = std::path::absolute(path).context("无法解析本机工作目录")?;
    ensure!(path.is_dir(), "本机工作目录不存在：{}", path.display());
    Ok(path)
}

fn expand_home(path: &str) -> Result<PathBuf> {
    if path == "~" || path.starts_with("~/") || (cfg!(windows) && path.starts_with("~\\")) {
        let home = dirs::home_dir().context("找不到本机用户目录")?;
        Ok(path
            .get(2..)
            .map_or_else(|| home.clone(), |suffix| home.join(suffix)))
    } else {
        Ok(PathBuf::from(path))
    }
}

pub(super) fn native_command(cli: BotCli, executable: &str, working_dir: &Path) -> Result<Command> {
    let directories = candidate_dirs();
    let launch = find_executable(cli, executable, working_dir, &directories)?;
    let mut command = launch.on_path(&directories)?;
    command.current_dir(working_dir);
    Ok(command)
}

pub(super) fn find_executable(
    cli: BotCli,
    executable: &str,
    working_dir: &Path,
    directories: &[PathBuf],
) -> Result<Launch> {
    let executable = if executable.trim().is_empty() {
        cli.executable()
    } else {
        executable.trim()
    };
    ensure!(!executable.is_empty(), "请填写自定义 CLI 的本机可执行文件");
    let launch = if executable == cli.executable() {
        resolve_launch(cli, directories)
    } else {
        let path = expand_home(executable)?;
        let explicit =
            path.is_absolute() || path.components().count() > 1 || executable.starts_with('.');
        if explicit {
            let path = if path.is_absolute() {
                path
            } else {
                working_dir.join(path)
            };
            resolve_explicit(cli, &path, directories)
        } else {
            directories
                .iter()
                .find_map(|directory| resolve_explicit(cli, &directory.join(&path), directories))
        }
    }
    .with_context(|| format!("找不到本机可执行文件 {executable}"))?;
    Ok(launch)
}

#[cfg(windows)]
fn resolve_explicit(cli: BotCli, path: &Path, directories: &[PathBuf]) -> Option<Launch> {
    let extension = path.extension().and_then(|extension| extension.to_str());
    match extension.map(str::to_ascii_lowercase).as_deref() {
        None => {
            let native = path.with_extension("exe");
            native.is_file().then(|| Launch::native(native))
        }
        Some("exe" | "com") => path.is_file().then(|| Launch::native(path.to_owned())),
        Some("cmd" | "ps1")
            if cli != BotCli::Custom
                && path.is_file()
                && path
                    .file_stem()
                    .is_some_and(|stem| stem.eq_ignore_ascii_case(cli.executable())) =>
        {
            resolve_npm(cli, path.parent()?, directories).or_else(|| {
                (cli == BotCli::Dsh)
                    .then(|| resolve_desktop_dsh(path))
                    .flatten()
            })
        }
        _ => None,
    }
}

#[cfg(unix)]
fn resolve_explicit(_cli: BotCli, path: &Path, _directories: &[PathBuf]) -> Option<Launch> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = path.metadata().ok()?;
    (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .then(|| Launch::native(path.to_owned()))
}

fn cancellation_requested(cancel: &mut oneshot::Receiver<()>) -> bool {
    !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty))
}

pub(super) async fn run_process<F>(
    command: Command,
    input: &[u8],
    cancel: &mut oneshot::Receiver<()>,
    on_output: impl FnMut(TaskOutput) -> F,
) -> Result<TaskExit>
where
    F: Future<Output = ()>,
{
    run_process_input(command, TaskInput::fixed(input), cancel, on_output).await
}

pub(super) async fn run_process_input<F>(
    mut command: Command,
    input: TaskInput<'_>,
    cancel: &mut oneshot::Receiver<()>,
    on_output: impl FnMut(TaskOutput) -> F,
) -> Result<TaskExit>
where
    F: Future<Output = ()>,
{
    if cancellation_requested(cancel) {
        return Ok(TaskExit::Cancelled);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let (mut child, tree) = spawn_tree(&mut command).context("无法启动本机 CLI 任务进程")?;
    let mut tree = Some(tree);
    let mut stdin = child.stdin.take().context("无法打开本机 CLI 的标准输入")?;
    let stdout = child.stdout.take().context("无法打开本机 CLI 的标准输出")?;
    let stderr = child.stderr.take().context("无法打开本机 CLI 的标准错误")?;
    let writing = async move {
        match stdin.write_all(input.initial).await {
            Ok(()) => {
                if let Some(after_output) = input.after_output
                    && let Ok(Some(bytes)) = after_output.await
                {
                    let _ = stdin.write_all(bytes).await;
                }
            }
            Err(error) if error.kind() == ErrorKind::BrokenPipe => (),
            Err(error) => return Err(error).context("写入本机 CLI 任务输入"),
        }
        Ok(())
    };
    let streams = async {
        tokio::try_join!(writing, pump_output(stdout, stderr, on_output))?;
        Ok::<(), anyhow::Error>(())
    };
    tokio::pin!(streams);
    let exit = tokio::select! {
        biased;
        _ = &mut *cancel => None,
        status = child.wait() => {
            let status = status.context("等待本机 CLI 退出")?;
            // Stop tracking the group once its leader is reaped. Unix can reuse the group ID.
            tree.take().expect("active process tree").finish();
            tokio::select! {
                biased;
                _ = &mut *cancel => Some(status),
                drained = timeout(EXIT_DRAIN, &mut streams) => {
                    if let Ok(result) = drained { result?; }
                    Some(status)
                }
            }
        }
        result = &mut streams => {
            result?;
            tokio::select! {
                biased;
                _ = &mut *cancel => None,
                status = child.wait() => Some(status.context("等待本机 CLI 退出")?),
            }
        }
    };
    if let Some(status) = exit {
        if let Some(tree) = tree {
            tree.finish();
        }
        Ok(task_status(status))
    } else {
        let mut tree = tree.expect("active process tree");
        let stopped = tree.stop();
        let reaped = timeout(EXIT_DRAIN, child.wait())
            .await
            .is_ok_and(|result| result.is_ok());
        Ok(if stopped && reaped {
            TaskExit::Cancelled
        } else {
            TaskExit::CancellationUnconfirmed
        })
    }
}

async fn pump_output<F>(
    mut stdout: impl AsyncRead + Unpin,
    mut stderr: impl AsyncRead + Unpin,
    mut on_output: impl FnMut(TaskOutput) -> F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let mut stdout_open = true;
    let mut stderr_open = true;
    let mut stdout_buffer = vec![0; OUTPUT_CHUNK];
    let mut stderr_buffer = vec![0; OUTPUT_CHUNK];
    while stdout_open || stderr_open {
        tokio::select! {
            read = stdout.read(&mut stdout_buffer), if stdout_open => {
                let count = read.context("读取本机 CLI 标准输出")?;
                stdout_open = count != 0;
                if stdout_open {
                    on_output(TaskOutput::Stdout(stdout_buffer[..count].to_vec())).await;
                }
            }
            read = stderr.read(&mut stderr_buffer), if stderr_open => {
                let count = read.context("读取本机 CLI 标准错误")?;
                stderr_open = count != 0;
                if stderr_open {
                    on_output(TaskOutput::Stderr(stderr_buffer[..count].to_vec())).await;
                }
            }
        }
    }
    Ok(())
}

fn task_status(status: ExitStatus) -> TaskExit {
    if let Some(code) = status.code() {
        return TaskExit::Exited(code as u32);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return TaskExit::Signaled(signal.to_string());
        }
    }
    TaskExit::Signaled(status.to_string())
}

#[cfg(windows)]
pub(super) use windows::spawn_tree;

#[cfg(unix)]
pub(super) fn spawn_tree(
    command: &mut Command,
) -> Result<(tokio::process::Child, UnixProcessGroup)> {
    let child = command.process_group(0).spawn()?;
    let pid = child.id().context("本机 CLI 进程缺少 ID")?;
    Ok((child, UnixProcessGroup(i32::try_from(pid)?)))
}

#[cfg(unix)]
pub(super) struct UnixProcessGroup(i32);

#[cfg(unix)]
impl UnixProcessGroup {
    pub(super) fn finish(mut self) {
        self.0 = 0;
    }

    pub(super) fn stop(&mut self) -> bool {
        if self.0 == 0 {
            return true;
        }
        // The child starts as the leader of a new process group owned by this invocation.
        let result = unsafe { libc::killpg(self.0, libc::SIGKILL) };
        let stopped =
            result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if stopped {
            self.0 = 0;
        }
        stopped
    }
}

#[cfg(unix)]
impl Drop for UnixProcessGroup {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) struct Launch {
    program: PathBuf,
    entry: Option<PathBuf>,
    dsh_desktop: bool,
}

impl Launch {
    pub(super) fn on_path(&self, directories: &[PathBuf]) -> Result<Command> {
        let sibling = self.entry.as_deref().unwrap_or(&self.program).parent();
        let path = env::join_paths(
            sibling
                .into_iter()
                .chain(directories.iter().map(PathBuf::as_path)),
        )
        .context("无法构建本机 CLI 搜索路径")?;
        let mut command = self.command();
        command.env("PATH", path);
        Ok(command)
    }
    fn native(program: PathBuf) -> Self {
        Self {
            program,
            entry: None,
            dsh_desktop: false,
        }
    }

    pub(super) fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        if let Some(entry) = &self.entry {
            if self.dsh_desktop {
                command
                    .env("ELECTRON_RUN_AS_NODE", "1")
                    .arg("--expose-internals")
                    .arg(entry.join("dsh/node_modules/@deepseek-ai/dsh-desktop-host/lib/cli.js"));
            } else {
                command.arg(entry);
            }
        }
        command
    }

    pub(super) fn files(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.program.as_path()).chain(self.entry.as_deref())
    }
}

pub(super) fn candidate_dirs() -> Vec<PathBuf> {
    let paths = env::var_os("PATH").unwrap_or_default();
    let mut directories = env::split_paths(&paths)
        .filter(|directory| directory.is_absolute())
        .collect::<Vec<_>>();
    #[cfg(windows)]
    if let Some(app_data) = dirs::config_dir() {
        directories.push(app_data.join("npm"));
    }
    #[cfg(unix)]
    {
        if let Some(home) = dirs::home_dir() {
            for directory in [
                ".local/bin",
                ".opencode/bin",
                ".npm-global/bin",
                ".cargo/bin",
            ] {
                directories.push(home.join(directory));
            }
        }
        directories.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    }
    directories
}

pub(crate) fn interactive_local_command(
    cli: BotCli,
    executable: &str,
    directory: &Path,
) -> Result<Vec<String>> {
    let launch = find_executable(cli, executable, directory, &candidate_dirs())?;
    #[cfg(windows)]
    if launch.dsh_desktop {
        let launcher = launch
            .program
            .parent()
            .context("找不到 DeepSeek Harness 安装目录")?
            .join("resources/runtime/cli/bin/dsh.cmd");
        let path = launcher.to_str().context("CLI 路径不是 UTF-8")?;
        super::validate_line(path, "CLI 路径", 4096)?;
        return Ok(vec![path.to_owned()]);
    }
    let command = launch.command();
    let command = command.as_std();
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|value| {
            let value = value.to_str().context("CLI 路径不是 UTF-8")?;
            super::validate_line(value, "CLI 路径", 4096)?;
            Ok(value.to_owned())
        })
        .collect()
}

#[cfg(not(windows))]
pub(super) fn resolve_launch(cli: BotCli, directories: &[PathBuf]) -> Option<Launch> {
    use std::os::unix::fs::PermissionsExt;

    directories.iter().find_map(|directory| {
        let program = directory.join(cli.executable());
        let metadata = program.metadata().ok()?;
        (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
            .then(|| Launch::native(program))
    })
}

#[cfg(windows)]
pub(super) fn resolve_launch(cli: BotCli, directories: &[PathBuf]) -> Option<Launch> {
    let executable = format!("{}.exe", cli.executable());
    for directory in directories {
        let direct = directory.join(&executable);
        if direct.is_file() {
            return Some(Launch::native(direct));
        }
        if let Some(launch) = resolve_npm(cli, directory, directories) {
            return Some(launch);
        }
        if cli == BotCli::Dsh
            && let Some(launch) = resolve_desktop_dsh(&directory.join("dsh.cmd"))
        {
            return Some(launch);
        }
    }
    if cli == BotCli::Dsh {
        let directory = dirs::data_local_dir()?.join("Programs/DeepSeek Harness");
        return resolve_desktop_dsh(&directory.join("resources/runtime/cli/bin/dsh.cmd"));
    }
    None
}

#[cfg(windows)]
fn resolve_npm(cli: BotCli, directory: &Path, directories: &[PathBuf]) -> Option<Launch> {
    let shim = cli.executable();
    if !directory.join(format!("{shim}.cmd")).is_file()
        && !directory.join(format!("{shim}.ps1")).is_file()
    {
        return None;
    }
    let modules = directory.join("node_modules");
    let package = match cli {
        BotCli::Codex => {
            for (arch, target) in [("x64", "x86_64"), ("arm64", "aarch64")] {
                let package = format!(
                    "@openai/codex-win32-{arch}/vendor/{target}-pc-windows-msvc/bin/codex.exe"
                );
                for root in [&modules, &modules.join("@openai/codex/node_modules")] {
                    let path = root.join(&package);
                    if path.is_file() {
                        return Some(Launch::native(path));
                    }
                }
            }
            "@openai/codex/bin/codex.js"
        }
        BotCli::Claude => {
            let program = modules.join("@anthropic-ai/claude-code/bin/claude.exe");
            return program.is_file().then(|| Launch::native(program));
        }
        BotCli::OpenCode => {
            let architectures = if env::consts::ARCH == "aarch64" {
                ["arm64", "x64-baseline", "x64"]
            } else {
                ["x64-baseline", "x64", "arm64"]
            };
            for (wrapper, package) in [
                ("@opencode/cli", "@opencode/cli-windows"),
                ("opencode-ai", "opencode-windows"),
            ] {
                let wrapper = modules.join(wrapper);
                for arch in architectures {
                    let executable = format!("{package}-{arch}/bin/opencode.exe");
                    for root in [&modules, &wrapper.join("node_modules")] {
                        let program = root.join(&executable);
                        if program.is_file() {
                            return Some(Launch::native(program));
                        }
                    }
                }
                let program = wrapper.join("bin/opencode.exe");
                if program.is_file() {
                    return Some(Launch::native(program));
                }
            }
            return None;
        }
        BotCli::Pi => {
            let bundle = "@earendil-works/pi-coding-agent/dist/bundle/cli.js";
            if modules.join(bundle).is_file() {
                bundle
            } else {
                "@mariozechner/pi-coding-agent/dist/cli.js"
            }
        }
        BotCli::Dsh => "@deepseek-ai/dsh/lib/bin.js",
        _ => return None,
    };
    let entry = modules.join(package);
    if !entry.is_file() {
        return None;
    }
    let program = std::iter::once(directory)
        .chain(directories.iter().map(PathBuf::as_path))
        .map(|directory| directory.join("node.exe"))
        .find(|path| path.is_file())?;
    Some(Launch {
        program,
        entry: Some(entry),
        dsh_desktop: false,
    })
}

#[cfg(windows)]
fn resolve_desktop_dsh(path: &Path) -> Option<Launch> {
    if !path.is_file() || !path.ends_with("resources/runtime/cli/bin/dsh.cmd") {
        return None;
    }
    let install = path.ancestors().nth(5)?;
    let program = install.join("DeepSeek Harness.exe");
    let archive = install.join("resources/app.asar");
    (program.is_file() && archive.is_file()).then_some(Launch {
        program,
        entry: Some(archive),
        dsh_desktop: true,
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    const FIXTURE: &str = "bot::worker::tests::fixture_worker";

    #[test]
    fn fixture_worker() -> Result<()> {
        if env::var("CAPTERM_BOT_MODEL").as_deref() == Ok("fixture-direct-model") {
            assert_eq!(env::var("PYTHONDONTWRITEBYTECODE").as_deref(), Ok("1"));
            assert_eq!(
                env::var("CAPTERM_BOT_BYPASS_PERMISSIONS").as_deref(),
                Ok("1")
            );
            let cwd = env::current_dir()?;
            writeln!(
                std::io::stdout(),
                "fixture-worker-directory={}",
                cwd.display()
            )?;
            std::io::copy(&mut std::io::stdin(), &mut std::io::stdout())?;
            return Ok(());
        }
        match env::var("CAPTERM_TEST_WORKER_MODE").as_deref() {
            Ok("echo") => {
                let mut bytes = Vec::new();
                std::io::stdin().read_to_end(&mut bytes)?;
                std::io::stdout().write_all(&bytes)?;
                writeln!(std::io::stderr(), "fixture-stderr")?;
            }
            Ok("spawn") => {
                let mut child = std::process::Command::new(env::current_exe()?);
                child
                    .args(["--exact", FIXTURE, "--nocapture"])
                    .env("CAPTERM_TEST_WORKER_MODE", "write-late")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    child.creation_flags(::windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
                }
                let mut child = child.spawn()?;
                println!("descendant-started");
                child.wait()?;
            }
            Ok("write-late") => {
                std::thread::sleep(Duration::from_millis(750));
                let marker =
                    env::var_os("CAPTERM_TEST_WORKER_MARKER").context("fixture marker missing")?;
                std::fs::write(marker, "descendant was not stopped")?;
            }
            _ => {}
        }
        Ok(())
    }

    #[tokio::test]
    async fn local_invocation_uses_selected_directory_executable_model_and_permissions()
    -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let path = temporary.path().join("selected project");
        std::fs::create_dir(&path)?;
        let executable = env::current_exe()?
            .to_str()
            .context("fixture path isn't UTF-8")?
            .to_owned();
        let payload = b"fixture-exact-prompt".to_vec();
        let invocation = NativeInvocation {
            executable,
            args: ["--exact", FIXTURE, "--nocapture"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            input: payload.clone(),
            dsh_model_patch: None,
            custom_model: Some("fixture-direct-model".into()),
            permission_env: BotCli::Custom.bypass_env(),
            disable_python_bytecode: true,
        };
        let (_hold, signal) = oneshot::channel();
        let mut stdout = Vec::new();
        let exit = timeout(
            Duration::from_secs(5),
            run_local(
                BotCli::Custom,
                path.to_str().unwrap(),
                invocation,
                signal,
                |event| {
                    if let TaskOutput::Stdout(bytes) = event {
                        stdout.extend(bytes);
                    }
                    std::future::ready(())
                },
            ),
        )
        .await??;
        assert_eq!(exit, TaskExit::Exited(0));
        let stdout = String::from_utf8_lossy(&stdout);
        assert!(
            stdout.contains("fixture-worker-directory=") && stdout.contains("selected project")
        );
        assert!(stdout.contains("fixture-exact-prompt"));
        Ok(())
    }

    #[tokio::test]
    async fn local_worker_streams_with_separate_output_and_cancels_descendants() -> Result<()> {
        let executable = env::current_exe()?;
        let command = |mode| {
            let mut command = Command::new(&executable);
            command
                .args(["--exact", FIXTURE, "--nocapture"])
                .env("CAPTERM_TEST_WORKER_MODE", mode);
            command
        };
        let (_hold, mut signal) = oneshot::channel();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let input = "fixture stdin with 'quotes' and $HOME\n第二行".as_bytes();
        let exit = timeout(
            Duration::from_secs(5),
            run_process(command("echo"), input, &mut signal, |event| {
                match event {
                    TaskOutput::Stdout(bytes) => stdout.extend(bytes),
                    TaskOutput::Stderr(bytes) => stderr.extend(bytes),
                }
                std::future::ready(())
            }),
        )
        .await??;
        assert_eq!(exit, TaskExit::Exited(0));
        assert!(stdout.windows(input.len()).any(|chunk| chunk == input));
        assert!(String::from_utf8_lossy(&stderr).contains("fixture-stderr"));

        let temporary = tempfile::tempdir()?;
        let path = temporary.path().join("marker");
        let mut worker = command("spawn");
        worker.env("CAPTERM_TEST_WORKER_MARKER", &path);
        let (cancel, mut signal) = oneshot::channel();
        let mut cancel = Some(cancel);
        let mut stdout = Vec::new();
        let exit = timeout(
            Duration::from_secs(5),
            run_process(worker, &[], &mut signal, |event| {
                if let TaskOutput::Stdout(bytes) = event {
                    stdout.extend(bytes);
                    if String::from_utf8_lossy(&stdout).contains("descendant-started")
                        && let Some(cancel) = cancel.take()
                    {
                        let _ = cancel.send(());
                    }
                }
                std::future::ready(())
            }),
        )
        .await??;
        assert_eq!(exit, TaskExit::Cancelled);
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(!path.exists(), "cancelled child continued executing");
        Ok(())
    }
}
