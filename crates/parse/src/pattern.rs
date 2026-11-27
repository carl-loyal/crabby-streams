use std::sync::OnceLock;

use crabby_regex::{Match, Regex};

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
        self.get().is_match(text)
    }

    pub(crate) fn find<'r, 't>(&'r self, text: &'t str) -> Option<Match<'r, 't>> {
        self.get().find(text)
    }

    pub(crate) fn last<'r, 't>(&'r self, text: &'t str) -> Option<Match<'r, 't>> {
        self.get().find_iter(text).last()
    }

    pub(crate) fn all<'r, 't>(&'r self, text: &'t str) -> Vec<Match<'r, 't>> {
        self.get().find_iter(text).collect()
    }

    pub(crate) fn replace(&self, text: &str, replacement: &str) -> String {
        self.get().replace_all(text, replacement)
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
