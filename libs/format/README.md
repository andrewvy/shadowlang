# shadowlang/format

Values as people read them, in English: "5 min ago", "3 files", "$1,234.50", "3.4 MB".

It is pure: no effects to allow, no tables.

## Install

```sh
shadow lib add shadowlang/format
```

## Numbers and money

[format.number] puts commas between thousands, [format.short] shortens ("48K"), [format.bytes] is for sizes and [format.percent] for shares. [format.money] knows how many digits a currency has, and [format.cents] takes the whole numbers that payment services use:

```shadow
format.number(1234567) == "1,234,567" && format.cents(1999, "USD") == "$19.99" && format.cents(1200, "JPY") == "¥1,200"
```

## Words

```shadow
format.count(1, "file", "files") == "1 file" && format.list(["Ada", "Bo", "Cy"]) == "Ada, Bo and Cy"
```

## Time

[format.ago] and [format.until] take the moment it is now, so a test can say when that is. A page passes `std.Time.fromMs(Clock.now())`:

```shadow
let now = std.Time.fromSeconds(1000000);
format.ago(now, std.Time.fromSeconds(1000000 - 300)) == "5 min ago"
```

[format.date] writes the month as a word ("4 Mar 2026"), so nobody takes it for April 3rd. After a month, `ago` and `until` give the date in UTC. For another zone, find the date with `std.Time.inZone` and write that.
