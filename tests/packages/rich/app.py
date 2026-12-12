import io

from rich.console import Console
from rich.panel import Panel
from rich.table import Table
from rich.text import Text

buffer = io.StringIO()
console = Console(file=buffer, width=60, force_terminal=False, color_system=None)

console.print("[bold]Hello[/bold]", "[red]world[/red]")
console.print("styled", style="italic underline")

table = Table(title="demo")
table.add_column("name")
table.add_column("value", justify="right")
table.add_row("alpha", "1")
table.add_row("beta", "22")
console.print(table)

console.print(Panel("body text", title="panel", expand=False))
console.print(Text("joined").append(" parts").stylize("bold"))

console.rule("section")
print(buffer.getvalue())
