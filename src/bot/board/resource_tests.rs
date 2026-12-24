use super::*;
use crate::bot::tests::{local_bot, start_local_task};
use anyhow::Result;

#[test]
fn resource_wait_is_persisted_and_reserved_event_is_idempotent() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("resource")?;
    let bot = local_bot(&mut store, "Worker")?;
    let (_, run) = start_local_task(&mut store, &room, &bot, "root")?;
    let turn = store.conversations[0]
        .task_for_run(&run.run_id)
        .context("missing root task")?
        .turn_id
        .clone();
    let task = store.enqueue_task(
        &room,
        &turn,
        &bot,
        "run the hardware check",
        None,
        TaskCaller::Coordinator,
    )?;

    store.wait_for_resource(
        &room,
        &task,
        "npu:0",
        Some("等待独占设备".into()),
        Some("设备已就绪，继续硬件检查".into()),
        None,
    )?;
    let row = store.conversations[0].task(&task).unwrap();
    assert_eq!(row.status, TaskStatus::Queued);
    assert_eq!(row.resource.as_deref(), Some("npu:0"));
    assert!(row.resource_wait.is_some());
    assert!(store.apply_resource_event(
        &room,
        &task,
        "reservation-1",
        "npu:0",
        ResourceEventState::Reserved,
        Some("资源已预约".into()),
        Some(42),
        None,
    )?);
    let row = store.conversations[0].task(&task).unwrap();
    assert_eq!(row.status, TaskStatus::Queued);
    assert!(row.resource_wait.is_none());
    assert_eq!(
        row.continuation.as_deref(),
        Some("设备已就绪，继续硬件检查")
    );
    assert_eq!(row.resource_event_ids, ["reservation-1"]);
    Ok(())
}

#[test]
fn duplicate_resource_event_does_not_replay_reassignment() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("resource")?;
    let first = local_bot(&mut store, "First")?;
    let second = local_bot(&mut store, "Second")?;
    store.conversations[0].members = vec![first.clone(), second.clone()];
    let (_, run) = start_local_task(&mut store, &room, &first, "root")?;
    let turn = store.conversations[0]
        .task_for_run(&run.run_id)
        .context("missing root task")?
        .turn_id
        .clone();
    let task = store.enqueue_task(
        &room,
        &turn,
        &first,
        "run the hardware check",
        None,
        TaskCaller::Coordinator,
    )?;
    store.wait_for_resource(
        &room,
        &task,
        "npu:0",
        Some("lease expired".into()),
        Some("retry".into()),
        Some(second.clone()),
    )?;
    assert!(store.apply_resource_event(
        &room,
        &task,
        "expired-1",
        "npu:0",
        ResourceEventState::Expired,
        Some("lease expired".into()),
        None,
        None,
    )?);
    let row = store.conversations[0].task(&task).unwrap();
    assert_eq!(row.bot_id, second);
    assert_eq!(row.status, TaskStatus::Queued);
    assert_eq!(row.continuation.as_deref(), Some("retry"));
    assert!(!store.apply_resource_event(
        &room,
        &task,
        "expired-1",
        "npu:0",
        ResourceEventState::Expired,
        Some("duplicate".into()),
        None,
        None,
    )?);
    assert_eq!(
        store.conversations[0]
            .task(&task)
            .unwrap()
            .resource_event_ids,
        ["expired-1"]
    );
    Ok(())
}

#[test]
fn hardware_lane_serializes_a_resource_and_offline_lane_does_not() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("lanes")?;
    let bot = local_bot(&mut store, "Worker")?;
    let (_, run) = start_local_task(&mut store, &room, &bot, "root")?;
    let turn = store.conversations[0]
        .task_for_run(&run.run_id)
        .context("missing root task")?
        .turn_id
        .clone();
    let first = store.enqueue_task(&room, &turn, &bot, "first", None, TaskCaller::Coordinator)?;
    let second = store.enqueue_task(&room, &turn, &bot, "second", None, TaskCaller::Coordinator)?;
    let offline =
        store.enqueue_task(&room, &turn, &bot, "offline", None, TaskCaller::Coordinator)?;
    {
        let room = &mut store.conversations[0];
        let first_row = room.task_mut(&first).unwrap();
        first_row.lane = TaskLane::Hardware;
        first_row.resource = Some("npu:0".into());
        first_row.status = TaskStatus::Running;
        let second_row = room.task_mut(&second).unwrap();
        second_row.lane = TaskLane::Hardware;
        second_row.resource = Some("npu:0".into());
        let offline_row = room.task_mut(&offline).unwrap();
        offline_row.lane = TaskLane::Offline;
    }
    let room = &store.conversations[0];
    assert!(!room.ready_to_start(room.task(&second).unwrap()));
    assert!(room.ready_to_start(room.task(&offline).unwrap()));
    Ok(())
}

#[test]
fn parses_resource_actions_from_worker_output() -> Result<()> {
    let wait = WorkerAction::parse_line(
        r#"CAPTERM_ACTION {"type":"wait_resource","task_id":"00000000-0000-0000-0000-000000000001","resource":"npu:0","message":"waiting"}"#,
    )?
    .context("wait action missing")?;
    assert!(matches!(wait, WorkerAction::WaitResource { resource, .. } if resource == "npu:0"));
    let event = WorkerAction::parse_line(
        r#"CAPTERM_ACTION {"type":"resource_event","task_id":"00000000-0000-0000-0000-000000000001","target_task_id":"00000000-0000-0000-0000-000000000002","event_id":"e1","resource":"npu:0","state":"reserved"}"#,
    )?
    .context("resource event missing")?;
    assert!(matches!(
        event,
        WorkerAction::ResourceEvent {
            state: ResourceEventState::Reserved,
            ..
        }
    ));
    Ok(())
}

#[test]
fn parses_remote_monitor_state_into_idempotent_bridge_events() -> Result<()> {
    let event = parse_resource_bridge_state(
        "room",
        "task",
        "npu:0",
        br#"{"status":"ALERT_RELEASED","updated_utc":"2026-12-24T01:00:00Z","message":"other process appeared"}"#,
    )?
    .context("bridge event missing")?;
    assert_eq!(event.room_id, "room");
    assert_eq!(event.task_id, "task");
    assert_eq!(event.resource, "npu:0");
    assert_eq!(event.state, ResourceEventState::Released);
    assert!(event.event_id.starts_with("ALERT_RELEASED:"));
    assert!(
        parse_resource_bridge_state("room", "task", "npu:0", br#"{"status":"IDLE"}"#)?.is_none()
    );
    Ok(())
}

#[test]
fn resource_event_from_a_running_monitor_requeues_the_target() -> Result<()> {
    let mut store = BotStore::default();
    let room = store.create_conversation("resource monitor")?;
    let monitor = local_bot(&mut store, "Monitor")?;
    let worker = local_bot(&mut store, "Worker")?;
    let (_, monitor_run) = start_local_task(&mut store, &room, &monitor, "monitor")?;
    let turn = store.conversations[0]
        .task_for_run(&monitor_run.run_id)
        .context("missing monitor task")?
        .turn_id
        .clone();
    let target = store.enqueue_task(
        &room,
        &turn,
        &worker,
        "hardware work",
        None,
        TaskCaller::Coordinator,
    )?;
    store.wait_for_resource(&room, &target, "npu:0", None, Some("resume".into()), None)?;
    let action = WorkerAction::ResourceEvent {
        task_id: store.conversations[0]
            .task_for_run(&monitor_run.run_id)
            .unwrap()
            .id
            .clone(),
        target_task_id: target.clone(),
        event_id: "ready-1".into(),
        resource: "npu:0".into(),
        state: ResourceEventState::Reserved,
        message: Some("ready".into()),
        lease_until: None,
        replacement_bot_id: None,
    };
    assert_eq!(
        store.apply_worker_action(&room, &monitor_run.run_id, &action)?,
        WorkerActionEffect::Resumed(target.clone())
    );
    assert!(
        store.conversations[0]
            .task(&target)
            .unwrap()
            .resource_wait
            .is_none()
    );
    Ok(())
}
