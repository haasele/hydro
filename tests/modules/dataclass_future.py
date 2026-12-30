from __future__ import annotations

from dataclasses import dataclass, fields
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from somewhere import Widget


@dataclass
class Event:
    widget: Widget
    other: Widget | None = None
    count: int = 0


event = Event("w", count=2)
print(event)
print([(field.name, field.type) for field in fields(Event)])
