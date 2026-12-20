use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig, client};
use tokio::{sync::oneshot, time::timeout};

use super::{Connection, NETWORK_TIMEOUT, channel_environment, close_channel, open_channel};

/// No exec request or stdin can have been sent if opening the channel failed.
#[derive(Debug)]
pub(crate) struct ChannelOpenFailure;

impl std::fmt::Display for ChannelOpenFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SSH 命令通道打开失败")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaskOutput {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaskExit {
    Exited(u32),
    Signaled(String),
    Cancelled,
    CancellationUnconfirmed,
    ChannelClosed,
    OutcomeUnknown(String),
}

pub(crate) struct TaskInput<'a> {
    pub initial: &'a [u8],
    pub after_output: Option<oneshot::Receiver<Option<&'static [u8]>>>,
    pub context_ready: Option<oneshot::Receiver<()>>,
}

impl<'a> TaskInput<'a> {
    pub(crate) fn fixed(initial: &'a [u8]) -> Self {
        Self {
            initial,
            after_output: None,
            context_ready: None,
        }
    }
}

impl Connection {
    /// Use the same per-user environment (including version managers and network
    /// settings) that the CLI sees in a terminal. Shell startup cannot consume
    /// the prompt or write a banner into the CLI's structured stdout.
    pub(crate) async fn run_agent_task<F>(
        &self,
        command: &str,
        input: &[u8],
        cancel: oneshot::Receiver<()>,
        on_output: impl FnMut(TaskOutput) -> F,
    ) -> Result<TaskExit>
    where
        F: Future<Output = ()>,
    {
        self.run_agent_task_input(command, TaskInput::fixed(input), cancel, on_output)
            .await
    }

    pub(crate) async fn run_agent_task_input<F>(
        &self,
        command: &str,
        input: TaskInput<'_>,
        cancel: oneshot::Receiver<()>,
        on_output: impl FnMut(TaskOutput) -> F,
    ) -> Result<TaskExit>
    where
        F: Future<Output = ()>,
    {
        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let inner = format!("exec /bin/sh -c {} <&3 >&4 3<&- 4>&-", quote(command));
        let launch = format!(
            "exec 3<&0 4>&1; exec \"${{SHELL:-/bin/sh}}\" -ilc {} </dev/null >&2",
            quote(&inner)
        );
        self.run_task_input(&launch, input, cancel, on_output).await
    }

    pub(crate) async fn run_task<F>(
        &self,
        command: &str,
        input: &[u8],
        cancel: oneshot::Receiver<()>,
        on_output: impl FnMut(TaskOutput) -> F,
    ) -> Result<TaskExit>
    where
        F: Future<Output = ()>,
    {
        self.run_task_input(command, TaskInput::fixed(input), cancel, on_output)
            .await
    }

    async fn run_task_input<F>(
        &self,
        command: &str,
        input: TaskInput<'_>,
        mut cancel: oneshot::Receiver<()>,
        on_output: impl FnMut(TaskOutput) -> F,
    ) -> Result<TaskExit>
    where
        F: Future<Output = ()>,
    {
        if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Ok(TaskExit::Cancelled);
        }
        let target = self.target.clone();
        let mut opening = Box::pin(async move { open_channel(&target).await });
        let channel = tokio::select! {
            biased;
            _ = &mut cancel => {
                // Let the pending SSH channel-open finish so we can close that channel.
                tokio::spawn(async move {
                    if let Ok(channel) = opening.await {
                        close_channel(&channel).await;
                    }
                });
                return Ok(TaskExit::Cancelled);
            }
            channel = &mut opening => channel.context(ChannelOpenFailure)?,
        };

        let (mut read, write) = channel.split();
        let (accepted, acknowledgement) = oneshot::channel();
        let mut request_sent = false;
        let send_input = async {
            timeout(NETWORK_TIMEOUT, async {
                for (name, value) in channel_environment(&self.ssh) {
                    write.set_env(false, name, value).await?;
                }
                write.exec(true, command).await?;
                request_sent = true;
                acknowledgement
                    .await
                    .context("SSH bot command was not accepted")
            })
            .await
            .context("Opening SSH bot command timed out")??;
            write
                .data(input.initial)
                .await
                .context("Sending SSH bot input")?;
            if let Some(after_output) = input.after_output {
                if let Ok(Some(bytes)) = after_output.await {
                    let _ = write.data(bytes).await;
                }
                let _ = write.eof().await;
                Ok(())
            } else {
                write.eof().await.context("Finishing SSH bot input")
            }
        };

        let mut exit = None;
        let mut input_failed = false;
        let result = {
            let output = read_output(&mut read, accepted, &mut exit, on_output);
            tokio::pin!(output);
            tokio::select! {
                biased;
                _ = &mut cancel => None,
                input = send_input => match input {
                    Err(error) => {
                        input_failed = true;
                        Some(Err(error))
                    }
                    Ok(()) => tokio::select! {
                        biased;
                        _ = &mut cancel => None,
                        result = &mut output => Some(result),
                    },
                },
                result = &mut output => Some(result),
            }
        };

        let result = match (result, exit, request_sent) {
            // Losing the acknowledgement or stdin after exec was sent leaves the
            // remote process unaccounted for. An explicit exec rejection comes
            // from read_output and remains a confirmed dispatch failure.
            (Some(Err(error)), None, true) if input_failed => {
                Ok(TaskExit::OutcomeUnknown(format!("{error:#}")))
            }
            (Some(result), _, _) => result,
            (None, Some(exit), _) => Ok(exit),
            (None, None, false) => Ok(TaskExit::Cancelled),
            (None, None, true) => Ok(cancel_task(&mut read, &write).await),
        };
        let _ = timeout(Duration::from_secs(2), write.close()).await;
        result
    }
}

async fn read_output<F>(
    read: &mut ChannelReadHalf,
    accepted: oneshot::Sender<()>,
    exit: &mut Option<TaskExit>,
    mut on_output: impl FnMut(TaskOutput) -> F,
) -> Result<TaskExit>
where
    F: Future<Output = ()>,
{
    let mut accepted = Some(accepted);
    let mut eof = false;
    while let Some(message) = read.wait().await {
        match message {
            ChannelMsg::Success => {
                if let Some(accepted) = accepted.take() {
                    let _ = accepted.send(());
                }
            }
            ChannelMsg::Failure => bail!("SSH server rejected the bot command"),
            ChannelMsg::Data { data } => on_output(TaskOutput::Stdout(data.to_vec())).await,
            ChannelMsg::ExtendedData { data, ext: 1 } => {
                on_output(TaskOutput::Stderr(data.to_vec())).await;
            }
            ChannelMsg::ExitStatus { exit_status } => *exit = Some(TaskExit::Exited(exit_status)),
            ChannelMsg::ExitSignal { signal_name, .. } => {
                let name = match signal_name {
                    Sig::Custom(name) => name,
                    name => format!("{name:?}"),
                };
                *exit = Some(TaskExit::Signaled(name));
            }
            ChannelMsg::Eof => eof = true,
            ChannelMsg::Close => break,
            _ => {}
        }
        if eof && exit.is_some() {
            break;
        }
    }
    Ok(exit.take().unwrap_or(TaskExit::ChannelClosed))
}

async fn cancel_task(
    read: &mut ChannelReadHalf,
    write: &ChannelWriteHalf<client::Msg>,
) -> TaskExit {
    for signal in [Sig::TERM, Sig::KILL] {
        let outcome = timeout(Duration::from_secs(1), async {
            if write.signal(signal).await.is_err() {
                return TaskExit::CancellationUnconfirmed;
            }
            while let Some(message) = read.wait().await {
                match message {
                    ChannelMsg::ExitStatus { .. }
                    | ChannelMsg::ExitSignal { .. }
                    | ChannelMsg::Failure => {
                        return TaskExit::Cancelled;
                    }
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            TaskExit::CancellationUnconfirmed
        })
        .await;
        if let Ok(exit) = outcome {
            return exit;
        }
    }
    TaskExit::CancellationUnconfirmed
}
