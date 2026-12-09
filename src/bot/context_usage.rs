use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::oneshot;

use crate::ssh::{Connection, TaskExit, TaskOutput};

use super::{BotCli, ModelContextUsage, shell_quote, wsl};

// The latest usage is normally close to the end of the rollout. Bound the read
// for sessions whose last tool result or assistant message is very large.
const ROLLOUT_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const PROBE_OUTPUT_BYTES: usize = 16 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn codex_usage(
    session: &str,
    distribution: Option<&str>,
    connection: Option<&Connection>,
) -> Option<ModelContextUsage> {
    let session = BotCli::Codex.session_id(session)?;
    if distribution.is_none() && connection.is_none() {
        return tokio::task::spawn_blocking(move || local_codex_usage(&session))
            .await
            .ok()
            .flatten();
    }

    let script = rollout_probe(&session);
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
            if let Some(connection) = connection {
                connection
                    .run_agent_task(&script, &[], cancelled, collect)
                    .await
            } else {
                wsl::run(distribution.unwrap(), &script, &[], cancelled, collect).await
            }
        };
        tokio::pin!(probe);
        match tokio::time::timeout(PROBE_TIMEOUT, &mut probe).await {
            Ok(result) => result.ok()?,
            Err(_) => {
                let _ = cancel.send(());
                let _ = tokio::time::timeout(PROBE_TIMEOUT, &mut probe).await;
                return None;
            }
        }
    };
    (exit == TaskExit::Exited(0) && output.len() < PROBE_OUTPUT_BYTES)
        .then(|| rollout_usage(&output))
        .flatten()
}

fn rollout_probe(session: &str) -> String {
    format!(
        r#"
root=${{CODEX_HOME:-"$HOME/.codex"}}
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
                let window = info["model_context_window"].as_u64()?;
                return (used > 0 && window > 0).then_some(ModelContextUsage { used, window });
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_remaining_uses_latest_context_and_invalidates_it_after_compaction() {
        let usage = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":41000},"total_token_usage":{"total_tokens":312000},"model_context_window":200000}}}"#;
        let rate_limit = r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#;
        let compaction = r#"{"type":"compacted","payload":{"message":""}}"#;
        let with_limits = format!("{usage}\n{rate_limit}\n");
        assert_eq!(
            rollout_usage(with_limits.as_bytes()),
            Some(ModelContextUsage {
                used: 41000,
                window: 200000,
            })
        );
        assert_eq!(
            rollout_usage(format!("{with_limits}{compaction}\n{rate_limit}\n").as_bytes()),
            None
        );
        let next = usage.replace("41000", "4000");
        assert_eq!(
            rollout_usage(format!("{with_limits}{compaction}\n{next}\n").as_bytes())
                .map(|usage| usage.used),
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
            Some(ModelContextUsage {
                used: 14000,
                window: 200000,
            })
        );
        assert_eq!(read_local_rollout(&home, "other-session"), None);
        Ok(())
    }
}
