# shadowlang/tzdata

The IANA time zone data, as `std.Zone` values: every named zone with its history and the rule it follows from now on.

It is pure: no effects to allow, no tables. std does the arithmetic, and this library holds only the data, so a new IANA release is a new release of this library and nothing else.

## Install

```sh
shadow lib add shadowlang/tzdata
```

## Showing a time where someone is

Keep moments in UTC and the person's zone by its name. [tzdata.zone] finds the zone, and `std.Time.inZone` or `std.Time.isoIn` reads the clock there:

```shadow
let oslo = Option.withDefault(tzdata.zone("Europe/Oslo"), std.Zone.utc());
std.Time.isoIn(std.Time.fromSeconds(1782907200), oslo) == "2026-07-01T14:00:00.000+02:00"
```

## Reading a time someone typed

`std.Time.fromLocal` gives the moment a wall clock means in a zone, also on the days the clock changes. For a booking, keep the zone's name next to the moment: rules change, and the name is what lets you work it out again.

## Letting someone pick

[tzdata.names] lists the names for a menu. A browser knows its own: `Intl.DateTimeFormat().resolvedOptions().timeZone`. [tzdata.zone] also takes old names such as `US/Pacific`, and gives None for anything else, so check what a form sends:

```shadow
tzdata.zone("US/Pacific") != None && tzdata.zone("Mars/Olympus") == None
```

## Which data this is

[tzdata.version] is the IANA release. The source is written by `generate.py` from PyPI's `tzdata` package, and its tests compare it with Python's own answers for the same data.
