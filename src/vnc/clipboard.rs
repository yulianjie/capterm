use std::io::{Read, Write};

use anyhow::{Result, ensure};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;

use super::{Event, MAX_CLIPBOARD_BYTES, discard_bytes};

const TEXT: u32 = 1;
const CAPS: u32 = 1 << 24;
const REQUEST: u32 = 1 << 25;
const PEEK: u32 = 1 << 26;
const NOTIFY: u32 = 1 << 27;
const PROVIDE: u32 = 1 << 28;
const ACTIONS: u32 = 0xff00_0000;

pub(super) enum Message {
    Capabilities { flags: u32, limit: usize },
    Notify(bool),
    Request,
    Peek,
    Text(String),
    Ignored,
    TooLarge,
}

pub(super) async fn read(stream: &mut (impl AsyncRead + Unpin)) -> Result<Message> {
    discard_bytes(stream, 3).await?;
    let signed = stream.read_i32().await?;
    let length = signed.unsigned_abs() as usize;
    // Allow for zlib overhead. Skip ordinary large copies without dropping the session.
    let limit = if signed < 0 {
        MAX_CLIPBOARD_BYTES + 4096
    } else {
        MAX_CLIPBOARD_BYTES
    };
    if length > limit {
        ensure!(
            length <= 16 * MAX_CLIPBOARD_BYTES,
            "VNC 剪贴板消息超出长度限制"
        );
        discard_bytes(stream, length).await?;
        return Ok(Message::TooLarge);
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await?;
    if signed >= 0 {
        // Some legacy servers use UTF-8 in place of the original Latin-1.
        let text = String::from_utf8(bytes)
            .unwrap_or_else(|error| error.into_bytes().into_iter().map(char::from).collect());
        return Ok(Message::Text(text));
    }

    let Some((header, data)) = bytes.split_first_chunk::<4>() else {
        return Ok(Message::Ignored);
    };
    let flags = u32::from_be_bytes(*header);
    let text = flags & TEXT != 0;
    if flags & CAPS != 0 {
        let limit = data
            .first_chunk::<4>()
            .map_or(0, |size| u32::from_be_bytes(*size) as usize);
        return Ok(Message::Capabilities { flags, limit });
    }
    Ok(match flags & ACTIONS {
        NOTIFY => Message::Notify(text),
        REQUEST if text => Message::Request,
        PEEK => Message::Peek,
        PROVIDE if text => decode_text(data).unwrap_or(Message::Ignored),
        _ => Message::Ignored,
    })
}

fn decode_text(data: &[u8]) -> Result<Message> {
    // Text is the first format. Never inflate other formats or unbounded data.
    let mut decoder = ZlibDecoder::new(data);
    let mut size = [0; 4];
    decoder.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size > MAX_CLIPBOARD_BYTES {
        return Ok(Message::TooLarge);
    }
    let mut text = vec![0; size];
    decoder.read_exact(&mut text)?;
    ensure!(text.pop() == Some(0), "VNC 剪贴板文本缺少结束符");
    Ok(Message::Text(String::from_utf8(text)?))
}

fn extended(flags: u32, data: &[u8]) -> Vec<u8> {
    let mut message = vec![6, 0, 0, 0];
    message.extend_from_slice(&(-(4 + data.len() as i32)).to_be_bytes());
    message.extend_from_slice(&flags.to_be_bytes());
    message.extend_from_slice(data);
    message
}

#[derive(Default)]
pub(super) struct Clipboard {
    flags: u32,
    limit: usize,
    pub(super) disabled: bool,
    // Only retain data explicitly offered by the user. A server request must
    // never cause a read of the system clipboard.
    offered: Option<Vec<u8>>,
}

impl Clipboard {
    pub(super) fn reset(&mut self, enabled: bool) {
        self.disabled = !enabled;
        self.offered = None;
    }

    pub(super) fn offer(&mut self, text: &str) -> Result<Vec<u8>> {
        self.offered = None;
        if self.flags & (TEXT | PROVIDE) != (TEXT | PROVIDE) {
            let bytes = if text.chars().all(|ch| ch as u32 <= 255) {
                text.chars().map(|ch| ch as u8).collect::<Vec<_>>()
            } else {
                text.as_bytes().to_vec()
            };
            let mut message = vec![6, 0, 0, 0];
            message.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            message.extend_from_slice(&bytes);
            return Ok(message);
        }
        let mut text = text.replace('\n', "\r\n");
        text.push('\0');
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&(text.len() as u32).to_be_bytes())?;
        encoder.write_all(text.as_bytes())?;
        let provide = extended(PROVIDE | TEXT, &encoder.finish()?);
        if text.len() > self.limit && self.flags & NOTIFY != 0 {
            self.offered = Some(provide);
            return Ok(extended(NOTIFY | TEXT, &[]));
        }
        Ok(provide)
    }

    pub(super) async fn receive(
        &mut self,
        message: Message,
        events: &mpsc::Sender<Event>,
    ) -> Result<Option<Vec<u8>>> {
        match message {
            Message::Capabilities { flags, limit } => {
                self.flags = flags;
                self.limit = limit;
                return Ok(Some(extended(
                    CAPS | TEXT | REQUEST | PEEK | NOTIFY | PROVIDE,
                    &0u32.to_be_bytes(),
                )));
            }
            _ if self.disabled => {}
            Message::Notify(text) => {
                self.offered = None;
                if text && self.flags & REQUEST != 0 {
                    return Ok(Some(extended(REQUEST | TEXT, &[])));
                }
            }
            Message::Request => return Ok(self.offered.clone()),
            Message::Peek if self.flags & NOTIFY != 0 => {
                let formats = if self.offered.is_some() { TEXT } else { 0 };
                return Ok(Some(extended(NOTIFY | formats, &[])));
            }
            Message::Text(text) => {
                self.offered = None;
                if !text.is_empty() && !text.contains('\0') {
                    events
                        .send(Event::Clipboard(text.replace("\r\n", "\n")))
                        .await?;
                }
            }
            Message::TooLarge => {
                events
                    .send(Event::Notice("远程剪贴板文本超过 1 MiB，已跳过"))
                    .await?;
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn classic_clipboard_uses_latin1_and_accepts_utf8() {
        let mut clipboard = Clipboard::default();
        let (events, mut rx) = mpsc::channel(1);
        let sent = clipboard.offer("café\n").unwrap();
        assert_eq!(sent, b"\x06\0\0\0\0\0\0\x05caf\xe9\n");
        for (bytes, expected) in [(sent, "café\n"), (clipboard.offer("中文").unwrap(), "中文")]
        {
            let message = read(&mut &bytes[1..]).await.unwrap();
            clipboard.receive(message, &events).await.unwrap();
            assert_eq!(rx.recv().await, Some(Event::Clipboard(expected.into())));
        }
    }

    #[tokio::test]
    async fn extended_clipboard_exchanges_utf8_on_request_and_forgets_previous_offers() {
        let mut clipboard = Clipboard::default();
        let (events, mut rx) = mpsc::channel(1);
        let caps = read(&mut &b"\0\0\0\xff\xff\xff\xf8\x1f\0\0\x01\0\0\0\0"[..])
            .await
            .unwrap();
        let answer = clipboard.receive(caps, &events).await.unwrap().unwrap();
        assert_eq!(&answer[8..], &[0x1f, 0, 0, 1, 0, 0, 0, 0]);
        assert!(
            clipboard
                .receive(Message::Request, &events)
                .await
                .unwrap()
                .is_none()
        );
        let notify = clipboard.offer("测试\n🎈").unwrap();
        assert_eq!(&notify[4..], &[255, 255, 255, 252, 8, 0, 0, 1]);
        let provide = clipboard
            .receive(Message::Request, &events)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&provide[8..12], &[16, 0, 0, 1]);
        let mut raw = Vec::new();
        ZlibDecoder::new(&provide[12..])
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(&raw[..4], &[0, 0, 0, 13]);
        assert_eq!(&raw[4..], "测试\r\n🎈\0".as_bytes());
        clipboard.reset(false);
        assert!(
            clipboard
                .receive(Message::Notify(true), &events)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            clipboard
                .receive(Message::Request, &events)
                .await
                .unwrap()
                .is_none()
        );

        clipboard.reset(true);
        let incoming = read(&mut &notify[1..]).await.unwrap();
        let request = clipboard.receive(incoming, &events).await.unwrap().unwrap();
        assert_eq!(&request[8..], &[2, 0, 0, 1]);
        let incoming = read(&mut &provide[1..]).await.unwrap();
        clipboard.receive(incoming, &events).await.unwrap();
        assert_eq!(rx.recv().await, Some(Event::Clipboard("测试\n🎈".into())));
    }

    #[tokio::test]
    async fn clipboard_size_limits_preserve_message_boundaries_and_bound_inflation() {
        let mut bytes = vec![0; 3];
        bytes.extend_from_slice(&(MAX_CLIPBOARD_BYTES as u32 + 1).to_be_bytes());
        bytes.resize(7 + MAX_CLIPBOARD_BYTES + 1, 0);
        bytes.push(2);
        let mut stream = bytes.as_slice();
        assert!(matches!(
            read(&mut stream).await.unwrap(),
            Message::TooLarge
        ));
        assert_eq!(stream, &[2]);
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&u32::MAX.to_be_bytes()).unwrap();
        assert!(matches!(
            decode_text(&encoder.finish().unwrap()).unwrap(),
            Message::TooLarge
        ));
    }
}
