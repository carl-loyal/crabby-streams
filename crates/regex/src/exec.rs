use crate::class::{is_word, lower};
use crate::syntax::Node;

pub(crate) const STEP_LIMIT: u32 = 2_000_000;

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
    pub(crate) exhausted: bool,
}

fn same_letter(left: char, right: char, fold: bool) -> bool {
    left == right || (fold && lower(left) == lower(right))
}

impl<'t> Exec<'t> {
    pub(crate) fn new(text: &'t str) -> Self {
        Self {
            text,
            captures: Vec::new(),
            steps: 0,
            exhausted: false,
        }
    }

    fn letter_at(&self, position: usize, back: bool) -> Option<(char, usize)> {
        if back {
            let letter = self.text[..position].chars().next_back()?;
            Some((letter, position - letter.len_utf8()))
        } else {
            let letter = self.text[position..].chars().next()?;
            Some((letter, position + letter.len_utf8()))
        }
    }

    fn letter_matches(node: &Node, letter: char) -> bool {
        match node {
            Node::Literal {
                letter: expected,
                fold,
            } => same_letter(letter, *expected, *fold),
            Node::Any { newline } => *newline || letter != '\n',
            Node::Class { class, fold } => class.matches(letter, *fold),
            _ => false,
        }
    }

    fn tick(&mut self) -> bool {
        if self.exhausted {
            return false;
        }
        self.steps += 1;
        if self.steps > STEP_LIMIT {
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
                    Some((letter, after)) if Self::letter_matches(node, letter) => {
                        next(self, after)
                    }
                    _ => false,
                }
            }
            Node::LineStart { multiline } => {
                let start = position == 0 || (*multiline && self.text[..position].ends_with('\n'));
                start && next(self, position)
            }
            Node::LineEnd { multiline } => {
                let rest = &self.text[position..];
                let end = rest.is_empty()
                    || (*multiline && rest.starts_with('\n'))
                    || (!*multiline && rest == "\n");
                end && next(self, position)
            }
            Node::TextStart => position == 0 && next(self, position),
            Node::TextEnd => position == self.text.len() && next(self, position),
            Node::TextEndOrNewline => {
                let rest = &self.text[position..];
                (rest.is_empty() || rest == "\n") && next(self, position)
            }
            Node::Boundary { negated } => {
                let before = self.text[..position]
                    .chars()
                    .next_back()
                    .is_some_and(is_word);
                let after = self.text[position..].chars().next().is_some_and(is_word);
                ((before != after) != *negated) && next(self, position)
            }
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
            Node::Alternation(branches) => {
                for branch in branches {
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

    fn sequence(
        &mut self,
        nodes: &[Node],
        position: usize,
        back: bool,
        next: &mut Continuation<'_, 't>,
    ) -> bool {
        let split = if back {
            nodes.split_last()
        } else {
            nodes.split_first()
        };
        match split {
            None => next(self, position),
            Some((node, rest)) => self.run(node, position, back, &mut |exec, reached| {
                exec.sequence(rest, reached, back, next)
            }),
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
        } = repeat
        else {
            return false;
        };
        let (min, max, greedy) = (*min, *max, *greedy);
        let iterate = |exec: &mut Self, next: &mut Continuation<'_, 't>| {
            exec.run(node, position, back, &mut |exec, reached| {
                if reached == position && count >= min {
                    return false;
                }
                exec.repeat(repeat, count + 1, reached, back, next)
            })
        };
        if greedy {
            (count < max && iterate(self, next))
                || (count >= min && !self.exhausted && next(self, position))
        } else {
            (count >= min && next(self, position))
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
        } = repeat
        else {
            return false;
        };
        let (min, max, greedy) = (*min, *max, *greedy);
        let mut count = 0;
        let mut current = position;
        while count < min {
            match self.letter_at(current, back) {
                Some((letter, after)) if Self::letter_matches(node, letter) => {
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
                    Some((letter, after)) if Self::letter_matches(node, letter) => {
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
                if next(self, current) {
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
                if next(self, current) {
                    return true;
                }
                if count >= max {
                    return false;
                }
                match self.letter_at(current, back) {
                    Some((letter, after)) if Self::letter_matches(node, letter) => {
                        current = after;
                        count += 1;
                    }
                    _ => return false,
                }
            }
        }
    }
}
