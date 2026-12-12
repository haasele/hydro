from markupsafe import Markup, escape, escape_silent, soft_str

raw = '<script>alert("x & y")</script>'
escaped = escape(raw)
print("escape", escaped)
print("type", type(escaped).__name__)
print("markup", Markup("<b>%s</b>") % escaped)
print("format", Markup("<i>{}</i>").format(escape("a<b")))
print("striptags", Markup("<p>hello <b>world</b></p>").striptags())
print("unescape", Markup("&lt;x&gt;").unescape())
print("escape_silent", escape_silent(None), escape_silent("ok"))
print("soft_str", soft_str(b"bytes"), type(soft_str(1)).__name__)
print("concat", Markup("<a>") + escape("<b>") + "</a>")
print("contains", "&lt;" in escaped, "<" in escaped)
