use miette::{Diagnostic, SourceSpan};
use thiserror::Error;

use crate::common::text_content_at;
use crate::tag::TagParts;
use crate::tag::common::TagElementKind;
use crate::tag::kwarg::{TagElementKwargLexer, TagElementKwargLexerError, TagElementKwargToken};
use crate::types::{At, TemplateString};

#[derive(Debug, PartialEq, Eq)]
pub enum IncludeTemplateKind {
    Text,
    Variable,
}

#[derive(Debug, PartialEq, Eq)]
pub struct IncludeTemplateToken {
    pub at: At,
    pub kind: IncludeTemplateKind,
}

impl IncludeTemplateToken {
    pub fn content_at(&self) -> At {
        match self.kind {
            IncludeTemplateKind::Variable => self.at,
            IncludeTemplateKind::Text => text_content_at(self.at),
        }
    }
}

pub enum IncludeWithToken {
    None,
    With(At),
    Only(At),
}

pub enum IncludeToken {
    Only(At),
    Kwarg {
        kwarg_at: At,
        token: TagElementKwargToken,
    },
}

#[derive(Error, Debug, Diagnostic, PartialEq, Eq)]
pub enum IncludeLexerError {
    #[error(transparent)]
    #[diagnostic(transparent)]
    TagElementKwargLexerError(#[from] TagElementKwargLexerError),
    #[error("Included template name must be a string or iterable of strings.")]
    InvalidTemplateName {
        #[label("invalid template name")]
        at: SourceSpan,
    },
    #[error("Included template name cannot be a translatable string.")]
    TranslatedTemplateName {
        #[label("invalid template name")]
        at: SourceSpan,
    },
    #[error("Unexpected argument")]
    #[diagnostic(help("{help}"))]
    UnexpectedArgument {
        #[label("here")]
        at: SourceSpan,
        help: &'static str,
    },
    #[error("Unexpected keyword argument")]
    UnexpectedKeywordArgument {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Expected a keyword argument")]
    UnexpectedPositionalArgument {
        #[label("here")]
        at: SourceSpan,
    },
}

pub struct IncludeLexer<'t> {
    lexer: TagElementKwargLexer<'t>,
    template: TemplateString<'t>,
}

impl<'t> IncludeLexer<'t> {
    pub fn new(template: TemplateString<'t>, parts: TagParts) -> Self {
        Self {
            lexer: TagElementKwargLexer::new(template, parts),
            template,
        }
    }

    pub fn lex_template(&mut self) -> Result<Option<IncludeTemplateToken>, IncludeLexerError> {
        let token = match self.lexer.next() {
            Some(token) => token?,
            None => return Ok(None),
        };
        match token.kwarg {
            Some(kwarg_at) => Err(IncludeLexerError::UnexpectedKeywordArgument {
                at: kwarg_at.into(),
            }),
            None => {
                let kind = match token.kind {
                    TagElementKind::Text => IncludeTemplateKind::Text,
                    TagElementKind::Variable => IncludeTemplateKind::Variable,
                    TagElementKind::Numeric => {
                        return Err(IncludeLexerError::InvalidTemplateName {
                            at: token.at.into(),
                        });
                    }
                    TagElementKind::TranslatedText => {
                        return Err(IncludeLexerError::TranslatedTemplateName {
                            at: token.at.into(),
                        });
                    }
                };
                Ok(Some(IncludeTemplateToken { at: token.at, kind }))
            }
        }
    }

    fn next_kwarg(&mut self) -> Option<Result<TagElementKwargToken, IncludeLexerError>> {
        match self.lexer.next() {
            None => None,
            Some(Ok(token)) => Some(Ok(token)),
            Some(Err(error)) => Some(Err(error.into())),
        }
    }

    fn lex_only(&mut self, at: At) -> Result<IncludeToken, IncludeLexerError> {
        match self.lexer.next() {
            None => Ok(IncludeToken::Only(at)),
            Some(token) => Err(IncludeLexerError::UnexpectedArgument {
                at: token?.all_at().into(),
                help: "Try moving the argument before the 'only' option",
            }),
        }
    }

    pub fn lex_with_or_only(&mut self) -> Result<IncludeWithToken, IncludeLexerError> {
        const HELP: &str = "Try adding the 'with' keyword before the argument.";
        let token = match self.next_kwarg() {
            None => return Ok(IncludeWithToken::None),
            Some(result) => result?,
        };
        match token {
            TagElementKwargToken {
                at,
                kind: TagElementKind::Variable,
                kwarg: None,
            } => match self.template.content(at) {
                "with" => Ok(IncludeWithToken::With(at)),
                "only" => Ok(IncludeWithToken::Only(at)),
                _ => Err(IncludeLexerError::UnexpectedArgument {
                    at: at.into(),
                    help: HELP,
                }),
            },
            token => Err(IncludeLexerError::UnexpectedArgument {
                at: token.all_at().into(),
                help: HELP,
            }),
        }
    }
}

impl Iterator for IncludeLexer<'_> {
    type Item = Result<IncludeToken, IncludeLexerError>;

    fn next(&mut self) -> Option<Self::Item> {
        let token = match self.next_kwarg()? {
            Ok(token) => token,
            Err(error) => {
                return Some(Err(error));
            }
        };
        Some(match token.kwarg {
            Some(kwarg_at) => Ok(IncludeToken::Kwarg { kwarg_at, token }),
            None => {
                if token.kind == TagElementKind::Variable
                    && self.template.content(token.at) == "only"
                {
                    self.lex_only(token.at)
                } else {
                    Err(IncludeLexerError::UnexpectedPositionalArgument {
                        at: token.at.into(),
                    })
                }
            }
        })
    }
}
