use crate::common::{
    LexerError, lex_numeric, lex_text, lex_translated, lex_variable, text_content_at,
    translated_text_content_at,
};
use crate::python_compat::{NextChar, trim_start};
use crate::tag::TagParts;
use crate::types::{At, TemplateString};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TagElementKind {
    Numeric,
    Text,
    TranslatedText,
    Variable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagElementToken {
    pub at: At,
    pub kind: TagElementKind,
}

impl TagElementToken {
    pub fn content_at(&self) -> At {
        match self.kind {
            TagElementKind::Variable => self.at,
            TagElementKind::Numeric => self.at,
            TagElementKind::Text => text_content_at(self.at),
            TagElementKind::TranslatedText => translated_text_content_at(self.at),
        }
    }
}

pub struct TagElementLexer<'t> {
    rest: &'t str,
    offset: usize,
}

impl<'t> TagElementLexer<'t> {
    pub fn new(template: TemplateString<'t>, parts: TagParts) -> Self {
        Self {
            rest: template.content(parts.at),
            offset: parts.at.0,
        }
    }

    fn lex_numeric(&mut self) -> TagElementToken {
        let (at, rest, offset) = lex_numeric(self.rest, self.offset);
        self.rest = rest;
        self.offset = offset;
        TagElementToken {
            at,
            kind: TagElementKind::Numeric,
        }
    }

    fn lex_text(
        &mut self,
        chars: &mut std::str::Chars,
        end: char,
    ) -> Result<TagElementToken, LexerError> {
        match lex_text(self.rest, self.offset, chars, end) {
            Ok((at, rest, offset)) => {
                self.rest = rest;
                self.offset = offset;
                Ok(TagElementToken {
                    kind: TagElementKind::Text,
                    at,
                })
            }
            Err(e) => {
                self.rest = "";
                Err(e)
            }
        }
    }

    fn lex_translated(
        &mut self,
        chars: &mut std::str::Chars,
    ) -> Result<TagElementToken, LexerError> {
        match lex_translated(self.rest, self.offset, chars) {
            Ok((at, rest, offset)) => {
                self.rest = rest;
                self.offset = offset;
                Ok(TagElementToken {
                    kind: TagElementKind::TranslatedText,
                    at,
                })
            }
            Err(e) => {
                self.rest = "";
                Err(e)
            }
        }
    }

    fn lex_variable_or_filter(&mut self) -> TagElementToken {
        let (at, rest, offset) = lex_variable(self.rest, self.offset);
        self.rest = rest;
        self.offset = offset;
        TagElementToken {
            kind: TagElementKind::Variable,
            at,
        }
    }

    fn lex_remainder(
        &mut self,
        token: Result<TagElementToken, LexerError>,
    ) -> Result<TagElementToken, LexerError> {
        let remainder = self.rest.next_whitespace();
        match remainder {
            0 => {
                let rest = trim_start(self.rest);
                self.offset += self.rest.len() - rest.len();
                self.rest = rest;
                token
            }
            n => {
                self.rest = "";
                let at = (self.offset, n).into();
                Err(LexerError::InvalidRemainder { at })
            }
        }
    }
}

impl Iterator for TagElementLexer<'_> {
    type Item = Result<TagElementToken, LexerError>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut chars = self.rest.chars();
        let token = match chars.next()? {
            '_' => {
                if chars.next() == Some('(') {
                    self.lex_translated(&mut chars)
                } else {
                    Ok(self.lex_variable_or_filter())
                }
            }
            '"' => self.lex_text(&mut chars, '"'),
            '\'' => self.lex_text(&mut chars, '\''),
            '0'..='9' | '-' => Ok(self.lex_numeric()),
            _ => Ok(self.lex_variable_or_filter()),
        };
        Some(self.lex_remainder(token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lex_text() {
        let template = "{% url 'foo' %}";
        let parts = TagParts { at: (7, 5) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 5),
            kind: TagElementKind::Text,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_text_double_quotes() {
        let template = "{% url \"foo\" %}";
        let parts = TagParts { at: (7, 5) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 5),
            kind: TagElementKind::Text,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_text_incomplete() {
        let template = "{% url 'foo %}";
        let parts = TagParts { at: (7, 4) };
        let mut lexer = TagElementLexer::new(template.into(), parts);
        let error = lexer.next().unwrap().unwrap_err();
        assert_eq!(error, LexerError::IncompleteString { at: (7, 4).into() });
    }

    #[test]
    fn test_lex_variable() {
        let template = "{% url foo %}";
        let parts = TagParts { at: (7, 3) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 3),
            kind: TagElementKind::Variable,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_filter() {
        let template = "{% url foo|default:'home' %}";
        let parts = TagParts { at: (7, 18) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 18),
            kind: TagElementKind::Variable,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_filter_inner_double_quote() {
        let template = "{% url foo|default:'home\"' %}";
        let parts = TagParts { at: (7, 19) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 19),
            kind: TagElementKind::Variable,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_filter_inner_single_quote() {
        let template = "{% url foo|default:\"home'\" %}";
        let parts = TagParts { at: (7, 19) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 19),
            kind: TagElementKind::Variable,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_filter_inner_whitespace() {
        let template = "{% url foo|default:'home url' %}";
        let parts = TagParts { at: (7, 22) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 22),
            kind: TagElementKind::Variable,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_leading_underscore() {
        let template = "{% url _foo %}";
        let parts = TagParts { at: (7, 4) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 4),
            kind: TagElementKind::Variable,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_translated() {
        let template = "{% url _('foo') %}";
        let parts = TagParts { at: (7, 8) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 8),
            kind: TagElementKind::TranslatedText,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_translated_incomplete() {
        let template = "{% url _('foo' %}";
        let parts = TagParts { at: (7, 7) };
        let mut lexer = TagElementLexer::new(template.into(), parts);
        let error = lexer.next().unwrap().unwrap_err();
        assert_eq!(
            error,
            LexerError::IncompleteTranslatedString { at: (7, 7).into() }
        );
    }

    #[test]
    fn test_lex_numeric() {
        let template = "{% url 5 %}";
        let parts = TagParts { at: (7, 1) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let name = TagElementToken {
            at: (7, 1),
            kind: TagElementKind::Numeric,
        };
        assert_eq!(tokens, vec![Ok(name)]);
    }

    #[test]
    fn test_lex_multiple_tokens() {
        let template = "{% url 'home' next %}";
        let parts = TagParts { at: (7, 11) };
        let lexer = TagElementLexer::new(template.into(), parts);
        let tokens: Vec<_> = lexer.collect();
        let home = TagElementToken {
            at: (7, 6),
            kind: TagElementKind::Text,
        };
        let next = TagElementToken {
            at: (14, 4),
            kind: TagElementKind::Variable,
        };
        assert_eq!(tokens, vec![Ok(home), Ok(next)]);
    }

    #[test]
    fn test_lex_incomplete_kwarg() {
        let template = "{% url name= %}";
        let parts = TagParts { at: (7, 5) };
        let mut lexer = TagElementLexer::new(template.into(), parts);
        let error = lexer.next().unwrap().unwrap_err();
        assert_eq!(error, LexerError::InvalidRemainder { at: (11, 1).into() });
    }

    #[test]
    fn test_lex_incomplete_kwarg_args() {
        let template = "{% url name= foo %}";
        let parts = TagParts { at: (7, 9) };
        let mut lexer = TagElementLexer::new(template.into(), parts);
        let error = lexer.next().unwrap().unwrap_err();
        assert_eq!(error, LexerError::InvalidRemainder { at: (11, 1).into() });
    }

    #[test]
    fn test_lex_invalid_remainder() {
        let template = "{% url 'foo'remainder %}";
        let parts = TagParts { at: (7, 14) };
        let mut lexer = TagElementLexer::new(template.into(), parts);
        let error = lexer.next().unwrap().unwrap_err();
        assert_eq!(error, LexerError::InvalidRemainder { at: (12, 9).into() });
    }
}
