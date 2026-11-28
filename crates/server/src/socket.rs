use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use crabby_store::UserId;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::watch;

use crate::app::{App, Backend};
use crate::jellyfin::{self, Binding};

const ACCEPT_SUFFIX: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const WEBSOCKET: &str = "websocket";
const UPGRADE: &str = "upgrade";
const VERSION: &str = "13";
const VERSION_HEADER: &str = "sec-websocket-version";
const KEY_HEADER: &str = "sec-websocket-key";
const ACCEPT_HEADER: &str = "sec-websocket-accept";
const KEY_TEXT_LETTERS: usize = 24;
const KEY_PADDING: &str = "==";
const KEEP_ALIVE_SECONDS: u64 = 60;
const IDLE_LIMIT: Duration = Duration::from_secs(KEEP_ALIVE_SECONDS * 3);
const WRITE_LIMIT: Duration = Duration::from_secs(10);
const LINGER: Duration = Duration::from_secs(2);
const MAX_DRAIN_BYTES: usize = 1024 * 1024;
const DRAIN_BUFFER_BYTES: usize = 4096;
const MAX_SOCKETS: usize = 1024;
const MAX_SOCKETS_PER_USER: usize = 16;
const MAX_MESSAGE: usize = 64 * 1024;
const MAX_CONTROL: usize = 125;
const SMALL_FRAME: usize = 1024;
const MAX_HEADER: usize = 10;
const FINAL: u8 = 0x80;
const RESERVED: u8 = 0x70;
const OPCODE: u8 = 0x0f;
const CONTROL: u8 = 0x08;
const MASKED: u8 = 0x80;
const LENGTH: u8 = 0x7f;
const LENGTH_16: u8 = 126;
const LENGTH_64: u8 = 127;
const CONTINUATION: u8 = 0x0;
const TEXT: u8 = 0x1;
const BINARY: u8 = 0x2;
const CLOSE: u8 = 0x8;
const PING: u8 = 0x9;
const PONG: u8 = 0xa;
const CLOSE_NORMAL: u16 = 1000;
const CLOSE_PROTOCOL_ERROR: u16 = 1002;
const CLOSE_BAD_DATA: u16 = 1007;
const CLOSE_TOO_BIG: u16 = 1009;
const CLOSE_GOING_AWAY: u16 = 1001;
const SENDABLE_CLOSE_CODES: [(u16, u16); 3] = [(1000, 1003), (1007, 1011), (3000, 4999)];
const MASK_BYTES: usize = 4;

#[derive(Default)]
struct Counts {
    total: usize,
    users: HashMap<i64, usize>,
}

static COUNTS: LazyLock<Mutex<Counts>> = LazyLock::new(Mutex::default);

struct Slot {
    user: i64,
}

impl Slot {
    fn take(user: UserId) -> Option<Self> {
        let mut counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
        let used = counts.users.get(&user.0).copied().unwrap_or_default();
        if counts.total >= MAX_SOCKETS || used >= MAX_SOCKETS_PER_USER {
            return None;
        }
        counts.total += 1;
        counts.users.insert(user.0, used + 1);
        Some(Self { user: user.0 })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
        counts.total = counts.total.saturating_sub(1);
        if let Some(used) = counts.users.get_mut(&self.user) {
            *used = used.saturating_sub(1);
            if *used == 0 {
                counts.users.remove(&self.user);
            }
        }
    }
}

fn has_token(headers: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| part.trim().eq_ignore_ascii_case(token))
}

fn valid_key(key: &str) -> bool {
    let key = key.trim();
    key.len() == KEY_TEXT_LETTERS
        && key.ends_with(KEY_PADDING)
        && key
            .trim_end_matches('=')
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
}

pub fn accept_key(key: &str) -> String {
    let mut input = key.trim().as_bytes().to_vec();
    input.extend_from_slice(ACCEPT_SUFFIX);
    btls::base64::encode_block(&btls::sha::sha1(&input))
}

pub async fn socket<B: Backend>(State(app): State<App<B>>, mut request: Request) -> Response {
    let headers = request.headers();
    let Some((user, _)) =
        jellyfin::authenticated(&app.auth, headers, request.uri(), Binding::Token)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let key = headers
        .get(KEY_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|key| valid_key(key));
    let version = headers
        .get(VERSION_HEADER)
        .and_then(|value| value.to_str().ok());
    if version.is_some_and(|version| version.trim() != VERSION) {
        let mut response = StatusCode::UPGRADE_REQUIRED.into_response();
        response
            .headers_mut()
            .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
        return response;
    }
    let (Some(key), Some(_)) = (key, version) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !has_token(headers, header::UPGRADE, WEBSOCKET)
        || !has_token(headers, header::CONNECTION, UPGRADE)
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(accept) = HeaderValue::from_str(&accept_key(key)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(slot) = Slot::take(user.id) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let upgrade = hyper::upgrade::on(&mut request);
    let stop = app.stop.clone();
    tokio::spawn(async move {
        if let Ok(upgraded) = upgrade.await {
            let _ = serve(TokioIo::new(upgraded), stop).await;
        }
        drop(slot);
    });
    let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let headers = response.headers_mut();
    headers.insert(header::UPGRADE, HeaderValue::from_static(WEBSOCKET));
    headers.insert(header::CONNECTION, HeaderValue::from_static(UPGRADE));
    headers.insert(ACCEPT_HEADER, accept);
    response
}

enum Frame {
    Text,
    Binary,
    Ping(usize),
    Close(u16),
    Failed(u16),
}

struct Incoming {
    message: Vec<u8>,
    fragmented: bool,
    binary: bool,
    control: [u8; MAX_CONTROL],
}

fn unmask(payload: &mut [u8], mask: [u8; MASK_BYTES]) {
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[index % MASK_BYTES];
    }
}

fn sendable(code: u16) -> bool {
    SENDABLE_CLOSE_CODES
        .iter()
        .any(|(low, high)| (*low..=*high).contains(&code))
}

impl Incoming {
    const fn new() -> Self {
        Self {
            message: Vec::new(),
            fragmented: false,
            binary: false,
            control: [0u8; MAX_CONTROL],
        }
    }

    async fn next<R: AsyncRead + Unpin>(&mut self, reader: &mut R) -> std::io::Result<Frame> {
        loop {
            let mut head = [0u8; 2];
            reader.read_exact(&mut head).await?;
            let opcode = head[0] & OPCODE;
            let last = head[0] & FINAL != 0;
            if head[0] & RESERVED != 0 || head[1] & MASKED == 0 {
                return Ok(Frame::Failed(CLOSE_PROTOCOL_ERROR));
            }
            let length = match head[1] & LENGTH {
                LENGTH_16 => u64::from(reader.read_u16().await?),
                LENGTH_64 => reader.read_u64().await?,
                short => u64::from(short),
            };
            let mut mask = [0u8; MASK_BYTES];
            if opcode & CONTROL != 0 {
                let length = usize::try_from(length).unwrap_or(usize::MAX);
                if !last || length > MAX_CONTROL {
                    return Ok(Frame::Failed(CLOSE_PROTOCOL_ERROR));
                }
                reader.read_exact(&mut mask).await?;
                let payload = &mut self.control[..length];
                reader.read_exact(payload).await?;
                unmask(payload, mask);
                match opcode {
                    PING => return Ok(Frame::Ping(length)),
                    PONG => continue,
                    CLOSE => return Ok(close_reply(payload)),
                    _ => return Ok(Frame::Failed(CLOSE_PROTOCOL_ERROR)),
                }
            }
            let starts = matches!(opcode, TEXT | BINARY);
            if (starts && self.fragmented) || (opcode == CONTINUATION && !self.fragmented) {
                return Ok(Frame::Failed(CLOSE_PROTOCOL_ERROR));
            }
            if !starts && opcode != CONTINUATION {
                return Ok(Frame::Failed(CLOSE_PROTOCOL_ERROR));
            }
            if starts {
                self.message.clear();
                self.binary = opcode == BINARY;
            }
            let start = self.message.len();
            let Some(length) = usize::try_from(length)
                .ok()
                .filter(|length| start.saturating_add(*length) <= MAX_MESSAGE)
            else {
                return Ok(Frame::Failed(CLOSE_TOO_BIG));
            };
            reader.read_exact(&mut mask).await?;
            self.message.resize(start + length, 0);
            let payload = &mut self.message[start..];
            reader.read_exact(payload).await?;
            unmask(payload, mask);
            self.fragmented = !last;
            if last {
                return Ok(if self.binary {
                    Frame::Binary
                } else {
                    Frame::Text
                });
            }
        }
    }
}

fn close_reply(payload: &[u8]) -> Frame {
    match payload {
        [] => Frame::Close(CLOSE_NORMAL),
        [high, low, reason @ ..] => {
            let code = u16::from_be_bytes([*high, *low]);
            if sendable(code) && std::str::from_utf8(reason).is_ok() {
                Frame::Close(code)
            } else {
                Frame::Failed(CLOSE_PROTOCOL_ERROR)
            }
        }
        [_] => Frame::Failed(CLOSE_PROTOCOL_ERROR),
    }
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut header = [0u8; MAX_HEADER];
    header[0] = FINAL | opcode;
    let header_length = match u16::try_from(payload.len()) {
        Ok(length) if length < u16::from(LENGTH_16) => {
            header[1] = u8::try_from(length).unwrap_or(LENGTH);
            2
        }
        Ok(length) => {
            header[1] = LENGTH_16;
            header[2..4].copy_from_slice(&length.to_be_bytes());
            4
        }
        Err(_) => {
            header[1] = LENGTH_64;
            let length = u64::try_from(payload.len()).unwrap_or(u64::MAX);
            header[2..MAX_HEADER].copy_from_slice(&length.to_be_bytes());
            MAX_HEADER
        }
    };
    let write = async {
        if payload.len() <= SMALL_FRAME {
            let mut frame = [0u8; MAX_HEADER + SMALL_FRAME];
            let total = header_length + payload.len();
            frame[..header_length].copy_from_slice(&header[..header_length]);
            frame[header_length..total].copy_from_slice(payload);
            writer.write_all(&frame[..total]).await?;
        } else {
            writer.write_all(&header[..header_length]).await?;
            writer.write_all(payload).await?;
        }
        writer.flush().await
    };
    tokio::time::timeout(WRITE_LIMIT, write)
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

async fn finish<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R,
    writer: &mut W,
    code: u16,
) -> std::io::Result<()> {
    write_frame(writer, CLOSE, &code.to_be_bytes()).await?;
    let drain = async {
        let mut buffer = [0u8; DRAIN_BUFFER_BYTES];
        let mut drained = 0;
        while drained < MAX_DRAIN_BYTES {
            match reader.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => drained += read,
            }
        }
    };
    let _ = tokio::time::timeout(LINGER, drain).await;
    let _ = tokio::time::timeout(WRITE_LIMIT, writer.shutdown()).await;
    Ok(())
}

fn message(kind: &str, data: Option<Value>) -> Vec<u8> {
    let mut value = json!({
        "MessageType": kind,
        "MessageId": crate::ids::message(),
    });
    if let Some(data) = data {
        value["Data"] = data;
    }
    value.to_string().into_bytes()
}

fn message_type(payload: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(payload).ok()?;
    value.get("MessageType")?.as_str().map(str::to_owned)
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopping| *stopping).await;
}

pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    mut stop: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut incoming = Incoming::new();
    write_frame(
        &mut writer,
        TEXT,
        &message("ForceKeepAlive", Some(json!(KEEP_ALIVE_SECONDS))),
    )
    .await?;
    loop {
        let frame = tokio::select! {
            frame = tokio::time::timeout(IDLE_LIMIT, incoming.next(&mut reader)) => frame,
            () = stopped(&mut stop) => {
                return finish(&mut reader, &mut writer, CLOSE_GOING_AWAY).await;
            }
        };
        let Ok(frame) = frame else {
            return finish(&mut reader, &mut writer, CLOSE_GOING_AWAY).await;
        };
        match frame? {
            Frame::Text => {
                let Ok(text) = std::str::from_utf8(&incoming.message) else {
                    return finish(&mut reader, &mut writer, CLOSE_BAD_DATA).await;
                };
                if message_type(text.as_bytes()).as_deref() == Some("KeepAlive") {
                    write_frame(&mut writer, TEXT, &message("KeepAlive", None)).await?;
                }
            }
            Frame::Binary => {}
            Frame::Ping(length) => {
                let payload = incoming.control;
                write_frame(&mut writer, PONG, &payload[..length]).await?;
            }
            Frame::Close(code) => return finish(&mut reader, &mut writer, code).await,
            Frame::Failed(code) => return finish(&mut reader, &mut writer, code).await,
        }
    }
}
