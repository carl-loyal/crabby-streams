use std::cell::Cell;
use std::sync::OnceLock;

use crabby_regex::{Exhausted, Match, Regex};

thread_local! {
    static EXHAUSTED: Cell<bool> = const { Cell::new(false) };
}

fn checked<T>(result: Result<T, Exhausted>, fallback: impl FnOnce() -> T) -> T {
    result.unwrap_or_else(|_| {
        EXHAUSTED.set(true);
        fallback()
    })
}

pub(crate) fn all<'r, 't>(regex: &'r Regex, text: &'t str) -> Vec<Match<'r, 't>> {
    checked(regex.find_iter(text).collect(), Vec::new)
}

pub(crate) fn bounded<T>(parse: impl FnOnce() -> T) -> Option<T> {
    let outer = EXHAUSTED.replace(false);
    let value = parse();
    let exhausted = EXHAUSTED.get();
    EXHAUSTED.set(outer || exhausted);
    (!exhausted).then_some(value)
}

pub(crate) struct Pattern {
    source: &'static str,
    compiled: OnceLock<Regex>,
}

impl Pattern {
    pub(crate) const fn new(source: &'static str) -> Self {
        Self {
            source,
            compiled: OnceLock::new(),
        }
    }

    pub(crate) fn source(&self) -> &'static str {
        self.source
    }

    pub(crate) fn get(&self) -> &Regex {
        self.compiled.get_or_init(|| compile(self.source))
    }

    pub(crate) fn is_match(&self, text: &str) -> bool {
        checked(self.get().is_match(text), || false)
    }

    pub(crate) fn find<'r, 't>(&'r self, text: &'t str) -> Option<Match<'r, 't>> {
        checked(self.get().find(text), || None)
    }

    pub(crate) fn last<'r, 't>(&'r self, text: &'t str) -> Option<Match<'r, 't>> {
        self.all(text).pop()
    }

    pub(crate) fn all<'r, 't>(&'r self, text: &'t str) -> Vec<Match<'r, 't>> {
        all(self.get(), text)
    }

    pub(crate) fn replace(&self, text: &str, replacement: &str) -> String {
        checked(self.get().replace_all(text, replacement), || {
            text.to_owned()
        })
    }

    pub(crate) fn replace_with(
        &self,
        text: &str,
        replace: impl FnMut(&Match<'_, '_>) -> String,
    ) -> String {
        checked(self.get().replace_all_with(text, replace), || {
            text.to_owned()
        })
    }
}

pub(crate) fn compile(source: &str) -> Regex {
    match Regex::new(source) {
        Ok(regex) => regex,
        Err(error) => panic!("a ported pattern does not compile: {error:?}: {source}"),
    }
}

pub(crate) struct Replace {
    pattern: Pattern,
    replacement: &'static str,
}

impl Replace {
    pub(crate) const fn new(source: &'static str, replacement: &'static str) -> Self {
        Self {
            pattern: Pattern::new(source),
            replacement,
        }
    }

    #[cfg(test)]
    pub(crate) fn pattern(&self) -> &Pattern {
        &self.pattern
    }

    pub(crate) fn replace(&self, text: &str) -> String {
        self.pattern.replace(text, self.replacement)
    }

    pub(crate) fn try_replace(&self, text: &mut String) -> bool {
        let found = self.pattern.is_match(text);
        if found {
            *text = self.replace(text);
        }
        found
    }
}
