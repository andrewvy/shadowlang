//! Statements as SQL text, for a driver written in Rust (the bundled SQLite driver). Every
//! value is a bound parameter; names are quoted. A driver written in Shadowlang has its own
//! writer (the Postgres one is in `shadowlang/postgres`).

use crate::driver::{Cmp, Conflict, Dialect, Expr, Kind, Order, Place, SqlValue, Stmt, quote};

/// One statement's SQL, as the database runs it: text and its parameters.
pub type Sql = (String, Vec<SqlValue>);

struct W<'a> {
    d: &'a Dialect,
    params: Vec<SqlValue>,
}

impl W<'_> {
    fn param(&mut self, v: &SqlValue) -> String {
        self.params.push(v.clone());
        (self.d.param)(self.params.len())
    }

    fn col(&self, c: &Place, kind: Kind) -> String {
        let order = match kind {
            Kind::Text => self.d.text_order,
            Kind::Dec => self.d.dec_order,
            _ => "",
        };
        format!("{}{order}", at(c))
    }

    fn expr(&mut self, e: &Expr) -> String {
        match e {
            Expr::True => "1 = 1".into(),
            Expr::False => "1 = 0".into(),
            Expr::Cmp { col, kind, op, value } => {
                let sym = match op {
                    Cmp::Eq => "=",
                    Cmp::Ne => "<>",
                    Cmp::Lt => "<",
                    Cmp::Le => "<=",
                    Cmp::Gt => ">",
                    Cmp::Ge => ">=",
                };
                let p = self.param(value);
                format!("{} {sym} {p}", self.col(col, *kind))
            }
            Expr::IsNull(c) => format!("{} IS NULL", at(c)),
            Expr::NotNull(c) => format!("{} IS NOT NULL", at(c)),
            Expr::In { col, values, .. } if values.is_empty() => {
                let _ = col;
                "1 = 0".into()
            }
            Expr::In { col, kind, values } => {
                let ps: Vec<String> = values.iter().map(|v| self.param(v)).collect();
                format!("{} IN ({})", self.col(col, *kind), ps.join(", "))
            }
            Expr::Contains { col, text } => {
                let p = self.param(&SqlValue::Text(text.clone()));
                format!("{}({}, {p}) > 0", self.d.find_text, at(col))
            }
            Expr::ContainsIgnoreCase { col, text } => {
                let p = self.param(&SqlValue::Text(text.clone()));
                let (find, lower) = (self.d.find_text, self.d.lower_text);
                format!("{find}({lower}({}), {lower}({p})) > 0", at(col))
            }
            Expr::And(xs) if xs.is_empty() => "1 = 1".into(),
            Expr::Or(xs) if xs.is_empty() => "1 = 0".into(),
            Expr::And(xs) => format!("({})", xs.iter().map(|x| self.expr(x)).collect::<Vec<_>>().join(" AND ")),
            Expr::Or(xs) => format!("({})", xs.iter().map(|x| self.expr(x)).collect::<Vec<_>>().join(" OR ")),
            Expr::Not(x) => format!("(NOT {})", self.expr(x)),
        }
    }

    fn order(&mut self, o: &Order) -> String {
        let how = match (o.desc, o.nullable) {
            (false, false) => "ASC",
            (false, true) => "ASC NULLS FIRST",
            (true, false) => "DESC",
            (true, true) => "DESC NULLS LAST",
        };
        if o.ranks.is_empty() {
            return format!("{} {how}", self.col(&o.col, o.kind));
        }
        let ranks: Vec<String> = o.ranks.iter().map(|(v, rank)| format!("WHEN {} THEN {rank}", self.param(v))).collect();
        format!("CASE {} {} END {how}", at(&o.col), ranks.join(" "))
    }
}

/// A column, or `("address" ->> '$."city"')` for a value inside it.
fn at(p: &Place) -> String {
    if p.path.is_empty() {
        return quote(&p.col);
    }
    let path: String = p.path.iter().map(|n| format!(".{}", quote(n))).collect();
    format!("({} ->> '${}')", quote(&p.col), path.replace('\'', "''"))
}

fn names(cols: &[String]) -> String {
    cols.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", ")
}

/// The row of `_shadow_meta` that is there between a [`Stmt::HoldReferences`] and its end.
const HELD: &str = "deleting";

/// What keeps a reference on an insert, an update and a delete. Each fails with its own name.
fn trigger_names(reference: &str) -> [String; 3] {
    ["", "_update", "_delete"].map(|on| format!("{reference}{on}"))
}

/// A reference as triggers. SQLite can't add a foreign key to a table that is there, and its error
/// would not say which one it is.
fn triggers(name: &str, [table, column]: [&str; 2], [to, key]: [&str; 2]) -> [String; 3] {
    let [insert, update, delete] = trigger_names(name);
    let (table, column, to, key) = (quote(table), quote(column), quote(to), quote(key));
    let missing = format!("NEW.{column} IS NOT NULL AND NOT EXISTS (SELECT 1 FROM {to} AS b WHERE b.{key} = NEW.{column})");
    let left = format!("EXISTS (SELECT 1 FROM {table} AS a WHERE a.{column} = OLD.{key})");
    let trigger = |name: &str, on: String, when: String| {
        let says = name.replace('\'', "''");
        format!("CREATE TRIGGER {} AFTER {on} FOR EACH ROW WHEN {when} BEGIN SELECT RAISE(ABORT, '{says}'); END", quote(name))
    };
    [
        trigger(&insert, format!("INSERT ON {table}"), missing.clone()),
        trigger(&update, format!("UPDATE OF {column} ON {table}"), format!("NEW.{column} IS NOT OLD.{column} AND {missing}")),
        trigger(&delete, format!("DELETE ON {to}"), format!("{left} AND NOT EXISTS (SELECT 1 FROM \"_shadow_meta\" WHERE \"k\" = '{HELD}')")),
    ]
}

/// The SQL for a statement: usually one, more for a transaction that takes a lock or for many rows.
pub fn render(d: &Dialect, s: &Stmt) -> Vec<Sql> {
    let one = |t: String| vec![(t, vec![])];
    let mut w = W { d, params: vec![] };
    let text = match s {
        Stmt::Begin { lock, isolated } => return (d.begin)(*lock, *isolated).iter().map(|t| (t.to_string(), vec![])).collect(),
        Stmt::Commit => return one("COMMIT".into()),
        Stmt::Rollback => return one("ROLLBACK".into()),
        Stmt::Save(n) => return one(format!("SAVEPOINT part{n}")),
        Stmt::Undo(n) => return [format!("ROLLBACK TO part{n}"), format!("RELEASE part{n}")].map(|t| (t, vec![])).into(),
        Stmt::Keep(n) => return one(format!("RELEASE part{n}")),
        Stmt::Create { table, columns, key, if_missing } => {
            let inline = key.len() == 1;
            let mut cols = vec![];
            for c in columns {
                let q = quote(&c.name);
                if inline && key[0] == c.name {
                    cols.push(format!("{q} {} PRIMARY KEY NOT NULL", (d.type_of)(c.kind)));
                    continue;
                }
                let check = (d.check)(c.kind, &q).map(|c| format!(" CHECK ({c})")).unwrap_or_default();
                cols.push(format!("{q} {}{}{check}", (d.type_of)(c.kind), if c.nullable { "" } else { " NOT NULL" }));
            }
            if key.len() > 1 {
                cols.push(format!("PRIMARY KEY ({})", names(key)));
            }
            let ine = if *if_missing { "IF NOT EXISTS " } else { "" };
            return one(format!("CREATE TABLE {ine}{} (\n  {}\n){}", quote(table), cols.join(",\n  "), d.table_suffix));
        }
        Stmt::Drop { table, if_exists } => return one(format!("DROP TABLE {}{}", if *if_exists { "IF EXISTS " } else { "" }, quote(table))),
        Stmt::Rename { from, to } => return one(format!("ALTER TABLE {} RENAME TO {}", quote(from), quote(to))),
        Stmt::CreateIndex { name, table, columns, unique } => {
            let cols: Vec<String> = columns.iter().map(|o| format!("{}{}", w.col(&o.col, o.kind), if o.desc { " DESC" } else { "" })).collect();
            let kind = if *unique { "UNIQUE INDEX" } else { "INDEX" };
            return one(format!("CREATE {kind} {} ON {} ({})", quote(name), quote(table), cols.join(", ")));
        }
        Stmt::DropIndex { name } => return one(format!("DROP INDEX {}", quote(name))),
        Stmt::Indexes { .. } => return one(d.indexes.into()),
        Stmt::CreateReference { name, table, column, to, key, .. } => return triggers(name, [table, column], [to, key]).into_iter().flat_map(one).collect(),
        Stmt::DropReference { name, .. } => {
            return trigger_names(name).into_iter().flat_map(|n| one(format!("DROP TRIGGER IF EXISTS {}", quote(&n)))).collect();
        }
        Stmt::CountMissing { table, column, to, key } => {
            let there = format!("SELECT 1 FROM {} AS b WHERE b.{} = a.{}", quote(to), quote(key), quote(column));
            return one(format!("SELECT COUNT(*) AS n FROM {} AS a WHERE a.{} IS NOT NULL AND NOT EXISTS ({there})", quote(table), quote(column)));
        }
        Stmt::HoldReferences => return one(format!("INSERT OR IGNORE INTO \"_shadow_meta\" (\"k\", \"v\") VALUES ('{HELD}', '')")),
        Stmt::CheckReferences => return one(format!("DELETE FROM \"_shadow_meta\" WHERE \"k\" = '{HELD}'")),
        Stmt::CountAlike { table, columns } => {
            let by: Vec<String> = columns.iter().map(|o| w.col(&o.col, o.kind)).collect();
            let some: Vec<String> = columns.iter().map(|o| format!("{} IS NOT NULL", at(&o.col))).collect();
            let alike = format!("SELECT COUNT(*) AS c FROM {} WHERE {} GROUP BY {} HAVING COUNT(*) > 1", quote(table), some.join(" AND "), by.join(", "));
            return one(format!("SELECT COALESCE(SUM(c), 0) AS n FROM ({alike}) AS alike"));
        }
        Stmt::Select { table, columns, cond, order, limit, offset } => {
            let wher = w.expr(cond);
            let mut t = format!("SELECT {} FROM {} WHERE {wher}", names(columns), quote(table));
            if !order.is_empty() {
                let by: Vec<String> = order.iter().map(|o| w.order(o)).collect();
                t.push_str(&format!(" ORDER BY {}", by.join(", ")));
            }
            if limit.is_some() || *offset > 0 {
                let lim = match limit {
                    Some(n) => w.param(&SqlValue::Int(*n)),
                    None => d.no_limit.to_string(),
                };
                let off = w.param(&SqlValue::Int(*offset));
                t.push_str(&format!(" LIMIT {lim} OFFSET {off}"));
            }
            t
        }
        Stmt::Count { table, cond } => {
            let wher = w.expr(cond);
            format!("SELECT COUNT(*) AS n FROM {} WHERE {wher}", quote(table))
        }
        Stmt::Insert { table, columns, values, key, conflict } => {
            let ps: Vec<String> = values.iter().map(|v| w.param(v)).collect();
            let mut t = format!("INSERT INTO {} ({}) VALUES ({})", quote(table), names(columns), ps.join(", "));
            let target = if key.is_empty() { String::new() } else { format!(" ({})", names(key)) };
            let set: Vec<String> = columns.iter().filter(|c| !key.contains(c)).map(|c| format!("{} = excluded.{}", quote(c), quote(c))).collect();
            match conflict {
                Conflict::Fail => {}
                Conflict::Update if !set.is_empty() => t.push_str(&format!(" ON CONFLICT{target} DO UPDATE SET {}", set.join(", "))),
                Conflict::Ignore | Conflict::Update => t.push_str(&format!(" ON CONFLICT{target} DO NOTHING")),
            }
            t
        }
        Stmt::InsertMany { table, columns, rows } => {
            let cols: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
            let ps: Vec<String> = (1..=cols.len()).map(d.param).collect();
            let t = format!("INSERT INTO {} ({}) VALUES ({})", quote(table), names(&cols), ps.join(", "));
            return rows.iter().map(|r| (t.clone(), r.clone())).collect();
        }
        Stmt::Delete { table, cond } => {
            let wher = w.expr(cond);
            format!("DELETE FROM {} WHERE {wher}", quote(table))
        }
        Stmt::Clear { table, column, cond } => {
            let wher = w.expr(cond);
            format!("UPDATE {} SET {} = NULL WHERE {wher}", quote(table), quote(column))
        }
        // The driver fails if this finds no row.
        Stmt::Expect { table, cond } => {
            let wher = w.expr(cond);
            format!("SELECT 1 FROM {} WHERE {wher}", quote(table))
        }
    };
    vec![(text, w.params)]
}
