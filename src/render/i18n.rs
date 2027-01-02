use std::borrow::Cow;

use pyo3::prelude::*;

use crate::parse::{TagElement, Translate};
use crate::render::common::gettext;
use crate::render::{
    Context, Render, RenderResult, Resolve, ResolveContent, ResolveFailures, StringIfInvalid,
};
use dtl_lexer::types::TemplateString;

use super::FileName;

impl Render for Translate {
    fn render<'t>(
        &self,
        py: Python,
        template: TemplateString<'t>,
        template_name: &'t FileName,
        context: &mut Context,
        string_if_invalid: StringIfInvalid<'t>,
    ) -> RenderResult<'t> {
        match &self.0 {
            TagElement::TranslatedText(_) => {
                self.0
                    .render(py, template, template_name, context, string_if_invalid)
            }
            TagElement::Variable(variable) => {
                let msgid = match variable.resolve(
                    py,
                    template,
                    template_name,
                    context,
                    ResolveFailures::Raise,
                    string_if_invalid,
                )? {
                    ResolveContent::Content(msgid) => msgid.to_py(py),
                    ResolveContent::Missing(_) => todo!(),
                };
                Ok(Cow::Owned(gettext(py, msgid)?))
            }
            _ => todo!(),
        }
    }
}
