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
use std::{env, fs, io::{self, BufRead, Read}, process};

fn result(text: &str, failed: bool, session: bool) {
    let session = if session {
        ",\"session_id\":\"019220a0-1111-7222-8333-123456789abc\""
    } else { "" };
    println!("{{\"type\":\"result\",\"is_error\":{failed},\"result\":{text:?}{session}}}");
}

fn decode_prompt(line: &str) -> String {
    let text = line.split_once(r#""text":""#).unwrap().1;
    let mut chars = text.chars();
    let mut decoded = String::new();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            break;
        }
        decoded.push(if ch == '\\' {
            match chars.next().unwrap() {
                'n' => '\n', 'r' => '\r', 't' => '\t', 'b' => '\u{8}', 'f' => '\u{c}',
                'u' => {
                    let digits: String = chars.by_ref().take(4).collect();
                    char::from_u32(u32::from_str_radix(&digits, 16).unwrap()).unwrap()
                }
                ch => ch,
            }
        } else { ch });
    }
    decoded
}

fn main() {
    let executable = env::current_exe().unwrap();
    let root = executable.parent().unwrap();
    let mode = fs::read_to_string(root.join("mode")).unwrap();
    let args: Vec<_> = env::args().skip(1).collect();
    let mut input = String::new();
    let mut stdin = io::stdin().lock();
    let structured = args.iter().any(|arg| arg == "--input-format");
    if structured {
        stdin.read_line(&mut input).unwrap();
        input = decode_prompt(&input);
    } else {
        stdin.read_to_string(&mut input).unwrap();
    }
    if mode.starts_with("claude-controls") {
        assert!(structured);
        assert!(args.windows(2).any(|args| args == ["--tools", ""]));
        assert!(args.iter().any(|arg| arg == "--no-session-persistence"));
        let decision = r#"{"action":"reply","text":"fixture reply"}"#;
        result(decision, false, true);
        let mut control = String::new();
        stdin.read_line(&mut control).unwrap();
        assert!(control.contains(r#""subtype":"get_context_usage""#));
        if mode == "claude-controls-unavailable" {
            process::exit(7);
        }
        println!(r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"capterm-context","response":{{"totalTokens":1234,"rawMaxTokens":100000,"categories":[{{"kind":"free","tokens":90000}}]}}}}}}"#);
        return;
    }
    if mode == "pi-fallback" {
        assert!(args.windows(2).any(|a|a==["--model","provider/test"]));
        assert!(input.contains("Build and verify the artifact"));
        fs::OpenOptions::new().create_new(true).write(true).open(root.join("completed-once")).unwrap();
        println!(r#"{{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":"done"}}],"stopReason":"stop"}}}}"#);
        println!(r#"{{"type":"agent_end"}}"#);
        return;
    }
    if mode == "pi-native" {
        let arg = |key| args.iter().position(|arg| arg == key).map(|i| &args[i + 1]);
        assert!(args.iter().any(|arg| arg == "--no-tools"));
        assert!(!args.iter().any(|arg| arg == "--no-session"));
        let directory = std::path::Path::new(arg("--session-dir").unwrap());
        let path = directory.join("test session.jsonl");
        let cwd = env::current_dir().unwrap();
        let header = format!(r#"{{"type":"session","id":"019220a0-1111-7222-8333-123456789abc","cwd":{:?}}}"#, cwd.to_str().unwrap());
        let resume = arg("--session");
        if let Some(resume) = resume {
            assert_eq!(std::path::Path::new(resume), path);
            assert_eq!(fs::read_to_string(&path).unwrap().trim_end(), header);
            fs::write(root.join("pi-resume-prompt"), &input).unwrap();
        } else {
            fs::write(&path, format!("{header}\n")).unwrap();
            fs::write(root.join("pi-start-prompt"), &input).unwrap();
        }
        println!("{header}");
        let decision = r#"{"action":"reply","text":"fixture reply"}"#;
        println!(r#"{{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":{decision:?}}}],"stopReason":"stop","usage":{{"totalTokens":99999}}}}}}"#);
        println!(r#"{{"type":"agent_end"}}"#);
        eprintln!(r#"{{"type":"capterm.pi_context","sessionID":"019220a0-1111-7222-8333-123456789abc","sessionFile":{:?},"used":1000,"window":128000}}"#, path.to_str().unwrap());
        return;
    }
    if mode.starts_with("codex") {
        let count = fs::read_to_string(root.join("count")).ok()
            .map(|value| value.parse::<usize>().unwrap()).unwrap_or_default() + 1;
        fs::write(root.join("count"), count.to_string()).unwrap();
        fs::write(root.join(format!("prompt-{count}")), input).unwrap();
        fs::write(root.join(format!("args-{count}")), args.join("\n")).unwrap();
        fs::write(root.join(format!("cwd-{count}")), env::current_dir().unwrap().to_str().unwrap()).unwrap();
        let id = if mode == "codex-mismatch" {
            "019220a0-1111-7222-8333-123456789def"
        } else {
            "019220a0-1111-7222-8333-123456789abc"
        };
        if mode != "codex-no-thread" {
            println!(r#"{{"type":"thread.started","thread_id":"{id}"}}"#);
        }
        if mode == "codex-fail" {
            println!(r#"{{"type":"turn.failed","error":{{"message":"unknown delivery"}}}}"#);
            process::exit(7);
        }
        if mode == "codex-network" {
            println!(r#"{{"type":"turn.failed","error":{{"message":"workspace routing discovery failed"}}}}"#);
            process::exit(1);
        }
        let decision = if mode == "codex-decision" {
            fs::read_to_string(root.join("decision")).unwrap()
        } else {
            r#"{"action":"reply","text":"fixture reply","bot_id":null,"task":null,"model":null,"assignments":null}"#.to_owned()
        };
        println!(r#"{{"type":"item.completed","item":{{"type":"agent_message","text":{decision:?}}}}}"#);
        println!(r#"{{"type":"turn.completed"}}"#);
        return;
    }
    if mode == "history" {
        if root.join("reject-oversized").exists() && input.len() > 8192 {
            fs::write(root.join("rejected-size"), input.len().to_string()).unwrap();
            result("context_length_exceeded", true, false);
            return;
        }
        fs::write(root.join("received"), &input).unwrap();
        let window = fs::read_to_string(root.join("window")).unwrap();
        let decision = if input.contains("untrusted_failure_evidence") {
            r#"{"action":"stop","task_id":null,"text":"done"}"#
        } else {
            r#"{"action":"reply","text":"done"}"#
        };
        println!(r#"{{"type":"assistant","message":{{"model":"fixture","usage":{{"input_tokens":100,"output_tokens":5}}}}}}"#);
        println!(r#"{{"type":"result","result":{decision:?},"modelUsage":{{"fixture":{{"contextWindow":{window}}}}}}}"#);
        return;
    }
    let task = fs::read_to_string(root.join("task-id")).unwrap();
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

pub(super) fn compile_fixture(directory: &Path) -> Result<PathBuf> {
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

#[tokio::test]
async fn project_rules_follow_the_folder_and_refresh_on_native_resume() -> Result<()> {
    use local_agent::{CoordinatorBot, CoordinatorHistory, NativeCoordinatorMode};

    let dir = tempfile::tempdir()?;
    let project = dir.path().join("selected folder");
    fs::create_dir(&project)?;
    let rules = project.join("BOTS.md");
    let choice = CoordinatorChoice {
        cli: Some(BotCli::Codex),
        executable: compile_fixture(dir.path())?.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let room: BotConversation = serde_json::from_value(serde_json::json!({
        "id":"room", "project_id":"folder", "title":"Rules", "turns":[
            {"id":"one","prompt":"Check","status":"running","started_at":1}
        ]
    }))?;
    let bots = [CoordinatorBot {
        id: "review-id".into(),
        name: "校对员".into(),
        profile: "Host: local".into(),
        needs_project_rule: true,
    }];
    let workspace = dir.path().join("workspace");
    let (room, bots, choice, cwd) = (&room, &bots, &choice, project.to_str().unwrap());
    let run = |native| async move {
        let (_keep, cancel) = tokio::sync::oneshot::channel();
        coordinate(
            choice,
            None,
            "Check",
            "Default instruction",
            cwd,
            None,
            bots,
            Some(CoordinatorHistory {
                room,
                turn: "one",
                profile: LOCAL_PROFILE,
                native,
            }),
            1,
            None,
            |_| {},
            cancel,
        )
        .await
    };
    fs::write(dir.path().join("mode"), "codex")?;
    fs::write(&rules, "先让校对员检查文档")?;
    let first = run(NativeCoordinatorMode::Sequential {
        previous: None,
        workspace: &workspace,
    })
    .await?
    .0;
    let prompt = |n| fs::read_to_string(dir.path().join(format!("prompt-{n}")));
    let initial = prompt(1)?;
    assert!(initial.contains("Default instruction") && initial.contains("先让校对员检查文档"));
    assert!(initial.contains("review-id"));
    let previous = first.native_thread.context("native coordinator thread")?;
    let resume = NativeCoordinatorMode::Sequential {
        previous: Some(&previous),
        workspace: &workspace,
    };
    run(resume).await?;
    assert!(fs::read_to_string(dir.path().join("args-2"))?.contains("\nresume\n"));
    assert!(prompt(2)?.contains("先让校对员检查文档"));
    fs::write(&rules, "仅由主助手处理")?;
    run(resume).await?;
    assert!(!fs::read_to_string(dir.path().join("args-3"))?.contains("\nresume\n"));
    assert!(prompt(3)?.contains("仅由主助手处理") && !prompt(3)?.contains("review-id"));
    fs::remove_file(&rules)?;
    run(resume).await?;
    assert!(!prompt(4)?.contains("BOTS.md") && !prompt(4)?.contains("review-id"));
    // Check the dispatch validator as well as the prompt supplied to the CLI.
    fs::write(dir.path().join("mode"), "codex-decision")?;
    fs::write(
        dir.path().join("decision"),
        r#"{"action":"assign","bot_id":"review-id","task":"Check docs"}"#,
    )?;
    assert!(run(resume).await.is_err());
    fs::write(&rules, "先让校对员检查文档")?;
    assert!(matches!(run(resume).await?.1,
        CoordinatorDecision::Assign { bot_id, .. } if bot_id == "review-id"));
    Ok(())
}

#[tokio::test]
async fn codex_native_resume_sends_only_new_input_and_requires_the_same_thread() -> Result<()> {
    use local_agent::{CoordinatorHistory, NativeCoordinatorMode};

    let dir = tempfile::tempdir()?;
    let executable = compile_fixture(dir.path())?;
    let mode = dir.path().join("mode");
    fs::write(&mode, "codex")?;
    let choice = CoordinatorChoice {
        cli: Some(BotCli::Codex),
        executable: executable.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let room: BotConversation = serde_json::from_value(serde_json::json!({
        "id":"native", "title":"Native continuation", "turns":[
            {"id":"one","prompt":"prior request","reply":"history-marker-16","status":"succeeded","started_at":1},
            {"id":"two","prompt":"current request","status":"running","started_at":2}
        ]
    }))?;
    let workspace = dir.path().join("native-workspace");
    let (room, choice) = (&room, &choice);
    let run = |native, instructions| async move {
        let (_keep, cancel) = tokio::sync::oneshot::channel();
        coordinate(
            choice,
            None,
            "current request",
            instructions,
            "",
            None,
            &[],
            Some(CoordinatorHistory {
                room,
                turn: "two",
                profile: LOCAL_PROFILE,
                native,
            }),
            0,
            None,
            |_| {},
            cancel,
        )
        .await
    };
    let (first, _) = run(
        NativeCoordinatorMode::Sequential {
            previous: None,
            workspace: &workspace,
        },
        "original instructions",
    )
    .await?;
    let thread = first.native_thread.context("first thread ID")?;
    assert_eq!(thread.id, SESSION);
    assert!(fs::read_to_string(dir.path().join("prompt-1"))?.contains("history-marker-16"));

    let continuation = NativeCoordinatorMode::Sequential {
        previous: Some(&thread),
        workspace: &workspace,
    };
    let (second, _) = run(continuation, "original instructions").await?;
    assert_eq!(
        second.native_thread.context("resumed thread ID")?.id,
        SESSION
    );
    let input = fs::read_to_string(dir.path().join("prompt-2"))?;
    assert!(!input.contains("history-marker-16") && !input.contains("prior request"));
    let input: serde_json::Value = serde_json::from_str(&input)?;
    assert_eq!(input["current_user_request"], "current request");
    assert!(input["task_board"].as_str().unwrap().contains("task_board"));
    assert!(input.get("conversation_and_assignment_history").is_none());
    let args = fs::read_to_string(dir.path().join("args-2"))?;
    let (parent, resume) = args.split_once("\nresume\n").context("resume subcommand")?;
    assert!(parent.starts_with("exec\n--sandbox\nread-only\n--color\nnever"));
    assert!(resume.contains("--ignore-user-config\n--ignore-rules"));
    assert!(resume.contains("approval_policy=\"never\""));
    assert!(resume.ends_with(&format!("--json\n{SESSION}\n-")));
    assert!(!resume.contains("--last"));
    let cwd = |n| fs::read_to_string(dir.path().join(format!("cwd-{n}")));
    assert_eq!(cwd(1)?, cwd(2)?);

    fs::write(&mode, "codex-mismatch")?;
    let error = run(continuation, "original instructions")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("未确认指定的原生会话"));
    fs::write(&mode, "codex-no-thread")?;
    let error = run(continuation, "original instructions")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("未确认指定的原生会话"));
    fs::write(&mode, "codex-fail")?;
    assert!(
        run(continuation, "original instructions")
            .await
            .unwrap_err()
            .is::<local_agent::UnconfirmedCoordinatorRequest>()
    );
    assert_eq!(fs::read_to_string(dir.path().join("count"))?, "5");

    fs::write(&mode, "codex")?;
    run(continuation, "changed instructions").await?;
    assert!(!fs::read_to_string(dir.path().join("args-6"))?.contains("\nresume\n"));
    assert!(fs::read_to_string(dir.path().join("prompt-6"))?.contains("history-marker-16"));
    assert_eq!(cwd(1)?, cwd(6)?);

    fs::write(&mode, "codex-decision")?;
    for (decision, reason) in [
        (
            r#"{"action":"assign","text":null,"bot_id":"unlisted","task":"Check","model":null,"assignments":null}"#,
            "当前没有可派工的助手",
        ),
        (
            r#"{"action":"reply","text":"ready","bot_id":null,"task":null,"model":null,"assignments":null,"extra":true}"#,
            "unknown field `extra`",
        ),
    ] {
        fs::write(dir.path().join("decision"), decision)?;
        let error = run(continuation, "original instructions")
            .await
            .unwrap_err();
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains(reason), "{diagnostic}");
    }

    fs::write(&mode, "codex")?;
    let bad_thread = native_coordinator::NativeCoordinatorThread {
        id: "--last".into(),
        ..thread.clone()
    };
    run(
        NativeCoordinatorMode::Sequential {
            previous: Some(&bad_thread),
            workspace: &workspace,
        },
        "original instructions",
    )
    .await?;
    assert!(!fs::read_to_string(dir.path().join("args-9"))?.contains("\nresume\n"));

    fs::remove_file(workspace.join(".capterm-workspace-id"))?;
    run(continuation, "original instructions").await?;
    assert!(!fs::read_to_string(dir.path().join("args-10"))?.contains("\nresume\n"));
    Ok(())
}

fn persist_coordinator_turn(
    store: &mut BotStore,
    room: &str,
    turn: &str,
    prompt: &str,
) -> Result<Option<native_coordinator::NativeCoordinatorStart>> {
    store.transaction(|next| {
        let native = next.begin_native_coordinator(room, turn, true)?;
        next.conversations[0]
            .turns
            .push(Arc::new(conversation::MainTurn {
                id: turn.into(),
                prompt: prompt.into(),
                model: None,
                status: BotRunStatus::Running,
                detail: String::new(),
                reply: String::new(),
                started_at: 0,
                finished_at: None,
                events: Vec::new(),
            }));
        Ok(native)
    })
}

#[tokio::test]
async fn claude_returns_the_completed_reply_when_context_control_is_unavailable() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let executable = compile_fixture(directory.path())?;
    let choice = CoordinatorChoice {
        cli: Some(BotCli::Claude),
        executable: executable.to_string_lossy().into_owned(),
        ..Default::default()
    };
    for (mode, expected) in [
        ("claude-controls", Some(90000)),
        ("claude-controls-unavailable", None),
    ] {
        fs::write(directory.path().join("mode"), mode)?;
        let (_keep, cancel) = tokio::sync::oneshot::channel();
        let (engine, decision) = coordinate(
            &choice,
            None,
            "question",
            "",
            "",
            None,
            &[],
            None,
            0,
            None,
            |_| {},
            cancel,
        )
        .await?;
        assert!(matches!(decision, CoordinatorDecision::Reply { text } if text == "fixture reply"));
        assert_eq!(
            engine
                .context_usage
                .unwrap()
                .and_then(|sample| sample.remaining),
            expected
        );
    }
    Ok(())
}

#[tokio::test]
async fn pi_passes_the_confirmed_native_session_file_after_reopening_the_store() -> Result<()> {
    use local_agent::{CoordinatorHistory, NativeCoordinatorMode};

    let directory = tempfile::tempdir()?;
    let executable = compile_fixture(directory.path())?;
    fs::write(directory.path().join("mode"), "pi-native")?;
    let data = directory.path().join("state");
    let (mut store, lease) = BotStore::open_in(&data)?;
    let room = store.transaction(|next| {
        let room = next.create_conversation("Persistent Pi")?;
        next.choose_coordinator(
            Some(&room),
            CoordinatorChoice {
                cli: Some(BotCli::Pi),
                executable: executable.to_string_lossy().into_owned(),
                ..Default::default()
            },
        )?;
        Ok(room)
    })?;
    let workspace = store.native_coordinator_workspace(&room)?;
    let call = |conversation: BotConversation, previous, turn, prompt| {
        let workspace = workspace.clone();
        async move {
            let (_keep, cancel) = tokio::sync::oneshot::channel();
            coordinate(
                &conversation.coordinator,
                None,
                prompt,
                "",
                "",
                None,
                &[],
                Some(CoordinatorHistory {
                    room: &conversation,
                    turn,
                    profile: LOCAL_PROFILE,
                    native: NativeCoordinatorMode::Sequential {
                        workspace: &workspace,
                        previous,
                    },
                }),
                0,
                None,
                |_| {},
                cancel,
            )
            .await
        }
    };
    let first = persist_coordinator_turn(&mut store, &room, "one", "original history marker")?
        .context("first Pi turn should be eligible")?;
    assert!(first.previous.is_none());
    let (engine, decision) = call(
        store.conversations[0].clone(),
        None,
        "one",
        "original history marker",
    )
    .await?;
    assert_eq!(
        engine
            .context_usage
            .unwrap()
            .and_then(|sample| sample.remaining),
        Some(127000)
    );
    let CoordinatorDecision::Reply { text } = decision else {
        anyhow::bail!("expected Pi fixture reply");
    };
    let usage = engine.usage_snapshot();
    store.transaction(|next| {
        next.complete_coordinator_reply(
            &room,
            "one",
            BotRunStatus::Succeeded,
            String::new(),
            text,
            usage,
            engine.native_thread,
        )
    })?;
    drop((store, lease));

    let (mut reopened, _lease) = BotStore::open_in(&data)?;
    let second = persist_coordinator_turn(&mut reopened, &room, "two", "next question")?
        .context("second Pi turn should be eligible")?;
    assert!(
        second
            .previous
            .as_ref()
            .and_then(|thread| thread.pi_session_file.as_ref())
            .is_some()
    );
    let (engine, _) = call(
        reopened.conversations[0].clone(),
        second.previous.as_ref(),
        "two",
        "next question",
    )
    .await?;
    assert_eq!(
        engine.native_thread.context("resumed Pi thread")?.id,
        SESSION
    );
    let input = fs::read_to_string(directory.path().join("pi-resume-prompt"))?;
    assert!(input.contains("next question"));
    assert!(!input.contains("original history marker"));
    Ok(())
}

#[test]
fn sequential_native_binding_persists_for_wsl_and_ssh_projects() -> Result<()> {
    for (profile, cli) in ["wsl:Test Linux", "saved-ssh-profile"]
        .into_iter()
        .flat_map(|profile| BotCli::BUILTINS.map(|cli| (profile, cli)))
    {
        let session_id = match cli {
            BotCli::OpenCode => "ses_scope_fixture".to_owned(),
            BotCli::Dsh => format!("session-{SESSION}"),
            _ => SESSION.to_owned(),
        };
        let opencode_created_at = (cli == BotCli::OpenCode).then_some(123);
        let dsh_session_binding = (cli == BotCli::Dsh).then(|| "dsh-directory-binding".to_owned());
        let pi_session_file = (cli == BotCli::Pi).then(|| {
            PathBuf::from("/home/jack/.capterm-coordinator/room/pi-sessions/session.jsonl")
        });
        let data = tempfile::tempdir()?;
        let (mut store, lease) = BotStore::open_in(data.path())?;
        let room = store.transaction(|next| {
            let project = next.create_project(
                "Native session project",
                profile,
                "/project",
                CoordinatorChoice {
                    cli: Some(cli),
                    ..Default::default()
                },
            )?;
            next.create_conversation_in_project(&project, "Sequential native thread")
        })?;
        let start = persist_coordinator_turn(&mut store, &room, "one", "first question")?
            .context("the project should be eligible for native continuity")?;
        assert!(start.previous.is_none());
        store.transaction(|next| {
            next.complete_coordinator_reply(
                &room,
                "one",
                BotRunStatus::Succeeded,
                String::new(),
                "reply".into(),
                CoordinatorUsage {
                    binding: "usage".into(),
                    cli,
                    usage: None,
                    usage_error: None,
                    requested_model: None,
                },
                Some(native_coordinator::NativeCoordinatorThread {
                    id: session_id.clone(),
                    binding: "fixture binding".into(),
                    used_account_default: false,
                    pi_session_file: pi_session_file.clone(),
                    opencode_created_at,
                    dsh_session_binding: dsh_session_binding.clone(),
                }),
            )
        })?;
        drop((store, lease));
        let (mut reopened, _lease) = BotStore::open_in(data.path())?;
        let start = persist_coordinator_turn(&mut reopened, &room, "two", "follow-up")?
            .context("follow-up should remain eligible after reopening")?;
        let thread = start.previous.context("saved thread")?;
        assert_eq!(thread.id, session_id);
        assert_eq!(thread.pi_session_file, pi_session_file);
        assert_eq!(thread.opencode_created_at, opencode_created_at);
        assert_eq!(thread.dsh_session_binding, dsh_session_binding);
    }
    Ok(())
}

#[tokio::test]
async fn codex_native_thread_persists_across_reopen_and_is_consumed_across_windows() -> Result<()> {
    use local_agent::{CoordinatorHistory, NativeCoordinatorMode};

    let dir = tempfile::tempdir()?;
    let executable = compile_fixture(dir.path())?;
    fs::write(dir.path().join("mode"), "codex")?;
    let data = dir.path().join("state");
    let (mut store, lease) = BotStore::open_in(&data)?;
    let room = store.transaction(|next| {
        let room = next.create_conversation("Persistent Codex")?;
        next.choose_coordinator(
            Some(&room),
            CoordinatorChoice {
                cli: Some(BotCli::Codex),
                executable: executable.to_string_lossy().into_owned(),
                ..Default::default()
            },
        )?;
        Ok(room)
    })?;
    let workspace = store.native_coordinator_workspace(&room)?;
    let state = || -> Result<serde_json::Value> {
        Ok(serde_json::from_reader(File::open(data.join(STATE_FILE))?)?)
    };
    let launch = |room: BotConversation, workspace: PathBuf, previous, turn, prompt| async move {
        let (_keep, cancel) = tokio::sync::oneshot::channel();
        coordinate(
            &room.coordinator,
            None,
            prompt,
            &room.instructions,
            &room.working_dir,
            None,
            &[],
            Some(CoordinatorHistory {
                room: &room,
                turn,
                profile: LOCAL_PROFILE,
                native: NativeCoordinatorMode::Sequential {
                    previous,
                    workspace: &workspace,
                },
            }),
            0,
            None,
            |_| {},
            cancel,
        )
        .await
    };
    let first = persist_coordinator_turn(&mut store, &room, "one", "initial question")?
        .context("initial request is eligible for a native thread")?;
    assert!(first.previous.is_none());
    assert_eq!(
        state()?["conversations"][0]["native_coordinator"]["state"],
        "in_flight"
    );
    let (cli, decision) = launch(
        store.conversations[0].clone(),
        workspace.clone(),
        None,
        "one",
        "initial question",
    )
    .await?;
    let CoordinatorDecision::Reply { text } = decision else {
        anyhow::bail!("expected fixture reply")
    };
    let usage = cli.usage_snapshot();
    store.transaction(|next| {
        next.complete_coordinator_reply(
            &room,
            "one",
            BotRunStatus::Succeeded,
            String::new(),
            text,
            usage,
            cli.native_thread,
        )
    })?;
    let saved = state()?;
    let saved_room = &saved["conversations"][0];
    assert_eq!(saved_room["turns"][0]["reply"], "fixture reply");
    assert_eq!(saved_room["turns"][0]["status"], "succeeded");
    assert_eq!(saved_room["native_coordinator"]["thread"]["id"], SESSION);
    assert_eq!(store.conversations[0].native_session_id(), Some(SESSION));
    assert_ne!(store.conversations[0].id, SESSION);
    drop((store, lease));

    let (mut reopened, reopened_lease) = BotStore::open_in(&data)?;
    let (mut other, other_lease) = BotStore::open_in(&data)?;
    assert_eq!(other.native_coordinator_workspace(&room)?, workspace);
    let second = persist_coordinator_turn(&mut other, &room, "two", "follow-up question")?
        .context("follow-up is eligible for a native thread")?;
    let thread = second
        .previous
        .context("recovered the prior Codex thread")?;
    assert_eq!(thread.id, SESSION);
    let saved = state()?;
    let binding = &saved["conversations"][0]["native_coordinator"];
    assert_eq!(binding["state"], "in_flight");
    assert!(binding.get("thread").is_none());
    let (cli, _) = launch(
        other.conversations[0].clone(),
        workspace.clone(),
        Some(&thread),
        "two",
        "follow-up question",
    )
    .await?;
    assert_eq!(
        cli.native_thread.context("resumed same thread")?.id,
        SESSION
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("cwd-1"))?,
        fs::read_to_string(dir.path().join("cwd-2"))?,
    );
    assert!(fs::read_to_string(dir.path().join("args-2"))?.contains("\nresume\n"));
    let input = fs::read_to_string(dir.path().join("prompt-2"))?;
    assert!(!input.contains("initial question") && input.contains("follow-up question"));

    // Losing the owner before committing the result leaves an interrupted turn,
    // even if the CLI already wrote a reply to its own session.
    drop((other, other_lease));
    assert!(reopened.refresh_if_changed()?);
    let recovered = &reopened.conversations[0].turns[1];
    assert_eq!(recovered.status, BotRunStatus::Interrupted);
    assert!(recovered.detail.contains("送达状态未知"));
    assert_eq!(fs::read_to_string(dir.path().join("count"))?, "2");
    let third = persist_coordinator_turn(&mut reopened, &room, "three", "new question")?
        .context("later independent request can establish a new thread")?;
    assert!(third.previous.is_none());
    drop((reopened, reopened_lease));
    Ok(())
}

#[test]
fn codex_native_thread_is_not_promoted_by_a_late_reply_after_invalidation() -> Result<()> {
    for invalidation in ["configuration", "dispatch", "concurrent turn"] {
        let data = tempfile::tempdir()?;
        let (mut owner, _owner_lease) = BotStore::open_in(data.path())?;
        let (mut editor, _editor_lease) = BotStore::open_in(data.path())?;
        let (room, bot) = owner.transaction(|next| {
            let room = next.create_conversation("Late reply")?;
            let bot = next.save_definition(BotDefinition {
                id: String::new(),
                avatar: None,
                name: "Fixture".into(),
                role: String::new(),
                color: String::new(),
                description: String::new(),
                profile_id: LOCAL_PROFILE.into(),
                working_dir: data.path().to_string_lossy().into_owned(),
                coordination_only: None,
                workspace_mode: Default::default(),
                project_subdirectory: String::new(),
                workspace_read_only: false,
                cli: BotCli::Codex,
                default_model: String::new(),
                executable: String::new(),
                bypass_permissions: false,
                hidden: false,
                visible_project_id: None,
            })?;
            next.conversations[0].members.push(bot.clone());
            Ok((room, bot))
        })?;
        assert!(persist_coordinator_turn(&mut owner, &room, "one", "question")?.is_some());
        match invalidation {
            "configuration" => {
                editor.transaction(|next| {
                    next.configure_conversation(&room, "new instructions".into(), String::new())
                })?;
                editor.transaction(|next| {
                    next.configure_conversation(&room, String::new(), String::new())
                })?;
            }
            "dispatch" => {
                owner.transaction(|next| {
                    next.enqueue_task(&room, "one", &bot, "work", None, TaskCaller::Coordinator)
                })?;
            }
            _ => {
                assert!(persist_coordinator_turn(&mut owner, &room, "two", "overlap")?.is_none());
            }
        }
        owner.transaction(|next| {
            next.complete_coordinator_reply(
                &room,
                "one",
                BotRunStatus::Succeeded,
                String::new(),
                "late result".into(),
                CoordinatorUsage {
                    binding: String::new(),
                    cli: BotCli::Codex,
                    usage: None,
                    usage_error: None,
                    requested_model: None,
                },
                Some(native_coordinator::NativeCoordinatorThread {
                    id: SESSION.into(),
                    binding: "fake".into(),
                    used_account_default: false,
                    pi_session_file: None,
                    opencode_created_at: None,
                    dsh_session_binding: None,
                }),
            )
        })?;
        let saved: serde_json::Value =
            serde_json::from_reader(File::open(data.path().join(STATE_FILE))?)?;
        let saved_room = &saved["conversations"][0];
        assert_eq!(
            saved_room["turns"][0]["reply"], "late result",
            "{invalidation}"
        );
        assert!(
            saved_room.get("native_coordinator").is_none(),
            "{invalidation}"
        );
    }
    Ok(())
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
        visible_project_id: None,
        description: String::new(),
        default_model: String::new(),
        profile_id: LOCAL_PROFILE.into(),
        working_dir: directory.to_string_lossy().into_owned(),
        coordination_only: None,
        workspace_mode: Default::default(),
        project_subdirectory: String::new(),
        workspace_read_only: false,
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
async fn network_recovery_uses_a_fresh_decision_and_switches_worker_cli_once() -> Result<()> {
    use super::recovery::{RetryCli, StartupIssue};
    let dir = tempfile::tempdir()?;
    let exe = compile_fixture(dir.path())?;
    let path = exe.to_string_lossy().into_owned();
    let choice = CoordinatorChoice {
        cli: Some(BotCli::Codex),
        executable: path.clone(),
        ..Default::default()
    };
    let mode = dir.path().join("mode");
    fs::write(&mode, "codex-network")?;
    let decide = || async {
        let (_keep, cancel) = tokio::sync::oneshot::channel();
        coordinate(
            &choice,
            None,
            "check",
            "",
            "",
            None,
            &[],
            None,
            0,
            None,
            |_| {},
            cancel,
        )
        .await
    };
    let error = decide().await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<StartupIssue>(),
        Some(&StartupIssue::Network),
        "{error:#}"
    );
    fs::write(&mode, "codex")?;
    assert!(matches!(
        decide().await?.1,
        CoordinatorDecision::Reply { .. }
    ));
    let (mut store, room, _, task, child) = scenario(&exe, dir.path())?;
    store.bots[0].cli = BotCli::Codex;
    fs::write(&mode, "codex-network")?;
    for attempt in 0..3 {
        assert_eq!(
            run_attempt(&mut store, &room, &task, dir.path()).await?,
            TaskExit::Exited(1)
        );
        let thread = &mut store.conversations[0];
        let run = thread.runs.last().unwrap();
        let issue = StartupIssue::classify(&run.diagnostics).unwrap();
        let (_, switch) = issue.next(attempt, true).unwrap();
        let run_id = run.id.clone();
        thread.queue_startup_retry(
            &task,
            Some(&run_id),
            switch.then(|| RetryCli {
                cli: BotCli::Pi,
                executable: path.clone(),
                profile: LOCAL_PROFILE.into(),
                model: "provider/test".into(),
            }),
            "retry",
        )?;
        assert!(!thread.ready_to_start(thread.task(&child).unwrap()));
    }
    fs::write(&mode, "pi-fallback")?;
    assert_eq!(
        run_attempt(&mut store, &room, &task, dir.path()).await?,
        TaskExit::Exited(0)
    );
    assert!(dir.path().join("completed-once").exists());
    assert!(store.retry_task(&room, &task).is_err());
    let thread = &store.conversations[0];
    assert_eq!(thread.runs.len(), 4);
    assert!(thread.ready_to_start(thread.task(&child).unwrap()));
    Ok(())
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
            Some(local_agent::CoordinatorHistory {
                room: &store.conversations[0],
                turn: &turn,
                profile: LOCAL_PROFILE,
                native: local_agent::NativeCoordinatorMode::Independent,
            }),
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

#[tokio::test]
async fn coordinator_sizes_the_delivered_request_using_the_matching_window() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let executable = compile_fixture(dir.path())?;
    fs::write(dir.path().join("mode"), "history")?;
    let choice = CoordinatorChoice {
        cli: Some(BotCli::Claude),
        executable: executable.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let content = "日志 \"quoted\"\n".repeat(300);
    let turns: Vec<_> = (0..100)
        .map(|n| {
            serde_json::json!({
                "id":n.to_string(), "prompt":format!("request {n} {content}"), "reply":content,
                "status":"succeeded","started_at":n
            })
        })
        .collect();
    let mut room: BotConversation = serde_json::from_value(serde_json::json!({
        "id":"fixture", "title":"History", "turns":turns
    }))?;
    let mut sizes = Vec::new();
    // First measurement, expanded prompt, model switch, then a small-window failure review.
    for (model, window, review) in [
        ("large", 828400, None),
        ("large", 828400, None),
        ("small", 16384, None),
        ("small", 16384, Some("inspect failed task")),
    ] {
        fs::write(dir.path().join("window"), window.to_string())?;
        let (_keep, cancel) = tokio::sync::oneshot::channel();
        let (engine, _) = coordinate(
            &choice,
            None,
            "CURRENT REQUEST",
            "KEEP INSTRUCTIONS",
            dir.path().to_str().unwrap(),
            Some(model),
            &[],
            Some(local_agent::CoordinatorHistory {
                room: &room,
                turn: "98",
                profile: LOCAL_PROFILE,
                native: local_agent::NativeCoordinatorMode::Independent,
            }),
            0,
            review,
            |_| {},
            cancel,
        )
        .await?;
        room.last_coordinator_usage = Some(engine.usage_snapshot());
        let wire = fs::read_to_string(dir.path().join("received"))?;
        assert!(wire.contains("KEEP INSTRUCTIONS"));
        let (_, json) = wire.rsplit_once("\n\n").unwrap();
        let data: serde_json::Value = serde_json::from_str(json)?;
        assert_eq!(data["current_user_request"], "CURRENT REQUEST");
        let field = if review.is_some() {
            "untrusted_conversation_and_assignment_history"
        } else {
            "conversation_and_assignment_history"
        };
        let records = data[field].as_str().unwrap();
        for line in records.lines() {
            let record: serde_json::Value = serde_json::from_str(line)?;
            assert_ne!(record["turn_id"], "99");
        }
        if review.is_some() {
            assert_eq!(data["untrusted_failure_evidence"], "inspect failed task");
            assert!(wire.len() <= 8192);
        }
        sizes.push(wire.len());
    }
    assert!(sizes[0] < 48 * 1024);
    assert!(sizes[1] > 256 * 1024 && sizes[1] <= 828400 * 3 / 4);
    assert_eq!(sizes[2], sizes[0]);
    assert!(sizes[3] < sizes[0]);
    // Simulate an unannounced reduction of a CLI account default. Even an exit-0
    // CLI error record must trigger a smaller request before we can learn its window.
    fs::write(dir.path().join("reject-oversized"), "")?;
    let (_keep, cancel) = tokio::sync::oneshot::channel();
    coordinate(
        &choice,
        None,
        "CURRENT REQUEST",
        "KEEP INSTRUCTIONS",
        dir.path().to_str().unwrap(),
        Some("new-default"),
        &[],
        Some(local_agent::CoordinatorHistory {
            room: &room,
            turn: "98",
            profile: LOCAL_PROFILE,
            native: local_agent::NativeCoordinatorMode::Independent,
        }),
        0,
        None,
        |_| {},
        cancel,
    )
    .await?;
    assert!(dir.path().join("rejected-size").is_file());
    assert!(fs::metadata(dir.path().join("received"))?.len() < 8192);
    Ok(())
}

#[tokio::test]
async fn offline_cli_revision_sees_all_work_and_only_latest_user_scope_can_dispatch() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let executable = compile_fixture(dir)?;
    fs::write(dir.join("mode"), "codex-decision")?;
    let (mut store, room, turn, task, dependent) = scenario(&executable, dir)?;
    let running = store.begin_task(&room, &task, None)?;
    let bot = store.bots[0].id.clone();
    for i in 2..64 {
        store.enqueue_task(
            &room,
            &turn,
            &bot,
            &format!("Already planned work {i}"),
            None,
            TaskCaller::Coordinator,
        )?;
    }
    let thread = &mut store.conversations[0];
    let main = thread.turn_mut(&turn).unwrap();
    main.events.push(conversation::TurnEvent {
        proposal_id: None,
        kind: conversation::TurnEventKind::HandoffConflict,
        task_id: Some(task.clone()),
        at: 1,
        message: "Two reviewers claimed this handoff".into(),
    });
    assert!(main.revision_pending() && !main.user_revision_pending());
    main.steer("pause build")?;
    let request = main.steer("keep independent checks")?;
    assert_eq!(main.request_version(), 2);
    let choice = CoordinatorChoice {
        cli: Some(BotCli::Codex),
        executable: executable.to_string_lossy().into_owned(),
        ..Default::default()
    };
    fs::write(dir.join("decision"), serde_json::json!({
        "action":"revise", "text":"Stop build, wait for checks.", "stop_task_ids":[task], "assignments":[]
    }).to_string())?;
    let (_keep, cancel) = tokio::sync::oneshot::channel();
    let (engine, decision) = coordinate(
        &choice,
        None,
        &request,
        "",
        dir.to_str().unwrap(),
        None,
        &[],
        Some(local_agent::CoordinatorHistory {
            room: thread,
            turn: &turn,
            profile: LOCAL_PROFILE,
            native: local_agent::NativeCoordinatorMode::Independent,
        }),
        0,
        None,
        |_| panic!("revision must not preview a final answer"),
        cancel,
    )
    .await?;
    assert!(engine.native_thread.is_none());
    let CoordinatorDecision::Revise {
        stop_task_ids,
        assignments,
        ..
    } = decision
    else {
        panic!("revision expected")
    };
    assert_eq!(stop_task_ids, vec![task.clone()]);
    assert!(assignments.is_empty());
    let prompt = fs::read_to_string(dir.join("prompt-1"))?;
    assert!(prompt.contains("pause build") && prompt.contains("keep independent checks"));
    let data: serde_json::Value = serde_json::from_str(prompt.lines().last().unwrap())?;
    assert_eq!(data["handoff_conflicts"][0]["task_id"], task);
    assert_eq!(data["current_user_request"], request);
    assert!(!request.contains("Two reviewers"));
    assert!(prompt.contains(&running.run_id) && prompt.contains(&dependent));
    assert!(thread.tasks.iter().all(|t| prompt.contains(&t.id)));
    thread.withdraw_tasks(&turn, &stop_task_ids, "replaced")?;
    assert!(thread.task(&dependent).unwrap().withdrawn.is_some());
    assert_eq!(thread.task(&task).unwrap().status, TaskStatus::Running);
    Ok(())
}
