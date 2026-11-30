use std::borrow::Cow;

use miette::NamedSource;
use pyo3::exceptions::{PyAttributeError, PyIndexError, PyKeyError, PyTypeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyString;

use dtl_lexer::types::{At, PartsIterator, TemplateString};

use super::types::{
    AsBorrowedContent, Content, ContentString, Context, IntoOwnedContent, PyContent,
};
use super::{
    Evaluate, FileName, Render, RenderResult, Resolve, ResolveContent, ResolveFailures,
    ResolveResult, StringIfInvalid,
};
use crate::error::{
    AnnotatePyErr, ArgumentDoesNotExist, InnerVariableDoesNotExist, PyRenderError, RenderError,
};
use crate::parse::{Node, TagElement};
use crate::types::Argument;
use crate::types::ArgumentType;
//use crate::types::BlockSuper;
use crate::types::ForVariable;
use crate::types::ForVariableName;
use crate::types::Text;
use crate::types::TranslatedText;
use crate::types::Variable;

static GETTEXT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// Helper function to translate a string using Django's gettext
pub fn gettext(py: Python<'_>, text: &str) -> PyResult<String> {
    let get_text = GETTEXT.import(py, "django.utils.translation", "gettext")?;
    get_text.call1((text,))?.extract::<String>()
}

fn has_truthy_attr(variable: &Bound<'_, PyAny>, attr: &Bound<'_, PyString>) -> PyResult<bool> {
    match variable.getattr(attr) {
        Ok(attr) if attr.is_truthy()? => Ok(true),
        _ => Ok(false),
    }
}

fn resolve_callable(variable: Bound<'_, PyAny>) -> PyResult<Option<Bound<'_, PyAny>>> {
    if !variable.is_callable() {
        return Ok(Some(variable));
    }
    let py = variable.py();
    if has_truthy_attr(&variable, intern!(py, "do_not_call_in_templates"))? {
        return Ok(Some(variable));
    }
    if has_truthy_attr(&variable, intern!(py, "alters_data"))? {
        return Ok(None);
    }
    Ok(Some(variable.call0()?))
}

/// See <https://github.com/django/django/blob/stable/5.2.x/django/template/base.py#L888-L919>
fn lookup<'py>(variable: &Bound<'py, PyAny>, part: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = variable.py();
    let is_attribute_error = |err: &PyErr| {
        err.is_instance_of::<PyTypeError>(py) || err.is_instance_of::<PyAttributeError>(py)
    };
    let is_item_error = |err: &PyErr| {
        is_attribute_error(err)
            || err.is_instance_of::<PyKeyError>(py)
            || err.is_instance_of::<PyValueError>(py)
            || err.is_instance_of::<PyIndexError>(py)
    };
    if variable.get_type().hasattr(intern!(py, "__getitem__"))? {
        match variable.get_item(part) {
            Err(err) if is_item_error(&err) => {}
            result => return result.map(Some),
        }
    }
    match variable.getattr(part) {
        Err(err) if is_attribute_error(&err) && !variable.dir()?.contains(part)? => {}
        result => return result.map(Some),
    }
    let Ok(index) = part.parse::<usize>() else {
        return Ok(None);
    };
    match variable.get_item(index) {
        Err(err) if is_item_error(&err) => Ok(None),
        result => result.map(Some),
    }
}

fn resolve_lookups<'t, 'py>(
    py: Python<'py>,
    at: At,
    template: TemplateString<'t>,
    template_name: &'t FileName,
    context: &Context,
    failures: ResolveFailures,
) -> ResolveResult<'t, 'py> {
    let missing = || Ok(ResolveContent::Missing(template.content(at)));
    // See <https://github.com/django/django/blob/stable/5.2.x/django/template/base.py#L941-L953>
    let silence = |result: PyResult<Option<Bound<'py, PyAny>>>, part_at: At| {
        result.or_else(|err| {
            let silent = intern!(py, "silent_variable_failure");
            if has_truthy_attr(err.value(py).as_any(), silent).unwrap_or(false) {
                Ok(None)
            } else {
                Err(err.annotate(py, part_at, "here", template))
            }
        })
    };
    let mut parts = PartsIterator::new(template, at);
    let (first, mut object_at) = parts.next().expect("Variable names cannot be empty");
    let Some(variable) = context.get(first) else {
        return missing();
    };
    let Some(mut variable) = silence(resolve_callable(variable.bind(py).clone()), object_at)?
    else {
        return missing();
    };

    for (part, key_at) in parts {
        let Some(found) = silence(lookup(&variable, part), key_at)? else {
            return match failures {
                ResolveFailures::Raise => Err(RenderError::VariableDoesNotExist(Box::new(
                    InnerVariableDoesNotExist {
                        key: part.to_string(),
                        object: variable.to_string(),
                        key_at: key_at.into(),
                        object_at: Some(object_at.into()),
                        src: NamedSource::new(template_name.template_name(), template.to_string()),
                    },
                ))
                .into()),
                ResolveFailures::StringIfInvalid | ResolveFailures::IgnoreVariableDoesNotExist => {
                    missing()
                }
            };
        };
        let Some(found) = silence(resolve_callable(found), key_at)? else {
            return missing();
        };
        variable = found;
        object_at.1 += key_at.1 + 1;
    }
    Ok(ResolveContent::Content(Content::Py(PyContent {
        content: variable,
        at,
    })))
}

impl Resolve for Variable {
    fn resolve<'t, 'py>(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        failures: ResolveFailures,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> ResolveResult<'t, 'py> {
        match self {
            Self::Variable(at) => {
                resolve_lookups(py, *at, template, template_name, context, failures)
            }
            Self::ForVariable(for_variable) => for_variable.resolve(
                py,
                template,
                template_name,
                context,
                failures,
                string_if_invalid,
            ),
            Self::BlockSuper => BlockSuper.resolve(
                py,
                template,
                template_name,
                context,
                failures,
                string_if_invalid,
            ),
        }
    }
}

impl Resolve for ForVariable {
    fn resolve<'t, 'py>(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        failures: ResolveFailures,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> ResolveResult<'t, 'py> {
        let Some(for_loop) = context.get_for_loop(self.parent_count) else {
            match context.loops.is_empty() || context.loops.len() < self.parent_count {
                true => {
                    let variable = Variable::Variable(self.at);
                    return variable.resolve(
                        py,
                        template,
                        template_name,
                        context,
                        failures,
                        string_if_invalid,
                    );
                }
                false => return Ok(ResolveContent::Content("{}".as_content())),
            }
        };
        Ok(ResolveContent::Content(match self.variant {
            ForVariableName::Counter => Content::Int(for_loop.counter().into()),
            ForVariableName::Counter0 => Content::Int(for_loop.counter0().into()),
            ForVariableName::RevCounter => Content::Int(for_loop.rev_counter().into()),
            ForVariableName::RevCounter0 => Content::Int(for_loop.rev_counter0().into()),
            ForVariableName::First => Content::Bool(for_loop.first()),
            ForVariableName::Last => Content::Bool(for_loop.last()),
            ForVariableName::Object => Content::Py(PyContent {
                content: context.resolve_for_loop(py, self.parent_count),
                at: self.at,
            }),
        }))
    }
}

struct BlockSuper;

impl Resolve for BlockSuper {
    fn resolve<'t, 'py>(
        &self,
        py: Python<'py>,
        _template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        _failures: ResolveFailures,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> ResolveResult<'t, 'py> {
        let (block, template) = context
            .block
            .take()
            .expect("Should already have raised if None.");
        let rendered = block
            .render(
                py,
                TemplateString(&template),
                template_name,
                context,
                string_if_invalid,
            )
            .map(|content| content.to_string());
        let rendered = match rendered {
            Ok(content) => Ok(content.into_content()),
            Err(error) => match error {
                PyRenderError::RenderError(RenderError::ArgumentDoesNotExist(..)) => {
                    Ok(Cow::Borrowed("").as_content())
                }
                _ => Err(error),
            },
        };
        context.block = Some((block, template));
        Ok(ResolveContent::Content(rendered?))
    }
}

/// Port of Django's `unescape_string_literal`, `at` spans the literal without its quotes.
///
/// See <https://github.com/django/django/blob/stable/5.2.x/django/utils/text.py#L444-L461>
fn unescape_string_literal(template: TemplateString<'_>, at: At) -> Cow<'_, str> {
    let content = template.content(at);
    if !content.contains('\\') {
        return Cow::Borrowed(content);
    }
    let quote = template.content((at.0 - 1, 1));
    Cow::Owned(
        content
            .replace(&format!("\\{quote}"), quote)
            .replace(r"\\", "\\"),
    )
}

impl Resolve for Text {
    fn resolve<'t, 'py>(
        &self,
        _py: Python<'py>,
        template: TemplateString<'t>,
        _template_name: &'t FileName,
        context: &mut Context,
        _failures: ResolveFailures,
        _string_if_invalid: StringIfInvalid<'t>,
    ) -> ResolveResult<'t, 'py> {
        let resolved = unescape_string_literal(template, self.at);
        Ok(ResolveContent::Content(Content::String(
            match context.autoescape {
                false => ContentString::String(resolved),
                true => ContentString::HtmlSafe(resolved),
            },
        )))
    }
}

impl Resolve for TranslatedText {
    fn resolve<'t, 'py>(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        _template_name: &'t FileName,
        context: &mut Context,
        _failures: ResolveFailures,
        _string_if_invalid: StringIfInvalid<'t>,
    ) -> ResolveResult<'t, 'py> {
        let resolved = gettext(py, &unescape_string_literal(template, self.at))?;
        Ok(ResolveContent::Content(Content::String(
            match context.autoescape {
                false => ContentString::String(Cow::Owned(resolved)),
                true => ContentString::HtmlSafe(Cow::Owned(resolved)),
            },
        )))
    }
}

impl Resolve for Argument {
    fn resolve<'t, 'py>(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        failures: ResolveFailures,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> ResolveResult<'t, 'py> {
        Ok(ResolveContent::Content(match &self.argument_type {
            ArgumentType::Text(text) => {
                return text.resolve(
                    py,
                    template,
                    template_name,
                    context,
                    failures,
                    string_if_invalid,
                );
            }
            ArgumentType::TranslatedText(text) => {
                return text.resolve(
                    py,
                    template,
                    template_name,
                    context,
                    failures,
                    string_if_invalid,
                );
            }
            ArgumentType::Variable(variable) => {
                match variable.resolve(
                    py,
                    template,
                    template_name,
                    context,
                    failures,
                    string_if_invalid,
                )? {
                    ResolveContent::Content(content) => content,
                    ResolveContent::Missing(_) => {
                        let at = match variable {
                            Variable::Variable(at) => *at,
                            Variable::BlockSuper => {
                                unreachable!("A BlockSuper should always resolve.")
                            }
                            Variable::ForVariable(ForVariable { at, .. }) => *at,
                        };
                        let key = template.content(at).to_string();
                        let object = context.display(py);
                        return Err(RenderError::ArgumentDoesNotExist(Box::new(
                            ArgumentDoesNotExist {
                                key,
                                object,
                                key_at: at.into(),
                                object_at: None,
                                src: NamedSource::new(
                                    template_name.template_name(),
                                    template.to_string(),
                                ),
                            },
                        ))
                        .into());
                    }
                }
            }
            ArgumentType::Float(number) => Content::Float(*number),
            ArgumentType::Int(number) => Content::Int(number.clone()),
        }))
    }
}

impl Resolve for TagElement {
    fn resolve<'t, 'py>(
        &self,
        py: Python<'py>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        failures: ResolveFailures,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> ResolveResult<'t, 'py> {
        match self {
            Self::Text(text) => text.resolve(
                py,
                template,
                template_name,
                context,
                failures,
                string_if_invalid,
            ),
            Self::TranslatedText(text) => TranslatedText::new(text.at).resolve(
                py,
                template,
                template_name,
                context,
                failures,
                string_if_invalid,
            ),
            Self::Variable(variable) => variable.resolve(
                py,
                template,
                template_name,
                context,
                failures,
                string_if_invalid,
            ),
            Self::Filter(filter) => filter.resolve(
                py,
                template,
                template_name,
                context,
                failures,
                string_if_invalid,
            ),
            Self::Int(int) => Ok(ResolveContent::Content(Content::Int(int.clone()))),
            Self::Float(float) => Ok(ResolveContent::Content(Content::Float(*float))),
        }
    }
}

impl Evaluate for TagElement {
    fn evaluate(
        &self,
        py: Python<'_>,
        template: TemplateString<'_>,
        template_name: &FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'_>,
    ) -> Option<bool> {
        self.resolve(
            py,
            template,
            template_name,
            context,
            ResolveFailures::IgnoreVariableDoesNotExist,
            string_if_invalid,
        )
        .ok()?
        .maybe_content()
        .evaluate(py, template, template_name, context, string_if_invalid)
    }
}

impl Render for Node {
    fn render<'t>(
        &self,
        py: Python<'_>,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        match self {
            Self::Text(text) => Ok(template.content(text.at).into()),
            Self::StringLiteral(text) => {
                text.render(py, template, template_name, context, string_if_invalid)
            }
            Self::TranslatedText(text) => TranslatedText::new(text.at).render(
                py,
                template,
                template_name,
                context,
                string_if_invalid,
            ),
            Self::Int(n) => Ok(n.to_string().into()),
            Self::Float(f) => Ok(f.to_string().into()),
            Self::Tag(tag) => tag.render(py, template, template_name, context, string_if_invalid),
            Self::Variable(variable) => {
                variable.render(py, template, template_name, context, string_if_invalid)
            }
            Self::Filter(filter) => {
                filter.render(py, template, template_name, context, string_if_invalid)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::HashMap;

    use pyo3::types::{PyDict, PyList, PyString};

    #[test]
    fn test_render_variable() {
        Python::initialize();

        Python::attach(|py| {
            let name = PyString::new(py, "Lily").into_any();
            let context = HashMap::from([("name".to_string(), name.unbind())]);
            let mut context = Context::new(context, None, false, Vec::new());
            let template = TemplateString("{{ name }}");
            let variable = Variable::Variable((3, 4));

            let rendered = variable
                .render(py, template, &FileName(None), &mut context, "".into())
                .unwrap();
            assert_eq!(rendered, "Lily");
        });
    }

    #[test]
    fn test_render_dict_lookup() {
        Python::initialize();

        Python::attach(|py| {
            let data = PyDict::new(py);
            let name = PyString::new(py, "Lily");
            data.set_item("name", name).unwrap();
            let context = HashMap::from([("data".to_string(), data.into_any().unbind())]);
            let mut context = Context::new(context, None, false, Vec::new());
            let template = TemplateString("{{ data.name }}");
            let variable = Variable::Variable((3, 9));

            let rendered = variable
                .render(py, template, &FileName(None), &mut context, "".into())
                .unwrap();
            assert_eq!(rendered, "Lily");
        });
    }

    #[test]
    fn test_render_list_lookup() {
        Python::initialize();

        Python::attach(|py| {
            let name = PyString::new(py, "Lily");
            let names = PyList::new(py, [name]).unwrap();
            let context = HashMap::from([("names".to_string(), names.into_any().unbind())]);
            let mut context = Context::new(context, None, false, Vec::new());
            let template = TemplateString("{{ names.0 }}");
            let variable = Variable::Variable((3, 7));

            let rendered = variable
                .render(py, template, &FileName(None), &mut context, "".into())
                .unwrap();
            assert_eq!(rendered, "Lily");
        });
    }

    #[test]
    fn test_render_attribute_lookup() {
        Python::initialize();

        Python::attach(|py| {
            let locals = PyDict::new(py);
            py.run(
                c"
class User:
    def __init__(self, name):
        self.name = name

user = User('Lily')
",
                None,
                Some(&locals),
            )
            .unwrap();

            let context = locals.extract().unwrap();
            let mut context = Context::new(context, None, false, Vec::new());
            let template = TemplateString("{{ user.name }}");
            let variable = Variable::Variable((3, 9));

            let rendered = variable
                .render(py, template, &FileName(None), &mut context, "".into())
                .unwrap();
            assert_eq!(rendered, "Lily");
        });
    }

    #[test]
    fn test_render_html_autoescape() {
        Python::initialize();

        Python::attach(|py| {
            let html = PyString::new(py, "<p>Hello World!</p>").into_any().unbind();
            let context = HashMap::from([("html".to_string(), html)]);
            let mut context = Context::new(context, None, true, Vec::new());
            let template = TemplateString("{{ html }}");
            let html = Variable::Variable((3, 4));

            let rendered = html
                .render(py, template, &FileName(None), &mut context, "".into())
                .unwrap();
            assert_eq!(rendered, "&lt;p&gt;Hello World!&lt;/p&gt;");
        });
    }
}
