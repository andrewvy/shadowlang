//! Dates, times, prices, maps and sets in JSON: each is written and read the way its library says,
//! also inside a record.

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

const FORMS: &str = r#"
type Report = { from: std.Date, until: Option<std.Date>, least: std.Dec, seen: Option<std.Instant>, lasts: std.Duration, on: std.Weekday, #[default(std.Monday)] or: std.Weekday }

fn rp.read(sent: List<std.Pair<Text, Text>>): Text {
  let r: Result<Report, Text> = Form.fromForm(Json.object(List.map(sent, fn(p) => p.first), List.map(sent, fn(p) => Json.from(p.second))));
  match r {
    Ok(r) => {
      let until = match r.until { Some(d) => "${d}", None => "-" };
      let seen = match r.seen { Some(t) => "${t}", None => "-" };
      "${r.from} ${until} ${r.least} ${seen} ${r.lasts} " ++ Show.show(r.on) ++ " " ++ Show.show(r.or)
    },
    Err(why) => why,
  }
}
fn rp.sent(from: Text, until: Text, least: Text, seen: Text, lasts: Text, on: Text): Text {
  rp.read([std.Pair.of("from", from), std.Pair.of("until", until), std.Pair.of("least", least), std.Pair.of("seen", seen), std.Pair.of("lasts", lasts), std.Pair.of("on", on)])
}
fn rp.none(): Text { rp.read([]) }
"#;

/// A form and a query send texts, and each type reads those that it would read in JSON.
#[tokio::test]
async fn a_form_reads_dates_and_prices_as_they_are_written() {
    let l = load(&[FORMS]).await;
    let sent = |of: [&str; 6]| l.call("rp.sent", of.map(Value::text).to_vec()).unwrap().as_str().unwrap().to_string();
    assert_eq!(
        sent(["2026-11-30", "2026-12-24", "9.90", "2026-12-19T14:19:49.007Z", "300000", "Monday"]),
        "2026-11-30 2026-12-24 9.90 2026-12-19T14:19:49.007Z 5m Monday Monday"
    );
    assert_eq!(sent([" 2026-11-30 ", "", "3", "1797689989007", " 60000", "Friday "]), "2026-11-30 - 3 2026-12-19T14:19:49.007Z 1m Friday Monday");
    let wrong = "from: expected a date such as 2026-12-20; lasts: expected a duration in milliseconds; least: expected a decimal number such as 9.99";
    assert_eq!(sent(["30.11.2026", "", "a lot", "", "5m", "Monday"]), wrong);
    assert_eq!(l.call("rp.none", vec![]).unwrap().as_str(), Some("from is required; lasts is required; least is required; on is required"));
}

const SHOP: &str = r#"
type Rates = { byCity: std.Map<Text, std.Dec>, byYear: std.Map<Int, Int>, byPair: std.Map<std.Pair<Int, Text>, Bool> }
type Shop = {
  opened: std.Date, seen: std.Instant, lasts: std.Duration, price: std.Dec, tags: std.Set<Text>,
  rates: Rates, sum: std.Crypto.Digest, weekday: std.Weekday, closed: Option<std.Date>
}
fn day(t: Text): std.Date { Option.withDefault(std.Date.parse(t), std.Date.fromDays(0)) }
fn dec(t: Text): std.Dec { Option.withDefault(std.Dec.parse(t), std.Dec.zero()) }
fn shop(): Shop {
  Shop {
    opened: day("2026-11-30"), seen: std.Time.fromMs(1797689989007), lasts: std.Duration.minutes(5), price: dec("-0.075"),
    tags: std.Set.fromList(["b", "a"]),
    rates: Rates {
      byCity: std.Map.fromList([std.Pair.of("oslo", dec("9.99")), std.Pair.of("bergen", dec("10"))]),
      byYear: std.Map.fromList([std.Pair.of(2026, 1), std.Pair.of(0 - 5, 2)]),
      byPair: std.Map.fromList([std.Pair.of(std.Pair.of(1, "x"), true)]),
    },
    sum: std.Crypto.sha256(Bytes.fromText("abc")), weekday: std.Date.weekday(day("2026-11-30")), closed: None
  }
}
fn shop.json(): Text { Json.encode(shop()) }
fn shop.again(): Bool {
  let r: Result<Shop, HttpError> = Json.decode(Json.from(shop()));
  match r { Ok(s) => Json.encode(s) == shop.json(), Err(_) => false }
}
"#;

#[tokio::test]
async fn a_record_writes_dates_prices_and_maps_as_their_library_says() {
    let l = load(&[SHOP]).await;
    let written = l.call("shop.json", vec![]).unwrap();
    let written: serde_json::Value = serde_json::from_str(written.as_str().unwrap()).unwrap();
    let want = serde_json::json!({
        "opened": "2026-11-30", "seen": "2026-12-19T14:19:49.007Z", "lasts": 300000, "price": "-0.075", "tags": ["a", "b"],
        "sum": "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "weekday": "Monday", "closed": null,
        "rates": {
            "byCity": { "bergen": "10", "oslo": "9.99" }, "byYear": { "-5": 2, "2026": 1 },
            "byPair": [{ "first": { "first": 1, "second": "x" }, "second": true }]
        }
    });
    assert_eq!(written, want);
    assert!(matches!(l.call("shop.again", vec![]).unwrap(), Value::Bool(true)));
}
