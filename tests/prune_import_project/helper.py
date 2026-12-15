"""Project helper with a private definition imported by another module."""


def public_helper():
    return 11


def _private_helper():
    return 42


def unused_helper():
    return 0
