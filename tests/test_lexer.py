from hypothesis import given, settings
from hypothesis.strategies import lists, sampled_from

from .conftest import assert_same_tokens

# Random strings would almost never contain a closed tag, so build templates from fragments.
# Simplest fragments first, because Hypothesis shrinks toward the start of the list.
FRAGMENTS = [
    "x",
    "é",
    " ",
    "\n",
    "\x1c",  # Whitespace to Python, but not to Rust.
    "{",
    "}",
    "%",
    "#",
    "{{",
    "}}",
    "{%",
    "%}",
    "{#",
    "#}",
    "{% verbatim %}",
    "{% endverbatim %}",
    "{% verbatim x %}",
    "{% endverbatim x %}",
    "{%\x1cverbatim\x1c%}",
    "{% endverbatim\x1c%}",
]


@settings(max_examples=1000)
@given(lists(sampled_from(FRAGMENTS), max_size=40).map("".join))
def test_lexer_matches_django(template):
    assert_same_tokens(template)
