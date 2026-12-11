use super::{environment::guest_bin_path, *};
use crate::ssh::TaskExit;
use sha2::{Digest, Sha256};

const PROBE_TIMEOUT: Duration = Duration::from_secs(12);

const DIGEST: &str = r#"digest() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi
}"#;

// Token refresh keeps the JWT issuer and subject. Include the account (workspace)
// ID when present and emit only a hash. Fall back to the file hash on hosts that
// lack Python or when the credential format has no recognizable account ID.
const AUTH_IDENTITY: &str = r#"
import base64
import hashlib
import json
import sys

def stable_identity():
    auth = json.load(sys.stdin.buffer)
    mode = auth.get("auth_mode")
    api_key = auth.get("OPENAI_API_KEY")
    if isinstance(api_key, str) and api_key and mode in (None, "apikey", "api_key"):
        return ["api_key", api_key]
    if mode not in (None, "chatgpt", "chatgptAuthTokens", "chatgpt_auth_tokens"):
        raise ValueError()
    tokens = auth["tokens"]
    encoded = tokens["id_token"].split(".")[1]
    claims = json.loads(base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4)))
    issuer, subject = claims["iss"], claims["sub"]
    if not all(isinstance(value, str) and value for value in (issuer, subject)):
        raise ValueError()
    account = tokens.get("account_id")
    if not account:
        account = claims.get("https://api.openai.com/auth", {}).get("chatgpt_account_id")
    if account is not None and not isinstance(account, str):
        raise ValueError()
    return [mode or "chatgpt", issuer, subject, account]

try:
    identity = stable_identity()
    print(hashlib.sha256(json.dumps(identity).encode()).hexdigest())
except (AttributeError, KeyError, IndexError, TypeError, ValueError):
    sys.exit(1)
"#;

const PROBE: &str = r#"
case ${HOME:-} in /*) ;; *) exit 1;; esac
home=$(CDPATH= cd -- "$HOME" && pwd -P) || exit 1
uid=$(id -u) || exit 1
if stat -Lc '%u:%a' "$home" >/dev/null 2>&1; then
    ownership() { stat -Lc '%u:%a' "$1"; }
    inode() { stat -Lc '%i' "$1"; }
    executable_stamp() { stat -Lc '%i:%s:%y:%z' "$1"; }
else
    ownership() { stat -Lf '%u:%Lp' "$1"; }
    inode() { stat -Lf '%i' "$1"; }
    executable_stamp() { stat -Lf '%i:%z:%m:%c' "$1"; }
fi
private_dir() {
    if test "$create" = yes && ! test -e "$1"; then
        mkdir -m 700 -- "$1" 2>/dev/null || :
    fi
    test -d "$1" && ! test -L "$1" && test "$(ownership "$1")" = "$uid:700"
}
marker_id=
if test -z "$directory"; then
    root="${home%/}/.capterm-coordinator"
    directory="$root/$room_key"
    private_dir "$root" && private_dir "$directory" || exit 1
    marker="$directory/.capterm-workspace-id"
    if test "$create" = yes && ! test -e "$marker"; then
        (umask 077; set -C; printf '%s' "$new_id" > "$marker") 2>/dev/null || :
    fi
    test -f "$marker" && ! test -L "$marker" && test "$(ownership "$marker")" = "$uid:600" || exit 1
    test "$(wc -c < "$marker")" -eq 36 || exit 1
    marker_id=$(cat "$marker") || exit 1
    test "${#marker_id}" -eq 36 || exit 1
    case "$marker_id" in *[!0-9a-f-]*) exit 1;; esac
fi
CDPATH= cd -- "$directory" || exit 1
cwd=$(pwd -P) || exit 1
cwd_inode=$(inode "$cwd") || exit 1
exe=$(command -v "$program") || exit 1
case "$exe" in /*) ;; *) exit 1;; esac
binary=$(realpath -- "$exe") || exit 1
test -f "$binary" && test -x "$binary" || exit 1
stamp=$(executable_stamp "$binary") || exit 1
version=$("$exe" --version 2>/dev/null) || exit 1
if test "$check_resume" = yes; then
    help=$("$exe" exec resume --help 2>/dev/null) || exit 1
    for flag in --json --ignore-user-config --ignore-rules --skip-git-repo-check \
                --output-schema --image --model --dangerously-bypass-approvals-and-sandbox; do
        case "$help" in *"$flag"*) ;; *) exit 1;; esac
    done
fi
codex_home=${CODEX_HOME:-"${home%/}/.codex"}
case "$codex_home" in /*) ;; *) exit 1;; esac
codex_home=$(realpath -- "$codex_home" 2>/dev/null || realpath -m -- "$codex_home") || exit 1
machine=$(head -c 128 /etc/machine-id 2>/dev/null || :)
test "$wsl" != yes || test -n "$machine" || exit 1
file_digest() {
    if test -f "$1"; then
        value=$(digest < "$1") || return 1
        printf '%s' "${value%% *}"
    else
        test ! -e "$1" || return 1
    fi
}
auth_file="$codex_home/auth.json"
if test -f "$auth_file" && command -v python3 >/dev/null 2>&1 \
    && auth=$(python3 -I -c "$auth_identity" < "$auth_file" 2>/dev/null); then
    auth="account:$auth"
else
    auth=$(file_digest "$auth_file") || exit 1
fi
config=$(file_digest "$codex_home/config.toml") || exit 1
profile_config=
if test -n "$profile_file"; then
    profile_config=$(file_digest "$codex_home/$profile_file") || exit 1
fi
identity=$({
    printf '%s\000' "$uid" "$machine" "$home" "$codex_home" "$cwd" "$cwd_inode" "$marker_id" \
        "$exe" "$binary" "$stamp" "$version" "$auth" "$config" "$profile_config"
    for name in $variable_names; do
        eval 'printf "%s\000" "${'"$name"'+set}" "${'"$name"'-}"'
    done
} | digest) || exit 1
printf '%s\000%s\000' "$cwd" "${identity%% *}"
"#;

pub(super) struct GuestBinding {
    pub cwd: String,
    pub identity: String,
    probe: String,
    tag: String,
}

impl GuestBinding {
    pub(super) async fn read(
        environment: &ConfigEnvironment<'_>,
        workspace: &Path,
        working_dir: &str,
        executable: &str,
        settings: &codex_config::Settings,
        create: bool,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<Self> {
        let room_key = workspace
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        // The target path contains only a digest, even for callers using a test workspace.
        let room_key = hex::encode(Sha256::digest(room_key.as_bytes()));
        let source = probe_script(
            working_dir,
            executable,
            &room_key,
            settings.native_profile(),
            &settings
                .native_guest_variables()
                .into_iter()
                .collect::<Vec<_>>()
                .join(" "),
            environment.guest.is_some(),
        );
        let mode = if create {
            format!(
                "create=yes\ncheck_resume=yes\nnew_id={}\n",
                uuid::Uuid::new_v4()
            )
        } else {
            String::from("create=no\ncheck_resume=no\n")
        };
        let script = format!("{mode}{source}");
        let bytes = if let Some(connection) = environment.remote {
            remote::query_cancellable(connection, &script, 16 * 1024, cancel).await?
        } else {
            let guest = environment.guest.context("找不到 Codex 执行环境")?;
            let (exit, bytes, _) = wsl::capture(
                &guest.distro,
                &script,
                &[],
                cancel,
                PROBE_TIMEOUT,
                16 * 1024,
            )
            .await?;
            ensure!(exit == TaskExit::Exited(0), "无法核对 WSL Codex 续聊环境");
            bytes
        };
        let (cwd, identity) = parse_probe(&bytes)?;
        Ok(Self {
            cwd,
            identity,
            probe: source,
            tag: uuid::Uuid::new_v4().simple().to_string(),
        })
    }

    pub(super) fn guard(&self) -> String {
        let expected = hex::encode(Sha256::digest(format!("{}\0{}\0", self.cwd, self.identity)));
        let cwd = shell_quote(&self.cwd);
        // Verify again inside the actual launch shell, before the CLI can read its prompt.
        // macOS /bin/sh (Bash 3.2) misparses case patterns in nested command substitutions.
        format!(
            "{DIGEST}\nreject_binding() {{ printf '%s\\n' {} >&2; exit 124; }}\n\
             probe_binding() (\ncreate=no\ncheck_resume=no\n{}\n)\n\
             CDPATH= cd -- {cwd} || reject_binding\n\
             actual=$(probe_binding 2>/dev/null | digest) || reject_binding\n\
             test \"$(pwd -P)\" = {cwd} && test \"${{actual%% *}}\" = {expected} || reject_binding\n",
            self.tag, self.probe,
        )
    }

    pub(super) fn rejected_launch(&self, exit: &TaskExit, output: &ProcessOutput) -> bool {
        *exit == TaskExit::Exited(124)
            && output.stdout.is_empty()
            && output
                .stderr
                .split(|&byte| byte == b'\n')
                .any(|line| line == self.tag.as_bytes())
    }
}

fn probe_script(
    working_dir: &str,
    executable: &str,
    room_key: &str,
    profile: Option<&str>,
    variables: &str,
    wsl: bool,
) -> String {
    let directory = shell_quote(working_dir);
    let program = shell_quote(executable);
    let profile_file =
        shell_quote(&profile.map_or_else(String::new, |name| format!("{name}.config.toml")));
    let variables = shell_quote(variables);
    let wsl = if wsl { "yes" } else { "no" };
    let bin_path = guest_bin_path(executable);
    let auth_identity = shell_quote(AUTH_IDENTITY);
    format!(
        "{DIGEST}\n{bin_path}\ndirectory={directory}\nprogram={program}\nroom_key={room_key}\n\
         profile_file={profile_file}\nvariable_names={variables}\nwsl={wsl}\nauth_identity={auth_identity}\n{PROBE}"
    )
}

fn parse_probe(bytes: &[u8]) -> Result<(String, String)> {
    let fields: Vec<_> = std::str::from_utf8(bytes)?.split('\0').collect();
    let [cwd, hash, ""] = fields.as_slice() else {
        bail!("Codex 续聊环境未返回有效标识");
    };
    ensure!(
        cwd.starts_with('/') && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Codex 续聊环境标识无效"
    );
    Ok(((*cwd).to_owned(), (*hash).to_owned()))
}

#[derive(Debug)]
pub(super) struct StaleGuestBinding;

impl std::fmt::Display for StaleGuestBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Codex 执行环境在启动前发生变化")
    }
}

impl std::error::Error for StaleGuestBinding {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_probe_and_launch_guard_detect_target_changes() -> Result<()> {
        #[cfg(unix)]
        let shell = PathBuf::from("/bin/sh");
        #[cfg(windows)]
        let shell = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default())
            .join("Git/bin/sh.exe");
        if !shell.is_file() {
            return Ok(());
        }

        let root = tempfile::tempdir()?;
        let path = |script: &str| -> Result<String> {
            let output = std::process::Command::new(&shell)
                .args(["-c", script])
                .current_dir(root.path())
                .output()?;
            ensure!(
                output.status.success(),
                "fixture could not resolve its directory"
            );
            Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
        };
        let home = path("pwd -P")?;
        let exe = format!("{home}/fake codex");
        let setup = format!(
            "mkdir '.codex' 'project with spaces'; printf 'account A' > .codex/auth.json; \
             printf '#!/bin/sh\\nprintf \"%%s\\\\n\" \"--json --ignore-user-config --ignore-rules --skip-git-repo-check --output-schema --image --model --dangerously-bypass-approvals-and-sandbox\"\\n' > {exe}; chmod +x {exe}",
            exe = shell_quote(&exe),
        );
        path(&setup)?;
        let directory = format!("{home}/project with spaces");
        let source = probe_script(&directory, &exe, "room", None, "OPENAI_API_KEY", false);
        let run = |script: &str, api_key: &str| {
            std::process::Command::new(&shell)
                .args(["-c", script])
                .env("HOME", &home)
                .env_remove("CODEX_HOME")
                .env("OPENAI_API_KEY", api_key)
                .output()
        };
        let output = run(
            &format!("create=yes\ncheck_resume=yes\n{source}"),
            "secret A",
        )?;
        ensure!(
            output.status.success(),
            "fixture probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let (cwd, identity) = parse_probe(&output.stdout)?;
        assert_eq!(cwd, directory);
        assert!(
            !output
                .stdout
                .windows(b"secret A".len())
                .any(|slice| slice == b"secret A")
        );
        let binding = GuestBinding {
            cwd,
            identity,
            probe: source,
            tag: "fixture-tag".to_owned(),
        };
        let launch = format!("{}printf 'run'", binding.guard());
        let unchanged = run(&launch, "secret A")?;
        ensure!(
            unchanged.status.success(),
            "fixture launch rejected: {}",
            String::from_utf8_lossy(&unchanged.stderr)
        );
        assert_eq!(unchanged.stdout, b"run");
        let changed = run(&launch, "secret B")?;
        assert!(binding.rejected_launch(
            &TaskExit::Exited(changed.status.code().unwrap() as u32),
            &ProcessOutput {
                stdout: changed.stdout,
                stderr: changed.stderr,
            },
        ));
        std::fs::write(root.path().join(".codex/auth.json"), "account B")?;
        assert_eq!(run(&launch, "secret A")?.status.code(), Some(124));
        Ok(())
    }

    #[test]
    fn uncertain_guest_exit_and_partial_json_do_not_authorize_retry() {
        for exit in [
            TaskExit::ChannelClosed,
            TaskExit::CancellationUnconfirmed,
            TaskExit::OutcomeUnknown("input delivery interrupted".into()),
            TaskExit::Exited(7),
        ] {
            let error = guest_process_output(
                Ok((
                    exit,
                    ProcessOutput {
                        stdout: br#"{"type":"thread.started","thread_id":"abcd"}"#.to_vec(),
                        stderr: b"maximum context length".to_vec(),
                    },
                )),
                "SSH",
                true,
                None,
            )
            .err()
            .unwrap();
            assert!(error.is::<UnconfirmedCoordinatorRequest>());
        }
        let error = parse_coordinator_output(
            BotCli::Codex,
            &ProcessOutput {
                stdout: br#"{"type":"item.completed","item":{"type":"agent_message","text":"partial response"}}"#.to_vec(),
                stderr: vec![],
            },
            true,
        ).err().unwrap();
        assert!(error.is::<UnconfirmedCoordinatorRequest>());
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires an installed WSL distribution, does not call a model"]
    async fn wsl_private_workspace_and_account_refresh() -> Result<()> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

        let distro = wsl::installed()
            .await?
            .into_iter()
            .next()
            .context("没有 WSL 发行版")?;
        let scratch = wsl::Scratch::create(&distro).await?;
        let launcher = format!("{}/codex", scratch.linux);
        let home = format!(
            "export HOME={}; unset CODEX_HOME\n",
            shell_quote(&scratch.linux)
        );
        wsl::query(&distro, &format!(
            "{}mkdir \"$HOME/.codex\"; printf '%s\\n' {} {} > \"$HOME/codex\"; chmod +x \"$HOME/codex\"",
            home,
            shell_quote("#!/bin/sh"),
            shell_quote("echo --json --ignore-user-config --ignore-rules --skip-git-repo-check --output-schema --image --model --dangerously-bypass-approvals-and-sandbox"),
        ), 1024).await?;
        let auth = scratch.host.join(".codex/auth.json");
        let write_auth = |person, token| {
            let claims = serde_json::json!({"iss":"issuer","sub":person});
            let jwt = format!(
                "header.{}.signature",
                URL_SAFE_NO_PAD.encode(claims.to_string())
            );
            let data = serde_json::json!({
                "auth_mode":"chatgpt",
                "last_refresh": token,
                "tokens": {"id_token": jwt, "access_token": token, "account_id": "workspace"}
            });
            std::fs::write(&auth, data.to_string())
        };
        write_auth("one", "initial")?;
        let probe = format!(
            "{}{}",
            home,
            probe_script("", &launcher, "room", None, "", true)
        );
        let create = format!(
            "create=yes\ncheck_resume=yes\nnew_id={}\n{probe}",
            uuid::Uuid::new_v4()
        );
        let (cwd, identity) = parse_probe(&wsl::query(&distro, &create, 4096).await?)?;
        assert_eq!(cwd, format!("{}/.capterm-coordinator/room", scratch.linux));
        let binding = GuestBinding {
            cwd,
            identity,
            probe,
            tag: "fixture-tag".into(),
        };
        let check = format!("{}{}printf 'launched'", home, binding.guard());
        assert_eq!(wsl::query(&distro, &check, 4096).await?, b"launched");

        let python = wsl::query(&distro, "command -v python3 || :", 1024).await?;
        if !python.is_empty() {
            write_auth("one", "renewed")?;
            assert_eq!(wsl::query(&distro, &check, 4096).await?, b"launched");
        }
        write_auth("two", "different account")?;
        assert!(wsl::query(&distro, &check, 4096).await.is_err());
        assert!(
            scratch
                .host
                .join(".capterm-coordinator/room/.capterm-workspace-id")
                .is_file()
        );
        Ok(())
    }
}
