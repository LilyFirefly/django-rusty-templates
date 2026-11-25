import pytest
from django.utils.translation import override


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
