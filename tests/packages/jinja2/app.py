from jinja2 import Environment, DictLoader, StrictUndefined, Template, select_autoescape

env = Environment(
    loader=DictLoader({
        "base.html": "<ul>{% block body %}{% for item in items %}<li>{{ item }}</li>{% endfor %}{% endblock %}</ul>",
        "child.html": "{% extends 'base.html' %}{% block body %}{% for item in items %}<li class='x'>{{ item|upper }}</li>{% endfor %}{% endblock %}",
    }),
    autoescape=select_autoescape(["html"]),
    undefined=StrictUndefined,
)
print(env.get_template("base.html").render(items=["a", "b"]))
print(env.get_template("child.html").render(items=["a", "b"]))

t = Template(
    "{% macro badge(n) %}[{{ n }}]{% endmacro %}"
    "{% for name in names if name %}{{ loop.index }}:{{ name|title|e }}{{ badge(loop.index) }};{% endfor %}"
)
print(t.render(names=["ada", "", "grace"]))

print(Template("{{ x|default('none') }}|{{ x is defined }}|{{ 3.14159|round(2) }}").render())
print(Template("{{ items|sort|join('-') }}").render(items=[3, 1, 2]))
print(Template("{{ '%s=%d'|format('n', 7) }}").render())
try:
    Template("{{ missing }}", undefined=StrictUndefined).render()
except Exception as exc:
    print("undefined", type(exc).__name__)
print(env.filters["upper"]("hydro"))
