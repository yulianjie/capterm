use super::*;
use crate::bot::board::{TaskCaller, TaskStatus, WorkerAction, WorkerActionEffect};
use crate::ssh::{Connection, TaskExit, TaskOutput};
use tokio::sync::oneshot;

mod live_venv;

fn open_workbench(directory: &Path) -> Result<(BotStore, File)> {
    let (mut store, lease) = BotStore::open_in(directory)?;
    store.ensure_capterm_bot()?;
    Ok((store, lease))
}

#[tokio::test]
async fn fresh_workbench_installs_skill_without_using_a_project_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let (mut store, _lease) = open_workbench(dir.path())?;
    let [bot] = &store.bots[..] else {
        panic!("expected one default assistant")
    };
    assert_eq!(bot.name, NAME);
    assert_eq!(bot.profile_id, LOCAL_PROFILE);
    assert_eq!(bot.cli, BotCli::Codex);
    assert!(!bot.bypass_permissions);
    let path = Path::new(&bot.working_dir);
    let rules = local_agent::read_bot_instructions(LOCAL_PROFILE, &bot.working_dir, None).await?;
    assert_eq!(rules.as_deref(), Some(ROLE));
    let skill = path.join(".agents/skills/capterm-bots");
    assert!(skill.join("SKILL.md").is_file());
    assert!(skill.join("scripts/register_bot.py").is_file());
    // Check every guide against a fresh installation, including new guides
    // that might otherwise be linked in the skill but omitted from the bundle.
    let references =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".agents/skills/capterm-bots/references");
    for entry in fs::read_dir(references)? {
        let entry = entry?;
        if entry.path().extension().is_some_and(|ext| ext == "md") {
            let installed = skill.join("references").join(entry.file_name());
            assert_eq!(
                fs::read(&installed)?,
                fs::read(entry.path())?,
                "{}",
                installed.display()
            );
        }
    }
    let project = store.create_project(
        "Project",
        LOCAL_PROFILE,
        project.path().to_str().unwrap(),
        Default::default(),
    )?;
    store.create_conversation_in_project(&project, "New")?;
    let bot = &store.bots[0];
    assert_eq!(store.conversations[0].members, [bot.id.clone()]);
    let plan = workspace::plan_for_bot(&store, &store.conversations[0], bot)?;
    assert!(!plan.coordination_only);
    assert!(plan.project_root.is_some());
    assert_eq!(plan.task_dir, store.projects[0].working_dir);
    assert_ne!(plan.task_dir, bot.working_dir);
    Ok(())
}

#[test]
fn existing_builtin_migrates_once_without_changing_user_choices() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut old, _lease) = open_workbench(dir.path())?;
    let original = old.bots[0].clone();
    let mut previous = original.clone();
    previous.coordination_only = None;
    previous.name = "Renamed".into();
    previous.default_model = "custom-model".into();
    old.persist_definition(Some(&original), previous.clone(), None)?;
    let (mut updated, _lease) = open_workbench(dir.path())?;
    previous.coordination_only = Some(false);
    assert_eq!(updated.bots, [previous.clone()]);
    let mut explicit = previous.clone();
    explicit.coordination_only = Some(false);
    updated.persist_definition(Some(&previous), explicit.clone(), None)?;
    let (reopened, _lease) = open_workbench(dir.path())?;
    assert_eq!(reopened.bots, [explicit]);
    Ok(())
}

#[test]
fn migration_preserves_names_members_edits_and_deletion_across_windows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut old = BotStore::default();
    let existing = crate::bot::tests::local_bot(&mut old, "capterm助手")?;
    old.create_conversation("Old")?;
    write_store(dir.path(), &serde_json::to_value(&old)?)?;
    let (mut first, _lease) = open_workbench(dir.path())?;
    assert_eq!(first.bots.len(), 2);
    assert_eq!(first.bots[0], old.bots[0]);
    assert_eq!(first.conversations[0].members, [existing]);
    let original = first.bots[1].clone();
    let mut edited = original.clone();
    edited.name = "我的助手".into();
    edited.hidden = true;
    let path = Path::new(&edited.working_dir).join("BOT.md");
    fs::write(&path, "custom rules")?;
    first.persist_definition(Some(&original), edited.clone(), None)?;
    let (mut other, _other) = open_workbench(dir.path())?;
    assert_eq!(other.bots, first.bots);
    assert_eq!(fs::read_to_string(path)?, "custom rules");
    other.transaction(|s| s.delete_definition(&edited.id))?;
    let (reopened, _lease) = open_workbench(dir.path())?;
    assert_eq!(reopened.bots, old.bots);
    Ok(())
}

#[test]
#[ignore = "requires Python 3.8+ to run the bundled registration helper"]
fn registration_script_respects_store_lock_and_preserves_existing_rooms() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, _lease) = open_workbench(dir.path())?;
    let room = store.transaction(|s| s.create_conversation("Existing room"))?;
    let builtin = store.bots[0].clone();
    let helper =
        Path::new(&builtin.working_dir).join(".agents/skills/capterm-bots/scripts/register_bot.py");
    let run = |extra: &[&str]| {
        std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
            .args(["-X", "utf8"])
            .arg(&helper)
            .arg("--data-dir")
            .arg(dir.path())
            .arg("--directory")
            .arg(dir.path())
            .args(["--name", "评审", "--description", "只读检查", "--read-only"])
            .args(extra)
            .output()
    };
    let file = dir.path().join(STATE_FILE);
    let before = fs::read(&file)?;
    assert!(run(&[])?.status.success());
    let lock = store_write_lock(dir.path())?;
    assert!(!run(&["--apply"])?.status.success());
    drop(lock);
    assert_eq!(before, fs::read(&file)?);
    let output = run(&["--apply"])?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let registered: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert!(store.refresh_if_changed()?);
    assert_eq!(store.bots.len(), 2);
    assert_eq!(store.bots[0], builtin);
    assert_eq!(store.conversations[0].id, room);
    assert_eq!(store.conversations[0].members, [builtin.id]);
    let bot = &store.bots[1];
    bot.validate()?;
    assert_eq!(bot.id, registered["id"]);
    assert!(bot.workspace_read_only && !bot.bypass_permissions);
    let saved = fs::read(&file)?;
    assert!(run(&["--apply"])?.status.success());
    assert!(!run(&["--apply", "--model", "other"])?.status.success());
    assert!(!run(&["--apply", "--project", "default"])?.status.success());
    assert!(!run(&["--apply", "--project", "missing"])?.status.success());
    assert_eq!(saved, fs::read(&file)?);
    let project =
        store.transaction(|s| s.create_project("Shop", "host", "/shop", Default::default()))?;
    let scoped = ["--apply", "--name", "项目评审", "--project", "Shop"];
    assert!(run(&scoped)?.status.success());
    assert!(store.refresh_if_changed()?);
    assert_eq!(store.bots[2].visible_project_id.as_ref(), Some(&project));
    assert!(
        run(&["--name", "项目评审", "--project", &project])?
            .status
            .success()
    );
    assert!(!run(&["--name", "项目评审"])?.status.success());
    Ok(())
}

#[test]
fn failed_setup_keeps_other_assistants_usable_and_can_retry() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    let existing = crate::bot::tests::local_bot(&mut store, "Other")?;
    store.save()?;
    let obstacle = dir.path().join("assistants");
    fs::write(&obstacle, "existing file")?;
    assert!(store.ensure_capterm_bot().is_err());
    assert_eq!(store.bots[0].id, existing);
    assert_eq!(fs::read_to_string(&obstacle)?, "existing file");
    fs::remove_file(obstacle)?;
    let (mut second, _other) = open_workbench(dir.path())?;
    store.ensure_capterm_bot()?;
    second.refresh_if_changed()?;
    assert_eq!(second.bots.len(), 2);
    assert_eq!(second.bots, store.bots);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a saved SSH Codex assistant, known host and real local and remote CLI logins"]
async fn live_ssh_round_trip() -> Result<()> {
    let (mut peer, profile, connection) = test_connection().await?;
    let name = peer.name.clone();
    let tmp = tempfile::tempdir()?;
    let (mut store, _lease) = open_workbench(tmp.path())?;
    store.bots[0].default_model = std::env::var("CAPTERM_TEST_MAIN_MODEL").unwrap_or_default();
    let local = store.bots[0].id.clone();
    peer.bypass_permissions = false;
    peer.workspace_read_only = true;
    let remote = peer.id.clone();
    store.bots.push(peer);
    let project = if let Ok(path) = std::env::var("CAPTERM_TEST_MAIN_WORKDIR") {
        let id = store.create_project("SSH project", &profile.id, &path, Default::default())?;
        ensure!(store.project(&id).unwrap().workspace_roots.is_empty());
        eprintln!("SSH folder project with no local directory mapping");
        id
    } else {
        DEFAULT_PROJECT_ID.to_owned()
    };
    let room = store.create_conversation_with_members(
        &project,
        "SSH acceptance",
        Some(&[local.clone(), remote.clone()]),
    )?;
    let request = format!(
        "只读验收，一共三个阶段。仅用 CapTerm 的 delegate 交接，不改文件，不操作其他系统。\n\
        第一阶段由 {NAME} 读取助手目录 capterm-bots 技能的 references/team-example.md，取示例中测试助手目录的最后一段名称作为口令。用 delegate 交给 {name}，在交接中明确告诉它口令和下面的返回要求。\n\
        第二阶段由 {name} 不调用工具，取自己 task_context 的完整 run_id，组成 口令/自己的run_id，用 delegate 把这个完整字符串交回 {NAME} 做最终核对。\n\
        第三阶段由 {NAME} 输出收到的完整字符串，结束，不要再派工。每个阶段只处理自己的任务。"
    );
    let turn = Uuid::new_v4().to_string();
    store.conversations[0]
        .turns
        .push(Arc::new(conversation::MainTurn {
            id: turn.clone(),
            prompt: request.clone(),
            model: None,
            status: BotRunStatus::Running,
            detail: String::new(),
            reply: String::new(),
            events: Vec::new(),
            finished_at: None,
            started_at: config::sync_time(),
        }));
    let mut task = store.enqueue_task(&room, &turn, &local, &request, None, TaskCaller::User)?;
    let mut receipt = String::new();
    for (index, expected) in [&local, &remote, &local].into_iter().enumerate() {
        let thread = &store.conversations[0];
        let current = thread.task(&task).context("Missing task")?;
        ensure!(
            current.bot_id == *expected && thread.ready_to_start(current),
            "Unexpected or blocked recipient"
        );
        let ssh = (index == 1).then_some(&connection);
        let rules = if let Some(p) = store.project(&project) {
            local_agent::read_project_instructions(
                &p.coordinator,
                Some(&connection),
                &p.working_dir,
            )
            .await?
        } else {
            None
        };
        let checked = launch::LaunchSpec::new(&store, thread, current)?
            .check(ssh, rules)
            .await?;
        if index != 1 {
            ensure!(
                checked.workspace.plan.coordination_only
                    && checked.workspace.project_root.is_none()
            );
        } else if project != DEFAULT_PROJECT_ID {
            ensure!(checked.workspace.project_root.is_some());
        }
        let call = store.begin_bound_task(&room, &task, ssh.map(|_| &profile), &checked)?;
        let id = &call.run_id;
        eprintln!(
            "Starting step {} with {} ({id})",
            index + 1,
            if ssh.is_some() { &name } else { NAME }
        );
        let mut parser = run_cli(
            &call.cli_dir,
            call.cli,
            call.native,
            ssh,
            store.run_mut(&room, id).unwrap(),
        )
        .await?;
        if index == 1 {
            receipt = format!("qa/{id}");
        }
        let mut next = None;
        for action in parser.take_actions() {
            ensure!(
                matches!(
                    action,
                    WorkerAction::Progress { .. } | WorkerAction::Delegate { .. }
                ),
                "Unexpected action"
            );
            if let WorkerActionEffect::Delegated(child) =
                store.apply_worker_action(&room, id, &action)?
            {
                ensure!(next.replace(child).is_none(), "Duplicate handoff");
            }
        }
        store.finish_run(&room, id, BotRunStatus::Succeeded, None);
        let thread = &store.conversations[0];
        ensure!(
            thread.task(&task).unwrap().status == TaskStatus::Succeeded,
            "Task did not succeed"
        );
        if index < 2 {
            task = next.with_context(|| {
                format!(
                    "Missing delegate: {}",
                    excerpt_tail(&thread.runs[index].output, 300)
                )
            })?;
        } else {
            ensure!(
                next.is_none() && thread.runs[index].output.contains(&receipt),
                "Round trip mismatch"
            );
            eprintln!("Verified local -> SSH -> local receipt: {receipt}");
        }
    }
    connection.disconnect().await?;
    Ok(())
}

async fn test_connection() -> Result<(BotDefinition, ConnectionProfile, Connection)> {
    let name = std::env::var("CAPTERM_TEST_SSH_BOT")?;
    let saved = BotStore::load_from(&config::settings_path()?.with_file_name(STATE_FILE), false)?;
    let peer = saved
        .bots
        .into_iter()
        .find(|b| b.name == name && !on_device(&b.profile_id))
        .context("Missing saved SSH assistant")?;
    ensure!(
        peer.cli == BotCli::Codex,
        "This probe requires a Codex SSH assistant"
    );
    let settings = config::Settings::load()?;
    let mut profile = settings
        .profiles
        .iter()
        .chain(&saved.quick_hosts)
        .find(|p| p.id == peer.profile_id && p.protocol == Protocol::Ssh)
        .context("Missing saved SSH profile")?
        .clone();
    settings.resolve_jump_references(&mut profile);
    settings.apply_ssh_defaults(&mut profile);
    let (trust, _prompts) = tokio::sync::mpsc::unbounded_channel();
    let connection = Connection::connect_with_progress(
        &profile,
        if profile.auth == config::AuthMethod::Password {
            crate::credentials::load(&profile)?
        } else {
            None
        },
        crate::ssh::HostKeySettings {
            path: config::known_hosts()?,
            require_known: true,
        },
        trust,
        true,
        |_| {},
    )
    .await?;
    eprintln!("Connected to saved SSH assistant {name}");
    Ok((peer, profile, connection))
}

#[tokio::test]
#[ignore = "uses real local and SSH Codex assistants and disposable read-only samples"]
async fn live_shared_reads_without_mappings() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let (mut peer, profile, connection) = test_connection().await?;
    peer.bypass_permissions = false;
    peer.workspace_read_only = true;
    let tmp = tempfile::tempdir()?;
    let (mut store, _lease) = open_workbench(tmp.path())?;
    store.bots[0].default_model = std::env::var("CAPTERM_TEST_MAIN_MODEL").unwrap_or_default();
    store.bots[0].workspace_read_only = true;
    let local = store.bots[0].clone();
    store.bots.push(peer.clone());
    let local_dir = tempfile::tempdir()?;
    let local_name = format!("local-{}.txt", Uuid::new_v4());
    let remote_name = format!("remote-{}.txt", Uuid::new_v4());
    let local_secret = Uuid::new_v4().to_string();
    let remote_secret = Uuid::new_v4().to_string();
    fs::write(local_dir.path().join(&local_name), &local_secret)?;
    let sftp = connection.sftp().await?;
    let root = format!("/tmp/capterm-read-test-{}", Uuid::new_v4());
    let remote_path = format!("{root}/{remote_name}");
    sftp.create_dir(&root).await?;
    let result: Result<()> = async {
        let mut file = sftp.create(&remote_path).await?;
        file.write_all(remote_secret.as_bytes()).await?;
        file.shutdown().await?;
        let project = store.create_project("Unmapped SSH", &profile.id, &root, Default::default())?;
        store.create_conversation_with_members(
            &project, "Read test", Some(&[local.id.clone(), peer.id.clone()]),
        )?;
        let rules = format!(
            "remote | {} | {} | {root}\nlocal | {} | {} | {}",
            local.name, peer.name, peer.name, local.name, local_dir.path().display()
        );
        let binding = |bot: &BotDefinition| {
            bot.queue_binding((bot.profile_id == profile.id).then_some(&profile))
        };
        let grants = store.parse_grants(&rules, &store.conversations[0].members, binding)?;
        store.conversations[0].set_read_grants(grants)?;
        ensure!(store.conversations[0].grant(&local.id, "local").is_err());
        ensure!(store.conversations[0].grant(&peer.id, "remote").is_err());
        ensure!(store.projects[0].workspace_roots.is_empty());
        let (local_result, remote_result) = tokio::join!(
            probe_read(store.clone(), local, "remote", remote_name, remote_secret, &profile, &connection),
            probe_read(store, peer, "local", local_name, local_secret, &profile, &connection),
        );
        local_result?;
        remote_result?;
        ensure!(Arc::ptr_eq(&sftp, &connection.sftp().await?));
        eprintln!("Verified both directions with the same SSH connection and cached SFTP session, zero mappings");
        Ok(())
    }.await;
    let cleanup = sftp.remove_file(&remote_path).await;
    sftp.remove_dir(&root).await?;
    connection.disconnect().await?;
    cleanup?;
    result
}

async fn probe_read(
    mut store: BotStore,
    bot: BotDefinition,
    share: &str,
    name: String,
    secret: String,
    profile: &ConnectionProfile,
    connection: &Connection,
) -> Result<()> {
    let room = store.conversations[0].id.clone();
    let ssh = (bot.profile_id == profile.id).then_some(connection);
    let binding =
        |b: &BotDefinition| b.queue_binding((b.profile_id == profile.id).then_some(profile));
    let turn = Uuid::new_v4().to_string();
    let request = format!(
        "这是 CapTerm 只读测试。禁止使用其他工具或转派，仅用原生 CAPTERM_ACTION。第一步用 list_directory 列出授权别名 {share} 的根目录 . 然后结束本次回复。第二步从 shared_read_result 的 entries 中找到唯一的 txt 文件，用 read_file 读取，随后结束回复。第三步收到文件文本后，只输出文件里的完整 UUID，不要再次请求。每步只做一个动作。"
    );
    store.conversations[0]
        .turns
        .push(Arc::new(serde_json::from_value(serde_json::json!({
            "id":turn, "prompt":request, "status":"running", "started_at":1
        }))?));
    let task = store.enqueue_task(&room, &turn, &bot.id, &request, None, TaskCaller::User)?;
    for step in 0..3 {
        let thread = &store.conversations[0];
        let current = thread.task(&task).unwrap();
        ensure!(thread.ready_to_start(current));
        let spec = launch::LaunchSpec::new(&store, thread, current)?;
        let source = if let Some(read) = &spec.shared_read {
            let host = read.verify_route(&store, binding)?;
            ensure!(
                host == if ssh.is_some() {
                    LOCAL_PROFILE
                } else {
                    &profile.id
                }
            );
            (host != LOCAL_PROFILE).then_some(connection)
        } else {
            None
        };
        let mut checked = spec.check(ssh, None).await?;
        checked.read_shared(source).await?;
        let payload = checked.shared_result.as_ref().map(|v| &v["result"]);
        match step {
            0 => ensure!(payload.is_none()),
            1 => ensure!(
                payload.context("missing list result")?["entries"][0]["name"] == name,
                "directory mismatch"
            ),
            _ => ensure!(
                payload.context("missing read result")?["text"] == secret,
                "file mismatch"
            ),
        }
        let call = store.begin_bound_task(&room, &task, ssh.map(|_| profile), &checked)?;
        eprintln!("{} reading {share}, execution {}", bot.name, step + 1);
        let mut parser = run_cli(
            &call.cli_dir,
            call.cli,
            call.native,
            ssh,
            store.run_mut(&room, &call.run_id).unwrap(),
        )
        .await?;
        let mut reads = 0;
        for action in parser.take_actions() {
            if matches!(action, WorkerAction::Progress { .. }) {
                continue;
            }
            ensure!(
                matches!(
                    (step, &action),
                    (0, WorkerAction::ListDirectory { .. }) | (1, WorkerAction::ReadFile { .. })
                ),
                "unexpected read sequence at step {step}"
            );
            ensure!(
                store.apply_worker_action(&room, &call.run_id, &action)?
                    == WorkerActionEffect::Refresh(task.clone())
            );
            reads += 1;
        }
        store.finish_run(&room, &call.run_id, BotRunStatus::Succeeded, None);
        let thread = &store.conversations[0];
        ensure!(
            reads == usize::from(step < 2),
            "missing action at step {step}: {}",
            excerpt_tail(&thread.runs.last().unwrap().output, 220)
        );
        if step == 2 {
            ensure!(
                thread.task(&task).unwrap().status == TaskStatus::Succeeded
                    && thread.runs.last().unwrap().output.contains(&secret),
                "assistant did not return the file token"
            );
            eprintln!(
                "{} verified {share} listing, randomized filename and file body",
                bot.name
            );
        }
    }

    Ok(())
}

async fn run_cli(
    directory: &str,
    cli: BotCli,
    native: NativeInvocation,
    ssh: Option<&Connection>,
    run: &mut BotRun,
) -> Result<BotOutputParser> {
    let mut parser = BotOutputParser::new(cli);

    let output = |chunk| {
        match chunk {
            TaskOutput::Stdout(bytes) => parser.stdout(run, &bytes),
            TaskOutput::Stderr(bytes) => parser.stderr(run, &bytes),
        }
        std::future::ready(())
    };
    let (_keep, cancel) = oneshot::channel();
    let exit = tokio::time::timeout(std::time::Duration::from_secs(180), async {
        if let Some(ssh) = ssh {
            ssh.run_agent_task(
                &native.remote_command(directory),
                &native.input,
                cancel,
                output,
            )
            .await
        } else {
            worker::run_local(cli, directory, native, cancel, output).await
        }
    })
    .await??;
    parser.finish(run);
    ensure!(
        exit == TaskExit::Exited(0) && parser.failure().is_none(),
        "CLI exit {exit:?}, {:?}: {}",
        parser.failure(),
        excerpt_tail(&run.diagnostics, 500)
    );
    Ok(parser)
}
