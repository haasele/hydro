import pyparsing as pp

integer = pp.Word(pp.nums).set_parse_action(lambda t: int(t[0]))
ident = pp.Word(pp.alphas + "_", pp.alphanums + "_")
expr = pp.Forward()
atom = integer | ident | pp.Group(pp.Suppress("(") + expr + pp.Suppress(")"))
term = pp.infix_notation(
    atom,
    [
        (pp.one_of("* /"), 2, pp.opAssoc.LEFT),
        (pp.one_of("+ -"), 2, pp.opAssoc.LEFT),
    ],
)
expr <<= term

for text in ("1 + 2 * 3", "(1 + 2) * 3", "x - 4"):
    result = expr.parse_string(text, parse_all=True)
    print(text, "->", result.as_list())

grammar = pp.Suppress("GET") + pp.Word(pp.printables) + pp.Suppress("HTTP/1.1")
print("request", grammar.parse_string("GET /index.html HTTP/1.1").as_list())

kv = pp.Dict(pp.OneOrMore(pp.Group(ident + pp.Suppress("=") + integer)))
print("dict", kv.parse_string("a=1 b=2 c=3").as_dict())

try:
    expr.parse_string("1 +")
except pp.ParseException as exc:
    print("parse_error", exc.loc, exc.msg)
