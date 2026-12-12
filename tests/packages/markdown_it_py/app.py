from markdown_it import MarkdownIt

source = """# Title

Some **bold**, *italic* and `code`.

- one
- two
  - nested

> quote

```python
print("hi")
```

| a | b |
|---|---|
| 1 | 2 |

[link](https://example.com)
"""

md = MarkdownIt("commonmark").enable("table")
html = md.render(source)
print(html)
print("tokens", [token.type for token in md.parse(source)][:8])
print("inline", md.renderInline("**bold** and `code`"))
