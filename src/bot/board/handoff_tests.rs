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
    let request = format!(
        "Review the design. {} Only read the original report.",
        "a".repeat(480)
    );
    let mut conflict = delegate_action(&root, "@Gamma", &request);
    let WorkerAction::Delegate { evidence, .. } = &mut conflict else {
        unreachable!()
    };
    *evidence = Some("second-proposal.md".into());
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
        assert!(event.proposal_id.is_some());
        assert!(event.message.contains(&child) && event.message.contains("@Gamma"));
        assert!(events.next().is_none());
    }
    let proposals = conversation.handoff_conflict_context(&turn);
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0]["request"], request);
    assert_eq!(proposals[0]["handoff"]["evidence"], "second-proposal.md");
    assert_eq!(proposals[0]["existing"]["task_id"], child);

    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));
    assert!(store.begin_task(&room, &child, None).is_err());
    let independent = store.enqueue_task(
        &room,
        &turn,
        &alpha,
        "Read existing notes",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(&room, &independent, vec![root.clone()])?;
    assert!(store.begin_task(&room, &independent, None).is_ok());
    store.conversations[0]
        .turn_mut(&turn)
        .unwrap()
        .events
        .push(TurnEvent {
            proposal_id: None,
            kind: TurnEventKind::Revision,
            at: crate::config::sync_time(),
            message: "Keep the existing review".into(),
            task_id: None,
        });
    store.begin_task(&room, &child, None)?;
    Ok(())
}

#[test]
fn accepting_a_conflict_rebinds_the_original_task_and_preserves_its_edges() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let gamma = local_bot(&mut store, "Gamma")?;
    let (source, run) = start_local_task(&mut store, &room, &alpha, "Design")?;
    let turn = store.conversations[0].turns[0].id.clone();
    let prerequisite = store.enqueue_task(
        &room,
        &turn,
        &beta,
        "Check constraints",
        None,
        TaskCaller::Coordinator,
    )?;
    let original = delegated_id(store.apply_worker_action(
        &room,
        &run.run_id,
        &delegate_action(&source, "@Beta", "Review design"),
    )?);
    store.set_task_dependencies(&room, &original, vec![prerequisite.clone()])?;
    let after = store.enqueue_task(
        &room,
        &turn,
        &alpha,
        "Consolidate",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(&room, &after, vec![original.clone()])?;

    let mut replacement =
        delegate_action(&source, "@Gamma", "Read-only review using the new evidence");
    let WorkerAction::Delegate {
        work_paths,
        evidence_files,
        ..
    } = &mut replacement
    else {
        unreachable!()
    };
    *work_paths = WorkPaths::split(Vec::new(), vec!["review/Gamma".into()])?;
    evidence_files.push("design/current.md".into());
    assert_eq!(
        store.apply_worker_action(&room, &run.run_id, &replacement)?,
        WorkerActionEffect::Conflict
    );
    let proposal = store.conversations[0].handoff_conflict_context(&turn)[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        store.conversations[0]
            .outgoing_evidence_files(&run.run_id)
            .is_empty()
    );
    assert_eq!(
        store.conversations[0].proposal_evidence_files(&run.run_id),
        ["design/current.md"]
    );
    assert!(
        store
            .accept_handoff_proposal(&room, &turn, &proposal)
            .is_err()
    );
    assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None));
    assert!(
        store
            .accept_handoff_proposal(&room, &turn, &proposal)
            .is_err()
    );
    store
        .run_mut(&room, &run.run_id)
        .unwrap()
        .produced_files
        .insert("design/current.md".into(), "0".repeat(64));
    assert_eq!(
        store.conversations[0].handoff_conflict_context(&turn)[0]["adoptable"],
        true
    );

    assert_eq!(
        store.accept_handoff_proposal(&room, &turn, &proposal)?,
        original
    );
    assert!(
        store
            .accept_handoff_proposal(&room, &turn, &proposal)
            .is_err()
    );
    let conversation = &mut store.conversations[0];
    let target = conversation.task(&original).unwrap();
    assert_eq!(target.bot_id, gamma);
    assert_eq!(target.work_paths.writes(), ["review/Gamma"]);
    assert_eq!(target.ownership_version, 1);
    assert_eq!(target.depends_on, std::slice::from_ref(&prerequisite));
    assert_eq!(target.handoff_identity.as_ref().unwrap().id, proposal);
    assert_eq!(
        conversation.task(&after).unwrap().depends_on,
        std::slice::from_ref(&original)
    );
    conversation
        .turn_mut(&turn)
        .unwrap()
        .events
        .push(TurnEvent {
            proposal_id: None,
            kind: TurnEventKind::Revision,
            at: 0,
            message: "接受替换".into(),
            task_id: None,
        });
    assert!(store.begin_task(&room, &original, None).is_err());
    let check = store.begin_task(&room, &prerequisite, None)?;
    assert!(store.finish_run(&room, &check.run_id, BotRunStatus::Succeeded, None));
    let next = store.begin_task(&room, &original, None)?;
    let input = String::from_utf8(next.native.input)?;
    assert!(input.contains("Read-only review using the new evidence"));
    assert!(input.contains("design/current.md"));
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
    assert_eq!(refresh, root);
    assert!(store.finish_run(&room, &first.run_id, BotRunStatus::Succeeded, None));
    assert!(store.begin_task(&room, &planned, None).is_err());
    assert!(store.begin_task(&room, &handoff, None).is_err());
    let inspection = store.begin_task(&room, &refresh, None)?;
    let mut evidence =
        delegate_action(&refresh, "@Beta", "Explicit attachment to the planned task");
    let WorkerAction::Delegate {
        target_task_id,
        evidence_files,
        ..
    } = &mut evidence
    else {
        unreachable!()
    };
    *target_task_id = Some(planned.clone());
    evidence_files.push("g2/final-card.md".into());
    assert_eq!(
        store.apply_worker_action(&room, &inspection.run_id, &evidence)?,
        WorkerActionEffect::Updated
    );
    for expected in [WorkerActionEffect::Updated, WorkerActionEffect::Ignored] {
        assert_eq!(
            store.apply_worker_action(
                &room,
                &inspection.run_id,
                &delegate_action(&refresh, "@Beta", "Review the compatibility notes"),
            )?,
            expected,
        );
    }
    assert!(store.finish_run(&room, &inspection.run_id, BotRunStatus::Succeeded, None));
    let input = String::from_utf8(store.begin_task(&room, &planned, None)?.native.input)?;
    assert!(input.contains("g2/final-card.md"));
    assert!(store.begin_task(&room, &handoff, None).is_ok());
    assert_eq!(store.conversations[0].tasks.len(), 4);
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

#[test]
fn blocked_work_is_not_eligible_for_quota_approval() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    let beta = local_bot(&mut store, "Beta")?;
    let (source, run) = start_local_task(&mut store, &room, &alpha, "Prepare design")?;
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
    assert_eq!(
        store.apply_worker_action(
            &room,
            &run.run_id,
            &delegate_action(&source, "@Beta", "Review")
        )?,
        WorkerActionEffect::NeedsApproval
    );
    store.apply_worker_action(
        &room,
        &run.run_id,
        &WorkerAction::Progress {
            task_id: source.clone(),
            status: ReportedStatus::Blocked,
            message: "Source unavailable".into(),
        },
    )?;
    assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None));
    assert!(
        store
            .resolve_task_limit(&room, &source, "再允许4项")
            .is_err()
    );
    assert_eq!(
        store.conversations[0].task(&source).unwrap().status,
        TaskStatus::Failed
    );
    assert!(store.conversations[0].pending_delegations.is_empty());
    Ok(())
}

#[test]
fn a_closed_round_cannot_deduplicate_a_new_handoff_against_a_cancelled_task() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    local_bot(&mut store, "Beta")?;
    let (source, run) = start_local_task(&mut store, &room, &alpha, "Prepare design")?;
    let turn = store.conversations[0].turns[0].id.clone();
    let action = delegate_action(&source, "@Beta", "Review the final design");
    let previous = delegated_id(store.apply_worker_action(&room, &run.run_id, &action)?);
    assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Failed, None));
    store.cancel_queued_tasks(&room, &turn, TaskStatus::Cancelled);
    store.retry_task(&room, &source)?;
    let retry = store.begin_task(&room, &source, None)?;
    let next = delegated_id(store.apply_worker_action(&room, &retry.run_id, &action)?);
    assert_ne!(next, previous);
    assert!(store.finish_run(&room, &retry.run_id, BotRunStatus::Succeeded, None));
    assert!(store.begin_task(&room, &next, None).is_ok());
    assert_eq!(
        store.conversations[0].task(&previous).unwrap().status,
        TaskStatus::Cancelled
    );
    Ok(())
}

#[test]
fn a_reply_requires_fresh_evidence_and_preserves_the_existing_successor() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let alpha = local_bot(&mut store, "Alpha")?;
    local_bot(&mut store, "Beta")?;
    let (source, run) = start_local_task(&mut store, &room, &alpha, "Prepare design")?;
    store.run_mut(&room, &run.run_id).unwrap().session_id =
        Some("019220a0-1111-7222-8333-123456789abc".into());
    let mut action = delegate_action(&source, "@Beta", "Review the final design");
    let WorkerAction::Delegate { evidence, .. } = &mut action else {
        unreachable!()
    };
    *evidence = Some("before.md".into());
    let next = delegated_id(store.apply_worker_action(&room, &run.run_id, &action)?);
    assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Failed, None));
    store.continue_task(&room, &source, "The repaired design is ready")?;
    let retry = store.begin_task(&room, &source, None)?;
    let WorkerAction::Delegate { evidence, .. } = &mut action else {
        unreachable!()
    };
    *evidence = Some("after.md".into());
    assert_eq!(
        store.apply_worker_action(&room, &retry.run_id, &action)?,
        WorkerActionEffect::Updated
    );
    assert!(store.finish_run(&room, &retry.run_id, BotRunStatus::Succeeded, None));
    let input = String::from_utf8(store.begin_task(&room, &next, None)?.native.input)?;
    assert!(input.contains("after.md"));
    assert!(!input.contains("before.md"));
    Ok(())
}

#[test]
fn a_serial_chain_can_return_to_the_same_role_for_different_work() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Cummin")?;
    let b = local_bot(&mut store, "B")?;
    for role in ["F", "K", "R", "I"] {
        local_bot(&mut store, role)?;
    }
    let (mut task, mut run) = start_local_task(&mut store, &room, &b, "Write constraints")?;
    for (role, description) in [
        ("F", "Design"),
        ("B", "Cross-check assumptions"),
        ("K", "Check offline feasibility"),
        ("R", "Independently review"),
        ("I", "Triage findings"),
        ("B", "Decide whether the phase can advance"),
    ] {
        let action = delegate_action(&task, &format!("@{role}"), description);
        task = delegated_id(store.apply_worker_action(&room, &run.run_id, &action)?);
        assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None));
        run = store.begin_task(&room, &task, None)?;
    }
    assert!(store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None));
    assert_eq!(store.conversations[0].tasks.len(), 7);
    assert!(
        store.conversations[0]
            .tasks
            .iter()
            .all(|t| t.status == TaskStatus::Succeeded)
    );
    Ok(())
}

#[test]
fn structured_evidence_paths_are_project_relative() {
    assert!(validate_evidence_files(&["checks/设计 v2.md".into()]).is_ok());
    for path in [
        "/srv/checks/design.md",
        "D:/checks/design.md",
        "checks/../design.md",
        "../design.md",
        "checks//design.md",
        "checks\\design.md",
        "checks/design.md:stream",
    ] {
        assert!(validate_evidence_files(&[path.into()]).is_err(), "{path}");
    }
}

#[test]
fn a_reply_after_review_requires_a_decision_before_consuming_that_review() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Review")?;
    let k = local_bot(&mut store, "K")?;
    local_bot(&mut store, "R")?;
    local_bot(&mut store, "I")?;
    let (source, run) = start_local_task(&mut store, &room, &k, "Prepare")?;
    store.run_mut(&room, &run.run_id).unwrap().session_id =
        Some("019220a0-1111-7222-8333-123456789abc".into());
    let review = delegated_id(store.apply_worker_action(
        &room,
        &run.run_id,
        &delegate_action(&source, "@R", "Review"),
    )?);
    store.finish_run(&room, &run.run_id, BotRunStatus::Succeeded, None);
    let second = store.begin_task(&room, &review, None)?;
    let next = delegated_id(store.apply_worker_action(
        &room,
        &second.run_id,
        &delegate_action(&review, "@I", "Triage"),
    )?);
    store.finish_run(&room, &second.run_id, BotRunStatus::Succeeded, None);
    store.continue_task(&room, &source, "Revisit the design")?;
    let correction = store.begin_task(&room, &source, None)?;
    store.finish_run(&room, &correction.run_id, BotRunStatus::Succeeded, None);
    assert!(store.conversations[0].turns[0].revision_pending());
    assert_eq!(
        store.conversations[0].task(&review).unwrap().status,
        TaskStatus::Succeeded
    );
    assert!(store.begin_task(&room, &next, None).is_err());
    Ok(())
}
