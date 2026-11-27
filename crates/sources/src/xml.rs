const CDATA_START: &str = "<![CDATA[";
const CDATA_END: &str = "]]>";
const ATTRIBUTE_TAGS: [&str; 2] = ["torznab:attr", "newznab:attr"];

fn tag_start(text: &str, name: &str, from: usize) -> Option<usize> {
    let mut search = from;
    while let Some(found) = text[search..].find('<') {
        let start = search + found;
        let rest = &text[start + 1..];
        if rest.len() >= name.len()
            && rest.as_bytes()[..name.len()].eq_ignore_ascii_case(name.as_bytes())
            && rest[name.len()..]
                .chars()
                .next()
                .is_some_and(|next| next == '>' || next == '/' || next.is_ascii_whitespace())
        {
            return Some(start);
        }
        search = start + 1;
    }
    None
}

fn closing(text: &str, name: &str, from: usize) -> Option<usize> {
    let lower = text[from..].to_ascii_lowercase();
    let marker = format!("</{}>", name.to_ascii_lowercase());
    lower.find(&marker).map(|found| from + found)
}

pub fn blocks<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut search = 0;
    while let Some(start) = tag_start(text, name, search) {
        let Some(open_end) = text[start..].find('>').map(|end| start + end + 1) else {
            break;
        };
        let Some(end) = closing(text, name, open_end) else {
            break;
        };
        found.push(&text[open_end..end]);
        search = end;
    }
    found
}

pub fn tags<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut search = 0;
    while let Some(start) = tag_start(text, name, search) {
        let body = start + 1 + name.len();
        let Some(end) = text[body..].find('>').map(|end| body + end) else {
            break;
        };
        found.push(text[body..end].trim_end_matches('/'));
        search = end;
    }
    found
}

pub fn element(text: &str, name: &str) -> Option<String> {
    let start = tag_start(text, name, 0)?;
    let open_end = start + text[start..].find('>')?;
    if text[..open_end].ends_with('/') {
        return None;
    }
    let end = closing(text, name, open_end + 1)?;
    let inner = text[open_end + 1..end].trim();
    let value = match inner.strip_prefix(CDATA_START) {
        Some(rest) => rest.split(CDATA_END).next().unwrap_or_default().to_owned(),
        None => decode(inner),
    };
    let value = value.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

pub fn attribute(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut search = 0;
    while let Some(found) = tag[search..].find(name) {
        let start = search + found;
        search = start + name.len();
        let separated = start == 0 || bytes[start - 1].is_ascii_whitespace();
        let rest = tag[start + name.len()..].trim_start();
        let Some(rest) = rest.strip_prefix('=').filter(|_| separated) else {
            continue;
        };
        let rest = rest.trim_start();
        let quote = rest.chars().next()?;
        if quote != '"' && quote != '\'' {
            continue;
        }
        let value = &rest[1..];
        let end = value.find(quote)?;
        return Some(decode(&value[..end]));
    }
    None
}

pub fn attributes(item: &str) -> Vec<(String, String)> {
    ATTRIBUTE_TAGS
        .iter()
        .flat_map(|name| tags(item, name))
        .filter_map(|tag| {
            Some((
                attribute(tag, "name")?.to_ascii_lowercase(),
                attribute(tag, "value")?,
            ))
        })
        .collect()
}

fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

pub fn decode(text: &str) -> String {
    const LONGEST_ENTITY: usize = 10;
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let replaced = after
            .find(';')
            .filter(|end| *end <= LONGEST_ENTITY)
            .and_then(|end| Some((entity(&after[..end])?, end)));
        match replaced {
            Some((letter, end)) => {
                decoded.push(letter);
                rest = &after[end + 1..];
            }
            None => {
                decoded.push('&');
                rest = after;
            }
        }
    }
    decoded.push_str(rest);
    decoded
}
