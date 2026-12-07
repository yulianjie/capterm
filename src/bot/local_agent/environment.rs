use std::{ffi::OsString, path::PathBuf};

use super::*;
use crate::ssh::TaskExit;

pub(super) struct ConfigEnvironment<'a> {
    pub guest: Option<&'a wsl::Scratch>,
    pub workspace: &'a Path,
}

impl ConfigEnvironment<'_> {
    /// Read only the requested setting from the selected login environment.
    pub(super) async fn var(&self, name: &str) -> Result<Option<OsString>> {
        let Some(guest) = self.guest else {
            return Ok(std::env::var_os(name));
        };
        ensure!(
            !name.is_empty()
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && !name.as_bytes()[0].is_ascii_digit(),
            "无效的 CLI 配置变量"
        );
        let script =
            format!("if test \"${{{name}+x}}\" = x; then printf '1%s' \"${{{name}}}\"; fi");
        let bytes = wsl::query(&guest.distro, &script, 1024 * 1024 + 1).await?;
        Ok(bytes
            .strip_prefix(b"1")
            .map(|value| std::str::from_utf8(value).map(OsString::from))
            .transpose()?)
    }

    pub(super) async fn home(&self) -> Result<PathBuf> {
        if self.guest.is_none() {
            return dirs::home_dir().context("找不到本机用户目录");
        }
        self.access(self.var("HOME").await?.context("WSL 没有 HOME")?)
    }

    pub(super) fn access(&self, path: OsString) -> Result<PathBuf> {
        match self.guest {
            Some(guest) => {
                wsl::host_path(&guest.distro, path.to_str().context("WSL 路径不是 UTF-8")?)
            }
            None => Ok(path.into()),
        }
    }
}

pub(super) async fn wsl_engine(
    distro: &str,
    choice: &CoordinatorChoice,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<(BotCli, Option<opencode_config::Version>)> {
    let preferred = choice.cli;
    for cli in BotCli::BUILTINS
        .into_iter()
        .filter(|cli| preferred.is_none_or(|p| p == *cli))
    {
        // Imported Windows npm shims may exist on WSL's PATH but be unable to
        // launch on Linux. A successful version command distinguishes those.
        let executable = if choice.executable.is_empty() {
            cli.executable()
        } else {
            &choice.executable
        };
        let cmd = format!(
            "{}exec {} --version",
            guest_bin_path(executable),
            shell_quote(executable)
        );
        let (exit, stdout, _) =
            wsl::capture(distro, &cmd, &[], cancel, Duration::from_secs(12), 32768).await?;
        if matches!(
            exit,
            TaskExit::Cancelled | TaskExit::CancellationUnconfirmed
        ) {
            bail!("已取消 WSL 调度");
        }
        if exit != TaskExit::Exited(0) {
            continue;
        }
        let version = if cli == BotCli::OpenCode {
            let Some(version) = opencode_config::Version::parse(&String::from_utf8_lossy(&stdout))
            else {
                continue;
            };
            Some(version)
        } else {
            None
        };
        return Ok((cli, version));
    }
    bail!(
        "WSL · {distro} 中无法启动{}。请检查该发行版里的安装，或更换主对话 CLI。",
        preferred.map_or("受支持的 CLI", BotCli::label)
    )
}

fn guest_bin_path(executable: &str) -> String {
    match executable.rsplit_once('/') {
        Some((dir, _)) if !dir.contains(':') => format!(
            "PATH={}:\"$PATH\"; export PATH; ",
            shell_quote(if dir.is_empty() { "/" } else { dir })
        ),
        _ => String::new(),
    }
}

pub(super) async fn run_wsl_plan(
    guest: &wsl::Scratch,
    command: &Command,
    input: &[u8],
    working_dir: &str,
    cancel: &mut oneshot::Receiver<()>,
    deadline: Duration,
) -> Result<ProcessOutput> {
    let mapped = |s: &std::ffi::OsStr| -> Result<String> {
        let p = Path::new(s);
        if p.starts_with(&guest.host) {
            guest.guest_path(p)
        } else {
            Ok(s.to_str().context("CLI 参数不是 UTF-8")?.to_owned())
        }
    };
    let spec = command.as_std();
    let cwd = if working_dir.is_empty() {
        &guest.linux
    } else {
        working_dir
    };
    let mut lines = vec![format!(
        "cd {} || {{ printf '%s\\n' '无法访问主会话工作目录' >&2; exit 3; }}",
        shell_quote(cwd)
    )];
    for (key, value) in spec.get_envs() {
        let key = key.to_str().context("无效的配置键")?;
        ensure!(
            key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "无效的配置键"
        );
        lines.push(match value {
            Some(value) => format!("export {key}={}", shell_quote(&mapped(value)?)),
            None => format!("unset {key}"),
        });
    }
    let executable = mapped(spec.get_program())?;
    lines.push(guest_bin_path(&executable));
    let mut args = vec!["exec".to_owned(), shell_quote(&executable)];
    for arg in spec.get_args() {
        args.push(shell_quote(&mapped(arg)?));
    }
    lines.push(args.join(" "));
    // Provider env values stay inside a private guest directory, never in wsl.exe's command line.
    let script = guest.host.join("launch.sh");
    fs::write(&script, lines.join("\n")).await?;
    let launch = format!("exec /bin/sh {}", shell_quote(&guest.guest_path(&script)?));
    let (exit, stdout, stderr) = wsl::capture(
        &guest.distro,
        &launch,
        input,
        cancel,
        deadline,
        MAX_STDOUT_BYTES,
    )
    .await?;
    match exit {
        TaskExit::Exited(0) => Ok(ProcessOutput { stdout, stderr }),
        TaskExit::Exited(code) => Err(ProcessExitFailure {
            status: code.to_string(),
            diagnostic: exit_diagnostic(&stdout, &stderr),
            model_rejected: model_rejected(&stdout) || model_rejected(&stderr),
        }
        .into()),
        other => bail!("WSL · {} 执行中断（{other:?}）", guest.distro),
    }
}
