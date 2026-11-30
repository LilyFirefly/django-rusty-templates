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
