use super::*;
use crate::bot::{BotCli, CoordinatorChoice, board::TaskStatus};

fn project(root: &Path, scopes: &[Value]) -> Result<(BotStore, Vec<(String, String)>)> {
    let mut store = BotStore::default();
    let dir = root.to_str().unwrap();
    let project = store.create_project("Ops", LOCAL_PROFILE, dir, Default::default())?;
    let bot = local_bot(&mut store, "Runner")?;
    store.bots[0].working_dir = dir.into();
    let mut jobs = Vec::new();
    for (i, scope) in scopes.iter().enumerate() {
        let room = store.create_conversation_in_project(&project, &format!("Op {i}"))?;
        store.conversations[i]
            .turns
            .push(Arc::new(serde_json::from_value(json!({
                "id":"t","prompt":"Update the operator","status":"running","started_at":1
            }))?));
        let assignment = serde_json::from_value(json!({
            "bot_id":bot, "task":format!("Only work in .rsi/op-{i}"), "model":null,
            "work_paths":scope, "depends_on":[]
        }))?;
        let id = store.enqueue_planned(&room, "t", &assignment)?;
        jobs.push((room, id));
    }
    Ok((store, jobs))
}

async fn prepare(store: &BotStore, i: usize) -> Result<CheckedLaunch> {
    let room = &store.conversations[i];
    LaunchSpec::new(store, room, &room.tasks[0])?
        .check(None, None)
        .await
}

fn update(id: &str, reads: &[&str], writes: &[&str]) -> Result<WorkerAction> {
    WorkerAction::parse_line(&format!(
        "CAPTERM_ACTION {}",
        json!({
            "type":"update_scope","task_id":id,"read_paths":reads,"write_paths":writes
        })
    ))?
    .context("missing scope action")
}

#[tokio::test]
async fn scope_changes_release_only_on_exit_and_reacquire_all_paths_together() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, jobs) = project(
        dir.path(),
        &[
            json!({"read_paths":["src"],"write_paths":["a"]}),
            json!({"read_paths":["src"],"write_paths":["b"]}),
            json!(["src/shared"]),
        ],
    )?;
    let a = prepare(&store, 0).await?;
    let b = prepare(&store, 1).await?;
    let writer = prepare(&store, 2).await?;
    assert!(!a.workspace.conflicts_with(&b.workspace));
    assert!(a.workspace.conflicts_with(&writer.workspace));
    let mut runs = vec![];
    for (i, checked) in [&a, &b].into_iter().enumerate() {
        let (room, id) = &jobs[i];
        let run = store.begin_bound_task(room, id, None, checked)?;
        store.run_mut(room, &run.run_id).unwrap().session_id = Some(id.clone());
        let action = update(
            id,
            &["src"],
            &[if i == 0 { "b" } else { "a" }, "shared/index.json"],
        )?;
        assert_eq!(
            store.apply_worker_action(room, &run.run_id, &action)?,
            WorkerActionEffect::Refresh(id.clone())
        );
        assert_eq!(
            store.apply_worker_action(room, &run.run_id, &action)?,
            WorkerActionEffect::Ignored
        );
        let thread = &mut store.conversations[i];
        thread.bind_queued(id, "binding")?;
        let task = thread.task(id).unwrap();
        assert_eq!(task.status, TaskStatus::Running);
        assert!(!task.can_publish_evidence());
        assert_eq!(task.work_paths, checked.workspace.work_paths);
        assert_eq!(
            thread.runs[0].workspace.as_ref().unwrap(),
            &checked.workspace
        );
        runs.push(run.run_id);
    }
    assert!(store.finish_run(&jobs[0].0, &runs[0], BotRunStatus::Succeeded, None));
    let mut store: BotStore = serde_json::from_slice(&serde_json::to_vec(&store)?)?;
    let next_a = prepare(&store, 0).await?;
    assert_eq!(
        store
            .workspace_blocker(&next_a.workspace, |_| true)
            .unwrap()
            .1
            .id,
        runs[1]
    );
    assert!(store.finish_run(&jobs[1].0, &runs[1], BotRunStatus::Succeeded, None));
    let next_b = prepare(&store, 1).await?;
    assert!(
        store
            .workspace_blocker(&next_a.workspace, |_| true)
            .is_none()
    );
    assert!(
        store
            .workspace_blocker(&next_b.workspace, |_| true)
            .is_none()
    );
    let (room, id) = &jobs[0];
    assert!(store.begin_bound_task(room, id, None, &a).is_err());
    let resumed = store.begin_bound_task(room, id, None, &next_a)?;
    assert!(resumed.native.args.iter().any(|arg| arg == id));
    let record: Value = serde_json::from_str(&next_a.record("local"))?;
    assert_eq!(record["read_paths"], json!(["src"]));
    assert_eq!(record["write_paths"], json!(["b", "shared/index.json"]));
    assert!(!std::str::from_utf8(&resumed.native.input)?.contains("Requested task board:"));
    let (_, _, path) = store
        .workspace_blocker(&next_b.workspace, |_| true)
        .unwrap();
    assert!(path.ends_with("shared/index.json"));
    assert!(store.finish_run(room, &resumed.run_id, BotRunStatus::Succeeded, None));
    assert!(
        store
            .workspace_blocker(&next_b.workspace, |_| true)
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn approval_releases_scope_and_legacy_review_recovers_without_repeating_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, jobs) = project(dir.path(), &[json!([]), json!([".rsi/op-1"])])?;
    let (room, id) = &jobs[0];
    let old = prepare(&store, 0).await?;
    let task = &store.conversations[0].tasks[0];
    assert!(!old.needs_scope_review(task, false));
    assert!(old.needs_scope_review(task, true));
    let run = store.begin_bound_task(room, id, None, &old)?;
    store.run_mut(room, &run.run_id).unwrap().session_id = Some(id.clone());
    let ask = WorkerAction::parse_line(&format!(
        "CAPTERM_ACTION {}",
        json!({
            "type":"ask","task_id":id,"question":"Proceed?","options":["Approve test only"]
        })
    ))?
    .unwrap();
    store.apply_worker_action(room, &run.run_id, &ask)?;
    assert!(store.finish_run(room, &run.run_id, BotRunStatus::Succeeded, None));
    let peer = prepare(&store, 1).await?;
    assert!(store.workspace_blocker(&peer.workspace, |_| true).is_none());
    store.begin_bound_task(&jobs[1].0, &jobs[1].1, None, &peer)?;
    store.answer_task(room, id, "Approve test only")?;
    let old = prepare(&store, 0).await?;
    let thread = &store.conversations[0];
    assert!(old.needs_scope_review(&thread.tasks[0], false));
    assert!(store.workspace_blocker(&old.workspace, |_| true).is_some());
    let context = old.scope_review_context(thread, &thread.tasks[0], "Update the operator");
    let mut fallback = store.clone();
    fallback.conversations[0].apply_scope_review(id, WorkPaths::default())?;
    let safe = prepare(&fallback, 0).await?;
    assert!(!safe.needs_scope_review(&fallback.conversations[0].tasks[0], true));
    assert!(store.workspace_blocker(&safe.workspace, |_| true).is_some());

    let cli = tempfile::tempdir()?;
    let choice = CoordinatorChoice {
        cli: Some(BotCli::Codex),
        executable: crate::bot::failure_review_tests::compile_fixture(cli.path())?
            .to_string_lossy()
            .into_owned(),
        ..Default::default()
    };
    std::fs::write(cli.path().join("mode"), "codex-decision")?;
    std::fs::write(
        cli.path().join("decision"),
        r#"{"read_paths":["src"],"write_paths":[".rsi/op-0"]}"#,
    )?;
    let (_keep, cancel) = tokio::sync::oneshot::channel();
    let paths = local_agent::review_scope(
        choice,
        None,
        dir.path().to_str().unwrap(),
        None,
        context,
        cancel,
    )
    .await?;
    let prompt = std::fs::read_to_string(cli.path().join("prompt-1"))?;
    assert!(
        prompt.contains("Approve test only")
            && prompt.contains(".rsi/op-0")
            && !prompt.contains(".rsi/op-1")
    );
    old.workspace.validate_scope(&paths)?;
    store.conversations[0].apply_scope_review(id, paths)?;
    assert!(
        store.conversations[0]
            .apply_scope_review(id, WorkPaths::default())
            .is_err()
    );
    let narrowed = prepare(&store, 0).await?;
    assert!(
        store
            .workspace_blocker(&narrowed.workspace, |_| true)
            .is_none()
    );
    assert!(!narrowed.needs_scope_review(&store.conversations[0].tasks[0], true));
    let resumed = store.begin_bound_task(room, id, None, &narrowed)?;
    assert!(std::str::from_utf8(&resumed.native.input)?.contains("Approve test only"));
    assert!(resumed.native.args.iter().any(|arg| arg == id));
    Ok(())
}

#[tokio::test]
async fn scope_changes_cannot_escape_a_target_or_upgrade_a_sandbox() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("ops"))?;
    let (mut store, jobs) = project(dir.path(), &[json!(["ops"])])?;
    let (room, id) = &jobs[0];
    let bot = &mut store.bots[0];
    bot.workspace_mode = WorkspaceMode::ProjectSubdirectory;
    bot.project_subdirectory = "ops".into();
    bot.bypass_permissions = false;
    bot.workspace_read_only = true;
    let old = prepare(&store, 0).await?;
    let run = store.begin_bound_task(room, id, None, &old)?;
    for action in [
        update(id, &[], &["ops/write"])?,
        update(id, &["ops/valid", "../other"], &[])?,
        update(id, &["other"], &[])?,
        update(id, &[], &[])?,
        update(&uuid::Uuid::new_v4().to_string(), &["ops/read"], &[])?,
    ] {
        assert!(
            store
                .apply_worker_action(room, &run.run_id, &action)
                .is_err()
        );
    }
    let change = update(id, &["ops/read"], &[])?;
    store.apply_worker_action(room, &run.run_id, &change)?;
    assert!(store.finish_run(room, &run.run_id, BotRunStatus::Interrupted, None));
    let task = &store.conversations[0].tasks[0];
    assert_eq!(task.status, TaskStatus::Interrupted);
    assert_eq!(task.work_paths, old.workspace.work_paths);
    assert!(task.pending_scope().is_none());
    assert!(
        store
            .apply_worker_action(room, &run.run_id, &change)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn read_only_phase_can_request_a_writer_after_approval() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, jobs) = project(
        dir.path(),
        &[
            json!({"read_paths":["shared"],"write_paths":[]}),
            json!({"read_paths":["shared"],"write_paths":["results"]}),
        ],
    )?;
    let (room, id) = &jobs[0];
    let old = prepare(&store, 0).await?;
    let other = prepare(&store, 1).await?;
    assert!(!old.workspace.conflicts_with(&other.workspace));
    let run = store.begin_bound_task(room, id, None, &old)?;
    let mut rejected = store.clone();
    rejected.reject_scope_update(room, &run.run_id, "invalid scope");
    assert!(rejected.finish_run(room, &run.run_id, BotRunStatus::Succeeded, None));
    assert_eq!(
        rejected.conversations[0].tasks[0].status,
        TaskStatus::Failed
    );

    let request = update(id, &[], &["shared/index"])?;
    store.apply_worker_action(room, &run.run_id, &request)?;
    let ask = WorkerAction::parse_line(&format!(
        "CAPTERM_ACTION {}",
        json!({
            "type":"ask","task_id":id,"question":"Publish index?","options":["Yes"]
        })
    ))?
    .unwrap();
    store.apply_worker_action(room, &run.run_id, &ask)?;
    store.finish_run(room, &run.run_id, BotRunStatus::Succeeded, None);
    assert_eq!(
        store.conversations[0].tasks[0].status,
        TaskStatus::WaitingUser
    );
    store.begin_bound_task(&jobs[1].0, &jobs[1].1, None, &other)?;
    store.answer_task(room, id, "Yes")?;
    let next = prepare(&store, 0).await?;
    assert_eq!(next.workspace.work_paths.writes(), ["shared/index"]);
    assert!(store.workspace_blocker(&next.workspace, |_| true).is_some());
    let row = &store.conversations[0].tasks[0];
    assert!(row.continuation.as_ref().unwrap().contains("Yes"));
    assert!(!next.needs_scope_review(row, true));
    Ok(())
}
