use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use miette::NamedSource;
use num_bigint::{BigInt, Sign};
use num_traits::cast::ToPrimitive;
use pyo3::exceptions::{PyAttributeError, PyTypeError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::{MutexExt, PyOnceLock};
use pyo3::types::{PyBool, PyDict, PyList, PyNone, PyString, PyTuple};

use crate::render::lorem::{COMMON_WORDS_LEN, paragraphs, words};
use dtl_lexer::tag::lorem::LoremMethod;
use dtl_lexer::types::{At, TemplateString};

use super::types::{
    AsBorrowedContent, BlockData, Content, ContentString, Context, IncludeTemplateKey, PyContent,
    PyContext,
};
use super::{
    Evaluate, FileName, Render, RenderResult, Resolve, ResolveContent, ResolveFailures,
    ResolveResult, StringIfInvalid,
};
use crate::error::{AnnotatePyErr, PyRenderError, RenderError, TupleUnpackError};
use crate::parse::{
    Block, CsrfToken, Cycle, CycleValue, Extends, FirstOf, For, GetBlocks, IfCondition, Include,
    IncludeTemplateName, Lorem, NamedCycle, Node, Now, SilentNamedCycle, SimpleBlockTag,
    SimpleCycle, SimpleTag, Tag, TagElement, Url,
};
use crate::path::construct_relative_path;
use crate::template::django_rusty_templates::{
    NoReverseMatch, Template, TemplateDoesNotExist, TemplateSyntaxError, get_template,
};
use crate::types::Variable;
use crate::utils::PyResultMethods;

static PATH_LIKE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static PROMISE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static REVERSE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static WARNINGS_WARN: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static DJANGO_DATEFORMAT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static DJANGO_FORMATS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static DJANGO_SETTINGS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static DJANGO_TIMEZONE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

fn current_app(py: Python, request: Option<&Py<PyAny>>) -> PyResult<Py<PyAny>> {
    let Some(request) = request else {
        return Ok(py.None());
    };
    if let Ok(current_app) = request
        .getattr(py, "current_app")
        .ok_or_isinstance_of::<PyAttributeError>(py)?
    {
        return Ok(current_app);
    }
    match request
        .getattr(py, "resolver_match")
        .ok_or_isinstance_of::<PyAttributeError>(py)?
    {
        Ok(resolver_match) if !resolver_match.is_none(py) => {
            resolver_match.getattr(py, "namespace")
        }
        _ => Ok(py.None()),
    }
}

impl Resolve for Url {
    fn resolve<'t, 'py>(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        failures: ResolveFailures,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> ResolveResult<'t, 'py> {
        let is_variable = matches!(self.view_name, TagElement::Variable(_));
        let mut lookup_failure = None;
        let view_name = match self.view_name.resolve(
            py,
            template,
            template_name,
            context,
            // Raise to keep the failed lookup for annotating `NoReverseMatch`.
            if is_variable {
                ResolveFailures::Raise
            } else {
                failures
            },
            string_if_invalid,
        ) {
            Err(PyRenderError::RenderError(RenderError::VariableDoesNotExist(failure)))
                if is_variable =>
            {
                lookup_failure = Some(failure);
                "".as_content()
            }
            view_name => view_name?.into_content(),
        };
        let reverse = REVERSE.import(py, "django.urls", "reverse")?;

        let current_app = current_app(py, context.request.as_ref())?;
        let url = if self.kwargs.is_empty() {
            let py_args = PyList::empty(py);
            for arg in &self.args {
                py_args.append(
                    arg.resolve(
                        py,
                        template,
                        template_name,
                        context,
                        failures,
                        string_if_invalid,
                    )?
                    .into_content(),
                )?;
            }
            reverse.call1((
                view_name,
                py.None(),
                py_args.to_tuple(),
                py.None(),
                current_app,
            ))
        } else {
            let kwargs = PyDict::new(py);
            for (key, value) in &self.kwargs {
                kwargs.set_item(
                    key,
                    value
                        .resolve(
                            py,
                            template,
                            template_name,
                            context,
                            failures,
                            string_if_invalid,
                        )?
                        .into_content(),
                )?;
            }
            reverse.call1((view_name, py.None(), py.None(), kwargs, current_app))
        };
        let url = match url {
            Ok(url) => Ok(url),
            Err(error) => Err(match lookup_failure {
                Some(failure) => {
                    let key_at = (failure.key_at.offset(), failure.key_at.len());
                    error.annotate(py, key_at, &failure.to_string(), template)
                }
                None => error.annotate(py, self.at, "here", template),
            }),
        };
        Ok(ResolveContent::Content(match &self.asvar {
            None => Content::Py(PyContent {
                content: url?,
                at: self.at,
            }),
            Some(variable) => {
                if let Ok(url) = url.ok_or_isinstance_of::<NoReverseMatch>(py)? {
                    context.insert(variable.clone(), url);
                } else {
                    context.insert(variable.clone(), intern!(py, "").clone().into_any());
                }
                "".as_content()
            }
        }))
    }
}

impl Evaluate for Content<'_, '_> {
    fn evaluate(
        &self,
        _py: Python<'_>,
        _template: TemplateString<'_>,
        _template_name: &FileName,
        _context: &mut Context,
        _string_if_invalid: StringIfInvalid<'_>,
    ) -> Option<bool> {
        Some(match self {
            Self::Py(PyContent { content: obj, .. }) => obj.is_truthy().unwrap_or(false),
            Self::String(s) => !s.as_raw().is_empty(),
            Self::Float(f) => *f != 0.0,
            Self::Int(n) => *n != BigInt::ZERO,
            Self::Bool(b) => *b,
        })
    }
}

trait PyCmp<T> {
    fn eq(&self, other: &T) -> bool;

    fn ne(&self, other: &T) -> bool {
        !self.eq(other)
    }

    fn lt(&self, other: &T) -> bool;

    fn gt(&self, other: &T) -> bool;

    fn lte(&self, other: &T) -> bool;

    fn gte(&self, other: &T) -> bool;
}

impl PyCmp<Content<'_, '_>> for Content<'_, '_> {
    fn eq(&self, other: &Content<'_, '_>) -> bool {
        match (self, other) {
            (
                Self::Py(PyContent { content: obj, .. }),
                Content::Py(PyContent { content: other, .. }),
            ) => obj.eq(other).unwrap_or(false),
            (Self::Py(PyContent { content: obj, .. }), Content::Float(other)) => {
                obj.eq(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Int(other)) => {
                obj.eq(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Bool(other)) => {
                obj.eq(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::String(other)) => {
                obj.eq(other.as_raw()).unwrap_or(false)
            }
            (Self::Float(obj), Content::Py(PyContent { content: other, .. })) => {
                other.eq(obj).unwrap_or(false)
            }
            (Self::Int(obj), Content::Py(PyContent { content: other, .. })) => {
                other.eq(obj).unwrap_or(false)
            }
            (Self::String(obj), Content::Py(PyContent { content: other, .. })) => {
                other.eq(obj.as_raw()).unwrap_or(false)
            }
            (Self::Bool(obj), Content::Py(PyContent { content: other, .. })) => {
                other.eq(obj).unwrap_or(false)
            }
            (Self::Float(obj), Content::Float(other)) => obj == other,
            (Self::Int(obj), Content::Int(other)) => obj == other,
            (Self::Int(obj), Content::Bool(other)) => {
                u8::try_from(obj).is_ok_and(|o| o == u8::from(*other))
            }
            (Self::Bool(obj), Content::Int(other)) => {
                u8::try_from(other).is_ok_and(|o| o == u8::from(*obj))
            }
            (Self::Float(obj), Content::Int(other)) => {
                match other.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY | f64::NEG_INFINITY => false,
                    other => *obj == other,
                }
            }
            (Self::Int(obj), Content::Float(other)) => {
                match obj.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY | f64::NEG_INFINITY => false,
                    obj => obj == *other,
                }
            }
            (Self::Float(obj), Content::Bool(other)) => match other {
                true => *obj == 1.0,
                false => *obj == 0.0,
            },
            (Self::Bool(obj), Content::Float(other)) => match obj {
                true => *other == 1.0,
                false => *other == 0.0,
            },
            (Self::String(obj), Content::String(other)) => obj.as_raw() == other.as_raw(),
            (Self::Bool(obj), Content::Bool(other)) => obj == other,
            _ => false,
        }
    }

    fn lt(&self, other: &Content<'_, '_>) -> bool {
        match (self, other) {
            (
                Self::Py(PyContent { content: obj, .. }),
                Content::Py(PyContent { content: other, .. }),
            ) => obj.lt(other).unwrap_or(false),
            (Self::Py(PyContent { content: obj, .. }), Content::Float(other)) => {
                obj.lt(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Int(other)) => {
                obj.lt(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Bool(other)) => {
                obj.lt(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::String(other)) => {
                obj.lt(other.as_raw()).unwrap_or(false)
            }
            (Self::Float(obj), Content::Py(PyContent { content: other, .. })) => {
                other.gt(obj).unwrap_or(false)
            }
            (Self::Int(obj), Content::Py(PyContent { content: other, .. })) => {
                other.gt(obj).unwrap_or(false)
            }
            (Self::String(obj), Content::Py(PyContent { content: other, .. })) => {
                other.gt(obj.as_raw()).unwrap_or(false)
            }
            (Self::Bool(obj), Content::Py(PyContent { content: other, .. })) => {
                other.gt(obj).unwrap_or(false)
            }
            (Self::Float(obj), Content::Float(other)) => obj < other,
            (Self::Int(obj), Content::Int(other)) => obj < other,
            (Self::Int(obj), Content::Bool(other)) => match obj.sign() {
                Sign::Minus => true,
                _ => u8::try_from(obj).is_ok_and(|o| o < u8::from(*other)),
            },
            (Self::Bool(obj), Content::Int(other)) => match other.sign() {
                Sign::Minus => false,
                _ => u8::try_from(other).map_or(true, |o| o > u8::from(*obj)),
            },
            (Self::Float(obj), Content::Int(other)) => {
                match other.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY => obj.is_finite() || *obj == f64::NEG_INFINITY,
                    f64::NEG_INFINITY => *obj == f64::NEG_INFINITY,
                    other => *obj < other,
                }
            }
            (Self::Int(obj), Content::Float(other)) => {
                match obj.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY => *other == f64::INFINITY,
                    f64::NEG_INFINITY => other.is_finite() || *other == f64::INFINITY,
                    obj => obj < *other,
                }
            }
            (Self::Float(obj), Content::Bool(other)) => match other {
                true => *obj < 1.0,
                false => *obj < 0.0,
            },
            (Self::Bool(obj), Content::Float(other)) => match obj {
                true => *other > 1.0,
                false => *other > 0.0,
            },
            (Self::String(obj), Content::String(other)) => obj.as_raw() < other.as_raw(),
            (Self::Bool(obj), Content::Bool(other)) => obj < other,
            _ => false,
        }
    }

    fn gt(&self, other: &Content<'_, '_>) -> bool {
        match (self, other) {
            (
                Self::Py(PyContent { content: obj, .. }),
                Content::Py(PyContent { content: other, .. }),
            ) => obj.gt(other).unwrap_or(false),
            (Self::Py(PyContent { content: obj, .. }), Content::Float(other)) => {
                obj.gt(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Int(other)) => {
                obj.gt(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Bool(other)) => {
                obj.gt(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::String(other)) => {
                obj.gt(other.as_raw()).unwrap_or(false)
            }
            (Self::Float(obj), Content::Py(PyContent { content: other, .. })) => {
                other.lt(obj).unwrap_or(false)
            }
            (Self::Int(obj), Content::Py(PyContent { content: other, .. })) => {
                other.lt(obj).unwrap_or(false)
            }
            (Self::String(obj), Content::Py(PyContent { content: other, .. })) => {
                other.lt(obj.as_raw()).unwrap_or(false)
            }
            (Self::Bool(obj), Content::Py(PyContent { content: other, .. })) => {
                other.lt(obj).unwrap_or(false)
            }
            (Self::Float(obj), Content::Float(other)) => obj > other,
            (Self::Int(obj), Content::Int(other)) => obj > other,
            (Self::Int(obj), Content::Bool(other)) => match obj.sign() {
                Sign::Minus => false,
                _ => u8::try_from(obj).map_or(true, |o| o > u8::from(*other)),
            },
            (Self::Bool(obj), Content::Int(other)) => match other.sign() {
                Sign::Minus => true,
                _ => u8::try_from(other).is_ok_and(|o| o < u8::from(*obj)),
            },
            (Self::Float(obj), Content::Int(other)) => {
                match other.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY => *obj == f64::INFINITY,
                    f64::NEG_INFINITY => obj.is_finite() || *obj == f64::INFINITY,
                    other => *obj > other,
                }
            }
            (Self::Int(obj), Content::Float(other)) => {
                match obj.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY => other.is_finite() || *other == f64::NEG_INFINITY,
                    f64::NEG_INFINITY => *other == f64::NEG_INFINITY,
                    obj => obj > *other,
                }
            }
            (Self::Float(obj), Content::Bool(other)) => match other {
                true => *obj > 1.0,
                false => *obj > 0.0,
            },
            (Self::Bool(obj), Content::Float(other)) => match obj {
                true => *other < 1.0,
                false => *other < 0.0,
            },
            (Self::String(obj), Content::String(other)) => obj.as_raw() > other.as_raw(),
            (Self::Bool(obj), Content::Bool(other)) => obj > other,
            _ => false,
        }
    }

    fn lte(&self, other: &Content<'_, '_>) -> bool {
        match (self, other) {
            (
                Self::Py(PyContent { content: obj, .. }),
                Content::Py(PyContent { content: other, .. }),
            ) => obj.le(other).unwrap_or(false),
            (Self::Py(PyContent { content: obj, .. }), Content::Float(other)) => {
                obj.le(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Int(other)) => {
                obj.le(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Bool(other)) => {
                obj.le(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::String(other)) => {
                obj.le(other.as_raw()).unwrap_or(false)
            }
            (Self::Float(obj), Content::Py(PyContent { content: other, .. })) => {
                other.ge(obj).unwrap_or(false)
            }
            (Self::Int(obj), Content::Py(PyContent { content: other, .. })) => {
                other.ge(obj).unwrap_or(false)
            }
            (Self::Bool(obj), Content::Py(PyContent { content: other, .. })) => {
                other.ge(obj).unwrap_or(false)
            }
            (Self::String(obj), Content::Py(PyContent { content: other, .. })) => {
                other.ge(obj.as_raw()).unwrap_or(false)
            }
            (Self::Float(obj), Content::Float(other)) => obj <= other,
            (Self::Int(obj), Content::Int(other)) => obj <= other,
            (Self::Int(obj), Content::Bool(other)) => match obj.sign() {
                Sign::Minus => true,
                _ => u8::try_from(obj).is_ok_and(|o| o <= u8::from(*other)),
            },
            (Self::Bool(obj), Content::Int(other)) => match other.sign() {
                Sign::Minus => false,
                _ => u8::try_from(other).map_or(true, |o| o >= u8::from(*obj)),
            },
            (Self::Float(obj), Content::Int(other)) => {
                match other.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY => obj.is_finite() || *obj == f64::NEG_INFINITY,
                    f64::NEG_INFINITY => *obj == f64::NEG_INFINITY,
                    other => *obj <= other,
                }
            }
            (Self::Int(obj), Content::Float(other)) => {
                match obj.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY => *other == f64::INFINITY,
                    f64::NEG_INFINITY => other.is_finite() || *other == f64::INFINITY,
                    obj => obj <= *other,
                }
            }
            (Self::Float(obj), Content::Bool(other)) => match other {
                true => *obj <= 1.0,
                false => *obj <= 0.0,
            },
            (Self::Bool(obj), Content::Float(other)) => match obj {
                true => *other >= 1.0,
                false => *other >= 0.0,
            },
            (Self::String(obj), Content::String(other)) => obj.as_raw() <= other.as_raw(),
            (Self::Bool(obj), Content::Bool(other)) => obj <= other,
            _ => false,
        }
    }

    fn gte(&self, other: &Content<'_, '_>) -> bool {
        match (self, other) {
            (
                Self::Py(PyContent { content: obj, .. }),
                Content::Py(PyContent { content: other, .. }),
            ) => obj.ge(other).unwrap_or(false),
            (Self::Py(PyContent { content: obj, .. }), Content::Float(other)) => {
                obj.ge(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Int(other)) => {
                obj.ge(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::Bool(other)) => {
                obj.ge(other).unwrap_or(false)
            }
            (Self::Py(PyContent { content: obj, .. }), Content::String(other)) => {
                obj.ge(other.as_raw()).unwrap_or(false)
            }
            (Self::Float(obj), Content::Py(PyContent { content: other, .. })) => {
                other.le(obj).unwrap_or(false)
            }
            (Self::Int(obj), Content::Py(PyContent { content: other, .. })) => {
                other.le(obj).unwrap_or(false)
            }
            (Self::Bool(obj), Content::Py(PyContent { content: other, .. })) => {
                other.le(obj).unwrap_or(false)
            }
            (Self::String(obj), Content::Py(PyContent { content: other, .. })) => {
                other.le(obj.as_raw()).unwrap_or(false)
            }
            (Self::Float(obj), Content::Float(other)) => obj >= other,
            (Self::Int(obj), Content::Int(other)) => obj >= other,
            (Self::Int(obj), Content::Bool(other)) => match obj.sign() {
                Sign::Minus => false,
                _ => u8::try_from(obj).map_or(true, |o| o >= u8::from(*other)),
            },
            (Self::Bool(obj), Content::Int(other)) => match other.sign() {
                Sign::Minus => true,
                _ => u8::try_from(other).is_ok_and(|o| o <= u8::from(*obj)),
            },
            (Self::Float(obj), Content::Int(other)) => {
                match other.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY => *obj == f64::INFINITY,
                    f64::NEG_INFINITY => obj.is_finite() || *obj == f64::INFINITY,
                    other => *obj >= other,
                }
            }
            (Self::Int(obj), Content::Float(other)) => {
                match obj.to_f64().expect("BigInt to f64 is always possible") {
                    f64::INFINITY => other.is_finite() || *other == f64::NEG_INFINITY,
                    f64::NEG_INFINITY => *other == f64::NEG_INFINITY,
                    obj => obj >= *other,
                }
            }
            (Self::Float(obj), Content::Bool(other)) => match other {
                true => *obj >= 1.0,
                false => *obj >= 0.0,
            },
            (Self::Bool(obj), Content::Float(other)) => match obj {
                true => *other <= 1.0,
                false => *other <= 0.0,
            },
            (Self::String(obj), Content::String(other)) => obj.as_raw() >= other.as_raw(),
            (Self::Bool(obj), Content::Bool(other)) => obj >= other,
            _ => false,
        }
    }
}

impl PyCmp<Self> for Option<Content<'_, '_>> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (None, None) => true,
            (Some(obj), Some(other)) => obj.eq(other),
            (Some(obj), None) | (None, Some(obj)) => match obj {
                Content::Py(PyContent { content: obj, .. }) => {
                    obj.eq(PyNone::get(obj.py())).unwrap_or(false)
                }
                _ => false,
            },
        }
    }

    fn lt(&self, other: &Self) -> bool {
        match (self, other) {
            (Some(obj), Some(other)) => obj.lt(other),
            _ => false,
        }
    }

    fn gt(&self, other: &Self) -> bool {
        match (self, other) {
            (Some(obj), Some(other)) => obj.gt(other),
            _ => false,
        }
    }

    fn lte(&self, other: &Self) -> bool {
        match (self, other) {
            (Some(obj), Some(other)) => obj.lte(other),
            _ => false,
        }
    }

    fn gte(&self, other: &Self) -> bool {
        match (self, other) {
            (Some(obj), Some(other)) => obj.gte(other),
            _ => false,
        }
    }
}

trait Contains<T> {
    fn contains(&self, other: T) -> Option<bool>;
}

impl Contains<Option<Content<'_, '_>>> for Content<'_, '_> {
    fn contains(&self, other: Option<Content<'_, '_>>) -> Option<bool> {
        match other {
            None => match self {
                Self::Py(PyContent { content: obj, .. }) => {
                    obj.contains(PyNone::get(obj.py())).ok()
                }
                _ => None,
            },
            Some(Content::Py(PyContent { content: other, .. })) => {
                let obj = self.to_py(other.py());
                obj.contains(other).ok()
            }
            Some(Content::String(other)) => match self {
                Self::String(obj) => Some(obj.as_raw().contains(other.as_raw().as_ref())),
                Self::Int(_) | Self::Float(_) | Self::Bool(_) => None,
                Self::Py(PyContent { content: obj, .. }) => obj.contains(other).ok(),
            },
            Some(Content::Int(n)) => match self {
                Self::Py(PyContent { content: obj, .. }) => obj.contains(n).ok(),
                _ => None,
            },
            Some(Content::Float(f)) => match self {
                Self::Py(PyContent { content: obj, .. }) => obj.contains(f).ok(),
                _ => None,
            },
            Some(Content::Bool(b)) => match self {
                Self::Py(PyContent { content: obj, .. }) => obj.contains(b).ok(),
                _ => None,
            },
        }
    }
}

trait ResolveTuple<'t, 'py> {
    fn resolve(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> Result<(Option<Content<'t, 'py>>, Option<Content<'t, 'py>>), PyRenderError>;
}

impl<'t, 'py> ResolveTuple<'t, 'py> for (IfCondition, IfCondition) {
    fn resolve(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> Result<(Option<Content<'t, 'py>>, Option<Content<'t, 'py>>), PyRenderError> {
        const IGNORE: ResolveFailures = ResolveFailures::IgnoreVariableDoesNotExist;
        Ok(match self {
            (IfCondition::Variable(l), IfCondition::Variable(r)) => {
                let left = l.resolve(
                    py,
                    template,
                    template_name,
                    context,
                    IGNORE,
                    string_if_invalid,
                )?;
                let right = r.resolve(
                    py,
                    template,
                    template_name,
                    context,
                    IGNORE,
                    string_if_invalid,
                )?;
                (left.maybe_content(), right.maybe_content())
            }
            (IfCondition::Variable(l), r) => {
                let left = l.resolve(
                    py,
                    template,
                    template_name,
                    context,
                    IGNORE,
                    string_if_invalid,
                )?;
                let right = r
                    .evaluate(py, template, template_name, context, string_if_invalid)
                    .expect("Right cannot be an expression that evaluates to None");
                (left.maybe_content(), Some(Content::Bool(right)))
            }
            (l, IfCondition::Variable(r)) => {
                let left = l
                    .evaluate(py, template, template_name, context, string_if_invalid)
                    .expect("Left cannot be an expression that evaluates to None");
                let right = r.resolve(
                    py,
                    template,
                    template_name,
                    context,
                    IGNORE,
                    string_if_invalid,
                )?;
                (Some(Content::Bool(left)), right.maybe_content())
            }
            (l, r) => {
                let left = l
                    .evaluate(py, template, template_name, context, string_if_invalid)
                    .expect("Left cannot be an expression that evaluates to None");
                let right = r
                    .evaluate(py, template, template_name, context, string_if_invalid)
                    .expect("Right cannot be an expression that evaluates to None");
                (Some(Content::Bool(left)), Some(Content::Bool(right)))
            }
        })
    }
}

impl Evaluate for IfCondition {
    #[allow(clippy::too_many_lines)]
    fn evaluate(
        &self,
        py: Python<'_>,
        template: TemplateString<'_>,
        template_name: &FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'_>,
    ) -> Option<bool> {
        Some(match self {
            Self::Variable(v) => {
                v.evaluate(py, template, template_name, context, string_if_invalid)?
            }
            Self::And(inner) => {
                let left = inner
                    .0
                    .evaluate(py, template, template_name, context, string_if_invalid)
                    .unwrap_or(false);
                let right = inner
                    .1
                    .evaluate(py, template, template_name, context, string_if_invalid)
                    .unwrap_or(false);
                left && right
            }
            Self::Or(inner) => {
                let left =
                    inner
                        .0
                        .evaluate(py, template, template_name, context, string_if_invalid);
                let right =
                    inner
                        .1
                        .evaluate(py, template, template_name, context, string_if_invalid);
                left.is_some_and(|left| left || right.unwrap_or(false))
            }
            Self::Not(inner) => inner
                .evaluate(py, template, template_name, context, string_if_invalid)
                .is_some_and(|b| !b),
            Self::Equal(inner) => inner
                .resolve(py, template, template_name, context, string_if_invalid)
                .is_ok_and(|(l, r)| l.eq(&r)),
            Self::NotEqual(inner) => inner
                .resolve(py, template, template_name, context, string_if_invalid)
                .is_ok_and(|(l, r)| l.ne(&r)),
            Self::LessThan(inner) => inner
                .resolve(py, template, template_name, context, string_if_invalid)
                .is_ok_and(|(l, r)| l.lt(&r)),
            Self::GreaterThan(inner) => inner
                .resolve(py, template, template_name, context, string_if_invalid)
                .is_ok_and(|(l, r)| l.gt(&r)),
            Self::LessThanEqual(inner) => inner
                .resolve(py, template, template_name, context, string_if_invalid)
                .is_ok_and(|(l, r)| l.lte(&r)),
            Self::GreaterThanEqual(inner) => inner
                .resolve(py, template, template_name, context, string_if_invalid)
                .is_ok_and(|(l, r)| l.gte(&r)),
            Self::In(inner) => {
                match inner.resolve(py, template, template_name, context, string_if_invalid) {
                    Ok((l, Some(r))) => r.contains(l).unwrap_or(false),
                    _ => false,
                }
            }
            Self::NotIn(inner) => {
                match inner.resolve(py, template, template_name, context, string_if_invalid) {
                    Ok((l, Some(r))) => !(r.contains(l).unwrap_or(true)),
                    _ => false,
                }
            }
            Self::Is(inner) => {
                let Ok(inner) =
                    inner.resolve(py, template, template_name, context, string_if_invalid)
                else {
                    return Some(false);
                };
                match inner {
                    (
                        Some(Content::Py(PyContent { content: left, .. })),
                        Some(Content::Py(PyContent { content: right, .. })),
                    ) => left.is(&right),
                    (Some(Content::Py(PyContent { content: obj, .. })), None)
                    | (None, Some(Content::Py(PyContent { content: obj, .. }))) => {
                        obj.is(PyNone::get(py).as_any())
                    }
                    (
                        Some(Content::Bool(left)),
                        Some(Content::Py(PyContent { content: right, .. })),
                    ) => right.is(PyBool::new(py, left).as_any()),
                    (None, None) => true,
                    _ => false,
                }
            }
            Self::IsNot(inner) => {
                let Ok(inner) =
                    inner.resolve(py, template, template_name, context, string_if_invalid)
                else {
                    return Some(false);
                };
                match inner {
                    (
                        Some(Content::Py(PyContent { content: left, .. })),
                        Some(Content::Py(PyContent { content: right, .. })),
                    ) => !left.is(&right),
                    (Some(Content::Bool(left)), Some(Content::Bool(right))) => left != right,
                    (Some(Content::Py(PyContent { content: obj, .. })), None)
                    | (None, Some(Content::Py(PyContent { content: obj, .. }))) => {
                        !obj.is(PyNone::get(py).as_any())
                    }
                    (
                        Some(Content::Bool(left)),
                        Some(Content::Py(PyContent { content: right, .. })),
                    ) => !right.is(PyBool::new(py, left).as_any()),
                    (
                        Some(Content::Py(PyContent { content: left, .. })),
                        Some(Content::Bool(right)),
                    ) => !left.is(PyBool::new(py, right).as_any()),
                    (None, None) => false,
                    _ => true,
                }
            }
        })
    }
}

impl Render for Tag {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        Ok(match self {
            Self::Cycle(cycle) => {
                cycle.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::Autoescape { enabled, nodes } => {
                let autoescape = context.autoescape;
                context.autoescape = enabled.into();

                let mut rendered = vec![];
                for node in nodes {
                    rendered.push(node.render(
                        py,
                        template,
                        template_name,
                        context,
                        string_if_invalid,
                    )?);
                }

                context.autoescape = autoescape;
                Cow::Owned(rendered.join(""))
            }
            Self::If {
                condition,
                truthy,
                falsey,
            } => {
                if condition
                    .evaluate(py, template, template_name, context, string_if_invalid)
                    .unwrap_or(false)
                {
                    truthy.render(py, template, template_name, context, string_if_invalid)?
                } else {
                    falsey.render(py, template, template_name, context, string_if_invalid)?
                }
            }
            Self::Block(block_tag) => {
                block_tag.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::Extends(extends_tag) => {
                extends_tag.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::For(for_tag) => {
                for_tag.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::Include(include_tag) => {
                include_tag.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::Load => Cow::Borrowed(""),
            Self::SimpleTag(simple_tag) => {
                simple_tag.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::SimpleBlockTag(simple_tag) => {
                simple_tag.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::Url(url) => {
                url.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::CsrfToken(csrf_token) => {
                csrf_token.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::Lorem(lorem) => {
                lorem.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::Comment(_) => Cow::Borrowed(""),
            Self::Now(now) => {
                now.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::FirstOf(firstof) => {
                firstof.render(py, template, template_name, context, string_if_invalid)?
            }
            Self::TemplateTag(template_tag) => Cow::Borrowed(template_tag.output()),
            Self::Translate(translate) => {
                translate.render(py, template, template_name, context, string_if_invalid)?
            }
        })
    }
}

impl For {
    fn render_python<'t>(
        &self,
        iterable: &Bound<'_, PyAny>,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let mut list: Vec<_> = match iterable.try_iter() {
            Ok(iterator) => iterator.collect(),
            // Django treats `None` as an empty sequence.
            Err(_) if iterable.is_none() => Vec::new(),
            Err(error) => {
                let error = error.annotate(py, self.iterable.at, "here", template);
                return Err(error.into());
            }
        };
        if list.is_empty() {
            return self
                .empty
                .render(py, template, template_name, context, string_if_invalid);
        }
        if self.reversed {
            list.reverse();
        }
        context.push_for_loop(list.len());
        let mut parts = Vec::new();
        for (index, values) in list.into_iter().enumerate() {
            let values = match values {
                Ok(values) => values,
                Err(error) => {
                    let error =
                        error.annotate(py, self.iterable.at, "while iterating this", template);
                    return Err(error.into());
                }
            };
            context.push_variables(
                &self.variables.names,
                self.variables.at,
                values,
                self.iterable.at,
                index,
                template,
                template_name,
            )?;
            parts.push(self.body.render(
                py,
                template,
                template_name,
                context,
                string_if_invalid,
            )?);
            context.increment_for_loop();
        }
        context.pop_variables();
        context.pop_for_loop();
        Ok(Cow::Owned(parts.join("")))
    }

    fn render_string<'t>(
        &self,
        string: &str,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        if string.is_empty() {
            return self
                .empty
                .render(py, template, template_name, context, string_if_invalid);
        }
        if self.variables.names.len() > 1 {
            return Err(RenderError::TupleUnpackError(Box::new(TupleUnpackError {
                expected_count: self.variables.names.len(),
                actual_count: 1,
                expected_at: self.variables.at.into(),
                actual_at: self.iterable.at.into(),
                src: NamedSource::new(template_name.template_name(), template.to_string()),
            }))
            .into());
        }
        let mut parts = Vec::new();
        let mut chars: Vec<_> = string.chars().collect();
        if self.reversed {
            chars.reverse();
        }

        let variable = &self.variables.names[0];
        context.push_for_loop(chars.len());
        for (index, c) in chars.into_iter().enumerate() {
            let c = PyString::new(py, &c.to_string());
            context.push_variable(variable.clone(), c.into_any(), index);
            parts.push(self.body.render(
                py,
                template,
                template_name,
                context,
                string_if_invalid,
            )?);
            context.increment_for_loop();
        }
        context.pop_variables();
        context.pop_for_loop();
        Ok(Cow::Owned(parts.join("")))
    }
}

impl Render for For {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let ResolveContent::Content(iterable) = self.iterable.iterable.resolve(
            py,
            template,
            template_name,
            context,
            ResolveFailures::Raise,
            string_if_invalid,
        )?
        else {
            return self
                .empty
                .render(py, template, template_name, context, string_if_invalid);
        };
        match iterable {
            Content::Py(PyContent {
                content: iterable, ..
            }) => self.render_python(
                &iterable,
                py,
                template,
                template_name,
                context,
                string_if_invalid,
            ),
            Content::String(s) => self.render_string(
                s.as_raw(),
                py,
                template,
                template_name,
                context,
                string_if_invalid,
            ),
            Content::Float(_) | Content::Int(_) | Content::Bool(_) => {
                unreachable!("float, int and bool literals are not iterable")
            }
        }
    }
}

enum IncludeTemplate<'py> {
    Template(Arc<Template>),
    Callable(Bound<'py, PyAny>),
}

impl<'t, 'py> IncludeTemplate<'py> {
    fn render(
        &'t self,
        py: Python<'py>,
        context: &mut Context,
        at: At,
        template: TemplateString<'t>,
        _template_name: &'t FileName,
    ) -> RenderResult<'t> {
        match self {
            Self::Template(template) => template.render(py, context).map(Cow::Owned),
            Self::Callable(callable) => {
                let py_context = build_pycontext(py, context)?;
                let result = callable.call1((py_context.clone(),));
                retrieve_context(py, py_context, context);
                match result {
                    Ok(content) => Ok(Cow::Owned(content.to_string())),
                    Err(error) => Err(error.annotate(py, at, "here", template).into()),
                }
            }
        }
    }
}

fn template_at(template_name: &IncludeTemplateName) -> At {
    match template_name {
        IncludeTemplateName::Text(text) => text.at,
        IncludeTemplateName::Variable(TagElement::Variable(Variable::Variable(at))) => *at,
        IncludeTemplateName::Variable(TagElement::Variable(Variable::ForVariable(
            for_variable,
        ))) => for_variable.at,
        IncludeTemplateName::Variable(TagElement::Filter(filter)) => filter.all_at,
        IncludeTemplateName::Relative(relative) => relative.at,
        IncludeTemplateName::Variable(_) => unreachable!(),
    }
}

fn resolve_template_name<'t, 'py>(
    py: Python<'py>,
    included_template_name: &'t IncludeTemplateName,
    template: TemplateString<'t>,
    template_name: &'t FileName,
    context: &mut Context,
    string_if_invalid: StringIfInvalid<'t>,
) -> Result<Content<'t, 'py>, PyRenderError> {
    let resolved_template_name = match included_template_name {
        IncludeTemplateName::Text(text) => text
            .resolve(
                py,
                template,
                template_name,
                context,
                ResolveFailures::Raise,
                string_if_invalid,
            )
            .expect("Text should always be resolvable"),
        IncludeTemplateName::Variable(tag_element) => tag_element.resolve(
            py,
            template,
            template_name,
            context,
            ResolveFailures::Raise,
            string_if_invalid,
        )?,
        IncludeTemplateName::Relative(relative) => ResolveContent::Content(Content::String(
            ContentString::String(Cow::Borrowed(&relative.path)),
        )),
    };
    match resolved_template_name {
        ResolveContent::Content(included_template_name) => Ok(included_template_name),
        ResolveContent::Missing(_) => {
            let error = TemplateDoesNotExist::new_err("No template names provided").annotate(
                py,
                template_at(included_template_name),
                "This variable is not in the context",
                template,
            );
            Err(error.into())
        }
    }
}

fn invalid_template_name(
    py: Python<'_>,
    template_name: &IncludeTemplateName,
    content: &str,
    template: TemplateString<'_>,
) -> PyRenderError {
    PyTypeError::new_err("Included template name must be a string or iterable of strings.")
        .annotate(
            py,
            template_at(template_name),
            &format!("invalid template name: {content}"),
            template,
        )
        .into()
}

impl Include {
    fn get_template<'t, 'py>(
        &self,
        template_name: Content<'t, 'py>,
        py: Python<'py>,
        template: TemplateString<'t>,
        context: &'t mut Context,
    ) -> Result<IncludeTemplate<'py>, PyRenderError> {
        match template_name {
            Content::String(content) => {
                let key = IncludeTemplateKey::String(content.content().to_string());
                context
                    .get_or_insert_include(py, &self.engine, &key)
                    .map(IncludeTemplate::Template)
            }
            Content::Py(PyContent { content, .. }) => {
                if let Some(render) = content.getattr_opt(intern!(py, "render"))?
                    && render.is_callable()
                {
                    Ok(IncludeTemplate::Callable(render))
                } else if content.is_instance_of::<PyString>() {
                    let template_path = content
                        .extract()
                        .expect("PyString should be compatible with Cow<str>");
                    let template_path = match construct_relative_path(
                        template_path,
                        self.origin.as_deref(),
                        template_at(&self.template_name),
                        template.0,
                    )
                    .map_err(RenderError::from)?
                    {
                        Some(path) => path.to_string(),
                        None => template_path.to_string(),
                    };
                    let key = IncludeTemplateKey::String(template_path);
                    context
                        .get_or_insert_include(py, &self.engine, &key)
                        .map(IncludeTemplate::Template)
                } else {
                    let promise = PROMISE.import(py, "django.utils.functional", "Promise")?;
                    if content.is_instance(promise)? {
                        return Err(PyTypeError::new_err(
                            "Included template name cannot be a translatable string.",
                        )
                        .annotate(
                            py,
                            template_at(&self.template_name),
                            &format!("invalid template name: {content:?}"),
                            template,
                        )
                        .into());
                    }
                    let Ok(templates) = content.extract::<Vec<String>>() else {
                        return Err(invalid_template_name(
                            py,
                            &self.template_name,
                            &format!("{content}"),
                            template,
                        ));
                    };
                    let key = IncludeTemplateKey::Vec(templates);
                    context
                        .get_or_insert_include(py, &self.engine, &key)
                        .map(IncludeTemplate::Template)
                }
            }
            Content::Int(content) => {
                return Err(invalid_template_name(
                    py,
                    &self.template_name,
                    &format!("{content}"),
                    template,
                ));
            }
            Content::Float(content) => {
                return Err(invalid_template_name(
                    py,
                    &self.template_name,
                    &format!("{content}"),
                    template,
                ));
            }
            Content::Bool(true) => {
                return Err(invalid_template_name(
                    py,
                    &self.template_name,
                    "True",
                    template,
                ));
            }
            Content::Bool(false) => {
                return Err(invalid_template_name(
                    py,
                    &self.template_name,
                    "False",
                    template,
                ));
            }
        }
        .map_err(|error| {
            error
                .annotate(py, template_at(&self.template_name), "here", template)
                .into()
        })
    }
}

impl Render for Include {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let render_context = std::mem::take(&mut context.render_context);
        let included_template_name = resolve_template_name(
            py,
            &self.template_name,
            template,
            template_name,
            context,
            string_if_invalid,
        )?;
        let include = self.get_template(included_template_name, py, template, context)?;
        let rendered = match self.only {
            false => {
                let mut names = Vec::new();
                let mut values = Vec::new();
                for (at, element) in &self.kwargs {
                    let key = template.content(*at);
                    names.push(key);

                    match element.resolve(
                        py,
                        template,
                        template_name,
                        context,
                        ResolveFailures::IgnoreVariableDoesNotExist,
                        string_if_invalid,
                    )? {
                        ResolveContent::Content(value) => values.push(value.to_py(py)),
                        ResolveContent::Missing(_) => values.push(PyString::new(py, "").into_any()),
                    }
                }
                for (key, value) in names.iter().zip(values) {
                    context.append(key.to_string(), value);
                }
                let rendered = include
                    .render(
                        py,
                        context,
                        template_at(&self.template_name),
                        template,
                        template_name,
                    )
                    .map(|content| Cow::Owned(content.into_owned()));
                for key in names {
                    context.pop_variable(key);
                }
                rendered
            }
            true => {
                let mut inner_context = HashMap::new();
                for (at, element) in &self.kwargs {
                    let key = template.content(*at).to_string();
                    if let ResolveContent::Content(value) = element.resolve(
                        py,
                        template,
                        template_name,
                        context,
                        ResolveFailures::IgnoreVariableDoesNotExist,
                        string_if_invalid,
                    )? {
                        inner_context.insert(key, value.to_py(py).unbind());
                    }
                }
                let request = context
                    .request
                    .as_ref()
                    .map(|request| request.clone_ref(py));
                let loops = match self.forloop {
                    true => context.loops.clone(),
                    false => Vec::new(),
                };
                let mut new_context =
                    Context::new(inner_context, request, context.autoescape, loops);
                include
                    .render(
                        py,
                        &mut new_context,
                        template_at(&self.template_name),
                        template,
                        template_name,
                    )
                    .map(|content| Cow::Owned(content.into_owned()))
            }
        };
        context.render_context = render_context;
        rendered
    }
}

impl Extends {
    fn load_template(
        &self,
        py: Python<'_>,
        template_path: String,
        template: TemplateString<'_>,
        context: &mut Context,
    ) -> Result<Template, PyErr> {
        if context.render_context.seen.is_none() {
            context.render_context.seen = Some(vec![]);
        }

        let seen = context
            .render_context
            .seen
            .as_mut()
            .expect("context.seen should be populated");

        if let Some(origin) = &self.origin {
            seen.push(origin.clone());
        }
        match get_template(
            self.engine.clone(),
            py,
            Cow::Owned(template_path),
            Some(seen),
        ) {
            Ok((template, origin)) => {
                seen.push(origin);
                Ok(template)
            }
            Err(error) if error.is_instance_of::<TemplateSyntaxError>(py) => Err(error),
            Err(error) => {
                Err(error.annotate(py, template_at(&self.template_name), "here", template))
            }
        }
    }

    fn get_template<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> Result<Template, PyRenderError> {
        let template_name = resolve_template_name(
            py,
            &self.template_name,
            template,
            template_name,
            context,
            string_if_invalid,
        )?;
        Ok(match template_name {
            Content::String(content) => {
                self.load_template(py, content.content().to_string(), template, context)
            }
            Content::Py(PyContent { content, .. }) => {
                if let Ok(parent) = content.extract::<Template>() {
                    Ok(parent)
                } else if let Ok(content) = content.cast::<PyString>() {
                    let template_path = content
                        .extract()
                        .expect("PyString should be compatible with Cow<str>");
                    self.load_template(py, template_path, template, context)
                } else {
                    let promise = PROMISE.import(py, "django.utils.functional", "Promise")?;
                    let path_like = PATH_LIKE.import(py, "os", "PathLike")?;
                    if content.is_instance(promise)? || content.is_instance(path_like)? {
                        let content = content.str()?;
                        let template_path = content
                            .extract()
                            .expect("PyString should be compatible with Cow<str>");
                        self.load_template(py, template_path, template, context)
                    } else {
                        return Err(invalid_template_name(
                            py,
                            &self.template_name,
                            &format!("{content}"),
                            template,
                        ));
                    }
                }
            }
            _ => unreachable!(),
        }?)
    }
}

impl Render for Extends {
    fn render<'t>(
        &self,
        py: Python,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let parent = self.get_template(py, template, template_name, context, string_if_invalid)?;
        let block_context = context.render_context.block_context.get_or_insert_default();
        let template_name = Arc::new(template_name.clone());
        for (name, block) in &self.blocks {
            block_context.push_front(
                name,
                BlockData {
                    block: block.clone(),
                    template: template.to_string().into(),
                    template_name: template_name.clone(),
                },
            );
        }

        let parent_template_name = Arc::new(parent.filename.clone());
        for node in &parent.nodes {
            match node {
                Node::Text(_)
                | Node::StringLiteral(_)
                | Node::TranslatedText(_)
                | Node::Int(_)
                | Node::Float(_) => {}
                Node::Tag(Tag::Extends(_)) => break,
                _ => {
                    for block in parent.nodes.get_blocks() {
                        block_context.push_front(
                            &block.name,
                            BlockData {
                                block: block.clone(),
                                template: parent.template.clone(),
                                template_name: parent_template_name.clone(),
                            },
                        );
                    }
                    break;
                }
            }
        }

        parent.render(py, context).map(Cow::Owned)
    }
}

impl Render for Block {
    fn render<'t>(
        &self,
        py: Python,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        if context.render_context.block_context.is_none() {
            context.block = Some((self.clone(), template.to_string()));
            self.nodes
                .render(py, template, template_name, context, string_if_invalid)
        } else {
            let blocks = context
                .render_context
                .block_context
                .as_mut()
                .expect("block_context is known to be Some");
            let push = blocks.pop(&self.name);
            let (block, block_template, block_template_name) = match push {
                None => (self, template, Arc::new(template_name.clone())),
                Some(ref block_data) => (
                    &block_data.block,
                    TemplateString(&block_data.template),
                    block_data.template_name.clone(),
                ),
            };
            let old_block = context
                .block
                .replace((block.clone(), block_template.to_string()));
            let result = match block.nodes.render(
                py,
                block_template,
                &block_template_name,
                context,
                string_if_invalid,
            ) {
                Ok(Cow::Owned(result)) => Ok(Cow::Owned(result)),
                Ok(Cow::Borrowed(result)) => Ok(Cow::Owned(result.to_string())),
                Err(err) => Err(err),
            };
            context.block = old_block;

            let blocks = context
                .render_context
                .block_context
                .as_mut()
                .expect("block_context is known to be Some");
            if let Some(push) = push {
                blocks.push(&self.name, push);
            }
            result
        }
    }
}

fn call_tag<'t>(
    py: Python<'_>,
    func: &Arc<Py<PyAny>>,
    at: At,
    template: TemplateString<'t>,
    args: VecDeque<Bound<'_, PyAny>>,
    kwargs: Bound<'_, PyDict>,
) -> RenderResult<'t> {
    let func = func.bind(py);
    match func.call(
        PyTuple::new(py, args).expect("All arguments should be valid Python objects"),
        Some(&kwargs),
    ) {
        Ok(content) => Ok(Cow::Owned(content.to_string())),
        Err(error) => Err(error.annotate(py, at, "here", template).into()),
    }
}

fn build_pycontext<'py>(py: Python<'py>, context: &mut Context) -> PyResult<Bound<'py, PyAny>> {
    // Take ownership of `context` so we can pass it to Python.
    // The `context` variable now points to an empty `Context` instance which will not be
    // used except as a placeholder.
    let swapped_context = std::mem::take(context);

    // Wrap the context as a Python object
    Ok(Bound::new(py, PyContext::new(swapped_context))?.into_any())
}

fn retrieve_context<'py>(py: Python<'py>, py_context: Bound<'py, PyAny>, context: &mut Context) {
    // Retrieve the PyContext wrapper from Python
    let extracted_context: PyContext = py_context
        .extract()
        .expect("The type of py_context should not have changed");
    // Ensure we only hold one reference in Rust by dropping the Python object.
    drop(py_context);

    // Try to remove the Context from the PyContext
    let inner_context = match Arc::try_unwrap(extracted_context.context) {
        // Fast path when we have the only reference in the Arc.
        Ok(inner_context) => inner_context
            .into_inner()
            .expect("Mutex should be unlocked because Arc refcount is one."),
        // Slow path when Python has held on to the context for some reason.
        // We can still do the right thing by cloning.
        Err(inner_context) => {
            let guard = inner_context
                .lock_py_attached(py)
                .expect("Mutex should not be poisoned");
            guard.clone_ref(py)
        }
    };
    // Put the Context back in `context`
    let _ = std::mem::replace(context, inner_context);
}

fn build_arg<'py>(
    py: Python<'py>,
    template: TemplateString<'_>,
    template_name: &FileName,
    context: &mut Context,
    arg: &TagElement,
    string_if_invalid: StringIfInvalid<'_>,
) -> Result<Bound<'py, PyAny>, PyRenderError> {
    let arg = match arg.resolve(
        py,
        template,
        template_name,
        context,
        ResolveFailures::Raise,
        string_if_invalid,
    )? {
        ResolveContent::Content(arg) => arg.to_py(py),
        ResolveContent::Missing(variable) => {
            PyString::intern(py, &string_if_invalid.format(variable)).into_any()
        }
    };
    Ok(arg)
}

fn build_args<'py>(
    py: Python<'py>,
    template: TemplateString<'_>,
    template_name: &FileName,
    context: &mut Context,
    args: &[TagElement],
    string_if_invalid: StringIfInvalid<'_>,
) -> Result<VecDeque<Bound<'py, PyAny>>, PyRenderError> {
    args.iter()
        .map(|arg| build_arg(py, template, template_name, context, arg, string_if_invalid))
        .collect()
}

fn build_kwargs<'py>(
    py: Python<'py>,
    template: TemplateString<'_>,
    template_name: &FileName,
    context: &mut Context,
    kwargs: &Vec<(String, TagElement)>,
    string_if_invalid: StringIfInvalid<'_>,
) -> Result<Bound<'py, PyDict>, PyRenderError> {
    let py_kwargs = PyDict::new(py);
    for (key, value) in kwargs {
        match value.resolve(
            py,
            template,
            template_name,
            context,
            ResolveFailures::Raise,
            string_if_invalid,
        )? {
            ResolveContent::Content(value) => py_kwargs.set_item(key, value)?,
            ResolveContent::Missing(variable) => {
                py_kwargs.set_item(key, string_if_invalid.format(variable))?;
            }
        }
    }
    Ok(py_kwargs)
}

fn store_target_var<'t>(
    py: Python<'_>,
    context: &mut Context,
    content: Cow<'t, str>,
    target_var: Option<&String>,
) -> Cow<'t, str> {
    match target_var {
        None => content,
        Some(target_var) => {
            let content = PyString::new(py, &content).into_any();
            context.insert(target_var.clone(), content);
            Cow::Borrowed("")
        }
    }
}

impl Render for SimpleTag {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let mut args = build_args(
            py,
            template,
            template_name,
            context,
            &self.args,
            string_if_invalid,
        )?;
        let kwargs = build_kwargs(
            py,
            template,
            template_name,
            context,
            &self.kwargs,
            string_if_invalid,
        )?;
        let content = if self.takes_context {
            let py_context = build_pycontext(py, context)?;
            args.push_front(py_context.clone());

            // Actually call the tag
            let result = call_tag(py, &self.func, self.at, template, args, kwargs);

            retrieve_context(py, py_context, context);

            // Return the result of calling the tag
            result?
        } else {
            call_tag(py, &self.func, self.at, template, args, kwargs)?
        };
        Ok(store_target_var(
            py,
            context,
            content,
            self.target_var.as_ref(),
        ))
    }
}

impl Render for SimpleBlockTag {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let mut args = build_args(
            py,
            template,
            template_name,
            context,
            &self.args,
            string_if_invalid,
        )?;
        let kwargs = build_kwargs(
            py,
            template,
            template_name,
            context,
            &self.kwargs,
            string_if_invalid,
        )?;

        let content = self
            .nodes
            .render(py, template, template_name, context, string_if_invalid)?;
        let content = PyString::new(py, &content).into_any();
        args.push_front(content);

        let content = if self.takes_context {
            let py_context = build_pycontext(py, context)?;
            args.push_front(py_context.clone());

            // Actually call the tag
            let result = call_tag(py, &self.func, self.at, template, args, kwargs);

            retrieve_context(py, py_context, context);

            // Return the result of calling the tag
            result?
        } else {
            call_tag(py, &self.func, self.at, template, args, kwargs)?
        };
        Ok(store_target_var(
            py,
            context,
            content,
            self.target_var.as_ref(),
        ))
    }
}

impl Render for Now {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        _template_name: &'t FileName,
        context: &mut Context,
        _string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let tz_mod = DJANGO_TIMEZONE
            .get_or_try_init(py, || -> Result<Py<PyAny>, PyRenderError> {
                Ok(py.import("django.utils.timezone")?.into())
            })?
            .bind(py);
        let now_dt = tz_mod.call_method0("now")?;

        let is_named_format = matches!(
            self.format.as_str(),
            "DATE_FORMAT"
                | "DATETIME_FORMAT"
                | "SHORT_DATE_FORMAT"
                | "SHORT_DATETIME_FORMAT"
                | "YEAR_MONTH_FORMAT"
                | "MONTH_DAY_FORMAT"
                | "TIME_FORMAT"
        );

        let use_named_logic = self.format.is_empty() || is_named_format;

        let result: Bound<'_, PyAny> = if use_named_logic {
            let fmt_mod = DJANGO_FORMATS
                .get_or_try_init(py, || -> Result<Py<PyAny>, PyRenderError> {
                    Ok(py.import("django.utils.formats")?.into())
                })?
                .bind(py);
            fmt_mod.call_method1("date_format", (now_dt, &self.format))?
        } else {
            let df_mod = DJANGO_DATEFORMAT
                .get_or_try_init(py, || -> Result<Py<PyAny>, PyRenderError> {
                    Ok(py.import("django.utils.dateformat")?.into())
                })?
                .bind(py);
            df_mod.call_method1("format", (now_dt, &self.format))?
        };

        if let Some(asvar_at) = self.asvar {
            let var_name = template.content(asvar_at);
            context.insert(var_name.to_string(), result);
            Ok(Cow::Borrowed(""))
        } else {
            let rendered = result.cast_into::<PyString>().map_err(PyErr::from)?;
            Ok(Cow::Owned(rendered.to_str()?.to_owned()))
        }
    }
}

impl CsrfToken {
    const MISSING_WARNING: &str = "A {% csrf_token %} was used in a template, but the context did not provide the value.  This is usually caused by not providing a request.";

    fn input_html(token_str: &str) -> String {
        format!(
            r#"<input type="hidden" name="csrfmiddlewaretoken" value="{}">"#,
            html_escape::encode_quoted_attribute(token_str)
        )
    }
}

impl Render for CsrfToken {
    fn render<'t>(
        &self,
        py: Python<'_>,
        _template: TemplateString<'t>,
        _template_name: &'t FileName,
        context: &mut Context,
        _string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        match context.get("csrf_token") {
            Some(token) => {
                let bound_token = token.bind(py);
                if let Ok(token_str) = bound_token.extract::<String>() {
                    if token_str.is_empty() || token_str == "NOTPROVIDED" {
                        Ok(Cow::Borrowed(""))
                    } else {
                        Ok(Cow::Owned(Self::input_html(&token_str)))
                    }
                } else if bound_token.is_truthy()? {
                    let token_py_str = bound_token.str()?;
                    let token_str = token_py_str.to_str()?;
                    Ok(Cow::Owned(Self::input_html(token_str)))
                } else {
                    Ok(Cow::Borrowed(""))
                }
            }
            None => {
                let settings = DJANGO_SETTINGS.import(py, "django.conf", "settings")?;
                let debug = settings.getattr("DEBUG")?.is_truthy()?;

                if debug {
                    let warn = WARNINGS_WARN.import(py, "warnings", "warn")?;
                    warn.call1((Self::MISSING_WARNING,))?;
                }

                Ok(Cow::Borrowed(""))
            }
        }
    }
}

impl Render for Lorem {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let count_content = self.count.resolve(
            py,
            template,
            template_name,
            context,
            ResolveFailures::IgnoreVariableDoesNotExist,
            string_if_invalid,
        )?;
        let val = match count_content {
            ResolveContent::Content(c) => c.to_bigint().and_then(|n| n.to_i64()).unwrap_or(1),
            ResolveContent::Missing(_) => 1,
        };

        let text = match self.method {
            LoremMethod::Words => {
                let final_count = match (val, self.common) {
                    (val, true) if val < 0 => (i64::from(COMMON_WORDS_LEN) + val)
                        .max(0)
                        .try_into()
                        .expect("count should be nonnegative"),
                    (val, false) if val < 0 => 0,
                    (val, _) => val.try_into().expect("value should be nonnegative"),
                };
                words(final_count, self.common)
            }
            LoremMethod::Paragraphs | LoremMethod::Blocks => {
                if val <= 0 {
                    return Ok(Cow::Borrowed(""));
                }
                let count = val.try_into().expect("value should be positive");
                let paras = paragraphs(count, self.common);
                if matches!(self.method, LoremMethod::Paragraphs) {
                    paras
                        .into_iter()
                        .map(|p| format!("<p>{p}</p>"))
                        .collect::<Vec<_>>()
                        .join("\n\n")
                } else {
                    paras.join("\n\n")
                }
            }
        };

        Ok(Cow::Owned(text))
    }
}

impl Render for FirstOf {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        for var in &self.vars {
            if let ResolveContent::Content(content) = var.resolve(
                py,
                template,
                template_name,
                context,
                ResolveFailures::IgnoreVariableDoesNotExist,
                string_if_invalid,
            )? && content.to_bool().unwrap_or(false)
            {
                if let Some(asvar) = &self.asvar {
                    context.insert(asvar.clone(), content.to_py(py));
                    return Ok(Cow::Borrowed(""));
                }

                let format = content.render(py, template, context)?.to_string();
                return Ok(Cow::Owned(format));
            }
        }
        if let Some(asvar) = &self.asvar {
            context.insert(asvar.clone(), PyString::new(py, "").into_any());
        }
        Ok(Cow::Borrowed(""))
    }
}

struct ResolvedCycleValue<'t, 'py> {
    at: At,
    content: ResolveContent<'t, 'py>,
}

impl SimpleCycle {
    fn resolve_next<'t, 'py>(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> Result<ResolvedCycleValue<'t, 'py>, PyRenderError> {
        let index = context.next_cycle_index(self.id, self.values.len());
        let CycleValue { value, at } = &self.values[index];
        let content = value.resolve(
            py,
            template,
            template_name,
            context,
            ResolveFailures::Raise,
            string_if_invalid,
        )?;
        Ok(ResolvedCycleValue { at: *at, content })
    }
}

impl NamedCycle {
    fn resolve_and_store<'t, 'py>(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> Result<ResolvedCycleValue<'t, 'py>, PyRenderError> {
        let ResolvedCycleValue { at, content } =
            self.cycle
                .resolve_next(py, template, template_name, context, string_if_invalid)?;

        match content {
            ResolveContent::Content(ref content) => {
                context.insert(self.asvar.clone(), content.to_py(py));
            }
            ResolveContent::Missing(variable) => {
                context.insert(
                    self.asvar.clone(),
                    PyString::new(py, &string_if_invalid.format(variable)).into_any(),
                );
            }
        }
        Ok(ResolvedCycleValue { at, content })
    }
}

impl Render for SimpleCycle {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let ResolvedCycleValue { content, .. } =
            self.resolve_next(py, template, template_name, context, string_if_invalid)?;
        content.render(py, template, context, string_if_invalid)
    }
}

impl Render for NamedCycle {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        let ResolvedCycleValue { content, .. } =
            self.resolve_and_store(py, template, template_name, context, string_if_invalid)?;
        content.render(py, template, context, string_if_invalid)
    }
}

impl Render for SilentNamedCycle {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        self.cycle
            .resolve_and_store(py, template, template_name, context, string_if_invalid)?;
        Ok(Cow::Borrowed(""))
    }
}

impl Render for Cycle {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        match self {
            Self::Simple(cycle) => {
                cycle.render(py, template, template_name, context, string_if_invalid)
            }
            Self::Named(cycle) => {
                cycle.render(py, template, template_name, context, string_if_invalid)
            }
            Self::SilentNamed(cycle) => {
                cycle.render(py, template, template_name, context, string_if_invalid)
            }
        }
    }
}
