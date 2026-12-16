//! WSL is a local execution target with its own Linux paths, account and process groups.
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use tokio::{process::Command, sync::oneshot, time::timeout};
use uuid::Uuid;

use super::{
    local_agent::{confirmed_guest_reply, guest_context_exit, guest_context_timeout},
    worker,
};
use crate::{
    folder_picker::{FolderListing, PAGE_SIZE},
    ssh::{TaskExit, TaskInput, TaskOutput},
};

pub(crate) fn distribution(profile: &str) -> Option<&str> {
    profile.strip_prefix("wsl:").filter(|name| valid_name(name))
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.trim() == name
        && !name.starts_with('-')
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

#[cfg(windows)]
fn launcher() -> Result<Command> {
    let mut command = Command::new(crate::local::system_directory()?.join("wsl.exe"));
    command.creation_flags(0x08000000).kill_on_drop(true);
    Ok(command)
}

#[cfg(not(windows))]
fn launcher() -> Result<Command> {
    bail!("WSL 运行环境需要 Windows。")
}

fn command(distro: &str) -> Result<Command> {
    ensure!(valid_name(distro), "无效的 WSL 发行版名称。");
    let mut cmd = launcher()?;
    cmd.args(["--distribution", distro, "--cd", "~", "--exec"]);
    Ok(cmd)
}

pub(crate) async fn installed() -> Result<Vec<String>> {
    let output = timeout(
        Duration::from_secs(10),
        launcher()?.args(["--list", "--quiet"]).output(),
    )
    .await
    .context("查询 WSL 发行版超时")??;
    ensure!(output.status.success(), "无法列出已安装的 WSL 发行版");
    Ok(decode_names(&output.stdout))
}

fn decode_names(bytes: &[u8]) -> Vec<String> {
    let text = if bytes.starts_with(&[0xff, 0xfe]) || bytes.contains(&0) {
        let units: Vec<_> = bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    let mut names: Vec<_> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|name| valid_name(name))
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Map absolute Linux configuration/scratch paths for file IO only. CLI arguments always use Linux paths.
pub(super) fn host_path(distro: &str, path: &str) -> Result<PathBuf> {
    ensure!(
        valid_name(distro)
            && path.starts_with('/')
            && !path.contains(['\\', ':', '\0'])
            && !path.split('/').any(|p| p == ".."),
        "无法访问 WSL 路径"
    );
    let mut root = PathBuf::from(format!(r"\\wsl$\{distro}"));
    for part in path.split('/').filter(|s| !s.is_empty() && *s != ".") {
        root.push(part);
    }
    Ok(root)
}

pub(super) struct Scratch {
    pub distro: String,
    pub linux: String,
    pub host: PathBuf,
    cleanup: bool,
}

impl Scratch {
    pub(super) async fn create(distro: &str) -> Result<Self> {
        let linux = format!("/tmp/capterm-{}", Uuid::new_v4());
        let host = host_path(distro, &linux)?;
        let result = timeout(
            Duration::from_secs(18),
            command(distro)?
                .args(["/bin/mkdir", "-m", "700", "--", &linux])
                .output(),
        )
        .await
        .context("启动 WSL 发行版超时")??;
        ensure!(
            result.status.success(),
            "无法在 WSL · {distro} 创建任务临时目录。"
        );
        Ok(Self {
            distro: distro.to_owned(),
            linux,
            host,
            cleanup: true,
        })
    }

    pub(super) fn guest_path(&self, host: &Path) -> Result<String> {
        let rel = host
            .strip_prefix(&self.host)
            .context("文件不在本次 WSL 临时目录内")?;
        let suffix = rel.to_str().context("WSL 临时路径无效")?.replace('\\', "/");
        Ok(if suffix.is_empty() {
            self.linux.clone()
        } else {
            format!("{}/{suffix}", self.linux)
        })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Created by mkdir (not mkdir -p), exclusively owned by this operation.
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.host);
        }
    }
}

// The session leader records its own pid before running any CLI. Reserving fd 3/4
// prevents interactive login scripts consuming provider input or corrupting JSON output.
const LAUNCH: &str = r#"set -f
dir=$1
mkdir "$dir/started" || exit 125
IFS= read -r stat < /proc/self/stat || exit 1
set -- ${stat##*) }
printf '%s %s\n' "$$" "${20}" > "$dir/pid.new" && mv "$dir/pid.new" "$dir/pid" || exit 1
test ! -f "$dir/stop" || exit 125
exec 3<&0 4>&1
exec "${SHELL:-/bin/sh}" -ilc "exec /bin/sh $dir/task.sh <&3 >&4 3<&- 4>&-" </dev/null >&2"#;

// A Windows launcher exit code alone does not establish that the Linux task exited.
const WAIT_FOR_GUEST: &str = r#"exec 5<&0
setsid /bin/sh -c "$1" sh "$2" <&5 5<&- &
wait "$!"
status=$?
printf '%s\n' "$status" > "$2/exit.new" && mv -- "$2/exit.new" "$2/exit" || exit 125
exit "$status""#;

const STOP: &str = r#"set -f
: > "$1/stop" || exit 1
if mkdir "$1/started" 2>/dev/null; then exit 0; fi
i=0
while ! test -r "$1/pid" && test "$i" -lt 20; do sleep 0.05; i=$((i+1)); done
read -r pid stamp < "$1/pid" || exit 1
case "$pid" in ''|*[!0-9]*) exit 1;; esac
test "$pid" -gt 1 || exit 1
same_leader() {
    IFS= read -r stat < "/proc/$pid/stat" || return 1
    set -- ${stat##*) }
    test "$3" = "$pid" && test "$4" = "$pid" && test "${20}" = "$stamp"
}
if ! same_leader 2>/dev/null; then ! kill -0 "-$pid" 2>/dev/null; exit $?; fi
kill -TERM "-$pid" 2>/dev/null || :
sleep 0.15
if test -r "/proc/$pid/stat" && ! same_leader; then exit 0; fi
kill -KILL "-$pid" 2>/dev/null || :
i=0
while kill -0 "-$pid" 2>/dev/null && test "$i" -lt 20; do sleep 0.05; i=$((i+1)); done
! kill -0 "-$pid" 2>/dev/null"#;

struct GuestJob {
    scratch: Scratch,
    active: bool,
}

impl Drop for GuestJob {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        // The UI/runtime can drop a future before its cancellation branch is polled.
        // Terminating the Windows launcher alone need not stop Linux descendants.
        let Ok(mut cmd) = command(&self.scratch.distro) else {
            return;
        };
        let cleanup = format!(
            "( {STOP}\n); rm -f -- \"$1/pid\" \"$1/pid.new\" \"$1/stop\" \"$1/task.sh\" \"$1/exit\" \"$1/exit.new\"; rmdir -- \"$1/started\" \"$1\""
        );
        cmd.args(["/bin/sh", "-c", &cleanup, "sh", &self.scratch.linux]);
        let host = cmd.as_std_mut();
        host.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Ok(mut child) = host.spawn() {
            self.scratch.cleanup = false;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

async fn stop(scratch: &Scratch) -> bool {
    let Ok(mut cmd) = command(&scratch.distro) else {
        return false;
    };
    timeout(
        Duration::from_secs(4),
        cmd.args(["/bin/sh", "-c", STOP, "sh", &scratch.linux])
            .output(),
    )
    .await
    .is_ok_and(|r| r.is_ok_and(|o| o.status.success()))
}

fn guest_exit_matches(host: &TaskExit, guest: Option<&str>) -> bool {
    guest
        .and_then(|value| value.trim().parse::<u8>().ok())
        .is_some_and(|code| *host == TaskExit::Exited(u32::from(code)))
}

pub(crate) async fn run<F>(
    distro: &str,
    script: &str,
    input: &[u8],
    cancel: oneshot::Receiver<()>,
    on_output: impl FnMut(TaskOutput) -> F,
) -> Result<TaskExit>
where
    F: Future<Output = ()>,
{
    run_input(distro, script, TaskInput::fixed(input), cancel, on_output).await
}

async fn run_input<F>(
    distro: &str,
    script: &str,
    input: TaskInput<'_>,
    mut cancel: oneshot::Receiver<()>,
    on_output: impl FnMut(TaskOutput) -> F,
) -> Result<TaskExit>
where
    F: Future<Output = ()>,
{
    if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Ok(TaskExit::Cancelled);
    }
    let mut job = GuestJob {
        scratch: Scratch::create(distro).await?,
        active: true,
    };
    // The login shell only sees an ASCII path generated by CapTerm. Linux sh
    // interprets the actual task, without a Windows command-line size limit.
    tokio::fs::write(job.scratch.host.join("task.sh"), script).await?;
    let mut cmd = command(distro)?;
    // A background child in a non-job-control shell is not a process group
    // leader. Both BusyBox and util-linux setsid can exec it without forking;
    // waiting here preserves the actual CLI exit status.
    cmd.args([
        "/bin/sh",
        "-c",
        WAIT_FOR_GUEST,
        "sh",
        LAUNCH,
        &job.scratch.linux,
    ]);
    let (kill_host, mut host_signal) = oneshot::channel();
    let process = worker::run_process_input(cmd, input, &mut host_signal, on_output);
    tokio::pin!(process);
    tokio::select! {
        biased;
        _ = &mut cancel => {
            let stopped = stop(&job.scratch).await;
            let _ = kill_host.send(());
            let _ = process.await;
            job.active = !stopped;
            Ok(if stopped { TaskExit::Cancelled } else { TaskExit::CancellationUnconfirmed })
        }
        result = &mut process => {
            if let Ok(exit) = &result {
                let guest = tokio::fs::read_to_string(job.scratch.host.join("exit")).await.ok();
                if guest_exit_matches(exit, guest.as_deref()) {
                    job.active = false;
                    return result;
                }
            }
            // A cleanup attempt cannot establish whether the task already had side effects.
            job.active = !stop(&job.scratch).await;
            let detail = match result {
                Ok(exit) => format!("WSL · {distro} 通道退出（{exit:?}），未确认 Linux 任务退出状态"),
                Err(error) => format!("WSL · {distro} 通道中断：{error:#}"),
            };
            Ok(TaskExit::OutcomeUnknown(detail))
        }
    }
}

// Keep the receiver alive and drain termination when the caller cancels or a query times out.
pub(super) async fn capture(
    distro: &str,
    script: &str,
    input: &[u8],
    cancel: &mut oneshot::Receiver<()>,
    deadline: Duration,
    limit: usize,
) -> Result<(TaskExit, Vec<u8>, Vec<u8>)> {
    capture_stream(
        distro,
        script,
        TaskInput::fixed(input),
        cancel,
        deadline,
        limit,
        &mut |_| {},
    )
    .await
}

pub(super) async fn capture_stream(
    distro: &str,
    script: &str,
    mut input: TaskInput<'_>,
    cancel: &mut oneshot::Receiver<()>,
    deadline: Duration,
    limit: usize,
    on_stdout: &mut (dyn FnMut(&[u8]) + Send),
) -> Result<(TaskExit, Vec<u8>, Vec<u8>)> {
    let (kill, signal) = oneshot::channel();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut overflow = false;
    let ready = input.context_ready.take();
    let claude_control = ready.is_some();
    let exit = {
        let task = run_input(distro, script, input, signal, |part| {
            if overflow {
                return std::future::ready(());
            }
            let (buffer, bytes) = match part {
                TaskOutput::Stdout(b) => {
                    if stdout.len() + b.len() <= limit {
                        on_stdout(&b);
                    }
                    (&mut stdout, b)
                }
                TaskOutput::Stderr(b) => (&mut stderr, b),
            };
            if buffer.len() + bytes.len() <= limit {
                buffer.extend(bytes);
            } else {
                overflow = true;
            }
            std::future::ready(())
        });
        tokio::pin!(task);
        tokio::select! {
            biased;
            _ = &mut *cancel => { let _ = kill.send(()); task.await? }
            result = &mut task => result?,
            context_timeout = guest_context_timeout(deadline, ready) => {
                let _ = kill.send(());
                let exit = task.await;
                if context_timeout {
                    guest_context_exit(exit?)
                } else {
                    bail!("WSL · {distro} 操作超时");
                }
            }
        }
    };
    ensure!(
        !overflow || confirmed_guest_reply(claude_control, &stdout),
        "WSL 输出超出大小上限"
    );
    Ok((exit, stdout, stderr))
}

pub(crate) async fn query(distro: &str, script: &str, limit: usize) -> Result<Vec<u8>> {
    let (_keep, mut cancel) = oneshot::channel();
    let (exit, stdout, stderr) = capture(
        distro,
        script,
        &[],
        &mut cancel,
        Duration::from_secs(22),
        limit,
    )
    .await?;
    ensure!(
        exit == TaskExit::Exited(0),
        "WSL · {distro} 查询失败（{exit:?}）：{}",
        super::excerpt_tail(String::from_utf8_lossy(&stderr).trim(), 1200)
    );
    Ok(stdout)
}

pub(crate) async fn folder_page(distro: &str, path: &str, offset: usize) -> Result<FolderListing> {
    let directory = super::shell_path(if path.is_empty() { "~" } else { path }, true);
    let script = format!(
        r#"CDPATH= cd {directory} || exit 3
printf '%s\0' "$PWD"
i=0
for f in * .[!.]* ..?*; do
    test -d "$f" || continue
    if test "$i" -ge {offset}; then printf '%s\0' "$f"; fi
    i=$((i+1))
    test "$i" -lt {end} || break
done
exit 0"#,
        end = offset.saturating_add(PAGE_SIZE + 1)
    );
    let bytes = query(distro, &script, 256 * 1024).await?;
    let mut fields = bytes.split(|b| *b == 0);
    let path = std::str::from_utf8(fields.next().unwrap_or_default())?.to_owned();
    ensure!(path.starts_with('/'), "WSL 未返回 Linux 目录");
    let parent = path.trim_end_matches('/').rsplit_once('/').map(|(p, _)| {
        if p.is_empty() {
            "/".into()
        } else {
            p.to_owned()
        }
    });
    let mut folders: Vec<_> = fields
        .filter_map(|s| std::str::from_utf8(s).ok())
        .filter(|s| !s.is_empty())
        .map(|s| (s.to_owned(), format!("{}/{s}", path.trim_end_matches('/'))))
        .collect();
    let truncated = folders.len() > PAGE_SIZE;
    folders.truncate(PAGE_SIZE);
    Ok(FolderListing {
        path,
        parent,
        folders,
        offset,
        truncated,
        selectable: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::bot::shell_quote;

    #[test]
    fn requires_matching_linux_exit_before_accepting_windows_launcher_status() {
        assert!(guest_exit_matches(&TaskExit::Exited(0), Some("0\n")));
        assert!(guest_exit_matches(&TaskExit::Exited(23), Some("23\n")));
        assert!(!guest_exit_matches(&TaskExit::Exited(0), None));
        assert!(!guest_exit_matches(&TaskExit::Exited(23), None));
        assert!(!guest_exit_matches(&TaskExit::Exited(23), Some("0\n")));
        assert!(!guest_exit_matches(&TaskExit::Exited(23), Some("23\n24\n")));
        assert!(!guest_exit_matches(
            &TaskExit::Exited(u32::MAX),
            Some("4294967295\n"),
        ));
    }

    #[test]
    fn reads_quiet_inventory_with_unicode_and_crlf() {
        let bytes: Vec<_> = "\u{feff}Ubuntu\r\n开发 Linux\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode_names(&bytes), ["Ubuntu", "开发 Linux"]);
        assert_eq!(distribution("wsl:Test Linux"), Some("Test Linux"));
        for bad in [
            "wsl:",
            "wsl:../Ubuntu",
            "wsl:-d",
            "wsl:..",
            "wsl:A\\B",
            "ssh:Ubuntu",
        ] {
            assert_eq!(distribution(bad), None);
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires an installed WSL distribution"]
    async fn guest_folders_cli_streams_and_cancellation() -> Result<()> {
        let distro = installed()
            .await?
            .into_iter()
            .next()
            .context("No WSL distribution")?;
        let workspace = Scratch::create(&distro).await?;
        let name = "项目 dir's";
        tokio::fs::create_dir(workspace.host.join(name)).await?;
        let listing = folder_page(&distro, &workspace.linux, 0).await?;
        assert_eq!(
            listing.folders,
            [(name.to_owned(), format!("{}/{name}", workspace.linux))]
        );
        let script = format!(
            "cd {} && printf '%s\\n' \"$PWD\" && cat && printf 'fixture-error' >&2",
            shell_quote(&listing.folders[0].1)
        );
        let (_keep, mut cancel) = oneshot::channel();
        let payload = "含空格 '测试'\n第二行\n";
        let (exit, out, err) = capture(
            &distro,
            &script,
            payload.as_bytes(),
            &mut cancel,
            Duration::from_secs(20),
            65536,
        )
        .await?;
        assert_eq!(exit, TaskExit::Exited(0));
        assert_eq!(
            String::from_utf8(out)?,
            format!("{}/{name}\n{payload}", workspace.linux)
        );
        assert!(String::from_utf8_lossy(&err).contains("fixture-error"));
        let (exit, _, _) = capture(
            &distro,
            "exit 23",
            b"",
            &mut cancel,
            Duration::from_secs(20),
            1024,
        )
        .await?;
        assert_eq!(exit, TaskExit::Exited(23));
        let starts = workspace.host.join("lost-channel-starts");
        let lost = workspace.host.join("lost-channel-side-effect");
        let script = format!(
            r#"printf '%s\n' "$$" >> {}
task_dir=$(dirname -- "$0")
tr '\000' '\n' < "/proc/$PPID/cmdline" | grep -Fqx -- "$task_dir" || exit 97
kill -KILL "$PPID" || exit 98
sleep 5 && touch {}"#,
            shell_quote(&format!("{}/lost-channel-starts", workspace.linux)),
            shell_quote(&format!("{}/lost-channel-side-effect", workspace.linux))
        );
        let started = std::time::Instant::now();
        let (exit, _, _) = capture(
            &distro,
            &script,
            b"",
            &mut cancel,
            Duration::from_secs(20),
            1024,
        )
        .await?;
        assert!(matches!(exit, TaskExit::OutcomeUnknown(_)), "{exit:?}");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            !lost.exists(),
            "losing the WSL relay left the guest task running"
        );
        let starts = tokio::fs::read_to_string(starts).await?;
        assert_eq!(starts.lines().count(), 1);
        println!(
            "WSL · {distro} relay interruption: {exit:?}; one guest task launch (PID {}) in {:.2} s; delayed write absent",
            starts.trim(),
            started.elapsed().as_secs_f32()
        );
        let marker = workspace.host.join("late");
        let script = format!(
            "(sleep 2 && touch {}) & echo STARTED; wait",
            shell_quote(&format!("{}/late", workspace.linux))
        );
        let (cancel, signal) = oneshot::channel();
        let mut cancel = Some(cancel);
        let exit = run(&distro, &script, b"", signal, |event| {
            if let TaskOutput::Stdout(b) = event
                && b.windows(7).any(|b| b == b"STARTED")
                && let Some(c) = cancel.take()
            {
                let _ = c.send(());
            }
            std::future::ready(())
        })
        .await?;
        assert_eq!(exit, TaskExit::Cancelled);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!marker.exists());
        let abandoned = workspace.host.join("abandoned");
        let script = format!(
            "(sleep 4 && touch {}) & echo READY; wait",
            shell_quote(&format!("{}/abandoned", workspace.linux))
        );
        let (ready, started) = oneshot::channel();
        let mut ready = Some(ready);
        let (keep, signal) = oneshot::channel();
        let task = tokio::spawn(async move {
            run(&distro, &script, b"", signal, |event| {
                if let TaskOutput::Stdout(b) = event
                    && b.windows(5).any(|b| b == b"READY")
                    && let Some(r) = ready.take()
                {
                    let _ = r.send(());
                }
                std::future::ready(())
            })
            .await
        });
        timeout(Duration::from_secs(20), started).await??;
        task.abort();
        let _ = task.await;
        drop(keep);
        tokio::time::sleep(Duration::from_millis(4300)).await;
        assert!(
            !abandoned.exists(),
            "dropping a WSL task left its Linux descendant running"
        );
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "queries a real WSL CLI catalog and runs a model in a temporary guest project"]
    async fn registered_guest_reads_its_project() -> Result<()> {
        use crate::bot::{AgentOutput, BotCli, BotDefinition, BotOutputParser, models};
        let distro = std::env::var("CAPTERM_TEST_MAIN_DISTRO")?;
        let cli: BotCli = serde_json::from_value(serde_json::Value::String(std::env::var(
            "CAPTERM_TEST_MAIN_CLI",
        )?))?;
        let exe = std::env::var("CAPTERM_TEST_MAIN_EXE").unwrap_or_default();
        let scratch = Scratch::create(&distro).await?;
        let project = "WSL 测试项目";
        tokio::fs::create_dir(scratch.host.join(project)).await?;
        let marker = format!("guest-{}", Uuid::new_v4().simple());
        tokio::fs::write(scratch.host.join(project).join("marker.txt"), &marker).await?;
        let cwd = folder_page(&distro, &scratch.linux, 0)
            .await?
            .folders
            .into_iter()
            .find(|(n, _)| n == project)
            .context("项目目录没有出现在选择器中")?
            .1;
        let bot = BotDefinition {
            avatar: None,
            id: "worker".into(),
            name: "WSL worker".into(),
            role: String::new(),
            color: String::new(),
            hidden: false,
            visible_project_id: None,
            profile_id: format!("wsl:{distro}"),
            working_dir: cwd.clone(),
            coordination_only: None,
            workspace_mode: Default::default(),
            project_subdirectory: String::new(),
            workspace_read_only: false,
            cli,
            executable: exe.clone(),
            description: "Read a local project".into(),
            default_model: String::new(),
            bypass_permissions: false,
        };
        bot.binding_scope(None)?;
        let catalog = models::discover_wsl(&distro, cli, &exe, &cwd).await?;
        ensure!(!catalog.models.is_empty(), "发行版里的 CLI 没有报告模型");
        let invocation = cli.invocation(
            &exe,
            None,
            None,
            false,
            b"Read marker.txt in your working directory and return its exact contents.".to_vec(),
        )?;
        let (_keep, mut cancel) = oneshot::channel();
        let (exit, out, err) = capture(
            &distro,
            &invocation.remote_command(&cwd),
            &invocation.input,
            &mut cancel,
            Duration::from_secs(120),
            1024 * 1024,
        )
        .await?;
        let mut parser = BotOutputParser::new(cli);
        let mut response = AgentOutput::default();
        parser.stdout_to(&mut response, &out);
        parser.stderr_to(&mut response, &err);
        parser.finish_to(&mut response);
        ensure!(
            exit == TaskExit::Exited(0) && parser.failure().is_none(),
            "WSL CLI 执行失败：{exit:?} {:?}",
            parser.failure()
        );
        ensure!(
            response.text.contains(&marker),
            "CLI did not read the marker from the selected WSL project"
        );
        println!(
            "WSL directory selected; {} models discovered; CLI read the private guest-only marker",
            catalog.models.len()
        );
        Ok(())
    }
}
