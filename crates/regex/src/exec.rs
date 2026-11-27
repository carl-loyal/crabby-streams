use crate::class::{equivalent, is_boundary_word};
use crate::syntax::Node;

pub(crate) const STEP_LIMIT: u32 = 2_000_000;
pub(crate) const STACK_LIMIT: usize = 1 << 20;
const STACK_CHECK_INTERVAL: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exhausted;

impl std::fmt::Display for Exhausted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the regular expression search used its step or stack budget")
    }
}

impl std::error::Error for Exhausted {}

#[inline(never)]
fn stack_address() -> usize {
    let marker = 0u8;
    std::hint::black_box(&raw const marker) as usize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capture {
    pub(crate) group: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

type Continuation<'k, 't> = dyn FnMut(&mut Exec<'t>, usize) -> bool + 'k;

pub(crate) struct Exec<'t> {
    text: &'t str,
    pub(crate) captures: Vec<Capture>,
    steps: u32,
    stack_base: usize,
    pub(crate) exhausted: bool,
}

fn same_letter(left: char, right: char, fold: bool) -> bool {
    if left == right {
        return true;
    }
    if !fold {
        return false;
    }
    if left.is_ascii() && right.is_ascii() {
        return left.eq_ignore_ascii_case(&right);
    }
    equivalent(left, right)
}

pub(crate) fn letter_matches(node: &Node, letter: char) -> bool {
    match node {
        Node::Literal {
            letter: expected,
            fold,
        } => same_letter(letter, *expected, *fold),
        Node::Any { newline } => *newline || letter != '\n',
        Node::Class { class, fold, ascii } => {
            if letter.is_ascii() {
                ascii >> u32::from(letter) & 1 == 1
            } else {
                class.matches(letter, *fold)
            }
        }
        _ => false,
    }
}

impl<'t> Exec<'t> {
    pub(crate) fn new(text: &'t str) -> Self {
        Self {
            text,
            captures: Vec::new(),
            steps: 0,
            stack_base: stack_address(),
            exhausted: false,
        }
    }

    fn letter_at(&self, position: usize, back: bool) -> Option<(char, usize)> {
        let bytes = self.text.as_bytes();
        if back {
            let byte = *bytes.get(position.checked_sub(1)?)?;
            if byte.is_ascii() {
                return Some((char::from(byte), position - 1));
            }
        } else {
            let byte = *bytes.get(position)?;
            if byte.is_ascii() {
                return Some((char::from(byte), position + 1));
            }
        }
        if back {
            let letter = self.text[..position].chars().next_back()?;
            Some((letter, position - letter.len_utf8()))
        } else {
            let letter = self.text[position..].chars().next()?;
            Some((letter, position + letter.len_utf8()))
        }
    }

    fn can_follow(&self, follow: Option<u128>, position: usize) -> bool {
        let Some(letters) = follow else {
            return true;
        };
        match self.text.as_bytes().get(position) {
            None => false,
            Some(byte) => !byte.is_ascii() || letters >> byte & 1 == 1,
        }
    }

    fn tick(&mut self) -> bool {
        if self.exhausted {
            return false;
        }
        self.steps += 1;
        let deep = self.steps.is_multiple_of(STACK_CHECK_INTERVAL)
            && self.stack_base.abs_diff(stack_address()) > STACK_LIMIT;
        if self.steps > STEP_LIMIT || deep {
            self.exhausted = true;
            return false;
        }
        true
    }

    fn last_capture(&self, group: usize) -> Option<Capture> {
        self.captures
            .iter()
            .rev()
            .find(|capture| capture.group == group)
            .copied()
    }

    pub(crate) fn run(
        &mut self,
        node: &Node,
        position: usize,
        back: bool,
        next: &mut Continuation<'_, 't>,
    ) -> bool {
        if !self.tick() {
            return false;
        }
        match node {
            Node::Empty => next(self, position),
            Node::Literal { .. } | Node::Any { .. } | Node::Class { .. } => {
                match self.letter_at(position, back) {
                    Some((letter, after)) if letter_matches(node, letter) => next(self, after),
                    _ => false,
                }
            }
            Node::LineStart { .. }
            | Node::LineEnd { .. }
            | Node::TextStart
            | Node::TextEnd
            | Node::TextEndOrNewline
            | Node::Boundary { .. } => self.assertion(node, position) && next(self, position),
            Node::Group { index, node } => match index {
                None => self.run(node, position, back, next),
                Some(group) => {
                    let group = *group;
                    self.run(node, position, back, &mut |exec, reached| {
                        let (start, end) = if back {
                            (reached, position)
                        } else {
                            (position, reached)
                        };
                        exec.captures.push(Capture { group, start, end });
                        if next(exec, reached) {
                            true
                        } else {
                            exec.captures.pop();
                            false
                        }
                    })
                }
            },
            Node::Concat(nodes) => self.sequence(nodes, position, back, next),
            Node::Alternation { branches, starts } => {
                let letter = if back {
                    None
                } else {
                    Some(self.text.as_bytes().get(position).copied())
                };
                for (branch, start) in branches.iter().zip(starts) {
                    if let (Some(letter), Some(start)) = (letter, start) {
                        let possible = match letter {
                            None => false,
                            Some(byte) => !byte.is_ascii() || start >> byte & 1 == 1,
                        };
                        if !possible {
                            continue;
                        }
                    }
                    if self.run(branch, position, back, next) {
                        return true;
                    }
                    if self.exhausted {
                        return false;
                    }
                }
                false
            }
            Node::Repeat { node: inner, .. } => {
                if inner.single_letter() {
                    self.repeat_letters(node, position, back, next)
                } else {
                    self.repeat(node, 0, position, back, next)
                }
            }
            Node::Look {
                behind,
                negated,
                node,
            } => {
                let mark = self.captures.len();
                let matched = self.run(node, position, *behind, &mut |_, _| true);
                if self.exhausted {
                    return false;
                }
                if *negated {
                    self.captures.truncate(mark);
                    !matched && next(self, position)
                } else if matched {
                    if next(self, position) {
                        true
                    } else {
                        self.captures.truncate(mark);
                        false
                    }
                } else {
                    false
                }
            }
            Node::Atomic(node) => {
                let mark = self.captures.len();
                let mut reached = None;
                let matched = self.run(node, position, back, &mut |_, end| {
                    reached = Some(end);
                    true
                });
                match reached {
                    Some(end) if matched => {
                        if next(self, end) {
                            true
                        } else {
                            self.captures.truncate(mark);
                            false
                        }
                    }
                    _ => false,
                }
            }
            Node::Backreference { index, fold } => {
                let Some(capture) = self.last_capture(*index) else {
                    return false;
                };
                let expected = &self.text[capture.start..capture.end];
                let mut current = position;
                let mut step = |wanted: char| match self.letter_at(current, back) {
                    Some((letter, after)) if same_letter(letter, wanted, *fold) => {
                        current = after;
                        true
                    }
                    _ => false,
                };
                let matched = if back {
                    expected.chars().rev().all(&mut step)
                } else {
                    expected.chars().all(&mut step)
                };
                matched && next(self, current)
            }
        }
    }

    fn assertion(&self, node: &Node, position: usize) -> bool {
        match node {
            Node::LineStart { multiline } => {
                position == 0 || (*multiline && self.text.as_bytes()[position - 1] == b'\n')
            }
            Node::LineEnd { multiline } => {
                let rest = &self.text.as_bytes()[position..];
                rest.is_empty() || (rest[0] == b'\n' && (*multiline || rest.len() == 1))
            }
            Node::TextStart => position == 0,
            Node::TextEnd => position == self.text.len(),
            Node::TextEndOrNewline => {
                let rest = &self.text.as_bytes()[position..];
                rest.is_empty() || rest == b"\n"
            }
            Node::Boundary { negated } => {
                let before = self
                    .letter_at(position, true)
                    .is_some_and(|(letter, _)| is_boundary_word(letter));
                let after = self
                    .letter_at(position, false)
                    .is_some_and(|(letter, _)| is_boundary_word(letter));
                (before != after) != *negated
            }
            _ => false,
        }
    }

    fn sequence(
        &mut self,
        nodes: &[Node],
        position: usize,
        back: bool,
        next: &mut Continuation<'_, 't>,
    ) -> bool {
        let mut position = position;
        let mut nodes = nodes;
        loop {
            let split = if back {
                nodes.split_last()
            } else {
                nodes.split_first()
            };
            let Some((node, rest)) = split else {
                return next(self, position);
            };
            match node {
                Node::Literal { .. } | Node::Any { .. } | Node::Class { .. } => {
                    if !self.tick() {
                        return false;
                    }
                    match self.letter_at(position, back) {
                        Some((letter, after)) if letter_matches(node, letter) => position = after,
                        _ => return false,
                    }
                }
                Node::LineStart { .. }
                | Node::LineEnd { .. }
                | Node::TextStart
                | Node::TextEnd
                | Node::TextEndOrNewline
                | Node::Boundary { .. } => {
                    if !self.assertion(node, position) {
                        return false;
                    }
                }
                _ => {
                    return self.run(node, position, back, &mut |exec, reached| {
                        exec.sequence(rest, reached, back, next)
                    });
                }
            }
            nodes = rest;
        }
    }

    fn repeat(
        &mut self,
        repeat: &Node,
        count: u32,
        position: usize,
        back: bool,
        next: &mut Continuation<'_, 't>,
    ) -> bool {
        let Node::Repeat {
            node,
            min,
            max,
            greedy,
            follow,
        } = repeat
        else {
            return false;
        };
        let follow = if back { None } else { *follow };
        let (min, max, greedy) = (*min, *max, *greedy);
        let iterate = |exec: &mut Self, next: &mut Continuation<'_, 't>| {
            exec.run(node, position, back, &mut |exec, reached| {
                if reached == position && count + 1 >= min {
                    return exec.can_follow(follow, reached) && next(exec, reached);
                }
                exec.repeat(repeat, count + 1, reached, back, next)
            })
        };
        if greedy {
            (count < max && iterate(self, next))
                || (count >= min
                    && !self.exhausted
                    && self.can_follow(follow, position)
                    && next(self, position))
        } else {
            (count >= min && self.can_follow(follow, position) && next(self, position))
                || (count < max && !self.exhausted && iterate(self, next))
        }
    }

    fn repeat_letters(
        &mut self,
        repeat: &Node,
        position: usize,
        back: bool,
        next: &mut Continuation<'_, 't>,
    ) -> bool {
        let Node::Repeat {
            node,
            min,
            max,
            greedy,
            follow,
        } = repeat
        else {
            return false;
        };
        let follow = if back { None } else { *follow };
        let (min, max, greedy) = (*min, *max, *greedy);
        let mut count = 0;
        let mut current = position;
        while count < min {
            match self.letter_at(current, back) {
                Some((letter, after)) if letter_matches(node, letter) => {
                    current = after;
                    count += 1;
                }
                _ => return false,
            }
        }
        if greedy {
            let lowest = current;
            while count < max {
                match self.letter_at(current, back) {
                    Some((letter, after)) if letter_matches(node, letter) => {
                        current = after;
                        count += 1;
                    }
                    _ => break,
                }
            }
            loop {
                if !self.tick() {
                    return false;
                }
                if self.can_follow(follow, current) && next(self, current) {
                    return true;
                }
                if current == lowest {
                    return false;
                }
                current = match self.letter_at(current, !back) {
                    Some((_, before)) => before,
                    None => return false,
                };
            }
        } else {
            loop {
                if !self.tick() {
                    return false;
                }
                if self.can_follow(follow, current) && next(self, current) {
                    return true;
                }
                if count >= max {
                    return false;
                }
                match self.letter_at(current, back) {
                    Some((letter, after)) if letter_matches(node, letter) => {
                        current = after;
                        count += 1;
                    }
                    _ => return false,
                }
            }
        }
    }
}
