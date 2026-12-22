//! Dates, times and prices in JSON: each is read the way its library says, also inside a record.

use crate::common::load;
use shadow_runtime::value::Value;

const SRC: &str = r#"
type Line = { price: std.Dec, note: Option<Text> }
type Booking = { day: std.Date, starts: std.Instant, lasts: Option<std.Duration>, lines: List<Line> }

fn bk.shown(b: Booking): Text {
  let lasts = match b.lasts { Some(d) => "${d}", None => "-" };
  "${b.day} ${b.starts} ${lasts} " ++ Text.join(List.map(b.lines, fn(l: Line) => "${l.price}"), ",")
}
fn bk.read(t: Text): Text {
  match Json.parse(t) {
    Some(j) => match Json.decode(j) { Ok(b) => bk.shown(b), Err(e) => e.message },
    None => "not JSON",
  }
}
"#;

#[tokio::test]
async fn a_record_reads_dates_and_prices_as_they_are_written() {
    let l = load(&[SRC]).await;
    let read = |t: &str| l.call("bk.read", vec![Value::text(t)]).unwrap().as_str().unwrap().to_string();
    let booking = |day: &str, price: &str| format!(r#"{{"day": {day}, "starts": "2026-11-30T09:30:00Z", "lines": [{{"price": 1}}, {{"price": {price}}}]}}"#);
    assert_eq!(read(&booking("\"2026-11-30\"", "\"3.25\"")), "2026-11-30 2026-11-30T09:30:00.000Z - 1,3.25");
    assert_eq!(read(&booking("\"2026-11-31\"", "\"3.25\"")), "day: expected a date such as 2026-12-20");
    assert_eq!(read(&booking("\"2026-11-30\"", "\"a lot\"")), "lines[1].price: expected a decimal number such as 9.99");
}
