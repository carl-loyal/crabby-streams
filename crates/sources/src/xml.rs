use std::borrow::Cow;

const CDATA_START: &str = "<![CDATA[";
const CDATA_END: &str = "]]>";
const ATTRIBUTE_TAGS: [&str; 2] = ["torznab:attr", "newznab:attr"];
const LONGEST_ENTITY: usize = 10;

fn starts_with_ignore_case(text: &[u8], prefix: &[u8]) -> bool {
    text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn ends_name(next: Option<&u8>) -> bool {
    next.is_some_and(|next| matches!(next, b'>' | b'/') || next.is_ascii_whitespace())
}

fn closing(text: &str, name: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let name = name.as_bytes();
    let mut search = from;
    while let Some(found) = text[search..].find('<') {
        let start = search + found;
        if let Some(rest) = bytes[start + 1..].strip_prefix(b"/")
            && starts_with_ignore_case(rest, name)
            && rest.get(name.len()) == Some(&b'>')
        {
            return Some(start);
        }
        search = start + 1;
    }
    None
}

#[derive(Clone, Copy, Debug)]
pub struct Tag<'a> {
    pub name: &'a str,
    pub body: &'a str,
    end: usize,
    empty: bool,
}

pub struct Tags<'a> {
    text: &'a str,
    position: usize,
}

impl<'a> Tags<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { text, position: 0 }
    }

    pub fn inner(&mut self, tag: Tag<'a>) -> Option<&'a str> {
        if tag.empty {
            return None;
        }
        let end = closing(self.text, tag.name, tag.end)?;
        self.position = end;
        Some(&self.text[tag.end..end])
    }
}

impl<'a> Iterator for Tags<'a> {
    type Item = Tag<'a>;

    fn next(&mut self) -> Option<Tag<'a>> {
        loop {
            let start = self.position + self.text.get(self.position..)?.find('<')?;
            if let Some(content) = self.text[start..].strip_prefix(CDATA_START) {
                self.position = content.find(CDATA_END).map_or(self.text.len(), |end| {
                    start + CDATA_START.len() + end + CDATA_END.len()
                });
                continue;
            }
            let rest = &self.text[start + 1..];
            let Some(close) = rest.find('>') else {
                self.position = self.text.len();
                return None;
            };
            self.position = start + 1 + close + 1;
            let name_length = rest
                .bytes()
                .position(|byte| ends_name(Some(&byte)))
                .unwrap_or(close);
            if name_length == 0 || rest.starts_with(['!', '?']) {
                continue;
            }
            let inside = &rest[..close];
            return Some(Tag {
                name: &rest[..name_length],
                body: inside[name_length..].trim_end_matches('/'),
                end: self.position,
                empty: inside.ends_with('/'),
            });
        }
    }
}

pub fn value(text: &str, tag: Tag<'_>) -> Option<String> {
    if tag.empty {
        return None;
    }
    let end = closing(text, tag.name, tag.end)?;
    let inner = text[tag.end..end].trim();
    let value = match inner.strip_prefix(CDATA_START) {
        Some(rest) => Cow::Borrowed(rest.split(CDATA_END).next().unwrap_or_default()),
        None => decode(inner),
    };
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub fn attribute<'a>(tag: &'a str, name: &str) -> Option<Cow<'a, str>> {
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

type Pairs<'a> = Vec<(Cow<'a, str>, Cow<'a, str>)>;

#[derive(Default)]
pub struct Attributes<'a> {
    groups: [Pairs<'a>; ATTRIBUTE_TAGS.len()],
}

impl<'a> Attributes<'a> {
    pub fn add(&mut self, tag: Tag<'a>) -> bool {
        let Some(group) = ATTRIBUTE_TAGS
            .iter()
            .position(|name| tag.name.eq_ignore_ascii_case(name))
        else {
            return false;
        };
        if let (Some(name), Some(value)) =
            (attribute(tag.body, "name"), attribute(tag.body, "value"))
        {
            self.groups[group].push((name, value));
        }
        true
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.groups
            .iter()
            .rev()
            .flat_map(|pairs| pairs.iter().rev())
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_ref())
    }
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

pub fn decode(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let replaced = after
            .bytes()
            .take(LONGEST_ENTITY + 1)
            .position(|byte| byte == b';')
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
    Cow::Owned(decoded)
}
