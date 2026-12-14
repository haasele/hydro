"""Arithmetic composables used by the pruning fixture."""


def double(value):
    return value * 2


def unused_add(a, b):
    return a + b


def unused_mul(a, b):
    return a * b


def unused_loop(limit):
    total = 0
    for item in range(limit):
        total += item
    return total
