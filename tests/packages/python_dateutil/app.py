import datetime

from dateutil import parser, relativedelta, rrule, tz

print("iso", parser.parse("2024-03-05T12:30:00Z").isoformat())
print("text", parser.parse("March 5, 2024").date().isoformat())
print("relative", (datetime.datetime(2024, 1, 31) + relativedelta.relativedelta(months=1)).isoformat())

delta = relativedelta.relativedelta(datetime.date(2024, 3, 1), datetime.date(2024, 1, 1))
print("delta", delta.months, delta.days, delta.years)
print("delta_add", (datetime.date(2024, 1, 1) + relativedelta.relativedelta(months=2, days=3)).isoformat())

rules = list(rrule.rrule(rrule.MONTHLY, count=3, dtstart=datetime.datetime(2024, 1, 1)))
print("rrule", [moment.date().isoformat() for moment in rules])

zone = tz.gettz("Europe/Paris")
print("tz", zone is not None)
aware = datetime.datetime(2024, 7, 1, 12, 0, tzinfo=zone)
print("offset", aware.utcoffset().total_seconds())
