"""Write src/timezones.txt from this machine's time zone database: UTC and every area/place."""
import pathlib
import zoneinfo

names = sorted(
    n
    for n in zoneinfo.available_timezones()
    if n == "UTC" or ("/" in n and not n.startswith(("posix/", "right/")))
)
pathlib.Path(__file__).parent.parent.joinpath("src/timezones.txt").write_text("\n".join(names) + "\n")
print(len(names), "time zones")
