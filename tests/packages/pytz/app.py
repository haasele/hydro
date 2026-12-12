import datetime

import pytz

utc = pytz.UTC
paris = pytz.timezone("Europe/Paris")
summer = paris.localize(datetime.datetime(2024, 7, 1, 12, 0, 0))
winter = paris.localize(datetime.datetime(2024, 1, 1, 12, 0, 0))
print("summer", summer.utcoffset(), summer.astimezone(utc).hour)
print("winter", winter.utcoffset(), winter.astimezone(utc).hour)
print("zone", paris.zone)
print("normalize", paris.normalize(summer).isoformat())

new_york = pytz.timezone("America/New_York")
meeting = new_york.localize(datetime.datetime(2024, 6, 1, 9, 0, 0))
print("meeting_utc", meeting.astimezone(utc).isoformat())
print("all_timezones", "Europe/Paris" in pytz.all_timezones)
print("country", pytz.country_timezones["FR"][:2])
