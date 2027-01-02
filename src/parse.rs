use dtl_lexer::DelimitedToken;
use num_traits::Zero;
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::iter::Peekable;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use either::Either;
use miette::{Diagnostic, SourceSpan};
use num_bigint::BigInt;
use pyo3::intern;
use pyo3::prelude::*;
use thiserror::Error;

use crate::filters::AddFilter;
use crate::filters::AddSlashesFilter;
use crate::filters::CapfirstFilter;
use crate::filters::CenterFilter;
use crate::filters::CutFilter;
use crate::filters::DateFilter;
use crate::filters::DefaultFilter;
use crate::filters::DefaultIfNoneFilter;
use crate::filters::DivisibleByFilter;
use crate::filters::EscapeFilter;
use crate::filters::EscapejsFilter;
use crate::filters::ExternalFilter;
use crate::filters::FilterType;
use crate::filters::ForceEscapeFilter;
use crate::filters::LastFilter;
use crate::filters::LengthFilter;
use crate::filters::LowerFilter;
use crate::filters::SafeFilter;
use crate::filters::SlugifyFilter;
use crate::filters::TitleFilter;
use crate::filters::UpperFilter;
use crate::filters::WordcountFilter;
use crate::filters::WordwrapFilter;
use crate::filters::YesnoFilter;
use dtl_lexer::common::{LexerError, get_all_at, text_content_at, translated_text_content_at};
use dtl_lexer::core::{Lexer, TokenKind};
use dtl_lexer::python_compat;
use dtl_lexer::tag::autoescape::{AutoescapeEnabled, AutoescapeError, lex_autoescape_argument};
use dtl_lexer::tag::block::{BlockKind, BlockLexerError, lex_block};
use dtl_lexer::tag::common::{TagElementKind, TagElementLexer, TagElementToken};
use dtl_lexer::tag::forloop::{ForKind, ForLexer, ForLexerError, ForLexerInError};
use dtl_lexer::tag::ifcondition::{
    IfConditionAtom, IfConditionKind, IfConditionLexer, IfConditionOperator,
};
use dtl_lexer::tag::include::{
    IncludeLexer, IncludeLexerError, IncludeTemplateKind, IncludeTemplateToken, IncludeToken,
    IncludeWithToken,
};
use dtl_lexer::tag::kwarg::{
    TagElementKwargLexer, TagElementKwargLexerError, TagElementKwargToken,
};
use dtl_lexer::tag::load::{LoadLexer, LoadToken};
use dtl_lexer::tag::lorem::{LoremError, LoremKind, LoremLexer, LoremMethod};
use dtl_lexer::tag::now::{NowError, NowLexer};
use dtl_lexer::tag::templatetag::{TemplateTag, TemplateTagError, lex_templatetag};
use dtl_lexer::tag::{TagLexerError, TagParts, lex_tag};
use dtl_lexer::types::{At, TemplateString};
use dtl_lexer::variable::{
    Argument as ArgumentToken, VariableKind, VariableLexerError, lex_variable_or_filter,
};
use dtl_lexer::{START_TAG_LEN, TemplateContent};

use crate::loaders::Origin;
use crate::path::{RelativePathError, construct_relative_path};
use crate::template::django_rusty_templates::Engine;
use crate::types::Argument;
use crate::types::ArgumentType;
use crate::types::ForVariable;
use crate::types::ForVariableName;
use crate::types::Text;
use crate::types::TranslatedText;
use crate::types::Variable;

// Assign each compiled cycle node a unique ID so its current position can be
// stored per render in Context without interfering with other cycle nodes.
static NEXT_CYCLE_ID: AtomicUsize = AtomicUsize::new(0);

trait Parse<R> {
    fn parse(&self, parser: &Parser) -> Result<R, ParseError>;
}

pub trait GetBlocks {
    fn get_blocks(&self) -> Box<dyn Iterator<Item = &Block> + '_>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Lorem {
    pub count: TagElement,
    pub method: LoremMethod,
    pub common: bool,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Comment;

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct CsrfToken;

impl Parse<Argument> for ArgumentToken {
    fn parse(&self, parser: &Parser) -> Result<Argument, ParseError> {
        Ok(match *self {
            Self::Variable(at) => Argument {
                at,
                argument_type: ArgumentType::Variable(parser.parse_variable(at)?),
            },
            Self::Text(at) => Argument {
                at,
                argument_type: ArgumentType::Text(Text::new(self.content_at())),
            },
            Self::TranslatedText(at) => Argument {
                at,
                argument_type: ArgumentType::TranslatedText(TranslatedText::new(self.content_at())),
            },
            Self::Numeric(at) => {
                let content = parser.template.content(at);
                let argument_type = match content.parse::<BigInt>() {
                    Ok(n) => ArgumentType::Int(n),
                    Err(_) => match content.parse::<f64>() {
                        Ok(f) => ArgumentType::Float(f),
                        Err(_) => return Err(ParseError::InvalidNumber { at: at.into() }),
                    },
                };
                Argument { at, argument_type }
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TagElement {
    Int(BigInt),
    Float(f64),
    Text(Text),
    TranslatedText(Text),
    Variable(Variable),
    Filter(Box<Filter>),
}

fn unexpected_argument(filter: &'static str, right: Argument) -> ParseError {
    ParseError::UnexpectedArgument {
        filter,
        at: right.at.into(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub at: At,
    pub all_at: At,
    pub left: TagElement,
    pub filter: FilterType,
}

impl Filter {
    #[allow(clippy::too_many_lines)]
    pub fn new(
        parser: &Parser,
        at: At,
        all_at: At,
        left: TagElement,
        right: Option<Argument>,
    ) -> Result<Self, ParseError> {
        let filter = match parser.template.content(at) {
            "add" => match right {
                Some(right) => FilterType::Add(AddFilter::new(right)),
                None => return Err(ParseError::MissingArgument { at: at.into() }),
            },
            "addslashes" => match right {
                Some(right) => return Err(unexpected_argument("addslashes", right)),
                None => FilterType::AddSlashes(AddSlashesFilter),
            },
            "capfirst" => match right {
                Some(right) => return Err(unexpected_argument("capfirst", right)),
                None => FilterType::Capfirst(CapfirstFilter),
            },
            "center" => match right {
                Some(right) => FilterType::Center(CenterFilter::new(right)),
                None => return Err(ParseError::MissingArgument { at: at.into() }),
            },
            "cut" => match right {
                Some(right) => FilterType::Cut(CutFilter::new(right)),
                None => return Err(ParseError::MissingArgument { at: at.into() }),
            },
            "default" => match right {
                Some(right) => FilterType::Default(DefaultFilter::new(right, at)),
                None => return Err(ParseError::MissingArgument { at: at.into() }),
            },
            "default_if_none" => match right {
                Some(right) => FilterType::DefaultIfNone(DefaultIfNoneFilter::new(right)),
                None => return Err(ParseError::MissingArgument { at: at.into() }),
            },
            "divisibleby" => match right {
                Some(right) => {
                    if let ArgumentType::Int(ref n) = right.argument_type
                        && n.is_zero()
                    {
                        return Err(ParseError::DivisibleByZero {
                            at: right.at.into(),
                        });
                    }
                    FilterType::DivisibleBy(DivisibleByFilter::new(at, right))
                }
                None => return Err(ParseError::MissingArgument { at: at.into() }),
            },
            "date" => FilterType::Date(DateFilter::new(right, at)),
            "escape" => match right {
                Some(right) => return Err(unexpected_argument("escape", right)),
                None => FilterType::Escape(EscapeFilter),
            },
            "escapejs" => match right {
                Some(right) => return Err(unexpected_argument("escapejs", right)),
                None => FilterType::Escapejs(EscapejsFilter),
            },
            "force_escape" => match right {
                Some(right) => return Err(unexpected_argument("force_escape", right)),
                None => FilterType::ForceEscape(ForceEscapeFilter),
            },
            "last" => match right {
                Some(right) => return Err(unexpected_argument("last", right)),
                None => FilterType::Last(LastFilter::new(at)),
            },
            "lower" => match right {
                Some(right) => return Err(unexpected_argument("lower", right)),
                None => FilterType::Lower(LowerFilter),
            },
            "length" => match right {
                Some(right) => return Err(unexpected_argument("length", right)),
                None => FilterType::Length(LengthFilter),
            },
            "safe" => match right {
                Some(right) => return Err(unexpected_argument("safe", right)),
                None => FilterType::Safe(SafeFilter),
            },
            "slugify" => match right {
                Some(right) => return Err(unexpected_argument("slugify", right)),
                None => FilterType::Slugify(SlugifyFilter),
            },
            "title" => match right {
                Some(right) => return Err(unexpected_argument("title", right)),
                None => FilterType::Title(TitleFilter),
            },
            "upper" => match right {
                Some(right) => return Err(unexpected_argument("upper", right)),
                None => FilterType::Upper(UpperFilter),
            },
            "wordcount" => match right {
                Some(right) => return Err(unexpected_argument("wordcount", right)),
                None => FilterType::Wordcount(WordcountFilter),
            },
            "wordwrap" => match right {
                Some(right) => FilterType::Wordwrap(WordwrapFilter::new(right)),
                None => return Err(ParseError::MissingArgument { at: at.into() }),
            },
            "yesno" => FilterType::Yesno(YesnoFilter::new(at, right)),
            external => {
                let external = match parser.external_filters.get(external) {
                    Some(external) => external.clone().unbind(),
                    None => {
                        return Err(ParseError::InvalidFilter {
                            at: at.into(),
                            filter: external.to_string(),
                        });
                    }
                };
                FilterType::External(ExternalFilter::new(external, right, at))
            }
        };
        Ok(Self {
            at,
            all_at,
            left,
            filter,
        })
    }
}

fn parse_numeric(content: &str, at: At) -> Result<TagElement, ParseError> {
    match content.parse::<BigInt>() {
        Ok(n) => Ok(TagElement::Int(n)),
        Err(_) => match content.parse::<f64>() {
            Ok(f) => Ok(TagElement::Float(f)),
            Err(_) => Err(ParseError::InvalidNumber { at: at.into() }),
        },
    }
}

impl Parse<TagElement> for TagElementToken {
    fn parse(&self, parser: &Parser) -> Result<TagElement, ParseError> {
        let content_at = self.content_at();
        let (start, _len) = content_at;
        let content = parser.template.content(content_at);
        match self.kind {
            TagElementKind::Numeric => parse_numeric(content, self.at),
            TagElementKind::Text => Ok(TagElement::Text(Text::new(content_at))),
            TagElementKind::TranslatedText => Ok(TagElement::TranslatedText(Text::new(content_at))),
            TagElementKind::Variable => parser.parse_variable_or_filter(content, content_at, start),
        }
    }
}

impl Parse<TagElement> for TagElementKwargToken {
    fn parse(&self, parser: &Parser) -> Result<TagElement, ParseError> {
        let content_at = self.content_at();
        let (start, _len) = content_at;
        let content = parser.template.content(content_at);
        match self.kind {
            TagElementKind::Numeric => parse_numeric(content, self.at),
            TagElementKind::Text => Ok(TagElement::Text(Text::new(content_at))),
            TagElementKind::TranslatedText => Ok(TagElement::TranslatedText(Text::new(content_at))),
            TagElementKind::Variable => parser.parse_variable_or_filter(content, content_at, start),
        }
    }
}

/// Extracts "as variable" from the end of the tokens list (and truncates it).
///
/// This will return:
/// - `Ok(Some(variable_name))` if found and valid
/// - `Ok(None)` if "as" not found
/// - `ParseError` if as is not at the end or missing a variable
fn extract_as_variable(
    tokens: &mut Vec<TagElementKwargToken>,
    template: &TemplateString<'_>,
) -> Result<Option<String>, ParseError> {
    let len = tokens.len();
    if len < 1 {
        return Ok(None);
    }
    for (idx, token) in tokens.iter().rev().enumerate() {
        if template.content(token.at) == "as" {
            return match idx {
                0 => {
                    // Last token is "as". Check if the previous token is also "as",
                    // making this a valid "as <variable>" binding where variable is "as".
                    if len >= 2 && template.content(tokens[len - 2].at) == "as" {
                        tokens.truncate(len - 2);
                        Ok(Some("as".to_string()))
                    } else {
                        Err(ParseError::MissingVariableAfterAs {
                            at: token.at.into(),
                        })
                    }
                }
                1 => {
                    let variable = template.content(tokens[len - 1].at).to_string();
                    tokens.truncate(len - 2);
                    Ok(Some(variable))
                }
                _ => {
                    let asvar = tokens[len - idx].at;
                    let next = tokens[len - idx + 1].at;
                    let last = tokens[len - 1].at;
                    Err(ParseError::UnexpectedTokensAfterAsVariable {
                        at: get_all_at(next, last).into(),
                        var_name: template.content(asvar).to_string(),
                    })
                }
            };
        }
    }
    Ok(None)
}

fn parse_include_template_token(
    token: IncludeTemplateToken,
    parser: &Parser,
) -> Result<IncludeTemplateName, ParseError> {
    let content_at = token.content_at();
    let (start, _len) = content_at;
    let content = parser.template.content(content_at);
    Ok(match token.kind {
        IncludeTemplateKind::Text => IncludeTemplateName::Text(Text::new(content_at)),
        IncludeTemplateKind::Variable => IncludeTemplateName::Variable(
            parser.parse_variable_or_filter(content, content_at, start)?,
        ),
    })
}

fn parse_extends_template_token(
    token: TagElementToken,
    parser: &Parser,
) -> Result<IncludeTemplateName, ParseError> {
    let content_at = token.content_at();
    let (start, _len) = content_at;
    let content = parser.template.content(content_at);
    Ok(match token.kind {
        TagElementKind::Text => IncludeTemplateName::Text(Text::new(content_at)),
        TagElementKind::Variable => IncludeTemplateName::Variable(
            parser.parse_variable_or_filter(content, content_at, start)?,
        ),
        TagElementKind::Numeric => {
            return Err(ParseError::InvalidTemplateName {
                at: content_at.into(),
            });
        }
        TagElementKind::TranslatedText => std::todo!(),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Url {
    pub at: At,
    pub view_name: TagElement,
    pub args: Vec<TagElement>,
    pub kwargs: Vec<(String, TagElement)>,
    pub asvar: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IfCondition {
    Variable(TagElement),
    And(Box<(Self, Self)>),
    Or(Box<(Self, Self)>),
    Not(Box<Self>),
    Equal(Box<(Self, Self)>),
    NotEqual(Box<(Self, Self)>),
    LessThan(Box<(Self, Self)>),
    GreaterThan(Box<(Self, Self)>),
    LessThanEqual(Box<(Self, Self)>),
    GreaterThanEqual(Box<(Self, Self)>),
    In(Box<(Self, Self)>),
    NotIn(Box<(Self, Self)>),
    Is(Box<(Self, Self)>),
    IsNot(Box<(Self, Self)>),
}

fn parse_if_condition(
    parser: &mut Parser,
    parts: TagParts,
    at: At,
) -> Result<IfCondition, ParseError> {
    let mut lexer = IfConditionLexer::new(parser.template, parts).peekable();
    if lexer.peek().is_none() {
        return Err(ParseError::MissingBooleanExpression { at: at.into() });
    }
    parse_if_binding_power(parser, &mut lexer, 0, at)
}

fn parse_if_binding_power(
    parser: &mut Parser,
    lexer: &mut Peekable<IfConditionLexer>,
    min_binding_power: u8,
    at: At,
) -> Result<IfCondition, ParseError> {
    let Some(token) = lexer.next().transpose()? else {
        return Err(ParseError::UnexpectedEndExpression { at: at.into() });
    };
    let content = token.content(parser.template);
    let token_at = token.content_at();
    let mut lhs = match token.kind {
        IfConditionKind::Atom(IfConditionAtom::Numeric) => {
            IfCondition::Variable(parse_numeric(content, token_at)?)
        }
        IfConditionKind::Atom(IfConditionAtom::Text) => {
            IfCondition::Variable(TagElement::Text(Text::new(token_at)))
        }
        IfConditionKind::Atom(IfConditionAtom::TranslatedText) => {
            IfCondition::Variable(TagElement::TranslatedText(Text::new(token_at)))
        }
        IfConditionKind::Atom(IfConditionAtom::Variable) => {
            IfCondition::Variable(parser.parse_variable_or_filter(content, token_at, token.at.0)?)
        }
        IfConditionKind::Not => {
            let if_condition = parse_if_binding_power(parser, lexer, NOT_BINDING_POWER, token_at)?;
            IfCondition::Not(Box::new(if_condition))
        }
        _ => {
            return Err(ParseError::InvalidIfPosition {
                at: token.at.into(),
                token: content.to_string(),
            });
        }
    };

    loop {
        let token = match lexer.peek() {
            None => break,
            Some(Err(e)) => return Err(e.clone().into()),
            Some(Ok(token)) => token,
        };
        let operator = match &token.kind {
            IfConditionKind::Atom(_) | IfConditionKind::Not => {
                return Err(ParseError::UnusedExpression {
                    at: token.at.into(),
                    expression: parser.template.content(token.at).to_string(),
                });
            }
            IfConditionKind::Operator(operator) => *operator,
        };
        let binding_power = operator.binding_power();
        if binding_power <= min_binding_power {
            break;
        }

        // We can get the next token properly now, since we have the right binding
        // power and don't need to `break`.
        let token = lexer
            .next()
            .expect("already `break`ed in match peek()")
            .expect("already `return Err` in match peek()");
        let rhs = parse_if_binding_power(parser, lexer, binding_power, token.at)?;

        lhs = operator.build_condition(lhs, rhs);
    }

    Ok(lhs)
}

const NOT_BINDING_POWER: u8 = 8;

trait IfConditionOperatorMethods {
    fn binding_power(&self) -> u8;
    fn build_condition(&self, lhs: IfCondition, rhs: IfCondition) -> IfCondition;
}

impl IfConditionOperatorMethods for IfConditionOperator {
    fn binding_power(&self) -> u8 {
        match self {
            Self::Or => 6,
            Self::And => 7,
            Self::In | Self::NotIn => 9,
            Self::Is
            | Self::IsNot
            | Self::Equal
            | Self::NotEqual
            | Self::GreaterThan
            | Self::GreaterThanEqual
            | Self::LessThan
            | Self::LessThanEqual => 10,
        }
    }

    fn build_condition(&self, lhs: IfCondition, rhs: IfCondition) -> IfCondition {
        let inner = Box::new((lhs, rhs));
        match self {
            Self::And => IfCondition::And(inner),
            Self::Or => IfCondition::Or(inner),
            Self::In => IfCondition::In(inner),
            Self::NotIn => IfCondition::NotIn(inner),
            Self::Is => IfCondition::Is(inner),
            Self::IsNot => IfCondition::IsNot(inner),
            Self::Equal => IfCondition::Equal(inner),
            Self::NotEqual => IfCondition::NotEqual(inner),
            Self::GreaterThan => IfCondition::GreaterThan(inner),
            Self::GreaterThanEqual => IfCondition::GreaterThanEqual(inner),
            Self::LessThan => IfCondition::LessThan(inner),
            Self::LessThanEqual => IfCondition::LessThanEqual(inner),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ForIterable {
    pub iterable: TagElement,
    pub at: At,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForNames {
    pub names: Vec<String>,
    pub at: At,
}

fn parse_for_loop(
    parser: &mut Parser,
    parts: TagParts,
    at: At,
) -> Result<(ForIterable, ForNames, bool), ParseError> {
    let mut lexer = ForLexer::new(parser.template, parts);
    let mut variable_names = Vec::new();
    while let Some(token) = lexer.lex_variable_name() {
        variable_names.push(token?);
    }
    if variable_names.is_empty() {
        return Err(ForParseError::MissingVariableNames { at: at.into() }.into());
    }
    let variables_start = variable_names[0].at.0;
    let last = variable_names
        .last()
        .expect("Variables has at least one element");
    let variables_at = (variables_start, last.at.0 - variables_start + last.at.1);

    if let Err(error) = lexer.lex_in() {
        if last.content(parser.template) != "in" {
            return Err(error.into());
        }
        let len = variable_names.len();
        match error {
            ForLexerInError::MissingComma { .. } if len >= 2 => {
                let previous = &variable_names[len - 2];
                let at = previous.at.into();
                return Err(ForParseError::MissingVariable { at }.into());
            }
            _ => {
                let at = last.at.into();
                return Err(ForParseError::MissingVariableBeforeIn { at }.into());
            }
        }
    }

    let expression_token = lexer.lex_expression()?;
    let reversed = lexer.lex_reversed()?;
    let variable_names = variable_names
        .iter()
        .map(|token| token.content(parser.template).to_string())
        .collect();
    let expression_content = expression_token.content(parser.template);
    let expression = match expression_token.kind {
        ForKind::Numeric => {
            return Err(ParseError::NotIterable {
                literal: expression_content.to_string(),
                at: expression_token.at.into(),
            });
        }
        ForKind::Text => TagElement::Text(Text::new(text_content_at(expression_token.at))),
        ForKind::TranslatedText => {
            TagElement::TranslatedText(Text::new(translated_text_content_at(expression_token.at)))
        }
        ForKind::Variable => parser.parse_variable_or_filter(
            expression_content,
            expression_token.at,
            expression_token.at.0,
        )?,
    };
    Ok((
        ForIterable {
            iterable: expression,
            at: expression_token.at,
        },
        ForNames {
            names: variable_names,
            at: variables_at,
        },
        reversed,
    ))
}

#[derive(Clone, Debug, PartialEq)]
pub struct For {
    pub iterable: ForIterable,
    pub variables: ForNames,
    pub reversed: bool,
    pub body: Vec<Node>,
    pub empty: Option<Vec<Node>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelativePath {
    pub at: At,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IncludeTemplateName {
    Text(Text),
    Variable(TagElement),
    Relative(RelativePath),
}

#[derive(Clone, Debug)]
pub struct Include {
    pub template_name: IncludeTemplateName,
    pub origin: Option<String>,
    pub engine: Arc<Engine>,
    pub only: bool,
    pub kwargs: Vec<(At, TagElement)>,
    pub forloop: bool,
}

impl PartialEq for Include {
    fn eq(&self, other: &Self) -> bool {
        // We use `Arc::ptr_eq` here to avoid needing the `py` token for true
        // equality comparison between two `Py` smart pointers.
        //
        // We only use `eq` in tests, so this concession is acceptable here.
        self.only == other.only
            && self.forloop == other.forloop
            && self.origin == other.origin
            && self.template_name.eq(&other.template_name)
            && self.kwargs == other.kwargs
            && Arc::ptr_eq(&self.engine, &other.engine)
    }
}

#[derive(Clone, Debug)]
pub struct Extends {
    pub template_name: IncludeTemplateName,
    pub origin: Option<Origin>,
    pub engine: Arc<Engine>,
    pub blocks: HashMap<String, Block>,
}

impl PartialEq for Extends {
    fn eq(&self, other: &Self) -> bool {
        // We use `Arc::ptr_eq` here to avoid needing the `py` token for true
        // equality comparison between two `Py` smart pointers.
        //
        // We only use `eq` in tests, so this concession is acceptable here.
        self.origin == other.origin
            && self.template_name.eq(&other.template_name)
            && self.blocks.eq(&other.blocks)
            && Arc::ptr_eq(&self.engine, &other.engine)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub at: At,
    pub name: String,
    pub nodes: Vec<Node>,
}

impl Block {
    fn nested_blocks(&self) -> Box<dyn Iterator<Item = &Self> + '_> {
        Box::new(
            self.nodes
                .iter()
                .filter_map(|node| match node {
                    Node::Tag(Tag::Block(block)) => {
                        Some(std::iter::once(block).chain(block.nested_blocks()))
                    }
                    _ => None,
                })
                .flatten(),
        )
    }
}

#[derive(Clone, Debug)]
pub struct SimpleTag {
    pub func: Arc<Py<PyAny>>,
    pub at: At,
    pub takes_context: bool,
    pub args: Vec<TagElement>,
    pub kwargs: Vec<(String, TagElement)>,
    pub target_var: Option<String>,
}

impl PartialEq for SimpleTag {
    fn eq(&self, other: &Self) -> bool {
        // We use `Arc::ptr_eq` here to avoid needing the `py` token for true
        // equality comparison between two `Py` smart pointers.
        //
        // We only use `eq` in tests, so this concession is acceptable here.
        self.at == other.at
            && self.takes_context == other.takes_context
            && self.args == other.args
            && self.kwargs == other.kwargs
            && self.target_var == other.target_var
            && Arc::ptr_eq(&self.func, &other.func)
    }
}

#[derive(Clone, Debug)]
pub struct SimpleBlockTag {
    pub func: Arc<Py<PyAny>>,
    pub nodes: Vec<Node>,
    pub at: At,
    pub takes_context: bool,
    pub args: Vec<TagElement>,
    pub kwargs: Vec<(String, TagElement)>,
    pub target_var: Option<String>,
}

impl PartialEq for SimpleBlockTag {
    fn eq(&self, other: &Self) -> bool {
        // We use `Arc::ptr_eq` here to avoid needing the `py` token for true
        // equality comparison between two `Py` smart pointers.
        //
        // We only use `eq` in tests, so this concession is acceptable here.
        self.at == other.at
            && self.takes_context == other.takes_context
            && self.args == other.args
            && self.kwargs == other.kwargs
            && self.target_var == other.target_var
            && self.nodes == other.nodes
            && Arc::ptr_eq(&self.func, &other.func)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Now {
    pub format: String,
    pub asvar: Option<At>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FirstOf {
    pub vars: Vec<TagElement>,
    pub asvar: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CycleValue {
    pub value: TagElement,
    pub at: At,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SimpleCycle {
    pub id: CycleId,
    pub values: Vec<CycleValue>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NamedCycle {
    pub cycle: SimpleCycle,
    pub asvar: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SilentNamedCycle {
    pub cycle: NamedCycle,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cycle {
    Simple(SimpleCycle),
    Named(NamedCycle),
    SilentNamed(SilentNamedCycle),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CycleId(usize);

#[derive(Clone, Debug, PartialEq)]
pub struct Translate(pub TagElement);

#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    Autoescape {
        enabled: AutoescapeEnabled,
        nodes: Vec<Node>,
    },
    Block(Block),
    If {
        condition: IfCondition,
        truthy: Vec<Node>,
        falsey: Option<Vec<Node>>,
    },
    Extends(Extends),
    For(For),
    Include(Include),
    Load,
    SimpleTag(SimpleTag),
    SimpleBlockTag(SimpleBlockTag),
    Url(Url),
    CsrfToken(CsrfToken),
    Lorem(Lorem),
    Comment(Comment),
    Now(Now),
    FirstOf(FirstOf),
    TemplateTag(TemplateTag),
    Cycle(Cycle),
    Translate(Translate),
}

impl GetBlocks for Tag {
    fn get_blocks(&self) -> Box<dyn Iterator<Item = &Block> + '_> {
        match self {
            Self::Autoescape { nodes, .. } | Self::SimpleBlockTag(SimpleBlockTag { nodes, .. }) => {
                nodes.get_blocks()
            }
            Self::Block(block) => Box::new(std::iter::once(block).chain(block.nodes.get_blocks())),
            Self::Extends(_)
            | Self::Include(_)
            | Self::Load
            | Self::SimpleTag(_)
            | Self::Url(_)
            | Self::CsrfToken(_)
            | Self::Lorem(_)
            | Self::Comment(_)
            | Self::Cycle(_)
            | Self::Now(_)
            | Self::FirstOf(_)
            | Self::TemplateTag(_)
            | Self::Translate(_) => Box::new(std::iter::empty()),
            Self::If { truthy, falsey, .. } => {
                let truthy_blocks = truthy.get_blocks();
                match falsey {
                    Some(falsey) => Box::new(truthy_blocks.chain(falsey.get_blocks())),
                    None => truthy_blocks,
                }
            }
            Self::For(for_) => {
                let body_blocks = for_.body.get_blocks();
                match &for_.empty {
                    Some(empty) => Box::new(body_blocks.chain(empty.get_blocks())),
                    None => body_blocks,
                }
            }
        }
    }
}

#[derive(PartialEq, Eq)]
enum EndTagType {
    Autoescape,
    Elif,
    Else,
    EndIf,
    Empty,
    EndBlock(Option<String>),
    EndFor,
    Verbatim(String),
    Custom(String),
}

impl EndTagType {
    fn as_cow(&self) -> Cow<'static, str> {
        let end_tag = match self {
            Self::Autoescape => "endautoescape",
            Self::Elif => "elif",
            Self::Else => "else",
            Self::EndIf => "endif",
            Self::Empty => "empty",
            Self::EndBlock(None) => "endblock",
            Self::EndBlock(Some(name)) => return Cow::Owned(format!("endblock {name}")),
            Self::EndFor => "endfor",
            Self::Verbatim(name) if name.is_empty() => "endverbatim",
            Self::Verbatim(name) => return Cow::Owned(format!("endverbatim {name}")),
            Self::Custom(s) => return Cow::Owned(s.clone()),
        };
        Cow::Borrowed(end_tag)
    }
}

#[derive(PartialEq, Eq)]
struct EndTag {
    at: At,
    end: EndTagType,
    parts: Option<TagParts>,
}

impl EndTag {
    fn as_cow(&self) -> Cow<'static, str> {
        self.end.as_cow()
    }
}

struct Until<'u> {
    first: EndTagType,
    rest: &'u [EndTagType],
}

impl std::fmt::Display for Until<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "'{}'", self.first.as_cow())?;
        if let [middle @ .., last] = self.rest {
            for tag in middle {
                write!(f, ", '{}'", tag.as_cow())?;
            }
            write!(f, " or '{}'", last.as_cow())?;
        }
        Ok(())
    }
}

impl Until<'_> {
    fn contains(&self, end_tag: &EndTagType) -> bool {
        self.first == *end_tag || self.rest.contains(end_tag)
    }
}

macro_rules! until {
    ($first:expr $(, $rest:expr)* $(,)?) => {
        Until { first: $first, rest: &[$($rest),*] }
    };
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Text(Text),
    StringLiteral(Text),
    TranslatedText(Text),
    Int(BigInt),
    Float(f64),
    Tag(Tag),
    Variable(Variable),
    Filter(Box<Filter>),
}

impl From<TagElement> for Node {
    fn from(tag_element: TagElement) -> Self {
        match tag_element {
            TagElement::Text(text) => Self::StringLiteral(text),
            TagElement::TranslatedText(text) => Self::TranslatedText(text),
            TagElement::Variable(variable) => Self::Variable(variable),
            TagElement::Filter(filter) => Self::Filter(filter),
            TagElement::Int(n) => Self::Int(n),
            TagElement::Float(f) => Self::Float(f),
        }
    }
}

impl GetBlocks for Node {
    fn get_blocks(&self) -> Box<dyn Iterator<Item = &Block> + '_> {
        match self {
            Self::Tag(tag) => tag.get_blocks(),
            _ => Box::new(std::iter::empty()),
        }
    }
}

impl GetBlocks for Vec<Node> {
    fn get_blocks(&self) -> Box<dyn Iterator<Item = &Block> + '_> {
        Box::new(self.iter().flat_map(|node| node.get_blocks()))
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Error, Debug, Diagnostic, PartialEq, Eq)]
pub enum ForParseError {
    #[error("Expected another variable when unpacking in for loop:")]
    MissingVariable {
        #[label("after this variable")]
        at: SourceSpan,
    },
    #[error("Expected a variable name before the 'in' keyword:")]
    MissingVariableBeforeIn {
        #[label("before this keyword")]
        at: SourceSpan,
    },
    #[error("Expected at least one variable name in for loop:")]
    MissingVariableNames {
        #[label("in this tag")]
        at: SourceSpan,
    },
}

#[derive(Error, Debug, Diagnostic, PartialEq, Eq)]
pub enum ParseError {
    #[error("Empty variable tag")]
    EmptyVariable {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Expected an argument")]
    MissingArgument {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Expected two or more arguments")]
    MissingCycleArguments {
        #[label("expected at least two arguments")]
        at: SourceSpan,
    },
    #[error("Named cycle '{name}' does not exist")]
    #[diagnostic(help("Define the named cycle earlier using the 'as' form."))]
    UnknownNamedCycle {
        name: String,
        #[label("not defined")]
        at: SourceSpan,
    },
    #[error("Only 'silent' flag is allowed after cycle's name, not '{flag}'.")]
    InvalidCycleFlag {
        flag: String,
        #[label("invalid flag")]
        at: SourceSpan,
    },
    #[error(transparent)]
    #[diagnostic(transparent)]
    AutoescapeError(#[from] AutoescapeError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    BlockLexerError(#[from] BlockLexerError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    BlockError(#[from] TagLexerError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    LexerError(#[from] LexerError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    ForLexerError(#[from] ForLexerError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    ForLexerInError(#[from] ForLexerInError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    ForParseError(#[from] ForParseError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    IncludeLexerError(#[from] IncludeLexerError),
    #[error("{literal} is not iterable")]
    NotIterable {
        literal: String,
        #[label("here")]
        at: SourceSpan,
    },
    #[error(transparent)]
    #[diagnostic(transparent)]
    RelativePathError(#[from] RelativePathError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    TagElementKwargLexerError(#[from] TagElementKwargLexerError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    VariableError(#[from] VariableLexerError),
    #[error("The 'only' option was specified more than once.")]
    #[diagnostic(help("Remove the second 'only'"))]
    IncludeOnlyTwice {
        #[label("first here")]
        first_at: SourceSpan,
        #[label("second here")]
        second_at: SourceSpan,
    },
    #[error("Cannot use {{{{ block.super }}}} in a base template.")]
    #[diagnostic(help("Add an {{% extends %}} tag or remove {{{{ block.super }}}}."))]
    BlockSuperInBaseTemplate {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("'block' tag with name '{block_name}' appears more than once")]
    DuplicateBlock {
        #[label("first here")]
        old_block_at: SourceSpan,
        #[label("duplicate here")]
        new_block_at: SourceSpan,
        block_name: String,
    },
    #[error("block tag must have a name")]
    MissingBlockName {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("'extends' cannot appear more than once in the same template")]
    #[diagnostic(help("Delete one of the 'extends' tags"))]
    DuplicateExtends {
        #[label("first extends tag here")]
        first_at: SourceSpan,
        #[label("second extends tag here")]
        second_at: SourceSpan,
    },
    #[error("{extends_tag} must be the first tag in {template_name}.")]
    #[diagnostic(help("Move the extends tag before other tags and variables."))]
    ExtendsAfterTag {
        extends_tag: String,
        #[label("extends tag here")]
        extends_at: SourceSpan,
        #[label("first tag here")]
        first_tag_at: SourceSpan,
        template_name: String,
    },
    #[error(
        "The relative path '\"{relative_path}\"' was translated to template name '{resolved_path}', the same template in which the tag appears."
    )]
    RecursiveExtends {
        relative_path: String,
        resolved_path: String,
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Invalid filter: '{filter}'")]
    InvalidFilter {
        filter: String,
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Not expecting '{token}' in this position")]
    InvalidIfPosition {
        token: String,
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Invalid divisibility check: cannot divide by zero")]
    DivisibleByZero {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Invalid numeric literal")]
    InvalidNumber {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Missing boolean expression")]
    MissingBooleanExpression {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Unclosed '{start}' tag, expected {expected}")]
    MissingEndTag {
        start: Cow<'static, str>,
        expected: Cow<'static, str>,
        #[label("started here")]
        at: SourceSpan,
    },
    #[error("'{tag}' is not a valid tag or filter in tag library '{library}'")]
    MissingFilterTag {
        tag: String,
        library: String,
        #[label("tag or filter")]
        tag_at: SourceSpan,
        #[label("library")]
        library_at: SourceSpan,
    },
    #[error("Expected a keyword argument")]
    MissingKeywordArgument {
        #[label("after this")]
        at: SourceSpan,
    },
    #[error("'{library}' is not a registered tag library.")]
    MissingTagLibrary {
        library: String,
        #[label("here")]
        at: SourceSpan,
        #[help]
        help: String,
    },
    #[error("Cannot mix positional and keyword arguments")]
    MixedArgsKwargs {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("'url' view name must be a string or variable, not a number")]
    NumericUrlName {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("'{name}' must have a first argument of 'content'")]
    RequiresContent {
        name: String,
        #[label("loaded here")]
        at: SourceSpan,
    },
    #[error(
        "'{name}' is decorated with takes_context=True so it must have a first argument of 'context'"
    )]
    RequiresContext {
        name: String,
        #[label("loaded here")]
        at: SourceSpan,
    },
    #[error(
        "'{name}' is decorated with takes_context=True so it must have a first argument of 'context' and a second argument of 'content'"
    )]
    RequiresContextAndContent {
        name: String,
        #[label("loaded here")]
        at: SourceSpan,
    },
    #[error("'{tag_name}' did not receive value(s) for the argument(s): {missing}")]
    MissingArguments {
        tag_name: String,
        missing: String,
        #[label("here")]
        at: SourceSpan,
    },
    #[error("'{tag_name}' received multiple values for keyword argument '{kwarg_name}'")]
    DuplicateKeywordArgument {
        tag_name: String,
        kwarg_name: String,
        #[label("first")]
        first_at: SourceSpan,
        #[label("second")]
        second_at: SourceSpan,
    },
    #[error("Unexpected positional argument after keyword argument")]
    PositionalAfterKeyword {
        #[label("this positional argument")]
        at: SourceSpan,
        #[label("after this keyword argument")]
        after: SourceSpan,
    },
    #[error("Unexpected positional argument")]
    TooManyPositionalArguments {
        #[label("here")]
        at: SourceSpan,
        #[help]
        help: Option<&'static str>,
    },
    #[error("Unexpected keyword argument")]
    UnexpectedKeywordArgument {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("{filter} filter does not take an argument")]
    UnexpectedArgument {
        filter: &'static str,
        #[label("unexpected argument")]
        at: SourceSpan,
    },
    #[error("Unexpected end of expression")]
    UnexpectedEndExpression {
        #[label("after this")]
        at: SourceSpan,
    },
    #[error("Unexpected tag '{unexpected}'")]
    UnexpectedEndTag {
        unexpected: Cow<'static, str>,
        #[label("unexpected tag")]
        at: SourceSpan,
    },
    #[error("Unused expression '{expression}' in if tag")]
    UnusedExpression {
        expression: String,
        #[label("here")]
        at: SourceSpan,
    },
    #[error("'url' takes at least one argument, a URL pattern name")]
    UrlTagNoArguments {
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Unexpected tag '{unexpected}', expected {expected}")]
    WrongEndTag {
        unexpected: Cow<'static, str>,
        expected: String,
        #[label("unexpected tag")]
        at: SourceSpan,
        #[label("start tag")]
        start_at: SourceSpan,
    },
    #[error("Invalid block tag '{tag}'")]
    #[diagnostic(help("Did you forget to register or load this tag?"))]
    InvalidBlockTag {
        tag: String,
        #[label("here")]
        at: SourceSpan,
    },
    #[error("Incorrect format for '{tag}' tag")]
    InvalidTagFormat {
        tag: &'static str,
        #[label("here")]
        at: SourceSpan,
    },

    #[error("Template name must be a string or a variable")]
    InvalidTemplateName {
        #[label("here")]
        at: SourceSpan,
    },

    #[error(transparent)]
    #[diagnostic(transparent)]
    LoremError(#[from] LoremError),

    #[error(transparent)]
    #[diagnostic(transparent)]
    NowError(#[from] NowError),

    #[error(transparent)]
    #[diagnostic(transparent)]
    TemplateTagError(#[from] TemplateTagError),

    #[error("Expected a variable name after 'as'")]
    #[diagnostic(help("Provide a name to store the date string, e.g. 'as my_var'"))]
    MissingVariableAfterAs {
        #[label("expected a variable name here")]
        at: SourceSpan,
    },

    #[error("Unexpected tokens after 'as {var_name}'")]
    #[diagnostic(help("Remove the extra tokens."))]
    UnexpectedTokensAfterAsVariable {
        var_name: String,
        #[label("unexpected tokens here")]
        at: SourceSpan,
    },
}

#[derive(Error, Debug)]
pub enum PyParseError {
    #[error(transparent)]
    PyErr(#[from] PyErr),
    #[error(transparent)]
    ParseError(#[from] ParseError),
}

impl PyParseError {
    pub fn try_into_parse_error(self) -> PyResult<ParseError> {
        match self {
            Self::ParseError(err) => Ok(err),
            Self::PyErr(err) => Err(err),
        }
    }

    #[cfg(test)]
    pub fn unwrap_parse_error(self) -> ParseError {
        match self {
            Self::ParseError(err) => err,
            Self::PyErr(err) => panic!("{err:?}"),
        }
    }
}

trait LoadLibrary {
    fn load_library<'l, 'py>(
        &self,
        py: Python<'py>,
        libraries: &'l HashMap<String, Py<PyAny>>,
        template: TemplateString<'_>,
    ) -> Result<&'l Bound<'py, PyAny>, ParseError>;
}
impl LoadLibrary for LoadToken {
    fn load_library<'l, 'py>(
        &self,
        py: Python<'py>,
        libraries: &'l HashMap<String, Py<PyAny>>,
        template: TemplateString<'_>,
    ) -> Result<&'l Bound<'py, PyAny>, ParseError> {
        let library_name = template.content(self.at);
        match libraries.get(library_name) {
            Some(library) => Ok(library.bind(py)),
            None => {
                let mut libraries: Vec<_> = libraries.keys().map(String::as_str).collect();
                libraries.sort_unstable();
                let help = format!("Must be one of:\n{}", libraries.join("\n"));
                Err(ParseError::MissingTagLibrary {
                    at: self.at.into(),
                    library: library_name.to_string(),
                    help,
                })
            }
        }
    }
}

#[derive(Debug, Clone)]
struct SimpleTagContext<'py> {
    func: Bound<'py, PyAny>,
    function_name: String,
    takes_context: bool,
    params: Vec<String>,
    defaults_count: usize,
    varargs: bool,
    kwonly: Vec<String>,
    kwonly_defaults: HashSet<String>,
    varkw: bool,
}

#[derive(Clone)]
enum TagContext<'py> {
    Simple(SimpleTagContext<'py>),
    SimpleBlock {
        end_tag_name: String,
        context: SimpleTagContext<'py>,
    },
    EndSimpleBlock,
    I18n,
}

type CustomTagArgs = Vec<TagElement>;
type CustomTagKwargs = Vec<(String, TagElement)>;

pub struct Parser<'t, 'py> {
    py: Python<'py>,
    template: TemplateString<'t>,
    lexer: Lexer<'t>,
    engine: Arc<Engine>,
    pub origin: Option<Origin>,
    external_tags: HashMap<String, TagContext<'py>>,
    external_filters: HashMap<String, Bound<'py, PyAny>>,
    named_cycles: HashMap<String, Cycle>,
    first_tag: Option<At>,
    seen_blocks: HashMap<String, At>,
    seen_extends: bool,
    in_block: bool,
}

impl<'t, 'py> Parser<'t, 'py> {
    pub fn new(
        py: Python<'py>,
        template: TemplateString<'t>,
        engine: Arc<Engine>,
        origin: Option<Origin>,
    ) -> Self {
        Self {
            py,
            template,
            lexer: Lexer::new(template),
            engine,
            origin,
            external_tags: HashMap::new(),
            external_filters: HashMap::new(),
            named_cycles: HashMap::new(),
            first_tag: None,
            seen_blocks: HashMap::new(),
            seen_extends: false,
            in_block: false,
        }
    }

    #[cfg(test)]
    fn new_with_filters(
        py: Python<'py>,
        template: TemplateString<'t>,
        external_filters: HashMap<String, Bound<'py, PyAny>>,
    ) -> Self {
        Self {
            py,
            template,
            lexer: Lexer::new(template),
            engine: Engine::empty().into(),
            origin: None,
            external_tags: HashMap::new(),
            external_filters,
            named_cycles: HashMap::new(),
            first_tag: None,
            seen_blocks: HashMap::new(),
            seen_extends: false,
            in_block: false,
        }
    }

    pub fn parse(&mut self) -> Result<Vec<Node>, PyParseError> {
        let mut nodes = Vec::new();
        while let Some(token) = self.lexer.next() {
            let node = match token.kind {
                TokenKind::Text => Node::Text(Text::new(token.at)),
                TokenKind::Comment => continue,
                TokenKind::Variable => {
                    if self.first_tag.is_none() {
                        self.first_tag = Some(token.at);
                    }
                    self.parse_variable_or_filter(
                        token.content(self.template),
                        token.at,
                        token.trimmed_at().0,
                    )?
                    .into()
                }
                TokenKind::Tag => match self.parse_tag(token.content(self.template), token.at)? {
                    Either::Left(node) => {
                        if self.first_tag.is_none() {
                            self.first_tag = Some(token.at);
                        }
                        node
                    }
                    Either::Right(end_tag) => {
                        return Err(ParseError::UnexpectedEndTag {
                            at: end_tag.at.into(),
                            unexpected: end_tag.as_cow(),
                        }
                        .into());
                    }
                },
            };
            nodes.push(node);
        }
        Ok(nodes)
    }

    fn parse_until(
        &mut self,
        until: Until,
        start: Cow<'static, str>,
        start_at: At,
    ) -> Result<(Vec<Node>, EndTag), PyParseError> {
        let mut nodes = Vec::new();
        while let Some(token) = self.lexer.next() {
            let node = match token.kind {
                TokenKind::Text => Node::Text(Text::new(token.at)),
                TokenKind::Comment => continue,
                TokenKind::Variable => self
                    .parse_variable_or_filter(
                        token.content(self.template),
                        token.at,
                        token.trimmed_at().0,
                    )?
                    .into(),
                TokenKind::Tag => match self.parse_tag(token.content(self.template), token.at)? {
                    Either::Left(node) => node,
                    Either::Right(end_tag) => {
                        if until.contains(&end_tag.end) {
                            return Ok((nodes, end_tag));
                        }
                        return Err(ParseError::WrongEndTag {
                            expected: until.to_string(),
                            unexpected: end_tag.as_cow(),
                            at: end_tag.at.into(),
                            start_at: start_at.into(),
                        }
                        .into());
                    }
                },
            };
            nodes.push(node);
        }
        Err(ParseError::MissingEndTag {
            start,
            expected: until.to_string().into(),
            at: start_at.into(),
        }
        .into())
    }

    fn parse_variable(&self, at: At) -> Result<Variable, ParseError> {
        let mut parts = self.template.content(at).split('.');
        let first = parts
            .next()
            .expect("a variable can always be split into at least one part");
        if first == "block" && self.in_block {
            return match parts.next() {
                Some("super") => {
                    if self.seen_extends {
                        Ok(Variable::BlockSuper)
                    } else {
                        Err(ParseError::BlockSuperInBaseTemplate { at: at.into() })
                    }
                }
                _ => Ok(Variable::Variable(at)),
            };
        }
        if first != "forloop" {
            return Ok(Variable::Variable(at));
        }
        let Some(part) = parts.next_back() else {
            return Ok(Variable::ForVariable(ForVariable {
                variant: ForVariableName::Object,
                parent_count: 0,
                at,
            }));
        };
        let variant = match part {
            "counter" => ForVariableName::Counter,
            "counter0" => ForVariableName::Counter0,
            "revcounter" => ForVariableName::RevCounter,
            "revcounter0" => ForVariableName::RevCounter0,
            "first" => ForVariableName::First,
            "last" => ForVariableName::Last,
            "parentloop" => ForVariableName::Object,
            _ => return Ok(Variable::Variable(at)),
        };
        let parts: Vec<_> = parts.collect();
        for part in &parts {
            if *part != "parentloop" {
                return Ok(Variable::Variable(at));
            }
        }
        let mut parent_count = parts.len();
        if variant == ForVariableName::Object {
            parent_count += 1;
        }
        Ok(Variable::ForVariable(ForVariable {
            variant,
            parent_count,
            at,
        }))
    }

    fn parse_variable_or_filter(
        &self,
        variable: &str,
        at: At,
        start: usize,
    ) -> Result<TagElement, ParseError> {
        let Some((variable_kind, at, filter_lexer)) = lex_variable_or_filter(variable, start)?
        else {
            return Err(ParseError::EmptyVariable { at: at.into() });
        };
        let mut var = match variable_kind {
            VariableKind::Variable => TagElement::Variable(self.parse_variable(at)?),
            VariableKind::Int(n) => TagElement::Int(n),
            VariableKind::Float(f) => TagElement::Float(f),
            VariableKind::Text => TagElement::Text(Text::new(text_content_at(at))),
            VariableKind::TranslatedText => {
                TagElement::TranslatedText(Text::new(translated_text_content_at(at)))
            }
        };
        for filter_token in filter_lexer {
            let filter_token = filter_token?;
            let argument = match filter_token.argument {
                None => None,
                Some(ref a) => Some(a.parse(self)?),
            };
            let filter_at = (at.0, filter_token.at.0 - at.0 + filter_token.at.1);
            let filter = Filter::new(self, filter_token.at, filter_at, var, argument)?;
            var = TagElement::Filter(Box::new(filter));
        }
        Ok(var)
    }

    fn parse_lorem(&self, _at: At, parts: TagParts) -> Result<Lorem, PyParseError> {
        let mut lexer = LoremLexer::new(self.template, parts);

        let first = match lexer.next() {
            None => {
                return Ok(Lorem {
                    count: TagElement::Int(1.into()),
                    method: LoremMethod::Blocks,
                    common: true,
                });
            }
            Some(first) => first.map_err(ParseError::from)?,
        };

        let second = match lexer.next() {
            None => match first.kind {
                LoremKind::Method(method) => {
                    return Ok(Lorem {
                        count: TagElement::Int(1.into()),
                        method,
                        common: true,
                    });
                }
                LoremKind::Count(token) => {
                    let count = token.parse(self)?;
                    return Ok(Lorem {
                        count,
                        method: LoremMethod::Blocks,
                        common: true,
                    });
                }
                LoremKind::Random => {
                    return Ok(Lorem {
                        count: TagElement::Int(1.into()),
                        method: LoremMethod::Blocks,
                        common: false,
                    });
                }
            },
            Some(second) => second.map_err(ParseError::from)?,
        };

        let count =
            self.parse_variable_or_filter(self.template.content(first.at), first.at, first.at.0)?;
        let third = match lexer.next() {
            None => match second.kind {
                LoremKind::Method(method) => {
                    return Ok(Lorem {
                        count,
                        method,
                        common: true,
                    });
                }
                LoremKind::Random => {
                    return Ok(Lorem {
                        count,
                        method: LoremMethod::Blocks,
                        common: false,
                    });
                }
                LoremKind::Count(_) => {
                    unreachable!("Count in second position should already have errored")
                }
            },
            Some(third) => third.map_err(ParseError::from)?,
        };

        if let Some(fourth) = lexer.next() {
            fourth.map_err(ParseError::from)?;
            unreachable!(
                "A fourth argument should be a duplicate count, method or random, which is already an error"
            )
        }

        match (second.kind, third.kind) {
            (LoremKind::Method(method), LoremKind::Random) => Ok(Lorem {
                count,
                method,
                common: false,
            }),
            _ => unreachable!("Should already have errored"),
        }
    }

    fn parse_comment(&mut self, at: At, _parts: TagParts) -> Result<Comment, PyParseError> {
        for token in self.lexer.by_ref() {
            if token.kind == TokenKind::Tag
                && python_compat::trim(token.content(self.template)) == "endcomment"
            {
                return Ok(Comment);
            }
        }

        Err(ParseError::MissingEndTag {
            start: "comment".into(),
            expected: "'endcomment'".into(),
            at: at.into(),
        }
        .into())
    }

    fn parse_now(&self, parts: TagParts) -> Result<Now, PyParseError> {
        let mut lexer = NowLexer::new(self.template, parts);

        let format_at = lexer.lex_format().map_err(ParseError::from)?;
        let asvar = lexer.lex_variable().map_err(ParseError::from)?;
        lexer.extra_token().map_err(ParseError::from)?;
        let raw = self.template.content(format_at);
        // Django always trims the first and last character without further
        // validation, so so do we. This will become unnecessary if Django
        // starts supporting variables in the now tag.
        // https://github.com/django/new-features/issues/115
        let format = if raw.len() >= 2 {
            &raw[1..raw.len() - 1]
        } else {
            ""
        };

        Ok(Now {
            format: format.to_string(),
            asvar,
        })
    }

    fn parse_firstof(&self, parts: TagParts) -> Result<Node, PyParseError> {
        let mut tokens = TagElementKwargLexer::new(self.template, parts.clone())
            .collect::<Result<Vec<_>, _>>()
            .map_err(ParseError::from)?;

        let mut asvar = None;
        if tokens.len() >= 2 {
            let as_at = tokens[tokens.len() - 2].at;
            if self.template.content(as_at) == "as" {
                asvar = extract_as_variable(&mut tokens, &self.template)?;
            }
        }

        if tokens.is_empty() && asvar.is_none() {
            return Err(ParseError::MissingArgument {
                at: parts.at.into(),
            }
            .into());
        }

        let mut vars = Vec::with_capacity(tokens.len());
        for token in tokens {
            vars.push(token.parse(self)?);
        }

        Ok(Node::Tag(Tag::FirstOf(FirstOf { vars, asvar })))
    }

    fn parse_cycle(&mut self, parts: TagParts) -> Result<Cycle, ParseError> {
        let at = parts.at;
        let tokens = TagElementLexer::new(self.template, parts).collect::<Result<Vec<_>, _>>()?;

        let tokens = match tokens.as_slice() {
            [] => return Err(ParseError::MissingCycleArguments { at: at.into() }),

            [reference] if reference.kind == TagElementKind::Variable => {
                let name_text = self.template.content(reference.at);

                return self.named_cycles.get(name_text).cloned().ok_or_else(|| {
                    ParseError::UnknownNamedCycle {
                        name: name_text.to_string(),
                        at: reference.at.into(),
                    }
                });
            }

            [argument] => {
                return Err(ParseError::MissingCycleArguments {
                    at: argument.at.into(),
                });
            }

            tokens => tokens,
        };

        let (tokens, name_at, silent) = match tokens {
            [values @ .., as_token, name_token, flag_token]
                if values.len() >= 2 && self.template.content(as_token.at) == "as" =>
            {
                let flag = self.template.content(flag_token.at);

                if flag != "silent" {
                    return Err(ParseError::InvalidCycleFlag {
                        flag: flag.to_string(),
                        at: flag_token.at.into(),
                    });
                }

                (values, Some(name_token.at), true)
            }

            [values @ .., as_token, name_token]
                if values.len() >= 2 && self.template.content(as_token.at) == "as" =>
            {
                (values, Some(name_token.at), false)
            }

            values => (values, None, false),
        };

        let values = tokens
            .iter()
            .map(|token| {
                Ok(CycleValue {
                    value: token.parse(self)?,
                    at: token.at,
                })
            })
            .collect::<Result<Vec<_>, ParseError>>()?;

        let id = CycleId(NEXT_CYCLE_ID.fetch_add(1, Ordering::Relaxed));
        let simple_cycle = SimpleCycle { id, values };

        let Some(name_at) = name_at else {
            return Ok(Cycle::Simple(simple_cycle));
        };
        let asvar = self.template.content(name_at).to_string();
        let named_cycle = NamedCycle {
            cycle: simple_cycle,
            asvar: asvar.clone(),
        };
        let cycle = if silent {
            Cycle::SilentNamed(SilentNamedCycle { cycle: named_cycle })
        } else {
            Cycle::Named(named_cycle)
        };

        self.named_cycles.insert(asvar, cycle.clone());

        Ok(cycle)
    }

    fn parse_tag(&mut self, tag: &'t str, at: At) -> Result<Either<Node, EndTag>, PyParseError> {
        let tag = lex_tag(tag, at.0 + START_TAG_LEN).map_err(ParseError::from)?;

        Ok(match tag.content(self.template) {
            "url" => Either::Left(self.parse_url(at, tag.parts)?),
            "firstof" => Either::Left(self.parse_firstof(tag.parts)?),
            "csrf_token" => Either::Left(Node::Tag(Tag::CsrfToken(CsrfToken))),
            "load" => Either::Left(self.parse_load(at, tag.parts)?),
            "autoescape" => Either::Left(self.parse_autoescape(at, tag.parts)?),
            "endautoescape" => Either::Right(EndTag {
                end: EndTagType::Autoescape,
                at,
                parts: None,
            }),
            "block" => Either::Left(self.parse_block(at, tag.parts)?),
            "endblock" => {
                let token = lex_block(self.template, tag.parts, BlockKind::End)
                    .map_err(ParseError::from)?;
                let name = token.map(|token| self.template.content(token.at).to_string());
                Either::Right(EndTag {
                    end: EndTagType::EndBlock(name),
                    at,
                    parts: None,
                })
            }
            "verbatim" => Either::Left(self.parse_verbatim(at, tag.parts)?),
            "endverbatim" => Either::Right(EndTag {
                end: EndTagType::Verbatim(tag.parts.content(self.template).to_string()),
                at,
                parts: None,
            }),
            "if" => Either::Left(self.parse_if(at, tag.parts, "if")?),
            "elif" => Either::Right(EndTag {
                end: EndTagType::Elif,
                at,
                parts: Some(tag.parts),
            }),
            "else" => Either::Right(EndTag {
                end: EndTagType::Else,
                at,
                parts: None,
            }),
            "endif" => Either::Right(EndTag {
                end: EndTagType::EndIf,
                at,
                parts: None,
            }),
            "for" => Either::Left(self.parse_for(at, tag.parts)?),
            "empty" => Either::Right(EndTag {
                end: EndTagType::Empty,
                at,
                parts: None,
            }),
            "endfor" => Either::Right(EndTag {
                end: EndTagType::EndFor,
                at,
                parts: None,
            }),
            "include" => Either::Left(self.parse_include(at, tag.parts)?),
            "lorem" => Either::Left(Node::Tag(Tag::Lorem(self.parse_lorem(at, tag.parts)?))),
            "comment" => Either::Left(Node::Tag(Tag::Comment(self.parse_comment(at, tag.parts)?))),
            "extends" => Either::Left(self.parse_extends(at, tag.parts)?),
            "now" => Either::Left(Node::Tag(Tag::Now(self.parse_now(tag.parts)?))),
            "templatetag" => Either::Left(Node::Tag(Tag::TemplateTag(
                lex_templatetag(self.template, tag.parts).map_err(ParseError::from)?,
            ))),
            "cycle" => Either::Left(Node::Tag(Tag::Cycle(self.parse_cycle(tag.parts)?))),
            tag_name => match self.external_tags.get(tag_name) {
                Some(TagContext::Simple(context)) => {
                    Either::Left(self.parse_simple_tag(context, at, tag.parts)?)
                }
                Some(TagContext::SimpleBlock {
                    context,
                    end_tag_name,
                }) => Either::Left(self.parse_simple_block_tag(
                    context.clone(),
                    tag_name.to_string(),
                    end_tag_name.clone(),
                    at,
                    tag.parts,
                )?),
                Some(TagContext::EndSimpleBlock) => Either::Right(EndTag {
                    end: EndTagType::Custom(tag_name.to_string()),
                    at,
                    parts: None,
                }),
                Some(TagContext::I18n) => match tag_name {
                    "translate" => Either::Left(self.parse_translate(at, tag.parts)?),
                    _ => todo!("{tag_name}"),
                },
                None if is_unimplemented_builtin_tag(tag_name) => todo!("{tag_name}"),
                None => {
                    return Err(ParseError::InvalidBlockTag {
                        tag: tag_name.to_string(),
                        at: tag.at.into(),
                    }
                    .into());
                }
            },
        })
    }

    fn parse_custom_tag_parts(
        &self,
        parts: TagParts,
        context: &SimpleTagContext,
    ) -> Result<(CustomTagArgs, CustomTagKwargs, Option<String>), ParseError> {
        let mut args = Vec::new();
        let mut kwargs = Vec::new();

        let parts_at = parts.at;
        let mut prev_at = parts.at;
        let mut seen_kwargs: HashMap<&str, At> = HashMap::new();
        let params_count = context.params.len();
        let mut tokens =
            TagElementKwargLexer::new(self.template, parts).collect::<Result<Vec<_>, _>>()?;
        let asvar = extract_as_variable(&mut tokens, &self.template)?;
        for (index, token) in tokens.iter().enumerate() {
            match token.kwarg {
                None => {
                    if !seen_kwargs.is_empty() {
                        return Err(ParseError::PositionalAfterKeyword {
                            at: token.at.into(),
                            after: prev_at.into(),
                        });
                    }
                    if !context.varargs && index == params_count {
                        return Err(ParseError::TooManyPositionalArguments {
                            at: token.at.into(),
                            help: None,
                        });
                    }
                    let element = token.parse(self)?;
                    args.push(element);
                    prev_at = token.at;
                }
                Some(name_at) => {
                    let kwarg_at = (name_at.0, name_at.1 + 1 + token.at.1);
                    let name = self.template.content(name_at);
                    if !context.varkw
                        && !context.params.iter().any(|a| a == name)
                        && !context.kwonly.iter().any(|kw| kw == name)
                    {
                        return Err(ParseError::UnexpectedKeywordArgument {
                            at: kwarg_at.into(),
                        });
                    } else if let Some(&first_at) = seen_kwargs.get(name) {
                        return Err(ParseError::DuplicateKeywordArgument {
                            tag_name: context.function_name.clone(),
                            kwarg_name: name.to_string(),
                            first_at: first_at.into(),
                            second_at: kwarg_at.into(),
                        });
                    }
                    let element = token.parse(self)?;
                    seen_kwargs.insert(name, kwarg_at);
                    kwargs.push((name.to_string(), element));
                    prev_at = kwarg_at;
                }
            }
        }

        let args_count = args.len();
        let mut missing_params = Vec::new();
        if params_count > args_count + context.defaults_count {
            for param in &context.params[args_count..params_count - context.defaults_count] {
                if !seen_kwargs.contains_key(param.as_str()) {
                    missing_params.push(param.clone());
                }
            }
        }
        for kwarg in &context.kwonly {
            if !seen_kwargs.contains_key(kwarg.as_str())
                && !context.kwonly_defaults.contains(kwarg.as_str())
            {
                missing_params.push(kwarg.clone());
            }
        }
        if !missing_params.is_empty() {
            let missing = missing_params
                .iter()
                .map(|p| format!("'{p}'"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ParseError::MissingArguments {
                tag_name: context.function_name.clone(),
                at: parts_at.into(),
                missing,
            });
        }
        Ok((args, kwargs, asvar))
    }

    fn parse_simple_tag(
        &self,
        context: &SimpleTagContext,
        at: At,
        parts: TagParts,
    ) -> Result<Node, PyParseError> {
        let (args, kwargs, target_var) = self.parse_custom_tag_parts(parts, context)?;
        let tag = SimpleTag {
            func: context.func.clone().unbind().into(),
            at,
            takes_context: context.takes_context,
            args,
            kwargs,
            target_var,
        };
        Ok(Node::Tag(Tag::SimpleTag(tag)))
    }

    fn parse_simple_block_tag(
        &mut self,
        context: SimpleTagContext,
        tag_name: String,
        end_tag_name: String,
        at: At,
        parts: TagParts,
    ) -> Result<Node, PyParseError> {
        let (args, kwargs, target_var) = self.parse_custom_tag_parts(parts, &context)?;
        let until = until!(EndTagType::Custom(end_tag_name));
        let (nodes, _) = self.parse_until(until, Cow::Owned(tag_name), at)?;
        let tag = SimpleBlockTag {
            func: context.func.clone().unbind().into(),
            nodes,
            at,
            takes_context: context.takes_context,
            args,
            kwargs,
            target_var,
        };
        Ok(Node::Tag(Tag::SimpleBlockTag(tag)))
    }

    fn parse_load(&mut self, at: At, parts: TagParts) -> Result<Node, PyParseError> {
        let tokens: Vec<_> = LoadLexer::new(self.template, parts).collect();
        let mut rev = tokens.iter().rev();
        if let (Some(last), Some(prev)) = (rev.next(), rev.next())
            && self.template.content(prev.at) == "from"
        {
            if self.template.content(last.at) == "i18n" {
                for token in rev {
                    let tag = self.template.content(token.at);
                    match tag {
                        "translate" => self.external_tags.insert(tag.to_string(), TagContext::I18n),
                        _ => todo!(),
                    };
                }
                return Ok(Node::Tag(Tag::Load));
            }
            let library = last.load_library(self.py, &self.engine.libraries, self.template)?;
            let filters = self.get_filters(library)?;
            let tags = self.get_tags(library)?;
            for token in rev {
                let content = self.template.content(token.at);
                if let Some(filter) = filters.get(content) {
                    self.external_filters
                        .insert(content.to_string(), filter.clone());
                } else if let Some(tag) = tags.get(content) {
                    self.load_tag(token.at, content, tag)?;
                } else {
                    return Err(ParseError::MissingFilterTag {
                        library: self.template.content(last.at).to_string(),
                        library_at: last.at.into(),
                        tag: content.to_string(),
                        tag_at: token.at.into(),
                    }
                    .into());
                }
            }
            return Ok(Node::Tag(Tag::Load));
        }
        for token in tokens {
            let library = token.load_library(self.py, &self.engine.libraries, self.template)?;
            let filters = self.get_filters(library)?;
            let tags = self.get_tags(library)?;
            self.external_filters.extend(filters);
            for (name, tag) in &tags {
                self.load_tag(at, name, tag)?;
            }
        }
        Ok(Node::Tag(Tag::Load))
    }

    fn load_tag(
        &mut self,
        at: At,
        name: &str,
        tag: &Bound<'py, PyAny>,
    ) -> Result<(), PyParseError> {
        let closure = tag.getattr("__closure__")?;
        let tag = if closure.is_none() {
            todo!("Fully custom tag")
        } else {
            let tag_code = tag.getattr("__code__")?;
            let closure_names: Vec<String> = tag_code.getattr("co_freevars")?.extract()?;
            let closure_values = closure
                .try_iter()?
                .map(|v| v?.getattr("cell_contents"))
                .collect::<Result<Vec<_>, _>>()?;

            if closure_names.contains(&"filename".to_string()) {
                todo!("Inclusion tag")
            } else if closure_names.contains(&"end_name".to_string()) {
                self.load_simple_block_tag(closure_values, at)?
            } else {
                Parser::load_simple_tag(closure_values, at)?
            }
        };
        self.external_tags.insert(name.to_string(), tag);
        Ok(())
    }

    fn load_simple_tag(
        closure_values: Vec<Bound<'py, PyAny>>,
        at: At,
    ) -> Result<TagContext<'py>, PyParseError> {
        let defaults_count = get_defaults_count(&closure_values[0])?;
        let func = closure_values[1].clone();
        let function_name = closure_values[2].extract()?;
        let kwonly = closure_values[3].extract()?;
        let kwonly_defaults = get_kwonly_defaults(&closure_values[4])?;
        let params: Vec<String> = closure_values[5].extract()?;
        let takes_context = closure_values[6].is_truthy()?;
        let varargs = !closure_values[7].is_none();
        let varkw = !closure_values[8].is_none();

        let params = match takes_context {
            false => params,
            true => {
                if let Some(param) = params.first()
                    && param == "context"
                {
                    params.iter().skip(1).cloned().collect()
                } else {
                    return Err(ParseError::RequiresContext {
                        name: function_name,
                        at: at.into(),
                    }
                    .into());
                }
            }
        };
        Ok(TagContext::Simple(SimpleTagContext {
            func,
            function_name,
            takes_context,
            params,
            defaults_count,
            varargs,
            kwonly,
            kwonly_defaults,
            varkw,
        }))
    }

    fn load_simple_block_tag(
        &mut self,
        closure_values: Vec<Bound<'py, PyAny>>,
        at: At,
    ) -> Result<TagContext<'py>, PyParseError> {
        let defaults_count = get_defaults_count(&closure_values[0])?;
        let end_tag_name: String = closure_values[1].extract()?;
        let func = closure_values[2].clone();
        let function_name = closure_values[3].extract()?;
        let kwonly = closure_values[4].extract()?;
        let kwonly_defaults = get_kwonly_defaults(&closure_values[5])?;
        let params: Vec<String> = closure_values[6].extract()?;
        let takes_context = closure_values[7].is_truthy()?;
        let varargs = !closure_values[8].is_none();
        let varkw = !closure_values[9].is_none();

        let params = match takes_context {
            false => {
                if let Some(param) = params.first()
                    && param == "content"
                {
                    params.iter().skip(1).cloned().collect()
                } else {
                    return Err(ParseError::RequiresContent {
                        name: function_name,
                        at: at.into(),
                    }
                    .into());
                }
            }
            true => {
                if let Some([context, content]) = params.first_chunk::<2>()
                    && context == "context"
                    && content == "content"
                {
                    params.iter().skip(2).cloned().collect()
                } else {
                    return Err(ParseError::RequiresContextAndContent {
                        name: function_name,
                        at: at.into(),
                    }
                    .into());
                }
            }
        };
        // TODO: `end_tag_name already present?
        self.external_tags
            .insert(end_tag_name.clone(), TagContext::EndSimpleBlock);
        Ok(TagContext::SimpleBlock {
            end_tag_name,
            context: SimpleTagContext {
                func,
                function_name,
                takes_context,
                params,
                defaults_count,
                varargs,
                kwonly,
                kwonly_defaults,
                varkw,
            },
        })
    }

    fn get_tags(
        &self,
        library: &Bound<'py, PyAny>,
    ) -> PyResult<HashMap<String, Bound<'py, PyAny>>> {
        library.getattr(intern!(self.py, "tags"))?.extract()
    }

    fn get_filters(
        &self,
        library: &Bound<'py, PyAny>,
    ) -> PyResult<HashMap<String, Bound<'py, PyAny>>> {
        library.getattr(intern!(self.py, "filters"))?.extract()
    }

    fn parse_url(&self, at: At, parts: TagParts) -> Result<Node, ParseError> {
        let mut lexer = TagElementKwargLexer::new(self.template, parts);
        let Some(view_token) = lexer.next() else {
            return Err(ParseError::UrlTagNoArguments { at: at.into() });
        };
        let view_name = view_token?.parse(self)?;

        let mut tokens = lexer.collect::<Result<Vec<_>, _>>()?;

        // We swallow errors here to match django's behavior at parsing time because we cannot
        // be sure if 'as' is supposed to be a variable or a regular 'as my_var' binding.
        let asvar = extract_as_variable(&mut tokens, &self.template).unwrap_or_default();

        let mut args = vec![];
        let mut kwargs = vec![];
        for token in tokens {
            let element = token.parse(self)?;
            match token.kwarg {
                None => args.push(element),
                Some(at) => {
                    let kwarg = self.template.content(at).to_string();
                    kwargs.push((kwarg, element));
                }
            }
        }
        if !args.is_empty() && !kwargs.is_empty() {
            return Err(ParseError::MixedArgsKwargs { at: at.into() });
        }
        let url = Url {
            at,
            view_name,
            args,
            kwargs,
            asvar,
        };
        Ok(Node::Tag(Tag::Url(url)))
    }

    fn parse_extends(&mut self, at: At, parts: TagParts) -> Result<Node, PyParseError> {
        if let Some(first_tag_at) = self.first_tag {
            if self.seen_extends {
                return Err(ParseError::DuplicateExtends {
                    first_at: first_tag_at.into(),
                    second_at: at.into(),
                }
                .into());
            }
            let template_name = match &self.origin {
                None => "the template".to_string(),
                Some(origin) => format!("'{}'", origin.template_name),
            };
            return Err(ParseError::ExtendsAfterTag {
                extends_tag: self.template.content(at).to_string(),
                extends_at: at.into(),
                first_tag_at: first_tag_at.into(),
                template_name,
            }
            .into());
        }

        let mut lexer = TagElementLexer::new(self.template, parts);

        let Some(token) = lexer.next().transpose().map_err(ParseError::from)? else {
            return Err(ParseError::MissingArgument { at: at.into() }.into());
        };

        if let Some(token) = lexer.next().transpose().map_err(ParseError::from)? {
            return Err(ParseError::TooManyPositionalArguments {
                at: token.at.into(),
                help: None,
            }
            .into());
        }

        self.seen_extends = true;
        self.first_tag = Some(at);

        let template_name = match parse_extends_template_token(token, self)? {
            IncludeTemplateName::Text(Text { at }) => {
                let template_path = self.template.content(at);
                let origin_name = self
                    .origin
                    .as_ref()
                    .map(|origin| origin.template_name.as_str());
                match construct_relative_path(template_path, origin_name, at, self.template.0)
                    .map_err(ParseError::from)?
                {
                    Some(path) => {
                        if let Some(name) = origin_name
                            && name == path
                        {
                            return Err(ParseError::RecursiveExtends {
                                relative_path: template_path.to_string(),
                                resolved_path: path.to_string(),
                                at: at.into(),
                            }
                            .into());
                        }
                        IncludeTemplateName::Relative(RelativePath {
                            path: path.into_owned(),
                            at,
                        })
                    }
                    None => IncludeTemplateName::Text(Text { at }),
                }
            }
            template_name => template_name,
        };

        let nodes = self.parse()?;
        let mut blocks = HashMap::new();

        for block in nodes.get_blocks() {
            blocks.insert(block.name.clone(), block.clone());
            for nested in block.nested_blocks() {
                blocks.insert(nested.name.clone(), nested.clone());
            }
        }

        let extends = Extends {
            template_name,
            origin: self.origin.clone(),
            engine: self.engine.clone(),
            blocks,
        };
        Ok(Node::Tag(Tag::Extends(extends)))
    }

    fn parse_block(&mut self, at: At, parts: TagParts) -> Result<Node, PyParseError> {
        let token = lex_block(self.template, parts, BlockKind::Start).map_err(ParseError::from)?;
        let Some(token) = token else {
            return Err(ParseError::MissingBlockName { at: at.into() }.into());
        };
        let name = self.template.content(token.at).to_string();
        match self.seen_blocks.entry(name.clone()) {
            Entry::Occupied(entry) => {
                return Err(ParseError::DuplicateBlock {
                    old_block_at: (*entry.get()).into(),
                    new_block_at: at.into(),
                    block_name: name,
                }
                .into());
            }
            Entry::Vacant(entry) => entry.insert(at),
        };
        let in_block = self.in_block;
        self.in_block = true;
        let until = until!(
            EndTagType::EndBlock(None),
            EndTagType::EndBlock(Some(name.clone())),
        );
        let result = self.parse_until(until, "block".into(), at);
        self.in_block = in_block;
        let (nodes, _) = result?;
        Ok(Node::Tag(Tag::Block(Block { at, name, nodes })))
    }

    fn parse_include(&self, at: At, parts: TagParts) -> Result<Node, ParseError> {
        let mut lexer = IncludeLexer::new(self.template, parts);
        let Some(template_token) = lexer.lex_template()? else {
            return Err(ParseError::MissingArgument { at: at.into() });
        };
        let template_name = match parse_include_template_token(template_token, self)? {
            IncludeTemplateName::Text(Text { at }) => {
                let template_path = self.template.content(at);
                let origin_name = self
                    .origin
                    .as_ref()
                    .map(|origin| origin.template_name.as_str());
                match construct_relative_path(template_path, origin_name, at, self.template.0)? {
                    Some(path) => IncludeTemplateName::Relative(RelativePath {
                        path: path.into_owned(),
                        at,
                    }),
                    None => IncludeTemplateName::Text(Text { at }),
                }
            }
            template_name => template_name,
        };

        let mut only = None;
        let mut with = None;
        let mut kwargs = Vec::new();
        match lexer.lex_with_or_only()? {
            IncludeWithToken::None => {}
            IncludeWithToken::Only(at) => {
                match lexer.lex_with_or_only()? {
                    IncludeWithToken::None => {}
                    IncludeWithToken::Only(second_at) => {
                        return Err(ParseError::IncludeOnlyTwice {
                            first_at: at.into(),
                            second_at: second_at.into(),
                        });
                    }
                    IncludeWithToken::With(at) => with = Some(at),
                }
                only = Some(at);
            }
            IncludeWithToken::With(at) => with = Some(at),
        }
        let mut forloop = false;
        if let Some(with_at) = with {
            for token in lexer {
                match token? {
                    IncludeToken::Only(at) => match only {
                        None => only = Some(at),
                        Some(first_at) => {
                            return Err(ParseError::IncludeOnlyTwice {
                                first_at: first_at.into(),
                                second_at: at.into(),
                            });
                        }
                    },
                    IncludeToken::Kwarg { kwarg_at, token } => {
                        let element = token.parse(self)?;
                        match self.template.content(kwarg_at) {
                            "forloop" => forloop = true,
                            _ => kwargs.push((kwarg_at, element)),
                        }
                    }
                }
            }
            if kwargs.is_empty() && !forloop {
                return Err(ParseError::MissingKeywordArgument { at: with_at.into() });
            }
        }
        let origin = self
            .origin
            .as_ref()
            .map(|origin| origin.template_name.clone());
        let include = Include {
            template_name,
            origin,
            engine: self.engine.clone(),
            kwargs,
            forloop,
            only: only.is_some(),
        };
        Ok(Node::Tag(Tag::Include(include)))
    }

    fn parse_verbatim(&mut self, at: At, parts: TagParts) -> Result<Node, PyParseError> {
        let name = parts.content(self.template).to_string();
        let (_, end_tag) =
            self.parse_until(until!(EndTagType::Verbatim(name)), "verbatim".into(), at)?;
        let start = at.0 + at.1;
        Ok(Node::Text(Text::new((start, end_tag.at.0 - start))))
    }

    fn parse_autoescape(&mut self, at: At, parts: TagParts) -> Result<Node, PyParseError> {
        let token = lex_autoescape_argument(self.template, parts).map_err(ParseError::from)?;
        let (nodes, _) =
            self.parse_until(until!(EndTagType::Autoescape), "autoescape".into(), at)?;
        Ok(Node::Tag(Tag::Autoescape {
            enabled: token.enabled,
            nodes,
        }))
    }

    fn parse_if(
        &mut self,
        at: At,
        parts: TagParts,
        start: &'static str,
    ) -> Result<Node, PyParseError> {
        let condition = parse_if_condition(self, parts, at)?;
        let until = until!(EndTagType::Elif, EndTagType::Else, EndTagType::EndIf);
        let (nodes, end_tag) = self.parse_until(until, start.into(), at)?;
        let falsey = match end_tag {
            EndTag {
                at,
                end: EndTagType::Elif,
                parts: Some(parts),
            } => Some(vec![self.parse_if(at, parts, "elif")?]),
            EndTag {
                at,
                end: EndTagType::Else,
                parts: None,
            } => {
                let (nodes, _) = self.parse_until(until!(EndTagType::EndIf), "else".into(), at)?;
                Some(nodes)
            }
            EndTag {
                at: _end_at,
                end: EndTagType::EndIf,
                parts: None,
            } => None,
            _ => unreachable!(),
        };
        Ok(Node::Tag(Tag::If {
            condition,
            truthy: nodes,
            falsey,
        }))
    }

    fn parse_for(&mut self, at: At, parts: TagParts) -> Result<Node, PyParseError> {
        let (iterable, variables, reversed) = parse_for_loop(self, parts, at)?;
        let until = until!(EndTagType::Empty, EndTagType::EndFor);
        let (nodes, end_tag) = self.parse_until(until, "for".into(), at)?;
        let empty = match end_tag {
            EndTag {
                at,
                end: EndTagType::Empty,
                parts: _parts,
            } => {
                let (nodes, _) =
                    self.parse_until(until!(EndTagType::EndFor), "empty".into(), at)?;
                Some(nodes)
            }
            EndTag {
                at: _end_at,
                end: EndTagType::EndFor,
                parts: _parts,
            } => None,
            _ => unreachable!(),
        };
        Ok(Node::Tag(Tag::For(For {
            iterable,
            variables,
            reversed,
            body: nodes,
            empty,
        })))
    }

    fn parse_translate(&self, at: At, parts: TagParts) -> Result<Node, ParseError> {
        let mut lexer = TagElementLexer::new(self.template, parts);
        let Some(token) = lexer.next().transpose().map_err(ParseError::from)? else {
            return Err(ParseError::MissingArgument { at: at.into() });
        };

        if let Some(token) = lexer.next().transpose().map_err(ParseError::from)? {
            return Err(ParseError::TooManyPositionalArguments {
                at: token.at.into(),
                help: Some("Valid options are 'noop', 'context \"xxx\"' and 'as VAR'"),
            });
        }

        let element = match token.parse(self)? {
            TagElement::Text(text) => TagElement::TranslatedText(text),
            element => element,
        };
        Ok(Node::Tag(Tag::Translate(Translate(element))))
    }
}

/// Django builtin tags not ported yet: these are missing features, not invalid tags.
fn is_unimplemented_builtin_tag(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "debug"
            | "filter"
            | "ifchanged"
            | "partial"
            | "partialdef"
            | "querystring"
            | "regroup"
            | "resetcycle"
            | "spaceless"
            | "widthratio"
            | "with"
    )
}

fn get_defaults_count(defaults: &Bound<'_, PyAny>) -> PyResult<usize> {
    match defaults.is_none() {
        true => Ok(0),
        false => defaults.len(),
    }
}

fn get_kwonly_defaults(kwonly_defaults: &Bound<'_, PyAny>) -> PyResult<HashSet<String>> {
    match kwonly_defaults.is_none() {
        true => Ok(HashSet::new()),
        false => kwonly_defaults
            .try_iter()?
            .map(|item| item?.extract())
            .collect::<PyResult<_>>(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::types::{PyDict, PyDictMethods};

    use crate::{
        filters::{DefaultFilter, ExternalFilter, LowerFilter},
        template::django_rusty_templates::{Engine, Template},
    };
    use dtl_lexer::common::LexerError;
    use dtl_lexer::types::PartsIterator;

    fn get_external_filter(node: &Node) -> Arc<Py<PyAny>> {
        match node {
            Node::Filter(filter) => match &filter.filter {
                FilterType::External(filter) => filter.filter.clone(),
                _ => panic!(),
            },
            _ => panic!(),
        }
    }

    fn get_external_filter_tag_element(node: &Node) -> Arc<Py<PyAny>> {
        match node {
            Node::Filter(filter) => match &filter.left {
                TagElement::Filter(filter) => match &filter.filter {
                    FilterType::External(filter) => filter.filter.clone(),
                    _ => panic!(),
                },
                _ => panic!(),
            },
            _ => panic!(),
        }
    }

    #[test]
    fn test_empty_template() {
        Python::initialize();

        Python::attach(|py| {
            let template = "";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();
            assert_eq!(nodes, vec![]);
        });
    }

    #[test]
    fn test_text() {
        Python::initialize();

        Python::attach(|py| {
            let template = "Some text";
            let template_string = TemplateString(template);
            let mut parser = Parser::new(py, template_string, Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();
            let text = Text::new((0, template.len()));
            assert_eq!(nodes, vec![Node::Text(text)]);
            assert_eq!(template_string.content(text.at), template);
        });
    }

    #[test]
    fn test_comment() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{# A comment #}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();
            assert_eq!(nodes, vec![]);
        });
    }

    #[test]
    fn test_empty_variable() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{{ }}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(error, ParseError::EmptyVariable { at: (0, 5).into() });
        });
    }

    #[test]
    fn test_variable() {
        Python::initialize();

        Python::attach(|py| {
            let template = TemplateString("{{ foo }}");
            let mut parser = Parser::new(py, template, Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();
            let variable_at = (3, 3);
            let variable = Variable::Variable(variable_at);
            assert_eq!(nodes, vec![Node::Variable(variable)]);
            assert_eq!(
                PartsIterator::new(template, variable_at).collect::<Vec<_>>(),
                vec![("foo", (3, 3))]
            );
        });
    }

    #[test]
    fn test_variable_attribute() {
        Python::initialize();

        Python::attach(|py| {
            let template = TemplateString("{{ foo.bar.baz }}");
            let mut parser = Parser::new(py, template, Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();
            let variable_at = (3, 11);
            let variable = Variable::Variable(variable_at);
            assert_eq!(nodes, vec![Node::Variable(variable)]);
            assert_eq!(
                PartsIterator::new(template, variable_at).collect::<Vec<_>>(),
                vec![("foo", (3, 3)), ("bar", (7, 3)), ("baz", (11, 3))]
            );
        });
    }

    #[test]
    fn test_filter() {
        Python::initialize();

        Python::attach(|py| {
            let filters = HashMap::from([("bar".to_string(), py.None().bind(py).clone())]);
            let template = TemplateString("{{ foo|bar }}");
            let mut parser = Parser::new_with_filters(py, template, filters);
            let nodes = parser.parse().unwrap();

            assert_eq!(nodes.len(), 1);

            let foo_at = (3, 3);
            let foo = Variable::Variable(foo_at);
            let external = get_external_filter(&nodes[0]);
            assert!(external.is_none(py));
            let bar = Node::Filter(Box::new(Filter {
                at: (7, 3),
                all_at: (3, 7),
                left: TagElement::Variable(foo),
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: None,
                    at: (7, 3),
                }),
            }));
            assert_eq!(nodes, vec![bar]);
            assert_eq!(
                PartsIterator::new(template, foo_at).collect::<Vec<_>>(),
                vec![("foo", (3, 3))]
            );
        });
    }

    #[test]
    fn test_unknown_filter() {
        Python::initialize();

        Python::attach(|py| {
            let template = TemplateString("{{ foo|bar }}");
            let mut parser = Parser::new(py, template, Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(
                error,
                ParseError::InvalidFilter {
                    filter: "bar".to_string(),
                    at: (7, 3).into()
                }
            );
        });
    }

    #[test]
    fn test_filter_multiple() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{{ foo|bar|baz }}";
            let filters = HashMap::from([
                ("bar".to_string(), py.None().bind(py).clone()),
                ("baz".to_string(), py.None().bind(py).clone()),
            ]);
            let mut parser = Parser::new_with_filters(py, template.into(), filters);
            let nodes = parser.parse().unwrap();
            assert_eq!(nodes.len(), 1);

            let foo = TagElement::Variable(Variable::Variable((3, 3)));
            let external = get_external_filter_tag_element(&nodes[0]);
            assert!(external.is_none(py));
            let bar = TagElement::Filter(Box::new(Filter {
                at: (7, 3),
                all_at: (3, 7),
                left: foo,
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: None,
                    at: (7, 3),
                }),
            }));
            let external = get_external_filter(&nodes[0]);
            assert!(external.is_none(py));
            let baz = Node::Filter(Box::new(Filter {
                at: (11, 3),
                all_at: (3, 11),
                left: bar,
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: None,
                    at: (7, 3),
                }),
            }));
            assert_eq!(nodes, vec![baz]);
        });
    }

    #[test]
    fn test_filter_argument() {
        Python::initialize();

        Python::attach(|py| {
            let filters = HashMap::from([("bar".to_string(), py.None().bind(py).clone())]);
            let template = TemplateString("{{ foo|bar:baz }}");
            let mut parser = Parser::new_with_filters(py, template, filters);
            let nodes = parser.parse().unwrap();
            assert_eq!(nodes.len(), 1);

            let foo = TagElement::Variable(Variable::Variable((3, 3)));
            let baz_at = (11, 3);
            let baz = Variable::Variable(baz_at);
            let external = get_external_filter(&nodes[0]);
            assert!(external.is_none(py));
            let bar = Node::Filter(Box::new(Filter {
                at: (7, 3),
                all_at: (3, 7),
                left: foo,
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: Some(Argument {
                        at: (11, 3),
                        argument_type: ArgumentType::Variable(baz),
                    }),
                    at: (7, 3),
                }),
            }));
            assert_eq!(nodes, vec![bar]);
            assert_eq!(
                PartsIterator::new(template, baz_at).collect::<Vec<_>>(),
                vec![("baz", (11, 3))]
            );
        });
    }

    #[test]
    fn test_filter_argument_text() {
        Python::initialize();

        Python::attach(|py| {
            let filters = HashMap::from([("bar".to_string(), py.None().bind(py).clone())]);
            let template = TemplateString("{{ foo|bar:'baz' }}");
            let mut parser = Parser::new_with_filters(py, template, filters);
            let nodes = parser.parse().unwrap();

            let foo = TagElement::Variable(Variable::Variable((3, 3)));
            let baz = Text::new((12, 3));
            let external = get_external_filter(&nodes[0]);
            assert!(external.is_none(py));
            let bar = Node::Filter(Box::new(Filter {
                at: (7, 3),
                all_at: (3, 7),
                left: foo,
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: Some(Argument {
                        at: (11, 5),
                        argument_type: ArgumentType::Text(baz),
                    }),
                    at: (7, 3),
                }),
            }));
            assert_eq!(nodes, vec![bar]);
            assert_eq!(template.content(baz.at), "baz");
        });
    }

    #[test]
    fn test_filter_argument_translated_text() {
        Python::initialize();

        Python::attach(|py| {
            let filters = HashMap::from([("bar".to_string(), py.None().bind(py).clone())]);
            let template = TemplateString("{{ foo|bar:_('baz') }}");
            let mut parser = Parser::new_with_filters(py, template, filters);
            let nodes = parser.parse().unwrap();

            let foo = TagElement::Variable(Variable::Variable((3, 3)));
            let baz = TranslatedText::new((14, 3));
            let external = get_external_filter(&nodes[0]);
            assert!(external.is_none(py));
            let bar = Node::Filter(Box::new(Filter {
                at: (7, 3),
                all_at: (3, 7),
                left: foo,
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: Some(Argument {
                        at: (11, 8),
                        argument_type: ArgumentType::TranslatedText(baz),
                    }),
                    at: (7, 3),
                }),
            }));
            assert_eq!(nodes, vec![bar]);
            assert_eq!(template.content(baz.at), "baz");
        });
    }

    #[test]
    fn test_filter_argument_float() {
        Python::initialize();

        Python::attach(|py| {
            let filters = HashMap::from([("bar".to_string(), py.None().bind(py).clone())]);
            let template = "{{ foo|bar:5.2e3 }}";
            let mut parser = Parser::new_with_filters(py, template.into(), filters);
            let nodes = parser.parse().unwrap();

            let foo = TagElement::Variable(Variable::Variable((3, 3)));
            let num = Argument {
                at: (11, 5),
                argument_type: ArgumentType::Float(5.2e3),
            };
            let external = get_external_filter(&nodes[0]);
            assert!(external.is_none(py));
            let bar = Node::Filter(Box::new(Filter {
                at: (7, 3),
                all_at: (3, 7),
                left: foo,
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: Some(num),
                    at: (7, 3),
                }),
            }));
            assert_eq!(nodes, vec![bar]);
        });
    }

    #[test]
    fn test_filter_argument_int() {
        Python::initialize();

        Python::attach(|py| {
            let filters = HashMap::from([("bar".to_string(), py.None().bind(py).clone())]);
            let template = "{{ foo|bar:99 }}";
            let mut parser = Parser::new_with_filters(py, template.into(), filters);
            let nodes = parser.parse().unwrap();

            let foo = TagElement::Variable(Variable::Variable((3, 3)));
            let num = Argument {
                at: (11, 2),
                argument_type: ArgumentType::Int(99.into()),
            };
            let external = get_external_filter(&nodes[0]);
            assert!(external.is_none(py));
            let bar = Node::Filter(Box::new(Filter {
                at: (7, 3),
                all_at: (3, 7),
                left: foo,
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: Some(num),
                    at: (7, 3),
                }),
            }));
            assert_eq!(nodes, vec![bar]);
        });
    }

    #[test]
    fn test_filter_argument_bigint() {
        Python::initialize();

        Python::attach(|py| {
            let filters = HashMap::from([("bar".to_string(), py.None().bind(py).clone())]);
            let template = "{{ foo|bar:99999999999999999 }}";
            let mut parser = Parser::new_with_filters(py, template.into(), filters);
            let nodes = parser.parse().unwrap();

            let foo = TagElement::Variable(Variable::Variable((3, 3)));
            let num = Argument {
                at: (11, 17),
                argument_type: ArgumentType::Int("99999999999999999".parse::<BigInt>().unwrap()),
            };
            let external = get_external_filter(&nodes[0]);
            assert!(external.is_none(py));
            let bar = Node::Filter(Box::new(Filter {
                at: (7, 3),
                all_at: (3, 7),
                left: foo,
                filter: FilterType::External(ExternalFilter {
                    filter: external,
                    argument: Some(num),
                    at: (7, 3),
                }),
            }));
            assert_eq!(nodes, vec![bar]);
        });
    }

    #[test]
    fn test_filter_argument_invalid_number() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{{ foo|bar:9.9.9 }}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(error, ParseError::InvalidNumber { at: (11, 5).into() });
        });
    }

    #[test]
    fn test_filter_parse_addslashes() {
        Python::initialize();

        Python::attach(|py| {
            let engine = Arc::new(Engine::empty());
            let template_string = "{{ foo|addslashes }}".to_string();
            let context = PyDict::new(py);
            context.set_item("bar", "").unwrap();
            let template = Template::new_from_string(py, template_string, engine.clone()).unwrap();
            let result = template
                .py_render(py, Some(context.into_any()), None)
                .unwrap();

            assert_eq!(result, "");

            let context = PyDict::new(py);
            context.set_item("foo", "").unwrap();
            let template_string = "{{ foo|addslashes:invalid }}".to_string();
            let error = Template::new_from_string(py, template_string, engine).unwrap_err();

            let error_string = format!("{error}");
            assert!(error_string.contains("addslashes filter does not take an argument"));
        });
    }

    #[test]
    fn test_filter_default() {
        Python::initialize();

        Python::attach(|py| {
            let template = TemplateString("{{ foo|default:baz }}");
            let mut parser = Parser::new(py, template, Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let foo = TagElement::Variable(Variable::Variable((3, 3)));
            let baz_at = (15, 3);
            let baz = Variable::Variable(baz_at);
            let bar = Node::Filter(Box::new(Filter {
                at: (7, 7),
                all_at: (3, 11),
                left: foo,
                filter: FilterType::Default(DefaultFilter::new(
                    Argument {
                        at: (15, 3),
                        argument_type: ArgumentType::Variable(baz),
                    },
                    (7, 7),
                )),
            }));
            assert_eq!(nodes, vec![bar]);
            assert_eq!(
                PartsIterator::new(template, baz_at).collect::<Vec<_>>(),
                vec![("baz", (15, 3))]
            );
        });
    }

    #[test]
    fn test_filter_default_missing_argument() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{{ foo|default|baz }}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(error, ParseError::MissingArgument { at: (7, 7).into() });
        });
    }

    #[test]
    fn test_filter_lower_unexpected_argument() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{{ foo|lower:baz }}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(
                error,
                ParseError::UnexpectedArgument {
                    filter: "lower",
                    at: (13, 3).into()
                }
            );
        });
    }

    #[test]
    fn test_variable_lexer_error() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{{ _foo }}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(
                error,
                ParseError::VariableError(
                    LexerError::InvalidVariableName { at: (3, 4).into() }.into()
                )
            );
        });
    }

    #[test]
    fn test_parse_empty_tag() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{%  %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(
                error,
                ParseError::BlockError(TagLexerError::EmptyTag { at: (0, 6).into() })
            );
        });
    }

    #[test]
    fn test_block_error() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url'foo' %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(
                error,
                ParseError::BlockError(TagLexerError::InvalidTagName { at: (3, 8).into() })
            );
        });
    }

    #[test]
    fn test_parse_url_tag() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url 'some-url-name' %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 25),
                view_name: TagElement::Text(Text { at: (8, 13) }),
                args: vec![],
                kwargs: vec![],
                asvar: None,
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_view_name_translated() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url _('some-url-name') %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 28),
                view_name: TagElement::TranslatedText(Text { at: (10, 13) }),
                args: vec![],
                kwargs: vec![],
                asvar: None,
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_view_name_variable() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url some_view_name %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 24),
                view_name: TagElement::Variable(Variable::Variable((7, 14))),
                args: vec![],
                kwargs: vec![],
                asvar: None,
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_view_name_filter() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url some_view_name|default:'home' %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let some_view_name = TagElement::Variable(Variable::Variable((7, 14)));
            let home = Text { at: (31, 4) };
            let default = Box::new(Filter {
                at: (22, 7),
                all_at: (7, 22),
                left: some_view_name,
                filter: FilterType::Default(DefaultFilter::new(
                    Argument {
                        at: (30, 6),
                        argument_type: ArgumentType::Text(home),
                    },
                    (22, 7),
                )),
            });
            let url = Node::Tag(Tag::Url(Url {
                at: (0, 39),
                view_name: TagElement::Filter(default),
                args: vec![],
                kwargs: vec![],
                asvar: None,
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_no_arguments() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(error, ParseError::UrlTagNoArguments { at: (0, 9).into() });
        });
    }

    #[test]
    fn test_parse_url_view_name_integer() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url 64 %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 12),
                view_name: TagElement::Int(64.into()),
                args: vec![],
                kwargs: vec![],
                asvar: None,
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_arguments() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url some_view_name 'foo' bar|default:'home' 64 5.7 _(\"spam\") %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 66),
                view_name: TagElement::Variable(Variable::Variable((7, 14))),
                args: vec![
                    TagElement::Text(Text { at: (23, 3) }),
                    TagElement::Filter(Box::new(Filter {
                        at: (32, 7),
                        all_at: (28, 11),
                        left: TagElement::Variable(Variable::Variable((28, 3))),
                        filter: FilterType::Default(DefaultFilter::new(
                            Argument {
                                at: (40, 6),
                                argument_type: ArgumentType::Text(Text { at: (41, 4) }),
                            },
                            (32, 7),
                        )),
                    })),
                    TagElement::Int(64.into()),
                    TagElement::Float(5.7),
                    TagElement::TranslatedText(Text { at: (57, 4) }),
                ],
                kwargs: vec![],
                asvar: None,
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_kwargs() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url some_view_name foo='foo' extra=-64 %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 44),
                view_name: TagElement::Variable(Variable::Variable((7, 14))),
                args: vec![],
                kwargs: vec![
                    ("foo".to_string(), TagElement::Text(Text { at: (27, 3) })),
                    ("extra".to_string(), TagElement::Int((-64).into())),
                ],
                asvar: None,
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_arguments_as_variable() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url some_view_name 'foo' as some_url %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 42),
                view_name: TagElement::Variable(Variable::Variable((7, 14))),
                args: vec![TagElement::Text(Text { at: (23, 3) })],
                kwargs: vec![],
                asvar: Some("some_url".to_string()),
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_kwargs_as_variable() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url some_view_name foo='foo' as some_url %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 46),
                view_name: TagElement::Variable(Variable::Variable((7, 14))),
                args: vec![],
                kwargs: vec![("foo".to_string(), TagElement::Text(Text { at: (27, 3) }))],
                asvar: Some("some_url".to_string()),
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_arguments_last_variables() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url some_view_name 'foo' arg arg2 %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let nodes = parser.parse().unwrap();

            let url = Node::Tag(Tag::Url(Url {
                at: (0, 39),
                view_name: TagElement::Variable(Variable::Variable((7, 14))),
                args: vec![
                    TagElement::Text(Text { at: (23, 3) }),
                    TagElement::Variable(Variable::Variable((28, 3))),
                    TagElement::Variable(Variable::Variable((32, 4))),
                ],
                kwargs: vec![],
                asvar: None,
            }));

            assert_eq!(nodes, vec![url]);
        });
    }

    #[test]
    fn test_parse_url_tag_mixed_args_kwargs() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url some_view_name 'foo' arg name=arg2 %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(
                error,
                ParseError::MixedArgsKwargs {
                    at: (0, template.len()).into()
                }
            );
        });
    }

    #[test]
    fn test_parse_url_tag_invalid_number() {
        Python::initialize();

        Python::attach(|py| {
            let template = "{% url foo 9.9.9 %}";
            let mut parser = Parser::new(py, template.into(), Engine::empty().into(), None);
            let error = parser.parse().unwrap_err().unwrap_parse_error();
            assert_eq!(error, ParseError::InvalidNumber { at: (11, 5).into() });
        });
    }

    #[test]
    fn test_filter_type_partial_eq() {
        Python::initialize();

        Python::attach(|py| {
            assert_eq!(
                FilterType::Lower(LowerFilter),
                FilterType::Lower(LowerFilter)
            );
            assert_ne!(
                FilterType::External(ExternalFilter::new(py.None(), None, (0, 3))),
                FilterType::External(ExternalFilter::new(py.None(), None, (0, 3)))
            );
            assert_ne!(
                FilterType::Lower(LowerFilter),
                FilterType::Default(DefaultFilter::new(
                    Argument {
                        at: (0, 3),
                        argument_type: ArgumentType::Float(1.0)
                    },
                    (0, 7)
                ))
            );
        });
    }

    #[test]
    fn test_simple_tag_partial_eq() {
        Python::initialize();

        Python::attach(|py| {
            let func: Arc<Py<PyAny>> = PyDict::new(py).into_any().unbind().into();
            let at = (0, 1);
            let takes_context = true;
            assert_eq!(
                SimpleTag {
                    func: func.clone(),
                    at,
                    takes_context,
                    args: Vec::new(),
                    kwargs: Vec::new(),
                    target_var: Some("foo".to_string()),
                },
                SimpleTag {
                    func,
                    at,
                    takes_context,
                    args: Vec::new(),
                    kwargs: Vec::new(),
                    target_var: Some("foo".to_string()),
                },
            );
        });
    }

    #[test]
    fn test_simple_block_tag_partial_eq() {
        Python::initialize();

        Python::attach(|py| {
            let func: Arc<Py<PyAny>> = PyDict::new(py).into_any().unbind().into();
            let at = (0, 1);
            let takes_context = true;
            assert_eq!(
                SimpleBlockTag {
                    func: func.clone(),
                    at,
                    takes_context,
                    args: Vec::new(),
                    kwargs: Vec::new(),
                    nodes: Vec::new(),
                    target_var: Some("foo".to_string()),
                },
                SimpleBlockTag {
                    func,
                    at,
                    takes_context,
                    args: Vec::new(),
                    kwargs: Vec::new(),
                    nodes: Vec::new(),
                    target_var: Some("foo".to_string()),
                },
            );
        });
    }

    #[test]
    fn test_include_tag_partial_eq() {
        Python::initialize();

        Python::attach(|_| {
            let engine: Arc<Engine> = Engine::empty().into();
            let template_name = IncludeTemplateName::Variable(TagElement::Float(1.1));
            assert_eq!(
                Include {
                    template_name: template_name.clone(),
                    origin: None,
                    only: false,
                    forloop: false,
                    kwargs: Vec::new(),
                    engine: engine.clone(),
                },
                Include {
                    template_name,
                    origin: None,
                    only: false,
                    forloop: false,
                    kwargs: Vec::new(),
                    engine,
                },
            );
        });
    }

    #[test]
    fn test_extends_tag_partial_eq() {
        Python::initialize();

        Python::attach(|_| {
            let engine: Arc<Engine> = Engine::empty().into();
            let template_name = IncludeTemplateName::Variable(TagElement::Float(1.1));
            assert_eq!(
                Extends {
                    template_name: template_name.clone(),
                    origin: None,
                    engine: engine.clone(),
                    blocks: HashMap::new(),
                },
                Extends {
                    template_name,
                    origin: None,
                    engine,
                    blocks: HashMap::new(),
                },
            );
        });
    }
}
