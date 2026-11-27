const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const BITS_PER_LETTER: u32 = 6;
const LETTER_MASK: u32 = 0x3f;
const BYTE_MASK: u32 = 0xff;
const BITS_PER_BYTE: u32 = 8;

pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in bytes {
        buffer = buffer << BITS_PER_BYTE | u32::from(*byte);
        bits += BITS_PER_BYTE;
        while bits >= BITS_PER_LETTER {
            bits -= BITS_PER_LETTER;
            text.push(char::from(
                ALPHABET[(buffer >> bits & LETTER_MASK) as usize],
            ));
        }
    }
    if bits > 0 {
        let index = buffer << (BITS_PER_LETTER - bits) & LETTER_MASK;
        text.push(char::from(ALPHABET[index as usize]));
    }
    text
}

fn value(letter: u8) -> Option<u32> {
    let value = match letter {
        b'A'..=b'Z' => letter - b'A',
        b'a'..=b'z' => letter - b'a' + 26,
        b'0'..=b'9' => letter - b'0' + 52,
        b'-' => 62,
        b'_' => 63,
        _ => return None,
    };
    Some(u32::from(value))
}

pub fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for letter in text.bytes() {
        buffer = buffer << BITS_PER_LETTER | value(letter)?;
        bits += BITS_PER_LETTER;
        if bits >= BITS_PER_BYTE {
            bits -= BITS_PER_BYTE;
            bytes.push(u8::try_from(buffer >> bits & BYTE_MASK).ok()?);
        }
    }
    let leftover = buffer & ((1 << bits) - 1);
    (bits < BITS_PER_LETTER && leftover == 0).then_some(bytes)
}
