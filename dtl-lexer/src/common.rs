use miette::{Diagnostic, SourceSpan};
use thiserror::Error;
use unicode_xid::UnicodeXID;

use crate::types::At;
use crate::{END_TRANSLATE_LEN, QUOTE_LEN, START_TRANSLATE_LEN};

#[derive(Clone, Error, Debug, Diagnostic, PartialEq, Eq)]
pub enum LexerError {
    #[error("Expected a complete string literal")]
    IncompleteString {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Expected a complete translation string")]
    IncompleteTranslatedString {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Expected a valid variable name")]
    InvalidVariableName {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Could not parse the remainder")]
    InvalidRemainder {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Expected a string literal within translation")]
    MissingTranslatedString {
        #[label("here")]
        at: SourceSpan,
    },
}

pub fn lex_variable(rest: &str, offset: usize) -> (At, &str, usize) {
    let mut in_text = None;
    let mut end = 0;
    for c in rest.chars() {
        match c {
            '"' => match in_text {
                None => in_text = Some('"'),
                Some('"') => in_text = None,
                _ => {}
            },
            '\'' => match in_text {
                None => in_text = Some('\''),
                Some('\'') => in_text = None,
                _ => {}
            },
            _ if in_text.is_some() => {}
            '.' | '|' | ':' | '-' => {}
            c if !UnicodeXID::is_xid_continue(c) => break,
            _ => {}
        }
        end += c.len_utf8();
    }
    let at = (offset, end);
    let rest = &rest[end..];
    let offset = offset + end;
    (at, rest, offset)
}

pub fn lex_text<'t>(
    rest: &'t str,
    offset: usize,
    chars: &mut std::str::Chars,
    end: char,
) -> Result<(At, &'t str, usize), LexerError> {
    let mut count = 1;
    loop {
        let Some(next) = chars.next() else {
            let at = (offset, count);
            return Err(LexerError::IncompleteString { at: at.into() });
        };
        count += next.len_utf8();
        if next == '\\' {
            let Some(next) = chars.next() else {
                let at = (offset, count);
                return Err(LexerError::IncompleteString { at: at.into() });
            };
            count += next.len_utf8();
        } else if next == end {
            let at = (offset, count);
            let rest = &rest[count..];
            let offset = offset + count;
            return Ok((at, rest, offset));
        }
    }
}

pub fn lex_translated<'t>(
    rest: &'t str,
    offset: usize,
    chars: &mut std::str::Chars,
) -> Result<(At, &'t str, usize), LexerError> {
    let start = offset;
    let offset = offset + START_TRANSLATE_LEN;
    let rest = &rest[START_TRANSLATE_LEN..];
    let (_at, rest, offset) = match chars.next() {
        None => {
            let at = (start, START_TRANSLATE_LEN);
            return Err(LexerError::MissingTranslatedString { at: at.into() });
        }
        Some('\'') => lex_text(rest, offset, chars, '\'')?,
        Some('"') => lex_text(rest, offset, chars, '"')?,
        _ => {
            let at = (start, rest.len() + START_TRANSLATE_LEN);
            return Err(LexerError::MissingTranslatedString { at: at.into() });
        }
    };
    if chars.next() == Some(')') {
        let offset = offset + END_TRANSLATE_LEN;
        let rest = &rest[END_TRANSLATE_LEN..];
        let at = (start, offset - start);
        Ok((at, rest, offset))
    } else {
        let at = (start, offset - start);
        Err(LexerError::IncompleteTranslatedString { at: at.into() })
    }
}

pub fn lex_numeric(rest: &str, offset: usize) -> (At, &str, usize) {
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '-' || c == '.' || c == 'e'))
        .unwrap_or(rest.len());
    let content = &rest[..end];
    // Match django bug
    let end = match content[1..].find('-') {
        Some(n) => n + 1,
        None => end,
    };
    // End match django bug
    let at = (offset, end);
    (at, &rest[end..], offset + end)
}

pub fn trim_variable(variable: &str) -> &str {
    match variable.find(|c: char| !UnicodeXID::is_xid_continue(c) && c != '.' && c != '-') {
        Some(end) => &variable[..end],
        None => variable,
    }
}

pub fn check_variable_attrs(variable: &str, offset: usize) -> Result<(), LexerError> {
    let mut segment_start = 0;
    for (i, var) in variable.split('.').enumerate() {
        if i == 0 {
            let mut chars = var.chars();
            chars.next();
            if chars.any(|c| c == '-') {
                let at = (offset + segment_start, var.len());
                return Err(LexerError::InvalidVariableName { at: at.into() });
            }
        } else if var.find('-').is_some() {
            let at = (offset + segment_start, var.len());
            return Err(LexerError::InvalidVariableName { at: at.into() });
        }

        match var.chars().next() {
            Some(c) if c != '_' => {
                segment_start += var.len() + 1;
            }
            _ => {
                let at = (offset + segment_start, var.len());
                return Err(LexerError::InvalidVariableName { at: at.into() });
            }
        }
    }
    Ok(())
}

pub fn lex_variable_argument(rest: &str, offset: usize) -> Result<(At, &str, usize), LexerError> {
    let content = trim_variable(rest);
    check_variable_attrs(content, offset)?;
    let end = content.len();
    let at = (offset, end);
    Ok((at, &rest[end..], offset + end))
}

pub fn text_content_at(at: At) -> At {
    let (start, len) = at;
    let start = start + QUOTE_LEN;
    let len = len - 2 * QUOTE_LEN;
    (start, len)
}

pub fn translated_text_content_at(at: At) -> At {
    let (start, len) = at;
    let start = start + START_TRANSLATE_LEN + QUOTE_LEN;
    let len = len - START_TRANSLATE_LEN - END_TRANSLATE_LEN - 2 * QUOTE_LEN;
    (start, len)
}

/// Returns a new `At` representing the span from the beginning of `start`
/// to the end of `end`.
pub fn get_all_at(start: At, end: At) -> At {
    assert!(
        end.0 >= start.0,
        "End position must be greater than or equal to start position"
    );
    (start.0, end.0 - start.0 + end.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lex_text_non_ascii() {
        let template = "'N\u{ec655}'";
        let mut chars = template.chars();
        chars.next();
        let (at, rest, offset) = lex_text(template, 1, &mut chars, '\'').unwrap();
        assert_eq!(at, (1, 7));
        assert_eq!(offset, 8);
        assert_eq!(rest, "");
    }

    #[test]
    fn test_lex_argument_non_ascii() {
        let template = "ZJ5G4YXZJUH6|default:\"#`´କ¯\"";
        let (at, rest, offset) = lex_variable(template, 0);
        assert_eq!(at, (0, 32));
        assert_eq!(offset, 32);
        assert_eq!(rest, "");
    }

    #[test]
    fn test_get_all_at_valid() {
        let start = (10, 5);
        let end = (20, 3);
        assert_eq!(get_all_at(start, end), (10, 13));
    }

    #[test]
    #[should_panic(expected = "End position must be greater than or equal to start position")]
    fn test_get_all_at_invalid_range() {
        let start = (20, 5);
        let end = (10, 3);
        get_all_at(start, end);
    }
}
