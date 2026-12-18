use std::{
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::oneshot,
    time::timeout,
};

use super::{
    super::ModelContextUsage, BotCli, MAX_STDERR_BYTES, ProcessOutput,
    UnconfirmedCoordinatorRequest, check_process_output, read_limited, stdout_budget,
};

const CLAUDE_CONTEXT_ID: &str = "capterm-context";
pub(super) const CLAUDE_SHUTDOWN_GRACE: Duration = Duration::from_secs(6);
pub(super) const CLAUDE_CONTEXT_REQUEST: &[u8] = b"{\"type\":\"control_request\",\"request_id\":\"capterm-context\",\"request\":{\"subtype\":\"get_context_usage\",\"detail\":\"summary\"}}\n";

pub(super) fn claude_prompt(prompt: &str) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&json!({
        "type": "user",
        "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
        "parent_tool_use_id": null,
        "session_id": "",
    }))?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) fn json_lines(bytes: &[u8]) -> impl DoubleEndedIterator<Item = Value> + '_ {
    bytes
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
}

pub(super) fn claude_result(line: &[u8]) -> Option<(bool, Option<String>)> {
    if !line.windows(8).any(|part| part == b"\"result\"") {
        return None;
    }
    let event: Value = serde_json::from_slice(line).ok()?;
    (event["type"] == "result").then(|| {
        let success = event["is_error"] != true && event["result"].is_string();
        let session = event["session_id"]
            .as_str()
            .and_then(|id| BotCli::Claude.session_id(id));
        (success, session)
    })
}

pub(super) fn claude_completed_session(bytes: &[u8]) -> Option<String> {
    let (true, session) = bytes.split(|&byte| byte == b'\n').find_map(claude_result)? else {
        return None;
    };
    session
}

pub(super) struct ClaudeContextProbe<'a> {
    expected: Option<&'a str>,
    pending: Option<oneshot::Sender<Option<&'static [u8]>>>,
    ready: Option<oneshot::Sender<()>>,
    line: Vec<u8>,
}

impl<'a> ClaudeContextProbe<'a> {
    pub(super) fn new(
        expected: Option<&'a str>,
        pending: Option<oneshot::Sender<Option<&'static [u8]>>>,
        ready: Option<oneshot::Sender<()>>,
    ) -> Self {
        Self {
            expected,
            pending,
            ready,
            line: Vec::new(),
        }
    }

    pub(super) fn observe(&mut self, bytes: &[u8]) {
        // Called only for chunks within the transport's total stdout budget.
        for chunk in bytes.split_inclusive(|&byte| byte == b'\n') {
            if self.pending.is_none() {
                break;
            }
            self.line.extend_from_slice(chunk);
            if chunk.last() == Some(&b'\n') {
                if let Some((success, session)) = claude_result(&self.line) {
                    let request = session
                        .filter(|id| success && self.expected.is_none_or(|expected| id == expected))
                        .map(|_| CLAUDE_CONTEXT_REQUEST);
                    if let Some(pending) = self.pending.take() {
                        let _ = pending.send(request);
                    }
                    if request.is_some()
                        && let Some(ready) = self.ready.take()
                    {
                        let _ = ready.send(());
                    }
                }
                self.line.clear();
            }
        }
    }
}

pub(super) fn claude_usage(bytes: &[u8], session: &str) -> Option<ModelContextUsage> {
    let mut lines = bytes.split(|&byte| byte == b'\n');
    let (true, Some(id)) = lines.find_map(claude_result)? else {
        return None;
    };
    if id != session {
        return None;
    }
    let control = lines
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|event| {
            event["type"] == "control_response"
                && event["response"]["request_id"] == CLAUDE_CONTEXT_ID
                && event["response"]["subtype"] == "success"
        })?;
    let data = &control["response"]["response"];
    let window = data["rawMaxTokens"]
        .as_u64()
        .filter(|&value| value > 0)
        .or_else(|| data["maxTokens"].as_u64().filter(|&value| value > 0));
    let used = data["totalTokens"].as_u64();
    let remaining = data["categories"]
        .as_array()
        .and_then(|categories| categories.iter().find(|item| item["kind"] == "free"))
        .and_then(|item| item["tokens"].as_u64())
        .filter(|&free| window.is_some_and(|window| free <= window));
    (window.is_some() || used.is_some()).then_some(ModelContextUsage {
        used,
        window,
        remaining,
        estimated: false,
    })
}

pub(super) async fn run_claude(
    mut command: Command,
    input: &[u8],
    cancel: &mut oneshot::Receiver<()>,
    deadline: Duration,
) -> Result<ProcessOutput> {
    ensure!(
        matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "已取消本机 Agent 请求"
    );
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command.spawn().context("无法启动 Claude Code")?;
    let mut stdin = child.stdin.take().context("无法打开 Claude Code 输入")?;
    let stdout = child.stdout.take().context("无法打开 Claude Code 输出")?;
    let stderr = child
        .stderr
        .take()
        .context("无法打开 Claude Code 诊断输出")?;
    let (query, should_query) = oneshot::channel();
    let (finished, terminal_result) = oneshot::channel();
    let limit = stdout_budget(input.len());
    let read = async move {
        let mut stdout = stdout.take(limit as u64 + 1);
        let mut reader = BufReader::new(&mut stdout);
        let mut output = Vec::new();
        let mut terminal = None;
        let mut signals = Some((query, finished));
        loop {
            let start = output.len();
            if reader.read_until(b'\n', &mut output).await? == 0 {
                break;
            }
            if output.len() > limit && terminal.is_some() {
                output.truncate(start);
                break;
            }
            ensure!(output.len() <= limit, "Claude Code 输出过长");
            if terminal.is_none()
                && let Some(result) = claude_result(&output[start..])
                && let Some((query, finished)) = signals.take()
            {
                let (success, session) = result;
                terminal = Some(success);
                let _ = query.send(success && session.is_some());
                let _ = finished.send(());
            }
        }
        Ok((output, terminal == Some(true)))
    };
    let write = async move {
        if let Err(error) = stdin.write_all(input).await
            && error.kind() != ErrorKind::BrokenPipe
        {
            return Err(error).context("无法发送提示词至 Claude Code");
        }
        if should_query.await.unwrap_or(false) {
            let _ = stdin.write_all(CLAUDE_CONTEXT_REQUEST).await;
        }
        // EOF ends the SDK stream even when this CLI cannot answer the context request.
        Ok(())
    };
    let result = tokio::select! {
        biased;
        _ = cancel => Err(anyhow::anyhow!("已取消本机 Agent 请求")),
        result = timeout(deadline + CLAUDE_SHUTDOWN_GRACE, async {
            let wait = async {
                tokio::select! {
                    status = child.wait() => Ok::<_, std::io::Error>((Some(status?), false)),
                    signal = terminal_result => {
                        if signal.is_err() {
                            return Ok((Some(child.wait().await?), false));
                        }
                        if let Ok(status) = timeout(CLAUDE_SHUTDOWN_GRACE, child.wait()).await {
                            return Ok((Some(status?), false));
                        }
                        child.kill().await?;
                        Ok((None, true))
                    }
                }
            };
            // Stdout must be drained while sending the prompt, which the CLI can echo.
            tokio::try_join!(
                async { wait.await.context("等待 Claude Code 退出") },
                read,
                read_limited(stderr, MAX_STDERR_BYTES),
                write,
            )
        }) => result.context("Claude Code 请求超时").and_then(|result| result),
    };
    let ((status, telemetry_timeout), (stdout, completed), stderr, ()) = match result {
        Ok(result) => result,
        Err(error) => {
            let _ = timeout(Duration::from_secs(2), child.kill()).await;
            return Err(UnconfirmedCoordinatorRequest(format!("{error:#}")).into());
        }
    };
    let output = ProcessOutput { stdout, stderr };
    if completed {
        return Ok(output);
    }
    let status = status.ok_or_else(|| {
        UnconfirmedCoordinatorRequest(if telemetry_timeout {
            "Claude Code 未在结束控制流后退出".into()
        } else {
            "Claude Code 没有退出状态".into()
        })
    })?;
    check_process_output(status.to_string(), status.success(), output, true)
}

// The final shutdown event sees persisted messages and any subsequent compaction.
// Neither last-request usage nor accumulated provider totals describe this state.
pub(super) const PI_CONTEXT_EXTENSION: &str = r#"
export default function (pi) {
  pi.on('session_shutdown', (event, ctx) => {
    if (event.reason && event.reason !== 'quit') return;
    const usage = ctx.getContextUsage?.();
    const sessionID = ctx.sessionManager.getSessionId?.();
    const sessionFile = ctx.sessionManager.getSessionFile?.();
    process.stderr.write(JSON.stringify({
      type: 'capterm.pi_context',
      sessionID,
      sessionFile,
      used: usage?.tokens,
      window: usage?.contextWindow ?? ctx.model?.contextWindow,
    }) + '\n');
  });
}
"#;

pub(super) fn pi_sample(bytes: &[u8], session: &str) -> Option<Value> {
    json_lines(bytes)
        .rev()
        .find(|event| event["type"] == "capterm.pi_context" && event["sessionID"] == session)
}

pub(super) fn pi_usage(sample: &Value) -> Option<ModelContextUsage> {
    let window = sample["window"].as_u64().filter(|&window| window > 0);
    let used = sample["used"].as_u64();
    (window.is_some() || used.is_some()).then_some(ModelContextUsage {
        used,
        window,
        remaining: window
            .zip(used)
            .map(|(window, used)| window.saturating_sub(used)),
        estimated: true,
    })
}

pub(super) async fn pi_directory(workspace: &Path, create: bool) -> Result<PathBuf> {
    let workspace = fs::canonicalize(workspace).await?;
    let directory = workspace.join("pi-sessions");
    if create {
        match fs::create_dir(&directory).await {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
    }
    ensure!(
        fs::symlink_metadata(&directory).await?.is_dir()
            && fs::canonicalize(&directory).await? == directory,
        "Pi 主会话目录已被重定向"
    );
    Ok(directory)
}

pub(super) async fn pi_session_file(
    directory: &Path,
    candidate: &Path,
    id: &str,
    cwd: &Path,
) -> Result<PathBuf> {
    let file_name = candidate.file_name().context("Pi 未返回会话文件名")?;
    ensure!(candidate.extension().is_some_and(|ext| ext == "jsonl"));
    let path = directory.join(file_name);
    ensure!(
        fs::symlink_metadata(candidate).await?.is_file()
            && fs::canonicalize(candidate).await? == path,
        "Pi 会话文件不在当前主会话目录"
    );
    let file = fs::File::open(&path).await?;
    let mut header = Vec::new();
    BufReader::new(file.take(16 * 1024))
        .read_until(b'\n', &mut header)
        .await?;
    let header: Value = serde_json::from_slice(&header)?;
    ensure!(
        header["type"] == "session" && header["id"] == id,
        "Pi 会话标识不匹配"
    );
    let recorded_cwd = header["cwd"].as_str().context("Pi 未返回会话工作目录")?;
    ensure!(
        Path::new(recorded_cwd).is_absolute() && fs::canonicalize(recorded_cwd).await? == cwd,
        "Pi 会话工作目录不匹配"
    );
    Ok(path)
}

pub(super) fn account_identity(cli: BotCli, cwd: &Path) -> Result<String> {
    let home = dirs::home_dir().context("无法确定 CLI 用户目录")?;
    let config = |name: &str, default: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(default))
    };
    let mut hash = Sha256::new();
    let (prefixes, files): (&[_], Vec<PathBuf>) = match cli {
        BotCli::Claude => {
            let root = cwd.join(config("CLAUDE_CONFIG_DIR", ".claude"));
            let state = if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|v| !v.is_empty()) {
                root.join(".claude.json")
            } else {
                home.join(".claude.json")
            };
            let account = read_optional(&state)?
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
            let account = account.as_ref().and_then(|state| {
                let account = &state["oauthAccount"];
                Some((
                    account["accountUuid"]
                        .as_str()
                        .filter(|value| !value.is_empty())?,
                    account["organizationUuid"].as_str(),
                ))
            });
            hash.update(serde_json::to_vec(&(state, account))?);
            let mut files = vec![root.join("settings.json")];
            if account.is_none() {
                files.push(root.join(".credentials.json"));
            }
            (
                &["ANTHROPIC_", "CLAUDE_", "AWS_", "GOOGLE_", "VERTEX_"],
                files,
            )
        }
        BotCli::Pi => {
            let root = cwd.join(config("PI_CODING_AGENT_DIR", ".pi/agent"));
            let catalog = root.join("models-store.json");
            if let Some(bytes) = read_optional(&catalog)? {
                if let Ok(mut providers) =
                    serde_json::from_slice::<serde_json::Map<String, Value>>(&bytes)
                {
                    for provider in providers.values_mut().filter_map(Value::as_object_mut) {
                        provider.remove("checkedAt");
                        provider.remove("lastModified");
                        provider.remove("etag");
                    }
                    hash.update(serde_json::to_vec(&providers)?);
                } else {
                    hash.update(Sha256::digest(bytes));
                }
            }
            (
                &[
                    "PI_",
                    "OPENAI_",
                    "ANTHROPIC_",
                    "DEEPSEEK_",
                    "AWS_",
                    "GOOGLE_",
                ],
                vec![
                    root.join("auth.json"),
                    root.join("models.json"),
                    root.join("settings.json"),
                    cwd.join(".pi/settings.json"),
                ],
            )
        }
        BotCli::OpenCode => {
            let data = cwd
                .join(config("XDG_DATA_HOME", ".local/share"))
                .join("opencode");
            let config_dir = cwd
                .join(config("XDG_CONFIG_HOME", ".config"))
                .join("opencode");
            (
                &[
                    "OPENCODE_",
                    "OPENAI_",
                    "ANTHROPIC_",
                    "DEEPSEEK_",
                    "AWS_",
                    "GOOGLE_",
                    "VERTEX_",
                    "AZURE_",
                    "GITHUB_",
                    "OPENROUTER_",
                    "CANNBOT_",
                ],
                vec![
                    data.join("auth.json"),
                    config_dir.join("auth.json"),
                    config_dir.join("plugins/cannbot-vk.js"),
                    home.join(".opencode/auth.json"),
                ],
            )
        }
        BotCli::Dsh => (&["DEEPSEEK_"], Vec::new()),
        _ => unreachable!(),
    };
    for path in files {
        let path = cwd.join(path);
        let data = read_optional(&path)?.map(|bytes| Sha256::digest(bytes).to_vec());
        hash.update(serde_json::to_vec(&(path, data))?);
    }
    let mut vars: Vec<_> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy().to_ascii_uppercase();
            prefixes.iter().any(|prefix| name.starts_with(prefix)) || name.ends_with("_API_KEY")
        })
        .collect();
    vars.sort_unstable();
    hash.update(serde_json::to_vec(&(home, vars))?);
    Ok(hex::encode(hash.finalize()))
}

pub(super) async fn dsh_sessions_directory(private: &Path, create: bool) -> Result<PathBuf> {
    let root = private.join("dsh-sessions");
    if create {
        match fs::create_dir(&root).await {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error).context("创建 DeepSeek Harness 会话目录"),
        }
    }
    ensure!(
        fs::symlink_metadata(&root).await?.is_dir(),
        "DeepSeek Harness 会话目录已被重定向"
    );
    let resolved = fs::canonicalize(&root).await?;
    ensure!(resolved == root, "DeepSeek Harness 会话目录已被重定向");
    Ok(root)
}

// DeepSeek Harness builds its project path from UTF-16 code units. The headless
// runner checks the exact session ID and working directory in the opened log.
pub(super) fn dsh_project_directory(cwd: &str) -> String {
    use std::fmt::Write;
    let mut readable = String::new();
    let mut separator_run = false;
    for unit in cwd.encode_utf16() {
        match unit {
            0x2f | 0x5c | 0x3a => {
                if !separator_run {
                    readable.push('-');
                }
                separator_run = true;
            }
            unit => {
                separator_run = false;
                if let Some(ascii) = u8::try_from(unit)
                    .ok()
                    .filter(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(byte))
                {
                    readable.push(char::from(ascii));
                } else {
                    write!(&mut readable, "~{unit:04X}").expect("writing to String");
                }
            }
        }
    }
    let slug = readable.trim_start_matches('-');
    let slug = if slug.is_empty() { "root" } else { slug };
    format!("--{}--", &slug[..slug.len().min(251)])
}

pub(super) async fn dsh_session_exists(root: &Path, cwd: &Path, id: &str) -> Result<bool> {
    let cwd = cwd
        .to_str()
        .context("DeepSeek Harness 工作目录不是 UTF-8")?;
    #[cfg(windows)]
    let cwd = crate::config::display_path(cwd);
    let project = root.join(dsh_project_directory(cwd.as_ref()));
    let directory = project.join(id);
    for path in [&project, &directory] {
        match fs::symlink_metadata(path).await {
            Ok(metadata) if metadata.is_dir() => (),
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
    }
    let mut artifacts = fs::read_dir(directory).await?;
    while let Some(artifact) = artifacts.next_entry().await? {
        let file = artifact.file_name();
        let Some(file) = file.to_str() else {
            continue;
        };
        let file = file.strip_suffix(".zstd").unwrap_or(file);
        let valid_name = file == "session.jsonl"
            || file
                .strip_prefix("session.v")
                .and_then(|file| file.strip_suffix(".jsonl"))
                .and_then(|generation| generation.parse::<u32>().ok())
                .is_some_and(|generation| generation > 0);
        if valid_name
            && artifact.file_type().await?.is_file()
            && artifact.metadata().await?.len() > 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
#[tokio::test]
async fn dsh_log_must_belong_to_the_selected_working_directory() -> Result<()> {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let a = root.join("first");
    let b = root.join("second");
    let id = "session-00000000-0000-4000-8000-000000000001";
    let log = root
        .join(dsh_project_directory(&crate::config::display_path(
            a.to_str().unwrap(),
        )))
        .join(id);
    fs::create_dir_all(&log).await?;
    fs::write(log.join("session.v4.jsonl.zstd"), b"log").await?;
    assert!(dsh_session_exists(root, &a, id).await?);
    assert!(!dsh_session_exists(root, &b, id).await?);
    Ok(())
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("读取 CLI 配置标识"),
    };
    ensure!(file.metadata()?.is_file(), "CLI 配置不是文件");
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "CLI 配置超过读取上限");
    Ok(Some(bytes))
}

pub(super) fn claude_session_exists(cwd: &Path, session: &str) -> bool {
    let root = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")));
    let Some(root) = root.map(|root| cwd.join(root)) else {
        return false;
    };
    let Some(root) = root.to_str() else {
        return false;
    };
    let root = glob::Pattern::escape(root);
    glob::glob(&format!("{root}/projects/*/{session}.jsonl"))
        .ok()
        .is_some_and(|mut paths| {
            paths.any(|path| {
                path.is_ok_and(|path| {
                    std::fs::symlink_metadata(path)
                        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
                })
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "019220a0-1111-7222-8333-123456789abc";

    #[test]
    fn claude_reads_only_the_same_completed_call_and_keeps_native_free_tokens() {
        let result = json!({"type":"result","is_error":false,"result":"done","session_id":SESSION});
        let sample = json!({
            "type":"control_response", "response": {
                "subtype":"success", "request_id":"capterm-context",
                "response":{
                    "totalTokens":52000,
                    "rawMaxTokens":200000,
                    "maxTokens":180000,
                    "categories":[{"kind":"buffer","tokens":17000},{"kind":"free","tokens":131000}]
                }
            }
        });
        let output = format!("{result}\n{sample}\n");
        assert_eq!(
            claude_usage(output.as_bytes(), SESSION),
            Some(ModelContextUsage {
                used: Some(52000),
                window: Some(200000),
                remaining: Some(131000),
                estimated: false,
            })
        );
        let earlier = format!("{sample}\n{result}\n");
        assert!(claude_usage(earlier.as_bytes(), SESSION).is_none());
        assert!(claude_usage(output.as_bytes(), "different session").is_none());
        let mut missing = sample;
        missing["response"]["response"]["categories"] = json!([]);
        let output = format!("{result}\n{missing}\n");
        assert_eq!(
            claude_usage(output.as_bytes(), SESSION).unwrap().remaining,
            None
        );
    }

    #[test]
    fn pi_compaction_unknown_does_not_reuse_an_earlier_estimate() {
        let earlier = json!({
            "type":"capterm.pi_context", "sessionID":SESSION, "used":21000, "window":128000,
        });
        let latest = json!({
            "type":"capterm.pi_context", "sessionID":SESSION, "used":null, "window":128000,
        });
        let output = format!("{earlier}\n{latest}\n");
        let sample = pi_sample(output.as_bytes(), SESSION).unwrap();
        assert_eq!(
            pi_usage(&sample),
            Some(ModelContextUsage {
                used: None,
                window: Some(128000),
                remaining: None,
                estimated: true,
            })
        );
        let estimate = pi_usage(&earlier).unwrap();
        assert_eq!(estimate.remaining, Some(107000));
        assert!(estimate.estimated);
    }

    #[tokio::test]
    async fn pi_resume_requires_the_original_private_session_file_and_id() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let directory = pi_directory(workspace.path(), true).await?;
        let path = directory.join("native session.jsonl");
        let cwd = fs::canonicalize(workspace.path()).await?;
        let header = format!("{}\n", json!({"type":"session","id":SESSION,"cwd":cwd}));
        fs::write(&path, &header).await?;
        assert_eq!(
            pi_session_file(&directory, &path, SESSION, &cwd).await?,
            path
        );
        let other = workspace.path().join("native session.jsonl");
        fs::write(&other, header).await?;
        assert!(
            pi_session_file(&directory, &other, SESSION, &cwd)
                .await
                .is_err()
        );
        assert!(
            pi_session_file(&directory, &path, "wrong id", &cwd)
                .await
                .is_err()
        );
        assert!(
            pi_session_file(&directory, &path, SESSION, &directory)
                .await
                .is_err()
        );
        Ok(())
    }
}
