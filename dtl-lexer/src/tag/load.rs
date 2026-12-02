use crate::python_compat::NextChar;
use crate::tag::TagParts;
use crate::types::{At, TemplateString};

#[derive(Debug, PartialEq, Eq)]
pub struct LoadToken {
    pub at: At,
}

pub struct LoadLexer<'t> {
    rest: &'t str,
    offset: usize,
}

impl<'t> LoadLexer<'t> {
    pub fn new(template: TemplateString<'t>, parts: TagParts) -> Self {
        Self {
            rest: template.content(parts.at),
            offset: parts.at.0,
        }
    }
}

impl Iterator for LoadLexer<'_> {
    type Item = LoadToken;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }

        let start = self.offset;
        let len = self.rest.next_whitespace();
        let rest = &self.rest[len..];
        let next = rest.next_non_whitespace();
        self.rest = &rest[next..];
        self.offset = self.offset + len + next;

        let at = (start, len);
        Some(LoadToken { at })
    }
}
