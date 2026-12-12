import pluggy

hookspec = pluggy.HookspecMarker("demo")
hookimpl = pluggy.HookimplMarker("demo")


class Spec:
    @hookspec
    def compute(self, value):
        """Compute a value."""

    @hookspec(firstresult=True)
    def choose(self, name):
        """Choose one result."""


class Doubler:
    @hookimpl
    def compute(self, value):
        return value * 2

    @hookimpl
    def choose(self, name):
        return f"doubler:{name}"


class Adder:
    @hookimpl
    def compute(self, value):
        return value + 10


manager = pluggy.PluginManager("demo")
manager.add_hookspecs(Spec)
manager.register(Doubler(), name="doubler")
manager.register(Adder(), name="adder")
print("compute", sorted(manager.hook.compute(value=21)))
print("choose", manager.hook.choose(name="x"))
print("plugins", sorted(name for name, _ in manager.list_name_plugin()))
print("has", manager.has_plugin("adder"), manager.has_plugin("missing"))
print("version", pluggy.__version__)
