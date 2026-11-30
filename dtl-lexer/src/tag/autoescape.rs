use miette::{Diagnostic, SourceSpan};
use thiserror::Error;

use crate::python_compat::is_whitespace;
use crate::tag::TagParts;
use crate::types::{At, TemplateString};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoescapeEnabled {
    On,
    Off,
}

impl From<&AutoescapeEnabled> for bool {
    fn from(enabled: &AutoescapeEnabled) -> Self {
        match enabled {
            AutoescapeEnabled::On => true,
            AutoescapeEnabled::Off => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct AutoescapeToken {
    pub at: At,
    pub enabled: AutoescapeEnabled,
}

#[derive(Error, Debug, Diagnostic, PartialEq, Eq)]
pub enum AutoescapeError {
    #[error("'autoescape' argument should be 'on' or 'off'.")]
    InvalidArgument {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("'autoescape' tag missing an 'on' or 'off' argument.")]
    MissingArgument {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("'autoescape' tag requires exactly one argument.")]
    UnexpectedArgument {
        #[label("here")]
        at: SourceSpan,
    },
}

pub fn lex_autoescape_argument(
    template: TemplateString<'_>,
    parts: TagParts,
) -> Result<AutoescapeToken, AutoescapeError> {
    let content = template.content(parts.at);
    let at = parts.at;
    match content {
        "off" => Ok(AutoescapeToken {
            at,
            enabled: AutoescapeEnabled::Off,
        }),
        "on" => Ok(AutoescapeToken {
            at,
            enabled: AutoescapeEnabled::On,
        }),
        "" => Err(AutoescapeError::MissingArgument { at: at.into() }),
        _ => match content.find(is_whitespace) {
            None => Err(AutoescapeError::InvalidArgument { at: at.into() }),
            Some(_) => Err(AutoescapeError::UnexpectedArgument { at: at.into() }),
        },
    }
}
