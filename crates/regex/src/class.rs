use crate::tables::{DIGIT, WORD};

fn in_ranges(ranges: &[(char, char)], letter: char) -> bool {
    ranges
        .binary_search_by(|(low, high)| {
            if *high < letter {
                std::cmp::Ordering::Less
            } else if *low > letter {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

pub(crate) fn is_word(letter: char) -> bool {
    if letter.is_ascii() {
        letter.is_ascii_alphanumeric() || letter == '_'
    } else {
        in_ranges(&WORD, letter) || matches!(letter, '\u{200c}' | '\u{200d}')
    }
}

pub(crate) fn is_digit(letter: char) -> bool {
    if letter.is_ascii() {
        letter.is_ascii_digit()
    } else {
        in_ranges(&DIGIT, letter)
    }
}

pub(crate) fn decimal_value(letter: char) -> Option<u32> {
    let found = DIGIT.partition_point(|(_, high)| *high < letter);
    let (low, high) = *DIGIT.get(found)?;
    (low..=high)
        .contains(&letter)
        .then(|| (u32::from(letter) - u32::from(low)) % 10)
}

pub(crate) fn is_space(letter: char) -> bool {
    letter.is_whitespace()
}

pub(crate) fn lower(letter: char) -> char {
    let mut folded = letter.to_lowercase();
    match (folded.next(), folded.next()) {
        (Some(single), None) => single,
        _ => letter,
    }
}

pub(crate) fn upper(letter: char) -> char {
    let mut folded = letter.to_uppercase();
    match (folded.next(), folded.next()) {
        (Some(single), None) => single,
        _ => letter,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shorthand {
    Digit,
    Word,
    Space,
}

impl Shorthand {
    pub(crate) fn matches(self, letter: char) -> bool {
        match self {
            Self::Digit => is_digit(letter),
            Self::Word => is_word(letter),
            Self::Space => is_space(letter),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Range(char, char),
    Shorthand { kind: Shorthand, negated: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Class {
    pub(crate) negated: bool,
    pub(crate) items: Vec<Item>,
}

impl Class {
    fn contains(&self, letter: char) -> bool {
        self.items.iter().any(|item| match item {
            Item::Range(low, high) => (*low..=*high).contains(&letter),
            Item::Shorthand { kind, negated } => kind.matches(letter) != *negated,
        })
    }

    pub(crate) fn ascii_only(&self) -> bool {
        !self.negated
            && self
                .items
                .iter()
                .all(|item| matches!(item, Item::Range(_, high) if high.is_ascii()))
    }

    pub(crate) fn matches(&self, letter: char, fold: bool) -> bool {
        let found = self.contains(letter)
            || (fold && (self.contains(lower(letter)) || self.contains(upper(letter))));
        found != self.negated
    }
}
