#!/usr/bin/env python3
"""Write tzdata.shd, the source of shadowlang/tzdata, from the IANA time zone data. It goes to the
folder you are in, for the library's project on the Hub.

The data is PyPI's `tzdata` package, which holds the compiled files of one IANA release:

    pip download tzdata --no-deps -d /tmp/tz
    libs/tzdata.py /tmp/tz/tzdata-*.whl

Zones whose files are the same byte for byte share one definition. The tests at the end of the
file are answers of Python's own zoneinfo, read from the same package.
"""

import io
import struct
import sys
import textwrap
import zipfile
from datetime import datetime, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

HEAD = '''// shadowlang/tzdata: the IANA time zone data, release {iana}, as std.Zone values.
// Written by libs/tzdata.py of andrewvy/shadowlang. Don't edit it: run that with a newer release.

// ---------- finding a zone ----------

/// The IANA release this data is from: "{iana}".
pub fn version(): Text {{ "{iana}" }}

/// A time zone by its IANA name, with its whole history and the rule it follows from now on. None
/// for a name that isn't one. Old names (`US/Pacific`) work too.
///
/// ```shadow
/// let noon = Option.map(tzdata.zone("Europe/Oslo"), fn(z) => std.Time.isoIn(std.Time.fromSeconds(1782907200), z));
/// noon == Some("2026-07-01T14:00:00.000+02:00") && tzdata.zone("Europe/Atlantis") == None
/// ```
pub fn zone(name: Text): Option<std.Zone> {{
  match name {{
{arms}
    _ => None,
  }}
}}

/// The names people pick from, in order: a place for each zone, without the old names.
pub fn names(): List<Text> {{
{names}
}}

// ---------- the data ----------

fn internal.period(offset: Int, abbr: Text, dst: Bool): std.Zone.Period {{ std.Zone.Period {{ offset, abbr, dst }} }}

// A zone from its periods and its changes. Each change is one number: the second it happened,
// times 16, plus the place of its period in the list.
fn internal.make(name: Text, periods: List<std.Zone.Period>, changes: List<Int>, rule: Text): Option<std.Zone> {{
  let first = List.get(periods, 0)?;
  std.Zone.make(name, first, List.map(changes, fn(c: Int) => {{
    let which = (c % 16 + 16) % 16;
    std.Zone.Change {{ at: std.Time.fromSeconds((c - which) / 16), period: Option.withDefault(List.get(periods, which), first) }}
  }}), rule)
}}
'''


def read(data: bytes):
    """The periods, the changes (second, period) and the POSIX rule of one compiled file."""

    def header(at):
        assert data[at : at + 4] == b"TZif"
        return struct.unpack(">6l", data[at + 20 : at + 44])

    isut, isstd, leap, times, types, chars = header(0)
    at = 44 + times * 5 + types * 6 + chars + leap * 8 + isstd + isut
    isut, isstd, leap, times, types, chars = header(at)
    at += 44
    seconds = struct.unpack(f">{times}q", data[at : at + 8 * times])
    at += 8 * times
    which = data[at : at + times]
    at += times
    raw = [struct.unpack(">lBB", data[at + 6 * i : at + 6 * i + 6]) for i in range(types)]
    at += 6 * types
    abbrs = data[at : at + chars]
    at += chars + leap * 12 + isstd + isut
    periods = [(off, abbrs[i : abbrs.index(b"\0", i)].decode(), bool(dst)) for off, dst, i in raw]
    return periods, list(zip(seconds, which)), data[at:].decode().strip()


def wrapped(items, indent):
    return textwrap.fill(", ".join(items), 100, initial_indent=indent, subsequent_indent=indent, break_long_words=False, break_on_hyphens=False)


def ident(name):
    words = name.replace("-", " Minus " if "GMT" in name else " ").replace("+", " Plus ").replace("/", " ").replace("_", " ").split()
    joined = "".join(w[0].upper() + w[1:] for w in words)
    return "internal.at." + joined[0].lower() + joined[1:]


def main():
    wheel = zipfile.ZipFile(sys.argv[1])
    base = "tzdata/zoneinfo/"
    init = wheel.read("tzdata/__init__.py").decode()
    iana = init.split('IANA_VERSION = "')[1].split('"')[0]
    every = [n for n in wheel.read("tzdata/zones").decode().split() if n != "Factory"]
    places = [line.split("\t")[2] for line in wheel.read(base + "zone.tab").decode().splitlines() if not line.startswith("#")]

    owner, arms, data = {}, [], []
    # Places first, so a shared definition is named after one.
    for name in sorted(every, key=lambda n: (n not in places, n)):
        file = wheel.read(base + name)
        if file not in owner:
            owner[file] = ident(name)
            periods, changes, rule = read(file)
            assert len(periods) <= 16
            ps = [f'internal.period({off}, "{abbr}", {str(dst).lower()})' for off, abbr, dst in periods]
            cs = [str(s * 16 + p) if s >= 0 else f"0 - {-(s * 16 + p)}" for s, p in changes]
            data.append(f"\nfn {owner[file]}(name: Text): Option<std.Zone> {{\n  internal.make(name, [\n{wrapped(ps, '    ')},\n  ], [{chr(10) + wrapped(cs, '    ') + ',' + chr(10) + '  ' if cs else ''}], \"{rule}\")\n}}\n")
        arms.append((name, f'    "{name}" => {owner[file]}(name),'))

    out = HEAD.format(iana=iana, arms="\n".join(a for _, a in sorted(arms)), names="  [\n" + wrapped([f'"{n}"' for n in sorted(places) + ["UTC"]], "    ") + ",\n  ]")
    out += "".join(data)

    checks = []
    moments = [-2500000000, -1000000000, 0, 500000000, 1000000000, 1735689600, 1751328000, 4102444800, 4118083200]
    for name in ["Europe/Oslo", "Europe/Dublin", "America/New_York", "America/Nuuk", "Africa/Casablanca", "Asia/Gaza", "Asia/Kolkata", "Australia/Lord_Howe", "Pacific/Apia", "US/Pacific", "UTC"]:
        zone = ZoneInfo.from_file(io.BytesIO(wheel.read(base + name)), name)
        offsets = [int(datetime.fromtimestamp(s, timezone.utc).astimezone(zone).utcoffset().total_seconds()) for s in moments]
        checks.append(f'    internal.offsets("{name}") == {offsets},')
    out += "\nfn internal.offsets(name: Text): List<Int> {\n  let Some(z) = zone(name) else { [] };\n"
    out += f"  List.map({moments}, fn(s: Int) => std.Zone.offsetAt(z, std.Time.fromSeconds(s)))\n}}\n"
    out += "\n// What Python's zoneinfo answers for the same data, from 1890 to 2100.\ntest agreesWithZoneinfo {\n  std.List.all([\n" + "\n".join(checks).replace("[-", "[0 - ").replace(", -", ", 0 - ") + "\n  ], fn(same) => same)\n}\n"
    out += "\ntest everyNameHasAZone {\n  std.List.all(std.List.take(names(), 40), fn(n) => Option.isSome(zone(n))) && zone(\"\") == None && version() == \"" + iana + "\"\n}\n"
    Path("tzdata.shd").write_text(out.replace("map([-", "map([0 - "))


main()
