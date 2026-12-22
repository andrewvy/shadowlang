//! How a table's rows look in a SQL database: one
//! column per field of the row record, typed the same way in SQLite and Postgres.
//!
//!   Int            -> int    (INTEGER / BIGINT)
//!   Text           -> text   (TEXT)
//!   Bool           -> bool   (INTEGER 0/1 / BOOLEAN)
//!   Bytes          -> bytes  (BLOB / BYTEA)
//!   Low | High     -> name   (TEXT): a constructor's name, of a type where none takes an argument
//!   std's types    -> what stands for one: a Date is the text 2026-11-30, an Instant
//!                     2026-11-30T09:00:00.000Z, a Duration its milliseconds, a Dec the number
//!                     3.50 (TEXT / NUMERIC), and a digest or a public key its text
//!   { raw: T }     -> T's column, for an opaque type around one value
//!   Option<T>      -> T's column, nullable: None is NULL
//!   anything else  -> json   (TEXT checked by json_valid / JSONB): lists, records, other
//!                             variants and Json, written as plain JSON (below)
//!
//! A row type that is not a record (Table<Text, Text>, a variant) has one column,
//! `value`. The key column is `key` (or `key_` when the row has a field named key).
//!
//! Plain JSON, so other tools can read it: a record is an object of its fields,
//! a list an array, None null, Some(x) x (or {"Some": x} when x could itself be
//! null), a constructor with no arguments its name ("Open"), one with arguments
//! {"Name": x} or {"Name": [x, y]}, Bytes base64, Json as is, Unit null, a date or another of
//! std's types as in a column of its own (a Dec is the text "3.50"), and an opaque type around one
//! value that value: a Set is an array.
//!
//! Which columns a table has is kept beside it, so rows read back the way they were written. One
//! that an earlier build wrote with other columns (it kept names as JSON, and dates as JSON of
//! what is inside them) gets those of this build when a server prepares it.

use crate::driver::{ColumnSpec, Kind, SqlValue};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use shadow_core::ast::{Def, Type, TypeDef};
use shadow_core::nested;
use shadow_lang::column::{ColumnType, StandIn, StdType, stand_in};
use shadow_runtime::cells::{self, Cell};
use shadow_runtime::eval::{Defs, Error, check_data, rt_error};
use shadow_runtime::value::{CtorVal, Fields, Value, json_int, stringify};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, RwLock};

/// How a column keeps the values of its type. An earlier build that finds one it doesn't know
/// leaves the table alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Keeps {
    Int,
    Text,
    Bool,
    Bytes,
    Json,
    /// The name of a constructor.
    Name,
    /// What stands for the value, in such a column: the text of a date, or what an opaque type is
    /// around. In JSON, it is what stands for the values inside.
    Of(Kind),
}

impl Keeps {
    fn values_of(env: &TypeEnv, t: &Type) -> Keeps {
        match env.column_type(t) {
            Some(c) => Keeps::those(&c),
            None if env.stand_in_within(t) => Keeps::Of(Kind::Json),
            None => Keeps::Json,
        }
    }

    fn those(c: &ColumnType) -> Keeps {
        match c {
            ColumnType::Int => Keeps::Int,
            ColumnType::Text => Keeps::Text,
            ColumnType::Bool => Keeps::Bool,
            ColumnType::Bytes => Keeps::Bytes,
            ColumnType::Name(_) => Keeps::Name,
            ColumnType::Std(_) | ColumnType::Around(..) => Keeps::Of(kind_of(c)),
        }
    }

    /// The column it takes.
    pub fn kind(self) -> Kind {
        match self {
            Keeps::Int => Kind::Int,
            Keeps::Text | Keeps::Name => Kind::Text,
            Keeps::Bool => Kind::Bool,
            Keeps::Bytes => Kind::Bytes,
            Keeps::Json => Kind::Json,
            Keeps::Of(kind) => kind,
        }
    }
}

/// The kind of column that holds the values of a type.
pub fn kind_of(c: &ColumnType) -> Kind {
    match c {
        ColumnType::Int | ColumnType::Std(StdType::Duration) => Kind::Int,
        ColumnType::Text | ColumnType::Name(_) => Kind::Text,
        ColumnType::Bool => Kind::Bool,
        ColumnType::Bytes => Kind::Bytes,
        ColumnType::Std(StdType::Dec) => Kind::Dec,
        ColumnType::Std(_) => Kind::Text,
        ColumnType::Around(_, c) => kind_of(c),
    }
}

impl From<Cell> for SqlValue {
    fn from(c: Cell) -> SqlValue {
        match c {
            Cell::None => SqlValue::Null,
            Cell::Int(n) => SqlValue::Int(n),
            Cell::Bool(b) => SqlValue::Bool(b),
            Cell::Text(s) => SqlValue::Text(s),
            Cell::Bytes(b) => SqlValue::Bytes(b),
            Cell::Dec(d) => SqlValue::Text(d.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Column {
    /// SQL column name.
    pub name: String,
    /// Record field it holds, or None for the single `value` column.
    pub field: Option<String>,
    #[serde(rename = "kind")]
    pub keeps: Keeps,
    /// An Option: None is NULL. `ty` is then the type inside the Option.
    pub nullable: bool,
    #[serde(rename = "type")]
    pub ty: Type,
    /// What it holds for `ty`, unless that is JSON: seen from the type ([`Layout::known`]).
    #[serde(skip)]
    holds: Option<ColumnType>,
}

impl Column {
    /// How its JSON writes what is inside.
    fn inside(&self) -> Inside {
        if self.keeps == Keeps::Json { Inside::AsMade } else { Inside::AsHeld }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyColumn {
    pub name: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub key: KeyColumn,
    pub columns: Vec<Column>,
}

impl Layout {
    /// The single `value` column of a row that is not a record.
    fn single(&self) -> Option<&Column> {
        match self.columns.as_slice() {
            [c] if c.field.is_none() => Some(c),
            _ => None,
        }
    }

    /// Whether rows of one type are written the same way in both.
    pub fn writes_as(&self, other: &Layout) -> bool {
        let of = |l: &Layout| l.columns.iter().map(|c| (c.name.clone(), c.keeps, c.nullable)).collect::<Vec<_>>();
        self.key == other.key && of(self) == of(other)
    }

    /// This layout as the database says it, whose types are loaded, if this build knows how its
    /// columns hold them.
    pub fn known(mut self, env: &TypeEnv) -> Result<Layout, Error> {
        for c in self.columns.iter_mut().filter(|c| c.keeps.kind() != Kind::Json) {
            c.holds = env.column_type(&c.ty).filter(|t| Keeps::those(t) == c.keeps);
            if c.holds.is_none() {
                return Err(err(format!("column {} holds its values as this build doesn't know", c.name)));
            }
        }
        Ok(self)
    }
}

fn err(msg: impl Into<String>) -> Error {
    rt_error("runtime", msg)
}

/// Named types a row type mentions, loaded so encoding and decoding need no I/O.
pub struct TypeEnv {
    defs: Arc<dyn Defs>,
    loaded: RwLock<HashMap<String, Arc<TypeDef>>>,
}

impl TypeEnv {
    pub fn new(defs: Arc<dyn Defs>) -> TypeEnv {
        TypeEnv { defs, loaded: RwLock::new(HashMap::new()) }
    }

    /// Load every named type reachable from `t`.
    pub fn load(&self, t: &Type) -> Result<(), Error> {
        let mut todo: Vec<Type> = vec![t.clone()];
        while let Some(x) = todo.pop() {
            match x {
                Type::List { a } | Type::Option { a } => todo.push(*a),
                Type::Named { h, args } => {
                    todo.extend(args.into_iter().flatten());
                    if self.loaded.read().unwrap().contains_key(&h) {
                        continue;
                    }
                    let d: Arc<TypeDef> = match shadow_lang::core::builtin_typedef(&h) {
                        Some(d) => Arc::new(d.clone()),
                        None => match &*self.defs.get(&h)? {
                            Def::Type(d) => Arc::new(d.clone()),
                            _ => return Err(err(format!("a table row refers to {h}, which is not a type"))),
                        },
                    };
                    for (_, ft) in d.record.iter().flatten() {
                        todo.push(ft.clone());
                    }
                    for (_, ts) in d.variants.iter().flatten() {
                        todo.extend(ts.iter().cloned());
                    }
                    self.loaded.write().unwrap().insert(h, d);
                }
                Type::SelfRef { args } => todo.extend(args.into_iter().flatten()),
                Type::Fn { .. } => return Err(err("a function cannot be stored in a table")),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn def(&self, h: &str) -> Arc<TypeDef> {
        self.loaded.read().unwrap().get(h).cloned().unwrap_or_else(|| panic!("internal: type {h} not loaded"))
    }

    fn column_type(&self, t: &Type) -> Option<ColumnType> {
        let Ok(c) = ColumnType::of(t, &mut |h| Ok::<_, Infallible>(Some(self.def(h))));
        c
    }

    /// Whether there can be a value inside one of `t` that another stands for.
    fn stand_in_within(&self, t: &Type) -> bool {
        let mut seen: HashSet<String> = HashSet::new();
        let mut todo = vec![t.clone()];
        while let Some(x) = todo.pop() {
            match x {
                Type::List { a } | Type::Option { a } => todo.push(*a),
                Type::SelfRef { args } => todo.extend(args.into_iter().flatten()),
                Type::Named { h, args } => {
                    todo.extend(args.into_iter().flatten());
                    if seen.contains(&h) {
                        continue;
                    }
                    let d = self.def(&h);
                    if stand_in(&h, &d, &[]).is_some() {
                        return true;
                    }
                    let fields = d.record.iter().flatten().map(|(_, t)| t);
                    todo.extend(fields.chain(d.variants.iter().flatten().flat_map(|(_, ts)| ts)).cloned());
                    seen.insert(h);
                }
                _ => {}
            }
        }
        false
    }
}

/// Replace type parameters with arguments, and `self` with the type being expanded, which
/// may have other arguments inside itself.
fn subst(t: &Type, args: &[Type], this: &Type) -> Type {
    match t {
        Type::Param { i } => args.get(*i as usize).cloned().unwrap_or(Type::Json),
        Type::SelfRef { args: Some(own) } if !own.is_empty() => {
            let own = own.iter().map(|a| subst(a, args, this)).collect();
            if let Type::Named { h, .. } = this { Type::Named { h: h.clone(), args: Some(own) } } else { this.clone() }
        }
        Type::SelfRef { .. } => this.clone(),
        Type::List { a } => Type::List { a: Box::new(subst(a, args, this)) },
        Type::Option { a } => Type::Option { a: Box::new(subst(a, args, this)) },
        Type::Named { h, args: Some(xs) } if !xs.is_empty() => Type::Named { h: h.clone(), args: Some(xs.iter().map(|a| subst(a, args, this)).collect()) },
        other => other.clone(),
    }
}

fn args_of(t: &Type) -> &[Type] {
    match t {
        Type::Named { args: Some(a), .. } => a,
        _ => &[],
    }
}

/// How a type reads in messages: a named type's hash, otherwise its tag.
fn type_name(t: &Type) -> String {
    match t {
        Type::Named { h, .. } => h.clone(),
        other => serde_json::to_value(other).ok().and_then(|j| j.get("t").and_then(|x| x.as_str()).map(str::to_string)).unwrap_or_default(),
    }
}

fn fields_of(env: &TypeEnv, t: &Type) -> Option<Vec<(String, Type)>> {
    let Type::Named { h, .. } = t else { return None };
    if h == "Bytes" || h == "Secret" {
        return None;
    }
    let d = env.def(h);
    let rec = d.record.as_ref()?;
    if d.variants.is_some() || d.trait_ || d.effect || d.opaque.is_some() {
        return None;
    }
    Some(rec.iter().map(|(n, ft)| (n.clone(), subst(ft, args_of(t), t))).collect())
}

fn column(env: &TypeEnv, name: &str, field: Option<&str>, t: &Type) -> Column {
    let (t, nullable) = match t {
        Type::Option { a } if !matches!(**a, Type::Option { .. }) => (&**a, true),
        _ => (t, false),
    };
    Column { name: name.into(), field: field.map(str::to_string), keeps: Keeps::values_of(env, t), nullable, ty: t.clone(), holds: env.column_type(t) }
}

/// The columns a row type gets.
pub fn layout_of(env: &TypeEnv, key: &Type, row: &Type) -> Result<Layout, Error> {
    let kind = match key {
        Type::Int => Kind::Int,
        Type::Text => Kind::Text,
        _ => return Err(err("table keys are Text or Int")),
    };
    let columns: Vec<Column> = match fields_of(env, row) {
        Some(fields) => fields.iter().map(|(n, ft)| column(env, n, Some(n), ft)).collect(),
        None => vec![column(env, "value", None, row)],
    };
    let has = |n: &str| columns.iter().any(|c| c.name == n);
    let key_name = if has("key") { "key_" } else { "key" };
    if has(key_name) {
        return Err(err("a row with fields named both key and key_ cannot be stored in SQL"));
    }
    Ok(Layout { key: KeyColumn { name: key_name.into(), kind }, columns })
}

impl Layout {
    /// The columns to create, key first.
    pub fn specs(&self) -> Vec<ColumnSpec> {
        std::iter::once(ColumnSpec { name: self.key.name.clone(), kind: self.key.kind, nullable: false })
            .chain(self.columns.iter().map(|c| ColumnSpec { name: c.name.clone(), kind: c.keeps.kind(), nullable: c.nullable }))
            .collect()
    }
    /// Every column's name, key first: a statement always names them, never `*`.
    pub fn names(&self) -> Vec<String> {
        std::iter::once(self.key.name.clone()).chain(self.columns.iter().map(|c| c.name.clone())).collect()
    }
}

// ---------- values <-> plain JSON ----------

/// Can the plain JSON of a value of this type be null? Then Some(x) needs a wrapper.
fn can_be_null(env: &TypeEnv, t: &Type, inside: Inside) -> bool {
    let mut t = Cow::Borrowed(t);
    // It has one either way, so a type that is around another of its kind without end may say yes.
    for _ in 0..32 {
        t = match &*t {
            Type::Option { .. } | Type::Unit | Type::Json => return true,
            Type::Named { h, .. } if inside == Inside::AsHeld => match stand_in(h, &env.def(h), args_of(&t)) {
                Some(StandIn::Inner(_, of)) => Cow::Owned(of),
                _ => return false,
            },
            _ => return false,
        };
    }
    true
}

fn bad(what: &str, t: &Type) -> Error {
    err(format!("cannot store {what} as {}", type_name(t)))
}

/// How JSON writes a date, or an opaque type around one value.
#[derive(Clone, Copy, PartialEq)]
enum Inside {
    /// By its structure: `{"year": 2026, "month": 11, "day": 30}`, `{"raw": "a@b.c"}`.
    AsMade,
    /// By what stands for it, as in a column of its own: `"2026-11-30"`, `"a@b.c"`.
    AsHeld,
}

/// A value as JSON of its structure, whatever is inside.
pub fn to_json(env: &TypeEnv, t: &Type, v: &Value) -> Result<Json, Error> {
    write_json(env, t, v, Inside::AsMade)
}

/// The value that [`to_json`] wrote.
pub fn from_json(env: &TypeEnv, t: &Type, j: &Json) -> Result<Value, Error> {
    read_json(env, t, j, Inside::AsMade)
}

fn write_json(env: &TypeEnv, t: &Type, v: &Value, inside: Inside) -> Result<Json, Error> {
    Ok(match t {
        Type::Int => match v {
            Value::Int(n) => Json::from(*n),
            _ => return Err(bad("a value", t)),
        },
        Type::Text => match v {
            Value::Text(s) => Json::String(s.to_string()),
            _ => return Err(bad("a value", t)),
        },
        Type::Bool => match v {
            Value::Bool(b) => Json::Bool(*b),
            _ => return Err(bad("a value", t)),
        },
        Type::Unit => Json::Null,
        Type::Json => match v {
            Value::Json(j) => (**j).clone(),
            _ => Json::Null,
        },
        Type::List { a } => match v {
            Value::List(xs) => Json::Array(xs.iter().map(|x| write_json(env, a, x, inside)).collect::<Result<_, _>>()?),
            _ => return Err(bad("a value", t)),
        },
        Type::Option { a } => match v {
            Value::Ctor(c) if &*c.c == "None" => Json::Null,
            Value::Ctor(c) if &*c.c == "Some" => {
                let inner = write_json(env, a, c.a.first().unwrap_or(&Value::Unit), inside)?;
                if can_be_null(env, a, inside) {
                    let mut m = serde_json::Map::new();
                    m.insert("Some".into(), inner);
                    Json::Object(m)
                } else {
                    inner
                }
            }
            _ => return Err(bad("a value", t)),
        },
        Type::Named { h, .. } => {
            if h == "Bytes" {
                let Value::Bytes(b) = v else { return Err(bad("a value", t)) };
                return Ok(Json::String(base64::engine::general_purpose::STANDARD.encode(&**b)));
            }
            if h == "Secret" {
                if let Some(n) = v.env_secret_name() {
                    return Err(err(format!(
                        "cannot store secret {n} in a table: it is sealed to the environment, so keep its name and call Secrets.get(\"{n}\") where it is used"
                    )));
                }
                let inner = args_of(t).first().cloned().unwrap_or(Type::Json);
                let x = match v {
                    Value::Secret(x) => (**x).clone(),
                    _ => Value::Unit,
                };
                return write_json(env, &inner, &x, inside);
            }
            let d = env.def(h);
            if inside == Inside::AsHeld
                && let Some(s) = stand_in(h, &d, args_of(t))
            {
                return match s {
                    StandIn::Std(s) => Cell::of(&ColumnType::Std(s), v).map(|c| Ok(c.json())),
                    StandIn::Inner(shell, of) => cells::inside(&shell, v).map(|x| write_json(env, &of, x, inside)),
                }
                .unwrap_or_else(|| Err(bad("a value", t)));
            }
            let args = args_of(t);
            if let Some(rec) = &d.record {
                let Value::Rec(f) = v else { return Err(bad("a value", t)) };
                let mut out = serde_json::Map::new();
                for (n, ft) in rec {
                    out.insert(n.clone(), write_json(env, &subst(ft, args, t), f.get(n).unwrap_or(&Value::Unit), inside)?);
                }
                return Ok(Json::Object(out));
            }
            if let Some(vs) = &d.variants {
                let Value::Ctor(c) = v else { return Err(bad("a value", t)) };
                let Some((_, ats)) = vs.iter().find(|(n, _)| *n == *c.c) else { return Err(bad(&format!("constructor {}", c.c), t)) };
                let arg = |(i, at)| write_json(env, &subst(at, args, t), c.a.get(i).unwrap_or(&Value::Unit), inside);
                let xs: Vec<Json> = ats.iter().enumerate().map(arg).collect::<Result<_, _>>()?;
                return Ok(match xs.len() {
                    0 => Json::String(c.c.to_string()),
                    1 => single(&c.c, xs.into_iter().next().unwrap()),
                    _ => single(&c.c, Json::Array(xs)),
                });
            }
            return Err(bad("a value", t));
        }
        _ => return Err(bad("a value", t)),
    })
}

fn single(k: &str, v: Json) -> Json {
    let mut m = serde_json::Map::new();
    m.insert(k.into(), v);
    Json::Object(m)
}

fn some(v: Value) -> Value {
    Value::some(v)
}

fn read_json(env: &TypeEnv, t: &Type, j: &Json, inside: Inside) -> Result<Value, Error> {
    let wrong = || {
        let s: String = stringify(j).chars().take(80).collect();
        err(format!("stored JSON {s} is not a {}", type_name(t)))
    };
    Ok(match t {
        Type::Int => match j {
            Json::Number(n) => Value::Int(json_int(n).ok_or_else(wrong)?),
            _ => return Err(wrong()),
        },
        Type::Text => match j {
            Json::String(s) => Value::text(s),
            _ => return Err(wrong()),
        },
        Type::Bool => match j {
            Json::Bool(b) => Value::Bool(*b),
            _ => return Err(wrong()),
        },
        Type::Unit => Value::Unit,
        Type::Json => Value::json(j.clone()),
        Type::List { a } => match j {
            Json::Array(xs) => Value::list(xs.iter().map(|x| read_json(env, a, x, inside)).collect::<Result<_, _>>()?),
            _ => return Err(wrong()),
        },
        Type::Option { a } => {
            if j.is_null() {
                return Ok(Value::none());
            }
            if can_be_null(env, a, inside) {
                match j.as_object().and_then(|o| o.get("Some")) {
                    Some(x) => some(read_json(env, a, x, inside)?),
                    None => return Err(wrong()),
                }
            } else {
                some(read_json(env, a, j, inside)?)
            }
        }
        Type::Named { h, .. } => {
            if h == "Bytes" {
                let Json::String(s) = j else { return Err(wrong()) };
                let b = base64::engine::general_purpose::STANDARD.decode(s).map_err(|_| wrong())?;
                return Ok(Value::Bytes(Arc::new(b)));
            }
            if h == "Secret" {
                let inner = args_of(t).first().cloned().unwrap_or(Type::Json);
                return Ok(Value::Secret(Arc::new(read_json(env, &inner, j, inside)?)));
            }
            let d = env.def(h);
            if inside == Inside::AsHeld
                && let Some(s) = stand_in(h, &d, args_of(t))
            {
                return match s {
                    StandIn::Std(s) => {
                        let c = ColumnType::Std(s);
                        Cell::read(&c, j).and_then(|x| x.value(&c)).ok_or_else(wrong)
                    }
                    StandIn::Inner(shell, of) => Ok(cells::around(&shell, read_json(env, &of, j, inside)?)),
                };
            }
            let args = args_of(t);
            if let Some(rec) = &d.record {
                let Json::Object(o) = j else { return Err(wrong()) };
                let mut f = Fields::new();
                for (n, ft) in rec {
                    f.insert(n.as_str().into(), read_json(env, &subst(ft, args, t), o.get(n).unwrap_or(&Json::Null), inside)?);
                }
                return Ok(Value::rec(f));
            }
            if let Some(vs) = &d.variants {
                let (c, xs): (String, Vec<Json>) = match j {
                    Json::String(c) => (c.clone(), vec![]),
                    Json::Object(o) if o.len() == 1 => {
                        let (c, x) = o.iter().next().unwrap();
                        let one = vs.iter().find(|(n, _)| n == c).is_some_and(|(_, ts)| ts.len() == 1);
                        let xs = if one {
                            vec![x.clone()]
                        } else {
                            match x {
                                Json::Array(xs) => xs.clone(),
                                _ => return Err(wrong()),
                            }
                        };
                        (c.clone(), xs)
                    }
                    _ => return Err(wrong()),
                };
                let Some((_, ats)) = vs.iter().find(|(n, _)| *n == c).filter(|(_, ts)| ts.len() == xs.len()) else { return Err(wrong()) };
                let a = ats.iter().zip(&xs).map(|(at, x)| read_json(env, &subst(at, args, t), x, inside)).collect::<Result<Vec<_>, _>>()?;
                return Ok(Value::Ctor(Arc::new(CtorVal { c: c.as_str().into(), a })));
            }
            return Err(wrong());
        }
        _ => return Err(wrong()),
    })
}

// ---------- values <-> columns ----------

/// The most levels the JSON in a column may nest: past it, SQLite says that it isn't JSON. A
/// value nests fewer, as a variant with values inside takes two.
const MAX_LEVELS: usize = 1000;

fn cell(env: &TypeEnv, c: &Column, v: &Value) -> Result<SqlValue, Error> {
    let mut v = v;
    if c.nullable {
        match v {
            Value::Ctor(o) if &*o.c == "None" => return Ok(SqlValue::Null),
            Value::Ctor(o) if &*o.c == "Some" && !o.a.is_empty() => v = &o.a[0],
            _ => return Err(bad("a value", &Type::Option { a: Box::new(c.ty.clone()) })),
        }
    }
    if let Some(t) = &c.holds {
        return Cell::of(t, v).map(SqlValue::from).ok_or_else(|| bad("a value", &c.ty));
    }
    let json = stringify(&write_json(env, &c.ty, v, c.inside())?);
    // Each level is two characters at least, so most rows needn't be looked through.
    let levels = if json.len() > 2 * MAX_LEVELS { nested::nesting(&json) } else { 0 };
    if levels > MAX_LEVELS {
        let what = format!("column {} would nest {levels} levels of JSON, and a table keeps at most {MAX_LEVELS}", c.name);
        return Err(rt_error("limit", what));
    }
    Ok(SqlValue::Text(json))
}

fn uncell(env: &TypeEnv, c: &Column, x: &SqlValue) -> Result<Value, Error> {
    if *x == SqlValue::Null {
        if c.nullable {
            return Ok(Value::none());
        }
        return Err(err(format!("column {} is NULL, and its type has no None", c.name)));
    }
    let v = if let Some(t) = &c.holds {
        held(c, x).and_then(|x| x.value(t)).ok_or_else(|| err(format!("column {} holds {x:?}, which is not of its type", c.name)))?
    } else {
        let j: Json = match x {
            SqlValue::Text(s) => nested::from_str(s).map_err(|e| err(format!("column {} is not JSON ({e})", c.name)))?,
            SqlValue::Int(n) => Json::from(*n),
            SqlValue::Real(f) => serde_json::Number::from_f64(*f).map(Json::Number).unwrap_or(Json::Null),
            SqlValue::Bool(b) => Json::Bool(*b),
            SqlValue::Bytes(_) => return Err(err(format!("column {} holds bytes, not JSON", c.name))),
            SqlValue::Null => unreachable!(),
        };
        read_json(env, &c.ty, &j, c.inside())?
    };
    Ok(if c.nullable { some(v) } else { v })
}

/// What is in a column that holds no JSON. A database may give a value as another kind than the
/// column's: SQLite has no Bool, and another tool may have written the row.
fn held(c: &Column, x: &SqlValue) -> Option<Cell> {
    Some(match (c.keeps.kind(), x) {
        (Kind::Int, SqlValue::Int(n)) => Cell::Int(*n),
        (Kind::Int, SqlValue::Real(f)) => Cell::Int(*f as i64),
        (Kind::Int, SqlValue::Text(s)) => Cell::Int(s.parse().ok()?),
        (Kind::Text, SqlValue::Text(s)) => Cell::Text(s.clone()),
        (Kind::Text, SqlValue::Int(n)) => Cell::Text(n.to_string()),
        (Kind::Text, SqlValue::Real(f)) => Cell::Text(serde_json::Number::from_f64(*f).map(|n| stringify(&Json::Number(n))).unwrap_or_default()),
        (Kind::Text, SqlValue::Bool(b)) => Cell::Text(b.to_string()),
        (Kind::Text, SqlValue::Bytes(b)) => Cell::Text(String::from_utf8_lossy(b).into_owned()),
        (Kind::Bool, SqlValue::Bool(b)) => Cell::Bool(*b),
        (Kind::Bool, SqlValue::Int(n)) => Cell::Bool(*n == 1),
        (Kind::Bool, SqlValue::Text(t)) => Cell::Bool(t == "t"),
        (Kind::Bool, _) => Cell::Bool(false),
        (Kind::Bytes, SqlValue::Bytes(b)) => Cell::Bytes(b.clone()),
        (Kind::Bytes, SqlValue::Text(s)) => Cell::Bytes(s.as_bytes().to_vec()),
        (Kind::Dec, SqlValue::Text(s)) => Cell::Dec(s.parse().ok()?),
        _ => return None,
    })
}

/// The column values for a row, in layout order.
pub fn encode_row(env: &TypeEnv, l: &Layout, v: &Value) -> Result<Vec<SqlValue>, Error> {
    check_data(v, "a table row")?;
    if let Some(c) = l.single() {
        return Ok(vec![cell(env, c, v)?]);
    }
    let Value::Rec(f) = v else { return Err(err("a table row must be a record here")) };
    l.columns.iter().map(|c| cell(env, c, f.get(c.field.as_deref().unwrap_or_default()).unwrap_or(&Value::Unit))).collect()
}

pub fn decode_row(env: &TypeEnv, l: &Layout, row: &crate::driver::SqlRow) -> Result<Value, Error> {
    let get = |n: &str| row.get(n).unwrap_or(&SqlValue::Null);
    if let Some(c) = l.single() {
        return uncell(env, c, get(&c.name));
    }
    let mut f = Fields::new();
    for c in &l.columns {
        f.insert(c.field.as_deref().unwrap_or_default().into(), uncell(env, c, get(&c.name))?);
    }
    Ok(Value::rec(f))
}

pub fn encode_key(l: &Layout, k: &Value) -> Result<SqlValue, Error> {
    match (l.key.kind, k) {
        (Kind::Int, Value::Int(n)) => Ok(SqlValue::Int(*n)),
        (Kind::Text, Value::Text(s)) => Ok(SqlValue::Text(s.to_string())),
        _ => Err(err("bad table key")),
    }
}

pub fn decode_key(l: &Layout, x: &SqlValue) -> Value {
    match (l.key.kind, x) {
        (Kind::Int, SqlValue::Int(n)) => Value::Int(*n),
        (Kind::Int, SqlValue::Real(f)) => Value::Int(*f as i64),
        (Kind::Int, SqlValue::Text(s)) => Value::Int(s.parse().unwrap_or_default()),
        (_, SqlValue::Text(s)) => Value::text(s),
        (_, SqlValue::Int(n)) => Value::text(n.to_string()),
        _ => Value::text(""),
    }
}
