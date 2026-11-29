use bytes::{Bytes, BytesMut};
use crabby_config::credentials::NntpLogin;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::Error;
use crate::yenc::{Decoder, Part};

const READ_BUFFER: usize = 256 * 1024;
const MAX_LINE: usize = 64 * 1024;
const MAX_MESSAGE_ID: usize = 250;
const STATUS_DIGITS: usize = 3;
const POSTING_ALLOWED: u16 = 200;
const POSTING_PROHIBITED: u16 = 201;
const BODY_FOLLOWS: u16 = 222;
const ARTICLE_EXISTS: u16 = 223;
const AUTHENTICATED: u16 = 281;
const PASSWORD_NEEDED: u16 = 381;
const NO_SUCH_ARTICLE: u16 = 430;
const AUTHENTICATION_FAILED: u16 = 481;
const AUTHENTICATION_OUT_OF_SEQUENCE: u16 = 482;
const SERVICE_UNAVAILABLE: u16 = 400;
const ACCESS_DENIED: u16 = 502;
const TERMINATOR: &[u8] = b".";
const STUFFED_DOT: &[u8] = b"..";
const LINE_END: &[u8] = b"\r\n";

#[derive(Clone, Debug)]
pub struct Article {
    pub part: Part,
    pub data: Bytes,
}

struct Body<'a> {
    decoder: Decoder,
    failure: Option<Error>,
    output: &'a mut BytesMut,
}

impl Body<'_> {
    fn line(&mut self, line: &[u8]) -> bool {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line == TERMINATOR {
            return true;
        }
        if self.failure.is_none() {
            let start = usize::from(line.starts_with(STUFFED_DOT));
            if let Err(error) = self.decoder.line(&line[start..], self.output) {
                self.failure = Some(error);
            }
        }
        false
    }
}

pub struct Connection<S> {
    reader: BufReader<S>,
    line: Vec<u8>,
    command: Vec<u8>,
    output: BytesMut,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_MESSAGE_ID
        && id
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'<' && byte != b'>')
}

const LIMIT_WORDS: [&[u8]; 2] = [b"connection", b"limit"];

fn mentions_limit(line: &[u8]) -> bool {
    let lower = line.to_ascii_lowercase();
    LIMIT_WORDS
        .iter()
        .any(|word| lower.windows(word.len()).any(|window| window == *word))
}

fn refusal(code: u16) -> Error {
    match code {
        SERVICE_UNAVAILABLE | ACCESS_DENIED => Error::Busy,
        AUTHENTICATION_FAILED | AUTHENTICATION_OUT_OF_SEQUENCE => Error::Login,
        code => Error::Status(code),
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
    pub async fn open(stream: S, login: Option<&NntpLogin>) -> Result<Self, Error> {
        let mut connection = Self {
            reader: BufReader::with_capacity(READ_BUFFER, stream),
            line: Vec::with_capacity(MAX_LINE),
            command: Vec::new(),
            output: BytesMut::new(),
        };
        match connection.status().await? {
            POSTING_ALLOWED | POSTING_PROHIBITED => {}
            code => return Err(refusal(code)),
        }
        if let Some(login) = login {
            connection.login(login).await?;
        }
        Ok(connection)
    }

    async fn login(&mut self, login: &NntpLogin) -> Result<(), Error> {
        let sent = self
            .send(&[b"AUTHINFO USER ", login.username.expose().as_bytes()])
            .await;
        self.wipe();
        sent?;
        match self.status().await? {
            AUTHENTICATED => return Ok(()),
            PASSWORD_NEEDED => {}
            code => return Err(self.login_refusal(code)),
        }
        let sent = self
            .send(&[b"AUTHINFO PASS ", login.password.expose().as_bytes()])
            .await;
        self.wipe();
        sent?;
        match self.status().await? {
            AUTHENTICATED => Ok(()),
            code => Err(self.login_refusal(code)),
        }
    }

    fn wipe(&mut self) {
        self.command.clear();
        self.command.resize(self.command.capacity(), 0);
        self.command.clear();
    }

    fn login_refusal(&self, code: u16) -> Error {
        match refusal(code) {
            Error::Login if mentions_limit(&self.line) => Error::Busy,
            error => error,
        }
    }

    fn queue(&mut self, parts: &[&[u8]]) {
        for part in parts {
            self.command.extend_from_slice(part);
        }
        self.command.extend_from_slice(LINE_END);
    }

    async fn flush(&mut self) -> Result<(), Error> {
        let stream = self.reader.get_mut();
        stream.write_all(&self.command).await?;
        stream.flush().await?;
        self.command.clear();
        Ok(())
    }

    async fn send(&mut self, parts: &[&[u8]]) -> Result<(), Error> {
        self.command.clear();
        let length = parts.iter().map(|part| part.len()).sum::<usize>() + LINE_END.len();
        self.command.reserve(length);
        self.queue(parts);
        self.flush().await
    }

    async fn read_line(&mut self) -> Result<(), Error> {
        self.line.clear();
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                return Err(Error::Io(std::io::ErrorKind::UnexpectedEof));
            }
            if let Some(position) = memchr::memchr(b'\n', available) {
                self.line.extend_from_slice(&available[..=position]);
                self.reader.consume(position + 1);
                break;
            }
            let length = available.len();
            self.line.extend_from_slice(available);
            self.reader.consume(length);
            if self.line.len() > MAX_LINE {
                return Err(Error::Protocol);
            }
        }
        while self
            .line
            .last()
            .is_some_and(|&byte| byte == b'\n' || byte == b'\r')
        {
            self.line.pop();
        }
        Ok(())
    }

    async fn status(&mut self) -> Result<u16, Error> {
        self.read_line().await?;
        let digits = self.line.get(..STATUS_DIGITS).ok_or(Error::Protocol)?;
        std::str::from_utf8(digits)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or(Error::Protocol)
    }

    pub async fn body(&mut self, id: &str) -> Result<Article, Error> {
        if !valid_id(id) {
            return Err(Error::BadId);
        }
        self.send(&[b"BODY <", id.as_bytes(), b">"]).await?;
        match self.status().await? {
            BODY_FOLLOWS => {}
            NO_SUCH_ARTICLE => return Err(Error::Missing),
            code => return Err(refusal(code)),
        }
        self.output.clear();
        let mut body = Body {
            decoder: Decoder::default(),
            failure: None,
            output: &mut self.output,
        };
        self.line.clear();
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                return Err(Error::Io(std::io::ErrorKind::UnexpectedEof));
            }
            let mut used = 0;
            let mut ended = false;
            if !self.line.is_empty() {
                let Some(position) = memchr::memchr(b'\n', available) else {
                    let length = available.len();
                    self.line.extend_from_slice(available);
                    self.reader.consume(length);
                    if self.line.len() > MAX_LINE {
                        return Err(Error::Protocol);
                    }
                    continue;
                };
                self.line.extend_from_slice(&available[..position]);
                used = position + 1;
                ended = body.line(&self.line);
                self.line.clear();
            }
            while !ended {
                let rest = &available[used..];
                let Some(position) = memchr::memchr(b'\n', rest) else {
                    self.line.extend_from_slice(rest);
                    used = available.len();
                    break;
                };
                ended = body.line(&rest[..position]);
                used += position + 1;
            }
            self.reader.consume(used);
            if ended {
                break;
            }
            if self.line.len() > MAX_LINE {
                return Err(Error::Protocol);
            }
        }
        let Body {
            decoder, failure, ..
        } = body;
        let part = match failure {
            Some(error) => Err(error),
            None => decoder.finish(&self.output),
        };
        let data = self.output.split().freeze();
        Ok(Article { part: part?, data })
    }

    pub async fn stat(&mut self, ids: &[&str]) -> Result<Vec<bool>, Error> {
        if !ids.iter().all(|id| valid_id(id)) {
            return Err(Error::BadId);
        }
        self.command.clear();
        for id in ids {
            self.queue(&[b"STAT <", id.as_bytes(), b">"]);
        }
        self.flush().await?;
        let mut present = Vec::with_capacity(ids.len());
        let mut failure = None;
        for _ in ids {
            match self.status().await? {
                ARTICLE_EXISTS => present.push(true),
                NO_SUCH_ARTICLE => {
                    present.push(false);
                    if failure.is_none() {
                        break;
                    }
                }
                code => {
                    present.push(false);
                    failure.get_or_insert(refusal(code));
                }
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(present),
        }
    }

    pub async fn quit(mut self) {
        if self.send(&[b"QUIT"]).await.is_ok() {
            let _ = self.status().await;
        }
    }
}
