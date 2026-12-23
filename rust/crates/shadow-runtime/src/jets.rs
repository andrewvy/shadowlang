//! Jets: native implementations of standard library definitions, found by hash.
//!
//! A definition is its hash, so a runtime that knows a hash's meaning may run it natively. A
//! jet answers exactly what the definition answers (the same value, the same error, the same
//! callback calls in the same order, so the same effects); only the time it takes and the fuel it
//! charges differ. Fuel stays deterministic: a jet pays for the data it goes through as a builtin
//! does (cost.rs), and a step for each callback call. A definition whose hash is not listed here
//! runs as written, and a new std release (new hashes) runs as written until its jets are listed.
//!
//! `shadow-libs/tests/it/jets.rs` checks that every hash below is the std definition it names, and
//! that each jet answers as its definition does over a corpus of inputs.

use crate::builtins::overflow;
use crate::cost::{chars, copied, cut, items, pairs, pieces, repeated, sought};
use crate::eval::{MAX_LIST, R, Runtime, fail, joined_size, repeated_size, sized};
use crate::items::Items;
use crate::ordered::place;
use crate::value::{RecVals, Record, Value};
use shadow_core::text;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Takes the arguments and a dictionary for each trait bound.
pub(crate) type Jet = fn(&Runtime, &[Value], &[Value]) -> R<Value>;

/// (hash, the std name it is pinned as), once per hash version std is built in.
pub const JETS: &[(&str, &str)] = &[
    ("sh1_e2c3500246f749409595443fc08a5d62", "std.Int.abs"),
    ("sh1_6600e45ae6dca28d301341f2d6ba2f3a", "std.Int.clamp"),
    ("sh1_6e6d9cb01e192ab23060a1c948c7df33", "std.Int.max"),
    ("sh1_e8ad6de6f454009dac0f107d19237153", "std.Int.min"),
    ("sh1_ae2ec140d5ea65bbaced246d51f56f64", "std.Int.sign"),
    ("sh1_79a20cbcaa6e77a65ec39031d590c272", "std.List.all"),
    ("sh1_70e50390f0bf57db52ef87566c552748", "std.List.any"),
    ("sh1_836871426b6b7543769d1371b3a4a9ac", "std.List.count"),
    ("sh1_fd3aff50c916ede5a3aa2eda8134c968", "std.List.drop"),
    ("sh1_ed48a2f27e50680120d7aaa689a8042b", "std.List.filterMap"),
    ("sh1_c87e9331e13c4011ffcd4895f5d67c23", "std.List.find"),
    ("sh1_c85144e5112b3945da5792fbc74ea82a", "std.List.findIndex"),
    ("sh1_fdf7b06e1c96c6036e01af2db41d0c91", "std.List.first"),
    ("sh1_14e3b5c6f0e88b3c3da2a71248074c87", "std.List.flatMap"),
    ("sh1_2083f04ecdde7d14c4dc030016882290", "std.List.flatten"),
    ("sh1_4b5839522c1e64a3496ae97d2d178cf7", "std.List.indexed"),
    ("sh1_69b7e00e57f28edcad8d13685d51c047", "std.List.last"),
    ("sh1_5eb661ab82486f4c9e7826966d6af663", "std.List.repeat"),
    ("sh1_6dba0ed03d8fef1408f075bd1084bb7e", "std.List.take"),
    ("sh1_4ea693957b33bd4d5016c20c8e364d11", "std.List.zip"),
    ("sh1_519738cb6b7f7669ae878669144f580f", "std.Map.get"),
    ("sh1_f14f04e9eeb4384e90bd6e875e6fa8bb", "std.Map.insert"),
    ("sh1_34ee6cca35768dd092b203670136dd09", "std.Map.remove"),
    ("sh1_d0d72d83f5cdee5fb3f3908fd28f68c5", "std.Set.has"),
    ("sh1_3d33365ab7f94577f69eae4dd9204007", "std.Set.insert"),
    ("sh1_3a430ed59f47fdc6a6313355ab84f7b5", "std.Set.remove"),
    ("sh1_c4bf150d8a94d13d5464c3c82c4262cd", "std.Text.endsWith"),
    ("sh1_f08b093e8db8ee3ed2b39b820d25430b", "std.Text.lines"),
    ("sh1_a818252aab775989b13703e60c03a460", "std.Text.padEnd"),
    ("sh1_35aa5ae797ca9f74e21da96971e59752", "std.Text.padStart"),
    ("sh1_7530657147fb9197ed7abf875ba85cf3", "std.Text.repeat"),
    ("sh1_e572e470912da48dd8d97d475cc8a018", "std.Text.replace"),
    ("sh1_ca877cee5fe65744f42b00de0b15e4e3", "std.Text.truncate"),
    ("sh1_781e2ff0a4f36303457a7f82c95fa8c0", "std.Text.words"),
    // The same definitions under sh2 (std is built in the hash version a process writes).
    ("sh2_e2c3500246f749409595443fc08a5d6273d5186fda8e6f34d08b59eba9200eeb", "std.Int.abs"),
    ("sh2_9f21bc9f3e0c005cc2c36a3f115fd9a28068a1c6ceeed6179e88d21b042dc333", "std.Int.clamp"),
    ("sh2_6e6d9cb01e192ab23060a1c948c7df33584d440799e90eca972ccd79abebd9a1", "std.Int.max"),
    ("sh2_e8ad6de6f454009dac0f107d19237153592ddd8986c15bf9ebc76912ede18ef0", "std.Int.min"),
    ("sh2_ae2ec140d5ea65bbaced246d51f56f64d80b5d9298fae0cf3b5a39e668aec65e", "std.Int.sign"),
    ("sh2_79a20cbcaa6e77a65ec39031d590c272e203d33b0e4bb37d5fcd9f2d86474d4b", "std.List.all"),
    ("sh2_70e50390f0bf57db52ef87566c5527480ba11a7c1c60686c2d17274564fd50fa", "std.List.any"),
    ("sh2_836871426b6b7543769d1371b3a4a9acdded1b0442cfd71c38703293c1713904", "std.List.count"),
    ("sh2_8aa89e2657d0a9a1bb658f6faf070dcc02f34c2dce89955454b7e46e9ba2f1c0", "std.List.drop"),
    ("sh2_ed48a2f27e50680120d7aaa689a8042bc160ad9de8bf3119fceea21ee7b18cd4", "std.List.filterMap"),
    ("sh2_c87e9331e13c4011ffcd4895f5d67c23c7ed5f233e4e4dc4de640572e87fdc83", "std.List.find"),
    ("sh2_c85144e5112b3945da5792fbc74ea82a5f4a29c515bc58e15e4aae55567443c8", "std.List.findIndex"),
    ("sh2_fdf7b06e1c96c6036e01af2db41d0c9167c0b9fdaf64616a4f61474d03604060", "std.List.first"),
    ("sh2_14e3b5c6f0e88b3c3da2a71248074c87ffa5d3a9567cf92ffaf13dd8495b6cdf", "std.List.flatMap"),
    ("sh2_2083f04ecdde7d14c4dc030016882290bd6baebb08de89c61667d7088197a93b", "std.List.flatten"),
    ("sh2_b30f64d69dbc7add6c0196009fe363ddb7325b6532e3489819faa691f1eb99dc", "std.List.indexed"),
    ("sh2_69b7e00e57f28edcad8d13685d51c047ee384c488c374ce1bf282f6f7fe76da6", "std.List.last"),
    ("sh2_5eb661ab82486f4c9e7826966d6af663e87b001f7ebfd6447048b65d34778024", "std.List.repeat"),
    ("sh2_48dca98580be7663e5ab5a0ce183f8e86acd03a790960d425e0b04cf7ee87908", "std.List.take"),
    ("sh2_305a3a295828456c06cd30a38cad72f624f2da532f2542ecb3a46603af5247ca", "std.List.zip"),
    ("sh2_7974bfbd5d43c3857dc5262d8d1ee61baaa82b74370924f1aaa19eefa193bdb4", "std.Map.get"),
    ("sh2_f32bc4bc3e7b086d84da32e011e8c74b7b01a465622f3ea2ee8a32317ba20e0c", "std.Map.insert"),
    ("sh2_76fd8a1251f1b26d4eeefadaaa51e80b59b844e7b1a67203fef6babcf41e7096", "std.Map.remove"),
    ("sh2_f171e58a08ea7584e642e0db1a8b9b624d87343de095610bbbbca3d53b5bcb7c", "std.Set.has"),
    ("sh2_4b95050d1205119109e44b763f22bdd4eca6262a2572846153a66dae71f072a3", "std.Set.insert"),
    ("sh2_1d2e802da544a7ede532660257f1b6bf4c2a649418380fd21da9e8a31d71db68", "std.Set.remove"),
    ("sh2_ff07075a5e7091b7635574228acb6552a2a829c7ea12227215bd2ab1689708f3", "std.Text.endsWith"),
    ("sh2_93e4cc7a8f2140a91500c9f704a48f6de8cfdc9d9e54e80e14fedf2c98a1fdac", "std.Text.lines"),
    ("sh2_bf87ef26f9fa96f7391980f021d924c2f9c3c8556b76f1d77015c1a90f6a3a44", "std.Text.padEnd"),
    ("sh2_dcc0464e68c6eb85e1d503c627ea846752648adc3c96fe5a9b3a67216c17249a", "std.Text.padStart"),
    ("sh2_28b66894fed52454c0fbfd15cabc9fe35dcc8a5570e1109583cdd72015e2bb8b", "std.Text.repeat"),
    ("sh2_e572e470912da48dd8d97d475cc8a018b0836f32a7507c505411876539addf90", "std.Text.replace"),
    ("sh2_f6cb6d38718d33a00fc2a8e8b5899a27d9907b2e152f40ff9a341a5cd4aec285", "std.Text.truncate"),
    ("sh2_65a0c982fc32e9173faab285310a6f3864b89bf09bb807eddd38c3e0f63e6e98", "std.Text.words"),
];

fn native(name: &str) -> Jet {
    match name {
        "std.Int.abs" => |_, a, _| if int(a, 0) < 0 { crate::builtins::arith("-", 0, int(a, 0)) } else { Ok(Value::Int(int(a, 0))) },
        "std.Int.clamp" => |_, a, _| Ok(Value::Int(int(a, 1).max(int(a, 0).min(int(a, 2))))),
        "std.Int.max" => |_, a, _| Ok(Value::Int(int(a, 0).max(int(a, 1)))),
        "std.Int.min" => |_, a, _| Ok(Value::Int(int(a, 0).min(int(a, 1)))),
        "std.Int.sign" => |_, a, _| Ok(Value::Int(int(a, 0).signum())),
        "std.List.all" => |rt, a, _| {
            let (xs, f) = (list(a, 0), arg(a, 1));
            rt.charge(xs.len())?;
            let mut acc = Value::Bool(true);
            for x in xs {
                // `acc && check(x)`: once false, check is not called again.
                if acc.truthy() {
                    acc = rt.apply(f, vec![x.clone()])?;
                }
            }
            Ok(acc)
        },
        "std.List.any" => |rt, a, _| {
            let (xs, f) = (list(a, 0), arg(a, 1));
            rt.charge(xs.len())?;
            let mut acc = Value::Bool(false);
            for x in xs {
                if !acc.truthy() {
                    acc = rt.apply(f, vec![x.clone()])?;
                }
            }
            Ok(acc)
        },
        "std.List.count" => |rt, a, _| {
            let (xs, f) = (list(a, 0), arg(a, 1));
            rt.charge(xs.len())?;
            let mut n: i64 = 0;
            for x in xs {
                if rt.apply(f, vec![x.clone()])?.truthy() {
                    n += 1;
                }
            }
            Ok(Value::Int(n))
        },
        "std.List.drop" => |rt, a, _| {
            let xs = list(a, 0);
            let from = int(a, 1).max(0);
            let from = if from as u64 >= xs.len() as u64 { xs.len() } else { from as usize };
            rt.work(cut(xs.len() - from))?;
            Ok(Value::items(xs.skip(from)))
        },
        "std.List.filterMap" => |rt, a, _| {
            let (xs, f) = (list(a, 0), arg(a, 1));
            rt.charge(xs.len())?;
            let mut out = Vec::new();
            for x in xs {
                let y = rt.apply(f, vec![x.clone()])?;
                match &y {
                    Value::Ctor(c) if &*c.c == "Some" => out.push(c.a.first().cloned().unwrap_or_default()),
                    Value::Ctor(c) if &*c.c == "None" => {}
                    _ => return fail("runtime", "no match arm matched"),
                }
            }
            Ok(Value::list(out))
        },
        "std.List.find" => |rt, a, _| {
            let (xs, f) = (list(a, 0), arg(a, 1));
            rt.charge(xs.len())?;
            for x in xs {
                if rt.apply(f, vec![x.clone()])?.truthy() {
                    return Ok(Value::some(x.clone()));
                }
            }
            Ok(Value::none())
        },
        "std.List.findIndex" => |rt, a, _| {
            let (xs, f) = (list(a, 0), arg(a, 1));
            rt.charge(xs.len())?;
            for (i, x) in xs.iter().enumerate() {
                if rt.apply(f, vec![x.clone()])?.truthy() {
                    return Ok(Value::some(Value::Int(i as i64)));
                }
            }
            Ok(Value::none())
        },
        "std.List.first" => |_, a, _| Ok(Value::opt(list(a, 0).first().cloned())),
        "std.List.flatMap" => |rt, a, _| {
            let (xs, f) = (list(a, 0), arg(a, 1));
            rt.charge(xs.len())?;
            let mut out: Vec<Value> = Vec::new();
            for x in xs {
                let ys = rt.apply(f, vec![x.clone()])?;
                ys.as_list().unwrap_or_default().copy_into(&mut out);
                if out.len() > MAX_LIST {
                    return fail("limit", format!("a List grew past {MAX_LIST} items"));
                }
            }
            rt.work(items(out.len()))?;
            Ok(Value::list(out))
        },
        "std.List.flatten" => |rt, a, _| {
            let xss: Vec<&Items> = list(a, 0).iter().map(|xs| xs.as_list().unwrap_or_default()).collect();
            let n = xss.iter().fold(0usize, |n, xs| n.saturating_add(xs.len()));
            rt.work(items(xss.len().saturating_add(n)))?;
            fits(n)?;
            let mut out = Vec::with_capacity(n);
            for xs in xss {
                xs.copy_into(&mut out);
            }
            Ok(Value::list(out))
        },
        "std.List.indexed" => |rt, a, _| {
            let xs = list(a, 0);
            rt.work(pairs(xs.len()))?;
            Ok(Value::list(xs.iter().enumerate().map(|(i, x)| pair(Value::Int(i as i64), x.clone())).collect()))
        },
        "std.List.last" => |_, a, _| Ok(Value::opt(list(a, 0).last().cloned())),
        "std.List.repeat" => |rt, a, _| {
            let n = repeat_count(int(a, 1))?;
            rt.work(items(n))?;
            Ok(Value::list(vec![arg(a, 0).clone(); n]))
        },
        "std.List.take" => |rt, a, _| {
            let xs = list(a, 0);
            let n = int(a, 1).clamp(0, xs.len() as i64) as usize;
            rt.work(cut(n))?;
            Ok(Value::items(xs.take(n)))
        },
        "std.List.zip" => |rt, a, _| {
            let (xs, ys) = (list(a, 0), list(a, 1));
            rt.work(pairs(xs.len().min(ys.len())))?;
            Ok(Value::list(xs.iter().zip(ys.iter()).map(|(x, y)| pair(x.clone(), y.clone())).collect()))
        },
        // A Map's entries and a Set's items are a sorted list in the one field of a record. The
        // definitions search it again where they need the place twice; the answer is the same,
        // since comparing has no effects.
        "std.Map.get" => |rt, a, dicts| {
            let xs = kept(a);
            let i = place(rt, xs, key, arg(a, 1), dicts)?.ok();
            Ok(Value::opt(i.and_then(|i| xs[i].field("second")).cloned()))
        },
        "std.Map.insert" => |rt, a, dicts| {
            let at = place(rt, kept(a), key, arg(a, 1), dicts)?;
            put(rt, a, at, pair(arg(a, 1).clone(), arg(a, 2).clone()))
        },
        "std.Map.remove" => |rt, a, dicts| {
            let at = place(rt, kept(a), key, arg(a, 1), dicts)?;
            without(rt, a, at)
        },
        "std.Set.has" => |rt, a, dicts| Ok(Value::Bool(place(rt, kept(a), |x| x, arg(a, 1), dicts)?.is_ok())),
        "std.Set.insert" => |rt, a, dicts| match place(rt, kept(a), |x| x, arg(a, 1), dicts)? {
            Ok(_) => Ok(arg(a, 0).clone()),
            at => put(rt, a, at, arg(a, 1).clone()),
        },
        "std.Set.remove" => |rt, a, dicts| {
            let at = place(rt, kept(a), |x| x, arg(a, 1), dicts)?;
            without(rt, a, at)
        },
        // The Text jets cut and count characters (grapheme clusters) with `shadow_core::text`,
        // as the builtins their definitions call do.
        "std.Text.endsWith" => |rt, a, _| {
            let (t, s) = (text(a, 0), text(a, 1));
            rt.work(chars(t).saturating_add(chars(s)))?;
            let (n, m) = (text::count(t), text::count(s));
            if m > n {
                return Ok(Value::Bool(false));
            }
            fits(n)?;
            if t.is_ascii() {
                return Ok(Value::Bool(t.ends_with(s)));
            }
            let cs = text::chars(t);
            Ok(Value::Bool(Value::text(cs[n - m..].concat()).as_str() == Some(s)))
        },
        "std.Text.lines" => |rt, a, _| {
            let t = text(a, 0);
            rt.work(chars(t))?;
            let t = replace(rt, t, "\r\n", "\n")?;
            let ls = text::split(t.as_str().unwrap_or_default(), "\n");
            fits(ls.len())?;
            rt.work(pieces(ls.len()))?;
            Ok(Value::list(ls.into_iter().map(Value::text).collect()))
        },
        "std.Text.padEnd" => |rt, a, _| {
            let (t, fill) = (text(a, 0), text(a, 2));
            if fill.is_empty() {
                return Ok(arg(a, 0).clone());
            }
            let pad = padding(rt, t, int(a, 1), fill)?;
            sized(Value::text(format!("{t}{pad}")))
        },
        "std.Text.padStart" => |rt, a, _| {
            let (t, fill) = (text(a, 0), text(a, 2));
            if fill.is_empty() {
                return Ok(arg(a, 0).clone());
            }
            let pad = padding(rt, t, int(a, 1), fill)?;
            sized(Value::text(format!("{pad}{t}")))
        },
        "std.Text.repeat" => |rt, a, _| {
            let (t, n) = (text(a, 0), repeat_count(int(a, 1))?);
            repeated_size(t, n)?;
            rt.work(repeated(t, n))?;
            sized(Value::text(t.repeat(n)))
        },
        "std.Text.replace" => |rt, a, _| {
            let (t, target, with) = (text(a, 0), text(a, 1), text(a, 2));
            if target.is_empty() {
                return Ok(arg(a, 0).clone());
            }
            sized(replace(rt, t, target, with)?)
        },
        "std.Text.truncate" => |rt, a, _| {
            let (t, n) = (text(a, 0), int(a, 1));
            rt.work(chars(t).saturating_mul(2))?;
            let len = text::count(t);
            if (len as i64) <= n {
                return Ok(arg(a, 0).clone());
            }
            fits(len)?;
            let keep = less(n, 3)?.max(0) as usize;
            sized(Value::text(format!("{}...", text::chars(t)[..keep.min(len)].concat())))
        },
        "std.Text.words" => |rt, a, _| {
            let t = text(a, 0);
            rt.work(chars(t))?;
            let t = replace(rt, t, "\n", " ")?;
            let t = replace(rt, t.as_str().unwrap_or_default(), "\t", " ")?;
            let ws = text::split(t.as_str().unwrap_or_default(), " ");
            fits(ws.len())?;
            rt.work(pieces(ws.len()))?;
            Ok(Value::list(ws.into_iter().filter(|w| !w.is_empty()).map(Value::text).collect()))
        },
        other => unreachable!("no jet for {other}"),
    }
}

/// The jet for a definition's hash, if it has one.
pub(crate) fn jet(h: &str) -> Option<Jet> {
    static MAP: OnceLock<HashMap<&'static str, Jet>> = OnceLock::new();
    MAP.get_or_init(|| JETS.iter().map(|(h, name)| (*h, native(name))).collect()).get(h).copied()
}

fn arg(a: &[Value], i: usize) -> &Value {
    a.get(i).unwrap_or(&Value::Unit)
}

fn int(a: &[Value], i: usize) -> i64 {
    arg(a, i).as_int().unwrap_or(0)
}

fn text(a: &[Value], i: usize) -> &str {
    arg(a, i).as_str().unwrap_or_default()
}

fn list(a: &[Value], i: usize) -> &Items {
    arg(a, i).as_list().unwrap_or_default()
}

fn pair(x: Value, y: Value) -> Value {
    thread_local! {
        static NAMES: Arc<[String]> = Arc::from(["first".into(), "second".into()]);
    }
    Value::Rec(Arc::new(Record::with(NAMES.with(Arc::clone), RecVals::from_iter([x, y]))))
}

/// The sorted list that the Map or Set `a[0]` keeps.
fn kept(a: &[Value]) -> &Items {
    match arg(a, 0) {
        Value::Rec(r) => r.values().next().and_then(|xs| xs.as_list()).unwrap_or_default(),
        _ => Default::default(),
    }
}

/// The key of one of a Map's entries.
fn key(entry: &Value) -> &Value {
    entry.field("first").unwrap_or(&Value::Unit)
}

/// The Map or Set `a[0]` with `xs` for its list.
fn keeping(a: &[Value], xs: Items) -> Value {
    match arg(a, 0) {
        Value::Rec(r) => Value::Rec(Arc::new(Record::with(r.shape().clone(), RecVals::from_iter([Value::items(xs)])))),
        other => other.clone(),
    }
}

/// The Map or Set `a[0]` with `x` at the place found for it, instead of an equal one there.
fn put(rt: &Runtime, a: &[Value], at: Result<usize, usize>, x: Value) -> R<Value> {
    let xs = kept(a);
    rt.work(cut(xs.len()))?;
    Ok(keeping(
        a,
        match at {
            Ok(i) => xs.replace(i, x),
            Err(i) => {
                fits(xs.len() + 1)?;
                xs.insert(i, x)
            }
        },
    ))
}

/// The Map or Set `a[0]` without what was found, if anything was.
fn without(rt: &Runtime, a: &[Value], at: Result<usize, usize>) -> R<Value> {
    let Ok(i) = at else { return Ok(arg(a, 0).clone()) };
    let xs = kept(a);
    rt.work(cut(xs.len()))?;
    Ok(keeping(a, xs.remove(i)))
}

/// A List of `n` items made on the way (by Text.split or Text.chars) must fit, as it must there.
fn fits(n: usize) -> R<()> {
    if n > MAX_LIST {
        return fail("limit", format!("a List grew past {MAX_LIST} items"));
    }
    Ok(())
}

/// How many copies `List.range(0, n)` makes, with its limit.
fn repeat_count(n: i64) -> R<usize> {
    if n > MAX_LIST as i64 {
        return fail("limit", format!("a List grew past {MAX_LIST} items"));
    }
    Ok(n.max(0) as usize)
}

/// `a - b`, which must fit in an Int.
fn less(a: i64, b: i64) -> R<i64> {
    a.checked_sub(b).map_or_else(|| overflow(&format!("{a} - {b}")), Ok)
}

/// `Text.join(List.take(Text.chars(Text.repeat(fill, width)), width - Text.length(t)), "")`.
fn padding(rt: &Runtime, t: &str, width: i64, fill: &str) -> R<String> {
    let n = repeat_count(width)?;
    repeated_size(fill, n)?;
    rt.work(repeated(fill, n).saturating_mul(8).saturating_add(chars(t)))?;
    let all = sized(Value::text(fill.repeat(n)))?;
    let cs = text::chars(all.as_str().unwrap_or_default());
    if !cs.is_empty() {
        fits(cs.len())?;
    }
    let need = less(width, text::count(t) as i64)?.max(0) as usize;
    Ok(cs[..need.min(cs.len())].concat())
}

/// std.Text.replace as written: `Text.join(Text.split(t, target), with)`, with `target` not
/// empty. The split's List must fit.
fn replace(rt: &Runtime, t: &str, target: &str, with: &str) -> R<Value> {
    rt.work(chars(t).saturating_add(sought(target.len())))?;
    let parts = text::split(t, target);
    fits(parts.len())?;
    joined_size(parts.iter().copied(), with)?;
    rt.work(pieces(parts.len()))?;
    let out = Value::text(parts.join(with));
    rt.work(copied(out.as_str().unwrap_or_default()))?;
    Ok(out)
}
