//! Comparing by the Eq or the Order of a type: `==`, `<` and the other operators, `List.sort`,
//! `List.contains`, `List.dedup`, `List.max` and `List.min`, which do it many times, and the
//! search of std's Map and Set.
//!
//! Where the values' Order or Eq is derived, they are compared right here, by their structure,
//! instead of by a call of the dictionary's method for each pair; the answer is the same. Each
//! value looked at is paid for as it goes (`Visits`). A hand-written `compare` or `eq` is called,
//! for a step beside the ones it takes.

use crate::cost::{STEP, halved};
use crate::eval::{R, Runtime, fail};
use crate::items::Items;
use crate::structural::{Compare, Visits, order_of};
use crate::value::*;
use std::collections::HashMap;

/// How two values are compared: by structure, or by the program's own function.
enum By<'a> {
    Derived(Compare<'a>),
    Written(&'a Runtime, &'a Value),
}

impl<'a> By<'a> {
    fn method(rt: &'a Runtime, seen: &'a Visits<'a>, dicts: &'a [Value], m: &str) -> R<By<'a>> {
        let Some(f) = dicts.first().and_then(|d| d.field(m)) else { return fail("runtime", format!("dictionary has no method {m}")) };
        Ok(match Compare::by(seen, f) {
            Some(c) => By::Derived(c),
            None => By::Written(rt, f),
        })
    }

    fn ask(rt: &Runtime, f: &Value, a: &Value, b: &Value) -> R<Value> {
        rt.work(STEP)?;
        rt.apply2(f, a.clone(), b.clone())
    }

    /// Less than 0, 0 or more, as `a` comes before, with or after `b`.
    fn order(&self, a: &Value, b: &Value) -> R<i32> {
        match self {
            By::Derived(c) => c.order(a, b),
            By::Written(rt, f) => Ok(order_of(&By::ask(rt, f, a, b)?)),
        }
    }

    fn same(&self, a: &Value, b: &Value) -> R<bool> {
        match self {
            By::Derived(c) => c.same(a, b),
            By::Written(rt, f) => Ok(By::ask(rt, f, a, b)?.truthy()),
        }
    }
}

/// `==`, `<` and the like, by the dictionary of what they compare.
pub(crate) fn compare(rt: &Runtime, name: &str, a: &Value, b: &Value, dicts: &[Value]) -> R<Value> {
    let seen = Visits::new(rt);
    if matches!(name, "==" | "!=") {
        let same = By::method(rt, &seen, dicts, "eq")?.same(a, b)?;
        return Ok(Value::Bool(same == (name == "==")));
    }
    let c = By::method(rt, &seen, dicts, "compare")?.order(a, b)?;
    Ok(Value::Bool(match name {
        "<" => c < 0,
        "<=" => c <= 0,
        ">" => c > 0,
        ">=" => c >= 0,
        _ => return fail("runtime", format!("{name} does not compare")),
    }))
}

pub(crate) fn call(rt: &Runtime, name: &str, a: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    if !matches!(name, "List.sort" | "List.contains" | "List.dedup" | "List.max" | "List.min") {
        return None;
    }
    let xs = a.first().and_then(|l| l.as_list()).unwrap_or_default();
    let seen = Visits::new(rt);
    Some((|| match name {
        "List.sort" => sort(rt, xs, &By::method(rt, &seen, dicts, "compare")?),
        "List.contains" => {
            let by = By::method(rt, &seen, dicts, "eq")?;
            let y = a.get(1).unwrap_or(&Value::Unit);
            for x in xs {
                if by.same(x, y)? {
                    return Ok(Value::Bool(true));
                }
            }
            Ok(Value::Bool(false))
        }
        "List.dedup" => dedup(rt, xs, &By::method(rt, &seen, dicts, "eq")?),
        _ => {
            let by = By::method(rt, &seen, dicts, "compare")?;
            let mut xs = xs.iter();
            let Some(mut best) = xs.next() else { return Ok(Value::none()) };
            for x in xs {
                let c = by.order(x, best)?;
                if (name == "List.max" && c > 0) || (name == "List.min" && c < 0) {
                    best = x;
                }
            }
            Ok(Value::some(best.clone()))
        }
    })())
}

/// Where `x` is in a list sorted by its keys (`key` of each value), or where it would go: the
/// first place whose key is not before it. As std's Map and Set look, halving what is left.
pub(crate) fn place(rt: &Runtime, xs: &Items, key: fn(&Value) -> &Value, x: &Value, dicts: &[Value]) -> R<Result<usize, usize>> {
    let seen = Visits::new(rt);
    let by = By::method(rt, &seen, dicts, "compare")?;
    rt.work(halved(xs.len()))?;
    let (mut lo, mut hi) = (0, xs.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if by.order(key(&xs[mid]), x)? < 0 { lo = mid + 1 } else { hi = mid }
    }
    Ok(match xs.get(lo) {
        Some(y) if by.order(key(y), x)? == 0 => Ok(lo),
        _ => Err(lo),
    })
}

/// Merge sort: stable, and the same comparisons in the same order on every machine and with
/// every compiler, since each may call the program's own function and all of them take steps.
fn sort(rt: &Runtime, xs: &Items, by: &By) -> R<Value> {
    rt.work(xs.len().saturating_mul(8))?;
    let xs: Vec<&Value> = xs.iter().collect();
    // Positions are sorted, not values, so nothing is copied until the end.
    let mut at: Vec<u32> = (0..xs.len() as u32).collect();
    let mut spare = at.clone();
    fn part(xs: &[&Value], at: &mut [u32], spare: &mut [u32], by: &By) -> R<()> {
        if at.len() <= 1 {
            return Ok(());
        }
        let mid = at.len() / 2;
        part(xs, &mut at[..mid], &mut spare[..mid], by)?;
        part(xs, &mut at[mid..], &mut spare[mid..], by)?;
        spare.copy_from_slice(at);
        let (l, r) = spare.split_at(mid);
        let (mut i, mut j) = (0, 0);
        for slot in at.iter_mut() {
            let right = match (l.get(i), r.get(j)) {
                (Some(&p), Some(&q)) => by.order(xs[q as usize], xs[p as usize])? < 0,
                (None, _) => true,
                (_, None) => false,
            };
            if right {
                *slot = r[j];
                j += 1;
            } else {
                *slot = l[i];
                i += 1;
            }
        }
        Ok(())
    }
    part(&xs, &mut at, &mut spare, by)?;
    Ok(Value::list(at.into_iter().map(|i| xs[i as usize].clone()).collect()))
}

/// The first of each run of equal values, in the order they came.
fn dedup(rt: &Runtime, xs: &Items, by: &By) -> R<Value> {
    rt.work(xs.len().saturating_mul(8))?;
    let mut out: Vec<Value> = Vec::new();
    match by {
        // Only values with the same key can be equal. Where the next key is taken by a value that
        // is not equal, the one after it is tried, there and when looking.
        By::Derived(c) => {
            let mut first: HashMap<u64, usize> = HashMap::new();
            'values: for x in xs {
                let mut key = c.key(x)?;
                while let Some(&i) = first.get(&key) {
                    if c.same(&out[i], x)? {
                        continue 'values;
                    }
                    key = key.wrapping_add(1);
                }
                first.insert(key, out.len());
                out.push(x.clone());
            }
        }
        By::Written(..) => {
            'values: for x in xs {
                for y in &out {
                    if by.same(y, x)? {
                        continue 'values;
                    }
                }
                out.push(x.clone());
            }
        }
    }
    Ok(Value::list(out))
}
