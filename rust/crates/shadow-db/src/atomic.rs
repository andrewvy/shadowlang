//! Transactions on the tables: one for each table operation, or one for all of a `Table.atomic`.
//!
//! Every transaction that writes is isolated, not only those of `Table.atomic`: the database can
//! promise them that they went in as if one after the other only if all of them take part. When
//! another gets in the way of one, it runs again from its start: the engine does that for a
//! single operation, and the runtime for a `Table.atomic` (shadow_runtime::atomic). A read on its
//! own needs none of that; reads that have to fit together go in one `Table.atomic`.
//!
//! What a transaction writes, and its start, wait for what it reads next or for its end, and go
//! to the database along with that: each read is one round trip, and so is the commit.

use crate::driver::{Answer, Conflict, Lock, Stmt};
use crate::engine::{Conn, Found, Read, SqlTables, run, strs, txt};
use shadow_core::ast::TableDef;
use shadow_runtime::atomic::{CONFLICT, GAVE_UP, TABLE_MADE, TRIES, Transaction};
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{Error, READ_OPS, is_jobs_table, rt_error};
use shadow_runtime::rules::BROKEN;
use shadow_runtime::value::{Value, value_equals};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as Turns, OwnedMutexGuard};

type Turn = Arc<Turns<()>>;

/// Where transactions of this server wait for each other, so that they don't get in each other's
/// way in the database.
pub(crate) struct Queues {
    /// Those that write one row and depend on no other, by its key's hash.
    rows: Vec<Turn>,
    /// All that run again.
    again: Turn,
}

impl Default for Queues {
    fn default() -> Queues {
        Queues { rows: (0..1024).map(|_| Turn::default()).collect(), again: Turn::default() }
    }
}

impl Queues {
    /// Wait for those before this one that write the same row (table and key).
    fn row(&self, row: Option<[&Value; 2]>) -> Option<OwnedMutexGuard<()>> {
        let Some([Value::Fn(t), key]) = row else { return None };
        let mut h = DefaultHasher::new();
        (&t.h, key.as_int(), key.as_str()).hash(&mut h);
        let turn = self.rows[h.finish() as usize % self.rows.len()].clone();
        Some(turn.clone().try_lock_owned().unwrap_or_else(|_| co_await(turn.lock_owned())))
    }

    /// Wait for a turn to run again, but not for long: who has it may be slow, and is only one
    /// of those that can get in the way. When that keeps happening, it may be another server that
    /// goes at the same pace: a random wait before breaks the step.
    fn again(&self, tries: u32) -> Option<OwnedMutexGuard<()>> {
        if tries == 0 {
            return None;
        }
        let most = if tries < 3 { 1 } else { 5_000 << (tries - 3).min(5) };
        let some = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| u64::from(t.subsec_nanos())) % most;
        let turn = self.again.clone();
        co_await(async move {
            tokio::time::sleep(Duration::from_micros(some)).await;
            tokio::time::timeout(Duration::from_millis(500), turn.lock_owned()).await.ok()
        })
    }
}

/// One change of a `Db.write`: its table (None: a job queued with the rows), key, what must be
/// there first and what to leave.
struct Change {
    table: Option<Arc<Table>>,
    key: Value,
    expect: Value,
    then: Value,
}

/// A table of the program, and how the database holds it.
struct Table {
    def: Arc<TableDef>,
    found: Found,
}

/// A transaction. One let go of before it is committed is taken back.
pub(crate) struct Tx<T: Deref<Target = SqlTables>> {
    tables: T,
    /// None once it has ended.
    c: Option<Conn>,
    /// The tables it has used, by definition: a migration waits for it, so they stay as they are.
    known: HashMap<String, Arc<Table>>,
    /// The table, key and row of the last operation, if it was a `Table.get`.
    seen: Option<(Arc<Table>, Value, Value)>,
    _turns: [Option<OwnedMutexGuard<()>>; 2],
}

impl<T: Deref<Target = SqlTables>> Tx<T> {
    /// Start one that ran `tries` times before, and another got in its way each time. `only` says
    /// that it is for one operation. `row` is the only one it depends on, if it writes just that one.
    pub(crate) fn begin(tables: T, isolated: bool, only: bool, tries: u32, row: Option<[&Value; 2]>) -> Result<Tx<T>, Error> {
        let _turns = [tables.queues.row(row), tables.queues.again(tries)];
        let mut c = if isolated { tables.conn()? } else { tables.reader()? };
        c.later(Stmt::Begin { lock: Lock::Shared, isolated })?;
        c.only = only;
        Ok(Tx { tables, c: Some(c), known: HashMap::new(), seen: None, _turns })
    }

    fn conn(c: &mut Option<Conn>) -> Result<&mut Conn, Error> {
        c.as_mut().ok_or_else(|| rt_error("runtime", "this transaction has ended"))
    }

    /// The table as the database holds it. One it doesn't have yet is made, which takes a
    /// transaction of its own: this one ends, to run again.
    fn table(&mut self, t: &Value) -> Result<Arc<Table>, Error> {
        let (def, h, tag) = self.tables.def(t)?;
        if let Some(t) = self.known.get(&h) {
            return Ok(t.clone());
        }
        let c = Self::conn(&mut self.c)?;
        let found = if let Some((held, same)) = self.tables.known(&def.name, &tag) {
            // The database says whether that is still so along with what is asked of it next.
            c.later(same)?;
            (held, vec![])
        } else if let Some(held) = self.tables.held(c, &def.name)? {
            self.tables.found(c, &def, &tag, held)?
        } else {
            self.take_back();
            let mut c = self.tables.conn()?;
            let made = self.tables.make(&mut c, &[(&def, &h)])?;
            // Telling the store takes a connection, and SQLite may have only this one.
            drop(c);
            if made {
                self.tables.publish();
            }
            return Err(rt_error(TABLE_MADE, format!("table {} was only now made", def.name)));
        };
        let t = Arc::new(Table { found, def });
        self.known.insert(h, t.clone());
        Ok(t)
    }

    /// An error as code gets it. If a write broke a rule, the database says only what it keeps that
    /// with: a write of this operation, or one before it that waited.
    fn error(&self, e: Error) -> Error {
        match e.detail.get("by").and_then(|by| by.as_str()).filter(|_| e.code == BROKEN) {
            Some(by) => self.tables.broken(by, e.detail.contains_key("deleted")),
            None => e,
        }
    }

    pub(crate) fn perform(&mut self, op: &str, args: &[Value]) -> Result<Value, Error> {
        self.operate(op, args).map_err(|e| self.error(e))
    }

    fn operate(&mut self, op: &str, args: &[Value]) -> Result<Value, Error> {
        let arg = |i: usize| args.get(i).unwrap_or(&Value::Unit);
        let seen = self.seen.take();
        if op == "Table.write" {
            return Ok(Value::Bool(self.write_all(arg(0))?));
        }
        let t = self.table(arg(0))?;
        let c = Self::conn(&mut self.c)?;
        match op {
            "Table.put" => self.tables.put(c, &t.found, arg(1), arg(2)).map(|_| Value::Unit),
            "Table.delete" => self.tables.delete(c, &t.found, arg(1)).map(|_| Value::Unit),
            "Table.insert" => self.tables.insert(c, &t.found, arg(1), arg(2)).map(Value::Bool),
            "Table.swap" => {
                let row = match seen {
                    Some((of, key, row)) if Arc::ptr_eq(&of, &t) && value_equals(&key, arg(1)) => row,
                    _ => self.tables.get(&t.found, arg(1))?.run(c)?,
                };
                let same = value_equals(&row, arg(2));
                if same {
                    self.tables.leave(c, &t.found, arg(1), arg(3))?;
                }
                Ok(Value::Bool(same))
            }
            _ => {
                let got = self.tables.read(op, args, &t.def, &t.found)?.run(c)?;
                if op == "Table.get" {
                    self.seen = Some((t, arg(1).clone(), got.clone()));
                }
                Ok(got)
            }
        }
    }

    /// `Db.write`: every change of the batch, or none (and false) if a row is not what its change
    /// expects. All are compared before any is made, as in the tables a test uses.
    fn write_all(&mut self, changes: &Value) -> Result<bool, Error> {
        let mut list = vec![];
        for c in changes.as_list().unwrap_or_default() {
            let part = |i: usize| c.as_list().and_then(|l| l.get(i)).cloned().unwrap_or_default();
            let table = if is_jobs_table(&part(0)) { None } else { Some(self.table(&part(0))?) };
            list.push(Change { table, key: part(1), expect: part(2), then: part(3) });
        }
        let c = Self::conn(&mut self.c)?;
        let (mut reads, mut expected) = (vec![], vec![]);
        for ch in list.iter().filter(|ch| !matches!(ch.expect, Value::Unit)) {
            let Some(t) = &ch.table else { continue };
            reads.push(self.tables.get(&t.found, &ch.key)?);
            expected.push(&ch.expect);
        }
        if Read::run_all(reads, c)?.iter().zip(expected).any(|(is, expected)| !value_equals(is, expected)) {
            return Ok(false);
        }
        for ch in &list {
            match &ch.table {
                Some(t) => self.tables.leave(c, &t.found, &ch.key, &ch.then)?,
                None => queue(c, &ch.key, &ch.then)?,
            }
        }
        Ok(true)
    }

    pub(crate) fn commit(mut self) -> Result<(), Error> {
        let c = Self::conn(&mut self.c)?;
        let r = if c.over { Ok(Answer::default()) } else { run(c, Stmt::Commit) };
        if r.is_err() {
            self.take_back();
        }
        r.map(|_| self.c = None).map_err(|e| self.error(e))
    }

    /// Take it back and keep the connection for the next one. (Dropped, it would be closed.)
    pub(crate) fn take_back(&mut self) {
        if let Some(mut c) = self.c.take() {
            c.rollback();
        }
    }
}

/// A job that a transaction queued goes in with its rows (see `SqlTables::queued_jobs`).
fn queue(c: &mut Conn, id: &Value, job: &Value) -> Result<(), Error> {
    let text = |v: Option<&Value>| txt(v.and_then(Value::as_str).unwrap_or_default());
    let Value::Ctor(some) = job else { return Ok(()) };
    c.later(Stmt::Insert {
        table: "_shadow_jobs".into(),
        columns: strs(&["id", "job"]),
        values: vec![text(Some(id)), text(some.a.first())],
        key: strs(&["id"]),
        conflict: Conflict::Update,
    })
}

impl Transaction for Tx<Arc<SqlTables>> {
    fn perform(&mut self, op: &str, args: &[Value]) -> Result<Value, Error> {
        Tx::perform(self, op, args)
    }
    fn save(&mut self, part: usize) -> Result<(), Error> {
        Self::conn(&mut self.c)?.later(Stmt::Save(part)).map_err(|e| self.error(e))
    }
    fn end(&mut self, part: usize, undo: bool) -> Result<(), Error> {
        self.seen = None;
        if undo {
            // What failed in it may have kept the database from saying that these are still so.
            self.known.clear();
        }
        Self::conn(&mut self.c)?.later(if undo { Stmt::Undo(part) } else { Stmt::Keep(part) }).map_err(|e| self.error(e))
    }
    fn settle(&mut self) -> Result<(), Error> {
        let c = Self::conn(&mut self.c)?;
        if c.waiting().iter().any(|s| self.tables.may_refuse(s)) { c.ask(vec![]).map(|_| ()).map_err(|e| self.error(e)) } else { Ok(()) }
    }
    fn commit(self: Box<Self>) -> Result<(), Error> {
        Tx::commit(*self)
    }
    fn rollback(mut self: Box<Self>) {
        self.take_back();
    }
}

impl SqlTables {
    /// A table operation in a transaction of its own.
    pub fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        let reads = READ_OPS.contains(&op);
        if reads && let Some(v) = self.read_at_once(op, args)? {
            return Ok(v);
        }
        let row = match (op, args) {
            ("Table.put" | "Table.insert" | "Table.delete", [t, k, ..]) => Some([t, k]),
            _ => None,
        };
        let mut tries = 0;
        loop {
            let r = Tx::begin(self, !reads, true, tries, row).and_then(|mut tx| match tx.perform(op, args) {
                Ok(v) => tx.commit().map(|_| v),
                Err(e) => {
                    tx.take_back();
                    Err(e)
                }
            });
            match r {
                Err(e) if e.code == TABLE_MADE => {}
                Err(e) if e.code == CONFLICT => {
                    tries += 1;
                    if tries == TRIES {
                        return Err(rt_error(GAVE_UP, format!("{op} gave up: others kept changing what it reads and writes ({TRIES} tries)")));
                    }
                }
                r => return r,
            }
        }
    }
}
