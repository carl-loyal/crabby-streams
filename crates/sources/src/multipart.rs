use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crabby_egress::Bytes;

use crate::http::Body;

static COUNTER: AtomicU64 = AtomicU64::new(0);

enum Part {
    Text(&'static str, String),
    File {
        name: &'static str,
        filename: String,
        content_type: &'static str,
        bytes: Bytes,
    },
}

#[derive(Default)]
pub struct Form {
    parts: Vec<Part>,
}

fn safe(text: &str) -> String {
    text.chars()
        .map(|letter| {
            if letter.is_ascii_graphic() && letter != '"' && letter != '\\' {
                letter
            } else {
                '_'
            }
        })
        .collect()
}

impl Form {
    pub fn text(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.parts.push(Part::Text(name, value.into()));
        self
    }

    pub fn file(
        mut self,
        name: &'static str,
        filename: &str,
        content_type: &'static str,
        bytes: Bytes,
    ) -> Self {
        self.parts.push(Part::File {
            name,
            filename: safe(filename),
            content_type,
            bytes,
        });
        self
    }

    fn contains(&self, boundary: &str) -> bool {
        let needle = boundary.as_bytes();
        self.parts.iter().any(|part| {
            let haystack: &[u8] = match part {
                Part::Text(_, value) => value.as_bytes(),
                Part::File { bytes, .. } => bytes,
            };
            haystack
                .windows(needle.len())
                .any(|window| window == needle)
        })
    }

    pub fn finish(self) -> Body {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64);
        let mut boundary;
        loop {
            let count = COUNTER.fetch_add(1, Ordering::Relaxed);
            boundary = format!("crabby-streams-{seed:016x}-{count:08x}");
            if !self.contains(&boundary) {
                break;
            }
        }
        let mut body = Vec::new();
        for part in self.parts {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            match part {
                Part::Text(name, value) => {
                    body.extend_from_slice(
                        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                            .as_bytes(),
                    );
                    body.extend_from_slice(value.as_bytes());
                }
                Part::File {
                    name,
                    filename,
                    content_type,
                    bytes,
                } => {
                    body.extend_from_slice(
                        format!(
                            "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
                        )
                        .as_bytes(),
                    );
                    body.extend_from_slice(&bytes);
                }
            }
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Body {
            bytes: Bytes::from(body),
            content_type: format!("multipart/form-data; boundary={boundary}"),
        }
    }
}
