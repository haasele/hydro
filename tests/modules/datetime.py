from datetime import date, datetime, time, timedelta, timezone

dt = datetime(2020, 1, 2, 3, 4, 5, 6)
print(dt)
print(repr(dt))
print(dt.isoformat())
print(dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second, dt.microsecond)
print(dt.weekday(), dt.isoweekday(), dt.isocalendar())
print(dt.timestamp() if dt.tzinfo else "naive timestamp skipped")
print(dt.date(), dt.time(), dt.timetz())
print(dt + timedelta(days=1, seconds=30))
print(dt - timedelta(days=1))
print(dt - datetime(2020, 1, 1))
print(dt.replace(year=2021, tzinfo=timezone.utc).isoformat())

td = timedelta(days=2, seconds=3, microseconds=4)
print(td)
print(td.days, td.seconds, td.microseconds)
print(td.total_seconds())
print(td + timedelta(hours=1))
print(-td, abs(-td))
print(td * 2, td / 2)
print(timedelta(0))
print(timedelta(days=1) > timedelta(hours=23))
print(dt.strftime("%Y-%m-%d %H:%M:%S %a %b"))
print(datetime.strptime("2020-01-02 03:04:05", "%Y-%m-%d %H:%M:%S"))
print(datetime.strptime("2020-01-02", "%Y-%m-%d").date())
print(datetime.fromisoformat("2020-01-02T03:04:05"))
print(datetime.fromisoformat("2020-01-02"))
print(datetime.fromisoformat("2020-01-02T03:04:05+02:00"))
print(dt.strftime("%j %U %W %w"))
print(datetime(2020, 1, 2).strftime("%Y/%m/%d"))
print(date(2020, 2, 29).isoformat())
print(date.fromisoformat("2020-02-29"))
print(date(2020, 2, 29).toordinal())
print(date.fromordinal(737424).isoformat())
print(time(1, 2, 3, 4).isoformat())
print(time.fromisoformat("01:02:03.000004"))
print(repr(time(1, 2)))
print(time(1, 2) < time(1, 3))
tz = timezone(timedelta(hours=2))
print(tz, repr(tz), tz.utcoffset(None), tz.tzname(None))
print(dt.replace(tzinfo=tz).isoformat())
print(dt.replace(tzinfo=timezone.utc).astimezone(timezone(timedelta(hours=1))).isoformat())
print(dt.astimezone(timezone.utc).isoformat())
print(datetime(1970, 1, 1, tzinfo=timezone.utc).timestamp())
print(datetime.fromtimestamp(0, timezone.utc).isoformat())
print(datetime.min.isoformat(), datetime.max.isoformat())
print(date.min.isoformat(), date.max.isoformat())
print(timedelta.max, timedelta.min)
print(dt.ctime() if False else "skip ctime")
print(dt.__class__.__name__, dt.date().__class__.__name__)
print(datetime.combine(date(2020, 1, 2), time(3, 4, 5)))
print(dt.utcoffset(), dt.dst(), dt.tzname())
print(datetime(2020, 1, 1, tzinfo=timezone.utc).utcoffset())
print(timezone.utc.utcoffset(None), timezone.utc.tzname(None))
print(timedelta(seconds=90))
print(timedelta(days=-1, seconds=1))
print(date(2020, 1, 2) - date(2020, 1, 1))
print(date(2020, 1, 1) + timedelta(days=1))

for args in [(2020, 13, 1), (2020, 1, 32), (2020, 2, 30)]:
    try:
        date(*args)
    except ValueError as exc:
        print(type(exc).__name__, str(exc))
try:
    datetime.strptime("2020", "%Y-%m")
except ValueError as exc:
    print(type(exc).__name__)
try:
    datetime.fromisoformat("nope")
except ValueError as exc:
    print(type(exc).__name__)
try:
    dt + 1
except TypeError as exc:
    print(type(exc).__name__)
try:
    datetime(2020, 1, 1) < 1
except TypeError as exc:
    print(type(exc).__name__)
print(datetime(2020, 1, 2, 3, 4, 5, 6), datetime(2020, 1, 2, 3, 4, 5))
print(str(date(2020, 1, 2)), repr(date(2020, 1, 2)))
print(str(time(3, 4)), repr(time(3, 4)))
