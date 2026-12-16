use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{shell_path, shell_quote, validate_line};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BotCli {
    #[default]
    Codex,
    Claude,
    #[serde(rename = "opencode", alias = "open_code")]
    OpenCode,
    Pi,
    Dsh,
    Custom,
}

impl BotCli {
    pub(crate) const BUILTINS: [Self; 5] = [
        Self::Codex,
        Self::Claude,
        Self::OpenCode,
        Self::Pi,
        Self::Dsh,
    ];
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex CLI",
            Self::Claude => "Claude Code",
            Self::OpenCode => "OpenCode",
            Self::Pi => "Pi",
            Self::Dsh => "DeepSeek Harness",
            Self::Custom => "自定义 CLI",
        }
    }

    pub(crate) fn executable(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Dsh => "dsh",
            Self::Custom => "",
        }
    }

    pub(crate) fn supports_coordinator_bypass(self) -> bool {
        matches!(
            self,
            Self::Codex | Self::Claude | Self::OpenCode | Self::Dsh
        )
    }

    pub(crate) fn supports_workspace_read_only(self) -> bool {
        self == Self::Codex
    }

    pub(super) fn validate_workspace_permissions(
        self,
        bypass: bool,
        read_only: bool,
    ) -> Result<()> {
        if read_only {
            ensure!(!bypass, "强制只读不能与 Bypass 同时使用。");
            ensure!(
                self.supports_workspace_read_only(),
                "{} 暂不支持强制只读。",
                self.label()
            );
        }
        Ok(())
    }

    pub(crate) fn bypass_args(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &["--dangerously-bypass-approvals-and-sandbox"],
            Self::Claude => &["--dangerously-skip-permissions"],
            Self::OpenCode => &["--auto"],
            Self::Dsh => &[
                "--permission-mode",
                "danger-full-access",
                "--approval-policy",
                "never",
            ],
            Self::Pi | Self::Custom => &[],
        }
    }

    pub(crate) fn bypass_env(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Dsh => Some(("DSH_PERMISSION_MODE", "danger-full-access")),
            Self::Pi | Self::Custom => Some(("CAPTERM_BOT_BYPASS_PERMISSIONS", "1")),
            _ => None,
        }
    }

    pub(super) fn validate_model(self, model: &str) -> Result<()> {
        validate_line(model, "模型", 256)?;
        ensure!(
            !model.starts_with('-') && !model.chars().any(char::is_whitespace),
            "模型名称含有无效字符"
        );
        if self == Self::Dsh {
            dsh_route(model)?;
        }
        Ok(())
    }

    pub(super) fn session_id(self, value: &str) -> Option<String> {
        match self {
            Self::Codex | Self::Claude | Self::Pi => Some(Uuid::parse_str(value).ok()?.to_string()),
            Self::OpenCode => {
                let suffix = value.strip_prefix("ses_")?;
                let valid = !suffix.is_empty()
                    && suffix.len() <= 128
                    && suffix
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'));
                valid.then(|| value.to_owned())
            }
            Self::Dsh => {
                let id = Uuid::parse_str(value.strip_prefix("session-")?).ok()?;
                Some(format!("session-{id}"))
            }
            Self::Custom => None,
        }
    }

    pub(crate) fn resume_args(self, session_id: &str) -> Result<Vec<String>> {
        let id = self
            .session_id(session_id)
            .context("CLI 会话 ID 无效或此 CLI 不支持恢复")?;
        let flag = match self {
            Self::Codex => "resume",
            Self::Claude => "--resume",
            Self::OpenCode | Self::Pi => "--session",
            Self::Dsh => "--session-id",
            Self::Custom => unreachable!(),
        };
        Ok(vec![flag.to_owned(), id])
    }

    pub(crate) fn interactive_resume_args(
        self,
        session_id: &str,
        model: Option<&str>,
        bypass: bool,
    ) -> Result<Vec<String>> {
        let mut args = self.resume_args(session_id)?;
        if let Some(model) = model {
            self.validate_model(model)?;
            ensure!(
                self != Self::Dsh,
                "此 DeepSeek Harness 会话指定了模型，请在工作目录中手动恢复。"
            );
            args.extend(["--model".to_owned(), model.to_owned()]);
        }
        if bypass && self != Self::Dsh {
            args.splice(0..0, self.bypass_args().iter().map(|arg| (*arg).to_owned()));
        }
        Ok(args)
    }

    pub(crate) fn interactive_resume_args_with_workspace_permissions(
        self,
        session_id: &str,
        model: Option<&str>,
        bypass: bool,
        read_only: bool,
    ) -> Result<Vec<String>> {
        self.validate_workspace_permissions(bypass, read_only)?;
        // The interactive CLI can select a different sandbox after startup.
        ensure!(
            !read_only,
            "强制只读任务请在工作台中继续，无法在终端中接管原生会话。"
        );
        self.interactive_resume_args(session_id, model, bypass)
    }

    pub(crate) fn invocation(
        self,
        executable: &str,
        session_id: Option<&str>,
        model: Option<&str>,
        bypass: bool,
        input: Vec<u8>,
    ) -> Result<NativeInvocation> {
        self.invocation_with_workspace_permissions(
            executable, session_id, model, bypass, false, input,
        )
    }

    pub(crate) fn invocation_with_workspace_permissions(
        self,
        executable: &str,
        session_id: Option<&str>,
        model: Option<&str>,
        bypass: bool,
        read_only: bool,
        input: Vec<u8>,
    ) -> Result<NativeInvocation> {
        self.validate_workspace_permissions(bypass, read_only)?;
        let executable = executable.trim();
        let executable = if executable.is_empty() {
            self.executable()
        } else {
            executable
        };
        validate_line(executable, "CLI 可执行文件", 4096)?;
        ensure!(
            !executable.starts_with('-'),
            "CLI 可执行文件不能以连字符开头"
        );
        let session_id = session_id
            .map(|id| self.session_id(id).context("CLI 会话 ID 无效"))
            .transpose()?;

        let model = model.map(str::trim).filter(|model| !model.is_empty());
        if let Some(model) = model {
            self.validate_model(model)?;
        }

        let (base, resume_flag) = match self {
            Self::Codex => (
                &[
                    "exec",
                    "--json",
                    "--color",
                    "never",
                    "--skip-git-repo-check",
                ][..],
                "resume",
            ),
            Self::Claude => (
                &["--print", "--output-format", "stream-json", "--verbose"][..],
                "--resume",
            ),
            Self::OpenCode => (&["run", "--format", "json"][..], "--session"),
            Self::Pi => (&["--print", "--mode", "json"][..], "--session"),
            Self::Dsh => (&["--profile", "headless", "--json"][..], "--session-id"),
            Self::Custom => (&[][..], ""),
        };
        let mut args: Vec<String> = base.iter().map(|arg| (*arg).to_owned()).collect();
        if read_only {
            // exec owns --sandbox, including for its resume subcommand.
            args.extend(["--sandbox".into(), "read-only".into()]);
        }
        if bypass {
            // Codex's flag belongs to the root command, including exec resume.
            let index = if self == Self::Codex { 0 } else { args.len() };
            args.splice(
                index..index,
                self.bypass_args().iter().map(|arg| (*arg).to_owned()),
            );
        }
        let dsh_model_patch = model
            .filter(|_| self == Self::Dsh)
            .map(dsh_model_patch)
            .transpose()?;

        // Codex exec's resume subcommand has its own model flag.
        if let Some(session_id) = session_id {
            args.push(resume_flag.to_owned());
            args.push(session_id);
        }
        if read_only {
            // Restate approvals on every execution so a saved session cannot
            // restore an interactive approval policy. Execpolicy and auxiliary
            // tools can otherwise execute outside the command sandbox.
            args.extend(
                [
                    "--ignore-rules",
                    "-c",
                    "approval_policy=\"never\"",
                    "-c",
                    "web_search=\"disabled\"",
                ]
                .map(str::to_owned),
            );
            for feature in [
                "apps",
                "plugins",
                "hooks",
                "multi_agent",
                "multi_agent_v2",
                "browser_use",
                "computer_use",
                "image_generation",
                "workspace_dependencies",
                "request_permissions_tool",
            ] {
                args.extend(["-c".to_owned(), format!("features.{feature}=false")]);
            }
        }
        if let Some(model) = model.filter(|_| !matches!(self, Self::Dsh | Self::Custom)) {
            args.push("--model".to_owned());
            args.push(model.to_owned());
        }
        if matches!(self, Self::Codex | Self::Dsh) {
            args.push("-".to_owned());
        }
        Ok(NativeInvocation {
            executable: executable.to_owned(),
            args,
            input,
            dsh_model_patch,
            custom_model: model.filter(|_| self == Self::Custom).map(str::to_owned),
            permission_env: self.bypass_env().filter(|_| bypass),
            disable_python_bytecode: false,
        })
    }
}

pub(crate) struct NativeInvocation {
    pub(crate) executable: String,
    pub(crate) args: Vec<String>,
    pub(crate) input: Vec<u8>,
    pub(crate) dsh_model_patch: Option<String>,
    pub(crate) custom_model: Option<String>,
    pub(crate) permission_env: Option<(&'static str, &'static str)>,
    pub(crate) disable_python_bytecode: bool,
}

impl NativeInvocation {
    pub(crate) fn remote_command(&self, working_dir: &str) -> String {
        let directory = shell_path(working_dir, true);
        let executable = shell_path(&self.executable, false);
        let mut command = format!("CDPATH= cd {directory} && ");
        if self.disable_python_bytecode {
            command.push_str("PYTHONDONTWRITEBYTECODE=1 && export PYTHONDONTWRITEBYTECODE && ");
        }
        if let Some((bin_dir, _)) = self.executable.rsplit_once('/')
            && !bin_dir.contains(':')
        {
            let bin_dir = shell_path(if bin_dir.is_empty() { "/" } else { bin_dir }, true);
            command.push_str(&format!(
                "PATH={bin_dir}:\"${{PATH:-/usr/bin:/bin}}\" && export PATH && "
            ));
        }
        if let Some(model) = &self.custom_model {
            command.push_str(&format!(
                "CAPTERM_BOT_MODEL={} && export CAPTERM_BOT_MODEL && ",
                shell_quote(model),
            ));
        }
        if let Some((key, value)) = self.permission_env {
            command.push_str(&format!("{key}={} && export {key} && ", shell_quote(value)));
        }
        let args = self
            .args
            .iter()
            .map(|arg| shell_quote(arg))
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(patch) = &self.dsh_model_patch {
            let patch = shell_quote(patch);
            let flags = self.args[2..]
                .iter()
                .map(|arg| shell_quote(arg))
                .collect::<Vec<_>>()
                .join(" ");
            command.push_str(&format!(
                "{{ version=$({executable} --version) || exit $?; \
                 case \"${{version#v}}\" in \
                 0.2.1-rc.[5-9]|0.2.1-rc.[1-9][0-9]*|0.2.1|0.2.[2-9]*|0.2.[1-9][0-9]*|0.[3-9].*|0.[1-9][0-9].*|[1-9]*) ;; \
                 *) printf '%s\\n' 'DSH model override requires @deepseek-ai/dsh 0.2.1-rc.5 or newer.' >&2; exit 64 ;; esac; \
                 patch=$(mktemp \"${{TMPDIR:-/tmp}}/capterm-dsh.XXXXXXXX\") || exit $?; \
                 trap 'rm -f -- \"$patch\"' 0; \
                 printf '%s\\n' {patch} > \"$patch\" || exit $?; \
                 exec 3<&0; \
                 {executable} --profile headless --patch \"$patch\" {flags} <&3 3<&- & child=$!; \
                 trap 'kill -TERM \"$child\" 2>/dev/null; wait \"$child\"; exit 143' TERM; \
                 trap 'kill -INT \"$child\" 2>/dev/null; wait \"$child\"; exit 130' INT; \
                 trap 'kill -HUP \"$child\" 2>/dev/null; wait \"$child\"; exit 129' HUP; \
                 wait \"$child\"; }}"
            ));
        } else {
            command.push_str(&format!("exec {executable}"));
            if !args.is_empty() {
                command.push(' ');
                command.push_str(&args);
            }
        }
        command
    }
}

fn dsh_route(model: &str) -> Result<(&str, &str)> {
    model
        .split_once('/')
        .filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
        .context(
            "DeepSeek Harness 模型格式为 provider/model，例如 deepseek-official/deepseek-flash",
        )
}

fn dsh_model_patch(model: &str) -> Result<String> {
    let (provider, model) = dsh_route(model)?;
    Ok(serde_json::json!([{
        "id": "agent-default-model",
        "config": { "provider": provider, "model": model },
    }])
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "48f2c42d-2b55-4aef-bf00-ca621a880490";

    #[test]
    fn remote_worker_inherits_the_optional_python_bytecode_policy() -> Result<()> {
        let mut run = BotCli::Codex.invocation("codex", None, None, false, Vec::new())?;
        assert!(
            !run.remote_command("/project")
                .contains("PYTHONDONTWRITEBYTECODE")
        );
        run.disable_python_bytecode = true;
        assert!(
            run.remote_command("/project")
                .contains("PYTHONDONTWRITEBYTECODE=1 && export PYTHONDONTWRITEBYTECODE")
        );
        Ok(())
    }

    #[test]
    fn codex_file_sandbox_is_explicit_for_start_and_resume() -> Result<()> {
        for session in [None, Some(SESSION)] {
            let run = BotCli::Codex.invocation_with_workspace_permissions(
                "codex",
                session,
                Some("gpt-6.3-astra"),
                false,
                true,
                Vec::new(),
            )?;
            let args = &run.args;
            let sandbox = args.iter().position(|arg| arg == "--sandbox").unwrap();
            assert_eq!(args[sandbox + 1], "read-only");
            assert!(args.iter().any(|arg| arg == "approval_policy=\"never\""));
            assert!(args.iter().any(|arg| arg == "--ignore-rules"));
            assert!(args.iter().any(|arg| arg == "features.hooks=false"));
            assert!(!args.iter().any(|arg| arg == "--ignore-user-config"));
            assert!(!args.iter().any(|arg| arg.contains("bypass")));
            assert!(run.permission_env.is_none());
            if session.is_some() {
                let resume = args.iter().position(|arg| arg == "resume").unwrap();
                assert!(sandbox < resume);
                assert_eq!(args[resume + 1], SESSION);
            }
        }
        Ok(())
    }

    #[test]
    fn read_only_rejects_bypass_unsupported_cli_and_interactive_resume() {
        for (cli, bypass) in [
            (BotCli::Codex, true),
            (BotCli::Claude, false),
            (BotCli::OpenCode, false),
            (BotCli::Pi, false),
            (BotCli::Dsh, false),
            (BotCli::Custom, false),
        ] {
            assert!(
                cli.invocation_with_workspace_permissions(
                    cli.executable(),
                    None,
                    None,
                    bypass,
                    true,
                    Vec::new(),
                )
                .is_err()
            );
        }
        assert!(
            BotCli::Codex
                .interactive_resume_args_with_workspace_permissions(SESSION, None, false, true)
                .is_err()
        );
    }
}
