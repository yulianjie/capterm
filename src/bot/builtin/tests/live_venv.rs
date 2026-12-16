//! Opt-in acceptance with real remote Codex workers and a disposable venv.
use super::*;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const SETUP: &str = r#"import os, subprocess, sys, zipfile
root=sys.argv[1]
os.mkdir(root, 0o700)
for d in ('control','out','out/a','out/b','fixtures'):
    os.mkdir(os.path.join(root,d))
subprocess.run(['/usr/bin/python3.12','-m','venv','--without-pip',os.path.join(root,'.venv')],check=True)
reader='''import os, pathlib, sys, time
root=pathlib.Path(__file__).parent
name=sys.argv[1]
assert pathlib.Path(sys.prefix).resolve() == (root/'.venv').resolve()
assert os.environ.get('PYTHONDONTWRITEBYTECODE') == '1'
(root/'out'/name/'ready').write_text(sys.executable,encoding='utf-8')
print('READER_READY_'+name,flush=True)
deadline=time.monotonic()+150
while not (root/'control'/('release-'+name)).exists():
    if time.monotonic()>deadline: raise SystemExit('release timed out')
    time.sleep(0.1)
(root/'out'/name/'done').write_text('completed',encoding='utf-8')
print('READER_DONE_'+name,flush=True)
'''
with open(os.path.join(root,'reader.py'),'w',encoding='utf-8') as f: f.write(reader)
wheel=os.path.join(root,'fixtures','capterm_probe-1.0-py3-none-any.whl')
files={'capterm_probe/__init__.py':'VALUE = "fixture"\n','capterm_probe-1.0.dist-info/METADATA':'Metadata-Version: 2.1\nName: capterm-probe\nVersion: 1.0\n','capterm_probe-1.0.dist-info/WHEEL':'Wheel-Version: 1.0\nGenerator: capterm\nRoot-Is-Purelib: true\nTag: py3-none-any\n'}
files['capterm_probe-1.0.dist-info/RECORD']=''.join(p+',,\n' for p in files)+'capterm_probe-1.0.dist-info/RECORD,,\n'
with zipfile.ZipFile(wheel,'w') as z:
    for p,c in files.items(): z.writestr(p,c)
"#;

async fn make_release(
    sftp: &russh_sftp::client::SftpSession,
    root: &str,
    name: &str,
) -> Result<()> {
    let mut file = sftp
        .create(format!("{root}/control/release-{name}"))
        .await?;
    file.write_all(b"release\n").await?;
    file.shutdown().await?;
    Ok(())
}

fn spawn_real_worker(
    connection: Arc<Connection>,
    mut call: crate::bot::BotInvocation,
    mut run: BotRun,
    shared_runtime: bool,
) -> tokio::task::JoinHandle<(BotRun, Result<()>)> {
    tokio::spawn(async move {
        call.native.disable_python_bytecode = shared_runtime;
        // The saved account defaults to a read-only sandbox. Grant only the
        // disposable project workspace; never use the bypass-permissions flag.
        call.native
            .args
            .splice(1..1, ["--sandbox".into(), "workspace-write".into()]);
        let result = run_cli(
            &call.cli_dir,
            call.cli,
            call.native,
            Some(&connection),
            &mut run,
        )
        .await
        .map(|_| ());
        (run, result)
    })
}

async fn join_worker(handle: tokio::task::JoinHandle<(BotRun, Result<()>)>) -> Result<BotRun> {
    let (run, result) = handle.await?;
    result.with_context(|| {
        format!(
            "worker output: {} / diagnostics: {}",
            excerpt_tail(&run.output, 800),
            excerpt_tail(&run.diagnostics, 1200)
        )
    })?;
    Ok(run)
}

#[tokio::test]
#[ignore = "creates a disposable desktop fixture for manual UI acceptance"]
async fn prepare_desktop_venv_fixture() -> Result<()> {
    let (mut peer, profile, connection) = test_connection().await?;
    let directory = std::path::PathBuf::from(std::env::var("CAPTERM_TEST_DESKTOP_DATA")?);
    let root = std::env::var("CAPTERM_TEST_DESKTOP_ROOT")?;
    ensure!(
        directory.is_absolute() && !directory.exists(),
        "test data directory must be new and absolute"
    );
    ensure!(
        root.starts_with("/tmp/capterm-ui-venv-")
            && !root["/tmp/capterm-ui-venv-".len()..].contains('/'),
        "invalid remote fixture path"
    );
    let setup = SETUP.replace("time.monotonic()+150", "time.monotonic()+480");
    connection
        .exec(&format!(
            "/usr/bin/python3.12 -c {} {}",
            crate::bot::shell_quote(&setup),
            crate::bot::shell_quote(&root)
        ))
        .await?;
    let wrapper = "#!/bin/sh\nif [ \"$1\" = exec ]; then shift; exec codex exec --sandbox workspace-write \"$@\"; fi\nexec codex \"$@\"\n";
    let install_wrapper = "import os,sys; p=sys.argv[1]; f=open(p,'w',encoding='utf-8'); f.write(sys.argv[2]); f.close(); os.chmod(p,0o700)";
    connection
        .exec(&format!(
            "/usr/bin/python3.12 -c {} {} {}",
            crate::bot::shell_quote(install_wrapper),
            crate::bot::shell_quote(&format!("{root}/codex-safe")),
            crate::bot::shell_quote(wrapper)
        ))
        .await?;
    std::fs::create_dir_all(&directory)?;
    let (mut store, _lease) = BotStore::open_in(&directory)?;
    store.ensure_capterm_bot()?;
    peer.working_dir = root.clone();
    peer.coordination_only = Some(false);
    peer.workspace_mode = workspace::WorkspaceMode::Project;
    peer.project_subdirectory.clear();
    peer.bypass_permissions = false;
    peer.workspace_read_only = false;
    peer.executable = format!("{root}/codex-safe");
    let peer_id = peer.id.clone();
    store.bots.push(peer);
    let project = store.create_project("SSH 隔离验收", &profile.id, &root, Default::default())?;
    store.active_project_id = project.clone();
    for name in ["读取 A", "读取 B", "依赖安装"] {
        store.create_conversation_with_members(
            &project,
            name,
            Some(std::slice::from_ref(&peer_id)),
        )?;
    }
    store.save()?;
    let mut settings = config::Settings::default();
    settings.startup_mode = Some(config::StartupMode::Bot);
    settings.profiles = vec![profile];
    settings.watch_ssh_configs = false;
    std::fs::write(
        directory.join("settings.json"),
        serde_json::to_vec_pretty(&settings)?,
    )?;
    let known_hosts = config::known_hosts()?;
    if known_hosts.exists() {
        std::fs::copy(known_hosts, directory.join("known_hosts"))?;
    }
    connection.disconnect().await?;
    eprintln!(
        "DESKTOP_TEST_DATA={}\nDESKTOP_TEST_ROOT={root}",
        directory.display()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a real saved SSH Codex Bot and model login; creates an isolated temporary project"]
async fn live_ssh_venv_shared_reads_and_dependency_install() -> Result<()> {
    let (mut peer, profile, connection) = test_connection().await?;
    let connection = Arc::new(connection);
    let sftp = connection.sftp().await?;
    let root = format!("/tmp/capterm-venv-live-{}", Uuid::new_v4());
    let pip_python = std::env::var("CAPTERM_TEST_SSH_PIP_PYTHON")?;
    ensure!(
        pip_python.starts_with('/'),
        "pip Python must be an absolute path"
    );
    let setup = format!(
        "/usr/bin/python3.12 -c {} {}",
        crate::bot::shell_quote(SETUP),
        crate::bot::shell_quote(&root)
    );
    connection.exec(&setup).await.context("创建隔离虚拟环境")?;
    eprintln!("Isolated SSH fixture: {root}");

    let mut handles = Vec::new();
    let result: Result<()> = async {
        // Clone the saved assistant into a temporary in-memory board. Do not
        // alter its saved configuration, skills or production project.
        peer.working_dir = root.clone();
        peer.coordination_only = Some(false);
        peer.workspace_mode = workspace::WorkspaceMode::Project;
        peer.project_subdirectory.clear();
        peer.bypass_permissions = false;
        peer.workspace_read_only = false;
        let mut store = BotStore::default();
        store.bots.push(peer.clone());
        let project = store.create_project("isolated venv acceptance", &profile.id, &root, Default::default())?;
        let mut jobs = Vec::new();
        for name in ["a", "b", "install"] {
            let room = store.create_conversation_with_members(&project, &format!("venv test {name}"), Some(&[peer.id.clone()]))?;
            let turn = Uuid::new_v4().to_string();
            let command = if name == "install" {
                format!("{} -m pip --python {root}/.venv/bin/python install --no-index --no-cache-dir --no-deps {root}/fixtures/capterm_probe-1.0-py3-none-any.whl", crate::bot::shell_quote(&pip_python))
            } else {
                format!("{root}/.venv/bin/python {root}/reader.py {name}")
            };
            let request = format!("这是获用户授权的隔离验收，仅在 {root} 内操作。请直接运行下面唯一的命令，等待它结束并报告结果，不要转派，不要更改命令或访问其他项目。命令：\n{command}");
            let thread = store.conversations.iter_mut().find(|r| r.id == room).unwrap();
            thread.turns.push(Arc::new(conversation::MainTurn {
                id: turn.clone(), prompt: request.clone(), model: None, status: BotRunStatus::Running,
                detail: String::new(), reply: String::new(), events: vec![], finished_at: None,
                started_at: config::sync_time(),
            }));
            let paths = if name == "install" {
                serde_json::json!({"read_paths":["fixtures"],"write_paths":[".venv"]})
            } else {
                serde_json::json!({"read_paths":["control","reader.py"],"write_paths":[format!("out/{name}")]})
            };
            let assignment = serde_json::from_value(serde_json::json!({"bot_id":peer.id,"task":request,"model":null,"depends_on":[],"work_paths":paths}))?;
            let task = store.enqueue_planned(&room, &turn, &assignment)?;
            jobs.push((room, task));
        }
        for (index, (room, task)) in jobs.iter().take(2).enumerate() {
            let thread = store.conversations.iter().find(|r| &r.id == room).unwrap();
            let checked = launch::LaunchSpec::new(&store, thread, thread.task(task).unwrap())?.check(Some(&connection), None).await?;
            ensure!(checked.workspace.automatic_runtime_reads().contains(&".venv".to_owned()), "missing implicit virtual environment");
            ensure!(store.workspace_blocker(&checked.workspace, |_| true).is_none(), "shared reader unexpectedly blocked");
            let mut call = store.begin_bound_task(room, task, Some(&profile), &checked)?;
            call.native.disable_python_bytecode = checked.workspace.has_automatic_runtime_reads();
            let run = store.run_mut(room, &call.run_id).unwrap().clone();
            handles.push(Some(spawn_real_worker(connection.clone(), call, run, true)));
            eprintln!("Launched real SSH reader {}", index + 1);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            if handles.iter().flatten().any(|handle| handle.is_finished()) {
                anyhow::bail!("a reader exited before both became ready");
            }
            if sftp.metadata(format!("{root}/out/a/ready")).await.is_ok()
                && sftp.metadata(format!("{root}/out/b/ready")).await.is_ok() { break; }
            ensure!(tokio::time::Instant::now() < deadline, "readers did not become ready in time");
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        eprintln!("Both real readers are simultaneously running in the same venv");
        let (install_room, install_task) = &jobs[2];
        let thread = store.conversations.iter().find(|r| &r.id == install_room).unwrap();
        let install = launch::LaunchSpec::new(&store, thread, thread.task(install_task).unwrap())?.check(Some(&connection), None).await?;
        let blocker = store.workspace_blocker(&install.workspace, |_| true).context("installer should wait for readers")?;
        eprintln!("Installer blocked by running reader at {}", blocker.2);
        ensure!(store.conversations.iter().find(|r| &r.id == install_room).unwrap().task(install_task).unwrap().status == TaskStatus::Queued, "installer was launched early");

        for (index, name) in ["a", "b"].into_iter().enumerate() {
            make_release(&sftp, &root, name).await?;
            let run = join_worker(handles[index].take().unwrap()).await?;
            ensure!(sftp.metadata(format!("{root}/out/{name}/done")).await.is_ok(), "reader command did not complete");
            ensure!(store.finish_run(&jobs[index].0, &run.id, BotRunStatus::Succeeded, None), "could not finish reader");
            if index == 0 { ensure!(store.workspace_blocker(&install.workspace, |_| true).is_some(), "installer must still wait for second reader"); }
        }
        ensure!(store.workspace_blocker(&install.workspace, |_| true).is_none(), "installer remained blocked after readers exited");
        let mut call = store.begin_bound_task(install_room, install_task, Some(&profile), &install)?;
        call.native.disable_python_bytecode = install.workspace.has_automatic_runtime_reads();
        let run = store.run_mut(install_room, &call.run_id).unwrap().clone();
        let handle = spawn_real_worker(connection.clone(), call, run, true);
        handles.push(Some(handle));
        let run = join_worker(handles[2].take().unwrap()).await?;
        ensure!(store.finish_run(install_room, &run.id, BotRunStatus::Succeeded, None), "could not finish installer");
        let verify = format!("{root}/.venv/bin/python -c {}", crate::bot::shell_quote("import capterm_probe; assert capterm_probe.VALUE == 'fixture'; print('INSTALL_VERIFIED')"));
        ensure!(connection.exec(&verify).await? == b"INSTALL_VERIFIED\n", "installed fixture package not importable");
        eprintln!("Real SSH installer ran after both readers and the offline package was imported successfully");
        Ok(())
    }.await;
    // Always release readers. Do not remove the fixture if any worker's exit
    // is uncertain, since it may still be using files under this directory.
    let _ = make_release(&sftp, &root, "a").await;
    let _ = make_release(&sftp, &root, "b").await;
    let mut cleanup_safe = result.is_ok();
    for handle in handles.into_iter().flatten() {
        match join_worker(handle).await {
            Ok(run) => eprintln!("Worker response: {}", excerpt_tail(&run.output, 800)),
            Err(error) => {
                eprintln!("Worker failed during cleanup: {error:#}");
                cleanup_safe = false;
            }
        }
    }
    if cleanup_safe {
        let cleanup = "import os, shutil, sys; p=sys.argv[1]; assert p.startswith('/tmp/capterm-venv-live-') and os.path.dirname(p)=='/tmp' and not os.path.islink(p); shutil.rmtree(p)";
        connection
            .exec(&format!(
                "/usr/bin/python3.12 -c {} {}",
                crate::bot::shell_quote(cleanup),
                crate::bot::shell_quote(&root)
            ))
            .await?;
        eprintln!("Removed isolated fixture");
    } else {
        eprintln!("Fixture retained for inspection: {root}");
    }
    connection.disconnect().await?;
    result
}
