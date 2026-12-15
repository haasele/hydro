"""Second project module importing the private helper by name.

The entry point never calls ``_private_helper`` directly; the import binding
is the only reachability edge to the helper definition.
"""

try:
    from helper import _private_helper as private_value
except ImportError:
    def private_value():
        return 0


def work():
    return private_value()
