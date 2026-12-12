use crate::python_compat::trim;
use crate::types::{At, TemplateString};
use crate::{DelimitedToken, END_TAG_LEN, START_TAG_LEN};

enum EndTag {
    Variable,
    Tag,
    Comment,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TokenKind {
    Text,
    Variable,
    Tag,
    Comment,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub at: At,
}

impl Token {
    fn text(at: At) -> Self {
        Self {
            at,
            kind: TokenKind::Text,
        }
    }

    fn variable(at: At) -> Self {
        Self {
            at,
            kind: TokenKind::Variable,
        }
    }

    fn tag(at: At) -> Self {
        Self {
            at,
            kind: TokenKind::Tag,
        }
    }

    fn comment(at: At) -> Self {
        Self {
            at,
            kind: TokenKind::Comment,
        }
    }
}

impl DelimitedToken for Token {
    fn trimmed_at(&self) -> At {
        if matches!(self.kind, TokenKind::Text) {
            self.at
        } else {
            let (start, len) = self.at;
            let start = start + START_TAG_LEN;
            let len = len - START_TAG_LEN - END_TAG_LEN;
            (start, len)
        }
    }
}

impl<'t> Token {
    pub fn content(&self, template: TemplateString<'t>) -> &'t str {
        template.content(self.trimmed_at())
    }
}

pub struct Lexer<'t> {
    template: TemplateString<'t>,
    rest: &'t str,
    offset: usize,
    verbatim: Option<&'t str>,
}

impl<'t> Lexer<'t> {
    pub fn new(template: TemplateString<'t>) -> Self {
        Self {
            template,
            rest: template.0,
            offset: 0,
            verbatim: None,
        }
    }

    fn lex_text(&mut self, skip: usize) -> Token {
        let rest = &self.rest[skip..];
        let next_tag = rest.find("{%");
        let next_variable = rest.find("{{");
        let next_comment = rest.find("{#");
        let next = [next_tag, next_variable, next_comment]
            .iter()
            .filter_map(|n| *n)
            .min();
        let len = next.map_or(self.rest.len(), |n| skip + n);
        self.rest = &self.rest[len..];
        let at = (self.offset, len);
        self.offset += len;
        Token::text(at)
    }

    fn lex_tag(&mut self, end_tag: EndTag) -> Token {
        let end_str = match end_tag {
            EndTag::Variable => "}}",
            EndTag::Tag => "%}",
            EndTag::Comment => "#}",
        };
        // This can be removed if https://code.djangoproject.com/ticket/35899 lands
        let line = self
            .rest
            .split_once('\n')
            .map_or(self.rest, |(line, _)| line);
        let Some(n) = line[START_TAG_LEN..].find(end_str) else {
            // Not closed on this line: treat the `{` as text and retry from the next character.
            return self.lex_text(1);
        };
        let len = START_TAG_LEN + n + end_str.len();
        self.rest = &self.rest[len..];

        let at = (self.offset, len);
        self.offset += len;
        match end_tag {
            EndTag::Variable => Token::variable(at),
            EndTag::Tag => Token::tag(at),
            EndTag::Comment => Token::comment(at),
        }
    }

    fn lex_token(&mut self) -> Token {
        match self.rest.get(..START_TAG_LEN) {
            Some("{{") => self.lex_tag(EndTag::Variable),
            Some("{%") => self.lex_tag(EndTag::Tag),
            Some("{#") => self.lex_tag(EndTag::Comment),
            _ => self.lex_text(0),
        }
    }

    fn lex_verbatim(&mut self, verbatim: &'t str) -> Token {
        let token = self.lex_token();
        if token.kind == TokenKind::Tag
            && trim(token.content(self.template)).strip_prefix("end") == Some(verbatim)
        {
            self.verbatim = None;
            return token;
        }
        Token::text(token.at)
    }
}

impl Iterator for Lexer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        Some(match self.verbatim {
            None => {
                let token = self.lex_token();
                if token.kind == TokenKind::Tag {
                    let verbatim = trim(token.content(self.template));
                    if verbatim == "verbatim" || verbatim.starts_with("verbatim ") {
                        self.verbatim = Some(verbatim);
                    }
                }
                token
            }
            Some(verbatim) => self.lex_verbatim(verbatim),
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_trimmed_at_doesnt_panic() {
        assert_eq!(Token::text((34, 1)).trimmed_at(), (34, 1));
        assert_eq!(Token::text((34, 20)).trimmed_at(), (34, 20));
        assert_eq!(Token::tag((34, 5)).trimmed_at(), (36, 1));
        assert_eq!(Token::variable((34, 5)).trimmed_at(), (36, 1));
        assert_eq!(Token::comment((34, 5)).trimmed_at(), (36, 1));
    }
}
