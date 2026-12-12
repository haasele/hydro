import click
from click.testing import CliRunner


@click.group()
@click.option("--verbose", is_flag=True, help="Enable verbose output.")
@click.pass_context
def cli(ctx, verbose):
    ctx.ensure_object(dict)
    ctx.obj["verbose"] = verbose


@cli.command()
@click.argument("name")
@click.option("--count", default=1, type=click.IntRange(1, 3))
@click.option("--color", type=click.Choice(["red", "blue"]), default="blue")
@click.pass_context
def greet(ctx, name, count, color):
    for _ in range(count):
        click.echo(f"hello {name} ({color}) verbose={ctx.obj['verbose']}")


@cli.command()
@click.option("--value", prompt="Value", default="42")
def scale(value):
    click.echo(f"scaled {int(value) * 2}")


runner = CliRunner()
for args in (
    ["greet", "world"],
    ["--verbose", "greet", "hydro", "--count", "2", "--color", "red"],
    ["scale", "--value", "7"],
):
    result = runner.invoke(cli, args)
    print(args, result.exit_code, result.output.strip())

bad = runner.invoke(cli, ["greet", "x", "--count", "9"])
print("bad", bad.exit_code, "Usage" in bad.output or "Invalid" in bad.output)
print("secho", click.style("colored", fg="green", bold=True) != "")
