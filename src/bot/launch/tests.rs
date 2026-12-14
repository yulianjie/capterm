use super::*;
use crate::bot::{
    BotRunStatus,
    board::{ReportedStatus, TaskCaller, WorkerAction, WorkerActionEffect},
    tests::{delegate_action, local_bot},
    workspace::WorkspaceMode,
};
use serde_json::{Value, json};

fn example(root: &str) -> WorkspacePlan {
    WorkspacePlan {
        project_id: "p".into(),
        profile_id: LOCAL_PROFILE.into(),
        project_root: Some(root.to_owned()),
        working_dir: root.to_owned(),
        within_project: true,
    }
}

#[tokio::test]
async fn canonical_folder_prevents_escaping_and_compares_actual_writer_directories() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().to_str().unwrap();
    let mut plan = example(path);
    let base = ResolvedWorkspace::resolve(&plan, None).await?;
    for name in ["G2", "G20", "G2/review"] {
        std::fs::create_dir(root.path().join(name))?;
    }
    let mut work = Vec::new();
    for name in ["G2", "G20", "G2/review"] {
        plan.working_dir = root.path().join(name).to_str().unwrap().into();
        work.push(ResolvedWorkspace::resolve(&plan, None).await?);
    }
    assert!(base.conflicts_with(&work[0]));
    assert!(work[2].conflicts_with(&work[0]));
    assert!(!work[0].conflicts_with(&work[1]));
    work[2].read_only = true;
    assert!(work[2].conflicts_with(&work[0]));
    work[0].read_only = true;
    assert!(!work[2].conflicts_with(&work[0]));
    plan.working_dir = root.path().parent().unwrap().to_str().unwrap().into();
    assert!(ResolvedWorkspace::resolve(&plan, None).await.is_err());
    Ok(())
}

#[tokio::test]
async fn verified_inputs_bind_to_successful_producer_and_recheck_on_consumption() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("资料 K's");
    std::fs::create_dir(&dir)?;
    let card = dir.join("card.md");
    std::fs::write(&card, "draft")?;
    let mut store = BotStore::default();
    let project = store.create_project(
        "Test",
        LOCAL_PROFILE,
        root.path().to_str().unwrap(),
        Default::default(),
    )?;
    let room_id = store.create_conversation_in_project(&project, "K and R")?;
    let k = local_bot(&mut store, "K")?;
    let r = local_bot(&mut store, "R")?;
    for bot in &mut store.bots {
        bot.workspace_mode = WorkspaceMode::ProjectSubdirectory;
        bot.project_subdirectory = "资料 K's".into();
    }
    store.conversations[0]
        .turns
        .push(Arc::new(serde_json::from_value(json!({
            "id":"turn","prompt":"Offline review","status":"running","started_at":1
        }))?));
    let source = store.enqueue_task(
        &room_id,
        "turn",
        &k,
        "Prepare",
        None,
        TaskCaller::Coordinator,
    )?;
    let next = store.enqueue_task(
        &room_id,
        "turn",
        &r,
        "Review",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(&room_id, &next, vec![source.clone()])?;
    let spec = |store: &BotStore, id: &str| {
        let room = &store.conversations[0];
        LaunchSpec::new(store, room, room.task(id).unwrap())
    };
    let begin = |store: &mut BotStore, id: &str, checked: &CheckedLaunch| {
        store.begin_bound_task(&room_id, id, None, checked)
    };
    let checked = spec(&store, &source)?
        .check(None, Some("Only offline evidence".into()))
        .await?;
    let first = begin(&mut store, &source, &checked)?;
    let file = "资料 K's/card.md";
    let action = |version: &str| {
        let mut action = delegate_action(&source, "@R", "Review the new results");
        if let WorkerAction::Delegate {
            target_task_id,
            evidence_files,
            completed,
            ..
        } = &mut action
        {
            *target_task_id = Some(next.clone());
            *evidence_files = vec![file.into()];
            *completed = Some(version.into());
        }
        action
    };
    assert_eq!(
        store.apply_worker_action(&room_id, &first.run_id, &action("invalid proof"))?,
        WorkerActionEffect::Updated
    );
    store.apply_worker_action(
        &room_id,
        &first.run_id,
        &WorkerAction::Progress {
            task_id: source.clone(),
            status: ReportedStatus::Failed,
            message: "incorrect output".into(),
        },
    )?;
    store.finish_run(&room_id, &first.run_id, BotRunStatus::Succeeded, None);
    store.retry_task_by_coordinator(&room_id, "turn", &source, "Check the corrected input")?;
    let retry = begin(&mut store, &source, &checked)?;
    let read = WorkerAction::ReadBoard {
        task_id: source.clone(),
    };
    assert_eq!(
        store.apply_worker_action(&room_id, &retry.run_id, &read)?,
        WorkerActionEffect::Refresh(source.clone())
    );
    assert!(
        !store.conversations[0]
            .task(&source)
            .unwrap()
            .can_publish_evidence()
    );
    store.finish_run(&room_id, &retry.run_id, BotRunStatus::Succeeded, None);
    assert!(!store.conversations[0].ready_to_start(store.conversations[0].task(&next).unwrap()));
    let resumed = begin(&mut store, &source, &checked)?;
    let prompt = std::str::from_utf8(&resumed.native.input)?;
    assert!(prompt.contains("Only offline evidence") && prompt.contains("Requested task board"));
    assert_eq!(
        store.apply_worker_action(&room_id, &resumed.run_id, &action("verified revision"))?,
        WorkerActionEffect::Updated
    );
    std::fs::write(&card, "revised evidence")?;
    let paths: Vec<_> = store.conversations[0]
        .outgoing_evidence_files(&resumed.run_id)
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(paths, [file]);
    let digests = checked.workspace.digests(&paths, None).await?;
    store
        .run_mut(&room_id, &resumed.run_id)
        .unwrap()
        .produced_files = digests;
    store.finish_run(&room_id, &resumed.run_id, BotRunStatus::Succeeded, None);
    let history = store.conversations[0].coordinator_context(Some("turn"), 32768);
    assert!(!history.contains("invalid proof") && history.contains("verified revision"));
    let store_bytes = serde_json::to_vec(&store)?;
    let mut store: BotStore = serde_json::from_slice(&store_bytes)?;
    std::fs::write(&card, "wrong evidence")?;
    assert!(spec(&store, &next)?.check(None, None).await.is_err());
    std::fs::write(&card, "revised evidence")?;
    let checked = spec(&store, &next)?.check(None, None).await?;
    let mut changed = store.clone();
    changed
        .bots
        .iter_mut()
        .find(|bot| bot.id == r)
        .unwrap()
        .workspace_mode = WorkspaceMode::Project;
    assert!(begin(&mut changed, &next, &checked).is_err());
    let invocation = begin(&mut store, &next, &checked)?;
    let workspace = std::str::from_utf8(&invocation.native.input)?
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|v| v["kind"] == "execution_workspace")
        .unwrap();
    assert_eq!(
        workspace["working_directory"],
        local_text(&dir.canonicalize()?)?
    );
    assert_eq!(
        workspace["verified_inputs"][0]["absolute_path"],
        local_text(&card.canonicalize()?)?
    );
    assert_eq!(
        workspace["verified_inputs"][0]["sha256"],
        hex::encode(Sha256::digest(b"revised evidence"))
    );
    assert_eq!(
        store.conversations[0].runs.last().unwrap().working_dir,
        checked.workspace.working_dir
    );
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires an installed WSL distribution"]
async fn guest_workspace_paths_and_cross_environment_digests() -> Result<()> {
    let distro = wsl::installed()
        .await?
        .into_iter()
        .next()
        .context("no WSL")?;
    let scratch = wsl::Scratch::create(&distro).await?;
    let dir = "K's 实验";
    let file = format!("{dir}/card.md");
    let mut plan = example(&scratch.linux);
    plan.profile_id = format!("wsl:{distro}");
    plan.working_dir = format!("{}/{dir}", scratch.linux);
    tokio::fs::create_dir(scratch.host.join(dir)).await?;
    tokio::fs::write(scratch.host.join(&file), "revision 2").await?;
    let guest = ResolvedWorkspace::resolve(&plan, None).await?;
    assert_eq!(guest.working_dir, plan.working_dir);
    let digests = guest.digests(std::slice::from_ref(&file), None).await?;
    let root = tempfile::tempdir()?;
    std::fs::create_dir(root.path().join(dir))?;
    std::fs::write(root.path().join(&file), "revision 2")?;
    let local = ResolvedWorkspace::resolve(&example(root.path().to_str().unwrap()), None).await?;
    local.verify(&digests, None).await?;
    tokio::fs::write(scratch.host.join(&file), "revision 3").await?;
    assert!(guest.verify(&digests, None).await.is_err());
    plan.working_dir = format!("{}/..", scratch.linux);
    assert!(ResolvedWorkspace::resolve(&plan, None).await.is_err());
    Ok(())
}
