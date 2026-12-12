import datetime
import zoneinfo

zoneinfo.reset_tzpath([])

paris = zoneinfo.ZoneInfo("Europe/Paris")
tokyo = zoneinfo.ZoneInfo("Asia/Tokyo")
summer = datetime.datetime(2024, 7, 1, 12, 0, tzinfo=paris)
print("key", paris.key)
print("offset", paris.utcoffset(datetime.datetime(2024, 7, 1)).total_seconds())
print("winter", paris.utcoffset(datetime.datetime(2024, 1, 1)).total_seconds())
print("tokyo", tokyo.utcoffset(datetime.datetime(2024, 7, 1)).total_seconds())
print("convert", summer.astimezone(tokyo).hour)
available = zoneinfo.available_timezones()
print("available", "Europe/Paris" in available, len(available) > 100)
