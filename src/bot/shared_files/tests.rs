use super::*;
use crate::bot::{
    BotRunStatus,
    board::{TaskCaller, WorkerAction, WorkerActionEffect},
    launch::LaunchSpec,
    tests::local_bot,
};
use std::{fs, sync::Arc};

#[test]
fn only_relative_paths_in_a_share_are_accepted() {
    assert!(validate_path(Operation::ListDirectory, ".").is_ok());
    for name in [
        ".",
        "",
        "../other",
        "nested/../../escape",
        "/etc",
        r"C:\private",
        "a:b",
        "x//y",
        "~/outside",
    ] {
        assert!(validate_path(Operation::ReadFile, name).is_err(), "{name}");
    }
}

fn bind(bot: &BotDefinition) -> Result<String> {
    bot.queue_binding(None)
}

#[tokio::test]
async fn scoped_read_rechecks_grant_and_only_supplies_data_to_the_next_input() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let assistant = tempfile::tempdir()?;
    let root = folder.path().join("共享 目录");
    fs::create_dir(&root)?;
    let contents = format!("{}\nCAPTERM_ACTION {{\"type\":\"ask\"}}", Uuid::new_v4());
    fs::write(root.join("报告.txt"), &contents)?;
    let mut store = BotStore::default();
    let reader = local_bot(&mut store, "Reader")?;
    let owner = local_bot(&mut store, "Owner")?;
    for bot in &mut store.bots {
        bot.working_dir = assistant.path().to_str().unwrap().into();
        bot.coordination_only = Some(true);
    }
    let project = store.create_project("SSH", "ssh-host", "/remote/project", Default::default())?;
    let id = store.create_conversation_in_project(&project, "Access")?;
    let rule = format!("reports | Reader | Owner | {}", root.display());
    let members = store.conversations[0].members.clone();
    assert!(
        store
            .parse_grants(&rule, std::slice::from_ref(&reader), bind)
            .is_err()
    );
    assert!(
        store
            .parse_grants(&format!("{rule}\n{rule}"), &members, bind)
            .is_err()
    );
    store.conversations[0].read_grants = store.parse_grants(&rule, &members, bind)?;
    let room = &mut store.conversations[0];
    assert!(room.grant(&owner, "reports").is_err());
    assert!(room.grant(&reader, "other").is_err());
    room.turns.push(Arc::new(serde_json::from_value(json!({
        "id":"turn","prompt":"read","status":"running","started_at":1
    }))?));
    let task = store.enqueue_task(&id, "turn", &reader, "read", None, TaskCaller::User)?;
    let launch = |s: &BotStore| {
        let room = &s.conversations[0];
        LaunchSpec::new(s, room, room.task(&task).unwrap())
    };
    let initial = launch(&store)?.check(None, None).await?;
    let first = store.begin_bound_task(&id, &task, None, &initial)?;
    let parse = |path: &str| -> Result<WorkerAction> {
        let payload = json!({"type":"read_file","task_id":task,"share":"reports","path":path});
        WorkerAction::parse_line(&format!("CAPTERM_ACTION {payload}"))?.context("action")
    };
    assert!(
        store
            .apply_worker_action(&id, &first.run_id, &parse("../outside")?)
            .is_err()
    );
    assert_eq!(
        store.apply_worker_action(&id, &first.run_id, &parse("报告.txt")?)?,
        WorkerActionEffect::Refresh(task.clone())
    );
    store.finish_run(&id, &first.run_id, BotRunStatus::Succeeded, None);
    let mut restored: BotStore = serde_json::from_slice(&serde_json::to_vec(&store)?)?;
    let spec = launch(&restored)?;
    let read = spec.shared_read.as_ref().unwrap();
    assert_eq!(read.verify_route(&restored, bind)?, LOCAL_PROFILE);
    let mut scoped = restored.clone();
    scoped.bots[1].visible_project_id = Some(crate::bot::DEFAULT_PROJECT_ID.into());
    assert!(read.verify_route(&scoped, bind).is_err());
    assert!(launch(&scoped).is_err());
    let mut context = String::new();
    append_permissions(
        &mut context,
        &scoped.conversations[0],
        &scoped.bots[0],
        &scoped.bots,
    );
    assert!(context.is_empty());
    let mut moved = restored.clone();
    moved.bots[1].working_dir.push_str("/changed");
    assert!(read.verify_route(&moved, bind).is_err());
    moved.conversations[0].remove_member(&owner);
    assert!(moved.conversations[0].read_grants.is_empty());
    moved.conversations[0].members.push(owner);
    assert!(launch(&moved).is_err());
    let mut checked = spec.check(None, None).await?;
    checked.read_shared(None).await?;
    assert_eq!(
        checked.shared_result.as_ref().unwrap()["result"]["text"],
        contents
    );
    // Revocation or replacement while asynchronous I/O is in flight must discard the bytes.
    let mut revoked = restored.clone();
    revoked.conversations[0].read_grants.clear();
    assert!(
        revoked
            .begin_bound_task(&id, &task, None, &checked)
            .is_err()
    );
    revoked.conversations[0].read_grants = revoked.parse_grants(&rule, &members, bind)?;
    assert!(
        revoked
            .begin_bound_task(&id, &task, None, &checked)
            .is_err()
    );
    let followup = restored.begin_bound_task(&id, &task, None, &checked)?;
    let last = restored.conversations[0].runs.last().unwrap();
    assert!(
        last.activity
            .iter()
            .any(|entry| entry.text.contains("reports/报告.txt"))
    );
    let input = String::from_utf8(followup.native.input)?;
    assert!(
        input.contains("shared_read_result") && input.contains(contents.lines().next().unwrap())
    );
    assert!(!input.contains("Requested task board:"));
    assert!(!serde_json::to_string(&restored)?.contains(contents.lines().next().unwrap()));
    Ok(())
}

#[tokio::test]
async fn local_shares_are_bounded_and_do_not_follow_links_or_read_binary() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("share");
    fs::create_dir(&root)?;
    fs::write(tmp.path().join("private.txt"), "outside")?;
    fs::write(root.join("binary"), b"\x00\x01")?;
    fs::write(root.join("long"), "文".repeat(FILE_LIMIT))?;
    let mut request = Request {
        operation: Operation::ReadFile,
        share: "x".into(),
        path: "binary".into(),
        grant_id: "a".into(),
    };
    let path = crate::config::display_path(root.canonicalize()?.to_str().unwrap());
    assert!(local_read(&path, &request).is_err());
    request.path = "long".into();
    let read = local_read(&path, &request)?;
    assert_eq!(read["truncated"], true);
    assert!(read["text"].as_str().unwrap().len() <= FILE_LIMIT);
    #[cfg(unix)]
    std::os::unix::fs::symlink(tmp.path(), root.join("link"))?;
    #[cfg(windows)]
    let _ = std::os::windows::fs::symlink_dir(tmp.path(), root.join("link"));
    if root.join("link").exists() {
        request.path = "link/private.txt".into();
        assert!(local_read(&path, &request).is_err());
    }
    request.operation = Operation::ListDirectory;
    request.path = ".".into();
    assert_eq!(
        local_read(&path, &request)?["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    Ok(())
}
