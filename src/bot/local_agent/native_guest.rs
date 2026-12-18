use super::{environment::guest_bin_path, *};
use crate::ssh::TaskExit;
use sha2::{Digest, Sha256};

const PROBE_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) async fn history_location(
    environment: &ConfigEnvironment<'_>,
    working_dir: &str,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Vec<u8>> {
    let directory = shell_quote(working_dir);
    let script = format!(
        r#"
case "$HOME" in /*) ;; *) exit 1;; esac
home=$(CDPATH= cd -- "$HOME" && pwd -P) || exit 1
uid=$(id -u) || exit 1
machine=$(head -c 128 /etc/machine-id 2>/dev/null || :)
directory={directory}
if test -n "$directory"; then
    CDPATH= cd -- "$directory" || exit 1
    cwd=$(pwd -P) || exit 1
    inode=$(stat -Lc '%d:%i' "$cwd" 2>/dev/null || stat -Lf '%d:%i' "$cwd") || exit 1
fi
printf '%s\000' "$home" "$uid" "$machine" "${{cwd:-}}" "${{inode:-}}""#
    );
    query(environment, &script, cancel).await
}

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
marker_id= session_dir= session_inode=
if test -z "$directory" || test "$kind" = pi || test "$kind" = dsh || test "$kind" = opencode; then
    root="${home%/}/.capterm-coordinator"
    room="$root/$room_key"
    private_dir "$root" && private_dir "$room" || exit 1
    marker="$room/.capterm-workspace-id"
    if test "$create" = yes && ! test -e "$marker"; then
        (umask 077; set -C; printf '%s' "$new_id" > "$marker") 2>/dev/null || :
    fi
    test -f "$marker" && ! test -L "$marker" && test "$(ownership "$marker")" = "$uid:600" || exit 1
    test "$(wc -c < "$marker")" -eq 36 || exit 1
    marker_id=$(cat "$marker") || exit 1
    test "${#marker_id}" -eq 36 || exit 1
    case "$marker_id" in *[!0-9a-f-]*) exit 1;; esac
    if test -z "$directory"; then directory="$room"; fi
    if test "$kind" = pi || test "$kind" = dsh; then
        session_dir="$room/$kind-sessions"
        private_dir "$session_dir" || exit 1
        session_inode=$(inode "$session_dir") || exit 1
    fi
fi
CDPATH= cd -- "$directory" || exit 1
cwd=$(pwd -P) || exit 1
cwd_inode=$(inode "$cwd") || exit 1
exe=$(command -v "$program") || exit 1
case "$exe" in /*) ;; *) exit 1;; esac
binary=$(realpath -- "$exe") || exit 1
test -f "$binary" && test -x "$binary" || exit 1
stamp=$(executable_stamp "$binary") || exit 1
version=$("$exe" --version </dev/null 2>/dev/null) || exit 1
if test "$check_resume" = yes && test "$kind" = codex; then
    help=$("$exe" exec resume --help </dev/null 2>/dev/null) || exit 1
    for flag in --json --ignore-user-config --ignore-rules --skip-git-repo-check \
                --output-schema --image --model --dangerously-bypass-approvals-and-sandbox; do
        case "$help" in *"$flag"*) ;; *) exit 1;; esac
    done
elif test "$check_resume" = yes && test "$kind" != dsh; then
    case "$kind" in
        claude) flags='--resume --session-id --input-format' ;;
        pi) flags='--session --session-dir --extension' ;;
        opencode) flags='--session --format --file --agent'
            test "$opencode_version" != 2 || flags="$flags --standalone" ;;
        *) exit 1 ;;
    esac
    if test "$kind" = opencode; then
        help=$("$exe" run --help </dev/null 2>&1) || exit 1
    else
        help=$("$exe" --help </dev/null 2>/dev/null) || exit 1
    fi
    for flag in $flags; do
        printf '%s\n' "$help" | grep -Eq "(^|[[:space:],])$flag([[:space:]=,]|$)" || exit 1
    done
fi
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
if test "$kind" = codex; then
codex_home=${CODEX_HOME:-"${home%/}/.codex"}
case "$codex_home" in /*) ;; *) exit 1;; esac
codex_home=$(realpath -- "$codex_home" 2>/dev/null || realpath -m -- "$codex_home") || exit 1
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
else
    fingerprint_other || exit 1
fi
"#;

const OTHER_IDENTITY: &str = r#"
fingerprint_other() {
    custom_names=
    auth= account=
    case "$kind" in
    claude)
        config_dir=${CLAUDE_CONFIG_DIR:-"$home/.claude"}
        # Auth status identifies OAuth accounts even when their tokens live in a keychain.
        # Capture and hash it here. Neither its output nor the config files leave the target.
        status=$("$exe" auth status --json </dev/null 2>/dev/null) || return 1
        printf '%s\n' "$status" | grep -Eq '"loggedIn"[[:space:]]*:[[:space:]]*true([[:space:],}]|$)' || return 1
        auth=$(printf '%s' "$status" | digest) || return 1
        for file in "$config_dir/settings.json" "$cwd/.claude/settings.json" \
            "$cwd/.claude/settings.local.json" /etc/claude-code/managed-settings.json \
            '/Library/Application Support/ClaudeCode/managed-settings.json'; do
            if test -f "$file" && grep -Eq '"apiKeyHelper"[[:space:]]*:' "$file"; then
                return 1
            fi
        done
        files() {
            stamp_file "$config_dir/settings.json" &&
            stamp_file "$cwd/.claude/settings.json" &&
            stamp_file "$cwd/.claude/settings.local.json" &&
            stamp_file /etc/claude-code/managed-settings.json &&
            stamp_file '/Library/Application Support/ClaudeCode/managed-settings.json' &&
            stamp_file "${AWS_CONFIG_FILE:-"$home/.aws/config"}" &&
            stamp_file "${AWS_SHARED_CREDENTIALS_FILE:-"$home/.aws/credentials"}" &&
            stamp_file "${GOOGLE_APPLICATION_CREDENTIALS:-"$home/.config/gcloud/application_default_credentials.json"}"
        }
        # OAuth refresh can rewrite .credentials.json without changing the account.
        case "$status" in
            *'"email": "'*|*'"email":"'*)
                account= ;;
            *)
                account=$(file_digest "$config_dir/.credentials.json") || return 1 ;;
        esac
        ;;
    pi)
        config_dir=${PI_CODING_AGENT_DIR:-"$home/.pi/agent"}
        for file in "$config_dir/models.json" "$config_dir/auth.json"; do
            if test -f "$file" && grep -Eq '(^|:)[[:space:]]*"!' "$file"; then
                return 1
            fi
        done
        auth_file="$config_dir/auth.json"
        if test -f "$auth_file" && command -v python3 >/dev/null 2>&1 \
            && account=$(python3 -I -c "$pi_auth_identity" < "$auth_file" 2>/dev/null); then
            :
        else
            account=$(file_digest "$auth_file") || return 1
        fi
        catalog="$config_dir/models-store.json"
        if test -f "$catalog" && command -v python3 >/dev/null 2>&1 \
            && auth=$(python3 -I -c "$pi_catalog_identity" < "$catalog" 2>/dev/null); then
            :
        else
            auth=$(file_digest "$catalog") || return 1
        fi
        files() {
            stamp_file "$config_dir/models.json" &&
            stamp_file "$config_dir/settings.json" &&
            stamp_file "$cwd/.pi/settings.json" &&
            stamp_file "${AWS_CONFIG_FILE:-"$home/.aws/config"}" &&
            stamp_file "${AWS_SHARED_CREDENTIALS_FILE:-"$home/.aws/credentials"}" &&
            stamp_file "${GOOGLE_APPLICATION_CREDENTIALS:-"$home/.config/gcloud/application_default_credentials.json"}"
        }
        ;;
    opencode)
        # Keep provider settings and account identifiers on the target.
        command -v python3 >/dev/null || return 1
        config_dir="${XDG_CONFIG_HOME:-"$home/.config"}/opencode"
        data_dir="${XDG_DATA_HOME:-"$home/.local/share"}/opencode"
        config_override=${OPENCODE_CONFIG_DIR:-"$config_dir"}
        case "$config_dir:$data_dir:$config_override:${OPENCODE_CONFIG:-/}" in
            /*:/*:/*:/*) ;; *) return 1;;
        esac
        files() {
            stamp_file "$data_dir/auth.json" &&
            stamp_file "${AWS_CONFIG_FILE:-"$home/.aws/config"}" &&
            stamp_file "${AWS_SHARED_CREDENTIALS_FILE:-"$home/.aws/credentials"}" &&
            stamp_file "${GOOGLE_APPLICATION_CREDENTIALS:-"$home/.config/gcloud/application_default_credentials.json"}" || return 1
            for file in "$config_dir/opencode.json" "$config_dir/opencode.jsonc" \
                "$config_override/opencode.json" "$config_override/opencode.jsonc" \
                "${OPENCODE_CONFIG:-}"; do
                stamp_file "$file" || return 1
            done
            if test "$opencode_version" = 2; then
                stamp_file "$config_dir/plugins/cannbot-vk.js" &&
                stamp_file "$config_dir/auth.json" &&
                stamp_file "$home/.opencode/auth.json" || return 1
            fi
        }
        for source in "$config_dir/opencode.json" "$config_dir/opencode.jsonc" \
            "$config_override/opencode.json" "$config_override/opencode.jsonc" \
            "${OPENCODE_CONFIG:-}"; do
            if test -f "$source"; then
                names=$(LC_ALL=C grep -oE '\{env:[a-zA-Z_][a-zA-Z0-9_]*\}' "$source" | sed -e 's/^{env://' -e 's/}$//')
                custom_names="$custom_names $names"
                # File interpolation can source credentials outside these known paths.
                if grep -Fq '{file:' "$source"; then return 1; fi
            fi
        done
        if test -n "${OPENCODE_CONFIG_CONTENT:-}"; then
            case "$OPENCODE_CONFIG_CONTENT" in *'{file:'*) return 1;; esac
            names=$(printf '%s\n' "$OPENCODE_CONFIG_CONTENT" |
                LC_ALL=C grep -oE '\{env:[a-zA-Z_][a-zA-Z0-9_]*\}' | sed -e 's/^{env://' -e 's/}$//')
            custom_names="$custom_names $names"
        fi
        case "$opencode_version:$version" in
            1:1.*|1:v1.*|1:'opencode v1.'*) session_dir="$room/opencode.db" ;;
            2:2.*|2:v2.*|2:'opencode v2.'*)
                paths=$("$exe" debug paths </dev/null 2>/dev/null) || return 1
                session_dir=$(printf '%s\n' "$paths" | sed -n 's/^[[:space:]]*db[[:space:]][[:space:]]*//p') || return 1
                case "$session_dir" in /*) ;; *) return 1;; esac
                ;;
            *) return 1;;
        esac
        for sidecar in "$session_dir-wal" "$session_dir-shm" "$session_dir-journal"; do
            if test -e "$sidecar" || test -L "$sidecar"; then
                owned_file "$sidecar" || return 1
            fi
        done
        if test -e "$session_dir" || test -L "$session_dir"; then
            owned_file "$session_dir" || return 1
            if test "$opencode_version" = 1; then
                test "$mode" = 600 || return 1
            else
                account=$(opencode_accounts) || return 1
            fi
        elif test "$opencode_version" = 2; then
            # The empty account set has the same fingerprint after a fresh DB is initialized.
            account=$(printf '[]' | digest) || return 1
            account=${account%% *}
            python3 -I -c 'import sqlite3' || return 1
        else
            python3 -I -c 'import sqlite3' || return 1
        fi
        ;;
    dsh)
        # Headless runs get a new DSH_HOME and use the built-in provider.
        config_dir=
        test -n "${DEEPSEEK_API_KEY:-}" || return 1
        files() { :; }
        ;;
    *) return 1 ;;
    esac
    stamp_file() {
        hash=$(file_digest "$1") || return 1
        printf '%s\n' "$hash"
    }
    file_stamps=$(files) || return 1
    if test -d "$config_dir"; then
        config_root=$(CDPATH= cd -- "$config_dir" && pwd -P) || return 1
        config_inode=$(inode "$config_root") || return 1
    else
        test ! -e "$config_dir" || return 1
        config_root= config_inode=
    fi
    # Login shell startup can change SSH_CONNECTION and other unrelated variables.
    # Keep the provider variables on target, including keys for custom Pi providers.
    # OpenCode uses XDG storage paths. Login metadata such as XDG_SESSION_ID changes on reconnect.
    if test "$kind" = pi; then
        for config_file in "$config_dir/models.json" "$config_dir/auth.json"; do
            if test -f "$config_file"; then
                names=$(LC_ALL=C grep -oE '\$\{?[a-zA-Z_][a-zA-Z0-9_]*' "$config_file" | tr -d '${')
                custom_names="$custom_names $names"
            fi
        done
    fi
    relevant_env() {
        env | LC_ALL=C awk -v "kind=$kind" -v "custom_names=$custom_names" -v "names_only=$1" '
        BEGIN {
            count = split(custom_names, names, /[[:space:]]+/)
            for (i = 1; i <= count; i++) custom[names[i]] = 1
        }
        /^[a-zA-Z_][a-zA-Z0-9_]*=/ {
            name = $0; sub(/=.*/, "", name)
            keep = name in custom ||
                   name ~ /^(ANTHROPIC_|CLAUDE_|PI_|OPENAI_|AZURE_|AWS_|GOOGLE_|VERTEX_|DEEPSEEK_|CLOUD_ML_|GEMINI_|MISTRAL_)/ ||
                   (kind == "opencode" &&
                     (name ~ /^(OPENCODE_|GITHUB_|OPENROUTER_|CANNBOT_)/ ||
                      name ~ /^XDG_(CONFIG_HOME|CONFIG_DIRS|DATA_HOME|DATA_DIRS|CACHE_HOME|STATE_HOME|RUNTIME_DIR)$/)) ||
                   name ~ /(_API_KEY|_TOKEN|_BASE_URL|_API_URL|_PROXY)$/ ||
                   name ~ /^(PATH|http_proxy|https_proxy|all_proxy|no_proxy)$/
        }
        keep { print names_only == "yes" ? name : $0 }
    ' | LC_ALL=C sort -u
    }
    if test "$kind" = opencode || test "$kind" = dsh; then
        # Hash whole values unambiguously even when a configured secret contains
        # newlines. The name selector emits only POSIX shell identifiers.
        names=$(relevant_env yes) || return 1
        env_stamps=$(for name in $names; do
            eval 'printf "%s\000" "$name" "${'"$name"'+set}" "${'"$name"'-}"'
        done | digest) || return 1
    else
        env_stamps=$(relevant_env no | digest) || return 1
    fi
    identity=$(
        printf '%s\000' "$kind" "$uid" "$machine" "$home" "$cwd" "$cwd_inode" "$marker_id" \
            "$session_dir" "$session_inode" "$exe" "$binary" "$stamp" "$version" \
            "$config_dir" "$config_root" "$config_inode" "$auth" "$account" "$file_stamps" "$env_stamps" | digest
    ) || return 1
    printf '%s\000%s\000%s\000' "$cwd" "${identity%% *}" "$session_dir"
}
"#;

const PI_CATALOG_IDENTITY: &str = r#"
import hashlib
import json
import sys

providers = json.load(sys.stdin.buffer)
for provider in providers.values():
    if isinstance(provider, dict):
        for field in ("checkedAt", "lastModified", "etag"):
            provider.pop(field, None)
print(hashlib.sha256(json.dumps(providers, sort_keys=True).encode()).hexdigest())
"#;

const PI_AUTH_IDENTITY: &str = r#"
import base64
import hashlib
import json
import sys

credentials = json.load(sys.stdin.buffer)
for provider, credential in credentials.items():
    if not isinstance(credential, dict) or credential.get("type") != "oauth":
        continue
    try:
        token = credential["access"].split(".")[1]
        claims = json.loads(base64.urlsafe_b64decode(token + "=" * (-len(token) % 4)))
        principal = [claims["iss"], claims["sub"]]
        if not all(isinstance(field, str) and field for field in principal):
            raise ValueError()
    except (AttributeError, KeyError, IndexError, TypeError, ValueError):
        principal = None
    if principal is not None or credential.get("accountId"):
        stable = {key: value for key, value in credential.items()
                  if key not in ("access", "refresh", "expires")}
        credentials[provider] = [stable, principal]
print(hashlib.sha256(json.dumps(credentials, sort_keys=True).encode()).hexdigest())
"#;

pub(super) struct GuestBinding {
    pub cwd: String,
    pub identity: String,
    pub session_dir: Option<String>,
    pub opencode_version: Option<opencode_config::Version>,
    pub resume_guard: Option<String>,
    probe: String,
    probe_digest: String,
    tag: String,
}

impl GuestBinding {
    pub(super) async fn read(
        environment: &ConfigEnvironment<'_>,
        workspace: &Path,
        working_dir: &str,
        executable: &str,
        cli: BotCli,
        settings: Option<&codex_config::Settings>,
        opencode_version: Option<opencode_config::Version>,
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
            cli,
            settings.and_then(codex_config::Settings::native_profile),
            &settings
                .map(codex_config::Settings::native_guest_variables)
                .unwrap_or_default()
                .into_iter()
                .collect::<Vec<_>>()
                .join(" "),
            environment.guest.is_some(),
            opencode_version,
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
        let bytes = query(environment, &script, cancel).await?;
        Self::from_probe(&bytes, source, cli, opencode_version)
    }

    fn from_probe(
        bytes: &[u8],
        probe: String,
        cli: BotCli,
        opencode_version: Option<opencode_config::Version>,
    ) -> Result<Self> {
        let (cwd, identity, session_dir) = parse_probe(bytes)?;
        ensure!(
            matches!(cli, BotCli::Pi | BotCli::OpenCode | BotCli::Dsh) == session_dir.is_some()
        );
        Ok(Self {
            cwd,
            identity,
            session_dir,
            opencode_version,
            resume_guard: None,
            probe,
            probe_digest: hex::encode(Sha256::digest(bytes)),
            tag: uuid::Uuid::new_v4().simple().to_string(),
        })
    }

    pub(super) fn guard(&self) -> String {
        let session_check = self.resume_guard.as_deref().map_or_else(String::new, |check| {
            format!("check_session() (\n{check}\n)\ncheck_session >/dev/null 2>&1 || reject_binding\n")
        });
        format!("{}{session_check}", self.environment_guard())
    }

    fn environment_guard(&self) -> String {
        let cwd = shell_quote(&self.cwd);
        let expected = &self.probe_digest;
        // Verify again inside the actual launch shell, before the CLI can read its prompt.
        // macOS /bin/sh (Bash 3.2) misparses case patterns in nested command substitutions.
        format!(
            "{DIGEST}\nreject_binding() {{ printf '%s\\n' {} >&2; exit 124; }}\n\
             probe_binding() (\ncreate=no\ncheck_resume=no\n{}\n)\n\
             actual=$(probe_binding 2>/dev/null | digest) || reject_binding\n\
             test \"${{actual%% *}}\" = {expected} || reject_binding\n\
             CDPATH= cd -- {cwd} && test \"$(pwd -P)\" = {cwd} || reject_binding\n",
            self.tag, self.probe,
        )
    }

    pub(super) async fn claude_file(
        &self,
        environment: &ConfigEnvironment<'_>,
        id: &str,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<String> {
        ensure!(BotCli::Claude.session_id(id).as_deref() == Some(id));
        let name = shell_quote(&format!("{id}.jsonl"));
        let check = format!(
            r#"{FILE_INFO}
root=${{CLAUDE_CONFIG_DIR:-"$HOME/.claude"}}
matches=0
for folder in "$root"/projects/*; do
    test -d "$folder" && ! test -L "$folder" || continue
    file="$folder"/{name}
    test -s "$file" && owned_file "$file" || continue
    case "$mode" in *[2367][0-7]|*[0-7][2367]) continue;; esac
    matches=$((matches + 1))
    selected="$file"
    selected_info="$info"
done
test "$matches" -eq 1 || exit 1
printf '%s\000%s' "$selected" "$selected_info""#
        );
        self.checked_file(environment, &check, cancel)
            .await
            .map(|bytes| {
                let expected = hex::encode(Sha256::digest(bytes));
                pinned_file_check(&check, &expected)
            })
    }

    pub(super) async fn pi_file(
        &self,
        environment: &ConfigEnvironment<'_>,
        candidate: &Path,
        id: &str,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<String> {
        let directory = self.session_dir.as_deref().context("Pi 缺少原生会话目录")?;
        let path = candidate.to_str().context("Pi 会话文件路径不是 UTF-8")?;
        let name = path
            .strip_prefix(directory)
            .and_then(|rest| rest.strip_prefix('/'))
            .context("Pi 会话文件不在当前主会话目录")?;
        ensure!(!name.contains('/') && name.ends_with(".jsonl"));
        let path = shell_quote(path);
        let check = format!(
            r#"{FILE_INFO}
file={path}
owned_file "$file" && test "$mode" = 600 || exit 1
# Read only the bounded JSONL header, with no transcript messages.
head -c 16384 < "$file" | {{ IFS= read -r header && printf '%s' "$header"; }}"#
        );
        let bytes = self.checked_file(environment, &check, cancel).await?;
        let header: serde_json::Value = serde_json::from_slice(&bytes)?;
        ensure!(
            header["type"] == "session" && header["id"] == id && header["cwd"] == self.cwd,
            "Pi 原生会话 ID 或工作目录不匹配"
        );
        let expected = hex::encode(Sha256::digest(bytes));
        Ok(pinned_file_check(&check, &expected))
    }

    pub(super) async fn opencode_session(
        &self,
        environment: &ConfigEnvironment<'_>,
        version: opencode_config::Version,
        id: &str,
        with_step: bool,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<(i64, Option<opencode_session::StoredStep>, String)> {
        ensure!(BotCli::OpenCode.session_id(id).as_deref() == Some(id));
        let path = self
            .session_dir
            .as_deref()
            .context("找不到 OpenCode 会话数据库")?;
        let query = opencode_session::guest_session_query(path, &self.cwd, version, id, with_step);
        let bytes = self.checked_file(environment, &query, cancel).await?;
        let (created, step) = serde_json::from_slice(&bytes)?;
        let expected = hex::encode(Sha256::digest(bytes));
        Ok((created, step, pinned_file_check(&query, &expected)))
    }

    pub(super) async fn dsh_session(
        &self,
        environment: &ConfigEnvironment<'_>,
        id: &str,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<(String, String)> {
        ensure!(BotCli::Dsh.session_id(id).as_deref() == Some(id));
        let root = self
            .session_dir
            .as_deref()
            .context("找不到 DeepSeek Harness 会话目录")?;
        let project = format!("{root}/{}", native_local::dsh_project_directory(&self.cwd));
        let session = shell_quote(&format!("{project}/{id}"));
        let project = shell_quote(&project);
        let check = format!(
            r#"{FILE_INFO}
directory_identity() {{
    test -d "$1" && ! test -L "$1" || return 1
    stat -Lc '%u:%a:%d:%i' "$1" 2>/dev/null || stat -Lf '%u:%Lp:%d:%i' "$1"
}}
project={project}
session={session}
project_info=$(directory_identity "$project") || exit 1
session_info=$(directory_identity "$session") || exit 1
case "$project_info:$session_info" in "$owner:700:"*":$owner:700:"*) ;; *) exit 1;; esac
for file in "$session"/session.jsonl "$session"/session.jsonl.zstd "$session"/session.v*.jsonl "$session"/session.v*.jsonl.zstd; do
    test -s "$file" && owned_file "$file" && test "$mode" = 600 || continue
    printf '%s\n' "${{file##*/}}" | grep -Eq '^session(\.v[1-9][0-9]*)?\.jsonl(\.zstd)?$' || continue
    printf '%s\000%s' "$project_info" "$session_info"
    exit 0
done
exit 1"#
        );
        let bytes = self.checked_file(environment, &check, cancel).await?;
        let expected = hex::encode(Sha256::digest(bytes));
        let guard = pinned_file_check(&check, &expected);
        Ok((expected, guard))
    }

    async fn checked_file(
        &self,
        environment: &ConfigEnvironment<'_>,
        check: &str,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<Vec<u8>> {
        let script = format!("{}{check}", self.environment_guard());
        query(environment, &script, cancel).await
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

const FILE_INFO: &str = r#"
owner=$(id -u) || exit 1
owned_file() {
    test -f "$1" && ! test -L "$1" || return 1
    info=$(stat -Lc '%u:%h:%a:%i' "$1" 2>/dev/null || stat -Lf '%u:%l:%Lp:%i' "$1") || return 1
    case "$info" in "$owner:1:"*) ;; *) return 1;; esac
    mode=${info%:*}
    mode=${mode##*:}
}
"#;

fn pinned_file_check(check: &str, expected: &str) -> String {
    format!(
        "file_identity() (\n{check}\n)\n\
         actual=$(file_identity | digest) && test \"${{actual%% *}}\" = {expected}"
    )
}

fn probe_script(
    working_dir: &str,
    executable: &str,
    room_key: &str,
    cli: BotCli,
    profile: Option<&str>,
    variables: &str,
    wsl: bool,
    opencode_version: Option<opencode_config::Version>,
) -> String {
    let directory = shell_quote(working_dir);
    let program = shell_quote(executable);
    let profile_file =
        shell_quote(&profile.map_or_else(String::new, |name| format!("{name}.config.toml")));
    let variables = shell_quote(variables);
    let wsl = if wsl { "yes" } else { "no" };
    let bin_path = guest_bin_path(executable);
    let auth_identity = shell_quote(AUTH_IDENTITY);
    let pi_catalog_identity = shell_quote(PI_CATALOG_IDENTITY);
    let pi_auth_identity = shell_quote(PI_AUTH_IDENTITY);
    let kind = cli.executable();
    let opencode_version = match opencode_version {
        Some(opencode_config::Version::V1) => "1",
        Some(opencode_config::Version::V2) => "2",
        None => "",
    };
    let opencode_accounts = opencode_session::guest_account_query();
    format!(
        "{DIGEST}\n{bin_path}\ndirectory={directory}\nprogram={program}\nroom_key={room_key}\nkind={kind}\n\
         profile_file={profile_file}\nvariable_names={variables}\nwsl={wsl}\nauth_identity={auth_identity}\n\
         pi_catalog_identity={pi_catalog_identity}\npi_auth_identity={pi_auth_identity}\n\
         opencode_version={opencode_version}\n{FILE_INFO}\n\
         opencode_accounts() {{ {opencode_accounts}; }}\n{OTHER_IDENTITY}\n{PROBE}"
    )
}

async fn query(
    environment: &ConfigEnvironment<'_>,
    script: &str,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Vec<u8>> {
    if let Some(connection) = environment.remote {
        return remote::query_cancellable(connection, script, 16 * 1024, cancel).await;
    }
    let guest = environment.guest.context("找不到 CLI 执行环境")?;
    let (exit, bytes, _) =
        wsl::capture(&guest.distro, script, &[], cancel, PROBE_TIMEOUT, 16 * 1024).await?;
    ensure!(exit == TaskExit::Exited(0), "无法核对 WSL CLI 续聊环境");
    Ok(bytes)
}

fn parse_probe(bytes: &[u8]) -> Result<(String, String, Option<String>)> {
    let fields: Vec<_> = std::str::from_utf8(bytes)?.split('\0').collect();
    let (cwd, hash, directory) = match fields.as_slice() {
        [cwd, hash, ""] | [cwd, hash, "", ""] => (cwd, hash, None),
        [cwd, hash, directory, ""] if directory.starts_with('/') => {
            (cwd, hash, Some((*directory).to_owned()))
        }
        _ => bail!("CLI 续聊环境未返回有效标识"),
    };
    ensure!(
        cwd.starts_with('/') && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "CLI 续聊环境标识无效"
    );
    Ok(((*cwd).to_owned(), (*hash).to_owned(), directory))
}

#[derive(Debug)]
pub(super) struct StaleGuestBinding;

impl std::fmt::Display for StaleGuestBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CLI 执行环境或原生会话在启动前发生变化")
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
        let source = probe_script(
            &directory,
            &exe,
            "room",
            BotCli::Codex,
            None,
            "OPENAI_API_KEY",
            false,
            None,
        );
        let run = |script: &str, api_key: &str| -> Result<std::process::Output> {
            let file = root.path().join("fixture-probe.sh");
            std::fs::write(&file, script)?;
            Ok(std::process::Command::new(&shell)
                .arg(file)
                .env("HOME", &home)
                .env_remove("CODEX_HOME")
                .env("OPENAI_API_KEY", api_key)
                .output()?)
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
        assert!(!String::from_utf8_lossy(&output.stdout).contains("secret A"));
        let binding = GuestBinding::from_probe(&output.stdout, source, BotCli::Codex, None)?;
        assert_eq!(binding.cwd, directory);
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
    async fn wsl_claude_control_and_pi_private_session_verify_on_target() -> Result<()> {
        use serde_json::json;

        let distro = wsl::installed()
            .await?
            .into_iter()
            .next()
            .context("没有 WSL 发行版")?;
        let scratch = wsl::Scratch::create(&distro).await?;
        let project = format!("{}/project with spaces", scratch.linux);
        let project_path = shell_quote(&project);
        let launcher = format!("{}/fixture-cli", scratch.linux);
        let home = format!(
            "export HOME={}; unset CLAUDE_CONFIG_DIR PI_CODING_AGENT_DIR\n",
            shell_quote(&scratch.linux)
        );
        let session = uuid::Uuid::new_v4().to_string();
        let fixture = r#"#!/bin/sh
set -e
case "$1" in
    --version) printf 'fixture version\n'; exit 0;;
    --help) printf ' --resume --session-id --input-format --session --session-dir --extension\n'; exit 0;;
    auth)
        test ! -f "$HOME/auth-unavailable" || exit 1
        printf '{"loggedIn":true,"email":"offline-fixture@example.invalid"}\n'; exit 0;;
esac
IFS= read -r request
case "$request" in *'"type":"user"'*) ;; *) exit 10;; esac
printf '{"type":"result","result":"ack","session_id":"%s"}\n' "$1"
IFS= read -r control
case "$control" in *'"subtype":"get_context_usage"'*) ;; *) exit 11;; esac
IFS= read -r extra && exit 12
case "${2:-}" in
    fail) exit 13;;
    stall) exec sleep 30;;
    overflow) head -c 1048576 /dev/zero; exit 0;;
esac
printf '{"type":"control_response","response":{"request_id":"capterm-context","subtype":"success","response":{"totalTokens":1234,"rawMaxTokens":10000,"categories":[{"kind":"free","tokens":7240}]}}}\n'
"#;
        wsl::query(
            &distro,
            &format!(
                "{home}mkdir -p {project_path} \"$HOME/.pi/agent\"\n\
                 printf '%s' {} > \"$HOME/fixture-cli\"\nchmod +x \"$HOME/fixture-cli\"",
                shell_quote(fixture)
            ),
            4096,
        )
        .await?;
        let bind = |cli| {
            let project = &project;
            let launcher = &launcher;
            let home = &home;
            let distro = &distro;
            async move {
                let source = format!(
                    "{home}{}",
                    probe_script(project, launcher, "room", cli, None, "", true, None)
                );
                let create = format!(
                    "create=yes\ncheck_resume=yes\nnew_id={}\n{source}",
                    uuid::Uuid::new_v4()
                );
                let bytes = wsl::query(distro, &create, 4096).await?;
                GuestBinding::from_probe(&bytes, source, cli, None)
            }
        };

        let unavailable = scratch.host.join("auth-unavailable");
        fs::write(&unavailable, "").await?;
        assert!(bind(BotCli::Claude).await.is_err());
        fs::remove_file(unavailable).await?;
        let claude = bind(BotCli::Claude).await?;
        let (_keep, mut cancel) = oneshot::channel();
        for mode in ["usage", "fail", "stall", "overflow"] {
            let mut command = Command::new(&launcher);
            command.args([session.as_str(), mode]);
            let initial = native_local::claude_prompt("one request")?;
            let (completed, after_output) = oneshot::channel();
            let (ready, context_ready) = oneshot::channel();
            let mut probe =
                native_local::ClaudeContextProbe::new(Some(&session), Some(completed), Some(ready));
            let output = environment::run_wsl_plan_stream(
                &scratch,
                &command,
                TaskInput {
                    initial: &initial,
                    after_output: Some(after_output),
                    context_ready: Some(context_ready),
                },
                "",
                &mut cancel,
                Duration::from_secs(20),
                &mut |bytes| probe.observe(bytes),
                true,
                Some(&claude),
            )
            .await?;
            assert_eq!(
                native_local::claude_completed_session(&output.stdout).as_deref(),
                Some(session.as_str())
            );
            let sample = native_local::claude_usage(&output.stdout, &session);
            if mode == "usage" {
                let usage = sample.context("usage")?;
                assert_eq!(usage.remaining, Some(7240));
                assert!(!usage.estimated);
                assert_ne!(
                    usage.remaining,
                    usage
                        .window
                        .zip(usage.used)
                        .map(|(window, used)| window - used)
                );
            } else {
                assert!(sample.is_none());
            }
        }

        let mut pi = bind(BotCli::Pi).await?;
        let pi_session = format!(
            "{}/pi native session.jsonl",
            pi.session_dir.as_deref().unwrap()
        );
        let quoted = shell_quote(&pi_session);
        let environment = ConfigEnvironment {
            guest: Some(&scratch),
            remote: None,
            remote_workspace: None,
            workspace: &scratch.host,
        };
        let write_header = |id: &str, cwd: &str| {
            let header = json!({"type":"session", "id":id, "cwd":cwd});
            format!(
                "umask 077; printf '%s\\n' {} > {quoted}",
                shell_quote(&header.to_string())
            )
        };
        wsl::query(&distro, &write_header(&session, &project), 4096).await?;
        let path = Path::new(&pi_session);
        pi.resume_guard = Some(
            pi.pi_file(&environment, path, &session, &mut cancel)
                .await?,
        );
        assert_eq!(
            wsl::query(&distro, &format!("{}printf 'launch'", pi.guard()), 4096).await?,
            b"launch"
        );
        wsl::query(&distro, &write_header(&session, "/different"), 4096).await?;
        assert!(
            pi.pi_file(&environment, path, &session, &mut cancel)
                .await
                .is_err()
        );
        assert!(wsl::query(&distro, &pi.guard(), 4096).await.is_err());
        wsl::query(&distro, &write_header(&session, &project), 4096).await?;
        wsl::query(&distro, &format!("chmod 644 {quoted}"), 4096).await?;
        assert!(
            pi.pi_file(&environment, path, &session, &mut cancel)
                .await
                .is_err()
        );
        wsl::query(&distro, &format!("chmod 600 {quoted}"), 4096).await?;
        wsl::query(
            &distro,
            &format!("{home}printf '%s' '{{}}' > \"$HOME/.pi/agent/auth.json\""),
            4096,
        )
        .await?;
        assert!(wsl::query(&distro, &pi.guard(), 4096).await.is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires an installed WSL distribution, does not call a model"]
    async fn wsl_opencode_resume_flags_can_be_written_to_stderr() -> Result<()> {
        let distro = wsl::installed()
            .await?
            .into_iter()
            .next()
            .context("没有 WSL 发行版")?;
        let scratch = wsl::Scratch::create(&distro).await?;
        let launcher = format!("{}/opencode", scratch.linux);
        let home = format!(
            "export HOME={}\nunset XDG_CONFIG_HOME XDG_DATA_HOME OPENCODE_CONFIG OPENCODE_CONFIG_DIR OPENCODE_CONFIG_CONTENT\n",
            shell_quote(&scratch.linux)
        );
        let fixture = r#"#!/bin/sh
case "$1:$2" in
    --version:) printf '1.19.6\n';;
    run:--help)
        printf '  --format --file --session --agent\n' >&2
        test ! -e "$HOME/help-failure";;
    *) exit 2;;
esac
"#;
        wsl::query(
            &distro,
            &format!(
                "{home}printf '%s' {} > \"$HOME/opencode\"\nchmod 700 \"$HOME/opencode\"",
                shell_quote(fixture)
            ),
            1024,
        )
        .await?;
        let version = Some(opencode_config::Version::V1);
        let source = format!(
            "{home}{}",
            probe_script(
                "",
                &launcher,
                "room",
                BotCli::OpenCode,
                None,
                "",
                true,
                version
            )
        );
        let create = format!(
            "create=yes\ncheck_resume=yes\nnew_id={}\n{source}",
            uuid::Uuid::new_v4()
        );
        let bytes = wsl::query(&distro, &create, 4096).await?;
        let binding = GuestBinding::from_probe(&bytes, source, BotCli::OpenCode, version)?;
        assert_eq!(
            binding.session_dir,
            Some(format!(
                "{}/.capterm-coordinator/room/opencode.db",
                scratch.linux
            ))
        );
        fs::write(scratch.host.join("help-failure"), "").await?;
        assert!(wsl::query(&distro, &create, 4096).await.is_err());
        Ok(())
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
            probe_script("", &launcher, "room", BotCli::Codex, None, "", true, None)
        );
        let create = format!(
            "create=yes\ncheck_resume=yes\nnew_id={}\n{probe}",
            uuid::Uuid::new_v4()
        );
        let bytes = wsl::query(&distro, &create, 4096).await?;
        let binding = GuestBinding::from_probe(&bytes, probe, BotCli::Codex, None)?;
        assert_eq!(
            binding.cwd,
            format!("{}/.capterm-coordinator/room", scratch.linux)
        );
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
