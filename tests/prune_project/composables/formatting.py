"""Formatting composables; only the reachable path runs."""


def describe(name, score):
    return "[" + run formatting.upper(name) + ":" + str(run math_ops.double(score)) + "]"


def upper(text):
    return text.upper()


def unused_formatter(value):
    return "unused:" + str(value)
