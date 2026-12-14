use super::*;
use crate::bot::{
    conversation::{TurnEvent, TurnEventKind},
    tests::{delegate_action, delegated_id, local_bot, start_local_task},
};

#[test]
fn conflicting_delegation_keeps_one_responsible_task_until_review() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    local_bot(&mut store, "Beta")?;
    local_bot(&mut store, "Gamma")?;
    let (root, first) = start_local_task(&mut store, &room, &alpha, "Design")?;
    let accepted = delegate_action(&root, "@Beta", "Review the design");
    let child = delegated_id(store.apply_worker_action(&room, &first.run_id, &accepted)?);
    let conflict = delegate_action(&root, "@Gamma", "Review the design");
    assert_eq!(
        store.apply_worker_action(&room, &first.run_id, &conflict)?,
        WorkerActionEffect::Conflict
    );
    for replay in [&accepted, &conflict] {
        assert_eq!(
            store.apply_worker_action(&room, &first.run_id, replay)?,
            WorkerActionEffect::Ignored
        );
    }
    let conversation = &store.conversations[0];
    assert_eq!(conversation.tasks.len(), 2);
    let turn = conversation.turns[0].id.clone();
    {
        let mut events = conversation.turns[0].pending_handoff_conflicts();
        let event = events.next().context("missing conflict")?;
        assert_eq!(event.task_id.as_deref(), Some(root.as_str()));
        assert!(event.message.contains(&child) && event.message.contains("@Gamma"));
        assert!(events.next().is_none());
    }

    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));
    assert!(store.begin_task(&room, &child, None).is_err());
    store.conversations[0]
        .turn_mut(&turn)
        .unwrap()
        .events
        .push(TurnEvent {
            kind: TurnEventKind::Revision,
            at: crate::config::sync_time(),
            message: "Keep the existing review".into(),
            task_id: None,
        });
    store.begin_task(&room, &child, None)?;
    Ok(())
}

#[test]
fn approval_queue_deduplicates_replayed_handoffs() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let (root, first) = start_local_task(&mut store, &room, &alpha, "Design")?;
    let turn = store.conversations[0].turns[0].id.clone();
    for index in 0..15 {
        store.enqueue_task(
            &room,
            &turn,
            &beta,
            &format!("Independent task {index}"),
            None,
            TaskCaller::Coordinator,
        )?;
    }
    let action = delegate_action(&root, "@Beta", "Review the design");
    assert_eq!(
        store.apply_worker_action(&room, &first.run_id, &action)?,
        WorkerActionEffect::NeedsApproval
    );
    assert_eq!(
        store.apply_worker_action(&room, &first.run_id, &action)?,
        WorkerActionEffect::Ignored
    );
    assert_eq!(store.conversations[0].pending_delegations.len(), 1);
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));
    assert_eq!(
        store.resolve_task_limit(&room, &root, "再允许4项")?.len(),
        1
    );
    Ok(())
}

#[test]
fn inspection_and_preplanned_dependency_share_the_original_handoff_identity() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let (root, first) = start_local_task(&mut store, &room, &alpha, "Design")?;
    let turn = store.conversations[0].turns[0].id.clone();
    let unrelated =
        store.enqueue_task(&room, &turn, &alpha, "Read spec", None, TaskCaller::User)?;
    let planned = store.enqueue_task(
        &room,
        &turn,
        &beta,
        "Review the design",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(&room, &planned, vec![root.clone()])?;
    let action = delegate_action(&root, "@Beta", "Review the design");
    assert_eq!(
        store.apply_worker_action(&room, &first.run_id, &action)?,
        WorkerActionEffect::Ignored
    );

    let handoff = delegated_id(store.apply_worker_action(
        &room,
        &first.run_id,
        &delegate_action(&root, "@Beta", "Review the compatibility notes"),
    )?);
    let WorkerActionEffect::Refresh(refresh) = store.apply_worker_action(
        &room,
        &first.run_id,
        &WorkerAction::Inspect {
            task_id: root.clone(),
            target_task_id: unrelated,
        },
    )?
    else {
        panic!("same-role peer task should be available to inspect");
    };
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));
    let completed = store.begin_task(&room, &handoff, None)?;
    assert!(store.finish_run(&room, &completed.run_id, BotRunStatus::Succeeded, None));
    let inspection = store.begin_task(&room, &refresh, None)?;
    for request in ["Review the design", "Review the compatibility notes"] {
        assert_eq!(
            store.apply_worker_action(
                &room,
                &inspection.run_id,
                &delegate_action(&refresh, "@Beta", request)
            )?,
            WorkerActionEffect::Ignored
        );
    }
    assert_eq!(store.conversations[0].tasks.len(), 5);
    Ok(())
}

#[test]
fn existing_dependency_receives_one_handoff_from_the_successful_run_only() -> Result<()> {
    for retry in [false, true] {
        let mut store = BotStore::default();
        let room = store.create_conversation("Preplanned review")?;
        let alpha = local_bot(&mut store, "Alpha")?;
        let beta = local_bot(&mut store, "Beta")?;
        let (root, first) = start_local_task(&mut store, &room, &alpha, "Design")?;
        let turn = store.conversations[0].turns[0].id.clone();
        let planned = store.enqueue_task(
            &room,
            &turn,
            &beta,
            "Read the card",
            None,
            TaskCaller::Coordinator,
        )?;
        store.set_task_dependencies(&room, &planned, vec![root.clone()])?;
        let mut action = delegate_action(&root, "@Beta", "Read the card");
        if let WorkerAction::Delegate {
            completed,
            evidence,
            ..
        } = &mut action
        {
            *completed = Some("Design summary".into());
            *evidence = Some("review-cards/original.md".into());
        }
        for expected in [WorkerActionEffect::Updated, WorkerActionEffect::Ignored] {
            assert_eq!(
                store.apply_worker_action(&room, &first.run_id, &action)?,
                expected
            );
        }
        assert_eq!(store.conversations[0].tasks.len(), 2);
        let source = if retry {
            store.finish_run(&room, &first.run_id, BotRunStatus::Failed, None);
            store.retry_task(&room, &root)?;
            let next = store.begin_task(&room, &root, None)?;
            store.run_mut(&room, &next.run_id).unwrap().output = "Replacement result".into();
            next
        } else {
            first
        };
        store.finish_run(&room, &source.run_id, BotRunStatus::Succeeded, None);
        let input = String::from_utf8(store.begin_task(&room, &planned, None)?.native.input)?;
        assert_eq!(input.contains("review-cards/original.md"), !retry);
        assert_eq!(input.contains("Design summary"), !retry);
        assert_eq!(input.contains("Replacement result"), retry);
    }
    Ok(())
}

#[test]
fn retry_reuses_the_handoff_task_only_with_fresh_confirmation() -> Result<()> {
    for confirm in [false, true] {
        let mut store = BotStore::default();
        let room = store.create_conversation("Review")?;
        let alpha = local_bot(&mut store, "Alpha")?;
        local_bot(&mut store, "Beta")?;
        let (root, first) = start_local_task(&mut store, &room, &alpha, "Design")?;
        let mut action = delegate_action(&root, "@Beta", "Review the design");
        let WorkerAction::Delegate { evidence, .. } = &mut action else {
            unreachable!()
        };
        *evidence = Some("stale.md".into());
        let child = delegated_id(store.apply_worker_action(&room, &first.run_id, &action)?);
        assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Failed, None));
        store.retry_task(&room, &root)?;
        let retry = store.begin_task(&room, &root, None)?;
        let input = std::str::from_utf8(&retry.native.input)?;
        assert!(input.contains("\"reconfirm_request\":\"Review the design\""));
        assert!(!input.contains("stale.md"));
        assert!(
            store
                .apply_worker_action(&room, &first.run_id, &action)
                .is_err()
        );

        if confirm {
            let WorkerAction::Delegate { evidence, .. } = &mut action else {
                unreachable!()
            };
            *evidence = Some("verified.md".into());
            assert_eq!(
                store.apply_worker_action(&room, &retry.run_id, &action)?,
                WorkerActionEffect::Updated
            );
            assert_eq!(
                store.apply_worker_action(&room, &retry.run_id, &action)?,
                WorkerActionEffect::Ignored
            );
        }
        assert!(store.finish_run(&room, &retry.run_id, BotRunStatus::Succeeded, None));

        let conversation = &store.conversations[0];
        assert_eq!(conversation.tasks.len(), 2);
        let row = conversation.task(&child).unwrap();
        if confirm {
            assert_eq!(row.status, TaskStatus::Queued);
            assert_eq!(
                row.handoff.as_ref().unwrap().evidence.as_deref(),
                Some("verified.md")
            );
            assert!(matches!(
                &row.caller,
                TaskCaller::Assistant { run_id, .. } if run_id == &retry.run_id
            ));
            store.begin_task(&room, &child, None)?;
        } else {
            assert_eq!(row.status, TaskStatus::Cancelled);
            assert!(row.withdrawn.is_some());
            let event = conversation.turns[0]
                .pending_handoff_conflicts()
                .next()
                .unwrap();
            assert!(event.message.contains(&child));
            assert!(store.begin_task(&room, &child, None).is_err());
        }
    }
    Ok(())
}
