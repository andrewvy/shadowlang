//! How std writes the values of its types that stand for one thing: decimals, dates and instants.
//! A column of a database holds these texts, JSON has them, and so does the default of a field.
//! `shadow-libs/tests/it/columns.rs` checks that they are what `Encode` writes in Shadowlang.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

// ---------- decimals ----------

/// A `std.Dec`: these digits, with the point `places` from their end. It keeps the zeros at its
/// end, which make no difference to what it is: 3.50 is 3.5.
#[derive(Clone, Copy, Debug)]
pub struct Dec {
    units: i64,
    places: u8,
}

/// The most places a decimal has.
const MOST_PLACES: u8 = 18;

impl Dec {
    pub fn new(units: i64, places: i64) -> Option<Dec> {
        let places = u8::try_from(places).ok().filter(|p| *p <= MOST_PLACES)?;
        Some(Dec { units, places })
    }

    /// What std keeps of it: its digits, and how many of them are after the point.
    pub fn units_and_places(self) -> (i64, i64) {
        (self.units, self.places.into())
    }

    /// Its digits at the most places.
    fn at_most(self) -> i128 {
        i128::from(self.units) * 10i128.pow(u32::from(MOST_PLACES - self.places))
    }
}

impl PartialEq for Dec {
    fn eq(&self, other: &Dec) -> bool {
        self.at_most() == other.at_most()
    }
}

impl Eq for Dec {}

impl PartialOrd for Dec {
    fn partial_cmp(&self, other: &Dec) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Dec {
    fn cmp(&self, other: &Dec) -> Ordering {
        self.at_most().cmp(&other.at_most())
    }
}

/// `3.50`, `-0.5`, `100`: a digit before the point, and all after it.
impl fmt::Display for Dec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let places = usize::from(self.places);
        let digits = format!("{:0>1$}", self.units.unsigned_abs(), places + 1);
        let (whole, rest) = digits.split_at(digits.len() - places);
        let sign = if self.units < 0 { "-" } else { "" };
        if places == 0 { write!(f, "{sign}{whole}") } else { write!(f, "{sign}{whole}.{rest}") }
    }
}

/// Only what [`Dec`] is written as.
impl FromStr for Dec {
    type Err = ();
    fn from_str(s: &str) -> Result<Dec, ()> {
        let places = s.split_once('.').map_or(0, |(_, rest)| rest.len());
        let units = s.replacen('.', "", 1).parse().map_err(|_| ())?;
        let d = Dec::new(units, places as i64).ok_or(())?;
        if d.to_string() == s { Ok(d) } else { Err(()) }
    }
}

// ---------- dates and times ----------

/// A `std.Date`.
#[derive(Clone, Copy)]
pub struct Day {
    pub year: i64,
    pub month: i64,
    pub day: i64,
}

impl Day {
    fn is_real(self) -> bool {
        let leap = self.year % 4 == 0 && self.year % 100 != 0 || self.year % 400 == 0;
        let days = match self.month {
            2 => 28 + i64::from(leap),
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => 0,
        };
        (1..=days).contains(&self.day)
    }

    /// `2026-11-30`. These texts are in the order of the days, so a year that doesn't have four
    /// digits is written its own way: one after 9999 with a letter in front, which comes after
    /// every digit, and one before 0 with a `-`, which comes before, and how long after the first
    /// year of all it is.
    pub fn text(self) -> Option<String> {
        let (month, day) = (self.month, self.day);
        let year = match self.year {
            0..=9999 => format!("{:04}", self.year),
            10_000.. => format!("Y{:019}", self.year),
            _ => format!("-{:019}", self.year.wrapping_sub(i64::MIN)),
        };
        self.is_real().then(|| format!("{year}-{month:02}-{day:02}"))
    }

    /// Only what [`Day::text`] gives.
    pub fn read(s: &str) -> Option<Day> {
        let number = |s: &str| if s.bytes().all(|b| b.is_ascii_digit()) { s.parse::<i64>().ok() } else { None };
        let (year, rest) = s.split_at_checked(s.len().checked_sub(6)?)?;
        let year = match year.as_bytes().first()? {
            b'Y' => number(&year[1..])?,
            b'-' => number(&year[1..])?.wrapping_add(i64::MIN),
            _ => number(year)?,
        };
        let (month, day) = rest.strip_prefix('-')?.split_once('-')?;
        let d = Day { year, month: number(month)?, day: number(day)? };
        (d.text()? == s).then_some(d)
    }

    /// The day this many days after 1970-01-01 (Howard Hinnant's algorithm).
    fn from_days(days: i64) -> Day {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let of_era = z.rem_euclid(146_097);
        let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year + year / 4 - year / 100);
        let m = (5 * of_year + 2) / 153;
        let month = if m < 10 { m + 3 } else { m - 9 };
        Day { year: year + era * 400 + i64::from(month <= 2), month, day: of_year - (153 * m + 2) / 5 + 1 }
    }

    /// How many days after 1970-01-01 it is.
    fn days(self) -> i128 {
        let y = i128::from(self.year) - i128::from(self.month <= 2);
        let (era, year) = (y.div_euclid(400), y.rem_euclid(400));
        let of_year = i128::from((153 * ((self.month + 9) % 12) + 2) / 5 + self.day - 1);
        era * 146_097 + year * 365 + year / 4 - year / 100 + of_year - 719_468
    }
}

const DAY: i64 = 86_400_000;

/// `2026-11-30T09:00:00.000Z`, for milliseconds since 1970.
pub fn instant_text(ms: i64) -> String {
    let day = Day::from_days(ms.div_euclid(DAY)).text().unwrap_or_default();
    let t = ms.rem_euclid(DAY);
    format!("{day}T{:02}:{:02}:{:02}.{:03}Z", t / 3_600_000, t / 60_000 % 60, t / 1000 % 60, t % 1000)
}

/// Only what [`instant_text`] gives.
pub fn instant_ms(s: &str) -> Option<i64> {
    let (day, time) = s.split_once('T')?;
    let number = |from: usize, to: usize| time.get(from..to)?.parse::<i64>().ok();
    let t = ((number(0, 2)? * 60 + number(3, 5)?) * 60 + number(6, 8)?) * 1000 + number(9, 12)?;
    let ms = i64::try_from(Day::read(day)?.days() * i128::from(DAY) + i128::from(t)).ok()?;
    (instant_text(ms) == s).then_some(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i64, month: i64, day: i64) -> Option<String> {
        Day { year, month, day }.text()
    }

    #[test]
    fn dates_are_in_the_order_of_their_texts() {
        let days = [(i64::MIN, 1, 1), (-10_000, 12, 31), (-44, 3, 15), (-1, 12, 31), (0, 1, 1), (999, 2, 3), (2024, 2, 29), (2026, 11, 30), (9999, 12, 31)];
        let later = [(10_000, 1, 1), (56_948, 5, 1), (i64::MAX, 12, 31)];
        let texts: Vec<String> = days.into_iter().chain(later).map(|(y, m, d)| date(y, m, d).unwrap()).collect();
        assert_eq!(texts[5..9], ["0999-02-03", "2024-02-29", "2026-11-30", "9999-12-31"]);
        assert!(texts.is_sorted() && texts.windows(2).all(|w| w[0] != w[1]), "{texts:?}");
        for t in &texts {
            assert_eq!(Day::read(t).and_then(Day::text).as_ref(), Some(t));
        }
        for (y, m, d) in [(2026, 2, 29), (2100, 2, 29), (2026, 13, 1), (2026, 0, 1), (2026, 4, 31), (2026, 1, 0), (2026, 1, -1)] {
            assert_eq!(date(y, m, d), None);
        }
        for t in ["", "2026", "2026-02-29", "26-02-03", "2026-2-03", "02026-02-03", "+012026-02-03", "2026-02-03 ", "é026-02-03", "2026-é1", "-1-02-03"] {
            assert!(Day::read(t).is_none(), "{t}");
        }
    }

    #[test]
    fn instants_are_in_the_order_of_their_texts() {
        let ms = [i64::MIN, -62_167_219_200_001, -62_167_219_200_000, -1, 0, 1, 1_796_029_200_000, 253_402_300_799_999, 253_402_300_800_000, i64::MAX];
        let texts = ms.map(instant_text);
        assert_eq!(texts[2..5], ["0000-01-01T00:00:00.000Z", "1969-12-31T23:59:59.999Z", "1970-01-01T00:00:00.000Z"]);
        assert_eq!(texts[6..8], ["2026-11-30T09:00:00.000Z", "9999-12-31T23:59:59.999Z"]);
        assert!(texts.is_sorted(), "{texts:?}");
        assert_eq!(texts.each_ref().map(|t| instant_ms(t)), ms.map(Some));
        let odd = [
            "2026-11-30",
            "2026-11-30T09:00:00Z",
            "2026-11-30T24:00:00.000Z",
            "2026-11-30T09:00:00.000",
            "2026-11-30T09:00:60.000Z",
            "2026-11-30T+9:00:00.000Z",
        ];
        for t in odd {
            assert_eq!(instant_ms(t), None, "{t}");
        }
    }

    #[test]
    fn a_decimal_is_its_value() {
        let d = |s: &str| s.parse::<Dec>().unwrap();
        for s in ["0", "0.00", "3.50", "-0.5", "100", "-9223372036854775808", "9.223372036854775807", "0.000000000000000001"] {
            assert_eq!(d(s).to_string(), s);
        }
        for s in ["", "-", ".5", "5.", "1.2.3", "+1", "-0", "01", "1e3", "1,5", " 1", "9223372036854775808", "0.0000000000000000001"] {
            assert!(s.parse::<Dec>().is_err(), "{s}");
        }
        assert!(d("3.50") == d("3.5") && d("0.00") == d("0") && d("3.5") != d("3.51"));
        let up = ["-9223372036854775808", "-1.5", "-1.49", "-0.000000000000000001", "0", "0.1", "0.11", "2", "10", "10.01", "9223372036854775807"];
        assert!(up.map(d).windows(2).all(|w| w[0] < w[1]));
    }
}
