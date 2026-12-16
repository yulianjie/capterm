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
async fn dispatch_and_scope_updates_enforce_the_same_task_boundary() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("ops"))?;
    let (mut store, jobs) = project(
        dir.path(),
        &[
            json!({"read_paths":[],"write_paths":["reports"]}),
            json!({"read_paths":["ops/data"],"write_paths":[]}),
            json!({"read_paths":[],"write_paths":["ops/output"]}),
            json!(["ops"]),
            json!([]),
        ],
    )?;
    let bot = &mut store.bots[0];
    bot.workspace_mode = WorkspaceMode::ProjectSubdirectory;
    bot.project_subdirectory = "ops".into();
    assert!(prepare(&store, 0).await.err().unwrap().is::<InvalidScope>());
    let checked = prepare(&store, 1).await?;
    assert!(
        checked
            .workspace
            .validate_scope(&store.conversations[0].tasks[0].work_paths)
            .is_err()
    );
    let old = prepare(&store, 2).await?;
    let (room, id) = &jobs[2];
    let run = store.begin_bound_task(room, id, None, &old)?;
    store.finish_run(room, &run.run_id, BotRunStatus::Failed, None);
    store.bots[0].workspace_read_only = true;
    store.retry_task(room, id)?;
    assert!(prepare(&store, 2).await.is_err());
    let legacy = prepare(&store, 3).await?;
    assert_eq!(legacy.workspace.work_paths.reads(), ["ops"]);
    assert!(legacy.workspace.work_paths.writes().is_empty());
    store.bots[0].coordination_only = Some(true);
    assert!(prepare(&store, 1).await.is_err());
    assert!(prepare(&store, 2).await.is_err());
    let record: Value = serde_json::from_str(&prepare(&store, 4).await?.record("local"))?;
    assert_eq!(record["coordination_only"], true);
    assert!(record.get("write_paths").is_none());
    Ok(())
}

#[tokio::test]
async fn interrupted_run_blocks_reply_and_retry_until_confirmed_without_losing_dependencies()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, jobs) = project(dir.path(), &[json!(["out"]), json!(["out"])])?;
    let (room, id) = &jobs[0];
    let checked = prepare(&store, 0).await?;
    let run = store.begin_bound_task(room, id, None, &checked)?;
    store.run_mut(room, &run.run_id).unwrap().session_id = Some(id.clone());
    let bot = store.bots[0].id.clone();
    let next = store.enqueue_task(
        room,
        "t",
        &bot,
        "Then review",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(room, &next, vec![id.clone()])?;
    store.conversations[0].bind_queued(&next, "binding")?;
    store.finish_run(room, &run.run_id, BotRunStatus::Interrupted, None);
    store.recover_interrupted();
    assert!(store.retry_task(room, id).is_err());
    assert!(store.continue_task(room, id, "Please continue").is_err());
    store.workspace_blocked_question(&jobs[1].0, &jobs[1].1, &run.run_id)?;
    assert_eq!(
        store.conversations[1].tasks[0]
            .question
            .as_ref()
            .unwrap()
            .blocking_run
            .as_ref(),
        Some(&run.run_id)
    );
    let thread = &mut store.conversations[0];
    assert!(thread.confirm_stopped(id, "stale").is_err());
    assert!(thread.needs_exit_check(thread.task(id).unwrap()));
    thread.confirm_stopped(id, &run.run_id)?;
    assert!(thread.confirm_stopped(id, &run.run_id).is_err());
    assert!(thread.task(&next).unwrap().restorable());
    assert!(!thread.dependencies_ready(thread.task(&next).unwrap()));
    assert_eq!(thread.runs[0].status, BotRunStatus::Interrupted);
    store.retry_task(room, id)?;
    assert_eq!(
        store.conversations[0].task(id).unwrap().status,
        TaskStatus::Queued
    );
    Ok(())
}

#[tokio::test]
async fn restart_between_phases_keeps_the_continuation_and_previous_success() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, jobs) = project(dir.path(), &[json!(["out/a"])])?;
    let (room, id) = &jobs[0];
    let checked = prepare(&store, 0).await?;
    let run = store.begin_bound_task(room, id, None, &checked)?;
    store.apply_worker_action(room, &run.run_id, &update(id, &[], &["out/b"])?)?;
    store.conversations[0].bind_queued(id, "binding")?;
    assert!(store.finish_run(room, &run.run_id, BotRunStatus::Succeeded, None));
    store.recover_interrupted();
    let thread = &store.conversations[0];
    let task = thread.task(id).unwrap();
    assert!(task.restorable() && !thread.needs_exit_check(task));
    assert_eq!(task.work_paths.writes(), ["out/b"]);
    assert!(
        store
            .retry_task(room, id)
            .unwrap_err()
            .to_string()
            .contains("恢复队列")
    );
    assert!(
        store.conversations[0]
            .task(id)
            .unwrap()
            .has_pending_continuation()
    );
    Ok(())
}

#[tokio::test]
async fn fallback_respects_declared_readers_and_writable_environment_is_not_labelled_read_only()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join(".venv"))?;
    std::fs::write(dir.path().join(".venv/pyvenv.cfg"), "home = python")?;
    let (store, _) = project(
        dir.path(),
        &[
            json!({"read_paths":["src"],"write_paths":[]}),
            json!({"read_paths":["docs"],"write_paths":[]}),
            json!([".venv"]),
            json!([".venv/lib"]),
        ],
    )?;
    let mut a = prepare(&store, 0).await?.workspace;
    let b = prepare(&store, 1).await?.workspace;
    let writer = prepare(&store, 2).await?;
    let partial = prepare(&store, 3).await?;
    assert!(writer.workspace.automatic_runtime_reads().is_empty());
    let record: Value = serde_json::from_str(&writer.record("local"))?;
    assert_eq!(record["write_paths"], json!([".venv"]));
    assert_eq!(record["automatic_runtime_reads"], json!([]));
    assert!(partial.workspace.runtime_has_partial_write(".venv"));
    assert!(b.conflicts_with(&writer.workspace));
    a.lock_project = true;
    a.scan_warning = Some("scan limit".to_owned());
    assert!(!a.conflicts_with(&b) && !b.conflicts_with(&a));
    assert!(
        a.conflict_path(&writer.workspace)
            .unwrap()
            .contains("scan limit")
    );
    assert!(writer.workspace.conflicts_with(&a));
    Ok(())
}

#[tokio::test]
async fn failed_runtime_discovery_keeps_declared_outputs_separate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let deep = vec!["op"; 64].join("/");
    std::fs::create_dir_all(dir.path().join(&deep))?;
    let (mut store, _) = project(
        dir.path(),
        &[
            json!([format!("{deep}/a")]),
            json!([format!("{deep}/b")]),
            json!([format!("{deep}/a/result")]),
        ],
    )?;
    store.bots[0].workspace_mode = WorkspaceMode::ProjectSubdirectory;
    store.bots[0].project_subdirectory = deep;
    let a = prepare(&store, 0).await?;
    let b = prepare(&store, 1).await?;
    let child = prepare(&store, 2).await?;
    assert_eq!(a.workspace.runtime_scanned, Some(false));
    assert!(a.workspace.scan_warning.is_some());
    assert!(a.workspace.automatic_runtime_reads().is_empty());
    assert!(a.workspace.incomplete_scan().is_none());
    assert!(!a.workspace.conflicts_with(&b.workspace));
    assert!(a.workspace.conflicts_with(&child.workspace));
    let saved: ResolvedWorkspace = serde_json::from_slice(&serde_json::to_vec(&a.workspace)?)?;
    assert!(!saved.conflicts_with(&b.workspace));
    Ok(())
}

#[tokio::test]
async fn virtual_environment_is_an_implicit_shared_input_and_dependency_writes_wait() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join(".venv/bin"))?;
    std::fs::write(dir.path().join(".venv/pyvenv.cfg"), "home = /usr/bin\n")?;
    std::fs::write(dir.path().join(".venv/bin/python"), "interpreter")?;
    let (mut store, jobs) = project(
        dir.path(),
        &[
            json!({"read_paths":[],"write_paths":["out/a"]}),
            json!({"read_paths":[],"write_paths":["out/b"]}),
            json!({"read_paths":[],"write_paths":[".venv/lib"]}),
        ],
    )?;
    let mut first = prepare(&store, 0).await?;
    let second = prepare(&store, 1).await?;
    let installer = prepare(&store, 2).await?;
    assert_eq!(first.workspace.automatic_runtime_reads(), [".venv"]);
    assert_eq!(second.workspace.automatic_runtime_reads(), [".venv"]);
    assert!(!first.workspace.conflicts_with(&second.workspace));
    assert!(first.workspace.conflicts_with(&installer.workspace));
    let record: Value = serde_json::from_str(&first.record("local"))?;
    assert_eq!(
        record["automatic_runtime_reads"][0]["project_relative"],
        ".venv"
    );
    assert_eq!(record["write_paths"], json!(["out/a"]));
    assert!(
        record["runtime_instructions"]
            .as_str()
            .unwrap()
            .contains("update_scope")
    );
    assert!(
        record["path_instructions"]
            .as_str()
            .unwrap()
            .contains("automatic_runtime_reads")
    );
    first.workspace.runtime_scanned = Some(false);
    first.workspace.automatic_runtime_reads.clear();
    let failed: Value = serde_json::from_str(&first.record("local"))?;
    assert_eq!(failed["runtime_discovery_complete"], false);
    assert_eq!(failed["automatic_runtime_reads"], json!([]));
    assert!(!first.workspace.conflicts_with(&second.workspace));
    first = prepare(&store, 0).await?;
    let first_run = store.begin_bound_task(&jobs[0].0, &jobs[0].1, None, &first)?;
    let second_run = store.begin_bound_task(&jobs[1].0, &jobs[1].1, None, &second)?;
    assert!(
        store
            .workspace_blocker(&installer.workspace, |_| true)
            .is_some()
    );
    assert!(store.finish_run(&jobs[0].0, &first_run.run_id, BotRunStatus::Succeeded, None));
    assert!(
        store
            .workspace_blocker(&installer.workspace, |_| true)
            .is_some()
    );
    assert!(store.finish_run(
        &jobs[1].0,
        &second_run.run_id,
        BotRunStatus::Succeeded,
        None
    ));
    assert!(
        store
            .workspace_blocker(&installer.workspace, |_| true)
            .is_none()
    );
    let install_run = store.begin_bound_task(&jobs[2].0, &jobs[2].1, None, &installer)?;
    assert_eq!(
        store
            .workspace_blocker(&first.workspace, |_| true)
            .unwrap()
            .1
            .id,
        install_run.run_id
    );
    assert!(store.finish_run(
        &jobs[2].0,
        &install_run.run_id,
        BotRunStatus::Succeeded,
        None
    ));

    let mut legacy = serde_json::to_value(&first.workspace)?;
    legacy.as_object_mut().unwrap().remove("runtime_scanned");
    legacy
        .as_object_mut()
        .unwrap()
        .remove("automatic_runtime_reads");
    let legacy: ResolvedWorkspace = serde_json::from_value(legacy)?;
    assert!(legacy.conflicts_with(&installer.workspace));
    Ok(())
}

#[tokio::test]
async fn discovers_standard_environments_at_task_ancestors_without_granting_writes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path();
    for name in [
        ".venv",
        "op/venv",
        "op/custom-python",
        "op/sub/env",
        "elsewhere/.venv",
    ] {
        std::fs::create_dir_all(path.join(name))?;
        std::fs::write(path.join(name).join("pyvenv.cfg"), "home = python\n")?;
    }
    std::fs::create_dir_all(path.join("op/sub/.venv"))?; // ordinary folder, not a venv
    let mut plan = example(path.to_str().unwrap());
    plan.task_dir = path.join("op/sub").to_string_lossy().into_owned();
    let mut work = ResolvedWorkspace::resolve(&plan, path.to_str().unwrap(), None).await?;
    work.resolve_access(
        &WorkPaths::split(vec![], vec!["op/sub/output".into()])?,
        &FileDigests::new(),
        None,
    )
    .await;
    assert!(!work.lock_project);
    assert_eq!(
        work.automatic_runtime_reads(),
        [".venv", "op/custom-python", "op/sub/env", "op/venv"]
    );
    assert!(
        work.validate_scope(&WorkPaths::split(vec![], vec![".venv".into()])?)
            .is_err()
    );
    assert!(!work.work_paths.writes().contains(&".venv".to_owned()));
    Ok(())
}

#[tokio::test]
async fn switching_to_environment_writes_waits_for_existing_implicit_readers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join(".venv"))?;
    std::fs::write(dir.path().join(".venv/pyvenv.cfg"), "home = python\n")?;
    let (mut store, jobs) = project(
        dir.path(),
        &[
            json!({"read_paths":[],"write_paths":["out/a"]}),
            json!({"read_paths":[],"write_paths":["out/b"]}),
        ],
    )?;
    let first = prepare(&store, 0).await?;
    let second = prepare(&store, 1).await?;
    let first_run = store.begin_bound_task(&jobs[0].0, &jobs[0].1, None, &first)?;
    let second_run = store.begin_bound_task(&jobs[1].0, &jobs[1].1, None, &second)?;
    let action = update(&jobs[0].1, &[], &[".venv"])?;
    store.apply_worker_action(&jobs[0].0, &first_run.run_id, &action)?;
    assert_eq!(
        store.conversations[0].tasks[0].work_paths,
        first.workspace.work_paths
    );
    assert!(store.finish_run(&jobs[0].0, &first_run.run_id, BotRunStatus::Succeeded, None));
    let install = prepare(&store, 0).await?;
    assert_eq!(install.workspace.work_paths.writes(), [".venv"]);
    assert_eq!(
        store
            .workspace_blocker(&install.workspace, |_| true)
            .unwrap()
            .1
            .id,
        second_run.run_id
    );
    assert!(store.finish_run(
        &jobs[1].0,
        &second_run.run_id,
        BotRunStatus::Succeeded,
        None
    ));
    assert!(
        store
            .workspace_blocker(&install.workspace, |_| true)
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn a_project_that_is_itself_a_virtual_environment_reserves_the_root() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("pyvenv.cfg"), "home = python\n")?;
    let root = dir.path().to_str().unwrap();
    let mut work = ResolvedWorkspace::resolve(&example(root), root, None).await?;
    work.resolve_access(
        &WorkPaths::split(vec![], vec!["output/a".into()])?,
        &FileDigests::new(),
        None,
    )
    .await;
    assert_eq!(work.automatic_runtime_reads(), ["."]);
    assert_eq!(work.file_name("."), work.project_root.as_deref().unwrap());
    let mut other = ResolvedWorkspace::resolve(&example(root), root, None).await?;
    other
        .resolve_access(
            &WorkPaths::split(vec![], vec!["output/b".into()])?,
            &FileDigests::new(),
            None,
        )
        .await;
    assert!(work.conflicts_with(&other));
    Ok(())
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
    assert_eq!(task.work_paths, old.spec.work_paths);
    assert_eq!(task.work_paths.for_sandbox(true)?, old.workspace.work_paths);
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
