use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crabby_config::credentials::NntpLogin;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

use crate::window::{Memory, Stop};
use crate::yenc::{Decoder, encode};
use crate::*;

const PART: usize = 1000;
const PIPE: usize = 64 * 1024;
const USER: &str = "user";
const PASSWORD: &str = "password";

const REFUSED_PREFIX: &str = "refused";

#[derive(Default)]
struct Server {
    articles: Mutex<HashMap<String, Vec<u8>>>,
    open: AtomicUsize,
    most: AtomicUsize,
    connections: AtomicUsize,
    commands_per_connection: Option<usize>,
    greeting: Option<&'static str>,
    limit: Option<usize>,
    farewell: Option<&'static str>,
    bodies: AtomicUsize,
}

impl Server {
    fn with(articles: HashMap<String, Vec<u8>>) -> Arc<Self> {
        Arc::new(Self {
            articles: Mutex::new(articles),
            ..Self::default()
        })
    }

    fn remove(&self, id: &str) {
        self.articles.lock().expect("articles").remove(id);
    }

    async fn serve(self: Arc<Self>, stream: DuplexStream) {
        let now = self.open.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        self.connections.fetch_add(1, Ordering::SeqCst);
        let (read, mut write) = tokio::io::split(stream);
        let mut lines = BufReader::new(read).lines();
        let greeting = self.greeting.unwrap_or("200 ready");
        let _ = write.write_all(format!("{greeting}\r\n").as_bytes()).await;
        let mut served = 0;
        while let Ok(Some(line)) = lines.next_line().await {
            let mut reply = Vec::new();
            if let Some(farewell) = self.farewell
                && self
                    .commands_per_connection
                    .is_some_and(|limit| served >= limit)
            {
                let _ = write.write_all(format!("{farewell}\r\n").as_bytes()).await;
                break;
            }
            if let Some(user) = line.strip_prefix("AUTHINFO USER ") {
                reply.extend_from_slice(if user == USER {
                    b"381 more\r\n"
                } else {
                    b"481 no\r\n"
                });
            } else if let Some(password) = line.strip_prefix("AUTHINFO PASS ") {
                let full = self.open.load(Ordering::SeqCst) > self.limit.unwrap_or(usize::MAX);
                reply.extend_from_slice(if full {
                    b"481 Too many connections for this account\r\n"
                } else if password == PASSWORD {
                    b"281 ok\r\n"
                } else {
                    b"481 no\r\n"
                });
            } else if let Some(id) = line
                .strip_prefix("BODY <")
                .and_then(|rest| rest.strip_suffix('>'))
            {
                served += 1;
                self.bodies.fetch_add(1, Ordering::SeqCst);
                match self.articles.lock().expect("articles").get(id) {
                    Some(body) => {
                        reply.extend_from_slice(b"222 0 body\r\n");
                        for text in body.split_inclusive(|&byte| byte == b'\n') {
                            if text.starts_with(b".") {
                                reply.push(b'.');
                            }
                            reply.extend_from_slice(text);
                        }
                        reply.extend_from_slice(b".\r\n");
                    }
                    None => reply.extend_from_slice(b"430 no such article\r\n"),
                }
            } else if let Some(id) = line
                .strip_prefix("STAT <")
                .and_then(|rest| rest.strip_suffix('>'))
            {
                let present = self.articles.lock().expect("articles").contains_key(id);
                reply.extend_from_slice(if id.starts_with(REFUSED_PREFIX) {
                    b"423 refused\r\n"
                } else if present {
                    b"223 0 x\r\n"
                } else {
                    b"430 no\r\n"
                });
            } else if line == "QUIT" {
                let _ = write.write_all(b"205 bye\r\n").await;
                break;
            } else {
                reply.extend_from_slice(b"500 what\r\n");
            }
            if write.write_all(&reply).await.is_err() {
                break;
            }
            if self.farewell.is_none()
                && self
                    .commands_per_connection
                    .is_some_and(|limit| served >= limit)
            {
                break;
            }
        }
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct Local(Arc<Server>);

impl Connect for Local {
    type Stream = DuplexStream;

    async fn connect(&self) -> io::Result<DuplexStream> {
        let (client, server) = duplex(PIPE);
        tokio::spawn(Arc::clone(&self.0).serve(server));
        Ok(client)
    }
}

fn login(user: &str) -> Option<NntpLogin> {
    Some(NntpLogin {
        username: user.to_owned().into(),
        password: PASSWORD.to_owned().into(),
    })
}

fn pool(server: &Arc<Server>, size: usize) -> Arc<Pool<Local>> {
    Arc::new(Pool::new(Local(Arc::clone(server)), login(USER), size))
}

fn data(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn post(articles: &mut HashMap<String, Vec<u8>>, name: &str, bytes: &[u8]) -> NzbFile {
    let total = bytes.len() as u64;
    let chunks: Vec<&[u8]> = bytes.chunks(PART).collect();
    let segments = chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            let id = format!("{name}-{index}@test");
            let begin = (index * PART) as u64;
            articles.insert(id.clone(), encode(chunk, begin, total, chunks.len() > 1));
            Segment {
                number: u32::try_from(index + 1).expect("a number"),
                bytes: chunk.len() as u64,
                id,
            }
        })
        .collect();
    NzbFile {
        subject: format!("[1/1] - \"{name}\" yEnc (1/{})", chunks.len()),
        segments,
    }
}

async fn read_all(pool: &Pool<Local>, media: &Media) -> Vec<u8> {
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < media.size() {
        let chunk = media
            .read(pool, bytes.len() as u64, 777)
            .await
            .expect("a read");
        assert!(!chunk.is_empty());
        bytes.extend_from_slice(&chunk);
    }
    bytes
}

fn decode(article: &[u8]) -> Result<(Part, Vec<u8>), Error> {
    let mut decoder = Decoder::default();
    let mut output = bytes::BytesMut::new();
    for line in article.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        decoder.line(line, &mut output)?;
    }
    Ok((decoder.finish(&output)?, output.to_vec()))
}

#[test]
fn yenc_parts_decode_with_checksums() {
    let all: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
    let (part, bytes) = decode(&encode(&all, 0, 3000, false)).expect("a single part");
    assert_eq!(bytes, all);
    assert_eq!((part.begin, part.end, part.total), (0, 3000, 3000));
    let (part, bytes) = decode(&encode(&all[1000..2000], 1000, 3000, true)).expect("a part");
    assert_eq!(bytes, &all[1000..2000]);
    assert_eq!((part.begin, part.end), (1000, 2000));
    let mut broken = encode(&all[..100], 0, 100, false);
    let position = broken
        .iter()
        .position(|&byte| byte == b'\n')
        .expect("a line")
        + 5;
    broken[position] = broken[position].wrapping_add(1);
    assert_eq!(decode(&broken).map(|_| ()), Err(Error::Checksum));
    let long = encode(&all[..200], 0, 100, false);
    assert!(matches!(decode(&long), Err(Error::Yenc(_))));
    let short = b"=ybegin line=128 size=10 name=x\r\n=yend size=10\r\n";
    assert!(matches!(decode(short), Err(Error::Yenc(_))));
}

#[tokio::test]
async fn a_connection_logs_in_and_reads_articles() {
    let mut articles = HashMap::new();
    let original = data(2500, 3);
    let file = post(&mut articles, "movie.mkv", &original);
    let server = Server::with(articles);
    let local = Local(Arc::clone(&server));
    let mut connection = Connection::open(
        local.connect().await.expect("a stream"),
        login(USER).as_ref(),
    )
    .await
    .expect("a connection");
    let article = connection
        .body(&file.segments[1].id)
        .await
        .expect("an article");
    assert_eq!(article.data.as_ref(), &original[PART..2 * PART]);
    assert_eq!(
        connection.body("gone@test").await.map(|_| ()),
        Err(Error::Missing)
    );
    assert_eq!(
        connection.body("bad id").await.map(|_| ()),
        Err(Error::BadId)
    );
    let ids = [
        file.segments[0].id.as_str(),
        "gone@test",
        file.segments[2].id.as_str(),
    ];
    assert_eq!(connection.stat(&ids).await, Ok(vec![true, false]));
    let refused = Connection::open(
        local.connect().await.expect("a stream"),
        login("other").as_ref(),
    )
    .await;
    assert_eq!(refused.map(|_| ()), Err(Error::Login));
    let busy = Arc::new(Server {
        greeting: Some("502 too many connections"),
        ..Server::default()
    });
    let refused = Connection::open(Local(busy).connect().await.expect("a stream"), None).await;
    assert_eq!(refused.map(|_| ()), Err(Error::Busy));
    let limited = Arc::new(Server {
        limit: Some(1),
        ..Server::default()
    });
    let first = Connection::open(
        Local(Arc::clone(&limited))
            .connect()
            .await
            .expect("a stream"),
        login(USER).as_ref(),
    )
    .await;
    assert!(first.is_ok());
    let second = Connection::open(
        Local(limited).connect().await.expect("a stream"),
        login(USER).as_ref(),
    )
    .await;
    assert_eq!(second.map(|_| ()), Err(Error::Busy));
}

#[tokio::test]
async fn the_pool_bounds_and_reuses_connections() {
    let mut articles = HashMap::new();
    let file = post(&mut articles, "movie.mkv", &data(20 * PART, 1));
    let server = Server::with(articles);
    let pool = pool(&server, 3);
    let mut tasks = tokio::task::JoinSet::new();
    for segment in file.segments.clone() {
        let pool = Arc::clone(&pool);
        tasks.spawn(async move {
            pool.body(&segment.id)
                .await
                .map(|article| article.data.len())
        });
    }
    while let Some(result) = tasks.join_next().await {
        assert_eq!(result.expect("a task"), Ok(PART));
    }
    assert!(server.most.load(Ordering::SeqCst) <= 3);
    assert_eq!(server.connections.load(Ordering::SeqCst), 3);
    let ids: Vec<String> = file
        .segments
        .iter()
        .map(|segment| segment.id.clone())
        .collect();
    server.remove(&ids[4]);
    assert_eq!(stat_all(&pool, ids.clone()).await, Ok(1));
    for id in &ids[5..8] {
        assert_eq!(
            pool.body(id).await.map(|article| article.data.len()),
            Ok(PART)
        );
    }
    assert!(server.most.load(Ordering::SeqCst) <= 3);
}

#[tokio::test]
async fn a_refused_check_reads_every_answer_before_the_connection_is_reused() {
    let mut articles = HashMap::new();
    let file = post(&mut articles, "movie.mkv", &data(4 * PART, 1));
    let server = Server::with(articles);
    let pool = pool(&server, 1);
    let ids = vec![
        file.segments[0].id.clone(),
        format!("{REFUSED_PREFIX}@test"),
        "gone@test".to_owned(),
        file.segments[1].id.clone(),
    ];
    assert!(stat_all(&pool, ids).await.is_err());
    assert_eq!(
        pool.body(&file.segments[2].id)
            .await
            .map(|article| article.data.len()),
        Ok(PART)
    );
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_closed_idle_connection_is_replaced() {
    let mut articles = HashMap::new();
    let file = post(&mut articles, "movie.mkv", &data(3 * PART, 1));
    let server = Arc::new(Server {
        articles: Mutex::new(articles),
        commands_per_connection: Some(1),
        ..Server::default()
    });
    let pool = pool(&server, 1);
    for segment in &file.segments {
        assert!(pool.body(&segment.id).await.is_ok());
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 3);
}

#[test]
fn file_names_and_sets_come_from_subjects() {
    let file = |subject: &str| NzbFile {
        subject: subject.to_owned(),
        segments: vec![Segment {
            number: 1,
            bytes: 60 * 1024 * 1024,
            id: "a@b".to_owned(),
        }],
    };
    let files = vec![
        file("[01/09] - \"Show.S01E02.part02.rar\" yEnc (1/50)"),
        file("[01/09] - \"Show.S01E02.part01.rar\" yEnc (1/50)"),
        file("[02/09] - \"Show.S01E02.par2\" yEnc (1/1)"),
        file("Movie.2010.r00 yEnc (1/40)"),
        file("Movie.2010.rar yEnc (1/40)"),
        file("\"Clip.2011.mkv\" yEnc (1/10)"),
        file("\"Pack.7z.002\" yEnc"),
        file("\"Pack.7z.001\" yEnc"),
        file("\"a8f3c2d9e1b7\" yEnc (1/90)"),
    ];
    assert_eq!(files[3].name(), "Movie.2010.r00");
    let sets = sets(&files);
    let summary: Vec<(Kind, &str, Vec<usize>)> = sets
        .iter()
        .map(|set| (set.kind, set.name.as_str(), set.files.clone()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (Kind::Plain, "Clip.2011.mkv", vec![5]),
            (Kind::Unknown, "a8f3c2d9e1b7", vec![8]),
            (Kind::Rar, "Movie.2010", vec![4, 3]),
            (Kind::SevenZip, "Pack", vec![7, 6]),
            (Kind::Rar, "Show.S01E02", vec![1, 0]),
        ]
    );
}

#[tokio::test]
async fn a_plain_file_reads_back_and_reports_missing_articles() {
    let mut articles = HashMap::new();
    let original = data(5 * PART + 123, 9);
    let files = vec![post(&mut articles, "Clip.2011.mkv", &original)];
    let server = Server::with(articles);
    let pool = pool(&server, 2);
    let set = &sets(&files)[0];
    let opened = open(&pool, &files, set).await.expect("opened");
    assert_eq!(opened.entries[0].name, "Clip.2011.mkv");
    let media = opened.media(0).expect("media");
    assert_eq!(read_all(&pool, &media).await, original);
    let part = PART as u64;
    assert_eq!(media.span_end(0), Ok(part));
    assert_eq!(media.span_end(part + 5), Ok(2 * part));
    assert_eq!(media.span_end(5 * part + 1), Ok(media.size()));
    assert_eq!(media.span_end(media.size()), Err(Error::OutOfRange));
    assert_eq!(missing(&pool, &media).await, Ok(0));
    server.remove(&files[0].segments[3].id);
    assert_eq!(missing(&pool, &media).await, Ok(1));
    assert_eq!(
        media.read(&pool, 3 * PART as u64 + 5, 10).await,
        Err(Error::Missing)
    );
    assert_eq!(
        media.read(&pool, media.size(), 10).await,
        Err(Error::OutOfRange)
    );
}

fn rar4_header(kind: u8, flags: u16, body: &[u8]) -> Vec<u8> {
    let size = u16::try_from(7 + body.len()).expect("a size");
    let mut header = vec![0, 0, kind];
    header.extend_from_slice(&flags.to_le_bytes());
    header.extend_from_slice(&size.to_le_bytes());
    header.extend_from_slice(body);
    let crc = (crc32fast::hash(&header[2..]) & 0xFFFF) as u16;
    header[..2].copy_from_slice(&crc.to_le_bytes());
    header
}

fn rar4_volumes(name: &str, content: &[u8], volumes: usize, method: u8) -> Vec<Vec<u8>> {
    let chunk = content.len().div_ceil(volumes);
    content
        .chunks(chunk)
        .enumerate()
        .map(|(index, piece)| {
            let mut volume = b"Rar!\x1a\x07\x00".to_vec();
            let main_flags: u16 = if index == 0 { 0x0101 } else { 0x0001 };
            volume.extend(rar4_header(0x73, main_flags, &[0; 6]));
            let mut flags: u16 = 0x8000;
            if index > 0 {
                flags |= 0x0001;
            }
            if index + 1 < volumes {
                flags |= 0x0002;
            }
            let mut body = Vec::new();
            body.extend_from_slice(&(piece.len() as u32).to_le_bytes());
            body.extend_from_slice(&(content.len() as u32).to_le_bytes());
            body.push(3);
            body.extend_from_slice(&crc32fast::hash(piece).to_le_bytes());
            body.extend_from_slice(&0u32.to_le_bytes());
            body.extend_from_slice(&[29, method]);
            body.extend_from_slice(&(name.len() as u16).to_le_bytes());
            body.extend_from_slice(&0u32.to_le_bytes());
            body.extend_from_slice(name.as_bytes());
            volume.extend(rar4_header(0x74, flags, &body));
            volume.extend_from_slice(piece);
            volume.extend(rar4_header(0x7B, 0, &[]));
            volume
        })
        .collect()
}

fn vint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn rar5_header(fields: &[u8]) -> Vec<u8> {
    let mut size = Vec::new();
    vint(fields.len() as u64, &mut size);
    let mut checked = size;
    checked.extend_from_slice(fields);
    let mut header = crc32fast::hash(&checked).to_le_bytes().to_vec();
    header.extend(checked);
    header
}

fn rar5_volumes(name: &str, content: &[u8], volumes: usize, encrypted: bool) -> Vec<Vec<u8>> {
    let chunk = content.len().div_ceil(volumes);
    content
        .chunks(chunk)
        .enumerate()
        .map(|(index, piece)| {
            let mut volume = b"Rar!\x1a\x07\x01\x00".to_vec();
            volume.extend(rar5_header(&[1, 0, 1]));
            let mut flags = 0x0002u64;
            if index > 0 {
                flags |= 0x0008;
            }
            if index + 1 < volumes {
                flags |= 0x0010;
            }
            let mut extra = Vec::new();
            if encrypted {
                extra.extend_from_slice(&[2, 1, 0]);
                flags |= 0x0001;
            }
            let mut fields = Vec::new();
            vint(2, &mut fields);
            vint(flags, &mut fields);
            if encrypted {
                vint(extra.len() as u64, &mut fields);
            }
            vint(piece.len() as u64, &mut fields);
            vint(0, &mut fields);
            vint(content.len() as u64, &mut fields);
            vint(0, &mut fields);
            vint(0, &mut fields);
            vint(1, &mut fields);
            vint(name.len() as u64, &mut fields);
            fields.extend_from_slice(name.as_bytes());
            fields.extend_from_slice(&extra);
            volume.extend(rar5_header(&fields));
            volume.extend_from_slice(piece);
            volume.extend(rar5_header(&[5, 0, 0]));
            volume
        })
        .collect()
}

fn number7(value: u64, out: &mut Vec<u8>) {
    for extra in 0..8u32 {
        let bits = 8 * extra + (7 - extra);
        if value < (1u64 << bits) {
            let mask = !(0xFFu8 >> extra);
            out.push(mask | (value >> (8 * extra)) as u8);
            out.extend_from_slice(&value.to_le_bytes()[..extra as usize]);
            return;
        }
    }
    out.push(0xFF);
    out.extend_from_slice(&value.to_le_bytes());
}

fn streams7(out: &mut Vec<u8>, position: u64, sizes: &[u64], coder: &[u8]) {
    let total: u64 = sizes.iter().sum();
    out.push(0x06);
    number7(position, out);
    out.extend_from_slice(&[1, 0x09]);
    number7(total, out);
    out.extend_from_slice(&[0x00, 0x07, 0x0B, 1, 0, 1]);
    out.extend_from_slice(coder);
    out.push(0x0C);
    number7(total, out);
    out.push(0x00);
    if sizes.len() > 1 {
        out.push(0x08);
        out.push(0x0D);
        number7(sizes.len() as u64, out);
        out.push(0x09);
        for &size in &sizes[..sizes.len() - 1] {
            number7(size, out);
        }
        out.push(0x00);
    }
    out.push(0x00);
}

fn sevenzip(files: &[(&str, &[u8])], coder: &[u8], encode_header: bool) -> Vec<u8> {
    let mut packed: Vec<u8> = files
        .iter()
        .flat_map(|(_, content)| content.iter().copied())
        .collect();
    let sizes: Vec<u64> = files
        .iter()
        .map(|(_, content)| content.len() as u64)
        .collect();
    let mut header = vec![0x01, 0x04];
    streams7(&mut header, 0, &sizes, coder);
    header.extend_from_slice(&[0x05]);
    number7(files.len() as u64, &mut header);
    let mut names = vec![0];
    for (name, _) in files {
        for unit in name.encode_utf16() {
            names.extend_from_slice(&unit.to_le_bytes());
        }
        names.extend_from_slice(&[0, 0]);
    }
    header.push(0x11);
    number7(names.len() as u64, &mut header);
    header.extend(names);
    header.extend_from_slice(&[0x00, 0x00]);
    if encode_header {
        let position = packed.len() as u64;
        packed.extend_from_slice(&header);
        let mut encoded = vec![0x17];
        streams7(
            &mut encoded,
            position,
            &[header.len() as u64],
            &[0x01, 0x00],
        );
        header = encoded;
    }
    let mut start = Vec::new();
    start.extend_from_slice(&(packed.len() as u64).to_le_bytes());
    start.extend_from_slice(&(header.len() as u64).to_le_bytes());
    start.extend_from_slice(&crc32fast::hash(&header).to_le_bytes());
    let mut archive = b"7z\xBC\xAF\x27\x1C\x00\x04".to_vec();
    archive.extend_from_slice(&crc32fast::hash(&start).to_le_bytes());
    archive.extend(start);
    archive.extend(packed);
    archive.extend(header);
    archive
}

fn wrap7(packed: &[u8], header: &[u8]) -> Vec<u8> {
    let mut start = Vec::new();
    start.extend_from_slice(&(packed.len() as u64).to_le_bytes());
    start.extend_from_slice(&(header.len() as u64).to_le_bytes());
    start.extend_from_slice(&crc32fast::hash(header).to_le_bytes());
    let mut archive = b"7z\xBC\xAF\x27\x1C\x00\x04".to_vec();
    archive.extend_from_slice(&crc32fast::hash(&start).to_le_bytes());
    archive.extend(start);
    archive.extend_from_slice(packed);
    archive.extend_from_slice(header);
    archive
}

fn fixture_content(length: usize, factor: usize, offset: usize) -> Vec<u8> {
    (0..length)
        .map(|index| ((index * factor + offset) & 0xFF) as u8)
        .collect()
}

fn members_of_rar(volumes: Vec<Vec<u8>>) -> Result<Vec<rar::Member>, Stop> {
    rar::members(&Memory(volumes))
}

#[test]
fn rar_headers_give_stored_pieces() {
    let content = data(10_000, 4);
    let members =
        members_of_rar(rar4_volumes("Movie.2010.mkv", &content, 3, 0x30)).expect("members");
    assert_eq!(members.len(), 1);
    assert!(members[0].stored && members[0].complete());
    assert_eq!(members[0].pieces.len(), 3);
    let members =
        members_of_rar(rar4_volumes("Movie.2010.mkv", &content, 2, 0x33)).expect("members");
    assert!(!members[0].stored);
    let members =
        members_of_rar(rar5_volumes("Movie.2010.mkv", &content, 4, false)).expect("members");
    assert_eq!(members[0].pieces.len(), 4);
    assert!(members[0].stored && members[0].complete());
    let members =
        members_of_rar(rar5_volumes("Movie.2010.mkv", &content, 1, true)).expect("members");
    assert!(members[0].encrypted);
    let mut volumes = rar4_volumes("Movie.2010.mkv", &content, 3, 0x30);
    volumes.remove(1);
    assert!(matches!(members_of_rar(volumes), Ok(members) if !members[0].complete()));
    let mut volumes = rar5_volumes("Movie.2010.mkv", &content, 2, false);
    volumes[0][12] ^= 1;
    assert!(matches!(
        members_of_rar(volumes),
        Err(Stop::Fail(Error::Archive(_)))
    ));
}

#[test]
fn sevenzip_headers_give_stored_pieces() {
    let first = data(3000, 1);
    let second = data(500, 2);
    let archive = sevenzip(
        &[("a.mkv", &first), ("b.nfo", &second)],
        &[0x01, 0x00],
        false,
    );
    let half = archive.len() / 2;
    let volumes = Memory(vec![archive[..half].to_vec(), archive[half..].to_vec()]);
    let members = sevenzip::members(&volumes).expect("members");
    assert_eq!(members.len(), 2);
    assert_eq!((members[0].name.as_str(), members[0].size), ("a.mkv", 3000));
    assert!(members[0].stored);
    let encoded = sevenzip(&[("a.mkv", &first)], &[0x01, 0x00], true);
    let members = sevenzip::members(&Memory(vec![encoded])).expect("members");
    assert_eq!(members[0].name, "a.mkv");
    let lzma = sevenzip(&[("a.mkv", &first)], &[0x03, 0x03, 0x01, 0x01], false);
    let members = sevenzip::members(&Memory(vec![lzma])).expect("members");
    assert!(!members[0].stored && !members[0].encrypted);
    let aes = sevenzip(&[("a.mkv", &first)], &[0x04, 0x06, 0xF1, 0x07, 0x01], false);
    let members = sevenzip::members(&Memory(vec![aes])).expect("members");
    assert!(members[0].encrypted);
}

#[tokio::test]
async fn archive_sets_stream_their_video() {
    let content = data(7 * PART + 77, 5);
    let mut articles = HashMap::new();
    let mut files: Vec<NzbFile> = rar4_volumes("Movie.2010.1080p.mkv", &content, 3, 0x30)
        .iter()
        .enumerate()
        .map(|(index, volume)| {
            post(
                &mut articles,
                &format!("Movie.2010.part{:02}.rar", index + 1),
                volume,
            )
        })
        .collect();
    files.reverse();
    let rar5: Vec<NzbFile> = rar5_volumes("Show.S01E02.mkv", &content, 2, false)
        .iter()
        .enumerate()
        .map(|(index, volume)| post(&mut articles, &format!("x9.part{}.rar", index + 1), volume))
        .collect();
    files.extend(rar5);
    let other = data(1500, 8);
    let archive = sevenzip(
        &[("Clip.mkv", &content), ("Clip.nfo", &other)],
        &[0x01, 0x00],
        false,
    );
    let half = archive.len() / 2;
    files.push(post(&mut articles, "Clip.7z.001", &archive[..half]));
    files.push(post(&mut articles, "Clip.7z.002", &archive[half..]));
    let compressed = rar4_volumes("Packed.mkv", &content, 1, 0x33);
    files.push(post(&mut articles, "Packed.rar", &compressed[0]));
    let obfuscated = rar5_volumes("Hidden.mkv", &content, 1, false);
    let mut hidden = post(&mut articles, "c0ffee", &obfuscated[0]);
    for segment in &mut hidden.segments {
        segment.bytes = 60 * 1024 * 1024;
    }
    files.push(hidden);
    let server = Server::with(articles);
    let pool = pool(&server, 4);
    let sets = sets(&files);
    let by_name = |name: &str| {
        sets.iter()
            .find(|set| set.name == name)
            .expect("a set")
            .clone()
    };
    for (set, video) in [
        ("Movie.2010", "Movie.2010.1080p.mkv"),
        ("x9", "Show.S01E02.mkv"),
        ("Clip", "Clip.mkv"),
        ("c0ffee", "Hidden.mkv"),
    ] {
        let opened = open(&pool, &files, &by_name(set)).await.expect("opened");
        let index = opened
            .entries
            .iter()
            .position(|entry| entry.name == video)
            .expect("the video");
        let media = opened.media(index).expect("media");
        assert_eq!(read_all(&pool, &media).await, content, "{set}");
        assert_eq!(missing(&pool, &media).await, Ok(0));
    }
    let packed = open(&pool, &files, &by_name("Packed"))
        .await
        .expect("opened");
    assert!(packed.entries.is_empty());
    assert_eq!(packed.refused, Some(Error::Compressed));
}

#[test]
fn sevenzip_headers_with_lzma_and_lzma2_are_decoded() {
    let clip = fixture_content(3000, 31, 7);
    let info = fixture_content(500, 7, 3);
    let archive = include_bytes!("../tests/data/lzma-header.7z").to_vec();
    let third = archive.len() / 3;
    let volumes = Memory(vec![
        archive[..third].to_vec(),
        archive[third..2 * third].to_vec(),
        archive[2 * third..].to_vec(),
    ]);
    let members = sevenzip::members(&volumes).expect("members");
    let found: Vec<_> = members
        .iter()
        .map(|member| (member.name.as_str(), member.size, member.stored))
        .collect();
    assert_eq!(
        found,
        vec![("Clip.mkv", 3000, true), ("Clip.nfo", 500, true)]
    );
    let read = |member: &rar::Member| {
        let mut bytes = Vec::new();
        for piece in &member.pieces {
            let start = usize::try_from(piece.offset).expect("an offset");
            let end = start + usize::try_from(piece.length).expect("a length");
            bytes.extend_from_slice(&volumes.0[piece.volume][start..end]);
        }
        bytes
    };
    assert_eq!(read(&members[0]), clip);
    assert_eq!(read(&members[1]), info);
    let archive = include_bytes!("../tests/data/lzma2-header.7z").to_vec();
    let members = sevenzip::members(&Memory(vec![archive])).expect("members");
    assert_eq!(members.len(), 1);
    assert_eq!(
        (members[0].name.as_str(), members[0].size),
        ("Clip.mkv", 3000)
    );
    assert!(members[0].stored);
}

#[test]
fn crafted_sevenzip_headers_fail_without_a_panic() {
    let mut header = vec![0x01, 0x04];
    streams7(&mut header, 0, &[10], &[0x01, 0x00]);
    header.pop();
    header.extend_from_slice(&[0x07, 0x0B, 1, 0, 1, 0x01, 0x00, 0x0C, 10, 0x00, 0x00]);
    header.extend_from_slice(&[0x05, 1, 0x00, 0x00]);
    let archive = wrap7(&[0; 10], &header);
    assert!(matches!(
        sevenzip::members(&Memory(vec![archive])),
        Err(Stop::Fail(Error::Archive(_)))
    ));
}

#[test]
fn sevenzip_folders_with_several_packed_streams_keep_their_offsets() {
    let mut header = vec![0x01, 0x04];
    header.extend_from_slice(&[0x06, 0, 3, 0x09, 10, 10, 20, 0x00]);
    header.extend_from_slice(&[0x07, 0x0B, 2, 0]);
    header.extend_from_slice(&[1, 0x14, 0x03, 0x03, 0x01, 0x1B, 2, 1, 0, 1]);
    header.extend_from_slice(&[1, 0x01, 0x00]);
    header.extend_from_slice(&[0x0C, 30, 20, 0x00, 0x00]);
    let mut names = vec![0];
    for name in ["a.bin", "b.mkv"] {
        for unit in name.encode_utf16() {
            names.extend_from_slice(&unit.to_le_bytes());
        }
        names.extend_from_slice(&[0, 0]);
    }
    header.extend_from_slice(&[0x05, 2, 0x11]);
    number7(names.len() as u64, &mut header);
    header.extend(names);
    header.extend_from_slice(&[0x00, 0x00]);
    let archive = wrap7(&[0; 40], &header);
    let members = sevenzip::members(&Memory(vec![archive])).expect("members");
    assert!(!members[0].stored);
    assert_eq!(members[1].name, "b.mkv");
    assert!(members[1].stored);
    assert_eq!(
        members[1].pieces,
        vec![Piece {
            volume: 0,
            offset: 52,
            length: 20
        }]
    );
}

#[test]
fn a_huge_rar_size_fails_without_a_panic() {
    let mut volume = b"Rar!\x1a\x07\x00".to_vec();
    volume.extend(rar4_header(0x73, 0, &[0; 6]));
    let mut body = Vec::new();
    body.extend_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.push(3);
    body.extend_from_slice(&[0; 8]);
    body.extend_from_slice(&[29, 0x30]);
    body.extend_from_slice(&5u16.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(b"a.mkv");
    volume.extend(rar4_header(0x74, 0x8100, &body));
    let result = members_of_rar(vec![volume]);
    assert!(
        matches!(&result, Err(Stop::Fail(Error::Archive(_))))
            || matches!(&result, Ok(members) if !members[0].complete()),
        "{result:?}"
    );
}

#[tokio::test]
async fn many_rar_volumes_open_from_their_first_articles() {
    let content = data(80 * 3 * PART, 6);
    for rar5 in [false, true] {
        let mut articles = HashMap::new();
        let volumes = if rar5 {
            rar5_volumes("Long.Movie.mkv", &content, 80, false)
        } else {
            rar4_volumes("Long.Movie.mkv", &content, 80, 0x30)
        };
        let files: Vec<NzbFile> = volumes
            .iter()
            .enumerate()
            .map(|(index, volume)| {
                post(
                    &mut articles,
                    &format!("Long.Movie.part{:03}.rar", index + 1),
                    volume,
                )
            })
            .collect();
        let server = Server::with(articles);
        let pool = pool(&server, 4);
        let set = &sets(&files)[0];
        let opened = open(&pool, &files, set).await.expect("opened");
        let end_block_of_the_last_volume = 1;
        assert_eq!(
            server.bodies.load(Ordering::SeqCst),
            80 + end_block_of_the_last_volume,
            "rar5 {rar5}"
        );
        let media = opened.media(0).expect("media");
        assert_eq!(media.size(), content.len() as u64);
    }
}

#[tokio::test]
async fn small_reads_fetch_each_article_once() {
    let mut articles = HashMap::new();
    let original = data(6 * PART, 3);
    let files = vec![post(&mut articles, "Clip.mkv", &original)];
    let server = Server::with(articles);
    let pool = pool(&server, 2);
    let opened = open(&pool, &files, &sets(&files)[0]).await.expect("opened");
    let media = opened.media(0).expect("media");
    let before = server.bodies.load(Ordering::SeqCst);
    assert_eq!(read_all(&pool, &media).await, original);
    assert_eq!(server.bodies.load(Ordering::SeqCst) - before, 6);
}

#[tokio::test]
async fn stale_idle_connections_are_replaced() {
    for farewell in [None, Some("400 Idle timeout")] {
        let mut articles = HashMap::new();
        let file = post(&mut articles, "movie.mkv", &data(6 * PART, 1));
        let server = Arc::new(Server {
            articles: Mutex::new(articles),
            commands_per_connection: Some(1),
            farewell,
            ..Server::default()
        });
        let pool = pool(&server, 3);
        let mut tasks = tokio::task::JoinSet::new();
        for segment in file.segments[..3].iter().cloned() {
            let pool = Arc::clone(&pool);
            tasks.spawn(async move { pool.body(&segment.id).await.is_ok() });
        }
        while let Some(result) = tasks.join_next().await {
            assert!(result.expect("a task"));
        }
        for segment in &file.segments[3..] {
            assert!(pool.body(&segment.id).await.is_ok(), "{farewell:?}");
        }
    }
}

#[tokio::test]
async fn unnamed_files_need_video_bytes() {
    let mut articles = HashMap::new();
    let mut noise = post(&mut articles, "0a1b2c3d", &data(3 * PART, 2));
    let mut matroska = vec![0x1A, 0x45, 0xDF, 0xA3];
    matroska.extend(data(3 * PART, 4));
    let mut video = post(&mut articles, "9f8e7d6c", &matroska);
    for file in [&mut noise, &mut video] {
        for segment in &mut file.segments {
            segment.bytes = 60 * 1024 * 1024;
        }
    }
    let files = vec![noise, video];
    let server = Server::with(articles);
    let pool = pool(&server, 2);
    let sets = sets(&files);
    let noise = open(&pool, &files, &sets[0]).await.expect("opened");
    assert!(noise.entries.is_empty());
    assert_eq!(noise.refused, Some(Error::NoMedia));
    let video = open(&pool, &files, &sets[1]).await.expect("opened");
    assert_eq!(video.entries.len(), 1);
    let split = NzbFile {
        subject: "[1/1] - \"Movie.mkv.001\" yEnc (1/1)".to_owned(),
        segments: Vec::new(),
    };
    assert!(super::sets(&[split]).is_empty());
}

struct Trickle {
    data: Vec<u8>,
    at: usize,
    step: usize,
}

impl tokio::io::AsyncRead for Trickle {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let at = self.at;
        let length = (self.data.len() - at)
            .min(self.step)
            .min(buffer.remaining());
        buffer.put_slice(&self.data[at..at + length]);
        self.at += length;
        std::task::Poll::Ready(Ok(()))
    }
}

impl tokio::io::AsyncWrite for Trickle {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buffer: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::task::Poll::Ready(Ok(buffer.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

fn stuffed(article: &[u8]) -> Vec<u8> {
    let mut wire = b"222 0 <x@test> body\r\n".to_vec();
    for line in article.split_inclusive(|&byte| byte == b'\n') {
        if line.starts_with(b".") {
            wire.push(b'.');
        }
        wire.extend_from_slice(line);
    }
    wire.extend_from_slice(b".\r\n");
    wire
}

const DOT_BYTE: u8 = b'.'.wrapping_sub(42);
const READ_STEPS: [usize; 5] = [1, 7, 127, 130, 1 << 20];

#[tokio::test]
async fn articles_decode_across_every_read_boundary() {
    let mut first = data(3000, 5);
    first[0] = DOT_BYTE;
    let second = data(2000, 9);
    let mut corrupt = encode(&data(500, 1), 0, 500, false);
    let damaged = corrupt.len() / 2;
    corrupt[damaged] = corrupt[damaged].wrapping_add(1);
    let mut wire = b"200 ready\r\n".to_vec();
    let encoded = stuffed(&encode(&first, 0, 3000, false));
    assert!(encoded.windows(3).any(|window| window == b"\n.."));
    wire.extend_from_slice(&encoded);
    wire.extend_from_slice(&stuffed(&corrupt));
    wire.extend_from_slice(&stuffed(&encode(&second, 0, 2000, false)));
    for step in READ_STEPS {
        let stream = Trickle {
            data: wire.clone(),
            at: 0,
            step,
        };
        let mut connection = Connection::open(stream, None).await.expect("a connection");
        let article = connection.body("x@test").await.expect("the first article");
        assert_eq!(article.data.as_ref(), first.as_slice(), "step {step}");
        assert_eq!(
            connection.body("x@test").await.map(|_| ()),
            Err(Error::Checksum),
            "step {step}"
        );
        let article = connection.body("x@test").await.expect("the second article");
        assert_eq!(article.data.as_ref(), second.as_slice(), "step {step}");
    }
}

#[test]
fn recovery_blocks_are_counted_from_the_par2_volume_names() {
    let file = |subject: &str| NzbFile {
        subject: subject.to_owned(),
        segments: Vec::new(),
    };
    let files = vec![
        file("[4/9] - \"4LZjy6ozjnc45ZZ3Y.par2\" yEnc  6876 (1/1)"),
        file("[5/9] - \"4LZjy6ozjnc45ZZ3Y.vol00+01.par2\" yEnc (1/8)"),
        file("[8/9] - \"4LZjy6ozjnc45ZZ3Y.vol07+08.PAR2\" yEnc (1/59)"),
        file("[9/9] - \"Show.vol01.par2\" yEnc (1/2)"),
        file("[1/9] - \"4LZjy6ozjnc45ZZ3Y.7z.001\" yEnc (1/732)"),
    ];
    assert_eq!(recovery_blocks(&files), 9);
    assert_eq!(recovery_blocks(&files[..1]), 0);
}
