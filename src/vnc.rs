mod clipboard;

use std::io::ErrorKind;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use des::Des;
use des::cipher::zeroize::Zeroizing;
use des::cipher::{Block, BlockCipherEncrypt, Key, KeyInit};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_FRAME_EDGE: u16 = 8192;
const MAX_FRAME_PIXELS: usize = 16 * 1024 * 1024;
const MAX_UPDATE_PIXELS: usize = 2 * MAX_FRAME_PIXELS;
const MAX_NAME_BYTES: usize = 64 * 1024;
const MAX_REASON_BYTES: usize = 4096;
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

const RFB_33: &[u8; 12] = b"RFB 003.003\n";
const RFB_37: &[u8; 12] = b"RFB 003.007\n";
const RFB_38: &[u8; 12] = b"RFB 003.008\n";
const NO_AUTH: u8 = 1;
const VNC_AUTH: u8 = 2;
const RAW: i32 = 0;
const COPY_RECT: i32 = 1;
const DESKTOP_SIZE: i32 = -223;
const EXTENDED_DESKTOP_SIZE: i32 = -308;
const EXTENDED_CLIPBOARD: i32 = 0xc0a1_e5ceu32 as i32;

// SetPixelFormat for 32-bit, little-endian, true-color BGRX on the wire.
const SET_PIXEL_FORMAT: [u8; 20] = [
    0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
];

#[derive(Clone)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub bgra: Vec<u8>,
}

#[derive(Clone)]
pub enum Status {
    Connecting,
    Connected,
    Frame(FrameSnapshot),
    Closed(Option<String>),
}

// A watch channel retains its last value. Allow the single viewer to take the
// pixels out of that value rather than keeping an extra framebuffer alive.
#[derive(Clone)]
pub struct FrameSnapshot(Arc<Mutex<Option<Frame>>>);

impl FrameSnapshot {
    fn new(frame: Frame) -> Self {
        Self(Arc::new(Mutex::new(Some(frame))))
    }

    pub fn take(&self) -> Option<Frame> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }
}

pub enum Input {
    Key {
        keysym: u32,
        down: bool,
    },
    Pointer {
        buttons: u8,
        x: u16,
        y: u16,
    },
    Resize {
        width: u16,
        height: u16,
        screen: Screen,
    },
    Clipboard(String),
    ResetClipboard {
        enabled: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    id: u32,
    flags: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Fixed,
    Single(Screen),
    Multiple,
}

// Unlike frames, these events must not be overwritten by a newer update.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Desktop {
        width: u16,
        height: u16,
        layout: Layout,
    },
    Notice(&'static str),
    Clipboard(String),
}

enum Request {
    Update([u8; 10]),
    Clipboard(clipboard::Message),
}

pub async fn probe(host: &str, port: u16, password: Option<&str>) -> Result<()> {
    connect(host, port, password).await?;
    Ok(())
}

pub async fn run(
    host: &str,
    port: u16,
    password: Option<&str>,
    input: mpsc::Receiver<Input>,
    status: watch::Sender<Status>,
    events: mpsc::Sender<Event>,
) -> Result<()> {
    tokio::select! {
        _ = status.closed() => Ok(()),
        result = run_session(host, port, password, input, &status, events) => result,
    }
}

async fn run_session(
    host: &str,
    port: u16,
    password: Option<&str>,
    input: mpsc::Receiver<Input>,
    status: &watch::Sender<Status>,
    events: mpsc::Sender<Event>,
) -> Result<()> {
    let (mut stream, width, height) = connect(host, port, password).await?;
    let mut setup = Vec::from(SET_PIXEL_FORMAT);
    let encodings = [
        COPY_RECT,
        RAW,
        DESKTOP_SIZE,
        EXTENDED_DESKTOP_SIZE,
        EXTENDED_CLIPBOARD,
    ];
    setup.extend_from_slice(&[2, 0, 0, encodings.len() as u8]); // SetEncodings
    for encoding in encodings {
        setup.extend_from_slice(&encoding.to_be_bytes());
    }
    setup.extend_from_slice(&update_request(width, height, false));
    write_message(&mut stream, &setup).await?;
    status.send_replace(Status::Connected);
    events
        .send(Event::Desktop {
            width,
            height,
            layout: Layout::Fixed,
        })
        .await?;

    let (reader, writer) = stream.into_split();
    let (requests, request_rx) = mpsc::channel(1);
    let frame = Frame::new(width, height)?;
    tokio::select! {
        result = read_updates(BufReader::new(reader), frame, requests, status, &events) => result,
        result = write_events(writer, input, request_rx, &events) => result,
    }
}

async fn connect(host: &str, port: u16, password: Option<&str>) -> Result<(TcpStream, u16, u16)> {
    timeout(CONNECT_TIMEOUT, async {
        let mut stream = TcpStream::connect((host, port))
            .await
            .context("无法建立 VNC 连接")?;
        stream.set_nodelay(true)?;
        let (width, height) = handshake(&mut stream, password)
            .await
            .context("VNC 握手失败")?;
        Ok((stream, width, height))
    })
    .await
    .context("VNC 连接或握手超时")?
}

async fn handshake(stream: &mut TcpStream, password: Option<&str>) -> Result<(u16, u16)> {
    // RFC 6143 defines 3.3, 3.7, and 3.8, with unknown 3.x versions falling back to 3.3.
    let mut banner = [0; 12];
    stream.read_exact(&mut banner).await?;
    let version = match &banner {
        RFB_38 => RFB_38,
        RFB_37 => RFB_37,
        _ if banner.starts_with(b"RFB 003.")
            && banner[8..11].iter().all(u8::is_ascii_digit)
            && banner[8..11] >= b"003"[..]
            && banner[11] == b'\n' =>
        {
            RFB_33
        }
        _ => bail!("服务器未提供受支持的 RFB 协议版本"),
    };
    stream.write_all(version).await?;

    let security = if version == RFB_33 {
        let security = stream.read_u32().await?;
        match security {
            0 => bail!("服务器拒绝 VNC 连接：{}", read_reason(stream).await?),
            1 => NO_AUTH,
            2 => VNC_AUTH,
            _ => bail!("服务器要求不受支持的 VNC 安全类型（{security}）"),
        }
    } else {
        let count = usize::from(stream.read_u8().await?);
        if count == 0 {
            bail!("服务器拒绝 VNC 连接：{}", read_reason(stream).await?);
        }
        let mut offered = [0; 255];
        let offered = &mut offered[..count];
        stream.read_exact(offered).await?;
        let security = match password {
            Some(_) if offered.contains(&VNC_AUTH) => VNC_AUTH,
            None if offered.contains(&NO_AUTH) => NO_AUTH,
            None if offered.contains(&VNC_AUTH) => bail!("VNC 服务器要求密码"),
            Some(_) if offered.contains(&NO_AUTH) => bail!("VNC 服务器未提供密码认证"),
            _ => bail!("服务器要求不受支持的 VNC 安全类型（{offered:?}）"),
        };
        stream.write_u8(security).await?;
        security
    };

    if security == VNC_AUTH {
        let password = password.context("VNC 服务器要求密码")?;
        let mut challenge = [0; 16];
        stream.read_exact(&mut challenge).await?;
        stream.write_all(&vnc_response(password, challenge)).await?;
    } else {
        ensure!(password.is_none(), "VNC 服务器未提供密码认证");
    }
    if (security == VNC_AUTH || version == RFB_38) && stream.read_u32().await? != 0 {
        if version == RFB_38 {
            let reason = read_reason(stream).await.context("VNC 认证失败")?;
            bail!("VNC 认证失败：{reason}");
        }
        bail!("VNC 认证失败");
    }

    stream.write_u8(1).await?; // ClientInit: shared session.
    let width = stream.read_u16().await?;
    let height = stream.read_u16().await?;
    frame_pixels(width, height)?;
    let mut server_pixel_format = [0; 16];
    stream.read_exact(&mut server_pixel_format).await?;
    let name_length = read_length(stream, MAX_NAME_BYTES, "桌面名称").await?;
    discard_bytes(stream, name_length).await?;
    Ok((width, height))
}

fn vnc_response(password: &str, mut challenge: [u8; 16]) -> [u8; 16] {
    // Classic VNC authentication uses the first eight bytes, with DES key bits reversed.
    let mut key = Zeroizing::new(Key::<Des>::default());
    for (dest, source) in key.iter_mut().zip(password.bytes()) {
        *dest = source.reverse_bits();
    }
    let cipher = Des::new(&key);
    for chunk in challenge.chunks_exact_mut(8) {
        let mut block = Block::<Des>::default();
        block.copy_from_slice(chunk);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
    }
    challenge
}

async fn read_reason(stream: &mut TcpStream) -> Result<String> {
    let mut bytes = vec![0; read_length(stream, MAX_REASON_BYTES, "拒绝原因").await?];
    stream.read_exact(&mut bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
}

async fn read_length(
    stream: &mut (impl AsyncRead + Unpin),
    max: usize,
    description: &str,
) -> Result<usize> {
    let length = stream.read_u32().await? as usize;
    ensure!(
        length <= max,
        "VNC {description}超出长度限制（{length} 字节）"
    );
    Ok(length)
}

async fn discard_bytes(stream: &mut (impl AsyncRead + Unpin), mut remaining: usize) -> Result<()> {
    let mut scratch = [0; 4096];
    while remaining > 0 {
        let count = remaining.min(scratch.len());
        stream.read_exact(&mut scratch[..count]).await?;
        remaining -= count;
    }
    Ok(())
}

/// Preserve the viewport's aspect ratio even when a HiDPI display exceeds
/// the framebuffer limits. Invalid geometry must never reach the writer.
pub fn window_resolution(width: f32, height: f32) -> Option<(u16, u16)> {
    let (width, height) = (f64::from(width.round()), f64::from(height.round()));
    if !width.is_finite() || !height.is_finite() || width < 1. || height < 1. {
        return None;
    }
    let scale = 1_f64
        .min(f64::from(MAX_FRAME_EDGE) / width.max(height))
        .min((MAX_FRAME_PIXELS as f64 / (width * height)).sqrt());
    let (width, height) = ((width * scale) as u16, (height * scale) as u16);
    (width > 0 && height > 0).then_some((width, height))
}

fn frame_pixels(width: u16, height: u16) -> Result<usize> {
    let pixels = usize::from(width) * usize::from(height);
    ensure!(
        pixels > 0
            && pixels <= MAX_FRAME_PIXELS
            && width <= MAX_FRAME_EDGE
            && height <= MAX_FRAME_EDGE,
        "VNC 桌面尺寸超出支持范围（{width} × {height}）"
    );
    Ok(pixels)
}

impl Frame {
    fn new(width: u16, height: u16) -> Result<Self> {
        let mut bgra = vec![0; frame_pixels(width, height)? * 4];
        for pixel in bgra.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        Ok(Self {
            width,
            height,
            bgra,
        })
    }

    async fn read_rectangles(
        &mut self,
        stream: &mut (impl AsyncRead + Unpin),
        events: &mpsc::Sender<Event>,
    ) -> Result<Update> {
        stream.read_u8().await?; // Padding.
        let rectangles = stream.read_u16().await?;
        let mut update_pixels = 0;
        let mut update = Update::Empty;
        for index in 0..rectangles {
            let destination = Rectangle {
                x: usize::from(stream.read_u16().await?),
                y: usize::from(stream.read_u16().await?),
                width: usize::from(stream.read_u16().await?),
                height: usize::from(stream.read_u16().await?),
            };
            let encoding = stream.read_i32().await?;
            if encoding == DESKTOP_SIZE {
                ensure!(index + 1 == rectangles, "VNC DesktopSize 必须位于更新末尾");
                *self = Self::new(destination.width as u16, destination.height as u16)?;
                events
                    .send(Event::Desktop {
                        width: self.width,
                        height: self.height,
                        layout: Layout::Fixed,
                    })
                    .await?;
                return Ok(Update::Resized);
            }
            if encoding == EXTENDED_DESKTOP_SIZE {
                let layout = read_layout(stream).await?;
                // The rest of a rejected reply (including its size) is undefined.
                if !matches!(update, Update::Drawn) {
                    update = Update::Layout;
                }
                if destination.x == 1 && destination.y != 0 {
                    events
                        .send(Event::Notice(match destination.y {
                            1 => "VNC 服务端禁止更改分辨率",
                            2 => "VNC 服务端资源不足，无法更改分辨率",
                            3 => "VNC 服务端不支持该分辨率或屏幕布局",
                            4 => "分辨率请求已转交远程系统，正在等待更新",
                            _ => "VNC 服务端拒绝了分辨率请求",
                        }))
                        .await?;
                    continue;
                }
                let (width, height) = (destination.width as u16, destination.height as u16);
                if (width, height) != (self.width, self.height) {
                    *self = Self::new(width, height)?;
                    update = Update::Drawn;
                }
                events
                    .send(Event::Desktop {
                        width,
                        height,
                        layout,
                    })
                    .await?;
                continue;
            }

            destination.validate(self.width, self.height)?;
            update_pixels += destination.width * destination.height;
            ensure!(update_pixels <= MAX_UPDATE_PIXELS, "VNC 帧更新超出大小限制");
            update = Update::Drawn;
            match encoding {
                RAW => {
                    for y in 0..destination.height {
                        let row = &mut self.bgra[destination.row(self.width, y)];
                        stream.read_exact(row).await?;
                        for pixel in row.chunks_exact_mut(4) {
                            pixel[3] = 255;
                        }
                    }
                }
                COPY_RECT => {
                    let source = Rectangle {
                        x: usize::from(stream.read_u16().await?),
                        y: usize::from(stream.read_u16().await?),
                        ..destination
                    };
                    source.validate(self.width, self.height)?;
                    // Move lower rows first when scrolling down so source rows remain intact.
                    for row in 0..destination.height {
                        let y = if destination.y > source.y {
                            destination.height - 1 - row
                        } else {
                            row
                        };
                        self.bgra.copy_within(
                            source.row(self.width, y),
                            destination.row(self.width, y).start,
                        );
                    }
                }
                _ => bail!("VNC 服务器发送了不受支持的帧编码（{encoding}）"),
            }
        }
        Ok(update)
    }
}

#[derive(Clone, Copy)]
struct Rectangle {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Rectangle {
    fn validate(self, width: u16, height: u16) -> Result<()> {
        ensure!(
            self.width > 0
                && self.height > 0
                && self.x + self.width <= usize::from(width)
                && self.y + self.height <= usize::from(height),
            "VNC 帧矩形超出桌面边界"
        );
        Ok(())
    }

    fn row(self, frame_width: u16, row: usize) -> Range<usize> {
        let start = ((self.y + row) * usize::from(frame_width) + self.x) * 4;
        start..start + self.width * 4
    }
}

enum Update {
    Drawn,
    Resized,
    Layout,
    Empty,
}

async fn read_layout(stream: &mut (impl AsyncRead + Unpin)) -> Result<Layout> {
    let count = stream.read_u8().await?;
    discard_bytes(stream, 3).await?;
    if count != 1 {
        discard_bytes(stream, usize::from(count) * 16).await?;
        return Ok(Layout::Multiple);
    }
    let id = stream.read_u32().await?;
    discard_bytes(stream, 8).await?; // screen position and size
    let flags = stream.read_u32().await?;
    Ok(Layout::Single(Screen { id, flags }))
}

fn set_desktop_size(width: u16, height: u16, screen: Screen) -> [u8; 24] {
    let mut request = [0; 24];
    request[0] = 251;
    request[2..4].copy_from_slice(&width.to_be_bytes());
    request[4..6].copy_from_slice(&height.to_be_bytes());
    request[6] = 1;
    request[8..12].copy_from_slice(&screen.id.to_be_bytes());
    request[16..18].copy_from_slice(&width.to_be_bytes());
    request[18..20].copy_from_slice(&height.to_be_bytes());
    request[20..24].copy_from_slice(&screen.flags.to_be_bytes());
    request
}

async fn read_updates(
    mut stream: impl AsyncRead + Unpin,
    mut frame: Frame,
    requests: mpsc::Sender<Request>,
    status: &watch::Sender<Status>,
    events: &mpsc::Sender<Event>,
) -> Result<()> {
    let mut incremental = false;
    loop {
        // A server may leave an incremental request pending until the desktop changes.
        let message = match stream.read_u8().await {
            Ok(message) => message,
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error).context("读取 VNC 消息失败"),
        };
        let update = timeout(
            MESSAGE_TIMEOUT,
            read_message(&mut stream, &mut frame, message, events, &requests),
        )
        .await
        .context("读取 VNC 消息超时")?
        .context("读取 VNC 消息失败")?;
        if let Some(update) = update {
            match update {
                // A non-incremental request would trigger another ExtendedDesktopSize.
                Update::Drawn | Update::Layout => incremental = true,
                Update::Resized => incremental = false,
                Update::Empty => {}
            }
            if matches!(update, Update::Drawn | Update::Resized) {
                status.send_replace(Status::Frame(FrameSnapshot::new(frame.clone())));
            }
            if requests
                .send(Request::Update(update_request(
                    frame.width,
                    frame.height,
                    incremental,
                )))
                .await
                .is_err()
            {
                return Ok(());
            }
        }
    }
}

async fn read_message(
    stream: &mut (impl AsyncRead + Unpin),
    frame: &mut Frame,
    message: u8,
    events: &mpsc::Sender<Event>,
    requests: &mpsc::Sender<Request>,
) -> Result<Option<Update>> {
    match message {
        0 => return frame.read_rectangles(stream, events).await.map(Some),
        1 => {
            stream.read_u8().await?; // Padding.
            stream.read_u16().await?; // First color index.
            let colors = usize::from(stream.read_u16().await?);
            discard_bytes(stream, colors * 6).await?;
        }
        2 => {} // Bell.
        3 => {
            let message = clipboard::read(stream).await?;
            requests.send(Request::Clipboard(message)).await?;
        }
        _ => bail!("VNC 服务器发送了不受支持的消息（{message}）"),
    }
    Ok(None)
}

fn update_request(width: u16, height: u16, incremental: bool) -> [u8; 10] {
    let mut message = [3, u8::from(incremental), 0, 0, 0, 0, 0, 0, 0, 0];
    message[6..8].copy_from_slice(&width.to_be_bytes());
    message[8..10].copy_from_slice(&height.to_be_bytes());
    message
}

async fn write_events(
    mut stream: impl AsyncWrite + Unpin,
    mut input: mpsc::Receiver<Input>,
    mut requests: mpsc::Receiver<Request>,
    events: &mpsc::Sender<Event>,
) -> Result<()> {
    let mut clipboard = clipboard::Clipboard::default();
    loop {
        tokio::select! {
            // Complete protocol replies before acting on the next UI command.
            // The reader queues at most one reply and runs in this same task.
            biased;
            request = requests.recv() => match request {
                Some(Request::Update(request)) => write_message(&mut stream, &request).await?,
                Some(Request::Clipboard(message)) => {
                    if let Some(reply) = clipboard.receive(message, events).await? {
                        write_message(&mut stream, &reply).await?;
                    }
                }
                None => return Ok(()),
            },
            event = input.recv() => match event {
                Some(Input::Resize { width, height, screen }) => {
                    frame_pixels(width, height)?;
                    write_message(&mut stream, &set_desktop_size(width, height, screen)).await?;
                }
                Some(Input::Clipboard(text)) => {
                    if !clipboard.disabled {
                        let message = clipboard.offer(&text)?;
                        write_message(&mut stream, &message).await?;
                    }
                }
                Some(Input::ResetClipboard { enabled }) => clipboard.reset(enabled),
                Some(Input::Key { keysym, down }) => {
                    let mut message = [4, u8::from(down), 0, 0, 0, 0, 0, 0];
                    message[4..8].copy_from_slice(&keysym.to_be_bytes());
                    write_message(&mut stream, &message).await?;
                }
                Some(Input::Pointer { buttons, x, y }) => {
                    let mut message = [5, buttons, 0, 0, 0, 0];
                    message[2..4].copy_from_slice(&x.to_be_bytes());
                    message[4..6].copy_from_slice(&y.to_be_bytes());
                    write_message(&mut stream, &message).await?;
                }
                None => return Ok(()),
            },
        }
    }
}

async fn write_message(stream: &mut (impl AsyncWrite + Unpin), message: &[u8]) -> Result<()> {
    timeout(MESSAGE_TIMEOUT, stream.write_all(message))
        .await
        .context("发送 VNC 消息超时")?
        .context("发送 VNC 消息失败")
}

#[cfg(test)]
mod tests;
