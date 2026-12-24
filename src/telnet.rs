use std::collections::VecDeque;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout};

use crate::config::DEFAULT_TERMINAL_TYPE;
use crate::ssh::{ShellCommand, ShellEvent};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

// Some consoles drop input when a paste fills their small line editor FIFO.
// Keep reading replies and negotiating options between writes.
const INPUT_CHUNK: usize = 96;
const INPUT_PAUSE: Duration = Duration::from_millis(10);

const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;
const BINARY: u8 = 0;
const ECHO: u8 = 1;
const SUPPRESS_GO_AHEAD: u8 = 3;
const TERMINAL_TYPE: u8 = 24;
const NAWS: u8 = 31;
const TERMINAL_IS: u8 = 0;
const TERMINAL_SEND: u8 = 1;

pub async fn connect(host: &str, port: u16, deadline: Duration) -> Result<TcpStream> {
    let stream = timeout(deadline, TcpStream::connect((host, port)))
        .await
        .context("Telnet 连接超时")?
        .context("无法建立 Telnet 连接")?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

pub fn shell(
    stream: TcpStream,
    columns: u16,
    rows: u16,
    deadline: Duration,
) -> (
    mpsc::UnboundedSender<ShellCommand>,
    mpsc::Receiver<ShellEvent>,
) {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (events, output) = mpsc::channel(128);
    tokio::spawn(async move {
        let session = Telnet::new(columns, rows);
        let result = run(stream, session, command_rx, &events, deadline).await;
        let ended = match result {
            Ok(()) => ShellEvent::Exited(None),
            Err(error) => ShellEvent::Error(format!("Telnet 通道错误 · {error:#}")),
        };
        let _ = events.send(ended).await;
    });
    (commands, output)
}

async fn run(
    mut stream: TcpStream,
    mut session: Telnet,
    mut commands: mpsc::UnboundedReceiver<ShellCommand>,
    events: &mpsc::Sender<ShellEvent>,
    deadline: Duration,
) -> Result<()> {
    let mut received = [0; 16 * 1024];
    let mut pending = VecDeque::new();
    let mut next_write = Instant::now();
    let initial_negotiation = session.initial_negotiation();
    if !initial_negotiation.is_empty() {
        timeout(deadline, stream.write_all(&initial_negotiation))
            .await
            .context("Telnet 写入超时")??;
    }
    loop {
        let (output, writes) = tokio::select! {
            read = stream.read(&mut received) => {
                let count = read?;
                if count == 0 {
                    break;
                }
                session.receive(&received[..count])
            }
            command = commands.recv() => match command {
                Some(ShellCommand::Input(bytes)) => {
                    if pending.is_empty() && bytes.len() <= INPUT_CHUNK {
                        session.input(&bytes)
                    } else {
                        pending.push_back(PendingInput::new(bytes));
                        continue;
                    }
                }
                Some(ShellCommand::Resize { columns, rows }) => {
                    (Vec::new(), session.resize(columns, rows))
                }
                Some(ShellCommand::Close) | None => break,
            },
            _ = sleep_until(next_write), if !pending.is_empty() => {
                let input = pending.front_mut().unwrap();
                let chunk = input.next(&session);
                if input.offset == input.bytes.len() {
                    pending.pop_front();
                }
                next_write = Instant::now() + INPUT_PAUSE;
                chunk
            },
            _ = events.closed() => break,
        };
        if !writes.is_empty() {
            timeout(deadline, stream.write_all(&writes))
                .await
                .context("Telnet 写入超时")??;
        }
        if !output.is_empty() && events.send(ShellEvent::Output(output)).await.is_err() {
            break;
        }
    }
    Ok(())
}

struct PendingInput {
    bytes: Vec<u8>,
    offset: usize,
    allow_echo: bool,
}

impl PendingInput {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            allow_echo: !bytes.contains(&0x1b),
            bytes,
            offset: 0,
        }
    }

    fn next(&mut self, session: &Telnet) -> (Vec<u8>, Vec<u8>) {
        let start = self.offset;
        let mut end = (start + INPUT_CHUNK).min(self.bytes.len());
        // Keep CRLF together for NVT conversion, and don't split UTF-8 on echo.
        if self.bytes.get(end) == Some(&b'\n') && self.bytes[end - 1] == b'\r' {
            end -= 1;
        } else {
            for _ in 0..3 {
                if !matches!(self.bytes.get(end), Some(0x80..=0xbf)) {
                    break;
                }
                end -= 1;
            }
        }
        self.offset = end;
        session.encode_input(&self.bytes[start..end], self.allow_echo)
    }
}

#[derive(Default)]
enum State {
    #[default]
    Data,
    Command,
    Option(u8),
    Suboption,
    Subdata(u8),
    Subcommand(u8),
}

struct Telnet {
    state: State,
    local_options: [bool; 32],
    remote_options: [bool; 32],
    local_pending: [bool; 32],
    remote_pending: [bool; 32],
    subdata: Vec<u8>,
    subdata_overflow: bool,
    carriage_return: bool,
    size: (u16, u16),
}

impl Telnet {
    fn new(columns: u16, rows: u16) -> Self {
        Self {
            state: State::Data,
            local_options: [false; 32],
            remote_options: [false; 32],
            local_pending: [false; 32],
            remote_pending: [false; 32],
            subdata: Vec::new(),
            subdata_overflow: false,
            carriage_return: false,
            size: (columns.max(1), rows.max(1)),
        }
    }

    fn initial_negotiation(&mut self) -> Vec<u8> {
        let binary = BINARY as usize;
        if self.local_options[binary] || self.local_pending[binary] {
            return Vec::new();
        }
        self.local_pending[binary] = true;
        vec![IAC, WILL, BINARY]
    }

    fn receive(&mut self, bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut output = Vec::with_capacity(bytes.len());
        let mut reply = Vec::new();
        for &byte in bytes {
            use State::*;
            self.state = match (std::mem::take(&mut self.state), byte) {
                (Data, IAC) => Command,
                (Data, value) | (Command, value @ IAC) => {
                    self.display_byte(value, &mut output);
                    Data
                }
                (Command, DO | DONT | WILL | WONT) => Option(byte),
                (Command, SB) => Suboption,
                (Command, _) => Data,
                (Option(command), option) => {
                    self.negotiate(command, option, &mut reply);
                    Data
                }
                (Suboption, option) => {
                    self.subdata.clear();
                    self.subdata_overflow = false;
                    Subdata(option)
                }
                (Subdata(option), IAC) => Subcommand(option),
                (Subdata(option), value) | (Subcommand(option), value @ IAC) => {
                    if self.subdata.len() == 128 {
                        self.subdata_overflow = true;
                    } else {
                        self.subdata.push(value);
                    }
                    Subdata(option)
                }
                (Subcommand(option), SE) => {
                    if option == TERMINAL_TYPE
                        && self.local_options[TERMINAL_TYPE as usize]
                        && !self.subdata_overflow
                        && self.subdata == [TERMINAL_SEND]
                    {
                        reply.extend([IAC, SB, TERMINAL_TYPE, TERMINAL_IS]);
                        reply.extend(DEFAULT_TERMINAL_TYPE.bytes());
                        reply.extend([IAC, SE]);
                    }
                    Data
                }
                (Subcommand(option), _) => {
                    self.subdata_overflow = true;
                    Subdata(option)
                }
            };
        }
        (output, reply)
    }

    fn display_byte(&mut self, byte: u8, output: &mut Vec<u8>) {
        let after_carriage_return = std::mem::take(&mut self.carriage_return);
        if !self.remote_options[BINARY as usize] {
            if after_carriage_return && byte == 0 {
                return;
            }
            self.carriage_return = byte == b'\r';
        }
        output.push(byte);
    }

    fn negotiate(&mut self, command: u8, option: u8, reply: &mut Vec<u8>) {
        let local = matches!(command, DO | DONT);
        let enable = matches!(command, DO | WILL);
        let supported = if local {
            matches!(option, NAWS | TERMINAL_TYPE | BINARY | SUPPRESS_GO_AHEAD)
        } else {
            matches!(option, ECHO | BINARY | SUPPRESS_GO_AHEAD)
        };
        let (yes, no) = if local { (WILL, WONT) } else { (DO, DONT) };
        if enable && !supported {
            reply.extend([IAC, no, option]);
            return;
        }
        let index = usize::from(option);
        if index >= self.local_options.len() {
            return;
        }

        let (options, pending) = if local {
            (&mut self.local_options, &mut self.local_pending)
        } else {
            (&mut self.remote_options, &mut self.remote_pending)
        };

        if enable {
            if options[index] {
                return;
            }
            if pending[index] {
                pending[index] = false;
                options[index] = true;
            } else {
                options[index] = true;
                reply.extend([IAC, yes, option]);
            }
            if local && option == NAWS {
                self.window_size(reply);
            }
        } else {
            if pending[index] {
                pending[index] = false;
                return;
            }
            if !options[index] {
                return;
            }
            options[index] = false;
            reply.extend([IAC, no, option]);
        }
    }

    fn input(&self, bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
        self.encode_input(bytes, !bytes.contains(&0x1b))
    }

    fn encode_input(&self, bytes: &[u8], allow_echo: bool) -> (Vec<u8>, Vec<u8>) {
        let mut echo = Vec::new();
        let mut data = Vec::with_capacity(bytes.len());
        let binary = self.local_options[BINARY as usize];
        let echo_local = !self.remote_options[ECHO as usize] && allow_echo;
        let mut bytes = bytes.iter().copied().peekable();
        while let Some(byte) = bytes.next() {
            if !binary && matches!(byte, b'\r' | b'\n') {
                if byte == b'\r' && bytes.peek() == Some(&b'\n') {
                    bytes.next();
                }
                data.extend(b"\r\n");
            } else {
                escape_byte(&mut data, byte);
            }
            if echo_local {
                match byte {
                    b'\r' | b'\n' => echo.extend(b"\r\n"),
                    8 | 127 => echo.extend(b"\x08 \x08"),
                    b'\t' | b' '..=126 | 128..=254 => echo.push(byte),
                    _ => {}
                }
            }
        }
        (echo, data)
    }

    fn resize(&mut self, columns: u16, rows: u16) -> Vec<u8> {
        let size = (columns.max(1), rows.max(1));
        let mut reply = Vec::new();
        if self.size != size {
            self.size = size;
            if self.local_options[NAWS as usize] {
                self.window_size(&mut reply);
            }
        }
        reply
    }

    fn window_size(&self, reply: &mut Vec<u8>) {
        reply.extend([IAC, SB, NAWS]);
        for byte in self
            .size
            .0
            .to_be_bytes()
            .into_iter()
            .chain(self.size.1.to_be_bytes())
        {
            escape_byte(reply, byte);
        }
        reply.extend([IAC, SE]);
    }
}

fn escape_byte(bytes: &mut Vec<u8>, byte: u8) {
    bytes.push(byte);
    if byte == IAC {
        bytes.push(byte);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn paste_chunks_keep_utf8_crlf_and_bracketed_echo_intact() {
        let session = Telnet::new(80, 25);
        for tail in ["\r\nlast", "🌍end", "界\n", "\x1b[201~"] {
            let bytes = format!("{}{tail}", "a".repeat(INPUT_CHUNK - 1)).into_bytes();
            let expected = session.input(&bytes);
            let mut input = PendingInput::new(bytes);
            let (mut echo, mut wire) = (Vec::new(), Vec::new());
            while input.offset < input.bytes.len() {
                let (text, data) = input.next(&session);
                assert!(std::str::from_utf8(&text).is_ok());
                assert!(std::str::from_utf8(&data).is_ok());
                echo.extend(text);
                wire.extend(data);
            }
            assert_eq!((echo, wire), expected);
        }
    }

    #[tokio::test]
    async fn long_paste_allows_negotiation_before_enter_and_preserves_every_byte() -> Result<()> {
        let deadline = Duration::from_secs(5);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let stream = connect("127.0.0.1", listener.local_addr()?.port(), deadline).await?;
        let (mut peer, _) = listener.accept().await?;
        let (commands, mut events) = shell(stream, 80, 24, deadline);
        let mut paste = "echo 中文".repeat(200).into_bytes();
        paste.extend(b"\r\nlast\xff");
        let (echo, mut expected) = Telnet::new(80, 24).input(&paste);
        expected.extend(b"\r\n");
        expected.splice(0..0, [IAC, WILL, BINARY]);
        commands.send(ShellCommand::Input(paste)).unwrap();
        commands.send(ShellCommand::Input(vec![b'\r'])).unwrap();
        timeout(deadline, async {
            let mut wire = vec![0; expected.len() + 3];
            peer.read_exact(&mut wire[..1]).await?;
            peer.write_all(&[IAC, DO, SUPPRESS_GO_AHEAD]).await?;
            peer.read_exact(&mut wire[1..]).await?;
            let reply = wire
                .windows(3)
                .position(|w| w == [IAC, WILL, SUPPRESS_GO_AHEAD])
                .unwrap();
            assert!(reply < expected.len() - 2, "paste sent in a single burst");
            wire.drain(reply..reply + 3);
            assert_eq!(wire, expected);
            let mut received = Vec::new();
            while received.len() < echo.len() + 2 {
                let Some(ShellEvent::Output(bytes)) = events.recv().await else {
                    panic!("missing local echo")
                };
                received.extend(bytes);
            }
            assert_eq!(received, [echo, b"\r\n".to_vec()].concat());
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }

    #[tokio::test]
    async fn negotiates_and_transfers_data_over_tcp() -> Result<()> {
        let deadline = Duration::from_secs(5);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server = async {
            let (mut socket, _) = listener.accept().await?;
            socket.write_all(&[IAC, DO]).await?;
            socket
                .write_all(&[
                    BINARY,
                    IAC,
                    DO,
                    TERMINAL_TYPE,
                    IAC,
                    DO,
                    NAWS,
                    IAC,
                    WILL,
                    ECHO,
                    IAC,
                    WILL,
                    99,
                    IAC,
                    SB,
                    TERMINAL_TYPE,
                    TERMINAL_SEND,
                    IAC,
                ])
                .await?;
            socket.write_all(&[SE]).await?;
            let mut expected = vec![
                IAC,
                WILL,
                BINARY,
                IAC,
                WILL,
                TERMINAL_TYPE,
                IAC,
                WILL,
                NAWS,
                IAC,
                SB,
                NAWS,
                0,
                IAC,
                IAC,
                0,
                24,
                IAC,
                SE,
                IAC,
                DO,
                ECHO,
                IAC,
                DONT,
                99,
                IAC,
                SB,
                TERMINAL_TYPE,
                TERMINAL_IS,
            ];
            expected.extend(DEFAULT_TERMINAL_TYPE.bytes());
            expected.extend([IAC, SE]);
            let mut reply = vec![0; expected.len()];
            socket.read_exact(&mut reply).await?;
            assert_eq!(reply, expected);
            socket.write_all(b"login:\r").await?;
            socket.write_all(&[0, IAC, IAC]).await?;
            let expected = [IAC, SB, NAWS, 0, 80, 0, 40, IAC, SE, b'x', IAC, IAC, b'\r'];
            let mut reply = [0; 13];
            socket.read_exact(&mut reply).await?;
            assert_eq!(reply, expected);
            Ok::<_, anyhow::Error>(())
        };
        let client = async {
            let stream = connect("127.0.0.1", port, deadline).await?;
            let (commands, mut output) = shell(stream, 255, 24, deadline);
            let mut received = Vec::new();
            while received.len() < b"login:\r\xff".len() {
                match output.recv().await {
                    Some(ShellEvent::Output(bytes)) => received.extend(bytes),
                    _ => panic!("connection closed before delivering login prompt"),
                }
            }
            assert_eq!(received, b"login:\r\xff");
            commands
                .send(ShellCommand::Resize {
                    columns: 80,
                    rows: 40,
                })
                .ok()
                .unwrap();
            commands
                .send(ShellCommand::Input(vec![b'x', 255, b'\r']))
                .ok()
                .unwrap();
            assert!(matches!(
                output.recv().await,
                Some(ShellEvent::Exited(None))
            ));
            Ok::<_, anyhow::Error>(())
        };
        timeout(deadline, async { tokio::try_join!(server, client) }).await??;
        Ok(())
    }

    #[test]
    fn parses_split_commands_and_resets_oversized_subnegotiations() {
        let mut session = Telnet::new(80, 25);
        assert_eq!(session.receive(&[IAC, DO]), (vec![], vec![]));
        assert_eq!(
            session.receive(&[TERMINAL_TYPE]),
            (vec![], vec![IAC, WILL, TERMINAL_TYPE])
        );
        session.receive(&[IAC, SB, TERMINAL_TYPE, TERMINAL_SEND]);
        session.receive(&[0; 256]);
        assert_eq!(session.receive(&[IAC, SE, b'a']), (vec![b'a'], vec![]));
        assert_eq!(
            session.receive(&[IAC, WILL, BINARY, b'\r']),
            (vec![b'\r'], vec![IAC, DO, BINARY])
        );
        assert_eq!(session.receive(&[0]), (vec![0], vec![]));
        assert_eq!(
            session.input(b"abc\r"),
            (b"abc\r\n".to_vec(), b"abc\r\n".to_vec())
        );
        assert_eq!(session.input(b"\x1b[A"), (vec![], b"\x1b[A".to_vec()));
    }

    #[test]
    fn keeps_nvt_fallback_when_binary_offer_is_rejected() {
        let mut session = Telnet::new(80, 25);
        assert_eq!(session.initial_negotiation(), vec![IAC, WILL, BINARY]);
        assert_eq!(session.input(b"\r"), (b"\r\n".to_vec(), b"\r\n".to_vec()));
        assert_eq!(session.receive(&[IAC, DONT, BINARY]), (vec![], vec![]));
        assert_eq!(session.input(b"\r"), (b"\r\n".to_vec(), b"\r\n".to_vec()));
    }

    #[test]
    fn confirmed_binary_sends_enter_as_a_single_carriage_return() {
        let mut session = Telnet::new(80, 25);
        assert_eq!(session.initial_negotiation(), vec![IAC, WILL, BINARY]);
        assert!(session.initial_negotiation().is_empty());
        assert_eq!(session.receive(&[IAC, DO, BINARY]), (vec![], vec![]));
        assert_eq!(session.input(b"\r"), (b"\r\n".to_vec(), b"\r".to_vec()));
        assert_eq!(session.receive(&[IAC, DO, BINARY]), (vec![], vec![]));
    }
}
