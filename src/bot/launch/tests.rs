use super::*;

mod scope;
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
        task_dir: root.to_owned(),
        within_project: true,
        coordination_only: false,
    }
}

#[tokio::test]
async fn coordination_in_ssh_project_uses_rules_and_text_without_project_files() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut store = BotStore::default();
    let project = store.create_project("Remote", "ssh-host", "/srv/work", Default::default())?;
    let room = store.create_conversation_in_project(&project, "Plan")?;
    let coordinator = local_bot(&mut store, "Planner")?;
    let worker = local_bot(&mut store, "Worker")?;
    let assistant_dir = directory.path().to_str().unwrap();
    std::fs::write(directory.path().join("BOT.md"), "Coordinate this team")?;
    store.bots[0].working_dir = assistant_dir.into();
    store.bots[0].coordination_only = Some(true);
    store.bots[0].workspace_mode = WorkspaceMode::Project;
    let thread = &mut store.conversations[0];
    thread.turns.push(Arc::new(serde_json::from_value(json!({
        "id":"turn","prompt":"Coordinate","status":"running","started_at":1
    }))?));
    assert!(
        store
            .missing_workspace_mapping(&store.conversations[0], &coordinator)
            .is_none()
    );
    assert!(workspace::plan_for_bot(&store, &store.conversations[0], &store.bots[1]).is_err());
    let source = store.enqueue_task(&room, "turn", &coordinator, "Plan", None, TaskCaller::User)?;
    let thread = &store.conversations[0];
    let spec = LaunchSpec::new(&store, thread, thread.task(&source).unwrap())?;
    let checked = spec.check(None, Some("Rules from SSH".into())).await?;
    assert!(checked.spec.cross_environment);
    let info: Value = serde_json::from_str(&checked.record("local"))?;
    assert_eq!(info["coordination_only"], true);
    assert!(info["project_root"].is_null());
    // The CLI retains the configured spelling (e.g. RUNNER~1), while file
    // operations use the canonical path of the same assistant directory.
    assert_eq!(info["working_directory"], local_text(directory.path())?);
    assert_eq!(
        info["task_directory"],
        local_text(&directory.path().canonicalize()?)?
    );
    assert_eq!(info["project_rules"], "Rules from SSH");
    assert_eq!(info["bot_rules"], "Coordinate this team");
    assert!(
        checked
            .workspace
            .digests(&["BOT.md".into()], None)
            .await
            .is_err()
    );

    // A stale or unrelated local mapping must not redirect the coordinator.
    let other = tempfile::tempdir()?;
    store.set_project_workspace_root(&project, LOCAL_PROFILE, other.path().to_str())?;
    let start = store.begin_bound_task(&room, &source, None, &checked)?;
    let mut evidence = delegate_action(&source, "@Worker", "Check");
    if let WorkerAction::Delegate { evidence_files, .. } = &mut evidence {
        evidence_files.push("BOT.md".into());
    }
    assert!(
        store
            .apply_worker_action(&room, &start.run_id, &evidence)
            .is_err()
    );
    let text = delegate_action(&source, "@Worker", "Return a report");
    let WorkerActionEffect::Delegated(id) =
        store.apply_worker_action(&room, &start.run_id, &text)?
    else {
        panic!("expected a text handoff")
    };
    store.finish_run(&room, &start.run_id, BotRunStatus::Succeeded, None);
    let thread = &store.conversations[0];
    let next = thread.task(&id).unwrap();
    assert_eq!(next.bot_id, worker);
    assert!(thread.ready_to_start(next));
    Ok(())
}

#[tokio::test]
async fn canonical_folder_prevents_escaping_and_compares_actual_writer_directories() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().to_str().unwrap();
    let mut plan = example(path);
    let base = ResolvedWorkspace::resolve(&plan, path, None).await?;
    for name in ["G2", "G20", "G2/review"] {
        std::fs::create_dir(root.path().join(name))?;
    }
    let mut work = Vec::new();
    for name in ["G2", "G20", "G2/review"] {
        plan.task_dir = root.path().join(name).to_str().unwrap().into();
        work.push(ResolvedWorkspace::resolve(&plan, path, None).await?);
    }
    assert!(base.conflicts_with(&work[0]));
    assert!(work[2].conflicts_with(&work[0]));
    assert!(!work[0].conflicts_with(&work[1]));
    work[2].read_only = true;
    assert!(work[2].conflicts_with(&work[0]));
    work[0].read_only = true;
    assert!(!work[2].conflicts_with(&work[0]));
    plan.task_dir = root.path().parent().unwrap().to_str().unwrap().into();
    assert!(ResolvedWorkspace::resolve(&plan, path, None).await.is_err());
    Ok(())
}

#[tokio::test]
async fn project_tasks_reserve_independent_paths_across_conversations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cli = tempfile::tempdir()?;
    let path = root.path().to_str().unwrap();
    std::fs::create_dir_all(root.path().join(".rsi/op-1"))?;
    let mut store = BotStore::default();
    let project = store.create_project("Ops", LOCAL_PROFILE, path, Default::default())?;
    let bot = local_bot(&mut store, "Runner")?;
    store.bots[0].working_dir = cli.path().to_str().unwrap().into();
    let mut jobs = Vec::new();
    for (i, scope) in [
        json!([".rsi/op-1/", "shared/index.md"]),
        json!([".rsi/op-10"]),
        json!([".rsi/op-1/results.json"]),
        json!([".rsi/op-2", "shared/index.md"]),
        json!([]),
    ]
    .into_iter()
    .enumerate()
    {
        let room = store.create_conversation_in_project(&project, &format!("Op {i}"))?;
        let thread = store
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .unwrap();
        thread.turns.push(Arc::new(serde_json::from_value(json!({
            "id":"turn","prompt":"Prepare","status":"running","started_at":1
        }))?));
        let assignment = serde_json::from_value(json!({
            "bot_id":bot,"task":"Prepare","model":null,"depends_on":[],"work_paths":scope
        }))?;
        let task = store.enqueue_planned(&room, "turn", &assignment)?;
        jobs.push((room, task));
    }
    let mut store: BotStore = serde_json::from_slice(&serde_json::to_vec(&store)?)?;
    let mut work = Vec::new();
    let first_room = jobs[0].0.clone();
    let mut first_run = String::new();
    for (room, id) in jobs {
        let thread = store.conversations.iter().find(|r| r.id == room).unwrap();
        let checked = LaunchSpec::new(&store, thread, thread.task(&id).unwrap())?
            .check(None, None)
            .await?;
        let blocker = store.workspace_blocker(&checked.workspace, |_| true);
        if work.len() >= 2 {
            let (owner, run, _) = blocker.context("overlap must queue")?;
            assert_eq!(owner.id, first_room);
            assert_eq!(run.id, first_run);
            work.push(checked.workspace);
            continue;
        }
        assert!(blocker.is_none());
        let launch = store.begin_bound_task(&room, &id, None, &checked)?;
        if work.is_empty() {
            first_run = launch.run_id.clone();
            let record: Value = serde_json::from_str(&checked.record("local"))?;
            assert_eq!(
                record["work_paths"],
                json!([".rsi/op-1", "shared/index.md"])
            );
            assert_eq!(
                record["task_directory"],
                local_text(&root.path().canonicalize()?)?
            );
            assert_eq!(record["working_directory"], local_text(cli.path())?);
            assert!(std::str::from_utf8(&launch.native.input)?.contains("work_paths"));
        }
        let run = store.run_mut(&room, &launch.run_id).unwrap();
        let saved: ResolvedWorkspace =
            serde_json::from_slice(&serde_json::to_vec(&run.workspace)?)?;
        work.push(saved);
    }
    assert!(store.workspace_blocker(&work[2], |_| false).is_none());
    assert!(store.finish_run(&first_room, &first_run, BotRunStatus::Succeeded, None));
    assert!(store.workspace_blocker(&work[2], |_| true).is_none());
    assert!(store.workspace_blocker(&work[3], |_| true).is_none());
    // The other running worker still blocks a whole-project task.
    assert!(store.workspace_blocker(&work[4], |_| true).is_some());
    assert!(!work[0].conflicts_with(&work[1]));
    assert!(work[0].conflicts_with(&work[2]));
    assert!(work[2].conflicts_with(&work[0]));
    assert!(
        work[0]
            .conflict_path(&work[3])
            .unwrap()
            .ends_with("shared/index.md")
    );
    assert!(work[4].conflicts_with(&work[1]));
    let mut sub = example(path);
    sub.task_dir = root.path().join(".rsi/op-1").to_str().unwrap().into();
    let mut outside = ResolvedWorkspace::resolve(&sub, path, None).await?;
    outside
        .resolve_access(&work[1].work_paths, &FileDigests::new(), None)
        .await;
    assert!(outside.lock_project && outside.conflicts_with(&work[1]));
    let mut other = work[1].clone();
    other.work_paths = serde_json::from_value(json!([".rsi/OP-10"]))?;
    assert_eq!(
        other.conflicts_with(&work[1]),
        cfg!(any(windows, target_os = "macos"))
    );
    other.plan.project_id = crate::bot::DEFAULT_PROJECT_ID.to_owned();
    assert!(!other.conflicts_with(&work[4]));
    assert!(!root.path().join(".rsi/op-10").exists());
    Ok(())
}

#[tokio::test]
async fn verified_reads_block_writers_but_can_be_shared_by_independent_tasks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().to_str().unwrap();
    let base = ResolvedWorkspace::resolve(&example(path), path, None).await?;
    let inputs = FileDigests::from([("data/input".into(), "digest".into())]);
    let mut tasks = Vec::new();
    for (name, reads) in [
        ("out/1", true),
        ("out/2", true),
        ("data", false),
        ("data/input", false),
    ] {
        let mut task = base.clone();
        let paths = serde_json::from_value(json!([name]))?;
        let files = if reads {
            inputs.clone()
        } else {
            FileDigests::new()
        };
        task.resolve_access(&paths, &files, None).await;
        tasks.push(task);
    }
    assert!(!tasks[0].conflicts_with(&tasks[1]));
    assert!(tasks[0].conflicts_with(&tasks[2]));
    assert!(tasks[3].conflicts_with(&tasks[0]));
    tasks[2].read_only = true;
    assert!(!tasks[0].conflicts_with(&tasks[2]));
    assert!(tasks[2].conflicts_with(&tasks[3]));
    tasks[3].read_only = true;
    assert!(!tasks[2].conflicts_with(&tasks[3]));
    tasks[1].plan.profile_id = "other-host".into();
    assert!(!tasks[1].conflicts_with(&base));
    let mut legacy = serde_json::to_value(&base)?;
    assert!(legacy.get("work_paths").is_none());
    legacy["read_only"] = json!(false);
    assert!(serde_json::from_value::<ResolvedWorkspace>(legacy)?.conflicts_with(&tasks[0]));
    Ok(())
}

#[test]
fn work_paths_require_a_complete_explicit_declaration() -> Result<()> {
    assert!(WorkPaths::direct("edit .rsi/op1, see .rsi/op2")?.is_empty());
    assert!(WorkPaths::direct("work_paths=[\"only\"]\nmore text")?.is_empty());
    assert!(WorkPaths::direct("work_paths=not-json").is_err());
    assert_eq!(
        WorkPaths::direct("@bot edit\nwork_paths=[\"op/a/\",\"op/a\"]")?.writes(),
        ["op/a"]
    );
    for invalid in [
        "../secret",
        "/tmp",
        "C:/tmp",
        "a\\b",
        "file/*",
        "a//b",
        "a/./b",
        "",
        "~",
        "d/..",
        "file\nname",
    ] {
        assert!(
            serde_json::from_value::<WorkPaths>(json!(["valid", invalid])).is_err(),
            "{invalid}"
        );
    }
    assert!(serde_json::from_value::<WorkPaths>(json!(vec!["a"; 17])).is_err());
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
        bot.working_dir = root.path().to_string_lossy().into_owned();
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
        workspace["task_directory"],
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
        checked.workspace.cli_dir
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
    plan.task_dir = format!("{}/{dir}", scratch.linux);
    tokio::fs::create_dir(scratch.host.join(dir)).await?;
    tokio::fs::write(scratch.host.join(&file), "revision 2").await?;
    let assistant = scratch.host.join("助手 K's");
    tokio::fs::create_dir(&assistant).await?;
    let skill = assistant.join(".agents/skills/example");
    tokio::fs::create_dir_all(&skill).await?;
    tokio::fs::write(skill.join("SKILL.md"), "skill marker").await?;
    let assistant_dir = scratch.guest_path(&assistant)?;
    let mut guest = ResolvedWorkspace::resolve(&plan, &assistant_dir, None).await?;
    let mut alias = guest.clone();
    let link = format!("{dir}/linked");
    let script = format!("ln -s card.md {}", shell_quote(&guest.file_name(&link)));
    wsl::query(&distro, &script, 4096).await?;
    let indirect = serde_json::from_value(json!([link]))?;
    alias
        .resolve_access(&indirect, &FileDigests::new(), None)
        .await;
    assert!(!alias.lock_project && alias.work_paths == indirect);
    let paths = serde_json::from_value(json!([file, format!("{dir}/out/new")]))?;
    guest
        .resolve_access(&paths, &FileDigests::new(), None)
        .await;
    assert_eq!(guest.work_paths, paths);
    assert!(!guest.lock_project);
    assert!(guest.conflicts_with(&alias));
    // Both tasks can read the same interpreter, including through a link
    // outside the project, while writing to separate output trees.
    wsl::query(&distro, &format!("mkdir -p {root}/.venv/bin; printf 'home = /usr/bin\\n' > {root}/.venv/pyvenv.cfg; ln -s /usr/bin/python3 {root}/.venv/bin/python; ln -s /usr/bin/python3 {root}/python-alias; ln -s missing-target {root}/dangling", root = shell_quote(&scratch.linux)), 4096).await?;
    let mut root_plan = plan.clone();
    root_plan.task_dir = scratch.linux.clone();
    let base = ResolvedWorkspace::resolve(&root_plan, &assistant_dir, None).await?;
    let mut reader = base.clone();
    let mut alias_reader = base.clone();
    let mut writer = base.clone();
    let mut dangling = base;
    reader
        .resolve_access(
            &serde_json::from_value(json!({"read_paths":[],"write_paths":["out/a"]}))?,
            &FileDigests::new(),
            None,
        )
        .await;
    alias_reader
        .resolve_access(
            &serde_json::from_value(json!({"read_paths":[],"write_paths":["out/b"]}))?,
            &FileDigests::new(),
            None,
        )
        .await;
    writer
        .resolve_access(
            &serde_json::from_value(json!({"read_paths":[],"write_paths":["python-alias"]}))?,
            &FileDigests::new(),
            None,
        )
        .await;
    dangling
        .resolve_access(
            &serde_json::from_value(json!({"read_paths":["dangling"],"write_paths":["out/c"]}))?,
            &FileDigests::new(),
            None,
        )
        .await;
    assert!(!reader.lock_project && !alias_reader.lock_project && !writer.lock_project);
    assert_eq!(reader.automatic_runtime_reads(), [".venv"]);
    assert!(!reader.conflicts_with(&alias_reader));
    assert!(alias_reader.conflicts_with(&writer));
    assert!(
        reader.conflicts_with(&writer),
        "a directory reservation must include links below it"
    );
    assert!(dangling.lock_project && dangling.conflicts_with(&reader));
    assert!(dangling.incomplete_scan().unwrap().contains("悬空"));
    let saved: ResolvedWorkspace = serde_json::from_slice(&serde_json::to_vec(&alias_reader)?)?;
    assert!(saved.conflicts_with(&writer));
    assert_eq!(guest.cli_dir, assistant_dir);
    let mut cli =
        crate::bot::BotCli::Custom.invocation("/bin/sh", None, None, false, Vec::new())?;
    cli.args = vec![
        "-c".into(),
        "pwd -P && cat .agents/skills/example/SKILL.md".into(),
    ];
    let cwd = wsl::query(&distro, &cli.remote_command(&guest.cli_dir), 4096).await?;
    assert_eq!(
        String::from_utf8(cwd)?,
        format!("{assistant_dir}\nskill marker")
    );
    assert_eq!(guest.task_dir, plan.task_dir);
    let digests = guest.digests(std::slice::from_ref(&file), None).await?;
    let root = tempfile::tempdir()?;
    std::fs::create_dir(root.path().join(dir))?;
    std::fs::write(root.path().join(&file), "revision 2")?;
    let local = ResolvedWorkspace::resolve(
        &example(root.path().to_str().unwrap()),
        root.path().to_str().unwrap(),
        None,
    )
    .await?;
    local.verify(&digests, None).await?;
    tokio::fs::write(scratch.host.join(&file), "revision 3").await?;
    assert!(guest.verify(&digests, None).await.is_err());
    plan.task_dir = format!("{}/..", scratch.linux);
    assert!(
        ResolvedWorkspace::resolve(&plan, &assistant_dir, None)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn bot_files_follow_each_worker_across_projects_and_reload_on_continuation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = BotStore::default();
    let mut projects = Vec::new();
    for project in ["project-1", "project-2"] {
        let path = root.path().join(project);
        std::fs::create_dir_all(path.join("src"))?;
        std::fs::write(path.join("BOTS.md"), format!("plan-{project}"))?;
        std::fs::write(path.join("BOT.md"), "wrong personal file")?;
        std::fs::write(path.join("src/BOT.md"), "wrong subdirectory")?;
        let id = store.create_project(
            project,
            LOCAL_PROFILE,
            path.to_str().unwrap(),
            Default::default(),
        )?;
        let room = store.create_conversation_in_project(&id, project)?;
        let main = store.conversations.last_mut().unwrap();
        main.turns.push(Arc::new(serde_json::from_value(json!({
            "id":project,"prompt":"build and review","status":"running","started_at":1
        }))?));
        projects.push((room, path));
    }
    let mut ids = Vec::new();
    for name in ["implementer", "reviewer"] {
        let dir = root.path().join(format!("助手 {name}"));
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join("BOT.md"), format!("role-{name}"))?;
        std::fs::write(dir.join("BOTS.md"), "wrong project")?;
        let id = local_bot(&mut store, name)?;
        let bot = store.bots.iter_mut().find(|bot| bot.id == id).unwrap();
        bot.working_dir = dir.to_str().unwrap().into();
        bot.workspace_mode = WorkspaceMode::ProjectSubdirectory;
        bot.project_subdirectory = "src".into();
        ids.push((id, dir));
    }
    let mut final_task = String::new();
    for (index, (room_id, project)) in projects.iter().enumerate() {
        let turn_id = store.conversations[index].turns[0].id.clone();
        for (i, (bot, bot_dir)) in ids.iter().enumerate() {
            let caller = if i == 0 {
                TaskCaller::Coordinator
            } else {
                TaskCaller::User
            };
            let task = store.enqueue_task(room_id, &turn_id, bot, "work on src", None, caller)?;
            let room = &store.conversations[index];
            let rules =
                local_agent::read_project_instructions(&room.coordinator, None, &room.working_dir)
                    .await?;
            let spec = LaunchSpec::new(&store, room, room.task(&task).unwrap())?;
            let checked = spec.check(None, rules).await?;
            let invocation = store.begin_bound_task(room_id, &task, None, &checked)?;
            let prompt = std::str::from_utf8(&invocation.native.input)?;
            let record = prompt
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|v| v["kind"] == "execution_workspace")
                .unwrap();
            assert_eq!(
                record["task_directory"],
                local_text(&project.join("src").canonicalize()?)?
            );
            assert_eq!(record["assistant_directory"], bot_dir.to_str().unwrap());
            assert_eq!(record["working_directory"], bot_dir.to_str().unwrap());
            assert_eq!(invocation.cli_dir, bot_dir.to_str().unwrap());
            assert!(
                record.get("target_machine").is_none()
                    && record.get("target").is_none()
                    && record.get("account").is_none()
            );
            let run = store.conversations[index].runs.last().unwrap();
            assert_eq!(run.working_dir, invocation.cli_dir);
            assert_eq!(
                run.task_directory(),
                record["task_directory"].as_str().unwrap()
            );
            assert_eq!(record["project_rules"], format!("plan-{turn_id}"));
            assert_eq!(
                record["bot_rules"],
                if i == 0 {
                    "role-implementer"
                } else {
                    "role-reviewer"
                }
            );
            assert!(
                !prompt.contains("wrong ")
                    && !prompt.contains(if i == 0 {
                        "role-reviewer"
                    } else {
                        "role-implementer"
                    })
            );
            store
                .run_mut(room_id, &invocation.run_id)
                .unwrap()
                .session_id = Some(uuid::Uuid::new_v4().to_string());
            store.finish_run(room_id, &invocation.run_id, BotRunStatus::Succeeded, None);
            final_task = task;
        }
    }
    assert!(!serde_json::to_string(&store)?.contains("role-reviewer"));
    std::fs::write(ids[1].1.join("BOT.md"), "new-review-role")?;
    let (room_id, _) = &projects[1];
    store.continue_task(room_id, &final_task, "check again")?;
    let room = &store.conversations[1];
    let spec = LaunchSpec::new(&store, room, room.task(&final_task).unwrap())?;
    let checked = spec.check(None, Some("plan-project-2".into())).await?;
    let invocation = store.begin_bound_task(room_id, &final_task, None, &checked)?;
    let prompt = std::str::from_utf8(&invocation.native.input)?;
    assert!(
        prompt.contains("new-review-role")
            && prompt.contains("work on src")
            && prompt.contains("check again")
    );
    assert!(!prompt.contains("role-reviewer"));
    assert!(!invocation.native.args.iter().any(|arg| arg == "resume"));
    Ok(())
}

#[tokio::test]
async fn mapped_target_is_named_and_legacy_launch_cannot_resume_in_a_different_directory()
-> Result<()> {
    let dirs = tempfile::tempdir()?;
    let assistant = dirs.path().join("assistant");
    let mapped = dirs.path().join("local copy");
    std::fs::create_dir(&assistant)?;
    std::fs::create_dir(&mapped)?;
    let mut store = BotStore::default();
    let project = store.create_project(
        "mapped",
        "remote-project",
        "/remote/source",
        Default::default(),
    )?;
    store.set_project_workspace_root(&project, LOCAL_PROFILE, mapped.to_str())?;
    let room_id = store.create_conversation_in_project(&project, "mapped")?;
    let bot = local_bot(&mut store, "Bot")?;
    store.bots[0].working_dir = assistant.to_str().unwrap().to_owned();
    store.bots[0].workspace_mode = WorkspaceMode::Fixed;
    store.conversations[0]
        .turns
        .push(Arc::new(serde_json::from_value(json!({
            "id":"turn","prompt":"check the mapped project","status":"running","started_at":1
        }))?));
    let task = store.enqueue_task(
        &room_id,
        "turn",
        &bot,
        "inspect",
        None,
        TaskCaller::Coordinator,
    )?;
    let room = &store.conversations[0];
    let checked = LaunchSpec::new(&store, room, room.task(&task).unwrap())?
        .check(None, None)
        .await?;
    let record: Value = serde_json::from_str(&checked.record("local machine"))?;
    assert_eq!(record["target_machine"], "local machine");
    assert_eq!(
        record["task_directory"],
        local_text(&mapped.canonicalize()?)?
    );
    let first = store.begin_bound_task(&room_id, &task, None, &checked)?;
    assert_eq!(first.cli_dir, assistant.to_str().unwrap());
    let run = store.run_mut(&room_id, &first.run_id).unwrap();
    run.session_id = Some(uuid::Uuid::new_v4().to_string());
    // Simulate a stored release that used the mapped project as the process cwd.
    run.working_dir = checked.workspace.task_dir.clone();
    run.workspace.as_mut().unwrap().cli_dir.clear();
    assert!(store.finish_run(&room_id, &first.run_id, BotRunStatus::Succeeded, None));
    let mut store: BotStore = serde_json::from_slice(&serde_json::to_vec(&store)?)?;
    store.continue_task(&room_id, &task, "check again")?;
    let next = store.begin_bound_task(&room_id, &task, None, &checked)?;
    assert_eq!(next.cli_dir, first.cli_dir);
    assert!(!next.native.args.iter().any(|arg| arg == "resume"));
    let prompt = std::str::from_utf8(&next.native.input)?;
    assert!(prompt.contains("inspect") && prompt.contains("check again"));
    Ok(())
}
