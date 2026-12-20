use super::*;
use crate::bot::{BotCli, BotOutputParser};
use serde_json::json;

const SCOPE: &str = "完善 Cummin G2，独审范围限于现有设计和离线证据";
const REVIEWER: &str = "ascendc-operator-validation";
const REVIEW_REQUEST: &str = "只读独审 Cummin G2 rev2，按 B-G2-01 至 04 列出结论和剩余阻断";
const EVIDENCE: &str = "cummin/experiments/2.1.1/R0/K/G2/example/card.md";
const CONCLUSION: &str = "K 的离线复核已完成，G2 仍开放";
const REMAINING: &str = "硬件正确性和打榜性能尚待验证";
const SOURCE_FULL_REPORT: &str = "source-full-report-kept-in-task-history";
const UNRELATED_OUTPUT: &str = "unrelated-data-for-another-task-only";

struct HandoffFixture {
    store: BotStore,
    key: TurnKey,
    live: LiveTurn,
    reviewer: String,
    source: String,
    source_run: String,
}

fn codex_reply(id: &str, text: &str) -> Vec<u8> {
    let event = json!({
        "type": "item.completed",
        "item": { "id": id, "type": "agent_message", "text": text }
    });
    format!("{event}\n").into_bytes()
}

impl HandoffFixture {
    fn new() -> Result<Self> {
        let mut store = BotStore::default();
        let mut save_bot = |name: &str| {
            store.save_definition(serde_json::from_value(json!({
                "id": "",
                "name": name,
                "cli": "codex",
                "profile_id": LOCAL_PROFILE,
                "working_dir": "~"
            }))?)
        };
        let implementer = save_bot("ops-direct-invoke-flash")?;
        let reviewer = save_bot(REVIEWER)?;
        let unrelated = save_bot("other-worker")?;
        let room = store.create_conversation("Cummin")?;
        let key = TurnKey::new(&room, &Uuid::new_v4().to_string());
        let room = &mut store.conversations[0];
        room.members = vec![implementer.clone(), reviewer.clone(), unrelated.clone()];
        room.turns
            .push(std::sync::Arc::new(serde_json::from_value(json!({
                "id": key.turn,
                "prompt": SCOPE,
                "status": "running",
                "started_at": 1
            }))?));

        let independent = store.enqueue_task(
            &key.room,
            &key.turn,
            &unrelated,
            "处理无关工作",
            None,
            TaskCaller::Coordinator,
        )?;
        let previous = store.begin_task(&key.room, &independent, None)?;
        let mut parser = BotOutputParser::new(BotCli::Codex);
        let run = store.run_mut(&key.room, &previous.run_id).unwrap();
        parser.stdout(run, &codex_reply("independent-result", UNRELATED_OUTPUT));
        parser.finish(run);
        assert!(store.finish_run(&key.room, &previous.run_id, BotRunStatus::Succeeded, None));

        let source = store.enqueue_task(
            &key.room,
            &key.turn,
            &implementer,
            "复核 Cummin G2 修订的离线可行性",
            None,
            TaskCaller::Coordinator,
        )?;
        let source_run = store.begin_task(&key.room, &source, None)?.run_id;
        let live = LiveTurn {
            coordinator_override: None,
            text: SCOPE.into(),
            model: None,
            mentions: Vec::new(),
            broadcast: false,
            peers: HashMap::from([(reviewer.clone(), "reviewer-binding".into())]),
            pending: VecDeque::new(),
            connecting: HashMap::new(),
            retrying: HashMap::new(),
            active: HashSet::from([source_run.clone()]),
            stopping: false,
            phase: Phase::Ready,
        };
        Ok(Self {
            store,
            key,
            live,
            reviewer,
            source,
            source_run,
        })
    }

    fn room(&self) -> &crate::bot::BotConversation {
        &self.store.conversations[0]
    }

    fn enqueue_handoff(&mut self) -> Result<String> {
        let mut parser = BotOutputParser::new(BotCli::Codex);
        let run = self
            .store
            .run_mut(&self.key.room, &self.source_run)
            .unwrap();
        let mention = format!("@{REVIEWER} 适合做独审。");
        parser.stdout(run, &codex_reply("mention", &mention));
        assert!(parser.take_actions().is_empty());

        let action = json!({
            "type": "delegate",
            "task_id": self.source,
            "assistant": format!("@{REVIEWER}"),
            "request": REVIEW_REQUEST,
            "completed": CONCLUSION,
            "evidence": EVIDENCE,
            "open_items": REMAINING,
            "model": null
        });
        let message = format!("{SOURCE_FULL_REPORT}\nCAPTERM_ACTION {action}");
        parser.stdout(run, &codex_reply("handoff", &message));
        parser.stdout(run, &codex_reply("replayed-handoff", &message));
        parser.finish(run);
        assert!(run.output.contains(&mention));
        assert!(run.output.contains(SOURCE_FULL_REPORT));
        assert!(!run.output.contains("CAPTERM_ACTION"));
        let actions = parser.take_actions();
        assert_eq!(actions.len(), 1);
        assert_eq!(self.room().tasks.len(), 2);

        let action = &actions[0];
        let WorkerActionEffect::Delegated(child) =
            self.store
                .apply_worker_action(&self.key.room, &self.source_run, action)?
        else {
            panic!("worker handoff should register a child");
        };
        assert_eq!(
            self.store
                .apply_worker_action(&self.key.room, &self.source_run, action)?,
            WorkerActionEffect::Ignored
        );
        assert_eq!(self.room().tasks.len(), 3);
        let task = self.room().task(&child).unwrap();
        assert_eq!(task.status, TaskStatus::Queued);
        assert_eq!(task.parent_task_id(), Some(self.source.as_str()));
        assert_eq!(task.bot_id, self.reviewer);
        assert!(matches!(
            &task.caller,
            TaskCaller::Assistant { run_id, .. } if run_id == &self.source_run
        ));
        assert!(!task.parallel);
        let binding = self.live.peers[&self.reviewer].clone();
        self.store.conversations[0].bind_queued(&child, &binding)?;
        self.live.pending.push_back(BoundTask {
            id: child.clone(),
            binding,
        });
        Ok(child)
    }

    fn finish_source(&mut self, status: BotRunStatus) {
        assert!(
            self.store
                .finish_run(&self.key.room, &self.source_run, status, None)
        );
        assert!(self.live.active.remove(&self.source_run));
    }
}

#[test]
fn cummin_handoff_dispatches_the_reviewer_without_an_intermediate_plan() -> Result<()> {
    let mut fixture = HandoffFixture::new()?;
    let child = fixture.enqueue_handoff()?;
    assert_eq!(
        next_runnable(fixture.room(), &fixture.live.pending, 1),
        None
    );
    assert!(
        fixture
            .store
            .begin_task(&fixture.key.room, &child, None)
            .is_err()
    );
    assert_eq!(
        settled_round(fixture.room(), &fixture.live, &fixture.key.turn),
        SettledRound::Busy
    );

    fixture.finish_source(BotRunStatus::Succeeded);
    // The workbench pumps ready jobs before asking the coordinator to settle the round.
    let index = next_runnable(fixture.room(), &fixture.live.pending, 0).unwrap();
    let next = fixture.live.pending.remove(index).unwrap();
    assert_eq!(next.id, child);
    let invocation = fixture
        .store
        .begin_task(&fixture.key.room, &next.id, None)?;
    let input = std::str::from_utf8(&invocation.native.input)?;
    for expected in [SCOPE, REVIEW_REQUEST, CONCLUSION, EVIDENCE, REMAINING] {
        assert!(
            input.contains(expected),
            "missing handoff context: {expected}"
        );
    }
    assert!(!input.contains(SOURCE_FULL_REPORT));
    assert!(!input.contains(UNRELATED_OUTPUT));
    assert_eq!(fixture.room().turns.len(), 1);
    assert!(fixture.room().turns[0].reply.is_empty());

    fixture.live.active.insert(invocation.run_id.clone());
    assert_eq!(
        settled_round(fixture.room(), &fixture.live, &fixture.key.turn),
        SettledRound::Busy
    );
    assert!(fixture.store.finish_run(
        &fixture.key.room,
        &invocation.run_id,
        BotRunStatus::Succeeded,
        None
    ));
    assert!(fixture.live.active.remove(&invocation.run_id));
    assert_eq!(
        fixture.room().task(&child).unwrap().status,
        TaskStatus::Succeeded
    );
    assert_eq!(
        settled_round(fixture.room(), &fixture.live, &fixture.key.turn),
        SettledRound::Coordinate
    );
    let history = fixture
        .room()
        .coordinator_context(Some(&fixture.key.turn), 128 * 1024);
    let source_record = history
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|record| record["kind"] == "assistant_task" && record["run_id"] == fixture.source_run)
        .unwrap();
    assert_eq!(source_record["result"], CONCLUSION);
    assert_eq!(source_record["handoff"]["task_id"], child);
    assert_eq!(source_record["handoff"]["evidence"], EVIDENCE);
    assert_eq!(source_record["handoff"]["open_items"], REMAINING);
    Ok(())
}

#[test]
fn conflicting_serial_owners_hold_dispatch_until_the_coordinator_decides() -> Result<()> {
    let mut fixture = HandoffFixture::new()?;
    let child = fixture.enqueue_handoff()?;
    let conflict = WorkerAction::Delegate {
        work_paths: Default::default(),
        task_id: fixture.source.clone(),
        assistant: "@other-worker".into(),
        request: REVIEW_REQUEST.into(),
        model: None,
        completed: None,
        outputs: None,
        evidence: None,
        evidence_files: Vec::new(),
        target_task_id: None,
        open_items: None,
    };
    assert_eq!(
        fixture
            .store
            .apply_worker_action(&fixture.key.room, &fixture.source_run, &conflict)?,
        WorkerActionEffect::Conflict
    );
    fixture.finish_source(BotRunStatus::Succeeded);
    // The review barrier must survive loading the saved conversation.
    fixture.store = serde_json::from_slice(&serde_json::to_vec(&fixture.store)?)?;
    assert_eq!(fixture.room().tasks.len(), 3);
    let turn = &fixture.room().turns[0];
    assert!(turn.revision_pending());
    assert_eq!(turn.request_version(), 0);
    assert_eq!(turn.effective_request(), SCOPE);
    assert!(
        fixture
            .room()
            .task_waits_for_handoff_review(fixture.room().task(&child).unwrap())
    );
    assert!(
        fixture
            .store
            .begin_task(&fixture.key.room, &child, None)
            .is_err()
    );

    // The revision keeps the accepted handoff and creates no replacement.
    let turn = fixture.store.conversations[0]
        .turn_mut(&fixture.key.turn)
        .unwrap();
    turn.events.push(TurnEvent {
        proposal_id: None,
        kind: TurnEventKind::Revision,
        at: 2,
        message: "保留原定只读独审".into(),
        task_id: None,
    });
    assert!(!turn.revision_pending());
    assert_eq!(turn.pending_handoff_conflicts().count(), 0);
    assert!(
        fixture
            .store
            .begin_task(&fixture.key.room, &child, None)
            .is_ok()
    );
    Ok(())
}

#[test]
fn failed_predecessor_keeps_its_serial_handoff_from_starting() -> Result<()> {
    let mut fixture = HandoffFixture::new()?;
    let child = fixture.enqueue_handoff()?;
    fixture.finish_source(BotRunStatus::Failed);
    assert_eq!(
        next_runnable(fixture.room(), &fixture.live.pending, 0),
        None
    );
    assert!(
        fixture
            .store
            .begin_task(&fixture.key.room, &child, None)
            .is_err()
    );
    assert!(fixture.room().task(&child).unwrap().run_id.is_none());
    assert_eq!(
        settled_round(fixture.room(), &fixture.live, &fixture.key.turn),
        SettledRound::Review
    );
    Ok(())
}
