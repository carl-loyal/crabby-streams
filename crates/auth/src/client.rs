use std::fmt;

const SCHEMES: [&str; 2] = ["MediaBrowser", "Emby"];
const MAX_FIELD_LETTERS: usize = 256;
const HEX_RADIX: u32 = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Client {
    pub app_name: String,
    pub app_version: String,
    pub device_id: String,
    pub device_name: String,
}

#[derive(Default, PartialEq, Eq)]
pub struct Authorization {
    pub client: Client,
    pub token: Option<String>,
}

impl fmt::Debug for Authorization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Authorization")
            .field("client", &self.client)
            .field("token", &self.token.as_ref().map(|_| "hidden"))
            .finish()
    }
}

const BITS_PER_HEX_DIGIT: u32 = 4;

fn hex_value(byte: u8) -> Option<u8> {
    u8::try_from(char::from(byte).to_digit(HEX_RADIX)?).ok()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => decoded.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        decoded.push(high << BITS_PER_HEX_DIGIT | low);
                        index += 2;
                    }
                    _ => decoded.push(b'%'),
                }
            }
            byte => decoded.push(byte),
        }
        index += 1;
    }
    clean_field(&String::from_utf8_lossy(&decoded))
}

pub fn clean_field(text: &str) -> String {
    text.chars()
        .filter(|letter| !letter.is_control())
        .take(MAX_FIELD_LETTERS)
        .collect()
}

fn fields(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(|letter: char| letter == ',' || letter.is_whitespace());
        let Some(equals) = rest.find('=') else {
            break;
        };
        let key = rest[..equals].trim().to_ascii_lowercase();
        rest = rest[equals + 1..].trim_start();
        let value;
        if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"').unwrap_or(quoted.len());
            value = &quoted[..end];
            rest = quoted.get(end + 1..).unwrap_or("");
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].trim();
            rest = &rest[end..];
        }
        found.push((key, decode(value)));
    }
    found
}

impl Authorization {
    pub fn parse(header: &str) -> Option<Self> {
        let header = header.trim();
        let (scheme, rest) = header.split_once(char::is_whitespace)?;
        if !SCHEMES
            .iter()
            .any(|known| known.eq_ignore_ascii_case(scheme))
        {
            return None;
        }
        let mut authorization = Self::default();
        for (key, value) in fields(rest) {
            let slot = match key.as_str() {
                "client" => &mut authorization.client.app_name,
                "version" => &mut authorization.client.app_version,
                "deviceid" => &mut authorization.client.device_id,
                "device" => &mut authorization.client.device_name,
                "token" => {
                    authorization.token = Some(value).filter(|token| !token.is_empty());
                    continue;
                }
                _ => continue,
            };
            *slot = value;
        }
        Some(authorization)
    }
}
