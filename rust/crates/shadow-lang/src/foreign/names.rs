//! What the functions, modules and types of other languages are called here.
//!
//! The resolver asks where a name stands for nothing, and the checker where a value is used as if it
//! had methods. A name of std is only offered where std is.

use super::misspells;
use crate::resolve::edit_distance;
use Here::{Named, Written};

/// What something of another language is here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Here {
    /// It is called this.
    Named(&'static str),
    /// It has no name of its own: how the same is written.
    Written(&'static str),
}

const CASES_OF_OPTION: &str = "`match x { Some(v) => .., None => .. }`";
const CASES_OF_RESULT: &str = "`match r { Ok(v) => .., Err(e) => .. }`";
const FAILS: &str = "a function that can fail gives a `Result<Int, Text>`, with `Err(\"why\")`, or says `/ {Fail<Text>}` and calls `Fail.fail(\"why\")`";
const LATER: &str = "nothing waits inside a request: `Jobs.enqueueAt(time, f, x)` runs `f(x)` later, and a workflow waits with `Durable.sleep(ms)`";
const RANDOM_ID: &str = "a random id is `Bytes.hex(Random.bytes(16))`";
const A_LIST: &str = "a list is written `[a, b]`, and an empty one `[]`";
const READ: &str = "declare `origin Api = \"https://api.example.com\"`, then call `Http.read(Api, Request.get(\"/users\"))`";
const SEND: &str = "declare `origin Api = \"https://api.example.com\"`, then call `Http.send(Api, Request.post(\"/users\"))`";

/// The functions of other languages: the module here that has them, or "" for one that is written
/// without a module, what they are called there, and what they are here.
pub const FUNCTIONS: &[(&str, &str, Here)] = &[
    ("List", "push add snoc pushBack", Named("List.append")),
    ("List", "prepend cons unshift", Written("`[x] ++ xs` puts `x` first")),
    ("List", "extend appendAll plus", Named("List.concat")),
    ("List", "reduce foldl foldLeft inject aggregate", Named("List.fold")),
    ("List", "foldr foldRight reduceRight", Written("from the last item to the first it is `List.fold(List.reverse(xs), start, f)`")),
    ("List", "head hd car", Named("List.first")),
    ("List", "tail tl rest cdr", Written("all items but the first are `List.drop(xs, 1)`")),
    ("List", "skip", Named("List.drop")),
    ("List", "limit", Named("List.take")),
    ("List", "includes include has member elem isMember", Named("List.contains")),
    ("List", "forEach each", Written("`List.map(xs, f)` calls `f` with each item, in order")),
    ("List", "iter intoIter collect toList toArray", Written("a list needs no such step: `List.map(xs, f)` takes a list and gives one")),
    ("List", "some exists anyMatch", Named("List.any")),
    ("List", "every forall allMatch", Named("List.all")),
    ("List", "mapMaybe choose compactMap", Named("List.filterMap")),
    ("List", "compact catMaybes", Written("`List.filterMap(xs, fn(x) => x)` gives what is in a `Some`")),
    ("List", "distinct unique uniq nub", Named("List.dedup")),
    ("List", "nth at elementAt getAt item", Named("List.get")),
    ("List", "enumerate withIndex zipWithIndex entries", Named("List.indexed")),
    ("List", "mapi mapIndexed mapWithIndex indexedMap", Written("go through `List.indexed(xs)`: of each `p`, `p.first` is the index and `p.second` the item")),
    ("List", "size len", Named("List.length")),
    ("List", "concatMap bind chain andThen", Named("List.flatMap")),
    ("List", "flat", Named("List.flatten")),
    ("List", "join joinToString mkString intercalate implode", Named("Text.join")),
    ("List", "sorted", Named("List.sort")),
    ("List", "sortWith sortOn sortedBy orderBy", Named("List.sortBy")),
    ("List", "rev reversed", Named("List.reverse")),
    ("List", "slice sublist", Written("`List.take(List.drop(xs, i), n)` gives `n` items from the one at `i` on")),
    ("List", "findFirst detect", Named("List.find")),
    ("List", "indexOf elemIndex position", Written("`List.findIndex(xs, fn(y) => y == x)` says where `x` is")),
    ("List", "nonEmpty isNotEmpty notEmpty", Written("`!List.isEmpty(xs)`")),
    ("List", "maximum", Named("List.max")),
    ("List", "minimum", Named("List.min")),
    ("List", "remove removeAt delete without reject filterNot", Written("`List.filter(xs, fn(x) => ..)` keeps the items for which the function is true")),
    ("List", "chunked chunksOf chunks", Named("List.chunk")),
    ("List", "replicate fill", Named("List.repeat")),
    ("List", "group", Named("List.groupBy")),
    ("List", "countBy tally", Named("List.frequencies")),
    ("List", "sumBy", Written("`List.sum(List.map(xs, f))`")),
    ("List", "of from singleton pure new empty", Written(A_LIST)),
    ("Text", "includes include has", Named("Text.contains")),
    ("Text", "toUpperCase toUpper uppercase upcase", Named("Text.upper")),
    ("Text", "toLowerCase toLower lowercase downcase", Named("Text.lower")),
    ("Text", "strip", Named("Text.trim")),
    ("Text", "trimStart trimEnd trimLeft trimRight lstrip rstrip", Written("`Text.trim(t)` takes the spaces off both ends")),
    ("Text", "fromInt ofInt", Named("Int.toText")),
    ("Text", "isEmpty empty", Written("`t == \"\"`, or `Text.isBlank(t)`, which is also true of spaces")),
    ("Text", "isNotEmpty nonEmpty notEmpty", Written("`t != \"\"`, or `!Text.isBlank(t)`, which is also false for spaces")),
    ("Text", "slice substr", Named("Text.substring")),
    ("Text", "hasPrefix beginsWith isPrefixOf", Named("Text.startsWith")),
    ("Text", "hasSuffix isSuffixOf", Named("Text.endsWith")),
    ("Text", "size len count", Named("Text.length")),
    ("Text", "concat append plus cat", Written("`a ++ b` joins two texts")),
    ("Text", "parseInt toInteger toNumber", Named("Text.toInt")),
    ("Text", "parseFloat toFloat toDecimal toDec", Named("Dec.parse")),
    ("Text", "charAt at get nth", Written("the character at `i` is `List.get(Text.chars(t), i)`")),
    ("Text", "characters graphemes toList toCharArray toChars letters", Named("Text.chars")),
    ("Text", "replaceAll gsub", Named("Text.replace")),
    ("Text", "splitLines", Named("Text.lines")),
    ("Text", "times replicate", Named("Text.repeat")),
    ("Text", "search find index position", Named("Text.indexOf")),
    ("Text", "padLeft lpad rjust", Named("Text.padStart")),
    ("Text", "padRight rpad ljust", Named("Text.padEnd")),
    ("Text", "format sprintf printf template", Written("values go into a text as in `\"Hi ${name}\"`")),
    ("Text", "toString toText str", Written("it is a `Text` already")),
    ("Text", "match matches test regex", Written("there are no regular expressions, but `Text.contains`, `Text.startsWith`, `Text.split` and `Text.isOnly`")),
    ("Text", "toBytes encode utf8", Named("Bytes.fromText")),
    ("Text", "isNumeric isDigit", Named("Text.isDigits")),
    ("Text", "isAlpha isLetter", Named("Text.isLetters")),
    ("Int", "toString show toStr format str", Named("Int.toText")),
    ("Int", "parse parseInt fromText fromString fromStr ofString tryParse", Named("Text.toInt")),
    ("Int", "random rand randomInt", Named("Random.int")),
    ("Int", "mod rem modulo remainder modBy", Written("what a division leaves is `a % b`")),
    ("Int", "div quot divide", Written("`a / b`")),
    ("Int", "add plus sub minus subtract mul times multiply", Written("`a + b`, `a - b` and `a * b`")),
    ("Int", "floor round ceil trunc", Written("an `Int` is whole; a `Dec` is rounded by `Dec.round(d, 2)`, `Dec.floor(d)` and `Dec.ceil(d)`")),
    ("Int", "toFloat toDec toDecimal toDouble", Named("Dec.fromInt")),
    ("Int", "toFixed", Written("`Dec.fixed(d, 2)` writes a `Dec` with two places")),
    ("Int", "negate neg", Written("`-n`")),
    ("Int", "power", Named("Int.pow")),
    ("Int", "signum", Named("Int.sign")),
    ("Option", "unwrapOr getOrElse fromMaybe valueOr getWithDefault getOr orDefault default defaultValue or", Named("Option.withDefault")),
    ("Option", "flatMap bind chain then", Named("Option.andThen")),
    (
        "Option",
        "unwrap expect get force getExn fromJust value orElseThrow",
        Written("`match x { Some(v) => .., None => .. }` looks at both cases, and `Option.withDefault(x, 0)` gives a value for `None`"),
    ),
    ("Option", "isDefined isPresent isJust exists", Named("Option.isSome")),
    ("Option", "isEmpty isNothing isAbsent", Named("Option.isNone")),
    ("Option", "toResult okOrElse toEither", Named("Option.okOr")),
    ("Option", "fold match cata maybe case", Written(CASES_OF_OPTION)),
    ("Option", "of just pure", Written("`Some(x)`")),
    ("Result", "unwrapOr getOrElse getOr valueOr", Named("Result.withDefault")),
    ("Result", "flatMap bind chain then", Named("Result.andThen")),
    ("Result", "mapError mapFailure mapLeft", Named("Result.mapErr")),
    ("Result", "isErr isError isFailure", Written("`!Result.isOk(r)`")),
    ("Result", "isSuccess", Named("Result.isOk")),
    (
        "Result",
        "unwrap expect get force getExn value getOrThrow",
        Written(
            "`r?` hands an error on to the caller, `match r { Ok(v) => .., Err(e) => .. }` looks at both cases, and `Result.withDefault(r, 0)` gives a value for an error",
        ),
    ),
    ("Result", "fold match either cata", Written(CASES_OF_RESULT)),
    ("Result", "sequence all combine", Named("Result.collect")),
    ("Json", "stringify dumps toText toString serialize write print marshal", Named("Json.encode")),
    ("Json", "loads load deserialize read fromStr fromText fromString unmarshal", Named("Json.parse")),
    ("Json", "string str number num array arr boolean of value", Named("Json.from")),
    ("Json", "null", Written("`Json.from(())`")),
    ("Json", "obj dict map", Named("Json.object")),
    ("Json", "asText asString asStr getText", Named("Json.text")),
    ("Json", "asInt asNumber getInt", Named("Json.int")),
    ("Json", "asBool getBool", Named("Json.bool")),
    ("Json", "asList asArray getList", Named("Json.list")),
    ("Json", "field prop getField", Named("Json.get")),
    ("Map", "set put add assoc store", Named("Map.insert")),
    ("Map", "contains containsKey member hasKey includes", Named("Map.has")),
    ("Map", "delete erase dissoc unset", Named("Map.remove")),
    ("Map", "entries toPairs items pairs assocs", Named("Map.toList")),
    ("Map", "length count len", Named("Map.size")),
    ("Map", "of from fromPairs fromEntries ofList", Named("Map.fromList")),
    ("Map", "getOrDefault getOr getOrElse findWithDefault", Written("`Option.withDefault(Map.get(m, key), 0)`")),
    ("Map", "lookup find at", Named("Map.get")),
    ("Map", "new create make init", Named("Map.empty")),
    ("Map", "fold reduce foldl forEach each", Written("go through `Map.toList(m)`: of each `p`, `p.first` is the key and `p.second` the value")),
    ("Map", "alter adjust modify upsert change", Named("Map.update")),
    ("Map", "union concat append assign extend", Named("Map.merge")),
    ("Map", "mapValues", Named("Map.map")),
    ("Map", "elems vals", Named("Map.values")),
    ("Set", "contains member includes elem", Named("Set.has")),
    ("Set", "add put push", Named("Set.insert")),
    ("Set", "delete erase discard", Named("Set.remove")),
    ("Set", "length count len", Named("Set.size")),
    ("Set", "of from ofList", Named("Set.fromList")),
    ("Set", "new create make", Named("Set.empty")),
    ("Set", "intersection inter", Named("Set.intersect")),
    ("Set", "diff minus subtract", Named("Set.difference")),
    ("Set", "merge concat", Named("Set.union")),
    ("Set", "map filter fold reduce forEach each any all", Written("go through `Set.toList(s)`")),
    ("Table", "set save upsert store write", Named("Table.put")),
    ("Table", "all list findAll scan values toList getAll entries items", Named("Table.rows")),
    ("Table", "findById lookup read fetch load", Named("Table.get")),
    (
        "Table",
        "find findOne findFirst",
        Written("`Table.get(notes, key)` reads one row, and `db.from(notes) |> db.where(..) |> db.first`, from the library shadowlang/db, the first that fits"),
    ),
    ("Table", "remove destroy erase", Named("Table.delete")),
    ("Table", "length size len", Named("Table.count")),
    ("Table", "create add new", Named("Table.insert")),
    ("Table", "exists has contains containsKey", Written("`Option.isSome(Table.get(notes, key))`")),
    ("Table", "filter where select findMany map sortBy", Written("go through `Table.rows(notes)`, or ask for some of the rows with the library shadowlang/db")),
    (
        "Table",
        "join leftJoin innerJoin include with populate",
        Written("`db.with(rows, .customer, customers)`, from the library shadowlang/db, adds to each row the one that its field refers to"),
    ),
    (
        "Table",
        "unique index addIndex createIndex foreignKey references",
        Written("rules stand above a table: `#[db.unique(.email)]`, from the library shadowlang/db"),
    ),
    ("Table", "modify edit patch change", Named("Table.update")),
    ("Log", "log debug print println trace write notice", Named("Log.info")),
    ("Log", "warning", Named("Log.warn")),
    ("Log", "err exception fatal critical", Named("Log.error")),
    ("Clock", "time millis timestamp currentTime", Named("Clock.now")),
    ("Date", "now", Named("Clock.now")),
    ("Date", "today", Written("the date in UTC is `Time.date(Time.fromMs(Clock.now()))`")),
    ("Date", "fromText fromString from ofString", Named("Date.parse")),
    ("Date", "toText toString format toIso toISOString isoformat", Named("Date.iso")),
    ("Date", "diff between daysUntil", Named("Date.daysBetween")),
    ("Date", "getFullYear getYear", Named("Date.year")),
    ("Date", "getMonth", Named("Date.month")),
    ("Date", "getDate", Named("Date.day")),
    ("Date", "getDay dayOfWeek", Named("Date.weekday")),
    ("Date", "add plusDays", Named("Date.addDays")),
    ("DateTime", "now", Named("Clock.now")),
    ("Instant", "now", Named("Clock.now")),
    ("Time", "now", Named("Clock.now")),
    ("Time", "toText toString format toIso toISOString", Named("Time.iso")),
    ("Time", "parse fromText fromString", Named("Time.parseIso")),
    ("Time", "diff", Named("Time.between")),
    ("Time", "sleep wait", Written(LATER)),
    ("Dec", "fromText fromString ofString", Named("Dec.parse")),
    ("Dec", "toString format show", Named("Dec.toText")),
    ("Dec", "toFixed", Named("Dec.fixed")),
    ("Dec", "plus", Named("Dec.add")),
    ("Dec", "minus subtract", Named("Dec.sub")),
    ("Dec", "times multiply", Named("Dec.mul")),
    ("Dec", "divide", Named("Dec.div")),
    ("Dec", "negate", Named("Dec.neg")),
    ("Dec", "ceiling", Named("Dec.ceil")),
    ("Dec", "truncate trunc", Named("Dec.toInt")),
    ("Dec", "compare compareTo cmp", Named("Order.compare")),
    ("Dec", "lessThan isLessThan lt", Written("`a < b` says whether `a` is less")),
    ("Http", "get fetch request", Written(READ)),
    ("Http", "post put patch delete", Written(SEND)),
    ("Request", "text getBody content data payload", Named("Request.body")),
    ("Request", "params", Named("Request.param")),
    ("Request", "queryParam searchParam getQuery args", Named("Request.query")),
    ("Request", "url uri pathname", Named("Request.path")),
    ("Request", "headers getHeader", Named("Request.header")),
    ("Request", "cookies getCookie", Named("Request.cookie")),
    ("Request", "verb", Named("Request.method")),
    ("Request", "ip remoteAddr", Named("Request.clientIp")),
    ("Request", "formData", Named("Request.form")),
    ("Response", "send write of plain", Named("Response.text")),
    ("Response", "render page view", Named("Response.html")),
    ("Response", "setHeader addHeader", Named("Response.withHeader")),
    ("Response", "setCookie", Named("Response.withCookie")),
    ("Response", "redirectTo seeOther found", Named("Response.redirect")),
    ("Response", "unauthenticated", Named("Response.unauthorized")),
    ("Router", "of from new create make", Named("Router.routes")),
    ("Router", "route add on", Written("`Router.routes([Route.get(\"/\", home)])` takes all the routes, in a list")),
    ("Router", "get", Named("Route.get")),
    ("Router", "post", Named("Route.post")),
    ("Router", "put", Named("Route.put")),
    ("Router", "patch", Named("Route.patch")),
    ("Router", "delete", Named("Route.delete")),
    ("Router", "any", Named("Route.any")),
    ("Router", "with guard", Named("Route.with")),
    ("Router", "use middleware", Named("Router.layer")),
    ("Router", "mount prefix group scope", Named("Router.nest")),
    ("Router", "concat combine", Named("Router.merge")),
    ("Router", "notFound", Named("Router.fallback")),
    ("Route", "all", Named("Route.any")),
    ("Route", "guard", Named("Route.with")),
    ("Route", "nest mount prefix group scope", Named("Router.nest")),
    ("Random", "next nextInt integer between number random randint range", Named("Random.int")),
    ("Random", "uuid uuid4 id hex string token", Written(RANDOM_ID)),
    ("Config", "env getenv read", Named("Config.get")),
    ("Bytes", "length len", Named("Bytes.size")),
    ("Bytes", "toHex", Named("Bytes.hex")),
    ("Bytes", "toBase64", Named("Bytes.base64")),
    ("Bytes", "from fromString", Named("Bytes.fromText")),
    ("Bytes", "toString decode", Named("Bytes.toText")),
    ("Crypto", "randomBytes", Named("Random.bytes")),
    ("Crypto", "randomUUID uuid", Written(RANDOM_ID)),
    ("Crypto", "timingSafeEqual", Named("Crypto.equal")),
    ("Url", "encodeComponent", Named("Url.encode")),
    ("Url", "decodeComponent", Named("Url.decode")),
    ("Task", "gather", Named("Task.all")),
    ("Task", "run async spawn await resolve", Written("a call gives its value; `Task.all([fn() => a(), fn() => b()])` makes several at once")),
    ("Html", "div span p h1 button a ul li input form", Written("markup is written as it is: `<p>{text}</p>`")),
    ("", "print println printf puts echo log alert dbg", Named("Log.info")),
    ("", "len length size count", Written("`List.length(xs)`, or `Text.length(t)`")),
    ("", "str string String Text toString toText show repr", Named("Text.of")),
    ("", "format sprintf", Written("values go into a text as in `\"Hi ${name}\"`")),
    ("", "int Int parseInt Number atoi", Named("Text.toInt")),
    ("", "float parseFloat Decimal Dec", Named("Dec.parse")),
    ("", "Json JSON", Named("Json.from")),
    ("", "Bytes Buffer", Named("Bytes.fromText")),
    ("", "Date", Named("Date.parse")),
    ("", "Router", Named("Router.routes")),
    (
        "",
        "Response",
        Written("`Response.text(200, \"hi\")` answers with a text, `Response.html(200, <p>Hi</p>)` with a page, and `Response.json(200, value)` with JSON"),
    ),
    ("", "Option Optional Maybe", Written("`Some(x)`, or `None`")),
    ("", "panic fail raise throw die exit abort error failwith", Written(FAILS)),
    ("", "todo unimplemented unreachable", Written("`?name` stands for what isn't written yet")),
    ("", "assert expect assertEquals assertEqual assert_eq", Written("a test is true or false: `test adds { 1 + 1 == 2 }`")),
    ("", "Error Exception Failure Left", Named("Err")),
    ("", "Success Right", Named("Ok")),
    ("", "Just", Named("Some")),
    ("", "fetch axios", Written(READ)),
    ("", "sleep setTimeout setInterval delay", Written(LATER)),
    ("", "now timestamp", Named("Clock.now")),
    ("", "random rand randint", Named("Random.int")),
    ("", "uuid uuid4 uuidv4 nanoid randomUUID", Written(RANDOM_ID)),
    ("", "getenv", Named("Config.get")),
    ("", "encodeURIComponent urlencode", Named("Url.encode")),
    ("", "decodeURIComponent urldecode", Named("Url.decode")),
    ("", "List Array Vec list array vec", Written(A_LIST)),
    ("", "Map HashMap Dict dict", Written("`Map.fromList([Pair.of(\"a\", 1)])`, or `Map.empty()`")),
    ("", "HashSet Set set", Written("`Set.fromList([a, b])`, or `Set.empty()`")),
    ("", "tuple pair", Named("Pair.of")),
    ("", "typeof isinstance", Written("the type of a value is known when the code is checked; `match` tells the cases of a type apart")),
    ("", "useState useEffect", Written("a page that keeps state is a `Live.app(title, init, update, view)`")),
    ("", "identity", Written("`fn(x) => x`")),
];

/// The modules of other languages that aren't also types, and the ones that have the same here.
pub const MODULES: &[(&str, &str)] = &[
    ("Math math", "Int"),
    ("console Console logger Logger logging", "Log"),
    ("Object", "Map"),
    ("Instant", "Time"),
    ("Promise asyncio", "Task"),
    ("crypto", "Crypto"),
    ("Env env process.env os.environ", "Config"),
];

/// The types of other languages, and what they are here.
pub const TYPES: &[(&str, Here)] = &[
    ("String string Str str Char char Character UUID Uuid uuid", Named("Text")),
    ("Integer integer int Int32 Int64 i32 i64 u32 u64 usize Long long BigInt bigint Nat Natural", Named("Int")),
    ("Float float Double double f32 f64 Decimal decimal BigDecimal Real Number number", Named("Dec")),
    ("Boolean boolean bool", Named("Bool")),
    ("Array array Vec vec Vector Seq Sequence Iterable Iterator ArrayList list", Named("List")),
    ("Maybe Optional Nullable", Named("Option")),
    ("Dict dict HashMap BTreeMap Dictionary Record Hashtable", Named("Map")),
    ("HashSet BTreeSet", Named("Set")),
    ("Either", Named("Result")),
    ("Void void NoneType unit", Named("Unit")),
    ("never", Named("Never")),
    ("JSON json JsonValue", Named("Json")),
    ("Timestamp timestamp datetime", Named("Instant")),
    ("Blob ByteArray Buffer Uint8Array bytes", Named("Bytes")),
    ("HttpRequest Req", Named("Request")),
    ("HttpResponse Res", Named("Response")),
    ("JSX JSX.Element ReactNode VNode", Named("Html")),
    (
        "Object object Any any Unknown unknown Dynamic dynamic",
        Written("`Json` is data of any shape, and a type parameter stands for one type that the caller chooses: `fn first<a>(xs: List<a>): Option<a>`"),
    ),
    (
        "Promise Future IO Async",
        Written("a call gives its value, not a promise of one; what a function does stands after its type: `fn load(): Note / {Http}`"),
    ),
    ("Function function Callable Func func", Written("the type of a function is written `fn(Int) -> Text`")),
    ("Error Exception Throwable", Written("an error can have any type: `Text`, or your own, as in `type LoadError = NotFound | Locked(Text)`")),
    // What `Task.both` gave before 1.0.
    ("Both", Named("Pair")),
    ("Tuple tuple", Written("two values are a `Pair<Int, Text>`; more go into a record: `type Size = { width: Int, height: Int }`")),
];

/// `toUpperCase`, `to_upper_case` and `touppercase` are one name to somebody who guesses.
pub(crate) fn plain(name: &str) -> String {
    name.replace('_', "").to_lowercase()
}

/// What a function is here that another language calls `name` in its module, by the name that the
/// module has here.
fn function(module: &str, name: &str) -> Option<Here> {
    let named = |names: &str| names.split(' ').any(|n| if module.is_empty() { n == name } else { plain(n) == plain(name) });
    FUNCTIONS.iter().find(|(m, names, _)| *m == module && named(names)).map(|(.., here)| *here)
}

/// The constructor of the language that others call `name`.
pub(crate) fn constructor(name: &str) -> Option<&'static str> {
    match function("", name) {
        Some(Named(n)) if crate::core::builtin_ctor(n).is_some() => Some(n),
        _ => None,
    }
}

/// What to write in place of a function that std had once (`std.List.unique`).
pub fn now(name: &str) -> Option<String> {
    let (module, last) = name.strip_prefix("std.")?.rsplit_once('.')?;
    Some(match function(module, last)? {
        Named(n) => format!("it is called `{n}` now"),
        Written(how) => how.into(),
    })
}

/// What a type is here that other languages call `name`.
pub(crate) fn type_(name: &str) -> Option<Here> {
    TYPES.iter().find(|(names, _)| names.split(' ').any(|n| n == name)).map(|(_, here)| *here)
}

/// What a module is called here that is `name` in other languages.
fn module(name: &str) -> Option<&'static str> {
    let named = MODULES.iter().find(|(names, _)| names.split(' ').any(|n| n == name)).map(|(_, m)| *m);
    named.or_else(|| type_(name).and_then(|h| if let Named(n) = h { Some(n) } else { None }))
}

/// The names that code can use where the question is asked.
pub(crate) trait Known {
    /// Does something have this name?
    fn has(&self, name: &str) -> bool;
    /// What stands after `module.` in the names that start so and have no more parts.
    fn inside(&self, module: &str) -> Vec<String>;
}

/// What a name that nothing has most likely means.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Meant {
    /// What is called this here.
    Called(String),
    /// Something without a name of its own: how it is written.
    Written(&'static str),
    /// A name of the module that is nearly the same.
    Close(String),
    /// Something that the module doesn't have, unlike these.
    NoneOf(String, Vec<String>),
}

/// A name with its first letter changed.
pub(crate) fn with_first(name: &str, change: fn(&char) -> char) -> String {
    let mut rest = name.chars();
    rest.next().map(|c| change(&c)).into_iter().chain(rest).collect()
}

/// What `module.name` means, or None if there is no such module either.
pub(crate) fn meant(module: &str, name: &str, known: &dyn Known) -> Option<Meant> {
    let (mut called, mut inside) = (module, known.inside(module));
    let capital = with_first(module, char::to_ascii_uppercase);
    if inside.is_empty() {
        called = self::module(module).unwrap_or(&capital);
        inside = known.inside(called);
        if inside.iter().any(|n| n == name) {
            return Some(Meant::Called(format!("{called}.{name}")));
        }
    }
    match function(called, name) {
        Some(Named(n)) if known.has(n) => return Some(Meant::Called(n.into())),
        Some(Written(how)) => return Some(Meant::Written(how)),
        _ => {}
    }
    if let Some(n) = closest(name, &inside) {
        return Some(Meant::Close(format!("{called}.{n}")));
    }
    inside.sort();
    (!inside.is_empty()).then(|| Meant::NoneOf(called.into(), inside))
}

/// What `new Name(..)` is here.
pub(crate) fn made_new(name: &str) -> Option<String> {
    Some(match (name, function("", name)?) {
        ("Date", _) => "the time now is `Clock.now()`, and `Date.parse(\"2026-01-31\")` reads a day".into(),
        (_, Named(n)) => format!("write `{n}(..)`"),
        (_, Written(how)) => how.into(),
    })
}

/// What `name!(..)` is here, which a macro does elsewhere: another name for it, or how it is written.
pub(crate) fn called_with_a_mark(name: &str) -> Option<Here> {
    match name {
        "vec" => Some(Written(A_LIST)),
        _ => function("", name),
    }
}

/// What `name(..)` means, written without a module.
pub(crate) fn meant_alone(name: &str, known: &dyn Known) -> Option<Meant> {
    ["", "List", "Text"].into_iter().find_map(|module| match function(module, name)? {
        Named(n) => known.has(n).then(|| Meant::Called(n.into())),
        Written(how) => Some(Meant::Written(how)),
    })
}

/// The one of these names that is this one but for its case, a slip, or how much of it is there.
fn closest<'n>(name: &str, names: &'n [String]) -> Option<&'n String> {
    let wide = |t: &str| t.encode_utf16().collect::<Vec<u16>>();
    let near = |n: &&String| misspells(name, n) || edit_distance(&wide(name), &wide(n)) <= name.len() / 4;
    let mut longer = names.iter().filter(|n| name.len() >= 3 && n.starts_with(name));
    let one = longer.next().filter(|_| longer.next().is_none());
    let shorter = || names.iter().filter(|n| n.len() >= 3 && name.starts_with(n.as_str())).max_by_key(|n| n.len());
    names.iter().find(|n| plain(n) == plain(name)).or_else(|| names.iter().find(near)).or(one).or_else(shorter)
}

/// Everything that a module has, in one line.
pub(crate) fn what_it_has(module: &str, inside: &[String]) -> String {
    const MOST: usize = 60;
    let more = match inside.len().saturating_sub(MOST) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("`{module}` has {}{more}", inside[..inside.len().min(MOST)].join(", "))
}
