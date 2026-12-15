"""Lazily loaded stdlib module importing a private email.utils helper."""

import email.utils


def render_policy_value(value: str) -> str:
    from email.policy import default
    return value + ":" + str(default.max_line_length)


def unused_probe() -> str:
    return email.utils.formatdate(0, usegmt=True)
