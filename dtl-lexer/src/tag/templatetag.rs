use crate::common::LexerError;
use crate::tag::TagParts;
use crate::tag::common::{TagElementLexer, TagElementTokenType};
use crate::types::TemplateString;
use miette::{Diagnostic, SourceSpan};
use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateTag {
    OpenBlock,
    CloseBlock,
    OpenVariable,
    CloseVariable,
    OpenBrace,
    CloseBrace,
    OpenComment,
    CloseComment,
}

impl TemplateTag {
    pub fn output(&self) -> &'static str {
        match self {
            Self::OpenBlock => "{%",
            Self::CloseBlock => "%}",
            Self::OpenVariable => "{{",
            Self::CloseVariable => "}}",
            Self::OpenBrace => "{",
            Self::CloseBrace => "}",
            Self::OpenComment => "{#",
            Self::CloseComment => "#}",
        }
    }
}

pub fn lex_templatetag(
    template: TemplateString<'_>,
    parts: TagParts,
) -> Result<TemplateTag, TemplateTagError> {
    let mut lexer = TagElementLexer::new(template, parts.clone());

    let Some(token) = lexer.next().transpose()? else {
        return Err(TemplateTagError::MissingArgument {
            at: parts.at.into(),
        });
    };

    let content = template.content(token.at);

    if token.token_type != TagElementTokenType::Variable {
        return Err(TemplateTagError::InvalidArgument {
            argument: content.to_string(),
            at: token.at.into(),
        });
    }

    let tag_type = match content {
        "openblock" => TemplateTag::OpenBlock,
        "closeblock" => TemplateTag::CloseBlock,
        "openvariable" => TemplateTag::OpenVariable,
        "closevariable" => TemplateTag::CloseVariable,
        "openbrace" => TemplateTag::OpenBrace,
        "closebrace" => TemplateTag::CloseBrace,
        "opencomment" => TemplateTag::OpenComment,
        "closecomment" => TemplateTag::CloseComment,
        _ => {
            return Err(TemplateTagError::InvalidArgument {
                argument: content.to_string(),
                at: token.at.into(),
            });
        }
    };

    if let Some(token) = lexer.next().transpose()? {
        return Err(TemplateTagError::ExtraArgument {
            at: token.at.into(),
        });
    }

    Ok(tag_type)
}

#[derive(Debug, Diagnostic, Error, PartialEq, Eq)]
pub enum TemplateTagError {
    #[error(transparent)]
    #[diagnostic(transparent)]
    LexerError(#[from] LexerError),

    #[error("'templatetag' statement takes one argument")]
    MissingArgument {
        #[label("missing argument")]
        at: SourceSpan,
    },

    #[error("Invalid templatetag argument: '{argument}'")]
    #[diagnostic(help(
        "Must be one of: openblock, closeblock, openvariable, closevariable, openbrace, closebrace, opencomment, closecomment"
    ))]
    InvalidArgument {
        argument: String,
        #[label("invalid argument")]
        at: SourceSpan,
    },

    #[error("'templatetag' statement takes one argument")]
    ExtraArgument {
        #[label("extra argument")]
        at: SourceSpan,
    },
}
