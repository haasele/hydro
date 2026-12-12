from pygments import highlight, lex
from pygments.lexers import PythonLexer, JsonLexer, get_lexer_by_name
from pygments.formatters import HtmlFormatter, RawTokenFormatter
from pygments.styles import get_style_by_name
from pygments.token import Token

code = "def add(a, b):\n    return a + b  # sum\n"
tokens = list(lex(code, PythonLexer()))
print("token_count", len(tokens))
for ttype, value in tokens[:8]:
    print(str(ttype), repr(value))

html = highlight(code, PythonLexer(), HtmlFormatter(nowrap=True))
print("html", html.strip())
raw = highlight('{"a": 1}', JsonLexer(), RawTokenFormatter())
print("raw_has_name", b"Name.Tag" in raw)
print("lexer", get_lexer_by_name("json").name)
print("style", get_style_by_name("default").name)
print("is_keyword", Token.Keyword in Token.Keyword.Namespace)
print("string", highlight("x = 'hi'", PythonLexer(), HtmlFormatter(nowrap=True)).strip())
