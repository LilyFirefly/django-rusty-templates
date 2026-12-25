pub mod autoescape;
pub mod block;
pub mod common;
pub mod forloop;
pub mod ifcondition;
pub mod include;
pub mod kwarg;
pub mod load;
pub mod lorem;
pub mod now;
pub mod templatetag;

use crate::python_compat::{NextChar, trim_end, trim_start};
use crate::types::{At, TemplateString};
use crate::{END_TAG_LEN, START_TAG_LEN, TemplateContent};
use miette::{Diagnostic, SourceSpan};
use thiserror::Error;
use unicode_xid::UnicodeXID;

#[derive(Error, Debug, Diagnostic, Eq, PartialEq)]
pub enum TagLexerError {
    #[error("Invalid block tag name")]
    InvalidTagName {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Empty block tag")]
    EmptyTag {
        #[label("here")]
        at: SourceSpan,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagParts {
    pub at: At,
}

impl<'t> TemplateContent<'t> for TagParts {
    fn content(&self, template: TemplateString<'t>) -> &'t str {
        template.content(self.at)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub at: At,
    pub parts: TagParts,
}

impl<'t> TemplateContent<'t> for Tag {
    fn content(&self, template: TemplateString<'t>) -> &'t str {
        template.content(self.at)
    }
}

/// Tokenize the template source between `{%` and `%}` into a `Tag`.
///
/// A `Tag` has two pieces:
/// * `at` representing the location of the tag name
/// * `parts` representing the location of the rest of the tag source
///
/// Both pieces are trimmed to have no leading or trailing whitespace.
///
/// Returns a `TagLexerError` when the tag is empty or has an invalid name.
pub fn lex_tag(tag: &str, offset: usize) -> Result<Tag, TagLexerError> {
    let rest = trim_start(tag);
    if rest.is_empty() {
        return Err(TagLexerError::EmptyTag {
            at: (
                offset - START_TAG_LEN,
                START_TAG_LEN + tag.len() + END_TAG_LEN,
            )
                .into(),
        });
    }

    let start = offset + tag.len() - rest.len();
    let tag = trim_end(rest);
    let Some(tag_len) = tag.find(|c: char| !UnicodeXID::is_xid_continue(c)) else {
        let at = (start, tag.len());
        let parts = TagParts {
            at: (start + tag.len(), 0),
        };
        return Ok(Tag { at, parts });
    };
    let index = tag.next_whitespace();
    if index > tag_len {
        let at = (start, index);
        return Err(TagLexerError::InvalidTagName { at: at.into() });
    }
    let at = (start, tag_len);
    let rest = &tag[tag_len..];
    let trimmed = trim_start(rest);
    let start = start + tag_len + rest.len() - trimmed.len();
    let parts = TagParts {
        at: (start, trimmed.len()),
    };
    Ok(Tag { at, parts })
}
