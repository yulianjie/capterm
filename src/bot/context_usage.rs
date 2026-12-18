use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::ssh::{Connection, TaskExit, TaskOutput};

use super::{BotCli, ModelContextUsage, SSH_QUERY_TIMEOUT, shell_quote, wsl};

// The latest usage is normally close to the end of the rollout. Bound the read
// for sessions whose last tool result or assistant message is very large.
const ROLLOUT_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const PROBE_OUTPUT_BYTES: usize = 16 * 1024;
const WSL_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ContextReadError {
    Timeout,
    Failed,
}

pub(crate) type ContextRead = Result<Option<ModelContextUsage>, ContextReadError>;

pub(crate) async fn codex_usage(
    session: &str,
    distribution: Option<&str>,
    connection: Option<&Connection>,
    ssh_home: Option<&str>,
) -> ContextRead {
    let session = BotCli::Codex
        .session_id(session)
        .ok_or(ContextReadError::Failed)?;
    if distribution.is_none() && connection.is_none() {
        return tokio::task::spawn_blocking(move || local_codex_usage(&session))
            .await
            .map_err(|_| ContextReadError::Failed);
    }

    let timeout = if connection.is_some() {
        SSH_QUERY_TIMEOUT
    } else {
        WSL_PROBE_TIMEOUT
    };
    let ssh_home = connection.and(ssh_home);
    let script = rollout_probe(&session, ssh_home);
    let (cancel, cancelled) = oneshot::channel();
    let mut output = Vec::new();
    let exit = {
        let collect = |part| {
            if let TaskOutput::Stdout(bytes) = part {
                let available = PROBE_OUTPUT_BYTES.saturating_sub(output.len());
                output.extend_from_slice(&bytes[..bytes.len().min(available)]);
            }
            std::future::ready(())
        };
        let probe = async {
            if let Some(connection) = connection
                && ssh_home.is_some()
            {
                // The coordinator already resolved CODEX_HOME in its login environment.
                // Only POSIX utilities are needed to read that exact rollout.
                let command = format!("exec /bin/sh -c {}", shell_quote(&script));
                connection.run_task(&command, &[], cancelled, collect).await
            } else if let Some(connection) = connection {
                // Standalone task replies may rely on a login-only CODEX_HOME.
                connection
                    .run_agent_task(&script, &[], cancelled, collect)
                    .await
            } else {
                wsl::run(distribution.unwrap(), &script, &[], cancelled, collect).await
            }
        };
        run_probe(probe, cancel, timeout).await?
    };
    if exit != TaskExit::Exited(0) || output.len() >= PROBE_OUTPUT_BYTES {
        return Err(ContextReadError::Failed);
    }
    Ok(rollout_usage(&output))
}

async fn run_probe(
    probe: impl Future<Output = anyhow::Result<TaskExit>>,
    cancel: oneshot::Sender<()>,
    timeout: Duration,
) -> Result<TaskExit, ContextReadError> {
    tokio::pin!(probe);
    match tokio::time::timeout(timeout, &mut probe).await {
        Ok(result) => result.map_err(|_| ContextReadError::Failed),
        Err(_) => {
            let _ = cancel.send(());
            let _ = tokio::time::timeout(CANCEL_TIMEOUT, &mut probe).await;
            Err(ContextReadError::Timeout)
        }
    }
}

fn rollout_probe(session: &str, ssh_home: Option<&str>) -> String {
    let root = ssh_home.map_or_else(
        || r#"${CODEX_HOME:-"$HOME/.codex"}"#.to_owned(),
        shell_quote,
    );
    format!(
        r#"
root={root}
log=$(find "$root/sessions" "$root/archived_sessions" -maxdepth 4 -type f -name {pattern} -print 2>/dev/null | head -n 1)
[ -n "$log" ] || exit 0
tail -c {ROLLOUT_TAIL_BYTES} -- "$log" | awk '
    /"type":"compacted","payload":/ || /"type":"event_msg","payload":\{{"type":"context_compacted"/ {{
        print "{{\"type\":\"compacted\"}}"
        next
    }}
    /"type":"event_msg","payload":\{{"type":"token_count"/ {{ print }}
' | tail -n 8
"#,
        pattern = shell_quote(&format!("rollout-*-{session}.jsonl")),
    )
}

fn local_codex_usage(session: &str) -> Option<ModelContextUsage> {
    let home = std::env::var_os("CODEX_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|path| path.join(".codex")))?;
    read_local_rollout(&home, session)
}

fn read_local_rollout(home: &Path, session: &str) -> Option<ModelContextUsage> {
    let home = glob::Pattern::escape(home.to_str()?);
    let path = ["sessions/*/*/*", "archived_sessions"]
        .iter()
        .filter_map(|directory| {
            glob::glob(&format!("{home}/{directory}/rollout-*-{session}.jsonl")).ok()
        })
        .flatten()
        .find_map(Result::ok)?;
    let mut file = std::fs::File::open(path).ok()?;
    let start = file
        .metadata()
        .ok()?
        .len()
        .saturating_sub(ROLLOUT_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.take(ROLLOUT_TAIL_BYTES).read_to_end(&mut tail).ok()?;
    rollout_usage(&tail)
}

fn rollout_usage(tail: &[u8]) -> Option<ModelContextUsage> {
    const EVENT_TYPES: [&[u8]; 3] = [
        b"\"token_count\"",
        b"\"compacted\"",
        b"\"context_compacted\"",
    ];
    for line in tail.rsplit(|byte| *byte == b'\n') {
        if !EVENT_TYPES
            .iter()
            .any(|event| line.windows(event.len()).any(|part| part == *event))
        {
            continue;
        }
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if event["type"] == "compacted" {
            return None;
        }
        if event["type"] != "event_msg" {
            continue;
        }
        let payload = &event["payload"];
        match payload["type"].as_str() {
            Some("context_compacted") => return None,
            Some("token_count") if !payload["info"].is_null() => {
                let info = &payload["info"];
                let used = info["last_token_usage"]["total_tokens"].as_u64()?;
                let window = info["model_context_window"].as_u64().filter(|&n| n > 0);
                return (used > 0).then_some(ModelContextUsage::reported(used, window));
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_cancels_the_probe_and_stays_distinct_from_missing_usage() {
        let (cancel, cancelled) = oneshot::channel();
        let mut stopped = false;
        let probe = async {
            cancelled.await.unwrap();
            stopped = true;
            Ok(TaskExit::Cancelled)
        };
        assert_eq!(
            run_probe(probe, cancel, Duration::ZERO).await,
            Err(ContextReadError::Timeout)
        );
        assert!(stopped);
        let (cancel, _cancelled) = oneshot::channel();
        assert_eq!(
            run_probe(
                async { anyhow::bail!("disconnected") },
                cancel,
                SSH_QUERY_TIMEOUT
            )
            .await,
            Err(ContextReadError::Failed)
        );
    }

    #[test]
    fn coordinator_preserves_timeout_and_loads_legacy_snapshots() -> anyhow::Result<()> {
        use crate::bot::CoordinatorUsage;

        let mut snapshot: CoordinatorUsage =
            serde_json::from_str(r#"{"cli":"codex","usage":null}"#)?;
        assert_eq!(snapshot.context_read(), Ok(None));
        assert!(
            serde_json::to_value(&snapshot)?
                .get("usage_error")
                .is_none()
        );
        snapshot.usage_error = Some(ContextReadError::Timeout);
        let saved = serde_json::to_string(&snapshot)?;
        let restored: CoordinatorUsage = serde_json::from_str(&saved)?;
        assert_eq!(restored.context_read(), Err(ContextReadError::Timeout));
        assert!(restored.usage.is_none());
        Ok(())
    }

    #[test]
    fn rollout_probe_uses_the_resolved_home_even_outside_the_login_shell() -> anyhow::Result<()> {
        #[cfg(unix)]
        let shell = PathBuf::from("/bin/sh");
        #[cfg(windows)]
        let shell = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default())
            .join("Git/bin/sh.exe");
        if !shell.is_file() {
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let home = "user's $custom codex";
        let path = root.path().join(home).join("sessions/2026/12/09");
        std::fs::create_dir_all(&path)?;
        let id = uuid::Uuid::new_v4().to_string();
        std::fs::write(
            path.join(format!("rollout-test-{id}.jsonl")),
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":14000},"model_context_window":200000}}}"#,
        )?;
        for (resolved, login) in [(Some(home), "wrong"), (None, home)] {
            let output = std::process::Command::new(&shell)
                .current_dir(root.path())
                .env("CODEX_HOME", login)
                .args(["-c", &rollout_probe(&id, resolved)])
                .output()?;
            assert!(output.status.success());
            assert_eq!(
                rollout_usage(&output.stdout),
                Some(ModelContextUsage::reported(14000, Some(200000)))
            );
        }
        Ok(())
    }

    #[test]
    fn codex_remaining_uses_latest_context_and_invalidates_it_after_compaction() {
        let usage = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":41000},"total_token_usage":{"total_tokens":312000},"model_context_window":200000}}}"#;
        let rate_limit = r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#;
        let compaction = r#"{"type":"compacted","payload":{"message":""}}"#;
        let with_limits = format!("{usage}\n{rate_limit}\n");
        assert_eq!(
            rollout_usage(with_limits.as_bytes()),
            Some(ModelContextUsage::reported(41000, Some(200000)))
        );
        assert_eq!(
            rollout_usage(format!("{with_limits}{compaction}\n{rate_limit}\n").as_bytes()),
            None
        );
        let next = usage.replace("41000", "4000");
        assert_eq!(
            rollout_usage(format!("{with_limits}{compaction}\n{next}\n").as_bytes())
                .and_then(|usage| usage.used),
            Some(4000)
        );
    }

    #[test]
    fn reads_only_the_requested_codex_rollout() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("test [Codex]");
        let directory = home.join("sessions/2026/12/09");
        std::fs::create_dir_all(&directory)?;
        let session = "9cc9a6c3-66a4-439c-9fd6-b95beec43917";
        let usage = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":14000},"model_context_window":200000}}}"#;
        std::fs::write(
            directory.join(format!("rollout-test-{session}.jsonl")),
            usage,
        )?;
        assert_eq!(
            read_local_rollout(&home, session),
            Some(ModelContextUsage::reported(14000, Some(200000)))
        );
        assert_eq!(read_local_rollout(&home, "other-session"), None);
        Ok(())
    }
}
