use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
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
const KEEP_ALIVE_SECONDS: u64 = 60;
const IDLE_LIMIT: Duration = Duration::from_secs(KEEP_ALIVE_SECONDS * 3);
const MAX_MESSAGE: usize = 64 * 1024;
const FINAL: u8 = 0x80;
const RESERVED: u8 = 0x70;
const OPCODE: u8 = 0x0f;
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
const CLOSE_PROTOCOL_ERROR: u16 = 1002;
const CLOSE_TOO_BIG: u16 = 1009;
const CLOSE_GOING_AWAY: u16 = 1001;
const MASK_BYTES: usize = 4;

fn has_token(headers: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| part.trim().eq_ignore_ascii_case(token))
}

pub fn accept_key(key: &str) -> String {
    let mut input = key.trim().as_bytes().to_vec();
    input.extend_from_slice(ACCEPT_SUFFIX);
    btls::base64::encode_block(&btls::sha::sha1(&input))
}

pub async fn socket<B: Backend>(State(app): State<App<B>>, mut request: Request) -> Response {
    let headers = request.headers();
    if jellyfin::authenticated(&app.auth, headers, request.uri(), Binding::Token).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let key = headers
        .get(KEY_HEADER)
        .and_then(|value| value.to_str().ok());
    let version = headers
        .get(VERSION_HEADER)
        .and_then(|value| value.to_str().ok());
    let (Some(key), Some(VERSION)) = (key, version) else {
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
    let upgrade = hyper::upgrade::on(&mut request);
    let stop = app.stop.clone();
    tokio::spawn(async move {
        if let Ok(upgraded) = upgrade.await {
            let _ = serve(TokioIo::new(upgraded), stop).await;
        }
    });
    let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let headers = response.headers_mut();
    headers.insert(header::UPGRADE, HeaderValue::from_static(WEBSOCKET));
    headers.insert(header::CONNECTION, HeaderValue::from_static(UPGRADE));
    headers.insert(ACCEPT_HEADER, accept);
    response
}

enum Frame {
    Text(Vec<u8>),
    Ping(Vec<u8>),
    Close,
    Failed(u16),
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<(u8, bool, Vec<u8>)> {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head).await?;
    let opcode = head[0] & OPCODE;
    let last = head[0] & FINAL != 0;
    if head[0] & RESERVED != 0 || head[1] & MASKED == 0 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let length = match head[1] & LENGTH {
        LENGTH_16 => u64::from(reader.read_u16().await?),
        LENGTH_64 => reader.read_u64().await?,
        short => u64::from(short),
    };
    let length = usize::try_from(length)
        .ok()
        .filter(|length| *length <= MAX_MESSAGE)
        .ok_or(std::io::ErrorKind::FileTooLarge)?;
    let mut mask = [0u8; MASK_BYTES];
    reader.read_exact(&mut mask).await?;
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload).await?;
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[index % MASK_BYTES];
    }
    Ok((opcode, last, payload))
}

async fn next_message<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<Frame> {
    let mut message: Option<Vec<u8>> = None;
    loop {
        let (opcode, last, payload) = match read_frame(reader).await {
            Ok(frame) => frame,
            Err(error) if error.kind() == std::io::ErrorKind::FileTooLarge => {
                return Ok(Frame::Failed(CLOSE_TOO_BIG));
            }
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Ok(Frame::Failed(CLOSE_PROTOCOL_ERROR));
            }
            Err(error) => return Err(error),
        };
        match opcode {
            PING if last => return Ok(Frame::Ping(payload)),
            PONG if last => {}
            CLOSE if last => return Ok(Frame::Close),
            TEXT | BINARY if message.is_none() => {
                if last {
                    return Ok(Frame::Text(payload));
                }
                message = Some(payload);
            }
            CONTINUATION if message.is_some() => {
                let mut joined = message.take().unwrap_or_default();
                if joined.len() + payload.len() > MAX_MESSAGE {
                    return Ok(Frame::Failed(CLOSE_TOO_BIG));
                }
                joined.extend_from_slice(&payload);
                if last {
                    return Ok(Frame::Text(joined));
                }
                message = Some(joined);
            }
            _ => return Ok(Frame::Failed(CLOSE_PROTOCOL_ERROR)),
        }
    }
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(FINAL | opcode);
    match u16::try_from(payload.len()) {
        Ok(length) if length < u16::from(LENGTH_16) => frame.push(length as u8),
        Ok(length) => {
            frame.push(LENGTH_16);
            frame.extend_from_slice(&length.to_be_bytes());
        }
        Err(_) => {
            frame.push(LENGTH_64);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(payload);
    writer.write_all(&frame).await?;
    writer.flush().await
}

async fn close<W: AsyncWrite + Unpin>(writer: &mut W, code: u16) -> std::io::Result<()> {
    write_frame(writer, CLOSE, &code.to_be_bytes()).await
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
    write_frame(
        &mut writer,
        TEXT,
        &message("ForceKeepAlive", Some(json!(KEEP_ALIVE_SECONDS))),
    )
    .await?;
    loop {
        let frame = tokio::select! {
            frame = tokio::time::timeout(IDLE_LIMIT, next_message(&mut reader)) => frame,
            () = stopped(&mut stop) => {
                return close(&mut writer, CLOSE_GOING_AWAY).await;
            }
        };
        let Ok(frame) = frame else {
            return close(&mut writer, CLOSE_GOING_AWAY).await;
        };
        match frame? {
            Frame::Text(payload) => {
                if message_type(&payload).as_deref() == Some("KeepAlive") {
                    write_frame(&mut writer, TEXT, &message("KeepAlive", None)).await?;
                }
            }
            Frame::Ping(payload) => write_frame(&mut writer, PONG, &payload).await?,
            Frame::Close => return write_frame(&mut writer, CLOSE, &[]).await,
            Frame::Failed(code) => return close(&mut writer, code).await,
        }
    }
}
