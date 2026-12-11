use std::{io::ErrorKind, path::Path, time::Duration};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::{native_local::json_lines, opencode_config::Version, shell_quote};

pub(super) const ACCOUNT_TABLE_QUERY: &str =
    "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'credential' AND type = 'table')";
pub(super) const ACTIVE_ACCOUNTS_QUERY: &str =
    "SELECT integration_id, id FROM credential WHERE active ORDER BY integration_id, id";

// SQLite must run on the machine that owns the database and its WAL. Only the
// account digest, session creation time and latest step metadata can leave it.
const GUEST_SQLITE: &str = r#"
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import sys

kind, path, first_query, second_query, *args = sys.argv[1:]
db = sqlite3.connect(Path(path).as_uri() + "?mode=ro", uri=True, timeout=0.25)
with db:
    db.execute("BEGIN")
    if kind == "accounts":
        rows = db.execute(second_query).fetchall() if db.execute(first_query).fetchone()[0] else []
        print(hashlib.sha256(json.dumps(rows).encode()).hexdigest())
    else:
        cwd, session = args
        directory, created = db.execute(first_query, (session,)).fetchone()
        if created <= 0 or not os.path.isabs(directory) or os.path.realpath(directory) != cwd:
            sys.exit(1)
        try:
            step = db.execute(second_query, (session,)).fetchone() if second_query else None
        except sqlite3.Error:
            step = None
        if step is not None:
            step = [*step]
            step[2] = bool(step[2]) if step[2] is not None else None
        print(json.dumps([created, step]))
"#;

pub(super) fn guest_account_query() -> String {
    format!(
        "python3 -I -c {} accounts \"$session_dir\" {} {}",
        shell_quote(GUEST_SQLITE),
        shell_quote(ACCOUNT_TABLE_QUERY),
        shell_quote(ACTIVE_ACCOUNTS_QUERY),
    )
}

pub(super) fn guest_session_query(
    path: &str,
    cwd: &str,
    version: Version,
    id: &str,
    step: bool,
) -> String {
    let step = if step { step_query(version) } else { "" };
    format!(
        "python3 -I -c {} session {} {} {} {} {}",
        shell_quote(GUEST_SQLITE),
        shell_quote(path),
        shell_quote(session_query(version)),
        shell_quote(step),
        shell_quote(cwd),
        shell_quote(id),
    )
}

pub(super) fn session_query(version: Version) -> &'static str {
    match version {
        Version::V1 => {
            "SELECT directory, time_created FROM session WHERE id = ?1 AND parent_id IS NULL"
        }
        Version::V2 => {
            "SELECT directory, time_created FROM session_v2 WHERE id = ?1 AND parent_id IS NULL"
        }
    }
}

pub(super) fn step_query(version: Version) -> &'static str {
    match version {
        Version::V1 => {
            "SELECT id, json_extract(data, '$.role'), json_extract(data, '$.summary'),
                            json_extract(data, '$.providerID'), json_extract(data, '$.modelID')
                         FROM message WHERE session_id = ?1 ORDER BY id DESC LIMIT 1"
        }
        Version::V2 => {
            "SELECT id, type, NULL, json_extract(data, '$.model.providerID'),
                            json_extract(data, '$.model.id')
                         FROM session_message WHERE session_id = ?1 AND type != 'idle'
                         ORDER BY seq DESC LIMIT 1"
        }
    }
}

fn open(path: &Path) -> Result<Connection> {
    let database = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    database.busy_timeout(Duration::from_millis(250))?;
    Ok(database)
}

// Account IDs are stable across token refreshes. Never read credential values.
pub(super) fn active_accounts(path: &Path) -> Result<Vec<(String, String)>> {
    match path.metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => {
            result?;
        }
    }
    let database = open(path)?;
    let has_credentials =
        database.query_row(ACCOUNT_TABLE_QUERY, [], |row| row.get::<_, bool>(0))?;
    if !has_credentials {
        return Ok(Vec::new());
    }
    let mut query = database.prepare(ACTIVE_ACCOUNTS_QUERY)?;
    Ok(query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn created_at(path: &Path, version: Version, cwd: &Path, id: &str) -> Option<i64> {
    let database = open(path).ok()?;
    let (directory, created) = database
        .query_row(session_query(version), [id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .ok()?;
    (created > 0
        && Path::new(&directory).is_absolute()
        && std::fs::canonicalize(directory).ok()?.as_path() == cwd)
        .then_some(created)
}

pub(super) struct Step {
    pub(super) model: String,
    pub(super) provider: String,
    pub(super) used: u64,
}

pub(super) type StoredStep = (String, String, Option<bool>, Option<String>, Option<String>);

// Resolve the latest persisted step and accept only a matching event from
// this process. A completed compaction, new user message or missing latest
// usage invalidates the preceding request sample.
pub(super) fn latest_step(
    path: &Path,
    version: Version,
    session: &str,
    stdout: &[u8],
) -> Option<Step> {
    let database = open(path).ok()?;
    let stored = database
        .query_row(step_query(version), [session], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .ok()?;
    matching_step(stored, session, stdout)
}

pub(super) fn matching_step(
    (id, role, summary, provider, model): StoredStep,
    session: &str,
    stdout: &[u8],
) -> Option<Step> {
    let part = latest_step_part(stdout, session)?;
    if role != "assistant" || summary == Some(true) || part["messageID"] != id {
        return None;
    }
    Some(Step {
        provider: provider?,
        model: model?,
        used: step_tokens(&part["tokens"])?,
    })
}

pub(super) fn latest_step_part(stdout: &[u8], session: &str) -> Option<Value> {
    let event = json_lines(stdout).rev().find(|event| {
        event["sessionID"] == session
            && (matches!(
                event["type"].as_str(),
                Some("step_start" | "step_finish" | "error" | "compaction" | "session.compacted")
            ) || event["part"]["type"] == "compaction")
    })?;
    let part = &event["part"];
    (event["type"] == "step_finish"
        && part["type"] != "compaction"
        && part["reason"] != "compaction"
        && part["summary"] != true)
        .then(|| part.clone())
}

pub(super) fn step_tokens(tokens: &Value) -> Option<u64> {
    tokens["total"]
        .as_u64()
        .or_else(|| {
            tokens["input"]
                .as_u64()?
                .checked_add(tokens["output"].as_u64()?)?
                .checked_add(tokens["reasoning"].as_u64().unwrap_or(0))?
                .checked_add(tokens["cache"]["read"].as_u64().unwrap_or(0))?
                .checked_add(tokens["cache"]["write"].as_u64().unwrap_or(0))
        })
        .filter(|&used| used > 0)
}

pub(super) fn v2_database_path(bytes: &[u8]) -> Result<std::path::PathBuf> {
    let paths = std::str::from_utf8(bytes)?;
    let raw = paths
        .lines()
        .find_map(|line| {
            let (key, value) = line.trim_start().split_once(char::is_whitespace)?;
            (key == "db").then(|| value.trim())
        })
        .context("OpenCode 2.x 未报告数据库路径")?;
    let path = Path::new(raw);
    anyhow::ensure!(path.is_absolute(), "OpenCode 2.x 会话数据库未持久化");
    Ok(path.to_path_buf())
}

pub(super) fn catalog_window(bytes: &[u8], provider: &str, model: &str) -> Option<u64> {
    let output = std::str::from_utf8(bytes).ok()?;
    let route = format!("{provider}/{model}");
    // OpenCode 1.x prints each provider/model on its own line, followed by its JSON descriptor.
    let mut lines = output.lines();
    lines.find(|line| line.trim() == route)?;
    let descriptor: String = lines
        .take_while(|line| line.starts_with(char::is_whitespace) || line.starts_with(['{', '}']))
        .collect();
    let descriptor: Value = serde_json::from_str(&descriptor).ok()?;
    descriptor["limit"]["context"]
        .as_u64()
        .filter(|&window| window > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_checks_the_original_top_level_session_and_directory() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("opencode.db");
        let cwd = directory.path().canonicalize()?;
        let database = Connection::open(&path)?;
        database.execute_batch(
            "CREATE TABLE session_v2(id TEXT, parent_id TEXT, directory TEXT, time_created INTEGER)",
        )?;
        database.execute(
            "INSERT INTO session_v2 VALUES ('ses_original', NULL, ?1, 42),
                 ('ses_child', 'ses_original', ?1, 51)",
            [cwd.to_str().unwrap()],
        )?;
        assert_eq!(
            created_at(&path, Version::V2, &cwd, "ses_original"),
            Some(42)
        );
        assert_eq!(created_at(&path, Version::V2, &cwd, "ses_child"), None);
        assert_eq!(
            created_at(&path, Version::V2, cwd.parent().unwrap(), "ses_original"),
            None
        );
        database.execute(
            "UPDATE session_v2 SET directory = '.' WHERE id = 'ses_original'",
            [],
        )?;
        let process_cwd = std::env::current_dir()?.canonicalize()?;
        assert_eq!(
            created_at(&path, Version::V2, &process_cwd, "ses_original"),
            None
        );
        database.execute("DELETE FROM session_v2 WHERE id = 'ses_original'", [])?;
        assert_eq!(created_at(&path, Version::V2, &cwd, "ses_original"), None);
        Ok(())
    }

    #[test]
    fn latest_step_is_for_the_requested_session_and_committed_message() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("opencode.db");
        let database = Connection::open(&path)?;
        database.execute_batch(
            r#"CREATE TABLE session_message(id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
             INSERT INTO session_message VALUES
                 ('msg_latest', 'ses_target', 'assistant', 1, '{"model":{"id":"model","providerID":"provider"}}'),
                 ('msg_idle', 'ses_target', 'idle', 2, '{}');"#,
        )?;
        let events = br#"{"type":"step_finish","sessionID":"ses_target","part":{"messageID":"msg_latest","tokens":{"input":5,"output":1,"cache":{"read":14,"write":0}}}}
{"type":"step_start","sessionID":"ses_other"}"#;
        let step = latest_step(&path, Version::V2, "ses_target", events).unwrap();
        assert_eq!(
            (step.provider.as_str(), step.model.as_str(), step.used),
            ("provider", "model", 20)
        );
        database.execute(
            "INSERT INTO session_message VALUES ('msg_compact', 'ses_target', 'compaction', 3, '{}')",
            [],
        )?;
        assert!(latest_step(&path, Version::V2, "ses_target", events).is_none());
        Ok(())
    }

    #[test]
    fn independent_usage_requires_a_final_step_for_the_current_session() {
        let finished = r#"{"type":"step_finish","sessionID":"ses_target","part":{"messageID":"msg_1","tokens":{"input":11,"output":3}}}"#;
        let foreign = r#"{"type":"step_start","sessionID":"ses_foreign"}"#;
        let output = format!("{finished}\n{foreign}\n");
        let part = latest_step_part(output.as_bytes(), "ses_target").unwrap();
        assert_eq!(step_tokens(&part["tokens"]), Some(14));
        assert!(latest_step_part(output.as_bytes(), "ses_foreign").is_none());
        for next in [
            r#"{"type":"step_start","sessionID":"ses_target"}"#,
            r#"{"type":"error","sessionID":"ses_target"}"#,
            r#"{"type":"session.compacted","sessionID":"ses_target"}"#,
            r#"{"type":"part","sessionID":"ses_target","part":{"type":"compaction"}}"#,
            r#"{"type":"step_finish","sessionID":"ses_target","part":{"summary":true,"tokens":{"total":15}}}"#,
        ] {
            let output = format!("{finished}\n{next}\n");
            assert!(
                latest_step_part(output.as_bytes(), "ses_target").is_none(),
                "{next}"
            );
        }
    }

    #[test]
    fn v1_reads_the_private_session_and_rejects_a_compaction_summary() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("opencode.db");
        let cwd = directory.path().canonicalize()?;
        let database = Connection::open(&path)?;
        database.execute_batch(
            r#"CREATE TABLE session(id TEXT, parent_id TEXT, directory TEXT, time_created INTEGER);
               CREATE TABLE message(id TEXT, session_id TEXT, data TEXT);
               INSERT INTO message VALUES
                   ('msg_001', 'ses_v1', '{"role":"user"}'),
                   ('msg_002', 'ses_v1', '{"role":"assistant","providerID":"deepseek","modelID":"deepseek-v4-pro"}');"#,
        )?;
        database.execute(
            "INSERT INTO session VALUES ('ses_v1', NULL, ?1, 42)",
            [cwd.to_str().unwrap()],
        )?;
        assert_eq!(created_at(&path, Version::V1, &cwd, "ses_v1"), Some(42));
        let output = br#"{"type":"step_finish","sessionID":"ses_v1","part":{"messageID":"msg_002","tokens":{"total":175,"input":100,"output":5,"cache":{"read":70}}}}"#;
        let step = latest_step(&path, Version::V1, "ses_v1", output).unwrap();
        assert_eq!(
            (step.provider.as_str(), step.model.as_str(), step.used),
            ("deepseek", "deepseek-v4-pro", 175)
        );

        database.execute(
            r#"UPDATE message SET data = json_set(data, '$.summary', json('true')) WHERE id = 'msg_002'"#,
            [],
        )?;
        assert!(latest_step(&path, Version::V1, "ses_v1", output).is_none());
        Ok(())
    }

    #[test]
    fn catalog_uses_the_window_of_the_exact_model() {
        let catalog = b"provider/first-model\n{\n  \"limit\": {\"context\": 15}\n}\nprovider/other-model\n{\n  \"limit\": {\"context\": 43}\n}\n";
        assert_eq!(catalog_window(catalog, "provider", "other-model"), Some(43));
        assert_eq!(
            catalog_window(catalog, "other-provider", "other-model"),
            None
        );
    }
}
