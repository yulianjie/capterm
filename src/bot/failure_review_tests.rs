//! Offline acceptance coverage through the production CLI launch and JSONL adapters.

use std::process::Command;

use crate::ssh::{TaskExit, TaskOutput};

use super::board::{TaskCaller, TaskStatus};
use super::local_agent::{CoordinatorDecision, coordinate};
use super::*;

const SESSION: &str = "019220a0-1111-7222-8333-123456789abc";
const RECOVERY: &str = "Transient failure: inspect the existing partial artifact, then finish and verify it without repeating writes.";

// A native fixture works with explicit executable paths on Windows and Unix, and
// needs neither a real CLI installation nor credentials. Sidecars keep all state
// local to each scenario without mutating process-wide environment variables.
const FIXTURE: &str = r##"
use std::{env, fs, io::{self, Read}, process};

fn result(text: &str, failed: bool, session: bool) {
    let session = if session {
        ",\"session_id\":\"019220a0-1111-7222-8333-123456789abc\""
    } else { "" };
    println!("{{\"type\":\"result\",\"is_error\":{failed},\"result\":{text:?}{session}}}");
}

fn main() {
    let executable = env::current_exe().unwrap();
    let root = executable.parent().unwrap();
    let mode = fs::read_to_string(root.join("mode")).unwrap();
    let task = fs::read_to_string(root.join("task-id")).unwrap();
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).unwrap();
    let args: Vec<_> = env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--no-session-persistence") {
        fs::write(root.join("review-prompt"), &input).unwrap();
        assert!(input.contains("failure-review mode"));
        assert!(input.contains(&task));
        assert!(input.contains("partial artifact inspected"));
        let decision = if mode == "permanent" {
            assert!(input.contains("authentication required"));
            r#"{"action":"stop","task_id":null,"text":"Authentication is required. Partial artifact inspected, but completion is unverified.\n\nNext steps\n- Sign in to the CLI account and retry."}"#.to_owned()
        } else {
            assert!(input.contains("temporary provider unavailable"));
            format!("{{\"action\":\"retry\",\"task_id\":{task:?},\"text\":\"Transient failure: inspect the existing partial artifact, then finish and verify it without repeating writes.\"}}")
        };
        result(&decision, false, false);
        return;
    }
    assert_eq!(fs::canonicalize(env::current_dir().unwrap()).unwrap(), fs::canonicalize(root).unwrap());
    let retried = root.join("first-attempt").exists();
    let attempt = if retried { "retry" } else { "initial" };
    fs::write(root.join(format!("{attempt}-prompt")), &input).unwrap();
    fs::write(root.join(format!("{attempt}-args")), args.join("\n")).unwrap();
    if !retried {
        fs::write(root.join("first-attempt"), "partial artifact inspected").unwrap();
        println!("{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"partial artifact inspected\"}}]}}}}");
        let reason = if mode == "permanent" { "authentication required" }
            else { "temporary provider unavailable" };
        eprintln!("{reason}");
        result(reason, true, mode == "resume");
        process::exit(7);
    }
    assert_ne!(mode, "permanent", "a persistent blocker must not be retried");
    assert!(input.contains("inspect the existing partial artifact"));
    assert!(input.contains("Build and verify the artifact"));
    assert_eq!(args.iter().any(|arg| arg == "--resume"), mode == "resume");
    result("Recovered artifact verified", false, mode == "resume");
}
"##;

fn compile_fixture(directory: &Path) -> Result<PathBuf> {
    let source = directory.join("fixture.rs");
    fs::write(&source, FIXTURE)?;
    let executable = directory.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
    let mut compiler = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    compiler.arg(&source).arg("-o").arg(&executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        compiler.creation_flags(0x08000000);
    }
    let output = compiler.output().context("compile offline CLI fixture")?;
    ensure!(
        output.status.success(),
        "offline CLI fixture compilation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(executable)
}

fn scenario(
    executable: &Path,
    directory: &Path,
) -> Result<(BotStore, String, String, String, String)> {
    let mut store = BotStore::default();
    let room = store.create_conversation("Offline recovery")?;
    let turn = Uuid::new_v4().to_string();
    store.conversations[0]
        .turns
        .push(Arc::new(conversation::MainTurn {
            id: turn.clone(),
            prompt: "Build and verify the artifact, then validate its dependent task".into(),
            model: None,
            status: BotRunStatus::Running,
            detail: String::new(),
            reply: String::new(),
            started_at: 0,
            finished_at: None,
            events: Vec::new(),
        }));
    let bot = store.save_definition(BotDefinition {
        avatar: None,
        id: String::new(),
        name: "Offline assistant".into(),
        role: String::new(),
        color: String::new(),
        hidden: false,
        description: String::new(),
        default_model: String::new(),
        profile_id: LOCAL_PROFILE.into(),
        working_dir: directory.to_string_lossy().into_owned(),
        cli: BotCli::Claude,
        executable: executable.to_string_lossy().into_owned(),
        bypass_permissions: false,
    })?;
    store.conversations[0].members.push(bot.clone());
    let root = store.enqueue_task(
        &room,
        &turn,
        &bot,
        "Build and verify the artifact",
        None,
        TaskCaller::Coordinator,
    )?;
    let dependent = store.enqueue_task(
        &room,
        &turn,
        &bot,
        "Validate the completed artifact",
        None,
        TaskCaller::Coordinator,
    )?;
    store.set_task_dependencies(&room, &dependent, vec![root.clone()])?;
    fs::write(directory.join("task-id"), &root)?;
    Ok((store, room, turn, root, dependent))
}

async fn run_attempt(
    store: &mut BotStore,
    room: &str,
    task: &str,
    directory: &Path,
) -> Result<TaskExit> {
    let invocation = store.begin_task(room, task, None)?;
    let run_id = invocation.run_id;
    let mut parser = BotOutputParser::new(invocation.cli);
    let (_keep, cancel) = tokio::sync::oneshot::channel();
    let exit = worker::run_local(
        invocation.cli,
        directory
            .to_str()
            .context("fixture directory isn't UTF-8")?,
        invocation.native,
        cancel,
        |event| {
            let run = store.run_mut(room, &run_id).unwrap();
            match event {
                TaskOutput::Stdout(bytes) => parser.stdout(run, &bytes),
                TaskOutput::Stderr(bytes) => parser.stderr(run, &bytes),
            }
            std::future::ready(())
        },
    )
    .await?;
    parser.finish(store.run_mut(room, &run_id).unwrap());
    let failure = parser.failure().map(str::to_owned);
    let status = if exit == TaskExit::Exited(0) && failure.is_none() {
        BotRunStatus::Succeeded
    } else {
        BotRunStatus::Failed
    };
    assert!(store.finish_run(room, &run_id, status, failure));
    Ok(exit)
}

#[tokio::test]
async fn offline_cli_failure_review_recovers_resumed_and_fresh_workers_and_stops_blockers()
-> Result<()> {
    let temporary = tempfile::tempdir()?;
    let compiled = compile_fixture(temporary.path())?;
    for mode in ["resume", "fresh", "permanent"] {
        let directory = temporary.path().join(mode);
        fs::create_dir(&directory)?;
        let executable = directory.join(compiled.file_name().unwrap());
        fs::copy(&compiled, &executable)?;
        fs::write(directory.join("mode"), mode)?;
        let (mut store, room, turn, task, dependent) = scenario(&executable, &directory)?;
        assert_eq!(
            run_attempt(&mut store, &room, &task, &directory).await?,
            TaskExit::Exited(7)
        );
        assert_eq!(
            store.conversations[0].task(&task).unwrap().status,
            TaskStatus::Failed
        );
        assert!(
            !store.conversations[0]
                .dependencies_ready(store.conversations[0].task(&dependent).unwrap())
        );
        assert!(store.begin_task(&room, &dependent, None).is_err());
        assert_eq!(
            store.conversations[0].runs[0].native_session_id(),
            (mode == "resume").then_some(SESSION)
        );

        let evidence = store.conversations[0]
            .failure_review(&turn)
            .context("failed task must require review")?;
        let context = store.conversations[0].coordinator_context(Some(&turn));
        let request = store.conversations[0].turns[0].prompt.clone();
        let choice = CoordinatorChoice {
            cli: Some(BotCli::Claude),
            executable: executable.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (_keep, cancel) = tokio::sync::oneshot::channel();
        let mut previews = Vec::new();
        let (_, decision) = coordinate(
            &choice,
            None,
            &request,
            "",
            directory.to_str().unwrap(),
            None,
            &[],
            &context,
            store.conversations[0].remaining_task_slots(&turn),
            Some(&evidence),
            |text| previews.push(text),
            cancel,
        )
        .await?;
        assert!(
            previews.is_empty(),
            "review decisions must not stream as final answers"
        );
        assert!(directory.join("review-prompt").is_file());

        if mode == "permanent" {
            let CoordinatorDecision::Stop { text } = decision else {
                panic!("persistent blocker must stop")
            };
            assert!(
                text.contains("Authentication")
                    && text.contains("unverified")
                    && text.contains("Sign in")
            );
            assert_eq!(store.conversations[0].runs.len(), 1);
            assert_eq!(store.conversations[0].tasks.len(), 2);
            assert_eq!(
                store.conversations[0].task(&task).unwrap().status,
                TaskStatus::Failed
            );
            assert!(
                !store.conversations[0]
                    .dependencies_ready(store.conversations[0].task(&dependent).unwrap())
            );
            assert!(!directory.join("retry-prompt").exists());
            continue;
        }
        let CoordinatorDecision::Retry { task_id, text } = decision else {
            panic!("transient failure must be reviewed for retry")
        };
        assert_eq!(task_id, task);
        assert_eq!(text, RECOVERY);
        store.retry_task_by_coordinator(&room, &turn, &task_id, &text)?;
        assert_eq!(
            store.conversations[0].task(&task).unwrap().status,
            TaskStatus::Queued
        );
        assert!(
            !store.conversations[0]
                .dependencies_ready(store.conversations[0].task(&dependent).unwrap())
        );
        assert_eq!(
            run_attempt(&mut store, &room, &task, &directory).await?,
            TaskExit::Exited(0)
        );
        assert_eq!(store.conversations[0].runs.len(), 2);
        assert_eq!(
            store.conversations[0].tasks.len(),
            2,
            "recovery must reuse the original task"
        );
        assert_eq!(
            store.conversations[0].task(&task).unwrap().status,
            TaskStatus::Succeeded
        );
        assert_eq!(
            store.conversations[0].runs[1].output,
            "Recovered artifact verified"
        );
        assert!(
            store.conversations[0]
                .dependencies_ready(store.conversations[0].task(&dependent).unwrap())
        );
        assert!(store.conversations[0].failure_review(&turn).is_none());
        let retry_args = fs::read_to_string(directory.join("retry-args"))?;
        assert_eq!(
            retry_args.lines().any(|arg| arg == "--resume"),
            mode == "resume"
        );
        assert_eq!(
            retry_args.lines().any(|arg| arg == SESSION),
            mode == "resume"
        );
        let ready = store.begin_task(&room, &dependent, None)?;
        assert_ne!(ready.run_id, store.conversations[0].runs[1].id);
    }
    Ok(())
}
