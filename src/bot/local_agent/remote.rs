use super::{environment::guest_bin_path, *};
use crate::ssh::{TaskExit, TaskOutput};

const QUERY_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) async fn query(connection: &Connection, script: &str, limit: usize) -> Result<Vec<u8>> {
    let (_keep, mut cancel) = oneshot::channel();
    query_cancellable(connection, script, limit, &mut cancel).await
}

pub(super) async fn query_cancellable(
    connection: &Connection,
    script: &str,
    limit: usize,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Vec<u8>> {
    let (exit, output) = capture(connection, script, &[], cancel, QUERY_TIMEOUT, limit).await?;
    ensure!(
        exit == TaskExit::Exited(0),
        "无法读取 SSH CLI 设置（{exit:?}）"
    );
    Ok(output.stdout)
}

pub(super) async fn read_config(
    connection: &Connection,
    path: &str,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    let path = shell_quote(path);
    let script = format!(
        "test -f {path} || exit 44; exec head -c {} < {path}",
        limit + 1
    );
    let (_keep, mut cancel) = oneshot::channel();
    let (exit, output) =
        capture(connection, &script, &[], &mut cancel, QUERY_TIMEOUT, limit).await?;
    match exit {
        TaskExit::Exited(0) => Ok(Some(output.stdout)),
        TaskExit::Exited(44) => Ok(None),
        other => bail!("无法读取 SSH CLI 配置（{other:?}）"),
    }
}

pub(super) async fn resolve_cli(
    connection: &Connection,
    choice: &CoordinatorChoice,
    working_dir: &str,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<(BotCli, Option<opencode_config::Version>)> {
    for cli in BotCli::BUILTINS
        .into_iter()
        .filter(|cli| choice.cli.is_none_or(|p| p == *cli))
    {
        let (exit, output) = probe_version(connection, choice, cli, working_dir, cancel).await?;
        match exit {
            TaskExit::Exited(0) => {
                let version =
                    opencode_config::Version::parse(&String::from_utf8_lossy(&output.stdout));
                if cli != BotCli::OpenCode || version.is_some() {
                    return Ok((cli, version));
                }
            }
            TaskExit::Exited(125) => bail!("无法访问项目文件夹：{working_dir}"),
            TaskExit::Exited(_) => {}
            other => bail!("SSH 主助手的 CLI 检查已中断（{other:?}）"),
        }
    }
    bail!(
        "SSH 主机无法启动{}。请检查安装或更换主助手 CLI。",
        choice.cli.map_or("受支持的 CLI", BotCli::label)
    )
}

pub(super) async fn run_version(
    connection: &Connection,
    choice: &CoordinatorChoice,
    cli: BotCli,
    working_dir: &str,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<ProcessOutput> {
    let (exit, output) = probe_version(connection, choice, cli, working_dir, cancel).await?;
    guest_process_output(Ok((exit, output)), "SSH", false, None)
}

async fn probe_version(
    connection: &Connection,
    choice: &CoordinatorChoice,
    cli: BotCli,
    working_dir: &str,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<(TaskExit, ProcessOutput)> {
    let executable = if choice.executable.is_empty() {
        cli.executable()
    } else {
        &choice.executable
    };
    ensure!(!executable.starts_with('-'), "CLI 可执行文件路径无效");
    let directory = if working_dir.is_empty() {
        ":".to_owned()
    } else {
        directory_command(working_dir)
    };
    let script = format!(
        "{directory}\n{}exec {} --version",
        guest_bin_path(executable),
        shell_quote(executable)
    );
    capture(connection, &script, &[], cancel, QUERY_TIMEOUT, 32 * 1024).await
}

pub(super) async fn run_plan(
    connection: &Connection,
    environment: &ConfigEnvironment<'_>,
    command: &Command,
    input: &[u8],
    working_dir: &str,
    response_path: Option<&Path>,
    cancel: &mut oneshot::Receiver<()>,
    deadline: Duration,
    on_stdout: &mut (dyn FnMut(&[u8]) + Send),
    track_delivery: bool,
    binding: Option<&native_guest::GuestBinding>,
) -> Result<ProcessOutput> {
    let directory = environment
        .remote_workspace
        .as_deref()
        .context("找不到 SSH 临时目录")?;
    let bootstrap = bootstrap(directory);
    let script = plan_script(
        directory,
        environment.workspace,
        command,
        input,
        working_dir,
        response_path,
        binding,
    )
    .await?;
    let result = capture_stream(
        connection,
        &bootstrap,
        script.as_bytes(),
        cancel,
        deadline,
        stdout_budget(input.len()),
        on_stdout,
    )
    .await;
    guest_process_output(result, "SSH", track_delivery, binding)
}

fn directory_command(directory: &str) -> String {
    format!(
        "CDPATH= cd {} || {{ printf '%s\\n' '无法访问主助手工作目录' >&2; exit 125; }}",
        shell_quote(directory)
    )
}

fn bootstrap(directory: &str) -> String {
    // The prompt and provider settings travel over stdin into a private directory. The
    // SSH command contains only the random path. The signal handlers forward cancellation
    // to the script and clean up even when a CLI does not return its normal exit code.
    format!(
        r#"umask 077
job={}
mkdir -m 700 -- "$job" || exit 125
trap 'rm -rf -- "$job"' 0
trap 'test -z "${{child:-}}" || kill -TERM "$child" 2>/dev/null; exit 143' HUP INT TERM
cat > "$job/launch.sh" || exit 125
/bin/sh "$job/launch.sh" & child=$!
wait "$child""#,
        shell_quote(directory)
    )
}

async fn plan_script(
    directory: &str,
    workspace: &Path,
    command: &Command,
    input: &[u8],
    working_dir: &str,
    response_path: Option<&Path>,
    binding: Option<&native_guest::GuestBinding>,
) -> Result<String> {
    let mapped_path = |path: &Path| -> Result<String> {
        let relative = path.strip_prefix(workspace).context("CLI 临时路径无效")?;
        let relative = relative.to_str().context("CLI 临时路径不是 UTF-8")?;
        Ok(format!("{directory}/{}", relative.replace('\\', "/")))
    };
    let mapped = |arg: &std::ffi::OsStr| -> Result<String> {
        if Path::new(arg).starts_with(workspace) {
            mapped_path(Path::new(arg))
        } else {
            Ok(arg.to_str().context("CLI 参数不是 UTF-8")?.to_owned())
        }
    };

    let mut script = String::from("set -e\numask 077\n");
    let mut pending = vec![workspace.to_path_buf()];
    while let Some(path) = pending.pop() {
        let mut entries = fs::read_dir(path).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            let remote = shell_quote(&mapped_path(&path)?);
            if entry.file_type().await?.is_dir() {
                script.push_str(&format!("mkdir -- {remote}\n"));
                pending.push(path);
            } else {
                let content = fs::read_to_string(path).await?;
                script.push_str(&format!(
                    "printf '%s' {} > {remote}\n",
                    shell_quote(&content)
                ));
            }
        }
    }
    let input_path = shell_quote(&format!("{directory}/stdin"));
    let input = std::str::from_utf8(input).context("主助手输入不是 UTF-8")?;
    script.push_str(&format!(
        "printf '%s' {} > {input_path}\n",
        shell_quote(input)
    ));
    if let Some(binding) = binding {
        script.push_str(&binding.guard());
    } else {
        script.push_str(&directory_command(if working_dir.is_empty() {
            directory
        } else {
            working_dir
        }));
        script.push('\n');
    }

    let command = command.as_std();
    for (key, value) in command.get_envs() {
        let key = key.to_str().context("无效的 CLI 配置变量")?;
        ensure!(
            !key.is_empty()
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
            "无效的 CLI 配置变量"
        );
        let line = match value {
            Some(value) => format!("export {key}={}\n", shell_quote(&mapped(value)?)),
            None => format!("unset {key}\n"),
        };
        script.push_str(&line);
    }
    let executable = mapped(command.get_program())?;
    script.push_str(&guest_bin_path(&executable));
    script.push_str("\nset +e\ntrap 'kill -TERM \"$cli\" 2>/dev/null; exit 143' HUP INT TERM\n");
    let args = command
        .get_args()
        .map(|arg| mapped(arg).map(|arg| shell_quote(&arg)))
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    script.push_str(&format!(
        "{} {args} < {input_path}",
        shell_quote(&executable)
    ));
    let stdout_path = shell_quote(&format!("{directory}/stdout"));
    if response_path.is_some() {
        script.push_str(&format!(" > {stdout_path}"));
    }
    script.push_str(" & cli=$!\nwait \"$cli\"\nstatus=$?\n");
    if command
        .get_envs()
        .any(|(key, value)| key == "CAPTERM_OPENCODE_WINDOW" && value.is_some())
    {
        script.push_str("if test -f \"$CAPTERM_OPENCODE_WINDOW\"; then printf '\\n' >&2; head -c 1024 < \"$CAPTERM_OPENCODE_WINDOW\" >&2; printf '\\n' >&2; fi\n");
    }
    if let Some(path) = response_path {
        let remote = shell_quote(&mapped_path(path)?);
        script.push_str(&format!(
            "if test \"$status\" -eq 0; then exec head -c {} < {remote}; fi\nhead -c {} < {stdout_path}\n",
            MAX_STDOUT_BYTES + 1, MAX_STDOUT_BYTES,
        ));
    }
    script.push_str("exit \"$status\"\n");
    Ok(script)
}

async fn capture(
    connection: &Connection,
    script: &str,
    input: &[u8],
    cancel: &mut oneshot::Receiver<()>,
    deadline: Duration,
    stdout_limit: usize,
) -> Result<(TaskExit, ProcessOutput)> {
    capture_stream(
        connection,
        script,
        input,
        cancel,
        deadline,
        stdout_limit,
        &mut |_| {},
    )
    .await
}

async fn capture_stream(
    connection: &Connection,
    script: &str,
    input: &[u8],
    cancel: &mut oneshot::Receiver<()>,
    deadline: Duration,
    stdout_limit: usize,
    on_stdout: &mut (dyn FnMut(&[u8]) + Send),
) -> Result<(TaskExit, ProcessOutput)> {
    let (stop, stopped) = oneshot::channel();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut overflow = false;
    let exit = {
        let run = connection.run_agent_task(script, input, stopped, |output| {
            match output {
                TaskOutput::Stdout(chunk) if stdout.len() + chunk.len() <= stdout_limit => {
                    on_stdout(&chunk);
                    stdout.extend_from_slice(&chunk)
                }
                TaskOutput::Stdout(_) => overflow = true,
                TaskOutput::Stderr(chunk) => {
                    let remaining = MAX_STDERR_BYTES.saturating_sub(stderr.len());
                    stderr.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                }
            }
            std::future::ready(())
        });
        tokio::pin!(run);
        tokio::select! {
            biased;
            _ = cancel => { let _ = stop.send(()); run.await? }
            result = timeout(deadline, &mut run) => match result {
                Ok(exit) => exit?,
                Err(_) => {
                    let _ = stop.send(());
                    let _ = run.await;
                    bail!("SSH 主助手操作超时");
                }
            }
        }
    };
    ensure!(!overflow, "SSH 主助手输出超出大小上限");
    Ok((exit, ProcessOutput { stdout, stderr }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn remote_plan_uses_selected_folder_and_removes_private_files() -> Result<()> {
        #[cfg(unix)]
        let shell = PathBuf::from("/bin/sh");
        #[cfg(windows)]
        let shell = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default())
            .join("Git/bin/sh.exe");
        if !shell.is_file() {
            return Ok(());
        }
        let workspace = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let project_dir = project.path().join("project's folder");
        fs::create_dir(&project_dir).await?;
        fs::write(project_dir.join("project-marker"), "expected project").await?;
        let project_dir = project_dir.to_str().unwrap().replace('\\', "/");
        let staged = workspace.path().join("fixture.sh");
        fs::write(
            &staged,
            r#"set -e
test "$(cat project-marker)" = 'expected project'
cat > "$1"
printf '%s' "$CAPTERM_TEST_SSH_ENV" >> "$1"
printf 'CLI chatter\n'"#,
        )
        .await?;
        let remote_dir = format!("/tmp/capterm-{}", uuid::Uuid::new_v4());
        let response = workspace.path().join("response.json");
        let input = "say '$(printf would-expand)'\n再检查一遍\n";
        let mut fixture = Command::new("/bin/sh");
        fixture
            .arg(&staged)
            .arg(&response)
            .env("CAPTERM_TEST_SSH_ENV", "sentinel ' $value");
        let script = plan_script(
            &remote_dir,
            workspace.path(),
            &fixture,
            input.as_bytes(),
            &project_dir,
            Some(&response),
            None,
        )
        .await?;
        let command_line = bootstrap(&remote_dir);
        assert!(!command_line.contains("sentinel"));
        let mut shell_process = Command::new(&shell);
        shell_process.args(["-c", &command_line]);
        let (_keep, mut cancel) = oneshot::channel();
        let output =
            run_process(shell_process, script.as_bytes(), &mut cancel, QUERY_TIMEOUT).await?;
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("{input}sentinel ' $value")
        );
        let cleanup = Command::new(shell)
            .args(["-c", "test ! -e \"$1\"", "sh", &remote_dir])
            .status()
            .await?;
        assert!(cleanup.success());
        Ok(())
    }
}
