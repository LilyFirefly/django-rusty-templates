use miette::{Diagnostic, SourceSpan};
use num_bigint::BigInt;
use thiserror::Error;
use unicode_xid::UnicodeXID;

use crate::common::{
    LexerError, check_variable_attrs, lex_numeric, lex_text, lex_translated, lex_variable_argument,
    trim_variable,
};
use crate::python_compat::{NextChar, is_whitespace, trim, trim_end, trim_start};
use crate::types::{At, TemplateString};
use crate::{END_TRANSLATE_LEN, QUOTE_LEN, START_TRANSLATE_LEN, TemplateContent};

#[derive(Debug, PartialEq, Eq)]
pub enum Argument {
    Numeric(At),
    Text(At),
    TranslatedText(At),
    Variable(At),
}

impl Argument {
    pub fn content_at(&self) -> At {
        match self {
            Self::Variable(at) => *at,
            Self::Numeric(at) => *at,
            Self::Text(at) => {
                let (start, len) = at;
                let start = start + QUOTE_LEN;
                let len = len - 2 * QUOTE_LEN;
                (start, len)
            }
            Self::TranslatedText(at) => {
                let (start, len) = at;
                let start = start + START_TRANSLATE_LEN + QUOTE_LEN;
                let len = len - START_TRANSLATE_LEN - END_TRANSLATE_LEN - 2 * QUOTE_LEN;
                (start, len)
            }
        }
    }
}

impl<'t> TemplateContent<'t> for Argument {
    fn content(&self, template: TemplateString<'t>) -> &'t str {
        let (start, len) = self.content_at();
        &template.0[start..start + len]
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct FilterToken {
    pub at: At,
    pub argument: Option<Argument>,
}

impl<'t> TemplateContent<'t> for FilterToken {
    fn content(&self, template: TemplateString<'t>) -> &'t str {
        let (start, len) = self.at;
        &template.0[start..start + len]
    }
}

#[derive(Debug, PartialEq)]
pub enum VariableKind {
    Variable,
    Int(BigInt),
    Float(f64),
    Text,
    TranslatedText,
}

#[derive(Error, Debug, Diagnostic, PartialEq, Eq)]
pub enum VariableLexerError {
    #[error("Variables and attributes may not begin with underscores")]
    LeadingUnderscore {
        #[label("here")]
        at: SourceSpan,
    },
    #[error(transparent)]
    #[diagnostic(transparent)]
    LexerError(#[from] LexerError),
    #[error("Expected an argument")]
    MissingArgument {
        #[label("after this")]
        at: SourceSpan,
    },
    #[error("Expected a valid filter name")]
    InvalidFilterName {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Expected a valid variable name")]
    InvalidVariableName {
        #[label("here")]
        at: SourceSpan,
    },
}

pub fn lex_variable_or_filter(
    variable: &str,
    offset: usize,
) -> Result<Option<(VariableKind, At, FilterLexer<'_>)>, VariableLexerError> {
    let rest = trim_start(variable);
    if rest.is_empty() {
        return Ok(None);
    }

    let start = offset + variable.len() - rest.len();

    let text_rest = trim_end(rest);
    let mut chars = text_rest.chars();
    let text = match chars.next() {
        Some(quote @ ('"' | '\'')) => Some((
            VariableKind::Text,
            lex_text(text_rest, start, &mut chars, quote),
        )),
        Some('_') if chars.next() == Some('(') => Some((
            VariableKind::TranslatedText,
            lex_translated(text_rest, start, &mut chars),
        )),
        _ => None,
    };
    if let Some((kind, text)) = text {
        let (at, rest, offset) = text?;
        return Ok(Some((kind, at, FilterLexer::new(rest, offset)?)));
    }

    let content = trim_variable(rest);

    if content.is_empty() {
        let at = (start, trim(rest).len());
        return Err(VariableLexerError::InvalidVariableName { at: at.into() });
    }

    let end = content.len();
    let at = (start, end);

    let kind;
    if let Ok(num) = content.parse::<BigInt>() {
        kind = VariableKind::Int(num);
    } else if let Ok(num) = content.parse::<f64>()
        && num.is_finite()
    {
        kind = VariableKind::Float(num);
    } else {
        check_variable_attrs(content, start)?;
        kind = VariableKind::Variable;
    }

    Ok(Some((
        kind,
        at,
        FilterLexer::new(&rest[end..], start + end)?,
    )))
}

#[derive(Debug)]
pub struct FilterLexer<'t> {
    rest: &'t str,
    offset: usize,
}

impl<'t> FilterLexer<'t> {
    fn new(variable: &'t str, offset: usize) -> Result<Self, LexerError> {
        let pipe = variable.find('|');
        let remainder = &variable[..pipe.unwrap_or(variable.len())];
        if let Some(n) = remainder.find(|c| !is_whitespace(c)) {
            let at = (offset + n, trim(remainder).len());
            return Err(LexerError::InvalidRemainder { at: at.into() });
        }
        let Some(pipe) = pipe else {
            return Ok(Self {
                rest: "",
                offset: offset + variable.len(),
            });
        };
        let after_pipe = pipe + 1;
        let variable = &variable[after_pipe..];
        let rest = trim_start(variable);
        if rest.is_empty() {
            Err(LexerError::InvalidRemainder {
                at: (offset, 1).into(),
            })
        } else {
            Ok(Self {
                rest: trim_end(rest),
                offset: offset + after_pipe + variable.len() - rest.len(),
            })
        }
    }

    fn lex_text(
        &mut self,
        chars: &mut std::str::Chars,
        end: char,
    ) -> Result<Argument, VariableLexerError> {
        match lex_text(self.rest, self.offset, chars, end) {
            Ok((at, rest, offset)) => {
                self.rest = rest;
                self.offset = offset;
                Ok(Argument::Text(at))
            }
            Err(e) => {
                self.rest = "";
                Err(e.into())
            }
        }
    }

    fn lex_translated(
        &mut self,
        chars: &mut std::str::Chars,
    ) -> Result<Argument, VariableLexerError> {
        match lex_translated(self.rest, self.offset, chars) {
            Ok((at, rest, offset)) => {
                self.rest = rest;
                self.offset = offset;
                Ok(Argument::TranslatedText(at))
            }
            Err(e) => {
                self.rest = "";
                Err(e.into())
            }
        }
    }

    fn lex_numeric(&mut self) -> Argument {
        let (at, rest, offset) = lex_numeric(self.rest, self.offset);
        self.rest = rest;
        self.offset = offset;
        Argument::Numeric(at)
    }

    fn lex_variable_argument(&mut self) -> Result<Argument, VariableLexerError> {
        match lex_variable_argument(self.rest, self.offset) {
            Ok((at, rest, offset)) => {
                self.offset = offset;
                self.rest = rest;
                Ok(Argument::Variable(at))
            }
            Err(e) => {
                self.rest = "";
                Err(e.into())
            }
        }
    }

    fn lex_filter(&mut self) -> Result<FilterToken, VariableLexerError> {
        let filter = trim_start(self.rest);
        let start = self.rest.len() - filter.len();
        self.offset += start;
        self.rest = &self.rest[start..];

        let end = filter
            .find(|c: char| !UnicodeXID::is_xid_continue(c))
            .unwrap_or(filter.len());
        let filter = &filter[..end];

        match filter.chars().next() {
            Some(c) if UnicodeXID::is_xid_start(c) => {
                let at = (self.offset, end);
                self.offset += end;
                self.rest = &self.rest[end..];
                let (remainder, _start_next) = self.remainder_to_filter_or_argument();
                match remainder {
                    "" => {
                        let argument = self.lex_argument()?;
                        Ok(FilterToken { at, argument })
                    }
                    _ => {
                        let at = (self.offset, trim(remainder).len());
                        self.rest = "";
                        Err(LexerError::InvalidRemainder { at: at.into() }.into())
                    }
                }
            }
            _ => {
                let next = self.rest.find('|').unwrap_or(self.rest.len());
                let at = (self.offset, next);
                self.rest = "";
                Err(VariableLexerError::InvalidFilterName { at: at.into() })
            }
        }
    }

    fn lex_argument(&mut self) -> Result<Option<Argument>, VariableLexerError> {
        let Some(a) = self.rest.find(':') else {
            return Ok(None);
        };
        let next = match self.rest.find('|') {
            Some(f) if f < a => return Ok(None),
            _ => a + 1,
        };
        let arg_at = (self.offset + a, 1);
        self.rest = &self.rest[next..];
        self.offset += next;

        let mut chars = self.rest.chars();
        let Some(next_char) = chars.next() else {
            return Err(VariableLexerError::MissingArgument { at: arg_at.into() });
        };
        Ok(Some(match next_char {
            '_' => {
                if chars.next() == Some('(') {
                    self.lex_translated(&mut chars)?
                } else {
                    let end = self.rest.next_whitespace();
                    let at = (self.offset, end);
                    self.offset += self.rest.len();
                    self.rest = "";
                    return Err(VariableLexerError::LeadingUnderscore { at: at.into() });
                }
            }
            '\'' => self.lex_text(&mut chars, '\'')?,
            '"' => self.lex_text(&mut chars, '"')?,
            '0'..='9' | '-' => self.lex_numeric(),
            _ => self.lex_variable_argument()?,
        }))
    }

    fn lex_remainder(
        &mut self,
        token: FilterToken,
        remainder: &'t str,
        start_next: usize,
    ) -> Result<FilterToken, VariableLexerError> {
        match remainder.find(|c| !is_whitespace(c)) {
            None => {
                self.rest = &self.rest[start_next..];
                self.offset += start_next;
                Ok(token)
            }
            Some(n) => {
                let at = (self.offset + n, trim(remainder).len());
                self.rest = "";
                Err(LexerError::InvalidRemainder { at: at.into() }.into())
            }
        }
    }

    fn remainder_to_filter_or_argument(&self) -> (&'t str, usize) {
        match (self.rest.find('|'), self.rest.find(':')) {
            (None, None) => (self.rest, self.rest.len()),
            (None, Some(a)) => (&self.rest[..a], a + 1),
            (Some(f), Some(a)) if a < f => (&self.rest[..a], a + 1),
            (Some(f), _) => (&self.rest[..f], f + 1),
        }
    }
}

impl Iterator for FilterLexer<'_> {
    type Item = Result<FilterToken, VariableLexerError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let token = match self.lex_filter() {
            Err(e) => return Some(Err(e)),
            Ok(token) => token,
        };
        let (remainder, start_next) = self.remainder_to_filter_or_argument();
        Some(self.lex_remainder(token, remainder, start_next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::types::IntoTemplateString;
    use crate::{END_TAG_LEN, START_TAG_LEN};

    fn contents(
        template: &str,
        tokens: Vec<Result<FilterToken, VariableLexerError>>,
    ) -> Vec<(&str, Option<&str>)> {
        let template = template.into_template_string();
        tokens
            .iter()
            .map(|t| match t {
                Ok(t) => match t.argument {
                    Some(ref a) => (t.content(template), Some(a.content(template))),
                    None => (t.content(template), None),
                },
                Err(_) => unreachable!(),
            })
            .collect()
    }

    fn trim_variable(template: &str) -> &str {
        &template[START_TAG_LEN..(template.len() - END_TAG_LEN)]
    }

    #[test]
    fn test_lex_empty() {
        let variable = "  ";
        assert!(
            lex_variable_or_filter(variable, START_TAG_LEN)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn test_lex_variable() {
        let template = "{{ foo.bar }}";
        let variable = trim_variable(template);
        let (token, at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        assert_eq!(token, VariableKind::Variable);
        assert_eq!(at, (3, 7));
        assert_eq!(TemplateString(template).content(at), "foo.bar");
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(tokens, vec![]);
    }

    #[test]
    fn test_lex_variable_index() {
        let template = "{{ 1 }}";
        let variable = trim_variable(template);
        let (token, at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        assert_eq!(token, VariableKind::Int(1.into()));
        assert_eq!(TemplateString(template).content(at), "1");
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(tokens, vec![]);
    }

    #[test]
    fn test_lex_variable_negative_index() {
        let template = "{{ -1 }}";
        let variable = trim_variable(template);
        let (token, at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        assert_eq!(token, VariableKind::Int((-1).into()));
        assert_eq!(TemplateString(template).content(at), "-1");
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(tokens, vec![]);
    }

    #[test]
    fn test_lex_variable_start_underscore() {
        let variable = " _foo.bar ";
        let err = lex_variable_or_filter(variable, START_TAG_LEN).unwrap_err();
        assert_eq!(
            err,
            LexerError::InvalidVariableName { at: (3, 4).into() }.into()
        );
    }

    #[test]
    fn test_lex_attribute_start_underscore() {
        let variable = " foo._bar ";
        let err = lex_variable_or_filter(variable, START_TAG_LEN).unwrap_err();
        assert_eq!(
            err,
            LexerError::InvalidVariableName { at: (7, 4).into() }.into()
        );
    }

    #[test]
    fn test_lex_attribute_index() {
        let template = "{{ foo.1 }}";
        let variable = trim_variable(template);
        let (token, at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        assert_eq!(token, VariableKind::Variable);
        assert_eq!(at, (3, 5));
        assert_eq!(TemplateString(template).content(at), "foo.1");
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(tokens, vec![]);
    }

    #[test]
    fn test_lex_attribute_negative_index() {
        let template = "{{ foo.-1 }}";
        let variable = trim_variable(template);
        let err = lex_variable_or_filter(variable, START_TAG_LEN).unwrap_err();
        assert_eq!(
            err,
            LexerError::InvalidVariableName { at: (7, 2).into() }.into()
        );
    }

    #[test]
    fn test_lex_filter() {
        let template = "{{ foo.bar|title }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                at: (11, 5),
                argument: None,
            })]
        );
        assert_eq!(contents(template, tokens), vec![("title", None)]);
    }

    #[test]
    fn test_lex_filter_empty() {
        let template = "{{ foo.bar| }}";
        let variable = trim_variable(template);
        let err = lex_variable_or_filter(variable, START_TAG_LEN).unwrap_err();
        assert_eq!(
            err,
            LexerError::InvalidRemainder { at: (10, 1).into() }.into()
        );
    }

    #[test]
    fn test_lex_filter_chain() {
        let template = "{{ foo.bar|title|length }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![
                Ok(FilterToken {
                    argument: None,
                    at: (11, 5),
                }),
                Ok(FilterToken {
                    argument: None,
                    at: (17, 6),
                }),
            ]
        );
        assert_eq!(
            contents(template, tokens),
            vec![("title", None), ("length", None)]
        );
    }

    #[test]
    fn test_lex_filter_remainder() {
        let template = "{{ foo.bar|title'foo' }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(
                LexerError::InvalidRemainder { at: (16, 5).into() }.into()
            )]
        );
    }

    #[test]
    fn test_lex_filter_invalid_start() {
        let template = "{{ foo.bar|'foo' }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(VariableLexerError::InvalidFilterName {
                at: (11, 5).into()
            })]
        );
    }

    #[test]
    fn test_lex_text_argument_single_quote() {
        let template = "{{ foo.bar|default:'foo' }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::Text((19, 5))),
                at: (11, 7),
            })]
        );
        assert_eq!(contents(template, tokens), vec![("default", Some("foo"))]);
    }

    #[test]
    fn test_lex_text_argument_double_quote() {
        let template = "{{ foo.bar|default:\"foo\" }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::Text((19, 5))),
                at: (11, 7),
            })]
        );
        assert_eq!(contents(template, tokens), vec![("default", Some("foo"))]);
    }

    #[test]
    fn test_lex_text_argument_escaped() {
        let template = "{{ foo.bar|default:'foo\\\'' }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::Text((19, 7))),
                at: (11, 7),
            })]
        );
        assert_eq!(
            contents(template, tokens),
            vec![("default", Some("foo\\\'"))]
        );
    }

    #[test]
    fn test_lex_translated_text_argument() {
        let template = "{{ foo.bar|default:_('foo') }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::TranslatedText((19, 8))),
                at: (11, 7),
            })]
        );
        assert_eq!(contents(template, tokens), vec![("default", Some("foo"))]);
    }

    #[test]
    fn test_lex_translated_text_argument_double_quoted() {
        let template = "{{ foo.bar|default:_(\"foo\") }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::TranslatedText((19, 8))),
                at: (11, 7),
            })]
        );
        assert_eq!(contents(template, tokens), vec![("default", Some("foo"))]);
    }

    #[test]
    fn test_lex_numeric_argument() {
        let template = "{{ foo.bar|default:500 }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::Numeric((19, 3))),
                at: (11, 7),
            })]
        );
        assert_eq!(contents(template, tokens), vec![("default", Some("500"))]);
    }

    #[test]
    fn test_lex_numeric_argument_negative() {
        let template = "{{ foo.bar|default:-0.5 }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::Numeric((19, 4))),
                at: (11, 7),
            })]
        );
        assert_eq!(contents(template, tokens), vec![("default", Some("-0.5"))]);
    }

    #[test]
    fn test_lex_numeric_argument_scientific() {
        let template = "{{ foo.bar|default:5.2e3 }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::Numeric((19, 5))),
                at: (11, 7),
            })]
        );
        assert_eq!(contents(template, tokens), vec![("default", Some("5.2e3"))]);
    }

    #[test]
    fn test_lex_numeric_argument_scientific_negative_exponent() {
        // Django mishandles this case, so we do too:
        // https://code.djangoproject.com/ticket/35816
        let template = "{{ foo.bar|default:5.2e-3 }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![
                Err(LexerError::InvalidRemainder { at: (23, 2).into() }.into()),
                /* When fixed we can do:
                Ok(FilterToken {
                    argument: Some(Argument::Numeric((19, 6))),
                    at: (11, 7),
                })
                */
            ]
        );
        //assert_eq!(contents(template, tokens), vec![("default", Some("5.2e-3"))]);
    }

    #[test]
    fn test_lex_variable_argument() {
        let template = "{{ foo.bar|default:spam }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Ok(FilterToken {
                argument: Some(Argument::Variable((19, 4))),
                at: (11, 7),
            })]
        );
        assert_eq!(contents(template, tokens), vec![("default", Some("spam"))]);
    }

    #[test]
    fn test_lex_variable_argument_then_filter() {
        let template = "{{ foo.bar|default:spam|title }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![
                Ok(FilterToken {
                    argument: Some(Argument::Variable((19, 4))),
                    at: (11, 7),
                }),
                Ok(FilterToken {
                    argument: None,
                    at: (24, 5),
                }),
            ]
        );
        assert_eq!(
            contents(template, tokens),
            vec![("default", Some("spam")), ("title", None)]
        );
    }

    #[test]
    fn test_lex_string_argument_then_filter() {
        let template = "{{ foo.bar|default:\"spam\"|title }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![
                Ok(FilterToken {
                    argument: Some(Argument::Text((19, 6))),
                    at: (11, 7),
                }),
                Ok(FilterToken {
                    argument: None,
                    at: (26, 5),
                }),
            ]
        );
        assert_eq!(
            contents(template, tokens),
            vec![("default", Some("spam")), ("title", None)]
        );
    }

    #[test]
    fn test_lex_argument_with_leading_underscore() {
        let template = "{{ foo.bar|default:_spam }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(VariableLexerError::LeadingUnderscore {
                at: (19, 5).into()
            })]
        );
    }

    #[test]
    fn test_lex_argument_with_attribute_underscore() {
        let template = "{{ foo.bar|default:spam._eggs }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(
                LexerError::InvalidVariableName { at: (24, 5).into() }.into()
            )]
        );
    }

    #[test]
    fn test_lex_argument_with_only_underscore() {
        let template = "{{ foo.bar|default:_ }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(VariableLexerError::LeadingUnderscore {
                at: (19, 1).into()
            })]
        );
    }

    #[test]
    fn test_lex_text_argument_incomplete() {
        let template = "{{ foo.bar|default:'foo }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        let error = LexerError::IncompleteString { at: (19, 4).into() };
        assert_eq!(tokens, vec![Err(error.into())]);
    }

    #[test]
    fn test_lex_translated_text_argument_incomplete() {
        let template = "{{ foo.bar|default:_('foo' }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        let error = LexerError::IncompleteTranslatedString { at: (19, 7).into() };
        assert_eq!(tokens, vec![Err(error.into())]);
    }

    #[test]
    fn test_lex_translated_text_argument_incomplete_string() {
        let template = "{{ foo.bar|default:_('foo }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        let error = LexerError::IncompleteString { at: (21, 4).into() };
        assert_eq!(tokens, vec![Err(error.into())]);
    }

    #[test]
    fn test_lex_translated_text_argument_incomplete_string_double_quotes() {
        let template = "{{ foo.bar|default:_(\"foo }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        let error = LexerError::IncompleteString { at: (21, 4).into() };
        assert_eq!(tokens, vec![Err(error.into())]);
    }

    #[test]
    fn test_lex_translated_text_argument_missing_string() {
        let template = "{{ foo.bar|default:_( }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        let error = LexerError::MissingTranslatedString { at: (19, 2).into() };
        assert_eq!(tokens, vec![Err(error.into())]);
    }

    #[test]
    fn test_lex_translated_text_argument_missing_string_trailing_chars() {
        let template = "{{ foo.bar|default:_(foo) }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        let error = LexerError::MissingTranslatedString { at: (19, 6).into() };
        assert_eq!(tokens, vec![Err(error.into())]);
    }

    #[test]
    fn test_lex_filter_remainder_before_argument() {
        let template = "{{ foo.bar|default'spam':title }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(
                LexerError::InvalidRemainder { at: (18, 6).into() }.into()
            )]
        );
    }

    #[test]
    fn test_lex_filter_remainder_before_filter() {
        let template = "{{ foo.bar|title'spam'|title }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(
                LexerError::InvalidRemainder { at: (16, 6).into() }.into()
            )]
        );
    }

    #[test]
    fn test_lex_string_argument_remainder() {
        let template = "{{ foo.bar|default:\"spam\"title }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(
                LexerError::InvalidRemainder { at: (25, 5).into() }.into()
            )]
        );
    }

    #[test]
    fn test_lex_string_argument_remainder_before_filter() {
        let template = "{{ foo.bar|default:\"spam\"title|title }}";
        let variable = trim_variable(template);
        let (_token, _at, lexer) = lex_variable_or_filter(variable, START_TAG_LEN)
            .unwrap()
            .unwrap();
        let tokens: Vec<_> = lexer.collect();
        assert_eq!(
            tokens,
            vec![Err(
                LexerError::InvalidRemainder { at: (25, 5).into() }.into()
            )]
        );
    }
}
