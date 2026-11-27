mod class;
mod exec;
mod literal;
mod syntax;
mod tables;

use exec::Exec;
pub use exec::Exhausted;
pub use syntax::Error;

pub fn decimal_value(letter: char) -> Option<u32> {
    class::decimal_value(letter)
}

pub fn is_letter_or_digit(letter: char) -> bool {
    class::is_letter_or_digit(letter)
}
use syntax::{Node, Requirement};

#[derive(Debug)]
pub struct Regex {
    root: Node,
    group_count: usize,
    names: Vec<(String, usize)>,
    anchored: bool,
    first: Option<u128>,
    leading_any: Option<bool>,
    required: Vec<Requirement>,
    literals: Vec<Box<[u8]>>,
}

fn distinct(required: Vec<Requirement>) -> Vec<Requirement> {
    let mut kept: Vec<Requirement> = Vec::with_capacity(required.len());
    for requirement in required {
        if !kept.contains(&requirement) {
            kept.push(requirement);
        }
    }
    kept
}

fn summary(text: &str) -> (u128, bool) {
    let mut seen = 0u128;
    let mut non_ascii = false;
    for byte in text.bytes() {
        if byte.is_ascii() {
            seen |= 1 << byte;
        } else {
            non_ascii = true;
        }
    }
    (seen, non_ascii)
}

const PAIR_WORDS: usize = 128 * 128 / 64;

pub struct Haystack<'t> {
    text: &'t str,
    seen: u128,
    non_ascii: bool,
    pairs: [u64; PAIR_WORDS],
}

fn pair_index(first: u8, second: u8) -> usize {
    usize::from(first.to_ascii_lowercase() & 0x7f) << 7
        | usize::from(second.to_ascii_lowercase() & 0x7f)
}

impl<'t> Haystack<'t> {
    pub fn new(text: &'t str) -> Self {
        let (seen, non_ascii) = summary(text);
        let mut pairs = [0u64; PAIR_WORDS];
        if !non_ascii {
            for window in text.as_bytes().windows(2) {
                let index = pair_index(window[0], window[1]);
                pairs[index / 64] |= 1 << (index % 64);
            }
        }
        Self {
            text,
            seen,
            non_ascii,
            pairs,
        }
    }

    pub fn text(&self) -> &'t str {
        self.text
    }

    fn contains(&self, literal: &[u8]) -> bool {
        literal.windows(2).all(|window| {
            let index = pair_index(window[0], window[1]);
            self.pairs[index / 64] >> (index % 64) & 1 == 1
        }) && literal::contains(self.text.as_bytes(), literal)
    }
}

fn starts_anchored(node: &Node) -> bool {
    match node {
        Node::LineStart { multiline: false } | Node::TextStart => true,
        Node::Concat(nodes) => nodes.first().is_some_and(starts_anchored),
        Node::Alternation { branches, .. } => branches.iter().all(starts_anchored),
        Node::Group { node, .. } | Node::Atomic(node) => starts_anchored(node),
        _ => false,
    }
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Self, Error> {
        let syntax = syntax::parse(pattern)?;
        let first = syntax.root.first();
        Ok(Self {
            anchored: starts_anchored(&syntax.root),
            first: (!first.nullable).then_some(first.letters),
            leading_any: syntax.root.leading_any(),
            required: distinct(syntax.root.required()),
            literals: literal::required(&syntax.root),
            root: syntax.root,
            group_count: syntax.group_count,
            names: syntax.names,
        })
    }

    pub fn group_index(&self, name: &str) -> Option<usize> {
        if let Ok(number) = name.parse::<usize>() {
            return (number < self.group_count).then_some(number);
        }
        self.names
            .binary_search_by(|(known, _)| known.as_str().cmp(name))
            .ok()
            .map(|found| self.names[found].1)
    }

    pub fn is_match(&self, text: &str) -> Result<bool, Exhausted> {
        Ok(self.find(text)?.is_some())
    }

    pub fn find<'r, 't>(&'r self, text: &'t str) -> Result<Option<Match<'r, 't>>, Exhausted> {
        self.find_at(text, 0)
    }

    pub fn find_at<'r, 't>(
        &'r self,
        text: &'t str,
        from: usize,
    ) -> Result<Option<Match<'r, 't>>, Exhausted> {
        let mut exec = Exec::new(text);
        let found = self.search(&mut exec, text, from);
        if exec.exhausted {
            Err(Exhausted)
        } else {
            Ok(found)
        }
    }

    pub fn is_match_in(&self, haystack: &Haystack<'_>) -> Result<bool, Exhausted> {
        if !self.possible(haystack.seen, haystack.non_ascii, |literal| {
            haystack.contains(literal)
        }) {
            return Ok(false);
        }
        let mut exec = Exec::new(haystack.text);
        let found = self.scan(&mut exec, haystack.text, 0).is_some();
        if exec.exhausted {
            Err(Exhausted)
        } else {
            Ok(found)
        }
    }

    fn possible(&self, seen: u128, non_ascii: bool, contains: impl Fn(&[u8]) -> bool) -> bool {
        let present = |requirement: &Requirement| {
            seen & requirement.letters != 0 || (non_ascii && requirement.non_ascii)
        };
        self.required.iter().all(present)
            && (non_ascii
                || self.literals.is_empty()
                || self.literals.iter().any(|literal| contains(literal)))
    }

    fn search<'r, 't>(
        &'r self,
        exec: &mut Exec<'t>,
        text: &'t str,
        from: usize,
    ) -> Option<Match<'r, 't>> {
        if !self.required.is_empty() {
            let (seen, non_ascii) = summary(text);
            if !self.possible(seen, non_ascii, |_| true) {
                return None;
            }
        }
        self.scan(exec, text, from)
    }

    fn scan<'r, 't>(
        &'r self,
        exec: &mut Exec<'t>,
        text: &'t str,
        from: usize,
    ) -> Option<Match<'r, 't>> {
        let mut start = from;
        loop {
            if self.anchored && start > 0 {
                return None;
            }
            if let Some(letters) = self.first {
                let bytes = text.as_bytes();
                while let Some(byte) = bytes.get(start) {
                    if !byte.is_ascii() || letters >> byte & 1 == 1 {
                        break;
                    }
                    start += 1;
                }
                if start == text.len() || (self.anchored && start > 0) {
                    return None;
                }
            }
            exec.captures.clear();
            let mut end = start;
            if exec.run(&self.root, start, false, &mut |_, reached| {
                end = reached;
                true
            }) {
                return Some(Match {
                    regex: self,
                    text,
                    start,
                    end,
                    captures: std::mem::take(&mut exec.captures),
                });
            }
            if exec.exhausted {
                return None;
            }
            start = match self.leading_any {
                Some(true) => return None,
                Some(false) => start + text[start..].find('\n')? + 1,
                None => start + text[start..].chars().next()?.len_utf8(),
            };
        }
    }

    pub fn find_iter<'r, 't>(&'r self, text: &'t str) -> Matches<'r, 't> {
        Matches {
            regex: self,
            text,
            next: Some(0),
        }
    }

    pub fn replace_all(&self, text: &str, replacement: &str) -> Result<String, Exhausted> {
        self.replace_all_with(text, |found| found.expand(replacement))
    }

    pub fn replace_all_with(
        &self,
        text: &str,
        mut replace: impl FnMut(&Match<'_, '_>) -> String,
    ) -> Result<String, Exhausted> {
        let mut output = String::with_capacity(text.len());
        let mut copied = 0;
        for found in self.find_iter(text) {
            let found = found?;
            output.push_str(&text[copied..found.start]);
            output.push_str(&replace(&found));
            copied = found.end;
        }
        output.push_str(&text[copied..]);
        Ok(output)
    }
}

pub struct Matches<'r, 't> {
    regex: &'r Regex,
    text: &'t str,
    next: Option<usize>,
}

impl<'r, 't> Iterator for Matches<'r, 't> {
    type Item = Result<Match<'r, 't>, Exhausted>;

    fn next(&mut self) -> Option<Self::Item> {
        let from = self.next?;
        let found = match self.regex.find_at(self.text, from) {
            Ok(Some(found)) => found,
            Ok(None) => {
                self.next = None;
                return None;
            }
            Err(exhausted) => {
                self.next = None;
                return Some(Err(exhausted));
            }
        };
        self.next = if found.end > found.start {
            Some(found.end)
        } else {
            self.text[found.end..]
                .chars()
                .next()
                .map(|letter| found.end + letter.len_utf8())
        };
        Some(Ok(found))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capture<'t> {
    text: &'t str,
    start: usize,
    end: usize,
}

impl<'t> Capture<'t> {
    pub fn as_str(&self) -> &'t str {
        &self.text[self.start..self.end]
    }

    pub fn start(&self) -> usize {
        self.start
    }

    pub fn end(&self) -> usize {
        self.end
    }
}

#[derive(Debug)]
pub struct Match<'r, 't> {
    regex: &'r Regex,
    text: &'t str,
    start: usize,
    end: usize,
    captures: Vec<exec::Capture>,
}

impl<'t> Match<'_, 't> {
    pub fn start(&self) -> usize {
        self.start
    }

    pub fn end(&self) -> usize {
        self.end
    }

    pub fn as_str(&self) -> &'t str {
        &self.text[self.start..self.end]
    }

    fn whole(&self) -> Capture<'t> {
        Capture {
            text: self.text,
            start: self.start,
            end: self.end,
        }
    }

    fn by_index(&self, index: usize) -> impl DoubleEndedIterator<Item = Capture<'t>> + '_ {
        let whole = (index == 0).then(|| self.whole());
        whole.into_iter().chain(
            self.captures
                .iter()
                .filter(move |capture| index != 0 && capture.group == index)
                .map(|capture| Capture {
                    text: self.text,
                    start: capture.start,
                    end: capture.end,
                }),
        )
    }

    pub fn captures(&self, name: &str) -> impl DoubleEndedIterator<Item = Capture<'t>> + '_ {
        let index = self.regex.group_index(name);
        index
            .into_iter()
            .flat_map(move |index| self.by_index(index))
    }

    pub fn group(&self, name: &str) -> Option<Capture<'t>> {
        self.captures(name).next_back()
    }

    pub fn number(&self, index: usize) -> Option<Capture<'t>> {
        self.by_index(index).next_back()
    }

    pub fn value(&self, name: &str) -> &'t str {
        self.group(name).map_or("", |capture| capture.as_str())
    }

    pub fn success(&self, name: &str) -> bool {
        self.group(name).is_some()
    }

    pub fn expand(&self, replacement: &str) -> String {
        let mut output = String::with_capacity(replacement.len());
        let mut rest = replacement;
        while let Some(found) = rest.find('$') {
            output.push_str(&rest[..found]);
            rest = &rest[found + 1..];
            if let Some(after) = rest.strip_prefix('$') {
                output.push('$');
                rest = after;
            } else if let Some(after) = rest.strip_prefix('&') {
                output.push_str(self.as_str());
                rest = after;
            } else if let Some((name, after)) = rest
                .strip_prefix('{')
                .and_then(|inner| inner.split_once('}'))
                .filter(|(name, _)| self.regex.group_index(name).is_some())
            {
                output.push_str(self.value(name));
                rest = after;
            } else {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                let valid = (1..=digits).rev().find(|length| {
                    rest[..*length]
                        .parse::<usize>()
                        .is_ok_and(|number| number < self.regex.group_count)
                });
                match valid {
                    Some(length) => {
                        let number = rest[..length].parse().unwrap_or(0);
                        output.push_str(self.number(number).map_or("", |capture| capture.as_str()));
                        rest = &rest[length..];
                    }
                    None => output.push('$'),
                }
            }
        }
        output.push_str(rest);
        output
    }
}

#[cfg(test)]
mod tests;
