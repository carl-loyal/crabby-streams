use std::cmp::Reverse;

use crate::syntax::Node;

const MAX_PRODUCT: usize = 32;
const MAX_UNION: usize = 128;
const MAX_CLASS_LETTERS: usize = 8;
const MAX_EXACT_REPEAT: u32 = 4;
const MIN_USEFUL_LENGTH: usize = 2;

type Literals = Vec<Vec<u8>>;

#[derive(Default)]
struct Factors {
    exact: Option<Literals>,
    required: Option<Literals>,
}

impl Factors {
    fn exact(literals: Literals) -> Self {
        Self {
            exact: Some(literals),
            required: None,
        }
    }

    fn best(self) -> Option<Literals> {
        better(self.required, self.exact)
    }
}

fn usable(literals: &Literals) -> bool {
    !literals.is_empty() && literals.iter().all(|literal| !literal.is_empty())
}

fn quality(literals: &Literals) -> (usize, Reverse<usize>) {
    let shortest = literals.iter().map(Vec::len).min().unwrap_or(0);
    (shortest, Reverse(literals.len()))
}

fn better(left: Option<Literals>, right: Option<Literals>) -> Option<Literals> {
    match (left.filter(usable), right.filter(usable)) {
        (Some(left), Some(right)) => Some(if quality(&right) > quality(&left) {
            right
        } else {
            left
        }),
        (left, right) => left.or(right),
    }
}

fn add(literals: &mut Literals, literal: Vec<u8>) {
    if !literals.contains(&literal) {
        literals.push(literal);
    }
}

fn union(left: Literals, right: Literals) -> Option<Literals> {
    let mut joined = left;
    for literal in right {
        add(&mut joined, literal);
    }
    (joined.len() <= MAX_UNION).then_some(joined)
}

fn product(left: &Literals, right: &Literals) -> Option<Literals> {
    if left.len().saturating_mul(right.len()) > MAX_PRODUCT {
        return None;
    }
    let mut joined = Vec::with_capacity(left.len() * right.len());
    for prefix in left {
        for suffix in right {
            let mut literal = prefix.clone();
            literal.extend_from_slice(suffix);
            add(&mut joined, literal);
        }
    }
    Some(joined)
}

fn empty() -> Literals {
    vec![Vec::new()]
}

fn class_letters(ascii: u128) -> Option<Literals> {
    let mut letters = Literals::new();
    for code in 0..=127u8 {
        if ascii >> code & 1 == 1 {
            add(&mut letters, vec![code.to_ascii_lowercase()]);
        }
    }
    (!letters.is_empty() && letters.len() <= MAX_CLASS_LETTERS).then_some(letters)
}

fn concat(nodes: &[Node]) -> Factors {
    let mut best = None;
    let mut run = Some(empty());
    let mut complete = true;
    for node in nodes {
        let factors = factors(node);
        best = better(best, factors.required);
        run = match (run, factors.exact) {
            (Some(prefix), Some(exact)) => match product(&prefix, &exact) {
                Some(joined) => Some(joined),
                None => {
                    complete = false;
                    best = better(best, Some(prefix));
                    Some(exact)
                }
            },
            (Some(prefix), None) => {
                complete = false;
                best = better(best, Some(prefix));
                None
            }
            (None, exact) => exact,
        };
    }
    if complete {
        Factors {
            exact: run,
            required: best,
        }
    } else {
        Factors {
            exact: None,
            required: better(best, run),
        }
    }
}

fn alternation(branches: &[Node]) -> Factors {
    let mut exact = Some(Literals::new());
    let mut required = Some(Literals::new());
    for branch in branches {
        let factors = factors(branch);
        exact = match (exact, factors.exact.clone()) {
            (Some(joined), Some(more)) => union(joined, more),
            _ => None,
        };
        required = match (required, factors.best()) {
            (Some(joined), Some(more)) => union(joined, more),
            _ => None,
        };
    }
    Factors { exact, required }
}

fn repeat(node: &Node, min: u32, max: u32) -> Factors {
    let factors = factors(node);
    if min == 0 {
        let exact = match factors.exact {
            Some(exact) if max == 1 => union(exact, empty()),
            _ => None,
        };
        return Factors {
            exact,
            required: None,
        };
    }
    let exact = match &factors.exact {
        Some(exact) if min == max && min <= MAX_EXACT_REPEAT => {
            (1..min).try_fold(exact.clone(), |joined, _| product(&joined, exact))
        }
        _ => None,
    };
    Factors {
        exact,
        required: factors.best(),
    }
}

fn factors(node: &Node) -> Factors {
    match node {
        Node::Empty
        | Node::LineStart { .. }
        | Node::LineEnd { .. }
        | Node::TextStart
        | Node::TextEnd
        | Node::TextEndOrNewline
        | Node::Boundary { .. }
        | Node::Look { negated: true, .. } => Factors::exact(empty()),
        Node::Look {
            negated: false,
            node,
            ..
        } => Factors {
            exact: Some(empty()),
            required: factors(node).best(),
        },
        Node::Literal { letter, .. } => match u8::try_from(*letter) {
            Ok(code) if code.is_ascii() => Factors::exact(vec![vec![code.to_ascii_lowercase()]]),
            _ => Factors::default(),
        },
        Node::Class { ascii, .. } => Factors {
            exact: class_letters(*ascii),
            required: None,
        },
        Node::Any { .. } | Node::Backreference { .. } => Factors::default(),
        Node::Group { node, .. } | Node::Atomic(node) => factors(node),
        Node::Concat(nodes) => concat(nodes),
        Node::Alternation { branches, .. } => alternation(branches),
        Node::Repeat { node, min, max, .. } => repeat(node, *min, *max),
    }
}

pub(crate) fn required(root: &Node) -> Vec<Box<[u8]>> {
    factors(root)
        .best()
        .filter(|literals| {
            literals
                .iter()
                .all(|literal| literal.len() >= MIN_USEFUL_LENGTH)
        })
        .unwrap_or_default()
        .into_iter()
        .map(Vec::into_boxed_slice)
        .collect()
}

pub(crate) fn contains(text: &[u8], literal: &[u8]) -> bool {
    let Some((&first, rest)) = literal.split_first() else {
        return true;
    };
    let last_start = match text.len().checked_sub(literal.len()) {
        Some(last_start) => last_start,
        None => return false,
    };
    (0..=last_start).any(|start| {
        text[start].to_ascii_lowercase() == first
            && text[start + 1..start + literal.len()].eq_ignore_ascii_case(rest)
    })
}
