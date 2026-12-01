import pytest
from django.shortcuts import render
from django.template import Context, RequestContext
from django.template.response import SimpleTemplateResponse, TemplateResponse
from django.test import RequestFactory
from django.utils.safestring import SafeString
from inline_snapshot import snapshot


class TestUserFacingTemplateRenderSuccess:
    """
    Test that the user-facing rendering entrypoints work correctly with dict contexts.
    """

    def test_render_shortcut_with_dict(self, template_engine):
        """
        `render()` shortcut function

        See https://docs.djangoproject.com/en/stable/topics/http/shortcuts/#render
        """
        request = RequestFactory().get("/")
        template = "basic.txt"
        context = {"user": "Lily"}

        response = render(request, template, context, using=template_engine.name)
        assert response.status_code == 200
        assert response.content == b"Hello Lily!\n"

    def test_template_response_rendered_content(self, template_engine):
        """
        `TemplateResponse` -- a "lazy" way to render a template with a request context

        This is used in django.views.generic.TemplateView

        See https://docs.djangoproject.com/en/stable/ref/template-response/#templateresponse-objects
        """
        if template_engine.name == "rusty":
            pytest.skip("Rusty engine need to support context processor first")

        request = RequestFactory().get("/")
        template = template_engine.from_string(
            "{{ request.method }} {{ request.path }} -> {{ foo }}"
        )
        context = {"foo": "bar"}

        response = TemplateResponse(request, template, context)
        response.render()

        assert response.is_rendered
        assert response.rendered_content == "GET / -> bar"

    def test_simple_template_response_rendered_content(self, template_engine):
        """
        `SimpleTemplateResponse` -- a "lazy" way to render a template

        See https://docs.djangoproject.com/en/stable/ref/template-response/#simpletemplateresponse-objects
        """
        template = template_engine.from_string("{{ foo }}")
        context = {"foo": "bar"}

        response = SimpleTemplateResponse(template, context)
        response.render()

        assert response.is_rendered
        assert response.rendered_content == "bar"


class TestRenderReturnsSafeString:
    """
    Test that rendered output is marked safe, so it isn't escaped again
    when passed to another template.
    """

    def test_render_returns_safe_string(self, template_engine):
        template = template_engine.from_string("<b>{{ user }}</b>")

        rendered = template.render({"user": "Lily"})
        assert isinstance(rendered, SafeString)
        assert rendered == "<b>Lily</b>"

    def test_render_without_context_returns_safe_string(self, template_engine):
        template = template_engine.from_string("<b>Hello</b>")

        assert isinstance(template.render(), SafeString)

    def test_rendered_output_is_not_escaped_again(self, template_engine):
        inner = template_engine.from_string("<b>{{ user }}</b>")
        outer = template_engine.from_string("<p>{{ inner }}</p>")

        rendered = outer.render({"inner": inner.render({"user": "<Lily>"})})
        assert rendered == "<p><b>&lt;Lily&gt;</b></p>"


class TestUserFacingTemplateRenderRequiresDict:
    """
    Django user facing rendering entrypoints expect only a dict and will internally
    build a proper Context object in `django.template.context.make_context`.
    Attempts to pass a `Context` or `RequestContext` directly should cause errors.

    See https://github.com/django/django/blob/340e4f832e1ea74a27770e38635bbc781979f2e0/django/template/context.py#L290C5-L290C17
    """

    def test_render_shortcut_requires_dict(self, template_engine):
        if template_engine.name == "rusty":
            pytest.skip(
                "Rusty engine currently fails with `argument 'context': 'Context' object cannot be cast as 'dict'`"
                "We should refine the error to match django"
            )

        template = "basic.txt"
        request = RequestFactory().get("/")
        context = Context({"foo": "bar"})

        with pytest.raises(
            TypeError, match="context must be a dict rather than Context"
        ):
            render(request, template, context, using=template_engine.name)

        request_context = RequestContext(request, {"foo": "bar"})
        with pytest.raises(
            TypeError, match="context must be a dict rather than RequestContext"
        ):
            render(request, template, request_context, using=template_engine.name)

    def test_template_render_requires_dict(self, template_engine):
        if template_engine.name == "rusty":
            pytest.skip(
                "Rusty engine currently fails with `argument 'context': 'Context' object cannot be cast as 'dict'`"
                "We should refine the error to match django"
            )

        template = template_engine.from_string("{{ foo }}")
        context = Context({"foo": "bar"})
        with pytest.raises(
            TypeError, match="context must be a dict rather than Context"
        ):
            template.render(context)

        request_context = RequestContext(RequestFactory().get("/"), {"foo": "bar"})
        with pytest.raises(
            TypeError, match="context must be a dict rather than RequestContext"
        ):
            template.render(request_context)

    def test_simple_template_response_requires_dict(self, template_engine):
        if template_engine.name == "rusty":
            pytest.skip(
                "Rusty engine currently fails with `argument 'context': 'Context' object cannot be cast as 'dict'`"
                "We should refine the error to match django"
            )

        template = template_engine.from_string("{{ foo }}")
        context = Context({"foo": "bar"})

        response = SimpleTemplateResponse(template, context)
        with pytest.raises(
            TypeError, match="context must be a dict rather than Context"
        ):
            response.render()

        request_context = RequestContext(RequestFactory().get("/"), {"foo": "bar"})
        response = SimpleTemplateResponse(template, request_context)
        with pytest.raises(
            TypeError, match="context must be a dict rather than RequestContext"
        ):
            response.render()

    def test_template_response_requires_dict(self, template_engine):
        if template_engine.name == "rusty":
            pytest.skip(
                "Rusty engine currently fails with `argument 'context': 'Context' object cannot be cast as 'dict'`"
                "We should refine the error to match django"
            )

        request = RequestFactory().get("/")
        template = template_engine.from_string("{{ foo }}")
        context = Context({"foo": "bar"})

        response = TemplateResponse(request, template, context)
        with pytest.raises(
            TypeError, match="context must be a dict rather than Context"
        ):
            response.render()

        request_context = RequestContext(request, {"foo": "bar"})
        response = TemplateResponse(request, template, request_context)
        with pytest.raises(
            TypeError, match="context must be a dict rather than RequestContext"
        ):
            response.render()


@pytest.mark.parametrize(
    "template,expected",
    [
        pytest.param(
            "{%\x1cverbatim\x1f%}{{ a }}{%\x1cendverbatim\x1f%}",
            "{{ a }}",
            id="verbatim",
        ),
        pytest.param(
            "{%\x1dload\x1ccustom_filters\x1e%}{{ a|double }}", "6", id="load"
        ),
        pytest.param("{{\x1fa\x1c|\x1dadd:1\x1e}}", "4", id="variable"),
        pytest.param("{{ a|add:1\x1f|\x1cadd:1 }}", "5", id="filter_argument"),
        pytest.param("{% if\x1ca\x1dand\x1ea %}yes{% endif %}", "yes", id="if"),
        pytest.param(
            "{% for\x1cx\x1din\x1el\x1freversed %}{{ x }}{% endfor %}", "21", id="for"
        ),
        pytest.param(
            "{% autoescape off\x1c%}{{ html }}{% endautoescape %}", "<b>", id="tag_end"
        ),
        pytest.param("{% cycle 'x'\x1c'y' %}", "x", id="tag_element"),
        pytest.param(
            "{% url\x1c'users:user'\x1dusername='lily' %}", "/users/lily/", id="kwarg"
        ),
    ],
)
def test_render_python_whitespace(assert_render, template, expected):
    """U+001C to U+001F are whitespace to Python, but not to Rust."""
    context = {"a": 3, "l": [1, 2], "html": "<b>", "none": None}
    assert_render(template=template, context=context, expected=expected)


def test_render_empty_template(assert_render):
    assert_render(template="", context={}, expected="")


def test_render_empty_block_tag(assert_parse_error):
    template = "{% %}"
    django_message = snapshot("Empty block tag on line 1")
    rusty_message = snapshot("""\
  × Empty block tag
   ╭────
 1 │ {% %}
   · ──┬──
   ·   ╰── here
   ╰────
""")
    assert_parse_error(
        template=template, django_message=django_message, rusty_message=rusty_message
    )


def test_render_invalid_tag_name(assert_parse_error):
    template = "{% a-b c %}"
    django_message = snapshot(
        "Invalid block tag on line 1: 'a-b'. Did you forget to register or load this tag?"
    )
    rusty_message = snapshot("""\
  × Invalid block tag name
   ╭────
 1 │ {% a-b c %}
   ·    ─┬─
   ·     ╰── here
   ╰────
""")
    assert_parse_error(
        template=template, django_message=django_message, rusty_message=rusty_message
    )
