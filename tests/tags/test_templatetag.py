import pytest
from inline_snapshot import snapshot


@pytest.mark.parametrize(
    "argument, expected",
    [
        ("openblock", "{%"),
        ("closeblock", "%}"),
        ("openvariable", "{{"),
        ("closevariable", "}}"),
        ("openbrace", "{"),
        ("closebrace", "}"),
        ("opencomment", "{#"),
        ("closecomment", "#}"),
    ],
)
def test_templatetag(assert_render, argument, expected):
    assert_render(
        template=f"{{% templatetag {argument} %}}",
        context={},
        expected=expected,
    )


def test_templatetag_combined(assert_render):
    assert_render(
        template="{% templatetag openblock %} templatetag openblock {% templatetag closeblock %}",
        context={},
        expected="{% templatetag openblock %}",
    )


def test_templatetag_no_args(assert_parse_error):
    assert_parse_error(
        template="{% templatetag %}",
        django_message=snapshot("'templatetag' statement takes one argument"),
        rusty_message=snapshot("""\
  × 'templatetag' statement takes one argument
   ╭────
 1 │ {% templatetag %}
   ·               ▲
   ·               ╰── missing argument
   ╰────
"""),
    )


def test_templatetag_invalid_argument(assert_parse_error):
    assert_parse_error(
        template="{% templatetag invalid %}",
        django_message=snapshot(
            "Invalid templatetag argument: 'invalid'. Must be one of: ['openblock', 'closeblock', 'openvariable', 'closevariable', 'openbrace', 'closebrace', 'opencomment', 'closecomment']"
        ),
        rusty_message=snapshot("""\
  × Invalid templatetag argument: 'invalid'
   ╭────
 1 │ {% templatetag invalid %}
   ·                ───┬───
   ·                   ╰── invalid argument
   ╰────
  help: Must be one of: openblock, closeblock, openvariable, closevariable,
        openbrace, closebrace, opencomment, closecomment
"""),
    )


def test_templatetag_string_argument(assert_parse_error):
    assert_parse_error(
        template='{% templatetag "openblock" %}',
        django_message=snapshot(
            "Invalid templatetag argument: '\"openblock\"'. Must be one of: ['openblock', 'closeblock', 'openvariable', 'closevariable', 'openbrace', 'closebrace', 'opencomment', 'closecomment']"
        ),
        rusty_message=snapshot("""\
  × Invalid templatetag argument: '"openblock"'
   ╭────
 1 │ {% templatetag "openblock" %}
   ·                ─────┬─────
   ·                     ╰── invalid argument
   ╰────
  help: Must be one of: openblock, closeblock, openvariable, closevariable,
        openbrace, closebrace, opencomment, closecomment
"""),
    )


def test_templatetag_too_many_args(assert_parse_error):
    assert_parse_error(
        template="{% templatetag openblock extra %}",
        django_message=snapshot("'templatetag' statement takes one argument"),
        rusty_message=snapshot("""\
  × 'templatetag' statement takes one argument
   ╭────
 1 │ {% templatetag openblock extra %}
   ·                          ──┬──
   ·                            ╰── extra argument
   ╰────
"""),
    )
