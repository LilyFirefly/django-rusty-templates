use pyo3::prelude::*;

use crate::parse::Translate;
use crate::render::{Context, Render, RenderResult, StringIfInvalid};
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
        self.0
            .render(py, template, template_name, context, string_if_invalid)
    }
}
