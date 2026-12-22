//! Transactions on the tables: one for each table operation, or one for all of a `Table.atomic`.
//!
//! Every transaction that writes is isolated, not only those of `Table.atomic`: the database can
//! promise them that they went in as if one after the other only if all of them take part. When
//! another gets in the way of one, it runs again from its start: the engine does that for a
//! single operation, and the runtime for a `Table.atomic` (shadow_runtime::atomic). A read on its
//! own needs none of that; reads that have to fit together go in one `Table.atomic`.

use crate::driver::{Conflict, Lock, Stmt};
use crate::engine::{Conn, Found, SqlTables, run, strs, txt};
use shadow_core::ast::TableDef;
use shadow_runtime::atomic::{CONFLICT, TABLE_MADE, TRIES, Transaction};
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{Error, READ_OPS, is_jobs_table, rt_error};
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
    def: TableDef,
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
    /// Start one that ran `tries` times before, and another got in its way each time. `row` is
    /// the only one it depends on, if it writes just that one.
    pub(crate) fn begin(tables: T, isolated: bool, tries: u32, row: Option<[&Value; 2]>) -> Result<Tx<T>, Error> {
        let _turns = [tables.queues.row(row), tables.queues.again(tries)];
        let mut c = tables.conn()?;
        run(&mut c, Stmt::Begin { lock: Lock::Shared, isolated })?;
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
        let Some(held) = self.tables.held(c, &def.name)? else {
            run(c, Stmt::Rollback)?;
            let made = self.tables.make(c, &def, &h)?;
            // Telling the store takes a connection, and SQLite has only this one.
            self.c = None;
            if made {
                self.tables.publish();
            }
            return Err(rt_error(TABLE_MADE, format!("table {} was only now made", def.name)));
        };
        let t = Arc::new(Table { found: self.tables.found(c, &def, &tag, held)?, def });
        self.known.insert(h, t.clone());
        Ok(t)
    }

    pub(crate) fn perform(&mut self, op: &str, args: &[Value]) -> Result<Value, Error> {
        let arg = |i: usize| args.get(i).unwrap_or(&Value::Unit);
        let seen = self.seen.take();
        if op == "Table.write" {
            return Ok(Value::Bool(self.write_all(arg(0))?));
        }
        let t = self.table(arg(0))?;
        let c = Self::conn(&mut self.c)?;
        match op {
            "Table.get" => {
                let row = self.tables.row(c, &t.found, arg(1))?;
                self.seen = Some((t, arg(1).clone(), row.clone()));
                Ok(row)
            }
            "Table.swap" => {
                let row = match seen {
                    Some((of, key, row)) if Arc::ptr_eq(&of, &t) && value_equals(&key, arg(1)) => row,
                    _ => self.tables.row(c, &t.found, arg(1))?,
                };
                let same = value_equals(&row, arg(2));
                if same {
                    self.tables.leave(c, &t.found, arg(1), arg(3))?;
                }
                Ok(Value::Bool(same))
            }
            _ => self.tables.perform_in(c, op, args, &t.def, &t.found),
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
        for ch in list.iter().filter(|ch| !matches!(ch.expect, Value::Unit)) {
            let Some(Table { found, .. }) = ch.table.as_deref() else { continue };
            if !value_equals(&self.tables.row(c, found, &ch.key)?, &ch.expect) {
                return Ok(false);
            }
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
        run(Self::conn(&mut self.c)?, Stmt::Commit).map(|_| self.c = None)
    }

    /// Take it back and keep the connection for the next one. (Dropped, it would be closed.)
    pub(crate) fn rollback(mut self) {
        if let Some(mut c) = self.c.take() {
            let _ = c.run(&Stmt::Rollback);
        }
    }
}

/// A job that a transaction queued goes in with its rows (see `SqlTables::queued_jobs`).
fn queue(c: &mut Conn, id: &Value, job: &Value) -> Result<(), Error> {
    let text = |v: Option<&Value>| txt(v.and_then(Value::as_str).unwrap_or_default());
    let Value::Ctor(some) = job else { return Ok(()) };
    let s = Stmt::Insert {
        table: "_shadow_jobs".into(),
        columns: strs(&["id", "job"]),
        values: vec![text(Some(id)), text(some.a.first())],
        key: strs(&["id"]),
        conflict: Conflict::Update,
    };
    run(c, s).map(|_| ())
}

impl Transaction for Tx<Arc<SqlTables>> {
    fn perform(&mut self, op: &str, args: &[Value]) -> Result<Value, Error> {
        Tx::perform(self, op, args)
    }
    fn save(&mut self) -> Result<(), Error> {
        run(Self::conn(&mut self.c)?, Stmt::Save).map(|_| ())
    }
    fn end(&mut self, undo: bool) -> Result<(), Error> {
        self.seen = None;
        run(Self::conn(&mut self.c)?, if undo { Stmt::Undo } else { Stmt::Keep }).map(|_| ())
    }
    fn commit(self: Box<Self>) -> Result<(), Error> {
        Tx::commit(*self)
    }
    fn rollback(self: Box<Self>) {
        Tx::rollback(*self);
    }
}

impl SqlTables {
    /// A table operation in a transaction of its own.
    pub fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        let row = match (op, args) {
            ("Table.put" | "Table.insert" | "Table.delete", [t, k, ..]) => Some([t, k]),
            _ => None,
        };
        let mut tries = 0;
        loop {
            let r = Tx::begin(self, !READ_OPS.contains(&op), tries, row).and_then(|mut tx| match tx.perform(op, args) {
                Ok(v) => tx.commit().map(|_| v),
                Err(e) => {
                    tx.rollback();
                    Err(e)
                }
            });
            match r {
                Err(e) if e.code == TABLE_MADE => {}
                Err(e) if e.code == CONFLICT => {
                    tries += 1;
                    if tries == TRIES {
                        return Err(rt_error("conflict", format!("{op} gave up: others kept changing what it reads and writes ({TRIES} tries)")));
                    }
                }
                r => return r,
            }
        }
    }
}
