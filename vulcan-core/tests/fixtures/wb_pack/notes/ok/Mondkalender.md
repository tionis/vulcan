---
type: calendar
schema: 1
canon: idea
universe: Chronicles
timeline: "[[Zeitlinie]]"
model: cycle
year_zero: true
format_positive: "{y} n. A."
format_negative: "{y} v. A."
format_zero: 0 A.
approx_prefix: "ca. "
format_day: "{d}. {month} {year}"
days_per_year: 366
months:
  - code: m1
    name: Erstmond
    days: 180
  - code: m2
    name: Zweitmond
    days: 180
intercalary:
  - code: fuenf
    name: Die Fünf Tage
    after_month: m2
    days: 5
  - code: stern
    name: Sternennacht
    after_month: m2
    days: 1
    leap: true
leap:
  - every: 4
    except_every: 100
    unless_every: 400
---
