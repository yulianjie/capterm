use super::board::{ReportedStatus, TaskCaller, TaskStatus, WorkerAction, WorkerActionEffect};
use super::*;
use crate::credentials;

#[test]
fn history_usage_tracks_the_bytes_included_in_the_request() -> Result<()> {
    let mut store = BotStore::default();
    store.create_conversation("Context history")?;
    let room = &mut store.conversations[0];
    assert_eq!(room.worker_history_usage().used, 0);
    for index in 0..30 {
        room.turns.push(Arc::new(conversation::MainTurn {
            id: index.to_string(),
            prompt: format!("第 {index} 轮\n{}", "历史".repeat(300)),
            model: None,
            status: BotRunStatus::Succeeded,
            detail: String::new(),
            reply: "旧回复".repeat(240),
            started_at: 0,
            finished_at: None,
            events: Vec::new(),
        }));
    }
    let context = room.coordinator_context(None, conversation::FALLBACK_HISTORY_BYTES);
    assert!(context.len() <= conversation::FALLBACK_HISTORY_BYTES);
    assert!(context.contains("第 29 轮"));
    assert!(!context.contains("第 0 轮"));
    let (records, worker) = room.worker_history(None, None);
    assert_eq!(
        room.worker_history_usage().used,
        records
            .iter()
            .map(|(_, _, record)| record.len() + 1)
            .sum::<usize>()
    );
    assert!(worker.used > 0 && worker.used <= worker.budget);
    Ok(())
}

#[test]
fn legacy_conversations_keep_their_runtime_in_the_default_project() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(STATE_FILE);
    fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "default_coordinator": {"cli": "pi"},
            "conversations": [{
                "id": "legacy",
                "title": "Previous conversation",
                "coordinator": {"cli": "claude", "distribution": "Ubuntu"},
                "working_dir": "/legacy/project",
                "instructions": "Remember the project conventions.",
                "archived": true,
                "turns": [{"id":"previous", "prompt":"Previous prompt", "model":null,
                    "status":"succeeded", "reply":"Previous answer", "started_at":10}]
            }]
        }))?,
    )?;
    let store = BotStore::load_from(&path, true)?;
    assert_eq!(store.active_project_id, DEFAULT_PROJECT_ID);
    assert_eq!(store.default_coordinator.cli, Some(BotCli::Pi));
    let room = &store.conversations[0];
    assert_eq!(room.project_id, DEFAULT_PROJECT_ID);
    assert_eq!(room.working_dir, "/legacy/project");
    assert_eq!(room.coordinator.profile_id(), "wsl:Ubuntu");
    assert_eq!(room.coordinator.cli, Some(BotCli::Claude));
    assert_eq!(room.instructions, "Remember the project conventions.");
    assert_eq!(room.turns[0].reply, "Previous answer");
    assert!(room.archived);
    Ok(())
}

#[test]
fn new_conversations_snapshot_only_visible_assistants() -> Result<()> {
    let mut store = BotStore::default();
    let project = store.create_project("Project", "host", "/srv/project", Default::default())?;
    store.create_conversation("Existing room")?;

    let mut expected = Vec::new();
    for index in 0..18 {
        let mut bot = definition(BotCli::Codex);
        bot.name = format!("Assistant {index}");
        bot.hidden = index == 17;
        let id = store.save_definition(bot)?;
        if index != 17 {
            expected.push(id);
        }
    }

    store.create_conversation("New default room")?;
    store.create_conversation_in_project(&project, "New project room")?;
    assert!(store.conversations[0].members.is_empty());
    assert_eq!(store.conversations[1].members, expected);
    assert_eq!(store.conversations[2].members, expected);

    let mut bot = definition(BotCli::Codex);
    bot.name = "Added later".into();
    store.save_definition(bot)?;
    assert_eq!(store.conversations[1].members, expected);
    assert_eq!(store.conversations[2].members, expected);
    Ok(())
}

#[test]
fn project_visibility_round_trips_without_changing_another_windows_roster() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut editor, _lease) = BotStore::open_in(dir.path())?;
    let project = editor
        .transaction(|s| s.create_project("Shop", "server", "/srv/shop", Default::default()))?;
    let id = editor.persist_definition(None, definition(BotCli::Codex), None)?;
    let original = editor.bots[0].clone();
    assert!(
        serde_json::to_value(&original)?
            .get("visible_project_id")
            .is_none()
    );
    editor.transaction(|s| s.create_conversation("Old roster"))?;
    let (mut other, _other_lease) = BotStore::open_in(dir.path())?;
    let mut scoped = original.clone();
    scoped.visible_project_id = Some(project.clone());
    editor.persist_definition(Some(&original), scoped.clone(), None)?;
    // The other window selected this bot before the edit. Commit rechecks the
    // target project, even when the original selection is now entirely invalid.
    other.transaction(|s| {
        s.create_conversation_with_members(
            DEFAULT_PROJECT_ID,
            "Stale selection",
            Some(std::slice::from_ref(&id)),
        )
    })?;
    assert!(other.conversations[1].members.is_empty());
    assert_eq!(other.conversations[0].members, std::slice::from_ref(&id));
    assert_eq!(other.members(&other.conversations[0]).count(), 0);
    assert_eq!(other.visible_bots(&project).count(), 1);
    assert!(
        other
            .persist_definition(Some(&original), original.clone(), None)
            .is_err()
    );
    let (mut reopened, _lease) = BotStore::open_in(dir.path())?;
    assert_eq!(reopened.bots[0], scoped);
    reopened.persist_definition(Some(&scoped), original, None)?;
    assert_eq!(
        reopened
            .members(&reopened.conversations[0])
            .next()
            .unwrap()
            .id,
        id
    );
    assert!(reopened.conversations[1].members.is_empty());
    let mut invalid = definition(BotCli::Pi);
    invalid.visible_project_id = Some("missing".into());
    assert!(reopened.persist_definition(None, invalid, None).is_err());
    Ok(())
}

#[test]
fn project_visibility_uses_the_target_project_for_creation_copy_and_invitation() -> Result<()> {
    let mut store = BotStore::default();
    let shop = store.create_project("Shop", "host", "/shop", Default::default())?;
    let docs = store.create_project("Docs", "host", "/docs", Default::default())?;
    store.select_project(&docs)?;
    let global = local_bot(&mut store, "Global")?;
    let local = local_bot(&mut store, "Shop")?;
    let default = local_bot(&mut store, "Default")?;
    store.bots[1].visible_project_id = Some(shop.clone());
    store.bots[2].visible_project_id = Some(DEFAULT_PROJECT_ID.into());
    store.create_conversation_in_project(&shop, "Shop room")?;
    store.create_conversation_in_project(&docs, "Docs room")?;
    store.create_conversation("Default room")?;
    assert_eq!(store.conversations[0].members, [global.clone(), local]);
    assert_eq!(
        store.conversations[1].members,
        std::slice::from_ref(&global)
    );
    assert_eq!(store.conversations[2].members, [global.clone(), default]);
    assert!(store.conversations[1].invite(&store.bots[1]).is_err());
    store.bots[1].hidden = true;
    assert!(store.conversations[0].has_member(&store.bots[1]));
    assert_eq!(store.bots_in_project(&shop).count(), 2);
    assert_eq!(store.bots_in_project(&docs).count(), 1);
    assert_eq!(
        store.new_conversation_members(&shop, Some(&store.conversations[0].members)),
        [global]
    );
    Ok(())
}

#[test]
fn project_visibility_applies_to_explicit_mentions_broadcast_and_old_dms() -> Result<()> {
    let mut store = BotStore::default();
    let shop = store.create_project("Shop", "host", "/shop", Default::default())?;
    let global = local_bot(&mut store, "校对")?;
    let scoped = local_bot(&mut store, "校对助手")?;
    store.create_conversation("Group")?;
    store.create_conversation_in_project(&shop, "Shop")?;
    store.create_conversation("Private")?;
    store.conversations[2].direct_bot_id = Some(scoped.clone());
    store.conversations[2].members = vec![scoped.clone()];
    store.bots[1].visible_project_id = Some(shop);
    let room = &store.conversations[0];
    for prompt in [
        "@校对助手 复核",
        "@\"校对助手\" 复核",
        "@全体 @校对助手 复核",
    ] {
        assert!(store.addressed_message(room, prompt, None).is_err());
    }
    assert_eq!(
        store
            .addressed_message(room, "@全体 复核", None)?
            .assistants,
        [global]
    );
    assert_eq!(
        store
            .addressed_message(&store.conversations[1], "@校对助手 复核", None)?
            .assistants,
        [scoped]
    );
    assert!(
        store
            .addressed_message(&store.conversations[2], "复核", None)
            .is_err()
    );
    store.bots[0].visible_project_id = store.bots[1].visible_project_id.clone();
    assert!(
        store
            .addressed_message(&store.conversations[0], "@全体 复核", None)
            .is_err()
    );
    Ok(())
}

#[test]
fn conversation_model_preferences_survive_reload_and_follow_message_routing() -> Result<()> {
    use conversation::ModelRecipient;

    let dir = tempfile::tempdir()?;
    let (mut store, lease) = BotStore::open_in(dir.path())?;
    let reviewer = local_bot(&mut store, "校对")?;
    store.create_conversation("Group")?;
    store.create_conversation("Other group")?;
    store.create_conversation("Private")?;
    let assistant = ModelRecipient::Assistant(reviewer.clone());
    let room = &mut store.conversations[0];
    room.set_selected_model(&ModelRecipient::Coordinator, Some("main/model".into()))?;
    room.set_selected_model(&assistant, Some("review/model".into()))?;
    room.set_selected_model(
        &ModelRecipient::MultipleAssistants,
        Some("shared/model".into()),
    )?;
    let private = &mut store.conversations[2];
    private.direct_bot_id = Some(reviewer.clone());
    private.members = vec![reviewer];
    private.set_selected_model(&assistant, Some("private/model".into()))?;
    store.save()?;
    drop((store, lease));

    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    let routed_model = |store: &BotStore, room: usize, message: &str| {
        store
            .addressed_message(&store.conversations[room], message, None)
            .map(|addressed| addressed.model)
    };
    for (room, message, model) in [
        (0, "先想一个方案", Some("main/model")),
        (0, "[model=once/model] 写发布说明", Some("once/model")),
        (0, "现在检查方案", Some("main/model")),
        (0, "@校对 检查文案", Some("review/model")),
        (
            0,
            "@校对 使用模型 once/review 检查文案",
            Some("once/review"),
        ),
        (0, "@全体 复核", Some("shared/model")),
        (1, "先想一个方案", None),
        (1, "@校对 检查文案", None),
        (2, "检查文案", Some("private/model")),
    ] {
        assert_eq!(routed_model(&store, room, message)?.as_deref(), model);
    }

    store.transaction(|store| {
        store.conversations[0].set_selected_model(&ModelRecipient::Coordinator, None)
    })?;
    let (store, _lease) = BotStore::open_in(dir.path())?;
    assert_eq!(routed_model(&store, 0, "复核默认模型")?, None);
    assert_eq!(
        routed_model(&store, 0, "@校对 检查文案")?.as_deref(),
        Some("review/model")
    );
    Ok(())
}

#[test]
fn project_visibility_is_rechecked_for_queued_work_retries_and_delegation() -> Result<()> {
    let mut store = BotStore::default();
    let shop = store.create_project("Shop", "host", "/shop", Default::default())?;
    let room = store.create_conversation("Group")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let (failed, run) = start_local_task(&mut store, &room, &beta, "Try")?;
    store.finish_run(&room, &run.run_id, BotRunStatus::Failed, None);
    let turn = main_turn(&mut store, &room)?;
    let queued = store.enqueue_task(&room, &turn, &beta, "Queued", None, TaskCaller::User)?;
    let source = store.enqueue_task(&room, &turn, &alpha, "Plan", None, TaskCaller::User)?;
    store.bots[1].visible_project_id = Some(shop);
    assert!(
        store
            .enqueue_task(&room, &turn, &beta, "New", None, TaskCaller::Coordinator)
            .is_err()
    );
    assert!(store.reassign_task(&room, &source, &beta).is_err());
    assert!(store.retry_task(&room, &failed).is_err());
    assert!(store.begin_task(&room, &queued, None).is_err());
    assert!(workspace::plan(&store, &room, &queued).is_err());
    assert!(launch::queue_stamp(&store, &room, &store.bots[1], "stamp".into()).is_err());
    let run = store.begin_task(&room, &source, None)?;
    assert!(!String::from_utf8(run.native.input)?.contains("@Beta"));
    let action = delegate_action(&source, "@Beta", "Check");
    assert!(
        store
            .apply_worker_action(&room, &run.run_id, &action)
            .is_err()
    );
    assert_eq!(
        store.conversations[0].task(&failed).unwrap().status,
        TaskStatus::Failed
    );
    store.bots[1].visible_project_id = None;
    store.retry_task(&room, &failed)?;
    Ok(())
}

#[test]
fn copying_members_keeps_selection_order_and_creates_an_empty_conversation() -> Result<()> {
    let mut store = BotStore::default();
    let project = store.create_project("Project", "host", "/srv/project", Default::default())?;
    let first = store.save_definition(definition(BotCli::Codex))?;
    let hidden = store.save_definition(definition(BotCli::Claude))?;
    let last = store.save_definition(definition(BotCli::Pi))?;
    store.save_definition(definition(BotCli::OpenCode))?;
    let source = store.create_conversation_in_project(&project, "Source")?;
    let room = &mut store.conversations[0];
    room.members = vec![last.clone(), hidden.clone(), first.clone()];
    room.archived = true;
    room.pinned = true;
    room.instructions = "Source instructions".into();
    room.turns.push(serde_json::from_value(serde_json::json!({
        "id":"old", "prompt":"old message", "started_at":0, "status":"succeeded"
    }))?);
    store.bots[1].hidden = true;
    let selected =
        store.new_conversation_members(DEFAULT_PROJECT_ID, Some(&store.conversations[0].members));
    assert_eq!(selected, [last, first]);
    let id = store.create_conversation_with_members(&project, "Copy", Some(&selected))?;
    assert_ne!(source, id);
    let copy = &store.conversations[1];
    assert_eq!(copy.members, selected);
    assert_eq!(copy.project_id, project);
    assert_eq!(copy.working_dir, "/srv/project");
    assert!(!copy.archived && !copy.pinned);
    assert!(copy.instructions.is_empty());
    assert!(copy.turns.is_empty() && copy.tasks.is_empty() && copy.runs.is_empty());
    assert_eq!(store.conversations[0].members[1], hidden);
    assert_eq!(store.conversations[0].turns.len(), 1);
    Ok(())
}

#[test]
fn creating_a_room_rechecks_members_without_falling_back_to_all_visible_bots() -> Result<()> {
    let mut store = BotStore::default();
    let hidden = store.save_definition(definition(BotCli::Codex))?;
    let deleted = store.save_definition(definition(BotCli::Claude))?;
    store.save_definition(definition(BotCli::Pi))?;
    let selected = [hidden, deleted.clone()];
    store.bots[0].hidden = true;
    store.delete_definition(&deleted)?;
    assert!(
        store
            .new_conversation_members(DEFAULT_PROJECT_ID, Some(&[]))
            .is_empty()
    );
    store.create_conversation_with_members(DEFAULT_PROJECT_ID, "", Some(&selected))?;
    assert!(store.conversations[0].members.is_empty());
    assert_eq!(
        store
            .new_conversation_members(DEFAULT_PROJECT_ID, None)
            .len(),
        1
    );
    Ok(())
}

#[test]
fn projects_keep_fixed_folders_and_separate_coordinator_defaults() -> Result<()> {
    let mut store = BotStore::default();
    let remote = store.create_project(
        "",
        "production",
        "/srv/My app/",
        CoordinatorChoice::default(),
    )?;
    let wsl = store.create_project(
        "Linux",
        "wsl:Ubuntu",
        "/srv/My app",
        CoordinatorChoice::default(),
    )?;
    assert_eq!(store.project(&remote).unwrap().name, "My app");
    assert!(
        store
            .create_project(
                "Duplicate",
                "production",
                "/srv//My app/.",
                CoordinatorChoice::default()
            )
            .is_err()
    );
    assert!(
        store
            .create_project(
                "Invalid",
                "production",
                "relative/path",
                CoordinatorChoice::default()
            )
            .is_err()
    );
    assert!(store.select_project("missing").is_err());
    store.select_project(&remote)?;
    store.choose_project_coordinator(
        &remote,
        CoordinatorChoice {
            cli: Some(BotCli::Pi),
            executable: "/opt/bin/pi".into(),
            ..Default::default()
        },
    )?;

    let remote_room = store.create_conversation_in_project(&remote, "Remote room")?;
    let wsl_room = store.create_conversation_in_project(&wsl, "Linux room")?;
    store.create_conversation("Legacy room")?;
    assert_eq!(store.conversations[0].id, remote_room);
    assert_eq!(store.conversations[0].coordinator.cli, Some(BotCli::Pi));
    assert_eq!(store.conversations[1].id, wsl_room);
    assert_eq!(
        store.conversations[1].coordinator.profile_id(),
        "wsl:Ubuntu"
    );
    assert_eq!(store.conversations[2].project_id, DEFAULT_PROJECT_ID);
    assert!(store.conversations[2].working_dir.is_empty());

    store.choose_coordinator(
        Some(&remote_room),
        CoordinatorChoice {
            cli: Some(BotCli::Claude),
            distribution: Some("Debian".into()),
            ..Default::default()
        },
    )?;
    assert!(
        store
            .configure_conversation(&remote_room, String::new(), "/srv/another".into())
            .is_err()
    );
    store.configure_conversation(
        &remote_room,
        "Project instructions".into(),
        "/srv/My app".into(),
    )?;
    let restored: BotStore = serde_json::from_slice(&serde_json::to_vec(&store)?)?;
    assert_eq!(restored.active_project_id, remote);
    assert_eq!(restored.project(&remote).unwrap().profile_id, "production");
    assert_eq!(
        restored.project(&remote).unwrap().coordinator.cli,
        Some(BotCli::Pi)
    );
    assert_eq!(restored.conversations[0].project_id, remote);
    assert_eq!(restored.conversations[0].working_dir, "/srv/My app");
    assert_eq!(
        restored.conversations[0].coordinator.cli,
        Some(BotCli::Claude)
    );
    assert!(restored.conversations[0].coordinator.distribution.is_none());
    assert_eq!(
        restored.conversations[0].instructions,
        "Project instructions"
    );
    assert_eq!(restored.conversations[1].project_id, wsl);
    assert_eq!(restored.default_coordinator, CoordinatorChoice::default());
    Ok(())
}

#[test]
fn local_project_validates_its_folder_and_deduplicates_canonical_paths() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let folder = temp.path().join("Project Folder");
    fs::create_dir(&folder)?;
    let mut store = BotStore::default();
    let id = store.create_project(
        "",
        LOCAL_PROFILE,
        folder.to_str().unwrap(),
        CoordinatorChoice::default(),
    )?;
    assert_eq!(store.project(&id).unwrap().name, "Project Folder");
    let duplicate = folder.join(".");
    assert!(
        store
            .create_project(
                "Duplicate",
                LOCAL_PROFILE,
                duplicate.to_str().unwrap(),
                CoordinatorChoice::default()
            )
            .is_err()
    );
    #[cfg(windows)]
    {
        let lower = config::display_path(&store.project(&id).unwrap().working_dir).to_lowercase();
        assert!(same_project_directory(
            LOCAL_PROFILE,
            &lower,
            &store.project(&id).unwrap().working_dir
        ));
        assert!(
            store
                .create_project(
                    "Duplicate",
                    LOCAL_PROFILE,
                    &lower,
                    CoordinatorChoice::default()
                )
                .is_err()
        );
    }
    let missing = temp.path().join("missing");
    assert!(
        store
            .create_project(
                "Missing",
                LOCAL_PROFILE,
                missing.to_str().unwrap(),
                CoordinatorChoice::default()
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn coordinator_selection_is_per_conversation_and_seeds_new_rooms() -> Result<()> {
    let mut store = BotStore::default();
    let old = store.create_conversation("first")?;
    let wsl = CoordinatorChoice {
        cli: Some(BotCli::Claude),
        distribution: Some("Ubuntu".into()),
        executable: "/opt/claude".into(),
        bypass_permissions: false,
    };
    store.choose_coordinator(None, wsl.clone())?;
    let new = store.create_conversation("second")?;
    assert_eq!(
        store.conversations[0].coordinator,
        CoordinatorChoice::default()
    );
    assert_eq!(store.conversations[1].coordinator, wsl);
    let native = CoordinatorChoice {
        cli: Some(BotCli::Pi),
        ..Default::default()
    };
    store.choose_coordinator(Some(&old), native.clone())?;
    let saved: BotStore = serde_json::from_str(&serde_json::to_string(&store)?)?;
    assert_eq!(saved.conversations[0].coordinator, native);
    assert_eq!(saved.conversations[1].id, new);
    assert_eq!(saved.conversations[1].coordinator, wsl);
    assert_eq!(saved.default_coordinator, native);
    let legacy: BotStore = serde_json::from_value(
        serde_json::json!({"conversations":[{"id":"legacy","title":"old"}]}),
    )?;
    assert_eq!(
        legacy.conversations[0].coordinator,
        CoordinatorChoice::default()
    );
    let mut a = definition(BotCli::Claude);
    a.profile_id = "wsl:Ubuntu".into();
    let ubuntu = a.binding_scope(None)?;
    a.profile_id = "wsl:Debian".into();
    assert_ne!(ubuntu, a.binding_scope(None)?);
    a.profile_id = LOCAL_PROFILE.into();
    assert_ne!(ubuntu, a.binding_scope(None)?);
    Ok(())
}

#[test]
fn conversation_settings_round_trip_and_default_for_older_data() -> Result<()> {
    let mut store = BotStore::default();
    let id = store.create_conversation("one")?;
    store.create_conversation("two")?;
    let directory = std::env::temp_dir().to_string_lossy().into_owned();
    store.configure_conversation(&id, "First line\nSecond line".into(), directory.clone())?;
    let restored: BotStore = serde_json::from_str(&serde_json::to_string(&store)?)?;
    assert_eq!(
        restored.conversations[0].instructions,
        "First line\nSecond line"
    );
    assert_eq!(restored.conversations[0].working_dir, directory);
    assert!(restored.conversations[1].instructions.is_empty());
    assert!(restored.conversations[1].working_dir.is_empty());
    let old: BotStore = serde_json::from_value(
        serde_json::json!({"conversations": [{"id": "old", "title": "old"}]}),
    )?;
    assert!(old.conversations[0].instructions.is_empty());
    assert!(old.conversations[0].working_dir.is_empty());
    assert!(
        store
            .configure_conversation(&id, "bad\0value".into(), directory.clone())
            .is_err()
    );
    assert!(
        store
            .configure_conversation(&id, String::new(), "x".repeat(4097))
            .is_err()
    );
    store.choose_coordinator(
        Some(&id),
        CoordinatorChoice {
            cli: Some(BotCli::Claude),
            ..Default::default()
        },
    )?;
    assert_eq!(store.conversations[0].working_dir, directory);
    store.choose_coordinator(
        Some(&id),
        CoordinatorChoice {
            cli: Some(BotCli::Claude),
            distribution: Some("Ubuntu".into()),
            ..Default::default()
        },
    )?;
    assert!(store.conversations[0].working_dir.is_empty());
    store.configure_conversation(&id, String::new(), "/home/example".into())?;
    store.choose_coordinator(
        Some(&id),
        CoordinatorChoice {
            cli: Some(BotCli::Codex),
            distribution: Some("Ubuntu".into()),
            ..Default::default()
        },
    )?;
    assert_eq!(store.conversations[0].working_dir, "/home/example");
    store.choose_coordinator(
        Some(&id),
        CoordinatorChoice {
            cli: Some(BotCli::Codex),
            distribution: Some("Debian".into()),
            ..Default::default()
        },
    )?;
    assert!(store.conversations[0].working_dir.is_empty());
    Ok(())
}

#[test]
fn replacing_a_removed_ssh_profile_updates_bots_and_project_mappings() -> Result<()> {
    let old = "old-profile";
    let replacement = ConnectionProfile {
        id: "ssh-config:machine".into(),
        name: "machine".into(),
        ..profile()
    };
    let mut store = BotStore::default();
    let project = store.create_project("Project", old, "/srv/project", Default::default())?;
    store.projects[0]
        .workspace_roots
        .insert(old.into(), "/srv/project".into());
    let mut bot = definition(BotCli::Codex);
    bot.profile_id = old.into();
    store.save_definition(bot)?;

    assert!(store.replace_profile(old, &replacement));
    assert_eq!(store.bots[0].profile_id, replacement.id);
    assert_eq!(store.projects[0].profile_id, replacement.id);
    assert!(store.projects[0].workspace_roots.is_empty());
    assert!(!store.replace_profile(old, &replacement));
    assert_eq!(project, store.projects[0].id);
    Ok(())
}

#[test]
fn opening_a_project_repairs_an_orphaned_profile_from_its_root_mapping() -> Result<()> {
    let old = "old-profile";
    let replacement = ConnectionProfile {
        id: "ssh-config:machine".into(),
        name: "machine".into(),
        ..profile()
    };
    let mut store = BotStore::default();
    let project = store.create_project(
        "Project",
        &replacement.id,
        "/srv/project",
        Default::default(),
    )?;
    store.projects[0]
        .workspace_roots
        .insert(old.into(), "/srv/project".into());
    let mut bot = definition(BotCli::Codex);
    bot.profile_id = old.into();
    bot.visible_project_id = Some(project);
    store.save_definition(bot)?;

    let repaired = store.repair_orphaned_profiles(std::slice::from_ref(&replacement));
    assert_eq!(repaired, [(old.into(), replacement.id.clone())]);
    assert_eq!(store.bots[0].profile_id, replacement.id);
    assert!(store.projects[0].workspace_roots.is_empty());
    Ok(())
}

#[test]
fn endpoint_matching_allows_a_new_profile_id_for_the_same_machine() {
    let first = profile();
    let mut second = first.clone();
    second.id = "new-profile".into();
    assert!(credentials::same_endpoint(&first, &second));
    second.user = "another-user".into();
    assert!(!credentials::same_endpoint(&first, &second));
}

fn profile() -> ConnectionProfile {
    ConnectionProfile {
        id: "remote".into(),
        name: "Remote".into(),
        protocol: Protocol::Ssh,
        host: "dev.example.test".into(),
        user: "user".into(),
        port: 22,
        auth: Default::default(),
        identity_files: Vec::new(),
        jumps: Vec::new(),
        source: None,
        group: String::new(),
        ssh: Default::default(),
    }
}

fn definition(cli: BotCli) -> BotDefinition {
    BotDefinition {
        avatar: None,
        id: String::new(),
        name: cli.label().into(),
        role: String::new(),
        color: String::new(),
        hidden: false,
        visible_project_id: None,
        description: String::new(),
        default_model: String::new(),
        profile_id: profile().id,
        working_dir: "~/dev box's $HOME".into(),
        coordination_only: None,
        workspace_mode: Default::default(),
        project_subdirectory: String::new(),
        workspace_read_only: false,
        cli,
        executable: String::new(),
        bypass_permissions: false,
    }
}

#[test]
fn quotes_remote_paths_and_sends_user_input_only_to_stdin() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let mut bot = definition(BotCli::Codex);
    bot.executable = "/opt/CLI's/$(printf fake)".into();
    let id = store.save_definition(bot)?;
    let prompt = "--resume\n$(printf 'prompt is data')";
    let invocation = store.begin_run_on_profile(&room, &id, prompt, &profile())?;

    let run = &store.conversations[0].runs[0];
    assert_eq!(invocation.native.input, prompt.as_bytes());
    assert_eq!(
        invocation.native.remote_command(&run.working_dir),
        "CDPATH= cd \"${HOME:?}\"/'dev box'\\''s $HOME' && PATH='/opt/CLI'\\''s':\"${PATH:-/usr/bin:/bin}\" && export PATH && exec '/opt/CLI'\\''s/$(printf fake)' 'exec' '--json' '--color' 'never' '--skip-git-repo-check' '-'"
    );
    assert_eq!(shell_path("-", true), "'./-'");
    assert_eq!(store.conversations[0].title, "--resume");
    assert_eq!(run.target, "user@dev.example.test:22");
    assert_eq!(run.working_dir, "~/dev box's $HOME");
    Ok(())
}

#[test]
fn keeps_separate_native_sessions_and_passes_history_between_bots() -> Result<()> {
    const CODEX_SESSION: &str = "0199a213-81c0-7800-8aa1-bbab2a035a53";
    const CLAUDE_SESSION: &str = "3199a213-81c0-4800-8aa1-bbab2a035a55";

    let mut store = BotStore::default();
    let room = store.create_conversation("Shared")?;
    let codex = store.save_definition(definition(BotCli::Codex))?;
    let claude = store.save_definition(definition(BotCli::Claude))?;
    let profile = profile();

    let first = store.begin_run_on_profile(&room, &codex, "First task", &profile)?;
    assert!(
        store
            .begin_run_on_profile(&room, &codex, "another", &profile)
            .is_err()
    );
    let run = store.run_mut(&room, &first.run_id).unwrap();
    let mut parser = BotOutputParser::new(first.cli);
    parser.stdout(
        run,
        format!("{{\"type\":\"thread.started\",\"thread_id\":\"{CODEX_SESSION}\"}}\n").as_bytes(),
    );
    let reply =
        br#"{"type":"item.completed","item":{"type":"agent_message","text":"First reply"}}"#;
    parser.stdout(run, &reply[..13]);
    parser.stdout(run, &reply[13..]);
    parser.stdout(run, b"\n");
    assert_eq!(run.output, "First reply");
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));

    let second = store.begin_run_on_profile(&room, &claude, "Second task", &profile)?;
    assert!(
        !second
            .native
            .remote_command("~/dev box's $HOME")
            .contains("--resume")
    );
    let input = String::from_utf8(second.native.input)?;
    assert!(input.contains("First task") && input.contains("First reply"));
    assert!(input.ends_with("Second task"));

    let run = store.run_mut(&room, &second.run_id).unwrap();
    let mut parser = BotOutputParser::new(second.cli);
    parser.stdout(
        run,
        format!(
            "{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"{CLAUDE_SESSION}\"}}\n"
        )
        .as_bytes(),
    );
    parser.stdout(run, b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Second reply\"}]}}\n");
    parser.stdout(
        run,
        br#"{"type":"result","is_error":false,"result":"Second reply"}"#,
    );
    parser.finish(run);
    assert_eq!(run.output, "Second reply");
    assert!(store.finish_run(&room, &second.run_id, BotRunStatus::Succeeded, None));

    let codex_followup = store.begin_run_on_profile(&room, &codex, "Codex follow-up", &profile)?;
    assert!(
        codex_followup
            .native
            .remote_command("~/dev box's $HOME")
            .ends_with(&format!("'resume' '{CODEX_SESSION}' '-'"))
    );
    let input = String::from_utf8(codex_followup.native.input)?;
    assert!(input.contains("Second reply") && !input.contains("First reply"));

    // Another bot can work concurrently in the same room, with its own session.
    let claude_followup =
        store.begin_run_on_profile(&room, &claude, "Claude follow-up", &profile)?;
    assert!(
        claude_followup
            .native
            .remote_command("~/dev box's $HOME")
            .ends_with(&format!("'--resume' '{CLAUDE_SESSION}'"))
    );

    // Editing a saved profile in place must not reuse a native session on the wrong host.
    assert!(store.finish_run(&room, &codex_followup.run_id, BotRunStatus::Succeeded, None));
    store
        .run_mut(&room, &codex_followup.run_id)
        .unwrap()
        .session_id = Some(CODEX_SESSION.into());
    let mut changed = profile;
    changed.host = "other.example.test".into();
    let reopened = store.begin_run_on_profile(&room, &codex, "Changed machine", &changed)?;
    assert!(
        !reopened
            .native
            .remote_command("~/dev box's $HOME")
            .contains("resume")
    );
    assert!(String::from_utf8(reopened.native.input)?.contains("Second reply"));
    Ok(())
}

#[test]
fn loads_previous_state_without_restarting_interrupted_run() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("persisted")?;
    let id = store.save_definition(definition(BotCli::Codex))?;
    let active = store.begin_run_on_profile(&room, &id, "still running", &profile())?;
    store.run_mut(&room, &active.run_id).unwrap().output = "partial answer".into();
    let mut command = BotActivity::observed(ActivityKind::Command, "unfinished command".into());
    command.running = Some(true);
    command.source_id = Some("old-source".into());
    store
        .run_mut(&room, &active.run_id)
        .unwrap()
        .activity
        .push(command);
    store.conversations[0]
        .turns
        .push(Arc::new(conversation::MainTurn {
            id: "main-running".to_owned(),
            prompt: "still running".to_owned(),
            model: None,
            status: BotRunStatus::Running,
            detail: String::new(),
            reply: String::new(),
            events: Vec::new(),
            finished_at: None,
            started_at: config::sync_time(),
        }));

    let dir = tempfile::tempdir()?;
    let path = dir.path().join(STATE_FILE);
    serde_json::to_writer(File::create(&path)?, &store)?;
    let (mut loaded, _lease) = BotStore::open_in(dir.path())?;
    let run = loaded.run_mut(&room, &active.run_id).unwrap();
    assert_eq!(run.status, BotRunStatus::Interrupted);
    assert!(run.detail.is_some());
    assert_eq!(run.output, "partial answer");
    assert_eq!(run.activity[0].running, Some(false));
    assert_eq!(run.activity[0].source_id, None);
    assert_eq!(run.activity[0].duration_seconds, None);
    assert_eq!(run.finished_at, None);
    assert_eq!(
        loaded.conversations[0].turns[0].status,
        BotRunStatus::Interrupted
    );
    assert!(!loaded.conversations[0].turns[0].detail.is_empty());
    let (mut another, _another_lease) = BotStore::open_in(dir.path())?;
    assert_eq!(
        another.run_mut(&room, &active.run_id).unwrap().status,
        BotRunStatus::Interrupted
    );
    assert_eq!(
        another.run_mut(&room, &active.run_id).unwrap().activity[0].running,
        Some(false)
    );
    assert_eq!(
        another.conversations[0].turns[0].status,
        BotRunStatus::Interrupted
    );

    let next = loaded.begin_run_on_profile(&room, &id, "continue", &profile())?;
    assert!(
        !next
            .native
            .remote_command("~/dev box's $HOME")
            .contains("resume")
    );
    assert!(String::from_utf8(next.native.input)?.contains("partial answer"));
    Ok(())
}

#[test]
fn multiple_windows_merge_and_protect_concurrent_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut first, first_lease) = BotStore::open_in(dir.path())?;
    let (mut second, second_lease) = BotStore::open_in(dir.path())?;
    first.transaction(|store| {
        store.create_conversation("First")?;
        Ok(())
    })?;
    second.transaction(|store| {
        store.create_conversation("Second")?;
        Ok(())
    })?;
    let (mut third, third_lease) = BotStore::open_in(dir.path())?;
    assert_eq!(third.conversations.len(), 2);
    let room = third.conversations[0].id.clone();
    first.transaction(|store| {
        store
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .unwrap()
            .title = "first edit".into();
        Ok(())
    })?;
    third.conversations[0].title = "conflicting edit".into();
    assert!(third.save().is_err());
    drop((first_lease, second_lease, third_lease));
    let (saved, _) = BotStore::open_in(dir.path())?;
    assert_eq!(
        saved
            .conversations
            .iter()
            .find(|r| r.id == room)
            .unwrap()
            .title,
        "first edit"
    );
    Ok(())
}

#[test]
fn delayed_background_refresh_cannot_overwrite_a_new_transaction() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    store.create_conversation("Original")?;
    store.save()?;
    let (mut other, _lease2) = BotStore::open_in(dir.path())?;
    other.create_conversation("Other window")?;
    other.save()?;
    let refresh = store.clone().refresh_snapshot()?.unwrap();
    store.transaction(|next| {
        next.conversations[0].title = "Newer edit".into();
        Ok(())
    })?;
    assert!(!store.accept_refresh(refresh));
    assert_eq!(store.conversations[0].title, "Newer edit");
    assert_eq!(store.conversations.len(), 2);
    let refresh = other.clone().refresh_snapshot()?.unwrap();
    assert!(other.accept_refresh(refresh));
    assert_eq!(other.conversations[0].title, "Newer edit");
    Ok(())
}

#[test]
fn background_checkpoint_keeps_new_output_and_concurrent_window_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    let bot = local_bot(&mut store, "Runner")?;
    let room = store.create_conversation("Work")?;
    let (_, run) = start_local_task(&mut store, &room, &bot, "Check")?;
    store.save()?;
    let (mut other, _lease2) = BotStore::open_in(dir.path())?;
    other.transaction(|next| {
        next.conversations[0].title = "Renamed".into();
        next.create_conversation("Second window")
    })?;

    store.run_mut(&room, &run.run_id).unwrap().output = "before".into();
    // Hold the writer lock to guarantee that the checkpoint cannot have
    // completed when the next chunk reaches the UI.
    let lock = store_write_lock(dir.path())?;
    let job = store.start_checkpoint(runtime.handle())?;
    assert!(!job.is_finished());
    assert!(store.start_checkpoint(runtime.handle()).is_err());
    store
        .run_mut(&room, &run.run_id)
        .unwrap()
        .output
        .push_str(" after");
    drop(lock);
    runtime.block_on(job)??;
    assert!(store.finish_checkpoint());
    assert!(!store.finish_checkpoint());
    assert_eq!(
        store.run_mut(&room, &run.run_id).unwrap().output,
        "before after"
    );
    let mut disk = BotStore::load_from(&dir.path().join(STATE_FILE), false)?;
    assert_eq!(disk.run_mut(&room, &run.run_id).unwrap().output, "before");
    store.save()?;
    assert_eq!(store.conversations.len(), 2);
    assert_eq!(store.conversations[0].title, "Renamed");
    other.refresh_if_changed()?;
    assert_eq!(
        other.run_mut(&room, &run.run_id).unwrap().output,
        "before after"
    );
    Ok(())
}

#[test]
fn staged_transaction_and_close_flush_wait_for_previous_checkpoint() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    store.create_conversation("Original")?;
    store.save()?;
    store.conversations[0].title = "First".into();
    let job = store.start_checkpoint(runtime.handle())?;
    let mut staged = store.clone();
    staged.conversations[0].title = "Second".into();
    staged.save()?;
    runtime.block_on(job)??;
    assert!(!staged.finish_checkpoint());
    staged.conversations[0].title = "Third".into();
    let job = staged.start_checkpoint(runtime.handle())?;
    staged.conversations[0].title = "Final".into();
    staged.save()?;
    runtime.block_on(job)??;
    let disk = BotStore::load_from(&dir.path().join(STATE_FILE), false)?;
    assert_eq!(disk.conversations[0].title, "Final");
    Ok(())
}

#[test]
fn failed_checkpoint_does_not_advance_the_merge_base() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    store.create_conversation("Original")?;
    store.save()?;
    let (mut other, _lease2) = BotStore::open_in(dir.path())?;
    other.conversations[0].title = "Remote".into();
    other.save()?;
    store.conversations[0].title = "Local".into();
    assert!(
        runtime
            .block_on(store.start_checkpoint(runtime.handle())?)?
            .is_err()
    );
    assert!(store.finish_checkpoint());
    assert!(store.save().is_err());
    assert_eq!(store.conversations[0].title, "Local");
    let disk = BotStore::load_from(&dir.path().join(STATE_FILE), false)?;
    assert_eq!(disk.conversations[0].title, "Remote");
    Ok(())
}

#[test]
fn editing_bot_during_a_task_conflict_preserves_both_copies_of_the_run() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut editor, _lease) = BotStore::open_in(dir.path())?;
    let id = local_bot(&mut editor, "Runner")?;
    let room = editor.create_conversation("Work")?;
    let (_, active) = start_local_task(&mut editor, &room, &id, "Check")?;
    editor.save()?;
    let (mut other, _other_lease) = BotStore::open_in(dir.path())?;
    editor.run_mut(&room, &active.run_id).unwrap().output = "pending output".into();
    other.run_mut(&room, &active.run_id).unwrap().output = "saved output".into();
    other.save()?;
    assert!(editor.save().is_err());

    let original = editor.bots[0].clone();
    let mut edited = original.clone();
    edited.name = "Updated".into();
    edited.role = "Reviewer".into();
    edited.description = "Check changes".into();
    edited.cli = BotCli::Pi;
    edited.executable = "/opt/bin/pi".into();
    edited.default_model = "test/model".into();
    edited.working_dir = "/workspace".into();
    edited.bypass_permissions = true;
    let saved_id = editor.persist_definition(Some(&original), edited.clone(), None)?;
    assert_eq!(saved_id, id);
    assert_eq!(editor.bots[0], edited);
    assert_eq!(
        editor.run_mut(&room, &active.run_id).unwrap().output,
        "pending output"
    );
    assert!(
        editor.save().is_err(),
        "the task conflict must still be detected"
    );

    let (mut reopened, _reopened_lease) = BotStore::open_in(dir.path())?;
    assert_eq!(reopened.bots.len(), 1);
    assert_eq!(reopened.bots[0], edited);
    let run = reopened.run_mut(&room, &active.run_id).unwrap();
    assert_eq!(run.output, "saved output");
    assert_eq!(run.bot_name, "Runner");
    assert!(run.status.is_running());
    Ok(())
}

#[test]
fn assistant_edit_survives_later_checkpoints_and_refreshes_other_windows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut editor, _lease) = BotStore::open_in(dir.path())?;
    let id = editor.persist_definition(None, definition(BotCli::Codex), Some(profile()))?;
    let original = editor.bots[0].clone();
    let (mut other, _other_lease) = BotStore::open_in(dir.path())?;
    other.transaction(|store| store.create_conversation("Another room"))?;
    let mut changed = original.clone();
    changed.profile_id = LOCAL_PROFILE.into();
    changed.working_dir = dir.path().to_string_lossy().into_owned();
    changed.name = "Local".into();
    editor.persist_definition(Some(&original), changed.clone(), None)?;
    assert!(editor.quick_hosts.is_empty());
    assert!(editor.refresh_if_changed()?);
    assert_eq!(editor.conversations[0].members, std::slice::from_ref(&id));
    assert!(other.refresh_if_changed()?);
    assert_eq!(other.bots, [changed.clone()]);
    assert!(other.quick_hosts.is_empty());

    let room = other.conversations[0].id.clone();
    let (_, run) = start_local_task(&mut other, &room, &id, "Check")?;
    other.save()?;
    let mut updated = changed.clone();
    updated.default_model = "test/updated".into();
    editor.persist_definition(Some(&changed), updated.clone(), None)?;
    other.run_mut(&room, &run.run_id).unwrap().output = "new output".into();
    other.save()?;
    editor.save()?;
    let (mut reopened, _lease) = BotStore::open_in(dir.path())?;
    assert_eq!(reopened.bots, [updated]);
    assert_eq!(
        reopened.run_mut(&room, &run.run_id).unwrap().output,
        "new output"
    );
    Ok(())
}

#[test]
fn stale_or_invalid_assistant_edits_leave_the_saved_configuration_intact() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut editor, _lease) = BotStore::open_in(dir.path())?;
    let id = editor.persist_definition(None, definition(BotCli::Pi), Some(profile()))?;
    let original = editor.bots[0].clone();
    let mut invalid = original.clone();
    invalid.default_model = "invalid model".into();
    assert!(
        editor
            .persist_definition(Some(&original), invalid, None)
            .is_err()
    );
    assert_eq!(editor.bots[0], original);

    let (mut other, _other_lease) = BotStore::open_in(dir.path())?;
    let mut updated = original.clone();
    updated.name = "Already saved".into();
    other.persist_definition(Some(&original), updated.clone(), None)?;
    // A running task can keep the editor from refreshing the full store.
    let mut stale = original.clone();
    stale.name = "Stale form".into();
    assert!(
        editor
            .persist_definition(Some(&original), stale.clone(), None)
            .is_err()
    );
    assert_eq!(editor.bots[0], updated);
    assert_eq!(editor.quick_hosts[0].id, original.profile_id);
    let mut retry = updated.clone();
    retry.role = "Reviewer".into();
    editor.persist_definition(Some(&updated), retry, None)?;
    other.transaction(|store| store.delete_definition(&id))?;
    assert!(
        editor
            .persist_definition(Some(&original), stale, None)
            .is_err()
    );
    assert!(editor.bots.is_empty());
    let (reopened, _lease) = BotStore::open_in(dir.path())?;
    assert!(reopened.bots.is_empty() && reopened.quick_hosts.is_empty());
    Ok(())
}

#[test]
fn same_bot_in_two_windows_resumes_only_the_matching_task_session() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut first, _first_lease) = BotStore::open_in(dir.path())?;
    let bot = local_bot(&mut first, "Runner")?;
    let a = first.create_conversation("First")?;
    let b = first.create_conversation("Second")?;
    first.save()?;
    let (mut second, _second_lease) = BotStore::open_in(dir.path())?;
    let (task_a, left) = first.transaction(|store| start_local_task(store, &a, &bot, "Left"))?;
    let (task_b, right) = second.transaction(|store| start_local_task(store, &b, &bot, "Right"))?;
    let session_a = Uuid::new_v4().to_string();
    let session_b = Uuid::new_v4().to_string();
    for (store, room, run, session) in [
        (&mut first, &a, &left.run_id, &session_a),
        (&mut second, &b, &right.run_id, &session_b),
    ] {
        let entry = store.run_mut(room, run).unwrap();
        entry.session_id = Some(session.clone());
        entry.output = format!("Reply from {session}");
        store.save()?;
    }
    assert!(second.finish_run(&b, &right.run_id, BotRunStatus::Failed, None));
    second.save()?;
    assert!(first.finish_run(&a, &left.run_id, BotRunStatus::Failed, None));
    first.save()?;

    let (mut saved, _lease) = BotStore::open_in(dir.path())?;
    for (room, task, own, other) in [
        (&a, &task_a, &session_a, &session_b),
        (&b, &task_b, &session_b, &session_a),
    ] {
        saved.retry_task(room, task)?;
        let next = saved.begin_task(room, task, None)?;
        assert!(next.native.args.contains(own));
        assert!(!next.native.args.contains(other));
        assert!(!String::from_utf8(next.native.input)?.contains(other));
    }
    Ok(())
}

#[test]
fn project_selection_stays_local_and_only_explicit_selection_is_persisted() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut first, _first_lease) = BotStore::open_in(dir.path())?;
    first.transaction(|store| {
        for id in ["project-a", "project-b"] {
            store.projects.push(BotProject {
                id: id.into(),
                name: id.into(),
                profile_id: LOCAL_PROFILE.into(),
                working_dir: dir.path().to_string_lossy().into_owned(),
                workspace_roots: Default::default(),
                coordinator: CoordinatorChoice::default(),
            });
        }
        Ok(())
    })?;
    first.transaction(|store| store.select_project("project-a"))?;
    let (mut second, _second_lease) = BotStore::open_in(dir.path())?;
    second.transaction(|store| store.select_project("project-b"))?;
    first.transaction(|store| {
        store.create_conversation("unrelated")?;
        Ok(())
    })?;
    assert_eq!(first.active_project_id, "project-a");
    assert_eq!(second.active_project_id, "project-b");
    let (saved, _third_lease) = BotStore::open_in(dir.path())?;
    assert_eq!(saved.active_project_id, "project-b");
    assert!(second.refresh_if_changed()?);
    assert_eq!(second.active_project_id, "project-b");
    Ok(())
}

#[test]
fn another_live_window_does_not_interrupt_running_tasks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut first, first_lease) = BotStore::open_in(dir.path())?;
    let room = first.create_conversation("live")?;
    let bot = first.save_definition(definition(BotCli::Codex))?;
    let run = first.begin_run_on_profile(&room, &bot, "running", &profile())?;
    first.save()?;
    let (mut second, second_lease) = BotStore::open_in(dir.path())?;
    assert!(
        second
            .run_mut(&room, &run.run_id)
            .unwrap()
            .status
            .is_running()
    );
    drop((first, first_lease));
    assert!(second.refresh_if_changed()?);
    assert_eq!(
        second.run_mut(&room, &run.run_id).unwrap().status,
        BotRunStatus::Interrupted
    );
    let (mut third, third_lease) = BotStore::open_in(dir.path())?;
    assert_eq!(
        third.run_mut(&room, &run.run_id).unwrap().status,
        BotRunStatus::Interrupted
    );
    drop((second, second_lease, third, third_lease));
    let (mut recovered, _) = BotStore::open_in(dir.path())?;
    assert_eq!(
        recovered.run_mut(&room, &run.run_id).unwrap().status,
        BotRunStatus::Interrupted
    );
    Ok(())
}

#[test]
fn custom_agent_streams_split_utf8_and_keeps_bounded_history() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("custom")?;
    let mut bot = definition(BotCli::Custom);
    assert!(store.save_definition(bot.clone()).is_err());
    bot.executable = "~/tools/custom script".to_owned();
    let id = store.save_definition(bot)?;
    let first = store.begin_run_on_profile(&room, &id, "Explain", &profile())?;
    assert!(
        first
            .native
            .remote_command("~/dev box's $HOME")
            .ends_with("exec \"${HOME:?}\"/'tools/custom script'")
    );
    let run = store.run_mut(&room, &first.run_id).unwrap();
    let mut parser = BotOutputParser::new(first.cli);
    let text = "Partial 己".as_bytes();
    parser.stdout(run, &text[..text.len() - 2]);
    assert_eq!(run.output, "Partial ");
    parser.stderr(run, &"警".as_bytes()[..2]);
    parser.stdout(run, &text[text.len() - 2..]);
    parser.stderr(run, &"警".as_bytes()[2..]);
    assert_eq!(run.output, "Partial 己");
    assert_eq!(run.diagnostics, "警");
    parser.stdout(run, "更".repeat(MAX_OUTPUT_BYTES).as_bytes());
    parser.stdout(run, b" result");
    parser.finish(run);
    assert!(run.output.len() <= MAX_OUTPUT_BYTES);
    assert!(run.output.starts_with('…') && run.output.ends_with(" result"));
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));

    let second = store.begin_run_on_profile(&room, &id, "Clarify", &profile())?;
    let input = std::str::from_utf8(&second.native.input)?;
    assert!(input.contains(" result") && input.ends_with("Clarify"));
    assert!(input.len() <= MAX_CONTEXT_BYTES + 200);
    assert_eq!(
        first.native.remote_command("~/dev box's $HOME"),
        second.native.remote_command("~/dev box's $HOME")
    );
    Ok(())
}

#[test]
fn surfaces_cli_failure_and_recovers_from_oversized_events() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("diagnostics")?;
    let id = store.save_definition(definition(BotCli::Claude))?;
    let invocation = store.begin_run_on_profile(&room, &id, "test", &profile())?;
    let run = store.run_mut(&room, &invocation.run_id).unwrap();
    let mut parser = BotOutputParser::new(invocation.cli);
    parser.stdout(run, &vec![b'x'; 2 * 1024 * 1024 + 1]);
    parser.stdout(run, b"\n");
    parser.stderr(run, b"remote stderr\n");
    parser.stdout(
        run,
        br#"{"type":"result","is_error":true,"errors":["authentication missing"]}"#,
    );
    parser.finish(run);
    assert_eq!(parser.failure(), Some("authentication missing"));
    assert!(run.diagnostics.contains("2 MiB"));
    assert!(run.diagnostics.contains("remote stderr"));
    assert!(run.diagnostics.contains("authentication missing"));
    Ok(())
}

#[test]
fn assistant_settings_and_model_overrides_preserve_native_context() -> Result<()> {
    let legacy = r#"{"id":"legacy","name":"Original","profile_id":"remote","working_dir":"~","cli":"codex"}"#;
    let legacy: BotDefinition = serde_json::from_str(legacy)?;
    assert!(legacy.description.is_empty() && legacy.default_model.is_empty());

    let mut store = BotStore::default();
    let room = store.create_conversation("Models")?;
    let mut bot = definition(BotCli::OpenCode);
    bot.name = "Builder".into();
    bot.description = "Review patches and explain the result.".into();
    bot.default_model = "provider/model-a".into();
    let id = store.save_definition(bot.clone())?;
    bot.name = "builder".into();
    assert!(store.save_definition(bot).is_err());

    let profile = profile();
    let first = store.begin_run_for_turn(&room, &id, "First", &profile, Some("t1"), None)?;
    let run = store.run_mut(&room, &first.run_id).unwrap();
    assert_eq!(run.model.as_deref(), Some("provider/model-a"));
    assert_eq!(run.turn_id.as_deref(), Some("t1"));
    assert!(std::str::from_utf8(&first.native.input)?.contains("Review patches"));
    assert!(
        first
            .native
            .remote_command("~/dev box's $HOME")
            .contains("'--model' 'provider/model-a'")
    );
    let mut parser = BotOutputParser::new(first.cli);
    parser.stdout(
        run,
        b"{\"type\":\"text\",\"sessionID\":\"ses_alpha\",\"part\":{\"text\":\"First result\"}}\n",
    );
    parser.finish(run);
    assert!(parser.failure().is_none());
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));

    store.conversations[0].turns.extend(
        [
            conversation::MainTurn {
                id: "t1".to_owned(),
                prompt: "First".to_owned(),
                model: None,
                status: BotRunStatus::Succeeded,
                detail: String::new(),
                reply: String::new(),
                events: Vec::new(),
                finished_at: None,
                started_at: 1,
            },
            conversation::MainTurn {
                id: "local".to_owned(),
                prompt: "Earlier local-only question".to_owned(),
                model: None,
                status: BotRunStatus::Succeeded,
                detail: String::new(),
                reply: "Earlier local-only answer".to_owned(),
                events: Vec::new(),
                finished_at: None,
                started_at: 2,
            },
            conversation::MainTurn {
                id: "t2".to_owned(),
                prompt: "Current main-turn context".to_owned(),
                model: None,
                status: BotRunStatus::Succeeded,
                detail: String::new(),
                reply: "Current redundant answer".to_owned(),
                events: Vec::new(),
                finished_at: None,
                started_at: 3,
            },
        ]
        .map(Arc::new),
    );

    let second = store.begin_run_for_turn(
        &room,
        &id,
        "Second",
        &profile,
        Some("t2"),
        Some("provider/model-b"),
    )?;
    let run = store.run_mut(&room, &second.run_id).unwrap();
    assert_eq!(run.model.as_deref(), Some("provider/model-b"));
    assert!(
        second
            .native
            .remote_command("~/dev box's $HOME")
            .contains("'--model' 'provider/model-b'")
    );
    assert!(
        !second
            .native
            .remote_command("~/dev box's $HOME")
            .contains("ses_alpha")
    );
    let input = String::from_utf8(second.native.input)?;
    assert!(input.contains("First result"));
    assert!(
        input.contains("Earlier local-only question")
            && input.contains("Earlier local-only answer")
    );
    assert!(!input.contains("Current main-turn context"));
    run.output = "Second result".into();
    assert!(store.finish_run(&room, &second.run_id, BotRunStatus::Succeeded, None));

    let back = store.begin_run_for_turn(&room, &id, "Third", &profile, Some("t3"), None)?;
    assert!(
        back.native
            .remote_command("~/dev box's $HOME")
            .contains("'--session' 'ses_alpha'")
    );
    let input = String::from_utf8(back.native.input)?;
    assert!(input.contains("Second result") && !input.contains("First result"));
    assert!(
        input.find("Earlier local-only answer").unwrap() < input.find("Second result").unwrap()
    );
    Ok(())
}

#[test]
fn native_adapters_compose_validated_model_and_session_arguments() -> Result<()> {
    let uuid = "0199a213-81c0-7800-8aa1-bbab2a035a53";
    let cases = [
        (BotCli::Codex, uuid.to_owned(), "resume"),
        (BotCli::Claude, uuid.to_owned(), "--resume"),
        (BotCli::OpenCode, "ses_opencodeA1".into(), "--session"),
        (BotCli::Pi, uuid.to_owned(), "--session"),
        (BotCli::Dsh, format!("session-{uuid}"), "--session-id"),
    ];
    let input = b"--model fake\n$(printf blocked)".to_vec();
    for (cli, id, resume_flag) in cases {
        let native = cli.invocation("", Some(&id), Some("provider/model"), false, input.clone())?;
        assert_eq!(native.input, input);
        assert!(
            native
                .args
                .windows(2)
                .any(|args| args[0] == resume_flag && args[1] == id)
        );
        assert!(
            cli.invocation("", Some("--last"), None, false, input.clone())
                .is_err()
        );
        assert!(
            cli.invocation("", None, Some("--model"), false, input.clone())
                .is_err()
        );
        if cli == BotCli::Dsh {
            let patch: serde_json::Value =
                serde_json::from_str(native.dsh_model_patch.as_deref().unwrap())?;
            assert_eq!(patch[0]["id"], "agent-default-model");
            assert_eq!(patch[0]["config"]["provider"], "provider");
            assert_eq!(patch[0]["config"]["model"], "model");
            let shell = native.remote_command(".");
            assert!(shell.contains("--profile headless --patch"));
            assert!(shell.contains("wait \"$child\""));
        } else {
            assert!(
                native
                    .args
                    .windows(2)
                    .any(|args| args == ["--model", "provider/model"])
            );
            assert!(native.dsh_model_patch.is_none());
        }
    }
    let default = BotCli::Dsh.invocation("", None, None, false, input.clone())?;
    assert!(default.dsh_model_patch.is_none());
    assert!(
        BotCli::Dsh
            .invocation("", None, Some("unqualified"), false, input.clone())
            .is_err()
    );
    assert!(!default.remote_command(".").contains("export PATH"));
    let from_home = BotCli::Pi.invocation("~/node bin/pi", None, None, false, input.clone())?;
    assert!(from_home.remote_command(".").contains(
        "PATH=\"${HOME:?}\"/'node bin':\"${PATH:-/usr/bin:/bin}\" && export PATH && exec"
    ));
    let custom = BotCli::Custom.invocation(
        "agent",
        None,
        Some("org/it's-a-model"),
        false,
        input.clone(),
    )?;
    assert!(custom.args.is_empty());
    assert!(custom.remote_command(".").contains(
        "CAPTERM_BOT_MODEL='org/it'\\''s-a-model' && export CAPTERM_BOT_MODEL && exec 'agent'"
    ));
    assert!(
        !BotCli::Custom
            .invocation("agent", None, None, false, input)?
            .remote_command(".")
            .contains("CAPTERM_BOT_MODEL")
    );
    Ok(())
}

#[test]
fn bypass_permissions_are_applied_to_tasks_and_terminal_resume() -> Result<()> {
    let uuid = "0199a213-81c0-7800-8aa1-bbab2a035a53";
    for (cli, session, flag) in [
        (
            BotCli::Codex,
            uuid,
            "--dangerously-bypass-approvals-and-sandbox",
        ),
        (BotCli::Claude, uuid, "--dangerously-skip-permissions"),
        (BotCli::OpenCode, "ses_test", "--auto"),
    ] {
        let default = cli.invocation("", Some(session), None, false, Vec::new())?;
        let bypass = cli.invocation("", Some(session), None, true, Vec::new())?;
        assert!(!default.args.iter().any(|arg| arg == flag));
        assert!(bypass.args.iter().any(|arg| arg == flag));
        assert!(bypass.remote_command("/project").contains(flag));
        assert_eq!(cli.interactive_resume_args(session, None, true)?[0], flag);
        if cli == BotCli::Codex {
            assert_eq!(bypass.args[..2], [flag, "exec"]);
            assert_eq!(bypass.args.last().map(String::as_str), Some("-"));
        }
    }
    let dsh = BotCli::Dsh.invocation("", None, Some("provider/model"), true, Vec::new())?;
    let shell = dsh.remote_command("/project");
    assert!(shell.contains("DSH_PERMISSION_MODE='danger-full-access'"));
    assert!(shell.contains("'--permission-mode' 'danger-full-access'"));
    assert!(shell.contains("'--approval-policy' 'never'"));
    assert!(shell.contains("--profile headless --patch"));

    for (cli, executable) in [(BotCli::Pi, ""), (BotCli::Custom, "agent")] {
        let default = cli.invocation(executable, None, None, false, Vec::new())?;
        let bypass = cli.invocation(executable, None, None, true, Vec::new())?;
        assert_eq!(bypass.args, default.args);
        assert_eq!(default.permission_env, None);
        assert!(
            bypass
                .remote_command("/project")
                .contains("CAPTERM_BOT_BYPASS_PERMISSIONS='1'")
        );
    }
    Ok(())
}

#[test]
fn bypass_permissions_persist_without_reusing_default_runs_or_elevating_new_rooms() -> Result<()> {
    let mut legacy = serde_json::to_value(definition(BotCli::Codex))?;
    legacy.as_object_mut().unwrap().remove("bypass_permissions");
    let mut bot: BotDefinition = serde_json::from_value(legacy)?;
    assert!(!bot.bypass_permissions);
    let ssh_binding = bot.binding_scope(Some(&profile()))?;
    bot.bypass_permissions = true;
    assert_ne!(bot.binding_scope(Some(&profile()))?, ssh_binding);
    bot.profile_id = "wsl:Ubuntu".into();
    let wsl_binding = bot.binding_scope(None)?;
    bot.bypass_permissions = false;
    assert_ne!(bot.binding_scope(None)?, wsl_binding);

    let mut store = BotStore::default();
    let room = store.create_conversation("One")?;
    let choice = CoordinatorChoice {
        cli: Some(BotCli::Codex),
        bypass_permissions: true,
        ..Default::default()
    };
    store.choose_coordinator(Some(&room), choice)?;
    store.create_conversation("Two")?;
    let restored: BotStore = serde_json::from_slice(&serde_json::to_vec(&store)?)?;
    assert!(restored.conversations[0].coordinator.bypass_permissions);
    assert!(!restored.conversations[1].coordinator.bypass_permissions);
    Ok(())
}

#[test]
fn native_output_distinguishes_protocol_success_and_failure() {
    let cases: [(BotCli, &[u8], Option<&str>); 5] = [
        (BotCli::OpenCode, br#"{"type":"error","sessionID":"ses_error","error":{"data":{"message":"bad model"}}}"#, Some("bad model")),
        (BotCli::Pi, b"{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"stopReason\":\"error\",\"errorMessage\":\"bad model\"}}\n{\"type\":\"agent_end\",\"willRetry\":false}", Some("bad model")),
        (BotCli::Dsh, br#"{"type":"final","text":"partial","reason":{"kind":"error","error":{"message":"bad model"}}}"#, Some("bad model")),
        (BotCli::Dsh, b"{\"type\":\"status\",\"phase\":\"turn_end\",\"reason\":{\"kind\":\"completed\"}}\n{\"type\":\"final\",\"text\":\"OK\"}", None),
        (BotCli::Dsh, br#"{"type":"final","text":"OK","reason":{"kind":"completed"}}"#, None),
    ];
    for (cli, bytes, error) in cases {
        let mut output = AgentOutput::default();
        let mut parser = BotOutputParser::new(cli);
        parser.stdout_to(&mut output, bytes);
        parser.finish_to(&mut output);
        assert_eq!(parser.failure(), error);
    }
}

fn main_turn(store: &mut BotStore, room: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store
        .conversations
        .iter_mut()
        .find(|thread| thread.id == room)
        .context("missing room")?
        .turns
        .push(Arc::new(conversation::MainTurn {
            id: id.clone(),
            prompt: "User's task".into(),
            model: None,
            status: BotRunStatus::Running,
            detail: String::new(),
            reply: String::new(),
            events: Vec::new(),
            finished_at: None,
            started_at: config::sync_time(),
        }));
    Ok(id)
}

pub(super) fn local_bot(store: &mut BotStore, name: &str) -> Result<String> {
    let mut bot = definition(BotCli::Codex);
    bot.profile_id = LOCAL_PROFILE.to_owned();
    bot.name = name.to_owned();
    let id = store.save_definition(bot)?;
    for room in &mut store.conversations {
        room.members.push(id.clone());
    }
    Ok(id)
}

pub(super) fn start_local_task(
    store: &mut BotStore,
    room: &str,
    bot: &str,
    prompt: &str,
) -> Result<(String, BotInvocation)> {
    let turn = main_turn(store, room)?;
    let task = store.enqueue_task(room, &turn, bot, prompt, None, TaskCaller::User)?;
    let run = store.begin_task(room, &task, None)?;
    Ok((task, run))
}

pub(super) fn delegate_action(task_id: &str, assistant: &str, request: &str) -> WorkerAction {
    WorkerAction::Delegate {
        work_paths: Default::default(),
        task_id: task_id.to_owned(),
        assistant: assistant.to_owned(),
        request: request.to_owned(),
        model: None,
        completed: None,
        outputs: None,
        evidence: None,
        evidence_files: Vec::new(),
        target_task_id: None,
        open_items: None,
    }
}

pub(super) fn delegated_id(effect: WorkerActionEffect) -> String {
    let WorkerActionEffect::Delegated(id) = effect else {
        panic!("expected delegation, got {effect:?}")
    };
    id
}

#[test]
fn task_numbers_dependencies_and_legacy_migration() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let a = store.enqueue_task(&room, &turn, &bot, "First\nmore", None, TaskCaller::User)?;
    let b = store.enqueue_task(&room, &turn, &bot, "Second", None, TaskCaller::User)?;
    assert_eq!(store.conversations[0].task(&a).unwrap().title, "First");
    assert_eq!(store.conversations[0].task(&b).unwrap().seq, 2);
    store.set_task_dependencies(&room, &b, vec![a.clone()])?;
    assert!(
        store
            .set_task_dependencies(&room, &a, vec![b.clone()])
            .is_err()
    );
    assert!(store.begin_task(&room, &b, None).is_err());
    let invocation = store.begin_task(&room, &a, None)?;
    store.finish_run(&room, &invocation.run_id, BotRunStatus::Succeeded, None);
    assert!(store.begin_task(&room, &b, None).is_ok());
    let mut json = serde_json::to_value(&store.conversations[0])?;
    json.as_object_mut().unwrap().remove("next_task_seq");
    for task in json["tasks"].as_array_mut().unwrap() {
        task.as_object_mut().unwrap().remove("seq");
        task.as_object_mut().unwrap().remove("title");
    }
    let mut old: BotConversation = serde_json::from_value(json)?;
    old.migrate_tasks();
    assert_eq!(old.task(&a).unwrap().seq, 1);
    assert_eq!(old.task(&b).unwrap().seq, 2);
    assert_eq!(old.next_task_seq, 3);
    Ok(())
}

#[test]
fn legacy_room_members_are_migrated_but_explicit_empty_is_preserved() -> Result<()> {
    let mut store = BotStore::default();
    let old = store.create_conversation("old")?;
    let empty = store.create_conversation("empty")?;
    let bot = local_bot(&mut store, "Alpha")?;
    let mut value = serde_json::to_value(&store)?;
    let rooms = value["conversations"].as_array_mut().unwrap();
    rooms[0].as_object_mut().unwrap().remove("members");
    rooms[1]["members"] = serde_json::json!([]);
    let tmp = tempfile::tempdir()?;
    serde_json::to_writer(File::create(tmp.path().join(STATE_FILE))?, &value)?;
    let (loaded, _guard) = BotStore::open_in(tmp.path())?;
    assert_eq!(
        loaded
            .conversations
            .iter()
            .find(|room| room.id == old)
            .unwrap()
            .members,
        [bot]
    );
    assert!(
        loaded
            .conversations
            .iter()
            .find(|room| room.id == empty)
            .unwrap()
            .members
            .is_empty()
    );
    Ok(())
}

#[test]
fn answer_resumes_the_exact_task_session() -> Result<()> {
    const SESSION: &str = "019220a0-1111-7222-8333-123456789abc";
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let id = store.enqueue_task(&room, &turn, &bot, "Migrate", None, TaskCaller::User)?;
    let invocation = store.begin_task(&room, &id, None)?;
    store.run_mut(&room, &invocation.run_id).unwrap().session_id = Some(SESSION.into());
    store.run_mut(&room, &invocation.run_id).unwrap().activity = (0..200)
        .map(|index| BotActivity {
            at: index,
            ..BotActivity::observed(ActivityKind::Note, format!("event {index}"))
        })
        .collect();
    let action = WorkerAction::Ask {
        topic: None,
        context: Some("Read-only migration validation".into()),
        recommended: Some("Yes".into()),
        task_id: id.clone(),
        question: "Proceed?".into(),
        options: vec!["Yes".into(), "No".into()],
        allow_text: false,
    };
    store.apply_worker_action(&room, &invocation.run_id, &action)?;
    assert_eq!(
        store.conversations[0].task(&id).unwrap().status,
        TaskStatus::Running
    );
    store.finish_run(&room, &invocation.run_id, BotRunStatus::Succeeded, None);
    assert_eq!(
        store.conversations[0].task(&id).unwrap().status,
        TaskStatus::WaitingUser
    );
    assert!(store.answer_task(&room, &id, "Maybe").is_err());
    store.answer_task(&room, &id, "Yes")?;
    let question = store.conversations[0]
        .task(&id)
        .unwrap()
        .question
        .as_ref()
        .unwrap();
    assert_eq!(question.recommended.as_deref(), Some("Yes"));
    assert_eq!(
        question.context.as_deref(),
        Some("Read-only migration validation")
    );
    assert!(question.opened_at.is_some() && question.answered_at >= question.opened_at);
    let next = store.begin_task(&room, &id, None)?;
    assert!(
        store.conversations[0]
            .runs
            .iter()
            .find(|run| run.id == invocation.run_id)
            .unwrap()
            .activity
            .is_empty()
    );
    assert_eq!(
        store.conversations[0]
            .runs
            .iter()
            .find(|run| run.id == next.run_id)
            .unwrap()
            .activity
            .len(),
        200
    );
    let followup = WorkerAction::Ask {
        task_id: id.clone(),
        topic: None,
        question: "Next question?".into(),
        context: None,
        recommended: None,
        options: vec!["Continue".into()],
        allow_text: false,
    };
    store.apply_worker_action(&room, &next.run_id, &followup)?;
    let row = store.conversations[0].task(&id).unwrap();
    assert_eq!(row.answered_questions.len(), 1);
    assert_eq!(row.answered_questions[0].answer.as_deref(), Some("Yes"));
    let resumed = next.native;
    assert!(resumed.args.iter().any(|arg| arg == SESSION));
    assert!(String::from_utf8(resumed.input)?.contains("Yes"));
    assert_eq!(store.conversations[0].task(&id).unwrap().seq, 1);
    Ok(())
}

#[test]
fn manual_cli_switch_validates_the_host_and_permissions_before_reopening() -> Result<()> {
    use super::recovery::RetryCli;
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let bot = local_bot(&mut store, "Worker")?;
    let (task, first) = start_local_task(&mut store, &room, &bot, "Check results")?;
    let route = RetryCli {
        cli: BotCli::Pi,
        profile: LOCAL_PROFILE.into(),
        executable: String::new(),
        model: "new-model".into(),
    };
    assert!(
        store
            .retry_using_cli(&room, &task, Some(route.clone()))
            .is_err()
    );
    store.finish_run(&room, &first.run_id, BotRunStatus::Failed, None);
    let mut other = route.clone();
    other.profile = "remote".into();
    assert!(store.retry_using_cli(&room, &task, Some(other)).is_err());
    store.bots[0].workspace_read_only = true;
    assert!(
        store
            .retry_using_cli(&room, &task, Some(route.clone()))
            .is_err()
    );
    assert_eq!(
        store.conversations[0].task(&task).unwrap().status,
        TaskStatus::Failed
    );
    store.bots[0].workspace_read_only = false;
    store.retry_using_cli(&room, &task, Some(route.clone()))?;
    let retry = store.begin_task(&room, &task, None)?;
    assert_eq!(retry.cli, BotCli::Pi);
    assert_eq!(
        store.conversations[0]
            .runs
            .last()
            .unwrap()
            .retry_cli
            .as_ref(),
        Some(&route)
    );
    store.finish_run(&room, &retry.run_id, BotRunStatus::Interrupted, None);
    assert!(
        store
            .retry_using_cli(&room, &task, Some(route.clone()))
            .is_err()
    );
    store.conversations[0].confirm_stopped(&task, &retry.run_id)?;
    store.retry_using_cli(&room, &task, None)?;
    let original = store.begin_task(&room, &task, None)?;
    assert_eq!(original.cli, BotCli::Codex);
    assert!(!original.native.args.iter().any(|a| a == "new-model"));
    Ok(())
}

#[test]
fn startup_retry_preserves_completed_work_dependencies_and_policy() -> Result<()> {
    use super::recovery::{RetryCli, StartupIssue};
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let route = RetryCli {
        cli: BotCli::Pi,
        profile: LOCAL_PROFILE.into(),
        model: "provider/test".into(),
        executable: String::new(),
    };
    let policy = &mut store.conversations[0].retries;
    policy.workers.insert(bot.clone(), route.clone());
    policy.coordinator = Some(route.clone());
    let done = store.enqueue_task(&room, &turn, &bot, "Build", None, TaskCaller::Coordinator)?;
    let first = store.begin_task(&room, &done, None)?;
    store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None);
    let id = store.enqueue_task(&room, &turn, &bot, "Review", None, TaskCaller::Coordinator)?;
    store.set_task_dependencies(&room, &id, vec![done.clone()])?;
    let downstream =
        store.enqueue_task(&room, &turn, &bot, "Publish", None, TaskCaller::Coordinator)?;
    store.set_task_dependencies(&room, &downstream, vec![id.clone()])?;
    let mut store: BotStore = serde_json::from_slice(&serde_json::to_vec(&store)?)?;
    let thread = &mut store.conversations[0];
    assert_eq!(thread.retries.workers[&bot], route);
    assert_eq!(thread.retries.coordinator.as_ref(), Some(&route));
    assert!(
        thread
            .queue_startup_retry(&done, Some(&first.run_id), None, "retry")
            .is_err()
    );
    assert!(
        store
            .enqueue_planned(
                &room,
                &turn,
                &super::local_agent::PlannedAssignment {
                    bot_id: bot.clone(),
                    task: "Build".into(),
                    model: None,
                    work_paths: Default::default(),
                    depends_on: vec![],
                    lane: super::board::TaskLane::Default,
                    resource: None,
                }
            )
            .is_err()
    );
    for (attempt, expected) in [5, 15, 30].into_iter().enumerate() {
        let invocation = store.begin_task(&room, &id, None)?;
        assert_eq!(invocation.cli, BotCli::Codex);
        let mut parser = BotOutputParser::new(invocation.cli);
        let run = store.run_mut(&room, &invocation.run_id).unwrap();
        parser.stdout(
            run,
            br#"{"type":"item.completed","item":{"type":"error","message":"Falling back from WebSockets to HTTPS transport. workspace routing discovery failed"}}
{"type":"turn.failed","error":{"message":"workspace routing discovery failed"}}"#,
        );
        parser.finish(run);
        assert!(parser.safe_to_repeat_startup(run));
        let issue = StartupIssue::classify(parser.failure().unwrap()).unwrap();
        store.finish_run(&room, &invocation.run_id, BotRunStatus::Failed, None);
        let (delay, switch) = issue.next(attempt, true).unwrap();
        assert_eq!(delay, expected);
        let thread = &mut store.conversations[0];
        thread.queue_startup_retry(
            &id,
            Some(&invocation.run_id),
            switch.then(|| route.clone()),
            "retry",
        )?;
        assert!(
            thread
                .queue_startup_retry(&id, Some(&invocation.run_id), None, "duplicate")
                .is_err()
        );
        assert!(!thread.ready_to_start(thread.task(&downstream).unwrap()));
    }
    let next = store.begin_task(&room, &id, None)?;
    assert_eq!(next.cli, BotCli::Pi);
    assert!(next.native.args.iter().any(|a| a == "provider/test"));
    assert_eq!(store.bots[0].cli, BotCli::Codex);
    assert!(StartupIssue::Network.next(3, true).is_none());
    store.finish_run(&room, &next.run_id, BotRunStatus::Succeeded, None);
    let thread = &store.conversations[0];
    assert!(thread.ready_to_start(thread.task(&downstream).unwrap()));
    assert_eq!(thread.tasks.len(), 3);
    assert_eq!(
        thread
            .runs
            .iter()
            .filter(|r| r.task_id.as_ref() == Some(&done))
            .count(),
        1
    );
    Ok(())
}

#[test]
fn recovery_does_not_replay_a_worker_with_tools_or_accepted_actions() -> Result<()> {
    for message in [
        r#"{"type":"item.started","item":{"type":"command_execution","command":"build"}}"#,
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"CAPTERM_ACTION {\"type\":\"read_board\",\"task_id\":\"t\"}"}}"#,
        r#"{"type":"turn.completed"}"#,
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"result"}}"#,
    ] {
        let mut store = BotStore::default();
        let room = store.create_conversation("")?;
        let bot = local_bot(&mut store, "Alpha")?;
        let (_, invocation) = start_local_task(&mut store, &room, &bot, "build")?;
        let mut parser = BotOutputParser::new(BotCli::Codex);
        let run = store.run_mut(&room, &invocation.run_id).unwrap();
        parser.stdout(run, format!("{message}\n").as_bytes());
        parser.stderr(run, b"connection reset");
        parser.finish(run);
        let _ = parser.take_actions();
        assert!(!parser.safe_to_repeat_startup(run));
    }
    Ok(())
}

#[test]
fn rejected_handoff_requires_correction_and_can_be_reassigned() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let bot = local_bot(&mut store, "Alpha")?;
    let replacement = local_bot(&mut store, "Beta")?;
    let _ = local_bot(&mut store, "Gamma")?;
    let (id, first) = start_local_task(&mut store, &room, &bot, "Prepare evidence")?;
    let mut action = delegate_action(&id, "@Gamma", "Review");
    let WorkerAction::Delegate { evidence_files, .. } = &mut action else {
        unreachable!()
    };
    *evidence_files = (0..20).map(|i| format!("reports/{i}")).collect();
    let failure = store
        .apply_worker_action(&room, &first.run_id, &action)
        .unwrap_err();
    store.reject_control(&room, &first.run_id, &failure.to_string(), &action);
    store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None);
    let thread = &store.conversations[0];
    let task = thread.task(&id).unwrap();
    assert_eq!(task.status, TaskStatus::Failed);
    assert!(task.detail.as_deref().unwrap().contains("4 KiB"));
    assert_eq!(thread.tasks.len(), 1);
    store.reassign_task(&room, &id, &replacement)?;
    let second = store.begin_task(&room, &id, None)?;
    let input = String::from_utf8(second.native.input)?;
    assert!(input.contains("Only correct the rejected"));
    assert!(input.contains("reports/19") && input.contains("@Gamma"));
    assert!(input.contains("4 KiB"));
    store.finish_run(&room, &second.run_id, BotRunStatus::Succeeded, None);
    assert_eq!(
        store.conversations[0].task(&id).unwrap().status,
        TaskStatus::Failed
    );
    store.retry_task(&room, &id)?;
    let last = store.begin_task(&room, &id, None)?;
    let action = delegate_action(&id, "@Gamma", "Review");
    let WorkerActionEffect::Delegated(child) =
        store.apply_worker_action(&room, &last.run_id, &action)?
    else {
        panic!()
    };
    store.accepted_handoff(&room, &last.run_id);
    store.finish_run(&room, &last.run_id, BotRunStatus::Succeeded, None);
    let thread = &store.conversations[0];
    assert_eq!(thread.task(&id).unwrap().status, TaskStatus::Succeeded);
    assert_eq!(thread.task(&id).unwrap().bot_id, replacement);
    assert!(thread.ready_to_start(thread.task(&child).unwrap()));
    assert_eq!(thread.tasks.len(), 2);
    assert!(store.reassign_task(&room, &id, &bot).is_err());
    Ok(())
}

#[test]
fn retry_without_a_native_session_starts_fresh() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let id = store.enqueue_task(&room, &turn, &bot, "Build", None, TaskCaller::User)?;
    let first = store.begin_task(&room, &id, None)?;
    store.finish_run(&room, &first.run_id, BotRunStatus::Failed, None);
    store.retry_task(&room, &id)?;
    let resumed = store.begin_task(&room, &id, None)?.native;
    assert!(!resumed.args.iter().any(|arg| arg == "resume"));
    assert!(String::from_utf8(resumed.input)?.contains("Build"));
    Ok(())
}

#[test]
fn manual_retry_uses_current_settings_and_only_resumes_a_matching_session() -> Result<()> {
    const SESSION: &str = "019220a0-1111-7222-8333-123456789abc";
    for (edit, override_model, expected_model) in [
        ("unchanged", Some("explicit"), Some("explicit")),
        ("default model", None, Some("new-model")),
        ("clear default", None, None),
        ("CLI", Some("explicit"), Some("new-cli-model")),
        ("executable", None, Some("old-model")),
        ("directory", None, Some("old-model")),
        ("permissions", None, Some("old-model")),
        ("SSH host", None, Some("old-model")),
        ("SSH route", None, Some("old-model")),
    ] {
        let mut store = BotStore::default();
        let room = store.create_conversation("")?;
        let turn = main_turn(&mut store, &room)?;
        let bot = local_bot(&mut store, "Alpha")?;
        store.bots[0].default_model = "old-model".into();
        let original_host = profile();
        if edit == "SSH route" {
            store.bots[0].profile_id.clone_from(&original_host.id);
        }
        let request = "x".repeat(MAX_PROMPT_BYTES);
        let id = store.enqueue_task(
            &room,
            &turn,
            &bot,
            &request,
            override_model,
            TaskCaller::User,
        )?;
        let first =
            store.begin_task(&room, &id, (edit == "SSH route").then_some(&original_host))?;
        store.run_mut(&room, &first.run_id).unwrap().session_id = Some(SESSION.into());
        store.finish_run(
            &room,
            &first.run_id,
            BotRunStatus::Failed,
            Some("failed".into()),
        );

        let mut new_host = original_host.clone();
        let mut updated = store.bots[0].clone();
        match edit {
            "default model" => updated.default_model = "new-model".into(),
            "clear default" => updated.default_model.clear(),
            "CLI" => {
                updated.cli = BotCli::Claude;
                updated.default_model = "new-cli-model".into();
            }
            "executable" => updated.executable = "alternate-codex".into(),
            "directory" => updated.working_dir = "/another-directory".into(),
            "permissions" => updated.bypass_permissions = true,
            "SSH host" => updated.profile_id.clone_from(&new_host.id),
            "SSH route" => new_host.host = "new.example.test".into(),
            _ => {}
        }
        store.save_definition(updated.clone())?;
        store.retry_task(&room, &id)?;
        let host = (updated.profile_id == new_host.id).then_some(&new_host);
        let retry = store.begin_task(&room, &id, host)?;
        assert_eq!(retry.cli, updated.cli, "{edit}");
        assert_eq!(
            retry.native.executable,
            updated.effective_executable(),
            "{edit}"
        );
        assert_eq!(
            retry.native.args.iter().any(|arg| arg == SESSION),
            edit == "unchanged",
            "{edit}"
        );
        assert_eq!(
            retry
                .native
                .args
                .iter()
                .any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox"),
            updated.bypass_permissions,
            "{edit}"
        );
        let model = retry
            .native
            .args
            .windows(2)
            .find(|args| args[0] == "--model");
        assert_eq!(model.map(|args| args[1].as_str()), expected_model, "{edit}");
        assert!(
            String::from_utf8(retry.native.input)?.contains(&request),
            "{edit}"
        );
        let thread = &store.conversations[0];
        let current = thread.runs.last().unwrap();
        assert!(current.matches_binding(&updated, host)?, "{edit}");
        assert_eq!(current.working_dir, updated.working_dir, "{edit}");
        assert_eq!(current.task_id.as_deref(), Some(id.as_str()));
        assert_eq!(thread.runs[0].id, first.run_id);
        assert_eq!(thread.runs[0].status, BotRunStatus::Failed);
    }
    Ok(())
}

#[test]
fn manual_retry_reads_model_saved_in_another_window_for_a_legacy_task() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut seed = BotStore::default();
    let room = seed.create_conversation("Retry")?;
    let bot = local_bot(&mut seed, "Runner")?;
    seed.bots[0].default_model = "old-model".into();
    let turn = main_turn(&mut seed, &room)?;
    let task = seed.enqueue_task(&room, &turn, &bot, "Build", None, TaskCaller::User)?;
    assert!(seed.finish_task(
        &room,
        &task,
        TaskStatus::Failed,
        Some("Could not start".into())
    ));
    seed.conversations[0].turn_mut(&turn).unwrap().status = BotRunStatus::Failed;
    let mut legacy = serde_json::to_value(seed)?;
    legacy["conversations"][0]["tasks"][0]
        .as_object_mut()
        .unwrap()
        .remove("model_settings");
    write_store(dir.path(), &legacy)?;
    let (mut runner, _runner_lease) = BotStore::open_in(dir.path())?;
    let (mut editor, _editor_lease) = BotStore::open_in(dir.path())?;
    let original = editor.bots[0].clone();
    let mut revised = original.clone();
    revised.default_model = "new-model".into();
    editor.persist_definition(Some(&original), revised, None)?;

    runner.transaction(|store| {
        store.retry_task(&room, &task)?;
        store.conversations[0].turn_mut(&turn).unwrap().status = BotRunStatus::Running;
        Ok(())
    })?;
    let retry = runner.transaction(|store| store.begin_task(&room, &task, None))?;
    assert!(
        retry
            .native
            .args
            .windows(2)
            .any(|args| args == ["--model", "new-model"])
    );
    assert!(!retry.native.args.iter().any(|arg| arg == "resume"));
    assert_eq!(runner.conversations[0].runs.len(), 1);
    Ok(())
}

#[test]
fn coordinator_retry_budgets_persist_and_manual_retry_remains_available() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let mut ids = Vec::new();
    for name in ["First", "Second", "Third"] {
        let id = store.enqueue_task(&room, &turn, &bot, name, None, TaskCaller::User)?;
        let run = store.begin_task(&room, &id, None)?;
        assert!(store.finish_run(
            &room,
            &run.run_id,
            BotRunStatus::Failed,
            Some("transient failure".into())
        ));
        ids.push(id);
    }
    for id in &ids[..2] {
        for _ in 0..2 {
            store.retry_task_by_coordinator(&room, &turn, id, "Inspect the failure and retry")?;
            assert!(
                store
                    .retry_task_by_coordinator(&room, &turn, id, "Duplicate retry")
                    .is_err()
            );
            let run = store.begin_task(&room, id, None)?;
            store.finish_run(
                &room,
                &run.run_id,
                BotRunStatus::Failed,
                Some("still failing".into()),
            );
            store = serde_json::from_value(serde_json::to_value(&store)?)?;
        }
        assert_eq!(
            store.conversations[0]
                .task(id)
                .unwrap()
                .coordinator_retries
                .len(),
            2
        );
        assert!(
            store
                .retry_task_by_coordinator(&room, &turn, id, "One more")
                .is_err()
        );
    }
    assert!(
        store
            .retry_task_by_coordinator(&room, &turn, &ids[2], "Over turn budget")
            .is_err()
    );
    assert_eq!(store.conversations[0].tasks.len(), 3);
    assert_eq!(store.conversations[0].turns[0].events.len(), 4);
    assert!(
        store.conversations[0].turns[0]
            .events
            .iter()
            .all(|event| event.task_id.is_some())
    );
    store.retry_task(&room, &ids[0])?;
    assert_eq!(
        store.conversations[0].task(&ids[0]).unwrap().status,
        TaskStatus::Queued
    );
    Ok(())
}

#[test]
fn coordinator_retry_rejects_unsafe_statuses_other_turns_and_ended_turns() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let other = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    for status in [
        BotRunStatus::Interrupted,
        BotRunStatus::Cancelled,
        BotRunStatus::Succeeded,
    ] {
        let id = store.enqueue_task(&room, &turn, &bot, "Do work", None, TaskCaller::User)?;
        assert!(
            store
                .retry_task_by_coordinator(&room, &turn, &id, "Not queued")
                .is_err()
        );
        let run = store.begin_task(&room, &id, None)?;
        assert!(
            store
                .retry_task_by_coordinator(&room, &turn, &id, "Not running")
                .is_err()
        );
        store.finish_run(&room, &run.run_id, status, None);
        if status == BotRunStatus::Interrupted {
            assert!(store.retry_task(&room, &id).is_err());
            assert_eq!(
                store.conversations[0].task(&id).unwrap().status,
                TaskStatus::Interrupted
            );
        }
        assert!(
            store
                .retry_task_by_coordinator(&room, &turn, &id, "Not safe")
                .is_err()
        );
    }
    let id = store.enqueue_task(&room, &turn, &bot, "Failed work", None, TaskCaller::User)?;
    let run = store.begin_task(&room, &id, None)?;
    store.finish_run(&room, &run.run_id, BotRunStatus::Failed, None);
    for invalid_binding in 0..7 {
        let mut invalid: BotStore = serde_json::from_value(serde_json::to_value(&store)?)?;
        if invalid_binding == 0 {
            invalid.conversations[0].runs.clear();
        } else {
            let bound = invalid.run_mut(&room, &run.run_id).unwrap();
            match invalid_binding {
                1 => bound.task_id = None,
                2 => bound.turn_id = Some(other.clone()),
                3 => bound.bot_id = "another assistant".into(),
                4 => bound.status = BotRunStatus::Cancelled,
                5 => bound.status = BotRunStatus::Running,
                _ => bound.status = BotRunStatus::Interrupted,
            }
        }
        assert!(
            invalid
                .retry_task_by_coordinator(&room, &turn, &id, "Unknown execution")
                .is_err()
        );
        let review = invalid.conversations[0].failure_review(&turn).unwrap();
        let header: serde_json::Value = serde_json::from_str(review.lines().next().unwrap())?;
        let row = header["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == id)
            .unwrap();
        assert_eq!(row["eligible"], false);
    }
    assert!(
        store
            .retry_task_by_coordinator(&room, &other, &id, "Wrong turn")
            .is_err()
    );
    store.conversations[0].turn_mut(&turn).unwrap().status = BotRunStatus::Succeeded;
    assert!(
        store
            .retry_task_by_coordinator(&room, &turn, &id, "Ended turn")
            .is_err()
    );
    assert!(
        store.conversations[0]
            .task(&id)
            .unwrap()
            .coordinator_retries
            .is_empty()
    );
    Ok(())
}

#[test]
fn coordinator_retry_resumes_exact_session_preserves_dag_runs_and_recovery_history() -> Result<()> {
    const SESSION: &str = "019220a0-1111-7222-8333-123456789abc";
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let dependency = store.enqueue_task(&room, &turn, &bot, "Prepare", None, TaskCaller::User)?;
    let run = store.begin_task(&room, &dependency, None)?;
    store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None);
    let id = store.enqueue_task(
        &room,
        &turn,
        &bot,
        "Build the artifact",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(&room, &id, vec![dependency.clone()])?;
    let first = store.begin_task(&room, &id, None)?;
    let run = store.run_mut(&room, &first.run_id).unwrap();
    run.session_id = Some(SESSION.into());
    run.output = "partial artifact".into();
    run.diagnostics = "connection refused".into();
    run.activity.push(BotActivity::observed(
        ActivityKind::Command,
        "build --check".into(),
    ));
    store.finish_run(
        &room,
        &first.run_id,
        BotRunStatus::Failed,
        Some("temporary endpoint failure".into()),
    );
    let original = serde_json::to_value(store.run_mut(&room, &first.run_id).unwrap())?;
    store.retry_task_by_coordinator(&room, &turn, &id, "Check the endpoint before retrying")?;
    let retry = store.begin_task(&room, &id, None)?;
    assert!(retry.native.args.iter().any(|arg| arg == SESSION));
    let input = String::from_utf8(retry.native.input)?;
    assert!(input.contains("Build the artifact"));
    assert!(input.contains("Check the endpoint before retrying"));
    assert_eq!(
        serde_json::to_value(store.run_mut(&room, &first.run_id).unwrap())?,
        original
    );
    let task = store.conversations[0].task(&id).unwrap();
    assert_eq!(task.depends_on, [dependency]);
    assert_eq!(task.seq, 2);
    assert_eq!(
        task.coordinator_retries[0].run_id.as_deref(),
        Some(retry.run_id.as_str())
    );
    store.finish_run(
        &room,
        &retry.run_id,
        BotRunStatus::Failed,
        Some("endpoint remains unavailable".into()),
    );
    let review = store.conversations[0].failure_review(&turn).unwrap();
    assert!(review.contains("partial artifact"));
    assert!(review.contains("Check the endpoint before retrying"));
    assert!(review.contains(&first.run_id));
    assert!(
        store.conversations[0]
            .coordinator_context(Some(&turn), conversation::FALLBACK_HISTORY_BYTES)
            .contains("Check the endpoint before retrying")
    );
    let persisted = tempfile::tempdir()?;
    let path = persisted.path().join(STATE_FILE);
    serde_json::to_writer(File::create(&path)?, &store)?;
    let reloaded = BotStore::load_from(&path, false)?;
    let prior = reloaded.conversations[0]
        .runs
        .iter()
        .find(|run| run.id == first.run_id)
        .unwrap();
    assert_eq!(serde_json::to_value(prior)?, original);
    Ok(())
}

#[test]
fn coordinator_retry_delivers_instructions_on_fresh_start_with_a_maximum_request() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let request = "x".repeat(MAX_PROMPT_BYTES);
    let id = store.enqueue_task(&room, &turn, &bot, &request, None, TaskCaller::User)?;
    let first = store.begin_task(&room, &id, None)?;
    store.finish_run(&room, &first.run_id, BotRunStatus::Failed, None);
    store.retry_task_by_coordinator(&room, &turn, &id, "Use the repaired configuration")?;
    let retry = store.begin_task(&room, &id, None)?;
    assert!(!retry.native.args.iter().any(|arg| arg == "resume"));
    let input = String::from_utf8(retry.native.input)?;
    assert!(input.contains(&request));
    assert!(input.contains("Use the repaired configuration"));
    assert_eq!(
        store.run_mut(&room, &retry.run_id).unwrap().prompt.as_ref(),
        request
    );
    Ok(())
}

#[test]
fn worker_reported_failure_is_authoritative_unless_a_user_question_is_pending() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    for (reported, ask) in [
        (ReportedStatus::Blocked, false),
        (ReportedStatus::Failed, false),
        (ReportedStatus::Blocked, true),
    ] {
        let id = store.enqueue_task(&room, &turn, &bot, "Perform work", None, TaskCaller::User)?;
        let run = store.begin_task(&room, &id, None)?;
        store.apply_worker_action(
            &room,
            &run.run_id,
            &WorkerAction::Progress {
                task_id: id.clone(),
                status: reported,
                message: "Need the correct endpoint".into(),
            },
        )?;
        if ask {
            store.apply_worker_action(
                &room,
                &run.run_id,
                &WorkerAction::Ask {
                    task_id: id.clone(),
                    topic: None,
                    context: None,
                    recommended: None,
                    question: "Which endpoint should I use?".into(),
                    options: Vec::new(),
                    allow_text: true,
                },
            )?;
        }
        store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None);
        let task = store.conversations[0].task(&id).unwrap();
        assert_eq!(
            task.status,
            if ask {
                TaskStatus::WaitingUser
            } else {
                TaskStatus::Failed
            }
        );
        if !ask {
            assert!(
                task.detail
                    .as_deref()
                    .unwrap()
                    .contains("Need the correct endpoint")
            );
            assert_eq!(
                store.run_mut(&room, &run.run_id).unwrap().status,
                BotRunStatus::Succeeded
            );
            store.retry_task_by_coordinator(&room, &turn, &id, "Inspect the endpoint")?;
            let retry = store.begin_task(&room, &id, None)?;
            store.finish_run(&room, &retry.run_id, BotRunStatus::Succeeded, None);
            assert_eq!(
                store.conversations[0].task(&id).unwrap().status,
                TaskStatus::Succeeded
            );
        } else {
            assert!(
                store
                    .retry_task_by_coordinator(&room, &turn, &id, "Cannot skip the user")
                    .is_err()
            );
        }
    }
    Ok(())
}

#[test]
fn failure_review_is_bounded_scoped_and_prioritizes_retryable_evidence() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let old = main_turn(&mut store, &room)?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let old_task =
        store.enqueue_task(&room, &old, &bot, "Old failed work", None, TaskCaller::User)?;
    let run = store.begin_task(&room, &old_task, None)?;
    store.finish_run(
        &room,
        &run.run_id,
        BotRunStatus::Failed,
        Some("old turn failure".into()),
    );
    let mut failed_ids = Vec::new();
    for index in 0..board::MAX_TASKS_PER_TURN {
        let id = store.enqueue_task(
            &room,
            &turn,
            &bot,
            &format!("Current request {index}"),
            None,
            TaskCaller::User,
        )?;
        let run = store.begin_task(&room, &id, None)?;
        let output = store.run_mut(&room, &run.run_id).unwrap();
        output.output = "多字节部分结果：\"\n".repeat(5000);
        output.diagnostics = "authentication required\n".repeat(1000);
        let status = if index == board::MAX_TASKS_PER_TURN - 1 {
            BotRunStatus::Failed
        } else {
            BotRunStatus::Interrupted
        };
        store.finish_run(
            &room,
            &run.run_id,
            status,
            Some("请登录；authentication required".repeat(100)),
        );
        failed_ids.push(id);
    }
    let review = store.conversations[0].failure_review(&turn).unwrap();
    assert!(review.len() <= 24 * 1024);
    assert!(!review.contains(&old_task));
    let lines = review
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(
        lines[0]["tasks"].as_array().unwrap().len(),
        board::MAX_TASKS_PER_TURN
    );
    assert_eq!(lines[0]["tasks"][0]["task_id"], *failed_ids.last().unwrap());
    assert_eq!(lines[0]["tasks"][0]["eligible"], true);
    assert_eq!(lines[1]["task_id"], *failed_ids.last().unwrap());
    assert_eq!(lines[1]["cli_issue"], "CLI 未登录");
    assert!(
        lines[1]["request"]
            .as_str()
            .unwrap()
            .starts_with("Current request")
    );
    assert!(!lines[1]["partial_output"].as_str().unwrap().is_empty());
    Ok(())
}

#[test]
fn unlaunched_retry_outcomes_do_not_reappear_in_manual_work_or_current_evidence() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    for reassign in [false, true] {
        let id = store.enqueue_task(
            &room,
            &turn,
            &alpha,
            "Original work",
            None,
            TaskCaller::User,
        )?;
        let run = store.begin_task(&room, &id, None)?;
        store.run_mut(&room, &run.run_id).unwrap().output = "stale partial output".into();
        store.finish_run(
            &room,
            &run.run_id,
            BotRunStatus::Failed,
            Some("first failure".into()),
        );
        store.retry_task_by_coordinator(&room, &turn, &id, "Obsolete recovery instruction")?;
        assert!(
            store.conversations[0]
                .task(&id)
                .unwrap()
                .pending_coordinator_retry()
                .is_some()
        );
        if reassign {
            store.reassign_task(&room, &id, &beta)?;
        } else {
            store.conversations[0].task_mut(&id).unwrap().finish(
                TaskStatus::Failed,
                Some("Could not dispatch this retry".into()),
            );
            let review = store.conversations[0].failure_review(&turn).unwrap();
            let records = review
                .lines()
                .map(serde_json::from_str::<serde_json::Value>)
                .collect::<serde_json::Result<Vec<_>>>()?;
            let evidence = records
                .iter()
                .find(|record| record["kind"] == "failure_evidence" && record["task_id"] == id)
                .unwrap();
            assert!(evidence["run_id"].is_null());
            assert!(evidence["partial_output"].is_null());
            assert_eq!(evidence["cause"], "Could not dispatch this retry");
            assert_eq!(
                evidence["previous_attempts"][0]["partial_output"],
                "stale partial output"
            );
            store.retry_task(&room, &id)?;
        }
        let task = store.conversations[0].task(&id).unwrap();
        assert!(task.pending_coordinator_retry().is_none());
        assert!(task.coordinator_retries[0].run_id.is_none());
        let retry = store.begin_task(&room, &id, None)?;
        let input = String::from_utf8(retry.native.input)?;
        assert!(!input.contains("Obsolete recovery instruction"));
        assert!(
            store.conversations[0]
                .task(&id)
                .unwrap()
                .coordinator_retries[0]
                .run_id
                .is_none()
        );
        store.finish_run(&room, &retry.run_id, BotRunStatus::Succeeded, None);
    }
    Ok(())
}

#[test]
fn reassign_and_cancel_preserve_task_history_and_dependencies() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let root = store.enqueue_task(&room, &turn, &alpha, "Build", None, TaskCaller::User)?;
    let work = store.enqueue_task(&room, &turn, &alpha, "Test", None, TaskCaller::User)?;
    store.set_task_dependencies(&room, &work, vec![root.clone()])?;
    assert!(store.reassign_task(&room, &work, &alpha).is_err());
    store.reassign_task(&room, &work, &beta)?;
    let task = store.conversations[0].task(&work).unwrap();
    assert_eq!(task.bot_id, beta);
    assert_eq!(task.depends_on, [root.clone()]);
    assert!(task.fresh_retry);
    let running = store.begin_task(&room, &root, None)?;
    store.apply_worker_action(
        &room,
        &running.run_id,
        &WorkerAction::Ask {
            topic: None,
            context: None,
            recommended: None,
            task_id: root.clone(),
            question: "Proceed?".into(),
            options: vec!["Yes".into()],
            allow_text: false,
        },
    )?;
    store.finish_run(&room, &running.run_id, BotRunStatus::Succeeded, None);
    store.reassign_task(&room, &root, &beta)?;
    let task = store.conversations[0].task(&root).unwrap();
    assert!(task.question.is_none() && task.run_id.is_none());
    assert!(
        store.conversations[0]
            .runs
            .iter()
            .any(|run| run.id == running.run_id)
    );
    store.cancel_waiting_task(&room, &root)?;
    assert_eq!(
        store.conversations[0].task(&root).unwrap().status,
        TaskStatus::Cancelled
    );
    assert!(store.cancel_waiting_task(&room, &root).is_err());
    Ok(())
}

#[test]
fn deleting_assistant_requires_resolving_tasks_and_removes_memberships() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    store.conversations[0].direct_bot_id = Some(alpha.clone());
    let task = store.enqueue_task(&room, &turn, &alpha, "Build", None, TaskCaller::User)?;
    assert!(store.delete_definition(&alpha).is_err());
    let run = store.begin_task(&room, &task, None)?;
    store.apply_worker_action(
        &room,
        &run.run_id,
        &WorkerAction::Ask {
            topic: None,
            context: None,
            recommended: None,
            task_id: task.clone(),
            question: "Proceed?".into(),
            options: vec!["Yes".into()],
            allow_text: false,
        },
    )?;
    store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None);
    assert!(store.delete_definition(&alpha).is_err());
    store.reassign_task(&room, &task, &beta)?;
    store.delete_definition(&alpha)?;
    assert!(!store.conversations[0].members.contains(&alpha));
    assert!(store.conversations[0].direct_bot_id.is_none());
    assert_eq!(store.conversations[0].task(&task).unwrap().bot_id, beta);
    assert!(
        store.conversations[0]
            .runs
            .iter()
            .any(|run| run.bot_id == alpha)
    );
    Ok(())
}

#[test]
fn enqueue_keeps_shared_historical_tasks_and_sequence_monotonic() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let first = store.enqueue_task(&room, &turn, &bot, "First", None, TaskCaller::User)?;
    let snapshot = store.clone();
    let second = store.enqueue_task(&room, &turn, &bot, "Second", None, TaskCaller::User)?;
    assert!(Arc::ptr_eq(
        &store.conversations[0].tasks[0],
        &snapshot.conversations[0].tasks[0]
    ));
    assert_eq!(store.conversations[0].task(&first).unwrap().seq, 1);
    assert_eq!(store.conversations[0].task(&second).unwrap().seq, 2);
    Ok(())
}

#[test]
fn board_tasks_share_an_assistant_without_sharing_a_live_or_completed_cli_session() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Parallel tasks")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Runner")?;
    let task = |store: &mut BotStore, title| {
        store.enqueue_task(&room, &turn, &bot, title, None, TaskCaller::Coordinator)
    };
    let first = task(&mut store, "First")?;
    let second = task(&mut store, "Second")?;
    let third = task(&mut store, "Third")?;
    let a = store.begin_task(&room, &first, None)?;
    let b = store.begin_task(&room, &second, None)?;
    assert_ne!(a.run_id, b.run_id);
    assert!(store.begin_task(&room, &first, None).is_err());
    let session = "71362bcd-d3ca-4306-a11d-90b1b83e2226";
    BotOutputParser::new(BotCli::Codex).stdout(
        store.run_mut(&room, &b.run_id).unwrap(),
        format!("{{\"type\":\"thread.started\",\"thread_id\":\"{session}\"}}\n").as_bytes(),
    );
    assert_eq!(
        store.run_mut(&room, &b.run_id).unwrap().native_session_id(),
        Some(session)
    );
    assert!(store.finish_run(&room, &b.run_id, BotRunStatus::Succeeded, None));
    let c = store.begin_task(&room, &third, None)?;
    assert!(!c.native.args.iter().any(|arg| arg == session));
    assert_eq!(
        store.conversations[0].task(&first).unwrap().status,
        TaskStatus::Running
    );
    Ok(())
}

#[test]
fn same_bot_in_two_conversations_saves_progress_and_cancellation_independently() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    let bot = local_bot(&mut store, "Runner")?;
    let a = store.create_conversation("First")?;
    let b = store.create_conversation("Second")?;
    let (task_a, first) = start_local_task(&mut store, &a, &bot, "First request")?;
    let (task_b, second) = start_local_task(&mut store, &b, &bot, "Second request")?;
    assert_ne!(first.run_id, second.run_id);
    assert!(!String::from_utf8(second.native.input)?.contains("First request"));
    store.save()?;

    let mut parser = BotOutputParser::new(first.cli);
    parser.stdout(
        store.run_mut(&a, &first.run_id).unwrap(),
        b"{\"type\":\"item.started\",\"item\":{\"type\":\"command_execution\",\"id\":\"cmd\",\"command\":\"check\"}}\n",
    );
    store.apply_worker_action(
        &a,
        &first.run_id,
        &WorkerAction::Progress {
            task_id: task_a.clone(),
            status: ReportedStatus::Working,
            message: "Checking".into(),
        },
    )?;
    store.save()?;

    // A command completes between the report checkpoint and the other room's stop.
    parser.stdout(
        store.run_mut(&a, &first.run_id).unwrap(),
        b"{\"type\":\"item.completed\",\"item\":{\"type\":\"command_execution\",\"id\":\"cmd\",\"command\":\"check\",\"aggregated_output\":\"checked\",\"exit_code\":0}}\n",
    );
    assert!(store.finish_run(&b, &second.run_id, BotRunStatus::Cancelled, None));
    store.save()?;
    assert!(
        store
            .run_mut(&a, &first.run_id)
            .unwrap()
            .status
            .is_running()
    );
    assert!(store.finish_run(&a, &first.run_id, BotRunStatus::Succeeded, None));
    store.save()?;

    let (mut saved, _other_lease) = BotStore::open_in(dir.path())?;
    let run = saved.run_mut(&a, &first.run_id).unwrap();
    assert_eq!(run.activity.len(), 2);
    assert_eq!(run.activity[0].kind, ActivityKind::Command);
    assert_eq!(run.activity[0].running, Some(false));
    assert_eq!(
        run.activity[0].command_result.as_ref().unwrap().output,
        "checked"
    );
    assert_eq!(run.activity[1].kind, ActivityKind::Report);
    assert_eq!(
        saved.conversations[0].task(&task_a).unwrap().status,
        TaskStatus::Succeeded
    );
    assert_eq!(
        saved.conversations[1].task(&task_b).unwrap().status,
        TaskStatus::Cancelled
    );
    assert!(
        saved
            .run_mut(&b, &second.run_id)
            .unwrap()
            .activity
            .is_empty()
    );
    Ok(())
}

fn progress(task: &str, message: &str) -> WorkerAction {
    WorkerAction::Progress {
        task_id: task.into(),
        status: ReportedStatus::Working,
        message: message.into(),
    }
}

#[test]
fn manual_retry_after_progress_does_not_block_another_room_or_handoff() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    let worker = local_bot(&mut store, "Worker")?;
    let reviewer = local_bot(&mut store, "Reviewer")?;
    let a = store.create_conversation("Experiment")?;
    let b = store.create_conversation("Other room")?;
    let (task, first) = start_local_task(&mut store, &a, &worker, "Measure")?;
    let (other, parallel) = start_local_task(&mut store, &b, &worker, "Build")?;
    store.apply_worker_action(&a, &first.run_id, &progress(&task, "before interruption"))?;
    store.finish_run(&a, &first.run_id, BotRunStatus::Cancelled, None);
    store.save()?;
    let retry = store.transaction(|s| {
        s.retry_task(&a, &task)?;
        s.begin_task(&a, &task, None)
    })?;
    // First flush only text. The next flush also carries a new CLI event.
    store
        .run_mut(&a, &retry.run_id)
        .unwrap()
        .output
        .push_str("resumed");
    let save = store.start_checkpoint(runtime.handle())?;
    let mut parser = BotOutputParser::new(retry.cli);
    parser.stdout(
        store.run_mut(&a, &retry.run_id).unwrap(),
        b"{\"type\":\"item.started\",\"item\":{\"type\":\"command_execution\",\"id\":\"cmd\",\"command\":\"test\"}}\n",
    );
    store.apply_worker_action(&b, &parallel.run_id, &progress(&other, "other progress"))?;
    runtime.block_on(save)??;
    assert!(store.finish_checkpoint());
    runtime.block_on(store.start_checkpoint(runtime.handle())?)??;
    assert!(store.finish_checkpoint());
    // A CLI may report fractional milliseconds. Reloading the checkpoint must
    // not look like another writer edited the command before the next report.
    parser.stdout(
        store.run_mut(&a, &retry.run_id).unwrap(),
        br#"{"type":"item.completed","item":{"type":"command_execution","id":"cmd","command":"test","aggregated_output":"verified","exit_code":0,"duration_ms":9.3}}
"#,
    );
    let save = store.start_checkpoint(runtime.handle())?;
    store.apply_worker_action(&a, &retry.run_id, &progress(&task, "after retry"))?;
    runtime.block_on(save)??;
    assert!(store.finish_checkpoint());
    runtime.block_on(store.start_checkpoint(runtime.handle())?)??;
    assert!(store.finish_checkpoint());
    let child = store.transaction(|s| {
        let action = delegate_action(&task, "@Reviewer", "Review measurements");
        let id = delegated_id(s.apply_worker_action(&a, &retry.run_id, &action)?);
        s.finish_run(&a, &retry.run_id, BotRunStatus::Succeeded, None);
        Ok(id)
    })?;
    let (mut disk, _guard) = BotStore::open_in(dir.path())?;
    assert_eq!(disk.conversations[0].task(&child).unwrap().bot_id, reviewer);
    assert_eq!(
        disk.conversations[1]
            .task(&other)
            .unwrap()
            .progress
            .as_deref(),
        Some("other progress")
    );
    let old = disk.run_mut(&a, &first.run_id).unwrap();
    assert_eq!(old.activity.len(), 1);
    assert_eq!(old.activity[0].kind, ActivityKind::Report);
    assert!(old.activity[0].text.ends_with("before interruption"));
    let new = disk.run_mut(&a, &retry.run_id).unwrap();
    assert_eq!(new.activity.len(), 2);
    assert_eq!(new.activity[0].kind, ActivityKind::Command);
    assert_eq!(
        new.activity[0].command_result.as_ref().unwrap().output,
        "verified"
    );
    assert_eq!(new.activity[0].duration_seconds, Some(9.3 / 1000.));
    assert!(new.activity[1].text.ends_with("after retry"));
    Ok(())
}

#[test]
fn reassignment_and_followup_keep_each_attempts_progress_separate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, _lease) = BotStore::open_in(dir.path())?;
    let first = local_bot(&mut store, "First")?;
    let next = local_bot(&mut store, "Second")?;
    let room = store.create_conversation("Reassign")?;
    let (task, initial) = start_local_task(&mut store, &room, &first, "Inspect")?;
    store.apply_worker_action(&room, &initial.run_id, &progress(&task, "first report"))?;
    store.finish_run(&room, &initial.run_id, BotRunStatus::Failed, None);
    store.save()?;
    let replacement = store.transaction(|s| {
        s.reassign_task(&room, &task, &next)?;
        s.begin_task(&room, &task, None)
    })?;
    let session = Uuid::new_v4().to_string();
    store
        .run_mut(&room, &replacement.run_id)
        .unwrap()
        .session_id = Some(session.clone());
    store.apply_worker_action(
        &room,
        &replacement.run_id,
        &progress(&task, "second report"),
    )?;
    store.finish_run(&room, &replacement.run_id, BotRunStatus::Succeeded, None);
    store.save()?;
    let followup = store.transaction(|s| {
        s.continue_task(&room, &task, "Explain")?;
        s.begin_task(&room, &task, None)
    })?;
    assert!(followup.native.args.contains(&session));
    store.apply_worker_action(&room, &followup.run_id, &progress(&task, "followup"))?;
    store.save()?;
    let saved = BotStore::load_from(&dir.path().join(STATE_FILE), false)?;
    let runs = &saved.conversations[0].runs;
    assert_eq!(runs[0].activity.len(), 1);
    assert!(runs[0].activity[0].text.ends_with("first report"));
    assert!(runs[1].activity.is_empty());
    assert_eq!(runs[2].activity.len(), 2);
    assert!(runs[2].activity[0].text.ends_with("second report"));
    assert!(runs[2].activity[1].text.ends_with("followup"));
    Ok(())
}

#[tokio::test]
async fn concurrent_windows_recover_only_the_exited_room_and_allow_handoff() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut left, lease) = BotStore::open_in(dir.path())?;
    let worker = local_bot(&mut left, "Worker")?;
    local_bot(&mut left, "Review")?;
    let a = left.create_conversation("First")?;
    let b = left.create_conversation("Second")?;
    left.save()?;
    let (mut right, _guard) = BotStore::open_in(dir.path())?;
    let (task, first) = left.transaction(|s| start_local_task(s, &a, &worker, "Produce"))?;
    let (peer, second) = right.transaction(|s| start_local_task(s, &b, &worker, "Unrelated"))?;
    left.apply_worker_action(&a, &first.run_id, &progress(&task, "interrupted work"))?;
    right.apply_worker_action(&b, &second.run_id, &progress(&peer, "in flight"))?;
    let rt = tokio::runtime::Handle::current();
    let l = left.start_checkpoint(&rt)?;
    let r = right.start_checkpoint(&rt)?;
    l.await??;
    r.await??;
    left.finish_checkpoint();
    right.finish_checkpoint();
    drop((left, lease));

    let (mut reopened, _lease) = BotStore::open_in(dir.path())?;
    let interrupted = &reopened.conversations[0];
    assert!(interrupted.needs_exit_check(interrupted.task(&task).unwrap()));
    assert_eq!(
        interrupted.task(&task).unwrap().progress.as_deref(),
        Some("interrupted work")
    );
    assert!(reopened.retry_task(&a, &task).is_err());
    let active = reopened.conversations[1].task(&peer).unwrap();
    assert_eq!(active.progress.as_deref(), Some("in flight"));
    assert_eq!(active.status, TaskStatus::Running);
    let resumed = reopened.transaction(|s| {
        let room = &mut s.conversations[0];
        room.confirm_stopped(&task, &first.run_id)?;
        Arc::make_mut(&mut room.turns[0]).status = BotRunStatus::Running;
        s.retry_task(&a, &task)?;
        s.begin_task(&a, &task, None)
    })?;
    reopened.apply_worker_action(&a, &resumed.run_id, &progress(&task, "recovered"))?;
    let flush = reopened.start_checkpoint(&rt)?;
    right.apply_worker_action(&b, &second.run_id, &progress(&peer, "complete"))?;
    right.finish_run(&b, &second.run_id, BotRunStatus::Succeeded, None);
    right.save()?;
    flush.await??;
    let review = reopened.transaction(|s| {
        let action = delegate_action(&task, "@Review", "Check recovered work");
        let child = delegated_id(s.apply_worker_action(&a, &resumed.run_id, &action)?);
        s.finish_run(&a, &resumed.run_id, BotRunStatus::Succeeded, None);
        s.begin_task(&a, &child, None)
    })?;
    let prompt = String::from_utf8(review.native.input)?;
    assert!(prompt.contains("recovered") && !prompt.contains(&peer));
    reopened.finish_run(&a, &review.run_id, BotRunStatus::Succeeded, None);
    reopened.save()?;
    let saved = BotStore::load_from(&dir.path().join(STATE_FILE), false)?;
    let runs = &saved.conversations[0].runs;
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].status, BotRunStatus::Interrupted);
    assert_eq!(runs[1].status, BotRunStatus::Succeeded);
    assert_eq!(runs[2].status, BotRunStatus::Succeeded);
    assert_eq!(
        saved.conversations[0].tasks[1].parent_task_id(),
        Some(task.as_str())
    );
    let active = saved.conversations[1].task(&peer).unwrap();
    assert_eq!(active.status, TaskStatus::Succeeded);
    assert_eq!(active.progress.as_deref(), Some("complete"));
    Ok(())
}

#[test]
fn loading_legacy_task_activity_moves_only_older_unanchored_events_once() -> Result<()> {
    let mut store = BotStore::default();
    let bot = local_bot(&mut store, "Runner")?;
    let room = store.create_conversation("Retry")?;
    let (task, first) = start_local_task(&mut store, &room, &bot, "Check")?;
    store.finish_run(&room, &first.run_id, BotRunStatus::Failed, None);
    store.retry_task(&room, &task)?;
    let second = store.begin_task(&room, &task, None)?;
    let command = |name: &str| BotActivity {
        reply_offset: Some(0),
        running: Some(true),
        ..BotActivity::observed(ActivityKind::Command, name.into())
    };
    // Older files can have task-level history left on a previous run.
    store.run_mut(&room, &first.run_id).unwrap().activity = vec![
        command("first"),
        BotActivity::observed(ActivityKind::Note, "note".into()),
    ];
    store.run_mut(&room, &second.run_id).unwrap().activity = vec![
        command("second"),
        BotActivity::observed(ActivityKind::Report, "report".into()),
    ];
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(STATE_FILE);
    let mut legacy = serde_json::to_value(&store)?;
    legacy["conversations"][0]["runs"][1]
        .as_object_mut()
        .unwrap()
        .remove("preserve_prior_activity");
    serde_json::to_writer(File::create(&path)?, &legacy)?;
    let loaded = BotStore::load_from(&path, false)?;
    let runs = &loaded.conversations[0].runs;
    assert_eq!(runs[0].activity.len(), 1);
    assert_eq!(runs[0].activity[0].text, "first");
    assert_eq!(runs[0].activity[0].running, Some(false));
    assert_eq!(runs[1].activity[1].running, Some(true));
    assert_eq!(
        runs[1]
            .activity
            .iter()
            .map(|event| event.text.as_str())
            .collect::<Vec<_>>(),
        ["note", "second", "report"]
    );
    serde_json::to_writer(File::create(&path)?, &loaded)?;
    assert_eq!(
        serde_json::to_value(BotStore::load_from(&path, false)?)?,
        serde_json::to_value(&loaded)?
    );
    Ok(())
}

#[test]
fn withdrawing_the_last_interrupted_branch_settles_the_turn_without_changing_the_run() -> Result<()>
{
    let mut store = BotStore::default();
    let room = store.create_conversation("Withdraw")?;
    let bot = local_bot(&mut store, "Runner")?;
    let (task, run) = start_local_task(&mut store, &room, &bot, "First")?;
    let turn = store.conversations[0].task(&task).unwrap().turn_id.clone();
    let child = store.enqueue_task(&room, &turn, &bot, "Next", None, TaskCaller::Coordinator)?;
    store.set_task_dependencies(&room, &child, vec![task.clone()])?;
    store.conversations[0].bind_queued(&child, "binding")?;
    store.recover_interrupted();
    let thread = &mut store.conversations[0];
    thread.acknowledge_interruption(&task, Some(&run.run_id))?;
    assert_eq!(thread.task(&child).unwrap().status, TaskStatus::Cancelled);
    assert_eq!(thread.turns[0].status, BotRunStatus::Cancelled);
    assert!(thread.turns[0].finished_at.is_some());
    assert_eq!(thread.runs[0].status, BotRunStatus::Interrupted);
    assert!(thread.runs[0].finished_at.is_none());
    let expected = serde_json::to_value(&thread.turns[0])?;
    let old = thread.turn_mut(&turn).unwrap();
    old.status = BotRunStatus::Interrupted;
    old.detail = "旧的中断提示".into();
    old.finished_at = None;
    thread.migrate_tasks();
    assert_eq!(serde_json::to_value(&thread.turns[0])?, expected);
    Ok(())
}

#[test]
fn keeps_cli_activity_at_the_corresponding_reply_boundary() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let task = store.enqueue_task(&room, &turn, &bot, "Inspect", None, TaskCaller::User)?;
    let id = store.begin_task(&room, &task, None)?.run_id;
    let run = store.run_mut(&room, &id).unwrap();
    let mut parser = BotOutputParser::new(BotCli::Codex);
    parser.stdout(run, concat!(
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"开始检查。\"}}\n",
        "{\"type\":\"item.started\",\"item\":{\"id\":\"command\",\"type\":\"command_execution\",\"command\":\"git status\"}}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"检查完成。\"}}\n",
        "{\"type\":\"item.completed\",\"item\":{\"id\":\"command\",\"type\":\"command_execution\",\"command\":\"git status\"}}\n",
    ).as_bytes());
    assert_eq!(run.activity.len(), 1);
    assert_eq!(run.activity[0].running, Some(false));
    let offset = run.activity[0].reply_offset.unwrap();
    assert_eq!(run.output[..offset].trim(), "开始检查。");
    assert_eq!(run.output[offset..].trim(), "检查完成。");
    let stored: BotRun = serde_json::from_slice(&serde_json::to_vec(run)?)?;
    assert_eq!(stored.activity[0].reply_offset, Some(offset));
    Ok(())
}

#[test]
fn command_results_match_parallel_calls_without_becoming_replies_or_actions() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Commands")?;
    let bot = local_bot(&mut store, "Alpha")?;
    let (_, invocation) = start_local_task(&mut store, &room, &bot, "Inspect")?;
    let run = store.run_mut(&room, &invocation.run_id).unwrap();
    let mut parser = BotOutputParser::new(BotCli::Codex);
    let events = [
        serde_json::json!({"type":"item.started","item":{"id":"a","type":"command_execution","command":"first","aggregated_output":""}}),
        serde_json::json!({"type":"item.started","item":{"id":"b","type":"command_execution","command":"second"}}),
        serde_json::json!({"type":"item.updated","item":{"id":"b","type":"command_execution","aggregated_output":"wait"}}),
        serde_json::json!({"type":"item.completed","item":{"id":"b","type":"command_execution","aggregated_output":"\u{1b}[31m出错\u{1b}[0m\r\n\tline 2","exit_code":2,"duration_ms":341}}),
        serde_json::json!({"type":"item.completed","item":{"id":"a","type":"command_execution","command":"first","aggregated_output":"","exit_code":0}}),
        serde_json::json!({"type":"item.completed","item":{"id":"c","type":"command_execution","command":"third","aggregated_output":format!("{}{{}}",board::ACTION_PREFIX),"status":"failed"}}),
    ];
    for (i, event) in events.iter().enumerate() {
        for fragment in format!("{event}\n").as_bytes().chunks(7) {
            parser.stdout(run, fragment);
        }
        if i == 2 {
            assert_eq!(run.activity[1].running, Some(true));
            assert_eq!(
                run.activity[1].command_result.as_ref().unwrap().output,
                "wait"
            );
        }
    }
    assert!(run.output.is_empty() && parser.take_actions().is_empty());
    assert!(!run.diagnostics.contains("出错"));
    assert_eq!(run.activity.len(), 3);
    let first = run.activity[0].command_result.as_ref().unwrap();
    assert!(first.output.is_empty() && !first.failed);
    assert_eq!(first.exit_code, Some(0));
    let second = run.activity[1].command_result.as_ref().unwrap();
    assert_eq!(second.output, "出错\n\tline 2");
    assert_eq!(second.exit_code, Some(2));
    assert!(second.failed);
    assert_eq!(run.activity[1].duration_seconds, Some(0.341));
    assert!(run.activity[2].command_result.as_ref().unwrap().failed);
    Ok(())
}

#[test]
fn command_results_from_other_clis_attach_to_the_right_activity() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Commands")?;
    let bot = local_bot(&mut store, "Alpha")?;
    let (_, invocation) = start_local_task(&mut store, &room, &bot, "Inspect")?;
    let run = store.run_mut(&room, &invocation.run_id).unwrap();
    for (cli, data) in [
        (
            BotCli::Claude,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"check"},"id":"c"},{"type":"tool_use","name":"Read","input":{},"id":"r"}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"r","content":"private file"},{"type":"tool_result","tool_use_id":"c","content":[{"type":"text","text":"failure"}],"is_error":true}]}}"#,
        ),
        (
            BotCli::Pi,
            r#"{"type":"tool_execution_start","toolName":"bash","args":{"command":"check"},"toolCallId":"p"}
{"type":"tool_execution_update","toolCallId":"p","partialResult":{"content":[{"type":"text","text":"partial"}]}}
{"type":"tool_execution_end","toolCallId":"p","result":{"content":[{"type":"text","text":"failure"}]},"durationMs":130,"isError":true}"#,
        ),
        (
            BotCli::OpenCode,
            r#"{"type":"tool_use","part":{"tool":"bash","callID":"o","state":{"input":{"command":"check"},"output":"failure","status":"completed","metadata":{"exit":1}}}}"#,
        ),
        (
            BotCli::Dsh,
            r#"{"type":"tool_call","tool":"bash","input":{"command":"check"},"callId":"d"}
{"type":"tool_result","callId":"d","result":"failure","status":"error"}"#,
        ),
    ] {
        run.activity.clear();
        let mut parser = BotOutputParser::new(cli);
        parser.stdout(run, format!("{data}\n").as_bytes());
        let entry = &run.activity[0];
        assert_eq!(entry.text, "命令：check");
        assert_eq!(entry.running, Some(false));
        let result = entry.command_result.as_ref().unwrap();
        assert_eq!(result.output, "failure");
        assert!(result.failed);
        assert!(
            run.activity[1..]
                .iter()
                .all(|event| event.command_result.is_none())
        );
        assert!(run.output.is_empty());
    }
    Ok(())
}

#[test]
fn command_output_limits_preserve_recent_errors_and_legacy_status() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Commands")?;
    let bot = local_bot(&mut store, "Alpha")?;
    let (_, invocation) = start_local_task(&mut store, &room, &bot, "Inspect")?;
    let run = store.run_mut(&room, &invocation.run_id).unwrap();
    let mut parser = BotOutputParser::new(BotCli::Codex);
    for i in 0..20 {
        let event = serde_json::json!({"type":"item.completed","item":{"id":i.to_string(),"type":"command_execution","command":"check","aggregated_output":format!("start{}end","中文".repeat(4000)),"exit_code":1}});
        parser.stdout(run, format!("{event}\n").as_bytes());
    }
    let results: Vec<_> = run
        .activity
        .iter()
        .filter_map(|a| a.command_result.as_ref())
        .collect();
    assert_eq!(results.len(), 20);
    assert!(
        results
            .iter()
            .all(|r| r.failed && r.output.len() <= 16 * 1024)
    );
    assert!(results.iter().map(|r| r.output.len()).sum::<usize>() <= 128 * 1024);
    let latest = &results.last().unwrap().output;
    assert!(latest.starts_with("start") && latest.contains("省略") && latest.ends_with("end"));
    let old: BotActivity = serde_json::from_str(r#"{"at":1,"kind":"command","text":"check"}"#)?;
    assert!(old.command_result.is_none());
    assert!(serde_json::to_value(old)?.get("command_result").is_none());
    Ok(())
}

#[test]
fn concurrent_cli_items_finish_the_correct_activity() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let task = store.enqueue_task(&room, &turn, &bot, "Inspect", None, TaskCaller::User)?;
    let invocation = store.begin_task(&room, &task, None)?;
    let run = store.run_mut(&room, &invocation.run_id).unwrap();
    let mut parser = BotOutputParser::new(BotCli::Codex);
    for (event, id, command, duration) in [
        ("item.started", "a", "first", None),
        ("item.started", "b", "second", None),
        ("item.completed", "a", "first", Some(325)),
    ] {
        let mut line = serde_json::to_vec(
            &serde_json::json!({"type":event,"item":{"id":id,"type":"command_execution","command":command,"duration_ms":duration}}),
        )?;
        line.push(b'\n');
        parser.stdout(run, &line);
    }
    assert_eq!(run.activity.len(), 2);
    assert_eq!(run.activity[0].kind, ActivityKind::Command);
    assert_eq!(run.activity[0].duration_seconds, Some(0.325));
    assert_eq!(run.activity[0].running, Some(false));
    assert_eq!(run.activity[1].running, Some(true));
    Ok(())
}

#[test]
fn output_activity_keeps_last_200_real_events() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let bot = local_bot(&mut store, "Alpha")?;
    let id = store.enqueue_task(&room, &turn, &bot, "Inspect", None, TaskCaller::User)?;
    let invocation = store.begin_task(&room, &id, None)?;
    let run = store.run_mut(&room, &invocation.run_id).unwrap();
    let mut parser = BotOutputParser::new(BotCli::Codex);
    for i in 0..205 {
        let line = format!(
            "{{\"type\":\"item.started\",\"item\":{{\"type\":\"command_execution\",\"command\":\"echo {i}\"}}}}\n"
        );
        parser.stdout(run, line.as_bytes());
    }
    assert_eq!(run.activity.len(), 200);
    assert_eq!(run.activity.first().unwrap().text, "命令：echo 5");
    assert_eq!(run.activity.last().unwrap().text, "命令：echo 204");
    Ok(())
}

#[test]
fn structured_handoffs_are_persisted_and_bounded() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let id = store.enqueue_task(&room, &turn, &alpha, "Build", None, TaskCaller::User)?;
    let invocation = store.begin_task(&room, &id, None)?;
    let mut action = delegate_action(&id, "@Beta", "Verify");
    if let WorkerAction::Delegate {
        outputs,
        evidence,
        open_items,
        ..
    } = &mut action
    {
        *outputs = Some("artifact".into());
        *evidence = Some("digest".into());
        *open_items = Some("scan".into());
    }
    let child = delegated_id(store.apply_worker_action(&room, &invocation.run_id, &action)?);
    let task = store.conversations[0].task(&child).unwrap();
    assert_eq!(task.bot_id, beta);
    assert_eq!(
        task.handoff.as_ref().unwrap().evidence.as_deref(),
        Some("digest")
    );
    if let WorkerAction::Delegate {
        evidence, request, ..
    } = &mut action
    {
        *evidence = Some("x".repeat(2049));
        *request = "another".into();
    }
    assert!(
        store
            .apply_worker_action(&room, &invocation.run_id, &action)
            .is_err()
    );
    Ok(())
}

#[test]
fn user_can_approve_pending_delegation_over_round_limit() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("")?;
    let turn = main_turn(&mut store, &room)?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let root = store.enqueue_task(&room, &turn, &alpha, "Build", None, TaskCaller::User)?;
    for index in 0..15 {
        store.enqueue_task(
            &room,
            &turn,
            &beta,
            &format!("Task {index}"),
            None,
            TaskCaller::Coordinator,
        )?;
    }
    let invocation = store.begin_task(&room, &root, None)?;
    let action = delegate_action(&root, "@Beta", "Verify");
    assert_eq!(
        store.apply_worker_action(&room, &invocation.run_id, &action)?,
        WorkerActionEffect::NeedsApproval
    );
    assert_eq!(store.conversations[0].tasks.len(), 16);
    store.finish_run(&room, &invocation.run_id, BotRunStatus::Succeeded, None);
    assert_eq!(
        store.conversations[0].task(&root).unwrap().status,
        TaskStatus::WaitingUser
    );
    let tmp = tempfile::tempdir()?;
    serde_json::to_writer(File::create(tmp.path().join(STATE_FILE))?, &store)?;
    let (reloaded, _guard) = BotStore::open_in(tmp.path())?;
    store = reloaded;
    let children = store.resolve_task_limit(&room, &root, "再允许4项")?;
    assert_eq!(children.len(), 1);
    assert_eq!(store.conversations[0].task(&children[0]).unwrap().seq, 17);
    assert_eq!(store.conversations[0].task_limits[&turn], 20);
    assert!(store.conversations[0].pending_delegations.is_empty());
    assert!(store.resolve_task_limit(&room, &root, "再允许4项").is_err());
    Ok(())
}

#[test]
fn task_board_guards_sender_and_supports_bounded_reciprocal_delegation() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Scope")?;
    let other_room = store.create_conversation("Other scope")?;
    let turn = main_turn(&mut store, &room)?;
    let other_turn = main_turn(&mut store, &other_room)?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta Bot")?;
    let root = store.enqueue_task(
        &room,
        &turn,
        &alpha,
        "Review project",
        None,
        TaskCaller::User,
    )?;
    let other_task = store.enqueue_task(
        &other_room,
        &other_turn,
        &beta,
        "Unrelated request",
        None,
        TaskCaller::Coordinator,
    )?;
    assert_ne!(Uuid::parse_str(&root)?, Uuid::parse_str(&other_task)?);
    let alpha_invocation = store.begin_task(&room, &root, None)?;
    let native = alpha_invocation.native;
    let snapshot = String::from_utf8(native.input)?;
    assert!(snapshot.contains(&root) && snapshot.contains(&alpha_invocation.run_id));
    assert!(snapshot.contains("@Beta Bot"));
    assert!(!snapshot.contains(&other_task));
    assert!(snapshot.contains("\"kind\":\"task_context\""));
    assert!(!snapshot.contains("\"kind\":\"task_board\""));
    assert!(store.conversations[0].runs[0].board_snapshot_size.is_none());

    let action = delegate_action(&root, "@Beta Bot", "Check edge cases");
    assert!(
        store
            .apply_worker_action(&other_room, &alpha_invocation.run_id, &action)
            .is_err()
    );
    let spoof = delegate_action(&other_task, "@Beta Bot", "Check edge cases");
    assert!(
        store
            .apply_worker_action(&room, &alpha_invocation.run_id, &spoof)
            .is_err()
    );
    assert!(
        store
            .apply_worker_action(
                &room,
                &alpha_invocation.run_id,
                &delegate_action(&root, "@Alpha", "Self")
            )
            .is_err()
    );

    let child =
        delegated_id(store.apply_worker_action(&room, &alpha_invocation.run_id, &action)?);
    assert_eq!(
        store.apply_worker_action(&room, &alpha_invocation.run_id, &action)?,
        WorkerActionEffect::Ignored
    );
    let child_task = store.conversations[0].task(&child).unwrap();
    assert_eq!(
        child_task.caller,
        TaskCaller::Assistant {
            task_id: root.clone(),
            run_id: alpha_invocation.run_id.clone(),
            bot_id: alpha.clone(),
            bot_name: "Alpha".into(),
        }
    );
    assert_eq!(child_task.status, TaskStatus::Queued);
    for request in ["Second follow-up", "Third follow-up"] {
        assert!(matches!(
            store.apply_worker_action(
                &room,
                &alpha_invocation.run_id,
                &WorkerAction::Assign {
                    work_paths: Default::default(),
                    task_id: root.clone(),
                    assistant: "@Beta Bot".into(),
                    request: request.into(),
                    model: None,
                }
            )?,
            WorkerActionEffect::Delegated(_)
        ));
    }
    assert!(
        store
            .apply_worker_action(
                &room,
                &alpha_invocation.run_id,
                &WorkerAction::Assign {
                    work_paths: Default::default(),
                    task_id: root.clone(),
                    assistant: "@Beta Bot".into(),
                    request: "Fourth follow-up".into(),
                    model: None,
                }
            )
            .is_err()
    );

    let progress = WorkerAction::Progress {
        task_id: root.clone(),
        status: ReportedStatus::Completed,
        message: "Found the issue".into(),
    };
    assert_eq!(
        store.apply_worker_action(&room, &alpha_invocation.run_id, &progress)?,
        WorkerActionEffect::Updated
    );
    assert_eq!(
        store.conversations[0].task(&root).unwrap().status,
        TaskStatus::Running
    );
    assert!(store.finish_run(
        &room,
        &alpha_invocation.run_id,
        BotRunStatus::Succeeded,
        None
    ));
    assert!(
        store
            .apply_worker_action(&room, &alpha_invocation.run_id, &progress)
            .is_err()
    );

    let beta_invocation = store.begin_task(&room, &child, None)?;
    let snapshot = String::from_utf8(beta_invocation.native.input)?;
    assert!(
        snapshot.contains(&root)
            && snapshot.contains(&child)
            && snapshot.contains("Found the issue")
    );
    assert!(
        store
            .apply_worker_action(
                &room,
                &beta_invocation.run_id,
                &delegate_action(&child, "@Alpha", "Review project")
            )
            .is_err()
    );
    let return_id = delegated_id(store.apply_worker_action(
        &room,
        &beta_invocation.run_id,
        &delegate_action(&child, "@alpha", "Summarize observations"),
    )?);
    assert_eq!(
        store.conversations[0].task(&return_id).unwrap().bot_id,
        alpha
    );
    assert_eq!(
        store.conversations[0]
            .task(&return_id)
            .unwrap()
            .parent_task_id(),
        Some(child.as_str())
    );
    assert!(store.finish_task(
        &room,
        &return_id,
        TaskStatus::Failed,
        Some("Launch rejected".into())
    ));
    assert!(!store.finish_task(&room, &return_id, TaskStatus::Cancelled, None));
    Ok(())
}

#[test]
fn task_board_refresh_is_queued_limited_and_durable_after_restart() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Refresh")?;
    let turn = main_turn(&mut store, &room)?;
    let assistant = local_bot(&mut store, "Reader")?;
    let root = store.enqueue_task(
        &room,
        &turn,
        &assistant,
        "Read task board",
        Some("model-a"),
        TaskCaller::Coordinator,
    )?;
    let first = store.begin_task(&room, &root, None)?;
    let action = WorkerAction::ReadBoard {
        task_id: root.clone(),
    };
    let WorkerActionEffect::Refresh(child) =
        store.apply_worker_action(&room, &first.run_id, &action)?
    else {
        panic!("expected a queued refresh task");
    };
    assert_eq!(
        store.apply_worker_action(&room, &first.run_id, &action)?,
        WorkerActionEffect::Ignored
    );
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));
    let next = store.begin_task(&room, &child, None)?;
    let next_input = String::from_utf8(next.native.input)?;
    assert_eq!(root, child);
    assert!(next_input.contains(&root));
    assert!(next_input.contains("Continue the original assignment"));
    assert!(next_input.contains("\"kind\":\"task_board\""));
    assert!(next_input.contains("Current turn peers"));
    let snapshot_lines = next_input
        .lines()
        .skip_while(|line| !line.contains("\"kind\":\"task_board\""))
        .take_while(|line| line.starts_with('{'))
        .collect::<Vec<_>>();
    let size = store.conversations[0].runs[1].board_snapshot_size.unwrap();
    assert_eq!(size.tasks, 1);
    assert_eq!(size.bytes, snapshot_lines.join("\n").len());
    let WorkerActionEffect::Refresh(second_refresh) = store.apply_worker_action(
        &room,
        &next.run_id,
        &WorkerAction::ReadBoard {
            task_id: child.clone(),
        },
    )?
    else {
        panic!("expected the second queued refresh task");
    };
    assert!(store.finish_run(&room, &next.run_id, BotRunStatus::Succeeded, None));
    let third = store.begin_task(&room, &second_refresh, None)?;
    assert!(
        store
            .apply_worker_action(
                &room,
                &third.run_id,
                &WorkerAction::ReadBoard {
                    task_id: second_refresh.clone()
                }
            )
            .is_err()
    );
    let queued =
        store.enqueue_task(&room, &turn, &assistant, "Recovery", None, TaskCaller::User)?;

    let snapshot = store.clone();
    let run = snapshot.conversations[0]
        .runs
        .iter()
        .find(|run| run.id == third.run_id)
        .unwrap();
    assert!(Arc::ptr_eq(
        run,
        store.conversations[0]
            .runs
            .iter()
            .find(|run| run.id == third.run_id)
            .unwrap()
    ));
    assert_eq!(second_refresh, root);
    assert_eq!(run.task_id.as_deref(), Some(root.as_str()));
    assert!(run.prompt.contains("Continue the original assignment"));
    let tmp = tempfile::tempdir()?;
    serde_json::to_writer(File::create(tmp.path().join(STATE_FILE))?, &store)?;
    let (reloaded, _guard) = BotStore::open_in(tmp.path())?;
    let conversation = &reloaded.conversations[0];
    let restored = conversation.task(&second_refresh).unwrap();
    assert_eq!(restored.status, TaskStatus::Interrupted);
    assert_eq!(
        conversation.task(&queued).unwrap().status,
        TaskStatus::Interrupted
    );
    assert_eq!(restored.parent_task_id(), None);
    let run = conversation
        .runs
        .iter()
        .find(|run| run.id == third.run_id)
        .unwrap();
    assert_eq!(&*restored.request, "Read task board");
    assert_eq!(run.task_id.as_deref(), Some(root.as_str()));
    assert!(!restored.restorable());
    Ok(())
}

#[test]
fn task_snapshot_caps_history_and_keeps_focus_and_parent() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Bounded snapshots")?;
    let old = main_turn(&mut store, &room)?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let long_request = "older task ".repeat(1024);
    for _ in 0..board::MAX_TASKS_PER_TURN {
        store.enqueue_task(&room, &old, &alpha, &long_request, None, TaskCaller::User)?;
    }
    assert!(
        store
            .enqueue_task(&room, &old, &alpha, "Over quota", None, TaskCaller::User)
            .is_err()
    );
    store.cancel_queued_tasks(&room, &old, TaskStatus::Cancelled);
    let current = main_turn(&mut store, &room)?;
    let parent = store.enqueue_task(
        &room,
        &current,
        &alpha,
        "Current parent",
        None,
        TaskCaller::Coordinator,
    )?;
    let worker = store.begin_task(&room, &parent, None)?;
    let child = delegated_id(store.apply_worker_action(
        &room,
        &worker.run_id,
        &delegate_action(&parent, "@Beta", "Current child"),
    )?);
    let room = &store.conversations[0];
    let board = room.board_snapshot(Some(&current), Some(&child));
    assert!(board.len() <= 12 * 1024);
    let mut lines = board.lines();
    let header: serde_json::Value = serde_json::from_str(lines.next().unwrap())?;
    let own: serde_json::Value = serde_json::from_str(lines.next().unwrap())?;
    let caller: serde_json::Value = serde_json::from_str(lines.next().unwrap())?;
    assert!(header["omitted_tasks"].as_u64().unwrap() > 0);
    assert_eq!(own["task_id"], child);
    assert_eq!(caller["task_id"], parent);
    assert_eq!(own["assistant"], "Beta");
    assert_eq!(room.task(&child).unwrap().bot_id, beta);
    assert!(
        room.coordinator_context(Some(&current), conversation::FALLBACK_HISTORY_BYTES)
            .contains(&child)
    );
    Ok(())
}

#[test]
fn assigned_worker_gets_direct_dependencies_and_scheduled_follow_ups() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Task context")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let (old, invocation) = start_local_task(&mut store, &room, &alpha, "Old task request")?;
    store.run_mut(&room, &invocation.run_id).unwrap().output = "Old task result".into();
    assert!(store.finish_run(&room, &invocation.run_id, BotRunStatus::Succeeded, None));

    let turn = main_turn(&mut store, &room)?;
    let main = store.conversations[0].turn_mut(&turn).unwrap();
    main.steer("Only read and verify artifacts")?;
    main.events.push(conversation::TurnEvent {
        proposal_id: None,
        kind: conversation::TurnEventKind::Revision,
        at: config::sync_time(),
        message: "Plan updated".into(),
        task_id: None,
    });
    let mut dependencies = Vec::new();
    for index in 0..24 {
        let id = store.enqueue_task(
            &room,
            &turn,
            &alpha,
            &format!("Prepare artifact {index}"),
            None,
            TaskCaller::Coordinator,
        )?;
        let run = store.begin_task(&room, &id, None)?;
        store.run_mut(&room, &run.run_id).unwrap().output = format!(
            "Conclusion {index}: {} evidence-{index}.md",
            "细节".repeat(3000)
        );
        assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None));
        dependencies.push(id);
    }
    let unrelated = store.enqueue_task(
        &room,
        &turn,
        &alpha,
        "Unrelated current task",
        None,
        TaskCaller::Coordinator,
    )?;
    let run = store.begin_task(&room, &unrelated, None)?;
    store.run_mut(&room, &run.run_id).unwrap().output = "Unrelated current result".into();
    assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None));

    let review = store.enqueue_task(
        &room,
        &turn,
        &beta,
        "Review artifacts",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(&room, &review, dependencies.clone())?;
    let follow_up = store.enqueue_task(
        &room,
        &turn,
        &alpha,
        "Check the review\nPrivate details of that assignment",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(&room, &follow_up, vec![review.clone()])?;

    let run = store.begin_task(&room, &review, None)?;
    let input = String::from_utf8(run.native.input)?;
    assert!(input.contains("User's task") && input.contains("Only read and verify artifacts"));
    assert!(input.contains("\"request_version\":1") && input.contains(&review));
    assert!(input.contains("\"kind\":\"scheduled_follow_up\"") && input.contains(&follow_up));
    assert!(input.contains("@Alpha") && input.ends_with("Review artifacts"));
    assert!(input.len() < 24 * 1024);
    assert!(!input.contains("\"kind\":\"task_board\"") && !input.contains("Current turn peers"));
    for excluded in [
        old.as_str(),
        unrelated.as_str(),
        "Old task result",
        "Unrelated current result",
        "Private details of that assignment",
    ] {
        assert!(!input.contains(excluded), "Unexpected context: {excluded}");
    }
    for (index, id) in dependencies.iter().enumerate() {
        assert!(input.contains(id));
        assert!(input.contains(&format!("Conclusion {index}:")));
        assert!(input.contains(&format!("evidence-{index}.md")));
    }
    Ok(())
}

#[test]
fn peer_models_require_explicit_user_authorization_and_use_their_own_default() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Model authorization")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    store
        .bots
        .iter_mut()
        .find(|bot| bot.id == beta)
        .unwrap()
        .default_model = "beta-default".into();
    let default_turn = main_turn(&mut store, &room)?;
    let default_task = store.enqueue_task(
        &room,
        &default_turn,
        &alpha,
        "Start work",
        None,
        TaskCaller::User,
    )?;
    let first = store.begin_task(&room, &default_task, None)?;
    let unsupported = WorkerAction::Delegate {
        work_paths: Default::default(),
        task_id: default_task.clone(),
        assistant: "@Beta".into(),
        request: "Check".into(),
        model: Some("unrequested-model".into()),
        completed: None,
        outputs: None,
        evidence: None,
        evidence_files: Vec::new(),
        target_task_id: None,
        open_items: None,
    };
    assert!(
        store
            .apply_worker_action(&room, &first.run_id, &unsupported)
            .is_err()
    );
    let child = delegated_id(store.apply_worker_action(
        &room,
        &first.run_id,
        &delegate_action(&default_task, "@Beta", "Check"),
    )?);
    assert_eq!(
        store.conversations[0]
            .task(&child)
            .unwrap()
            .model
            .as_deref(),
        Some("beta-default")
    );
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));

    let scoped_turn = main_turn(&mut store, &room)?;
    let turn = store.conversations[0].turn_mut(&scoped_turn).unwrap();
    turn.prompt = "Use alternate-model for a separate second check.".into();
    turn.model = Some("turn-model".into());
    let task = store.enqueue_task(
        &room,
        &scoped_turn,
        &alpha,
        "Check the first issue",
        Some("turn-model"),
        TaskCaller::User,
    )?;
    let invocation = store.begin_task(&room, &task, None)?;
    let input = String::from_utf8(invocation.native.input)?;
    assert!(
        input.contains("original user request")
            && input.contains("Use alternate-model for a separate second check.")
    );
    let child = delegated_id(store.apply_worker_action(
        &room,
        &invocation.run_id,
        &delegate_action(&task, "@Beta", "First check"),
    )?);
    assert_eq!(
        store.conversations[0]
            .task(&child)
            .unwrap()
            .model
            .as_deref(),
        Some("beta-default")
    );

    let selected_only = WorkerAction::Delegate {
        work_paths: Default::default(),
        task_id: task.clone(),
        assistant: "@Beta".into(),
        request: "Use the coordinator selection".into(),
        model: Some("turn-model".into()),
        completed: None,
        outputs: None,
        evidence: None,
        evidence_files: Vec::new(),
        target_task_id: None,
        open_items: None,
    };
    assert!(
        store
            .apply_worker_action(&room, &invocation.run_id, &selected_only)
            .is_err()
    );

    let explicit = WorkerAction::Assign {
        work_paths: Default::default(),
        task_id: task.clone(),
        assistant: "@Beta".into(),
        request: "Separate second check".into(),
        model: Some("alternate-model".into()),
    };
    let child = delegated_id(store.apply_worker_action(&room, &invocation.run_id, &explicit)?);
    assert_eq!(
        store.conversations[0]
            .task(&child)
            .unwrap()
            .model
            .as_deref(),
        Some("alternate-model")
    );
    Ok(())
}

#[test]
fn invalid_scope_request_cannot_finish_as_a_successful_reply() {
    let mut parser = BotOutputParser::new(BotCli::Codex);
    let mut output = AgentOutput::default();
    let action = format!(
        "CAPTERM_ACTION {}",
        serde_json::json!({
            "type":"update_scope", "task_id":Uuid::new_v4().to_string(), "write_paths":["reports"]
        })
    );
    let event =
        serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":action}});
    parser.stdout_to(
        &mut output,
        format!("{event}\n{{\"type\":\"turn.completed\"}}\n").as_bytes(),
    );
    parser.finish_to(&mut output);
    assert!(parser.take_actions().is_empty());
    assert!(parser.failure().is_some_and(|msg| msg.contains("读写范围")));
}

#[test]
fn actions_are_only_extracted_from_native_assistant_reply_blocks() -> Result<()> {
    let id = Uuid::new_v4().to_string();
    let action = format!(
        "CAPTERM_ACTION {{\"type\":\"progress\",\"task_id\":\"{id}\",\"status\":\"working\",\"message\":\"test progress\"}}"
    );
    let event = |message: serde_json::Value| message.to_string() + "\n";
    let mut parser = BotOutputParser::new(BotCli::Pi);
    let mut output = AgentOutput::default();
    let tool = event(
        serde_json::json!({"type":"message_end","message":{"role":"toolResult","content":[{"type":"text","text":action}]}}),
    );
    let quoted = event(
        serde_json::json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":format!("```text\n{action}\n```")}]}}),
    );
    parser.stdout_to(&mut output, tool.as_bytes());
    parser.stdout_to(&mut output, quoted.as_bytes());
    parser.stderr_to(&mut output, action.as_bytes());
    assert!(parser.take_actions().is_empty());

    let assistant = event(
        serde_json::json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":format!("Visible reply\n{action}")}]}}),
    );
    let assistant = assistant.trim_end().as_bytes();
    parser.stdout_to(&mut output, &assistant[..22]);
    parser.stdout_to(&mut output, &assistant[22..]);
    assert!(parser.take_actions().is_empty());
    parser.finish_to(&mut output);
    assert_eq!(
        parser.take_actions(),
        [WorkerAction::parse_line(&action)?.unwrap()]
    );
    assert_eq!(output.text.matches("CAPTERM_ACTION").count(), 1);
    assert!(output.text.ends_with("Visible reply"));
    assert!(WorkerAction::parse_line(&format!("{action} trailing data")).is_err());

    let mut custom = BotOutputParser::new(BotCli::Custom);
    let mut custom_output = AgentOutput::default();
    custom.stdout_to(&mut custom_output, action.as_bytes());
    custom.finish_to(&mut custom_output);
    assert!(custom.take_actions().is_empty());
    assert_eq!(custom_output.text, action);
    Ok(())
}

#[test]
fn pi_streams_markdown_and_reconciles_authoritative_messages() {
    let mut parser = BotOutputParser::new(BotCli::Pi);
    let mut output = AgentOutput::default();
    let send =
        |parser: &mut BotOutputParser, output: &mut AgentOutput, event: serde_json::Value| {
            parser.stdout_to(output, (event.to_string() + "\n").as_bytes());
        };
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"# Hello "}}),
    );
    assert_eq!(output.text, "# Hello ");
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"world\n\n**bold**"}}),
    );
    assert_eq!(output.text, "# Hello world\n\n**bold**");
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"# Hello world\n\n**bold**!"}}),
    );
    assert_eq!(output.text, "# Hello world\n\n**bold**!");
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"# Hello world\n\n**bold**!"}]}}),
    );
    assert_eq!(output.text, "# Hello world\n\n**bold**!");
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":1,"delta":"Old draft"}}),
    );
    assert_eq!(output.text, "# Hello world\n\n**bold**!\n\nOld draft");
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","thinking":"secret"},{"type":"text","text":"Revised"}]}}),
    );
    assert_eq!(output.text, "# Hello world\n\n**bold**!\n\nRevised");
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"No deltas"}]}}),
    );
    assert_eq!(
        output.text,
        "# Hello world\n\n**bold**!\n\nRevised\n\nNo deltas"
    );
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"agent_end","willRetry":false}),
    );
    parser.finish_to(&mut output);
    assert!(parser.failure().is_none());
}

#[test]
fn pi_stream_hides_split_actions_until_final_message() -> Result<()> {
    let id = Uuid::new_v4().to_string();
    let action = format!(
        "CAPTERM_ACTION {{\"type\":\"progress\",\"task_id\":\"{id}\",\"status\":\"working\",\"message\":\"test\"}}"
    );
    let mut parser = BotOutputParser::new(BotCli::Pi);
    let mut output = AgentOutput::default();
    let send =
        |parser: &mut BotOutputParser, output: &mut AgentOutput, event: serde_json::Value| {
            parser.stdout_to(output, (event.to_string() + "\n").as_bytes());
        };
    for delta in ["visible\nCAP", &action[3..], "\n```\n", &action, "\n```\n"] {
        send(
            &mut parser,
            &mut output,
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":delta}}),
        );
    }
    assert_eq!(output.text.matches("CAPTERM_ACTION").count(), 1);
    assert!(parser.take_actions().is_empty());
    let text = format!("visible\n{action}\n```\n{action}\n```\n");
    send(
        &mut parser,
        &mut output,
        serde_json::json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":text}]}}),
    );
    assert_eq!(output.text.matches("CAPTERM_ACTION").count(), 1);
    assert_eq!(
        parser.take_actions(),
        [WorkerAction::parse_line(&action)?.unwrap()]
    );
    Ok(())
}

fn peer_interrupt(task: &str, target: &str, run: Option<&str>) -> WorkerAction {
    WorkerAction::Interrupt {
        task_id: task.into(),
        target_task_id: target.into(),
        target_run_id: run.map(str::to_owned),
        reason: "Overlapping changes".into(),
    }
}

#[test]
fn peer_assignment_runs_now_but_delegate_and_inspect_wait_for_success() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Peer work")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    local_bot(&mut store, "Beta")?;
    let (root, first) = start_local_task(&mut store, &room, &alpha, "Review")?;
    let action = WorkerAction::parse_line(&format!(r#"CAPTERM_ACTION {{"type":"assign","task_id":"{root}","assistant":"@Beta","request":"Independent check","work_paths":["out/alpha"],"model":null}}"#))?.unwrap();
    let child = delegated_id(store.apply_worker_action(&room, &first.run_id, &action)?);
    assert_eq!(
        store.apply_worker_action(&room, &first.run_id, &action)?,
        WorkerActionEffect::Ignored
    );
    assert_eq!(
        store.conversations[0]
            .task(&child)
            .unwrap()
            .work_paths
            .writes(),
        ["out/alpha"]
    );
    let second = store.begin_task(&room, &child, None)?;
    assert!(std::str::from_utf8(&second.native.input)?.contains(&first.run_id));
    assert!(
        store
            .apply_worker_action(
                &room,
                &second.run_id,
                &peer_interrupt(&child, &root, Some(&first.run_id))
            )
            .is_err()
    );
    let handoff = delegated_id(store.apply_worker_action(
        &room,
        &first.run_id,
        &delegate_action(&root, "@Beta", "Follow up"),
    )?);
    let WorkerActionEffect::Refresh(refresh) = store.apply_worker_action(
        &room,
        &first.run_id,
        &WorkerAction::Inspect {
            task_id: root.clone(),
            target_task_id: child.clone(),
        },
    )?
    else {
        panic!("missing refresh")
    };
    assert!(store.begin_task(&room, &refresh, None).is_err());
    assert!(store.begin_task(&room, &handoff, None).is_err());
    store.apply_worker_action(
        &room,
        &second.run_id,
        &WorkerAction::Progress {
            task_id: child.clone(),
            status: ReportedStatus::Working,
            message: "fresh evidence".into(),
        },
    )?;
    store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None);
    let updated = store.begin_task(&room, &refresh, None)?;
    let text = String::from_utf8(updated.native.input)?;
    assert!(
        text.contains("fresh evidence") && text.contains(&format!("Inspect task {child} first"))
    );
    assert!(text.contains("\"kind\":\"inspected_task\""));
    assert!(!text.contains("\"kind\":\"task_board\"") && !text.contains("Current turn peers"));
    assert_eq!(refresh, root);
    assert!(store.begin_task(&room, &handoff, None).is_err());
    assert_eq!(
        store.apply_worker_action(
            &room,
            &updated.run_id,
            &delegate_action(&root, "@Beta", "Follow up")
        )?,
        WorkerActionEffect::Updated
    );
    assert!(store.finish_run(&room, &updated.run_id, BotRunStatus::Succeeded, None));
    assert!(store.begin_task(&room, &handoff, None).is_ok());
    Ok(())
}

#[test]
fn worker_inspection_preserves_the_original_handoff_and_assignment() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let (source, first) = start_local_task(&mut store, &room, &alpha, "Prepare inputs")?;
    let turn = store.conversations[0]
        .task(&source)
        .unwrap()
        .turn_id
        .clone();
    let unrelated = store.enqueue_task(
        &room,
        &turn,
        &alpha,
        "Unrelated assignment",
        None,
        TaskCaller::Coordinator,
    )?;
    let run = store.begin_task(&room, &unrelated, None)?;
    store.run_mut(&room, &run.run_id).unwrap().output = "Unrelated report".into();
    assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None));

    let assignment = format!(
        "Review the results. {} No performance claims.",
        "x".repeat(2500)
    );
    let mut action = delegate_action(&source, "@Beta", &assignment);
    if let WorkerAction::Delegate {
        completed,
        evidence,
        ..
    } = &mut action
    {
        *completed = Some("CPU checks passed".into());
        *evidence = Some("cummin/G2/card.md".into());
    }
    let reviewer = delegated_id(store.apply_worker_action(&room, &first.run_id, &action)?);
    assert_eq!(store.conversations[0].task(&reviewer).unwrap().bot_id, beta);
    store.run_mut(&room, &first.run_id).unwrap().output = "Source verification results".into();
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));
    let worker = store.begin_task(&room, &reviewer, None)?;
    let WorkerActionEffect::Refresh(refresh) = store.apply_worker_action(
        &room,
        &worker.run_id,
        &WorkerAction::Inspect {
            task_id: reviewer.clone(),
            target_task_id: source.clone(),
        },
    )?
    else {
        panic!("missing inspection");
    };
    assert!(store.finish_run(&room, &worker.run_id, BotRunStatus::Succeeded, None));
    let resumed = store.begin_task(&room, &refresh, None)?;
    let input = String::from_utf8(resumed.native.input)?;
    let records: Vec<serde_json::Value> = input
        .lines()
        .skip(1)
        .take_while(|line| line.starts_with('{'))
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?;
    let record = |kind: &str| {
        records
            .iter()
            .find(|record| record["kind"] == kind)
            .unwrap()
    };
    assert_eq!(record("task_context")["your_task_id"], refresh);
    assert_eq!(record("refreshed_assignment")["task_id"], reviewer);
    assert_eq!(record("refreshed_assignment")["request"], assignment);
    assert_eq!(
        record("direct_handoff")["handoff"]["completed"],
        "CPU checks passed"
    );
    assert_eq!(
        record("direct_handoff")["handoff"]["evidence"],
        "cummin/G2/card.md"
    );
    assert_eq!(record("inspected_task")["run_id"], first.run_id);
    assert_eq!(
        record("inspected_task")["result_excerpt"],
        "Source verification results"
    );
    assert_eq!(
        record("inspected_task")["outgoing_evidence"][0],
        "cummin/G2/card.md"
    );
    assert!(!input.contains(&unrelated) && !input.contains("Unrelated report"));
    Ok(())
}

#[test]
fn peer_stop_checks_turn_run_identity_dependencies_and_late_events() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Scoped stop")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let (older, old) = start_local_task(&mut store, &room, &beta, "Older")?;
    let (root, first) = start_local_task(&mut store, &room, &alpha, "Change")?;
    let turn = store.conversations[0].task(&root).unwrap().turn_id.clone();
    let mut queue =
        |request| store.enqueue_task(&room, &turn, &beta, request, None, TaskCaller::Coordinator);
    let target = queue("conflicting")?;
    let dependent = queue("requires conflict")?;
    let tail = queue("requires dependent")?;
    let independent = queue("independent")?;
    store.set_task_dependencies(&room, &dependent, vec![target.clone()])?;
    store.set_task_dependencies(&room, &tail, vec![dependent.clone()])?;
    let running = store.begin_task(&room, &target, None)?;
    for action in [
        peer_interrupt(&root, &older, Some(&old.run_id)),
        peer_interrupt(&root, &root, Some(&first.run_id)),
        peer_interrupt(&root, &target, Some(&old.run_id)),
        peer_interrupt(&root, &target, None),
        peer_interrupt(&target, &target, Some(&running.run_id)),
    ] {
        assert!(
            store
                .apply_worker_action(&room, &first.run_id, &action)
                .is_err()
        );
    }
    let stop = peer_interrupt(&root, &target, Some(&running.run_id));
    assert_eq!(
        store.apply_worker_action(&room, &first.run_id, &stop)?,
        WorkerActionEffect::Withdrawn
    );
    let thread = &store.conversations[0];
    assert_eq!(
        thread.task(&target).unwrap().interrupted_by,
        std::slice::from_ref(&root)
    );
    assert_eq!(thread.task(&target).unwrap().status, TaskStatus::Running);
    assert_eq!(thread.task(&older).unwrap().status, TaskStatus::Running);
    for id in [&dependent, &tail] {
        assert!(thread.task(id).unwrap().interrupted_by.is_empty());
        assert_eq!(thread.task(id).unwrap().status, TaskStatus::Cancelled);
        assert!(thread.task(id).unwrap().withdrawn.is_some());
    }
    assert!(
        thread
            .turns
            .last()
            .unwrap()
            .events
            .iter()
            .any(|e| e.message.contains("Alpha") && e.message.contains("Overlapping"))
    );
    assert!(store.begin_task(&room, &independent, None).is_err());
    assert!(
        store
            .apply_worker_action(
                &room,
                &running.run_id,
                &delegate_action(&target, "@Alpha", "too late")
            )
            .is_err()
    );
    assert!(store.finish_run(&room, &running.run_id, BotRunStatus::Succeeded, None));
    assert_eq!(
        store.conversations[0].task(&target).unwrap().status,
        TaskStatus::Cancelled
    );
    store.retry_task(&room, &target)?;
    let retry = store.begin_task(&room, &target, None)?;
    assert_ne!(retry.run_id, running.run_id);
    let restored: BotConversation =
        serde_json::from_value(serde_json::to_value(&store.conversations[0])?)?;
    assert_eq!(restored.task(&target).unwrap().interrupted_by, [root]);
    assert!(
        store
            .apply_worker_action(&room, &first.run_id, &stop)
            .is_err()
    );
    store.begin_task(&room, &independent, None)?;
    Ok(())
}

#[test]
fn steering_is_durable_blocks_old_authority_and_never_replays_an_unconfirmed_stop() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Change")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let (root, first) = start_local_task(&mut store, &room, &alpha, "Old task")?;
    let turn = store.conversations[0].task(&root).unwrap().turn_id.clone();
    let target = store.enqueue_task(
        &room,
        &turn,
        &beta,
        "Conflicting",
        None,
        TaskCaller::Coordinator,
    )?;
    let old = store.begin_task(&room, &target, None)?;
    let extra = store.enqueue_task(
        &room,
        &turn,
        &beta,
        "Documentation",
        None,
        TaskCaller::Coordinator,
    )?;
    store.conversations[0].bind_queued(&extra, "binding")?;
    let thread = &mut store.conversations[0];
    let main = thread.turn_mut(&turn).unwrap();
    main.steer("Leave the UI alone")?;
    let request = main.steer("Add docs")?;
    assert!(request.contains("User's task") && request.ends_with("Add docs"));
    assert!(main.steer(&"a".repeat(65536)).is_err());
    assert_eq!(main.request_version(), 2);
    assert!(store.begin_task(&room, &extra, None).is_err());
    let stale = peer_interrupt(&root, &target, Some(&old.run_id));
    assert!(
        store
            .apply_worker_action(&room, &first.run_id, &stale)
            .is_err()
    );
    let thread = &mut store.conversations[0];
    assert!(
        thread
            .withdraw_tasks(&turn, &[target.clone(), "bad".into()], "invalid")
            .is_err()
    );
    assert!(thread.task(&target).unwrap().withdrawn.is_none());
    thread.withdraw_tasks(&turn, std::slice::from_ref(&target), "Stop UI")?;
    thread
        .turn_mut(&turn)
        .unwrap()
        .events
        .push(conversation::TurnEvent {
            proposal_id: None,
            at: 1,
            kind: conversation::TurnEventKind::Revision,
            message: "Change".into(),
            task_id: None,
        });
    assert!(
        store
            .apply_worker_action(
                &room,
                &first.run_id,
                &delegate_action(&root, "@Beta", "obsolete")
            )
            .is_err()
    );
    store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None);
    store.finish_run(
        &room,
        &old.run_id,
        BotRunStatus::Interrupted,
        Some("unknown".into()),
    );
    assert!(store.begin_task(&room, &extra, None).is_err());
    assert!(
        store
            .retry_task_by_coordinator(&room, &turn, &target, "replay")
            .is_err()
    );
    let tmp = tempfile::tempdir()?;
    serde_json::to_writer(File::create(tmp.path().join(STATE_FILE))?, &store)?;
    let (mut reopened, _guard) = BotStore::open_in(tmp.path())?;
    let thread = &mut reopened.conversations[0];
    assert_eq!(thread.turns[0].effective_request(), request);
    assert!(!thread.turns[0].revision_pending());
    assert!(thread.task(&extra).unwrap().restorable());
    assert!(!thread.task(&target).unwrap().restorable());
    assert!(thread.acknowledge_interruption(&target, None).is_err());
    thread.acknowledge_interruption(&target, Some(&old.run_id))?;
    assert_eq!(thread.task(&target).unwrap().status, TaskStatus::Cancelled);
    assert_eq!(
        thread.runs.last().unwrap().status,
        BotRunStatus::Interrupted
    );
    assert!(thread.task(&extra).unwrap().restorable());
    assert_eq!(thread.turns[0].status, BotRunStatus::Interrupted);
    assert!(thread.turns[0].detail.contains("恢复队列"));
    Ok(())
}

#[test]
fn stopping_during_revision_cannot_resurrect_old_queue_on_restart() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("stop")?;
    let bot = local_bot(&mut store, "Alpha")?;
    let (root, run) = start_local_task(&mut store, &room, &bot, "Main")?;
    let turn = store.conversations[0].task(&root).unwrap().turn_id.clone();
    let pending = store.enqueue_task(
        &room,
        &turn,
        &bot,
        "Remaining",
        None,
        TaskCaller::Coordinator,
    )?;
    let thread = &mut store.conversations[0];
    thread.bind_queued(&pending, "original")?;
    thread.turn_mut(&turn).unwrap().steer("replace the plan")?;
    thread.request_turn_stop(&turn);
    assert!(!thread.turns[0].revision_pending());
    assert_eq!(thread.task(&pending).unwrap().status, TaskStatus::Cancelled);
    assert_eq!(thread.task(&root).unwrap().status, TaskStatus::Running);
    assert!(thread.task(&root).unwrap().withdrawn.is_some());
    store.recover_interrupted();
    let thread = &store.conversations[0];
    assert_eq!(thread.task(&root).unwrap().status, TaskStatus::Interrupted);
    assert_eq!(thread.task(&pending).unwrap().status, TaskStatus::Cancelled);
    assert!(!thread.tasks.iter().any(|t| t.restorable()));
    assert!(!store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None));
    Ok(())
}
