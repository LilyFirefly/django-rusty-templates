import pytest
from django.utils.translation import override

from .utils import render


@pytest.mark.parametrize(
    "template,expected",
    [
        pytest.param('{{ _("Welcome") }}', "Willkommen", id="translated"),
        pytest.param("{{ _('Welcome')|upper }}", "WILLKOMMEN", id="filtered"),
        pytest.param("{% firstof _('Welcome') %}", "Willkommen", id="tag"),
        pytest.param('{{ _("<") }}', "<", id="safe"),
        pytest.param(r'{{ _("\"fred\"") }}', '"fred"', id="escaped-quote"),
        pytest.param('{{ _("100%") }}', "100%%", id="percent"),
        # Django bug: matches entry 75%% in msgid
        pytest.param('{{ _("75%") }}', "75 Prozent", id="percent-translated"),
        # Django bug: 50% does not match 50% in msgid, and the untranslated output gets an extra %
        pytest.param('{{ _("50%") }}', "50%%", id="percent-makemessages-msgid"),
        pytest.param(
            '{% autoescape off %}{{ _("<b>")|escape }}{% endautoescape %}',
            "<b>",
            id="autoescape-off-safe",
        ),
    ],
)
def test_translate_variable(assert_render, template, expected):
    with override("de"):
        assert_render(template=template, context={}, expected=expected)


def test_translate_default():
    expected = "Welcome\n\nGoodbye\n\n"

    assert render("translation.txt", {}, using="django") == expected
    assert render("translation.txt", {}, using="rusty") == expected


def test_translate_missing():
    expected = "Welcome\n\nGoodbye\n\n"

    with override("fr"):  # Deliberately missing translation
        assert render("translation.txt", {}, using="django") == expected
        assert render("translation.txt", {}, using="rusty") == expected


def test_translate_valid():
    expected = "Willkommen\n\nAuf Wiedersehen\n\n"
    with override("de"):
        assert render("translation.txt", {}, using="django") == expected
        assert render("translation.txt", {}, using="rusty") == expected
