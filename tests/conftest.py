import pytest
from django.template import engines, TemplateSyntaxError
from django.template.backends.django import DjangoTemplates
from django.template.base import DebugLexer

from django_rusty_templates import RustyTemplates
from django_rusty_templates.django_rusty_templates import _lex

all_engines = pytest.fixture(params=["rusty", "django"])
all_engines_nocache = pytest.fixture(params=["rusty_nocache", "django_nocache"])


def _merge_text(tokens):
    # FIXME: delete me once rusty stops restarting text after an unclosed tag.
    merged = []
    for token_type, source in tokens:
        if token_type == "TEXT" and merged and merged[-1][0] == "TEXT":
            merged[-1] = ("TEXT", merged[-1][1] + source)
        else:
            merged.append((token_type, source))
    return merged


def assert_same_tokens(template):
    """Rusty's core lexer splits `template` into the same tokens as Django's."""
    django = [
        (token.token_type.name, template[slice(*token.position)])
        for token in DebugLexer(template).tokenize()
    ]
    assert _merge_text(_lex(template)) == _merge_text(django)


@all_engines
def template_engine(request):
    """
    Parametrize tests to run against both rusty and django template engines.

    See https://docs.pytest.org/en/stable/how-to/fixtures.html#parametrizing-fixtures
    """
    return engines[request.param]


@all_engines_nocache
def template_engine_nocache(request):
    """
    Like template_engine, but forces usage of the filesystem loader without the cached loader.
    """
    return engines[request.param]


@pytest.fixture
def assert_render(template_engine):
    """
    A convenient method allowing to write concise tests rendering a template with a specific context.

    Example:
        def test_render_url_variable(assert_render):
            assert_render(template="{% url home %}", context={"home": "home"}, expected="/")
    """

    def assert_render_template(template, context, expected, request=None):
        if isinstance(template_engine, RustyTemplates):
            assert_same_tokens(template)
        template = template_engine.from_string(template)
        assert template.render(context, request) == expected

    return assert_render_template


@pytest.fixture
def render_output(template_engine):
    def render_template_output(template, context, request=None):
        if isinstance(template_engine, RustyTemplates):
            assert_same_tokens(template)
        template = template_engine.from_string(template)
        return template.render(context, request)

    return render_template_output


@all_engines
def assert_parse_error(request):
    """
    A convenient method to test `TemplateSyntaxError` for both engines.

    Example:
        def test_error(assert_parse_error):
            assert_parse_error(
                template=...,
                django_message = snapshot("invalid literal for int() with base 10: '-5.5'"),
                rusty_message = snapshot("  × Couldn't convert argument (-5.5) to integer...")
            )

    """

    def _assert_parse_error(
        template,
        django_message,
        rusty_message,
        exception=TemplateSyntaxError,
        rusty_exception=None,
    ):
        if request.param == "rusty":
            assert_same_tokens(template)
        message = django_message if request.param == "django" else rusty_message
        exception = (
            rusty_exception
            if request.param != "django" and rusty_exception
            else exception
        )
        with pytest.raises(exception) as exc_info:
            engines[request.param].from_string(template)
        assert str(exc_info.value) == message

    return _assert_parse_error


@all_engines
def assert_render_error(request):
    """
    A convenient method to test rendering exception with both engines.

    Example:
        def test_error(assert_render_error):
            assert_render_error(
                template="{{ foo|center:bar }}",
                context={"foo": "test", "bar": "-5.5"},
                exception=ValueError,
                django_message = snapshot("invalid literal for int() with base 10: '-5.5'"),
                rusty_message = snapshot("  × Couldn't convert argument (-5.5) to integer...")
            )
    """

    def _assert_render_error(
        template,
        context,
        exception,
        django_message,
        rusty_message,
        rusty_exception=None,
        request_factory=None,
    ):
        if request.param == "rusty":
            assert_same_tokens(template)
        message = django_message if request.param == "django" else rusty_message
        exception = (
            rusty_exception
            if request.param != "django" and rusty_exception
            else exception
        )
        template = engines[request.param].from_string(template)
        with pytest.raises(exception) as exc_info:
            template.render(context, request_factory)
        assert str(exc_info.value) == message

    return _assert_render_error


@all_engines
def engine_class(request):
    if request.param == "django":
        return DjangoTemplates
    return RustyTemplates


def locmem_config(*templates):
    loaders = [
        ("django.template.loaders.locmem.Loader", template) for template in templates
    ]
    return {
        "OPTIONS": {"loaders": loaders},
        "NAME": "locmem",
        "DIRS": (),
        "APP_DIRS": False,
    }
