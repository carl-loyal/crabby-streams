use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crabby_store::User;

const ID_BYTES: usize = 16;
const SERVER_DOMAIN: &str = "crabby-streams server";
const USER_DOMAIN: &str = "crabby-streams user";
const SESSION_DOMAIN: &str = "crabby-streams session";
const MESSAGE_DOMAIN: &str = "crabby-streams message";
const MEDIA_DOMAIN: &str = "crabby-streams media";

static MESSAGES: AtomicU64 = AtomicU64::new(0);

fn id(domain: &str, parts: &[&str]) -> String {
    let mut input = String::from(domain);
    for part in parts {
        input.push('\0');
        input.push_str(part);
    }
    let digest = btls::sha::sha256(input.as_bytes());
    let mut text = String::with_capacity(ID_BYTES * 2);
    for byte in &digest[..ID_BYTES] {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

pub fn server() -> &'static str {
    static SERVER: OnceLock<String> = OnceLock::new();
    SERVER.get_or_init(|| id(SERVER_DOMAIN, &[crabby_config::PUBLIC_URL]))
}

pub fn user(user: &User) -> String {
    id(USER_DOMAIN, &[server(), &user.subject])
}

pub fn media(parts: &[&str]) -> String {
    id(MEDIA_DOMAIN, parts)
}

pub fn same(left: &str, right: &str) -> bool {
    let plain = |text: &str| text.replace('-', "").to_ascii_lowercase();
    plain(left) == plain(right)
}

pub fn session(user: &User, device_id: &str) -> String {
    id(SESSION_DOMAIN, &[server(), &user.subject, device_id])
}

pub fn message() -> String {
    let number = MESSAGES.fetch_add(1, Ordering::Relaxed).to_string();
    id(MESSAGE_DOMAIN, &[server(), &number])
}
