use std::{
    io::{self, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use tokio::sync::{mpsc as async_mpsc, oneshot};

use super::{LocalShell, Receiver, Sender, ShellCommand, ShellEvent, WslPaths, local_home};

// Shared lifecycle state for the PTY reader and writer.
const RUNNING: u8 = 0;
const DRAINING: u8 = 1;
const CANCELLED: u8 = 2;

pub async fn open(
    shell: LocalShell,
    columns: u16,
    rows: u16,
    _wsl: Option<&WslPaths>,
) -> Result<(Sender<ShellCommand>, Receiver<ShellEvent>)> {
    ensure!(
        shell == LocalShell::Default,
        "This local shell is unavailable on Unix"
    );
    let (commands, incoming) = mpsc::channel();
    let (events, output) = async_mpsc::channel(32);
    let (ready, launched) = oneshot::channel();
    thread::Builder::new()
        .name("capterm-local-shell".into())
        .spawn(move || {
            let mut ready = Some(ready);
            let result = serve(columns, rows, incoming, &events, &mut ready);
            if let Some(ready) = ready {
                let _ = ready.send(result.map(|_| ()));
            } else {
                let event = match result {
                    Ok(code) => ShellEvent::Exited(code),
                    Err(error) => ShellEvent::Error(format!("{error:#}")),
                };
                let _ = events.blocking_send(event);
            }
        })
        .context("Starting local shell worker")?;
    launched.await.context("Local shell worker stopped")??;
    Ok((commands, output))
}

fn size(columns: u16, rows: u16) -> PtySize {
    PtySize {
        cols: columns.clamp(1, i16::MAX as u16),
        rows: rows.clamp(1, i16::MAX as u16),
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn serve(
    columns: u16,
    rows: u16,
    commands: mpsc::Receiver<ShellCommand>,
    events: &async_mpsc::Sender<ShellEvent>,
    ready: &mut Option<oneshot::Sender<Result<()>>>,
) -> Result<Option<u32>> {
    let pair = native_pty_system()
        .openpty(size(columns, rows))
        .context("Opening local pseudoterminal")?;
    let fd = pair
        .master
        .as_raw_fd()
        .context("Local PTY has no file descriptor")?;
    // Reader and writer are duplicates of the same open file description.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error()).context("Setting local terminal nonblocking");
    }
    let mut reader = pair
        .master
        .try_clone_reader()
        .context("Opening terminal output")?;
    let mut writer = pair
        .master
        .take_writer()
        .context("Opening terminal input")?;
    let mut command = CommandBuilder::new_default_prog();
    command.env("TERM", "xterm-256color");
    if let Ok(home) = local_home() {
        command.cwd(home);
    }
    let mut child = pair
        .slave
        .spawn_command(command)
        .context("Launching local shell")?;
    drop(pair.slave);
    let stopped = Arc::new(AtomicU8::new(RUNNING));
    let reader_stopped = stopped.clone();
    let output = events.clone();
    let reading = match thread::Builder::new()
        .name("capterm-local-output".into())
        .spawn(move || {
            let mut buffer = [0; 8192];
            let mut drain_deadline = None;
            let mut should_stop = || match reader_stopped.load(Ordering::Relaxed) {
                CANCELLED => true,
                DRAINING => {
                    Instant::now()
                        >= *drain_deadline
                            .get_or_insert_with(|| Instant::now() + Duration::from_secs(1))
                }
                _ => false,
            };
            loop {
                if should_stop() {
                    break;
                }
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        let mut event = ShellEvent::Output(buffer[..count].to_vec());
                        loop {
                            match output.try_send(event) {
                                Ok(()) => break,
                                Err(async_mpsc::error::TrySendError::Closed(_)) => return,
                                Err(async_mpsc::error::TrySendError::Full(pending)) => {
                                    if reader_stopped.load(Ordering::Relaxed) == CANCELLED {
                                        return;
                                    }
                                    event = pending;
                                    thread::sleep(Duration::from_millis(10));
                                }
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        if reader_stopped.load(Ordering::Relaxed) != RUNNING {
                            break;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        }) {
        Ok(thread) => thread,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error).context("Starting local terminal reader");
        }
    };
    let (input, pending) = mpsc::channel::<Vec<u8>>();
    let writer_stopped = stopped.clone();
    let writing = match thread::Builder::new()
        .name("capterm-local-input".into())
        .spawn(move || {
            for bytes in pending {
                let mut remaining = bytes.as_slice();
                while !remaining.is_empty() && writer_stopped.load(Ordering::Relaxed) == RUNNING {
                    match writer.write(remaining) {
                        Ok(0) => return,
                        Ok(count) => remaining = &remaining[count..],
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10))
                        }
                        Err(_) => return,
                    }
                }
            }
        }) {
        Ok(thread) => thread,
        Err(error) => {
            stopped.store(CANCELLED, Ordering::Relaxed);
            let _ = child.kill();
            let _ = child.wait();
            let _ = reading.join();
            return Err(error).context("Starting local terminal writer");
        }
    };
    let mut result = if ready
        .take()
        .expect("shell startup is reported once")
        .send(Ok(()))
        .is_ok()
    {
        (|| loop {
            if let Some(status) = child.try_wait().context("Checking local shell process")? {
                break Ok(Some(status.exit_code()));
            }
            if events.is_closed() {
                break Ok(None);
            }
            match commands.recv_timeout(Duration::from_millis(50)) {
                Ok(ShellCommand::Input(bytes)) => {
                    if input.send(bytes).is_err() {
                        anyhow::bail!("Local terminal input closed");
                    }
                }
                Ok(ShellCommand::Resize { columns, rows }) => pair
                    .master
                    .resize(size(columns, rows))
                    .context("Resizing local terminal")?,
                Ok(ShellCommand::Close) | Err(RecvTimeoutError::Disconnected) => break Ok(None),
                Err(RecvTimeoutError::Timeout) => {}
            }
        })()
    } else {
        Ok(None)
    };
    if !matches!(result, Ok(Some(_))) {
        let _ = child.kill();
    }
    // Normal exit drains buffered output; cancellation stops immediately.
    stopped.store(
        if matches!(result, Ok(Some(_))) {
            DRAINING
        } else {
            CANCELLED
        },
        Ordering::Relaxed,
    );
    drop(pair.master);
    drop(input);
    let _ = child.wait();
    // Keep accepting closure while a final output chunk waits for channel capacity.
    while !reading.is_finished() {
        if events.is_closed() {
            stopped.store(CANCELLED, Ordering::Relaxed);
        }
        match commands.recv_timeout(Duration::from_millis(10)) {
            Ok(ShellCommand::Close) | Err(RecvTimeoutError::Disconnected) => {
                stopped.store(CANCELLED, Ordering::Relaxed);
                result = Ok(None);
            }
            _ => {}
        }
    }
    let _ = reading.join();
    let _ = writing.join();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{bail, ensure};

    #[tokio::test]
    async fn closing_with_descendant_holding_terminal_finishes() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (commands, mut output) = open(LocalShell::Default, 80, 24, None).await?;
            commands.send(ShellCommand::Input(
                b"sleep 10 &\nprintf 'capterm-%s-ready' descendant\n".to_vec(),
            ))?;
            let mut received = Vec::new();
            while let Some(event) = output.recv().await {
                match event {
                    ShellEvent::Output(bytes) => {
                        received.extend(bytes);
                        if received
                            .windows(b"capterm-descendant-ready".len())
                            .any(|w| w == b"capterm-descendant-ready")
                        {
                            commands.send(ShellCommand::Close)?;
                        }
                    }
                    ShellEvent::Exited(None) => return Ok(()),
                    ShellEvent::Exited(code) => bail!("unexpected exit {code:?}"),
                    ShellEvent::Error(error) => bail!(error),
                }
            }
            bail!("shell output closed")
        })
        .await
        .context("closing local shell timed out")?
    }

    #[tokio::test]
    async fn shell_executes_input_and_resizes() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (commands, mut output) = open(LocalShell::Default, 80, 24, None).await?;
            commands.send(ShellCommand::Resize {
                columns: 103,
                rows: 33,
            })?;
            commands.send(ShellCommand::Input(
                b"printf 'capterm-unix-'; stty size; exit 7\n".to_vec(),
            ))?;
            let mut received = Vec::new();
            while let Some(event) = output.recv().await {
                match event {
                    ShellEvent::Output(bytes) => received.extend(bytes),
                    ShellEvent::Exited(code) => {
                        ensure!(code == Some(7), "unexpected exit status {code:?}");
                        ensure!(
                            received
                                .windows(b"capterm-unix-33 103".len())
                                .any(|w| w == b"capterm-unix-33 103"),
                            "missing output: {:?}",
                            String::from_utf8_lossy(&received)
                        );
                        return Ok(());
                    }
                    ShellEvent::Error(error) => bail!(error),
                }
            }
            bail!("shell output closed")
        })
        .await
        .context("local shell timed out")?
    }
}
