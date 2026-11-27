use std::fmt;

use crate::class::{Class, Item, Shorthand};

pub(crate) const UNBOUNDED: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Flags {
    ignore_case: bool,
    multiline: bool,
    single_line: bool,
    explicit_capture: bool,
    extended: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Node {
    Empty,
    Literal {
        letter: char,
        fold: bool,
    },
    Any {
        newline: bool,
    },
    Class {
        class: Class,
        fold: bool,
        ascii: u128,
    },
    LineStart {
        multiline: bool,
    },
    LineEnd {
        multiline: bool,
    },
    TextStart,
    TextEnd,
    TextEndOrNewline,
    Boundary {
        negated: bool,
    },
    Group {
        index: Option<usize>,
        node: Box<Node>,
    },
    Concat(Vec<Node>),
    Alternation {
        branches: Vec<Node>,
        starts: Vec<Option<u128>>,
    },
    Repeat {
        node: Box<Node>,
        min: u32,
        max: u32,
        greedy: bool,
        follow: Option<u128>,
    },
    Look {
        behind: bool,
        negated: bool,
        node: Box<Node>,
    },
    Atomic(Box<Node>),
    Backreference {
        index: usize,
        fold: bool,
    },
}

impl Node {
    pub(crate) fn first(&self) -> First {
        match self {
            Self::Empty
            | Self::LineStart { .. }
            | Self::LineEnd { .. }
            | Self::TextStart
            | Self::TextEnd
            | Self::TextEndOrNewline
            | Self::Boundary { .. }
            | Self::Look { .. } => First::EMPTY,
            Self::Backreference { .. } => First {
                letters: u128::MAX,
                nullable: true,
            },
            Self::Literal { .. } | Self::Any { .. } | Self::Class { .. } => First {
                letters: (0..=127u8)
                    .filter(|code| crate::exec::letter_matches(self, char::from(*code)))
                    .fold(0, |letters, code| letters | 1 << code),
                nullable: false,
            },
            Self::Group { node, .. } | Self::Atomic(node) => node.first(),
            Self::Concat(nodes) => {
                let mut first = First::EMPTY;
                for node in nodes {
                    let next = node.first();
                    first.letters |= next.letters;
                    if !next.nullable {
                        first.nullable = false;
                        break;
                    }
                }
                first
            }
            Self::Alternation { branches, .. } => branches.iter().fold(
                First {
                    letters: 0,
                    nullable: branches.is_empty(),
                },
                |first, branch| {
                    let next = branch.first();
                    First {
                        letters: first.letters | next.letters,
                        nullable: first.nullable || next.nullable,
                    }
                },
            ),
            Self::Repeat { node, min, .. } => {
                let first = node.first();
                First {
                    letters: first.letters,
                    nullable: first.nullable || *min == 0,
                }
            }
        }
    }

    pub(crate) fn required(&self) -> Vec<Requirement> {
        match self {
            Self::Literal { letter, .. } => vec![Requirement {
                letters: self.first().letters,
                non_ascii: !letter.is_ascii() || self.folds_to_ascii(),
            }],
            Self::Class { class, .. } => vec![Requirement {
                letters: self.first().letters,
                non_ascii: !class.ascii_only() || self.folds_to_ascii(),
            }],
            Self::Group { node, .. } | Self::Atomic(node) => node.required(),
            Self::Look {
                negated: false,
                node,
                ..
            } => node.required(),
            Self::Repeat { node, min, .. } if *min > 0 => node.required(),
            Self::Concat(nodes) => nodes.iter().flat_map(Self::required).collect(),
            Self::Alternation { branches, .. } => {
                let mut union = Requirement {
                    letters: 0,
                    non_ascii: false,
                };
                for branch in branches {
                    let chosen = branch.required().into_iter().min_by_key(|requirement| {
                        (requirement.non_ascii, requirement.letters.count_ones())
                    });
                    let Some(chosen) = chosen else {
                        return Vec::new();
                    };
                    union.letters |= chosen.letters;
                    union.non_ascii |= chosen.non_ascii;
                }
                vec![union]
            }
            _ => Vec::new(),
        }
    }

    fn folds_to_ascii(&self) -> bool {
        FOLDS_TO_ASCII
            .iter()
            .any(|letter| crate::exec::letter_matches(self, *letter))
    }

    pub(crate) fn leading_any(&self) -> Option<bool> {
        match self {
            Self::Repeat {
                node, min: 0, max, ..
            } if *max == UNBOUNDED => match node.as_ref() {
                Self::Any { newline } => Some(*newline),
                _ => None,
            },
            Self::Group { index: None, node } => node.leading_any(),
            Self::Concat(nodes) => nodes.first().and_then(Self::leading_any),
            _ => None,
        }
    }

    pub(crate) fn single_letter(&self) -> bool {
        matches!(
            self,
            Self::Literal { .. } | Self::Any { .. } | Self::Class { .. }
        )
    }
}

pub(crate) const FOLDS_TO_ASCII: [char; 2] = ['\u{130}', '\u{212a}'];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Requirement {
    pub(crate) letters: u128,
    pub(crate) non_ascii: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct First {
    pub(crate) letters: u128,
    pub(crate) nullable: bool,
}

impl First {
    const EMPTY: Self = Self {
        letters: 0,
        nullable: true,
    };
}

fn class_node(class: Class, fold: bool) -> Node {
    let ascii = (0..=127u8)
        .filter(|code| class.matches(char::from(*code), fold))
        .fold(0, |letters, code| letters | 1 << code);
    Node::Class { class, fold, ascii }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub position: usize,
    pub message: &'static str,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} at offset {}", self.message, self.position)
    }
}

impl std::error::Error for Error {}

enum GroupReference {
    Unnamed(usize),
    Named(String),
    Number(usize),
}

pub(crate) struct Syntax {
    pub(crate) root: Node,
    pub(crate) group_count: usize,
    pub(crate) names: Vec<(String, usize)>,
}

struct Parser<'p> {
    pattern: &'p str,
    position: usize,
    unnamed: usize,
    names: Vec<String>,
    numbered: Vec<usize>,
    references: Vec<GroupReference>,
}

const NAMED_MARK: usize = 1 << 30;
const REFERENCE_MARK: usize = 1 << 29;

pub(crate) fn parse(pattern: &str) -> Result<Syntax, Error> {
    let mut parser = Parser {
        pattern,
        position: 0,
        unnamed: 0,
        names: Vec::new(),
        numbered: Vec::new(),
        references: Vec::new(),
    };
    let mut root = parser.alternation(Flags::default())?;
    if parser.position < pattern.len() {
        return Err(parser.error("unbalanced parenthesis"));
    }
    let unnamed = parser.unnamed;
    let mut names: Vec<(String, usize)> = parser
        .names
        .iter()
        .enumerate()
        .map(|(order, name)| (name.clone(), unnamed + 1 + order))
        .collect();
    let known = |number: usize| {
        (1..=unnamed).contains(&number)
            || names.iter().any(|(_, index)| *index == number)
            || parser.numbered.contains(&number)
    };
    let mut references = Vec::with_capacity(parser.references.len());
    for reference in parser.references {
        references.push(match reference {
            GroupReference::Unnamed(number) | GroupReference::Number(number) if known(number) => {
                number
            }
            GroupReference::Unnamed(_) | GroupReference::Number(_) => {
                return Err(Error {
                    position: 0,
                    message: "reference to an unknown group",
                });
            }
            GroupReference::Named(name) => names
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, index)| *index)
                .ok_or(Error {
                    position: 0,
                    message: "reference to an unknown group name",
                })?,
        });
    }
    resolve(&mut root, unnamed, &references);
    annotate(&mut root, None);
    names.sort();
    Ok(Syntax {
        root,
        group_count: unnamed + parser.names.len() + 1,
        names,
    })
}

fn then(first: First, follow: Option<u128>) -> Option<u128> {
    if first.nullable {
        follow.map(|follow| follow | first.letters)
    } else {
        Some(first.letters)
    }
}

fn annotate(node: &mut Node, follow: Option<u128>) {
    match node {
        Node::Group { node, .. } => annotate(node, follow),
        Node::Look { node, .. } | Node::Atomic(node) => annotate(node, None),
        Node::Alternation { branches, .. } => {
            for branch in branches {
                annotate(branch, follow);
            }
        }
        Node::Concat(nodes) => {
            let mut after = follow;
            for node in nodes.iter_mut().rev() {
                let first = node.first();
                annotate(node, after);
                after = then(first, after);
            }
        }
        Node::Repeat {
            node: inner,
            follow: own,
            ..
        } => {
            *own = follow;
            let first = inner.first();
            let again = follow.map(|follow| follow | first.letters);
            annotate(inner, again);
        }
        _ => {}
    }
}

fn resolve(node: &mut Node, unnamed: usize, references: &[usize]) {
    match node {
        Node::Group { index, node } => {
            if let Some(value) = index
                && *value & NAMED_MARK != 0
            {
                *value = unnamed + 1 + (*value & !NAMED_MARK);
            }
            resolve(node, unnamed, references);
        }
        Node::Backreference { index, .. } => {
            *index = references[*index & !REFERENCE_MARK];
        }
        Node::Concat(nodes) => {
            for child in nodes {
                resolve(child, unnamed, references);
            }
        }
        Node::Alternation { branches, starts } => {
            for child in branches.iter_mut() {
                resolve(child, unnamed, references);
            }
            *starts = branches
                .iter()
                .map(|branch| {
                    let first = branch.first();
                    (!first.nullable).then_some(first.letters)
                })
                .collect();
        }
        Node::Repeat { node, .. } | Node::Look { node, .. } | Node::Atomic(node) => {
            resolve(node, unnamed, references);
        }
        _ => {}
    }
}

impl Parser<'_> {
    fn error(&self, message: &'static str) -> Error {
        Error {
            position: self.position,
            message,
        }
    }

    fn peek(&self) -> Option<char> {
        self.pattern[self.position..].chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let letter = self.peek()?;
        self.position += letter.len_utf8();
        Some(letter)
    }

    fn eat(&mut self, prefix: &str) -> bool {
        if self.pattern[self.position..].starts_with(prefix) {
            self.position += prefix.len();
            true
        } else {
            false
        }
    }

    fn skip_extended(&mut self, flags: Flags) {
        if !flags.extended {
            return;
        }
        loop {
            match self.peek() {
                Some(letter) if letter.is_whitespace() => {
                    self.next();
                }
                Some('#') => {
                    while let Some(letter) = self.next() {
                        if letter == '\n' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }

    fn alternation(&mut self, mut flags: Flags) -> Result<Node, Error> {
        let mut branches = Vec::new();
        loop {
            let (branch, updated) = self.concat(flags)?;
            flags = updated;
            branches.push(branch);
            if !self.eat("|") {
                break;
            }
        }
        Ok(if branches.len() == 1 {
            branches.pop().unwrap_or(Node::Empty)
        } else {
            Node::Alternation {
                branches,
                starts: Vec::new(),
            }
        })
    }

    fn concat(&mut self, mut flags: Flags) -> Result<(Node, Flags), Error> {
        let mut nodes = Vec::new();
        loop {
            self.skip_extended(flags);
            match self.peek() {
                None | Some('|' | ')') => break,
                _ => {}
            }
            if let Some(updated) = self.inline_flags(flags)? {
                flags = updated;
                continue;
            }
            if self.eat("(?#") {
                while let Some(letter) = self.next() {
                    if letter == ')' {
                        break;
                    }
                }
                continue;
            }
            let atom = self.atom(flags)?;
            self.skip_extended(flags);
            let node = self.quantifier(atom, flags)?;
            nodes.push(node);
        }
        let node = match nodes.len() {
            0 => Node::Empty,
            1 => nodes.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(nodes),
        };
        Ok((node, flags))
    }

    fn inline_flags(&mut self, flags: Flags) -> Result<Option<Flags>, Error> {
        let rest = &self.pattern[self.position..];
        let Some(body) = rest.strip_prefix("(?") else {
            return Ok(None);
        };
        let length = body
            .find(|letter: char| !"imnsx-".contains(letter))
            .unwrap_or(body.len());
        if length == 0 || !body[length..].starts_with(')') {
            return Ok(None);
        }
        let updated = apply_flags(flags, &body[..length]).ok_or(self.error("bad options"))?;
        self.position += 2 + length + 1;
        Ok(Some(updated))
    }

    fn quantifier(&mut self, atom: Node, flags: Flags) -> Result<Node, Error> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.next();
                (0, UNBOUNDED)
            }
            Some('+') => {
                self.next();
                (1, UNBOUNDED)
            }
            Some('?') => {
                self.next();
                (0, 1)
            }
            Some('{') => match self.counted() {
                Some(bounds) => bounds,
                None => return Ok(atom),
            },
            _ => return Ok(atom),
        };
        if min > max {
            return Err(self.error("the minimum is above the maximum"));
        }
        self.skip_extended(flags);
        let greedy = !self.eat("?");
        let node = Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
            follow: None,
        };
        self.skip_extended(flags);
        let position = self.position;
        let counted = self.peek() == Some('{') && self.counted().is_some();
        self.position = position;
        if counted || matches!(self.peek(), Some('*' | '+' | '?')) {
            return Err(self.error("nested quantifier"));
        }
        Ok(node)
    }

    fn counted(&mut self) -> Option<(u32, u32)> {
        let rest = &self.pattern[self.position..];
        let end = rest.find('}')?;
        let inside = &rest[1..end];
        let number = |text: &str| -> Option<u32> {
            if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                None
            } else {
                text.parse().ok()
            }
        };
        let bounds = match inside.split_once(',') {
            None => {
                let exact = number(inside)?;
                (exact, exact)
            }
            Some((low, "")) => (number(low)?, UNBOUNDED),
            Some((low, high)) => (number(low)?, number(high)?),
        };
        self.position += end + 1;
        Some(bounds)
    }

    fn atom(&mut self, flags: Flags) -> Result<Node, Error> {
        let letter = self.next().ok_or(self.error("unexpected end"))?;
        Ok(match letter {
            '(' => self.group(flags)?,
            '[' => class_node(self.class()?, flags.ignore_case),
            '.' => Node::Any {
                newline: flags.single_line,
            },
            '^' => Node::LineStart {
                multiline: flags.multiline,
            },
            '$' => Node::LineEnd {
                multiline: flags.multiline,
            },
            '\\' => self.escape(flags)?,
            '*' | '+' | '?' => return Err(self.error("quantifier without a target")),
            letter => Node::Literal {
                letter,
                fold: flags.ignore_case,
            },
        })
    }

    fn group(&mut self, flags: Flags) -> Result<Node, Error> {
        if !self.eat("?") {
            let index = if flags.explicit_capture {
                None
            } else {
                self.unnamed += 1;
                Some(self.unnamed)
            };
            return self.group_body(index, flags);
        }
        if self.eat(":") {
            return self.group_body(None, flags);
        }
        if self.eat("=") {
            return self.look(false, false, flags);
        }
        if self.eat("!") {
            return self.look(false, true, flags);
        }
        if self.eat("<=") {
            return self.look(true, false, flags);
        }
        if self.eat("<!") {
            return self.look(true, true, flags);
        }
        if self.eat(">") {
            let inner = self.alternation(flags)?;
            self.close()?;
            return Ok(Node::Atomic(Box::new(inner)));
        }
        if let Some(close) = match self.peek() {
            Some('<') => Some('>'),
            Some('\'') => Some('\''),
            _ => None,
        } {
            self.next();
            let name = self.name(close)?;
            let index = self.named_group(&name);
            return self.group_body(Some(index), flags);
        }
        let rest = &self.pattern[self.position..];
        let length = rest
            .find(|letter: char| !"imnsx-".contains(letter))
            .unwrap_or(rest.len());
        if length > 0 && rest[length..].starts_with(':') {
            let scoped = apply_flags(flags, &rest[..length]).ok_or(self.error("bad options"))?;
            self.position += length + 1;
            return self.group_body(None, scoped);
        }
        Err(self.error("unsupported group construct"))
    }

    fn name(&mut self, close: char) -> Result<String, Error> {
        let start = self.position;
        while let Some(letter) = self.next() {
            if letter == close {
                let name = &self.pattern[start..self.position - 1];
                if name.is_empty()
                    || !name
                        .chars()
                        .all(|letter| letter.is_alphanumeric() || letter == '_')
                {
                    return Err(self.error("bad group name"));
                }
                return Ok(name.to_owned());
            }
        }
        Err(self.error("unterminated group name"))
    }

    fn named_group(&mut self, name: &str) -> usize {
        if let Ok(number) = name.parse::<usize>() {
            self.numbered.push(number);
            return number;
        }
        let order = self
            .names
            .iter()
            .position(|known| known == name)
            .unwrap_or_else(|| {
                self.names.push(name.to_owned());
                self.names.len() - 1
            });
        order | NAMED_MARK
    }

    fn group_body(&mut self, index: Option<usize>, flags: Flags) -> Result<Node, Error> {
        let inner = self.alternation(flags)?;
        self.close()?;
        Ok(Node::Group {
            index,
            node: Box::new(inner),
        })
    }

    fn look(&mut self, behind: bool, negated: bool, flags: Flags) -> Result<Node, Error> {
        let inner = self.alternation(flags)?;
        self.close()?;
        Ok(Node::Look {
            behind,
            negated,
            node: Box::new(inner),
        })
    }

    fn close(&mut self) -> Result<(), Error> {
        if self.eat(")") {
            Ok(())
        } else {
            Err(self.error("missing closing parenthesis"))
        }
    }

    fn reference(&mut self, reference: GroupReference) -> usize {
        self.references.push(reference);
        (self.references.len() - 1) | REFERENCE_MARK
    }

    fn escape(&mut self, flags: Flags) -> Result<Node, Error> {
        let letter = self.next().ok_or(self.error("escape at the end"))?;
        let shorthand = |kind, negated| {
            class_node(
                Class {
                    negated: false,
                    items: vec![Item::Shorthand { kind, negated }],
                },
                false,
            )
        };
        Ok(match letter {
            'd' => shorthand(Shorthand::Digit, false),
            'D' => shorthand(Shorthand::Digit, true),
            'w' => shorthand(Shorthand::Word, false),
            'W' => shorthand(Shorthand::Word, true),
            's' => shorthand(Shorthand::Space, false),
            'S' => shorthand(Shorthand::Space, true),
            'b' => Node::Boundary { negated: false },
            'B' => Node::Boundary { negated: true },
            'A' => Node::TextStart,
            'z' => Node::TextEnd,
            'Z' => Node::TextEndOrNewline,
            'k' => {
                let close = match self.next() {
                    Some('<') => '>',
                    Some('\'') => '\'',
                    _ => return Err(self.error("bad named reference")),
                };
                let name = self.name(close)?;
                let reference = match name.parse::<usize>() {
                    Ok(number) => GroupReference::Number(number),
                    Err(_) => GroupReference::Named(name),
                };
                Node::Backreference {
                    index: self.reference(reference),
                    fold: flags.ignore_case,
                }
            }
            '1'..='9' => {
                let start = self.position - 1;
                while matches!(self.peek(), Some('0'..='9')) {
                    self.next();
                }
                let number = self.pattern[start..self.position]
                    .parse()
                    .map_err(|_| self.error("bad reference"))?;
                Node::Backreference {
                    index: self.reference(GroupReference::Unnamed(number)),
                    fold: flags.ignore_case,
                }
            }
            'p' | 'P' | 'G' | 'c' => return Err(self.error("unsupported escape")),
            other => Node::Literal {
                letter: self.simple_escape(other)?,
                fold: flags.ignore_case,
            },
        })
    }

    fn simple_escape(&mut self, letter: char) -> Result<char, Error> {
        Ok(match letter {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'f' => '\u{c}',
            'v' => '\u{b}',
            'e' => '\u{1b}',
            'a' => '\u{7}',
            '0' => '\0',
            'x' => self.hexadecimal(2)?,
            'u' => self.hexadecimal(4)?,
            letter if letter.is_alphanumeric() => {
                return Err(self.error("unknown escape"));
            }
            letter => letter,
        })
    }

    fn hexadecimal(&mut self, digits: usize) -> Result<char, Error> {
        let text = self
            .pattern
            .get(self.position..self.position + digits)
            .ok_or(self.error("short hexadecimal escape"))?;
        let value =
            u32::from_str_radix(text, 16).map_err(|_| self.error("bad hexadecimal escape"))?;
        self.position += digits;
        char::from_u32(value).ok_or(self.error("bad character"))
    }

    fn class(&mut self) -> Result<Class, Error> {
        let mut class = Class {
            negated: self.eat("^"),
            items: Vec::new(),
        };
        let mut first = true;
        loop {
            let letter = self.next().ok_or(self.error("unterminated class"))?;
            if letter == ']' && !first {
                return Ok(class);
            }
            first = false;
            let low = match letter {
                '\\' => match self.class_escape()? {
                    Ok(letter) => letter,
                    Err(item) => {
                        class.items.push(item);
                        continue;
                    }
                },
                letter => letter,
            };
            if self.peek() == Some('-') && !self.pattern[self.position + 1..].starts_with(']') {
                self.next();
                if self.peek() == Some('[') {
                    return Err(self.error("class subtraction is not supported"));
                }
                let high_letter = self.next().ok_or(self.error("unterminated class"))?;
                let high = if high_letter == '\\' {
                    self.class_escape()?.map_err(|_| self.error("bad range"))?
                } else {
                    high_letter
                };
                if high < low {
                    return Err(self.error("reversed range"));
                }
                class.items.push(Item::Range(low, high));
            } else {
                class.items.push(Item::Range(low, low));
            }
        }
    }

    fn class_escape(&mut self) -> Result<Result<char, Item>, Error> {
        let letter = self.next().ok_or(self.error("escape at the end"))?;
        let shorthand = |kind, negated| Err(Item::Shorthand { kind, negated });
        Ok(match letter {
            'd' => shorthand(Shorthand::Digit, false),
            'D' => shorthand(Shorthand::Digit, true),
            'w' => shorthand(Shorthand::Word, false),
            'W' => shorthand(Shorthand::Word, true),
            's' => shorthand(Shorthand::Space, false),
            'S' => shorthand(Shorthand::Space, true),
            'b' => Ok('\u{8}'),
            'p' | 'P' => return Err(self.error("unsupported escape")),
            other => Ok(self.simple_escape(other)?),
        })
    }
}

fn apply_flags(mut flags: Flags, text: &str) -> Option<Flags> {
    let mut enable = true;
    for letter in text.chars() {
        let target = match letter {
            '-' => {
                enable = false;
                continue;
            }
            'i' => &mut flags.ignore_case,
            'm' => &mut flags.multiline,
            's' => &mut flags.single_line,
            'n' => &mut flags.explicit_capture,
            'x' => &mut flags.extended,
            _ => return None,
        };
        *target = enable;
    }
    Some(flags)
}
