import pytest
from django.utils.translation import override
from inline_snapshot import snapshot


@pytest.mark.parametrize(
    "language,expected",
    (
        ("en", "Welcome"),
        ("fr", "Welcome"),
        ("de", "Willkommen"),
    ),
)
def test_translate(assert_render, language, expected):
    template = "{% load translate from i18n %}{% translate 'Welcome' %}"

    with override(language):
        assert_render(template=template, context={}, expected=expected)


@pytest.mark.parametrize(
    "language,expected",
    (
        ("en", "Welcome"),
        ("fr", "Welcome"),
        ("de", "Willkommen"),
    ),
)
def test_translate_variable(assert_render, language, expected):
    template = "{% load translate from i18n %}{% translate content %}"

    with override(language):
        assert_render(
            template=template, context={"content": "Welcome"}, expected=expected
        )


def test_translate_no_arg(assert_parse_error):
    template = "{% load translate from i18n %}{% translate %}"

    django_message = snapshot("'translate' takes at least one argument")
    rusty_message = snapshot("""\
  × Expected an argument
   ╭────
 1 │ {% load translate from i18n %}{% translate %}
   ·                               ───────┬───────
   ·                                      ╰── here
   ╰────
""")
    assert_parse_error(
        template=template, django_message=django_message, rusty_message=rusty_message
    )


def test_translate_multiple_args(assert_parse_error):
    template = "{% load translate from i18n %}{% translate 'one' two %}"

    django_message = snapshot(
        "Unknown argument for 'translate' tag: 'two'. The only options available are 'noop', 'context' \"xxx\", and 'as VAR'."
    )
    rusty_message = snapshot("""\
  × Unexpected positional argument
   ╭────
 1 │ {% load translate from i18n %}{% translate 'one' two %}
   ·                                                  ─┬─
   ·                                                   ╰── here
   ╰────
  help: Valid options are 'noop', 'context "xxx"' and 'as VAR'
""")
    assert_parse_error(
        template=template, django_message=django_message, rusty_message=rusty_message
    )
