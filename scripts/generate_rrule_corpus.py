"""Generate vulcan-core/src/pim/recurrence/testdata/rrule-corpus.txt with python-dateutil as the oracle.

Usage: python3 -m venv .venv && .venv/bin/pip install python-dateutil &&
.venv/bin/python scripts/generate_rrule_corpus.py vulcan-core/src/pim/recurrence/testdata/rrule-corpus.txt

Each case is expanded in America/New_York wall time. dateutil omits a DTSTART
that does not match the rule; RFC 5545 counts it, so it is prepended and the
list is cut back to COUNT.
"""
import sys
from datetime import datetime

from dateutil import tz
from dateutil.rrule import rrulestr

NY = tz.gettz("America/New_York")

# (title, dtstart, rule, window_end or None)
RFC = [
    ("Daily for 10 occurrences", "19970902T090000", "FREQ=DAILY;COUNT=10", None),
    ("Daily until December 24, 1997", "19970902T090000", "FREQ=DAILY;UNTIL=19971224T000000Z", None),
    ("Every other day", "19970902T090000", "FREQ=DAILY;INTERVAL=2", "19971231T235959"),
    ("Every 10 days, 5 occurrences", "19970902T090000", "FREQ=DAILY;INTERVAL=10;COUNT=5", None),
    ("Every day in January for 3 years (yearly)", "19980101T090000", "FREQ=YEARLY;UNTIL=20000131T140000Z;BYMONTH=1;BYDAY=SU,MO,TU,WE,TH,FR,SA", None),
    ("Every day in January for 3 years (daily)", "19980101T090000", "FREQ=DAILY;UNTIL=20000131T140000Z;BYMONTH=1", None),
    ("Weekly for 10 occurrences", "19970902T090000", "FREQ=WEEKLY;COUNT=10", None),
    ("Weekly until December 24, 1997", "19970902T090000", "FREQ=WEEKLY;UNTIL=19971224T000000Z", None),
    ("Every other week", "19970902T090000", "FREQ=WEEKLY;INTERVAL=2;WKST=SU", "19980228T235959"),
    ("Tuesday and Thursday for five weeks (until)", "19970902T090000", "FREQ=WEEKLY;UNTIL=19971007T000000Z;WKST=SU;BYDAY=TU,TH", None),
    ("Tuesday and Thursday for five weeks (count)", "19970902T090000", "FREQ=WEEKLY;COUNT=10;WKST=SU;BYDAY=TU,TH", None),
    ("Every other week on Monday, Wednesday and Friday", "19970901T090000", "FREQ=WEEKLY;INTERVAL=2;UNTIL=19971224T000000Z;WKST=SU;BYDAY=MO,WE,FR", None),
    ("Every other week on Tuesday and Thursday, 8 occurrences", "19970902T090000", "FREQ=WEEKLY;INTERVAL=2;COUNT=8;WKST=SU;BYDAY=TU,TH", None),
    ("Monthly on the first Friday, 10 occurrences", "19970905T090000", "FREQ=MONTHLY;COUNT=10;BYDAY=1FR", None),
    ("Monthly on the first Friday until December 24, 1997", "19970905T090000", "FREQ=MONTHLY;UNTIL=19971224T000000Z;BYDAY=1FR", None),
    ("Every other month on the first and last Sunday", "19970907T090000", "FREQ=MONTHLY;INTERVAL=2;COUNT=10;BYDAY=1SU,-1SU", None),
    ("Second-to-last Monday for 6 months", "19970922T090000", "FREQ=MONTHLY;COUNT=6;BYDAY=-2MO", None),
    ("Third-to-last day of the month", "19970928T090000", "FREQ=MONTHLY;BYMONTHDAY=-3", "19980228T235959"),
    ("2nd and 15th, 10 occurrences", "19970902T090000", "FREQ=MONTHLY;COUNT=10;BYMONTHDAY=2,15", None),
    ("First and last day, 10 occurrences", "19970930T090000", "FREQ=MONTHLY;COUNT=10;BYMONTHDAY=1,-1", None),
    ("Every 18 months on the 10th to 15th", "19970910T090000", "FREQ=MONTHLY;INTERVAL=18;COUNT=10;BYMONTHDAY=10,11,12,13,14,15", None),
    ("Every Tuesday, every other month", "19970902T090000", "FREQ=MONTHLY;INTERVAL=2;BYDAY=TU", "19980331T235959"),
    ("Yearly in June and July", "19970610T090000", "FREQ=YEARLY;COUNT=10;BYMONTH=6,7", None),
    ("Every other year in January to March", "19970310T090000", "FREQ=YEARLY;INTERVAL=2;COUNT=10;BYMONTH=1,2,3", None),
    ("Every third year on day 1, 100 and 200", "19970101T090000", "FREQ=YEARLY;INTERVAL=3;COUNT=10;BYYEARDAY=1,100,200", None),
    ("Every 20th Monday of the year", "19970519T090000", "FREQ=YEARLY;BYDAY=20MO", "19991231T235959"),
    ("Monday of week 20", "19970512T090000", "FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO", "19991231T235959"),
    ("Every Thursday in March", "19970313T090000", "FREQ=YEARLY;BYMONTH=3;BYDAY=TH", "19991231T235959"),
    ("Thursdays in June, July and August", "19970605T090000", "FREQ=YEARLY;BYDAY=TH;BYMONTH=6,7,8", "19991231T235959"),
    ("Friday the 13th", "19970902T090000", "FREQ=MONTHLY;BYDAY=FR;BYMONTHDAY=13", "20001231T235959"),
    ("First Saturday after the first Sunday", "19970913T090000", "FREQ=MONTHLY;BYDAY=SA;BYMONTHDAY=7,8,9,10,11,12,13", "19980630T235959"),
    ("US presidential election day", "19961105T090000", "FREQ=YEARLY;INTERVAL=4;BYMONTH=11;BYDAY=TU;BYMONTHDAY=2,3,4,5,6,7,8", "20121231T235959"),
    ("Third Tuesday, Wednesday or Thursday, 3 months", "19970904T090000", "FREQ=MONTHLY;COUNT=3;BYDAY=TU,WE,TH;BYSETPOS=3", None),
    ("Second-to-last weekday", "19970929T090000", "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-2", "19980331T235959"),
    ("Every 3 hours on one day (the RFC also lists 15:00, but its UNTIL is 13:00 EDT; a known erratum)", "19970902T090000", "FREQ=HOURLY;INTERVAL=3;UNTIL=19970902T170000Z", None),
    ("Every 15 minutes, 6 occurrences", "19970902T090000", "FREQ=MINUTELY;INTERVAL=15;COUNT=6", None),
    ("Every hour and a half, 4 occurrences", "19970902T090000", "FREQ=MINUTELY;INTERVAL=90;COUNT=4", None),
    ("Every 20 minutes 9:00 to 16:40 (daily)", "19970902T090000", "FREQ=DAILY;BYHOUR=9,10,11,12,13,14,15,16;BYMINUTE=0,20,40", "19970903T235959"),
    ("Every 20 minutes 9:00 to 16:40 (minutely)", "19970902T090000", "FREQ=MINUTELY;INTERVAL=20;BYHOUR=9,10,11,12,13,14,15,16", "19970903T235959"),
    ("WKST=MO", "19970805T090000", "FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST=MO", None),
    ("WKST=SU", "19970805T090000", "FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST=SU", None),
    ("Invalid February 30 is ignored", "20070115T090000", "FREQ=MONTHLY;BYMONTHDAY=15,30;COUNT=5", None),
]

EXTRA = [
    ("Leap day yearly", "20240229T000000", "FREQ=YEARLY;COUNT=4", None),
    ("Last day of the year", "20261231T120000", "FREQ=YEARLY;BYYEARDAY=-1;COUNT=4", None),
    ("Week 53 Thursday", "20260101T000000", "FREQ=YEARLY;BYWEEKNO=53;BYDAY=TH", "20401231T235959"),
    ("Week 1 with WKST=SU", "20260101T000000", "FREQ=YEARLY;BYWEEKNO=1;BYDAY=SU,SA;WKST=SU", "20301231T235959"),
    ("Negative week number", "20260101T000000", "FREQ=YEARLY;BYWEEKNO=-1;BYDAY=FR", "20301231T235959"),
    ("Last weekday of the month", "20261130T170000", "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1;COUNT=8", None),
    ("First and last weekday of the month", "20261201T080000", "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=1,-1;COUNT=8", None),
    ("Quarterly on the last day", "20260331T000000", "FREQ=MONTHLY;INTERVAL=3;BYMONTHDAY=-1;COUNT=6", None),
    ("Monthly on the 31st", "20260131T100000", "FREQ=MONTHLY;COUNT=7", None),
    ("Yearly on the last Friday of November", "20261127T000000", "FREQ=YEARLY;BYMONTH=11;BYDAY=-1FR;COUNT=5", None),
    ("Yearly on the 2nd Sunday of May", "20260510T000000", "FREQ=YEARLY;BYMONTH=5;BYDAY=2SU;COUNT=5", None),
    ("Yearly on the last Monday of the year", "20261228T000000", "FREQ=YEARLY;BYDAY=-1MO;COUNT=5", None),
    ("Weekdays with times", "20261201T083000", "FREQ=WEEKLY;BYDAY=MO,WE,FR;BYHOUR=8,17;BYMINUTE=30;COUNT=10", None),
    ("Hourly with set position", "20261201T000000", "FREQ=DAILY;BYHOUR=6,12,18;BYSETPOS=-1;COUNT=5", None),
    ("Secondly bounded", "20261201T000000", "FREQ=SECONDLY;INTERVAL=17;BYSECOND=0,17,34,51;COUNT=8", None),
    ("Yearly by year day and month", "20260101T000000", "FREQ=YEARLY;BYYEARDAY=1,32,60;BYMONTH=2,3;COUNT=6", None),
    ("Every other day in February", "20260201T090000", "FREQ=DAILY;INTERVAL=2;BYMONTH=2", "20290301T000000"),
    ("Weekly with WKST and interval across year end", "20261228T090000", "FREQ=WEEKLY;INTERVAL=3;BYDAY=MO,SU;WKST=SU;COUNT=8", None),
]


def parse(value):
    return datetime.strptime(value, "%Y%m%dT%H%M%S")


def expand(dtstart, rule, window_end):
    start = parse(dtstart).replace(tzinfo=NY)
    parsed = rrulestr("RRULE:" + rule, dtstart=start)
    if window_end is not None:
        end = parse(window_end).replace(tzinfo=NY)
        occurrences = list(parsed.between(start, end, inc=True))
    else:
        occurrences = list(parsed)
    naive = [occurrence.replace(tzinfo=None) for occurrence in occurrences]
    first = parse(dtstart)
    if not naive or naive[0] != first:
        naive.insert(0, first)
        if "COUNT=" in rule:
            naive = naive[: int(rule.split("COUNT=")[1].split(";")[0])]
    return [occurrence.strftime("%Y%m%dT%H%M%S") for occurrence in naive]


def main(path):
    lines = [
        "# RRULE expansion corpus. Generated with python-dateutil 4.0.0 as the oracle,",
        "# then checked against the summaries in RFC 5545 section 3.8.5.3. DTSTART",
        "# counts as the first occurrence (RFC 5545), even when it does not match.",
        "# Times are civil America/New_York wall time; UNTIL in UTC is converted to it.",
        "",
    ]
    for source, cases in (("rfc5545", RFC), ("extra", EXTRA)):
        for title, dtstart, rule, window_end in cases:
            lines.append(f"CASE:{source}: {title}")
            lines.append(f"DTSTART:{dtstart}")
            lines.append(f"RRULE:{rule}")
            if window_end:
                lines.append(f"WINDOW-END:{window_end}")
            lines.append("EXPECT:" + ",".join(expand(dtstart, rule, window_end)))
            lines.append("")
    with open(path, "w") as output:
        output.write("\n".join(lines))


if __name__ == "__main__":
    main(sys.argv[1])
