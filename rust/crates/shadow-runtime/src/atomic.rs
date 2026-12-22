//! `Table.atomic(f)`: what `f` does to tables goes in together or not at all, as if nothing else
//! had run meanwhile. `Table.update` runs in one too, of its one row.
//!
//! The environment's handler opens a transaction of its database ([`Transaction`]) at the first
//! table operation of `f`, and every one goes to it until `f` ends: also those of `Task`
//! branches `f` starts, and those a handler around it performs. When another transaction gets in
//! the way the database says so ([`CONFLICT`]): all `f` did is taken back, down to the state of
//! the handlers around it, and it runs again.
//!
//! Jobs `f` queues and events it publishes go out once the transaction is in. What could not be
//! taken back is refused ([`reaches_outside`]).
//!
//! A `Table.atomic` inside another is part of it: if it fails, only its own part is taken back.
//!
//! In a workflow (durable.rs) one journal entry holds the answers of all of `f`'s effects,
//! written once the transaction is in. When the workflow runs again, `f` runs on those.

use crate::co::co_await;
use crate::durable::{Entry, Journal, MAX_RESULT};
use crate::eval::{Ctl, EffectEvent, Error, JOBS_TABLE, R, READ_OPS, Runtime, Wait, fail, job_entry};
use crate::value::*;
use shadow_lang::core::effect_of_op;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as Turns, OwnedMutexGuard};

/// The error code of a table operation (or of the commit) when another transaction got in the
/// way of its own, which has to run again from its start.
pub const CONFLICT: &str = "txConflict";
/// The same, because a table it uses was only now made, or another server has changed it. This
/// doesn't count as a try.
pub const TABLE_MADE: &str = "tableMade";
/// How often a transaction runs before `Table.atomic` gives up.
pub const TRIES: u32 = 20;
/// How often `Table.update` reads its row again where it has no transaction of its own.
const SWAPS: u32 = 100;
/// How often one runs again for tables made only now (each time makes at least one).
const MOST_MADE: u32 = 1000;

/// A transaction on the environment's tables (`EffectHandler::begin`). Dropping it takes back
/// all that was done in it, as `rollback` does.
pub trait Transaction: Send {
    /// A table operation, as `EffectHandler::perform` runs it outside a transaction.
    fn perform(&mut self, op: &str, args: &[Value]) -> Result<Value, Error>;
    /// Start a part that can be taken back on its own. Parts nest.
    fn save(&mut self) -> Result<(), Error>;
    /// End the part started last, taking back what was done in it if `undo`.
    fn end(&mut self, undo: bool) -> Result<(), Error>;
    fn commit(self: Box<Self>) -> Result<(), Error>;
    /// Take everything back where that may wait (dropping it may not).
    fn rollback(self: Box<Self>) {}
}

/// Whether an effect reaches outside the tables' database, so that a transaction, which may run
/// again or not go in at all, can't take it back.
fn reaches_outside(op: &str) -> bool {
    matches!(op, "Db.put" | "Db.delete" | "Files.save" | "Files.receive")
        || matches!(effect_of_op(op).as_str(), "Http" | "Net" | "Objects" | "CodeStore" | "Workflows" | "Durable" | "Derive" | "Stream" | "Receive")
}

/// One `Table.atomic` while its function runs.
pub(crate) struct Atomic {
    /// Its transaction. The branches of its function take turns.
    place: Arc<Turns<Place>>,
    whole: Rc<Whole>,
    later: RefCell<Vec<Later>>,
    /// The effects performed in it, for the run's log once it ends.
    events: RefCell<Vec<EffectEvent>>,
}

/// What runs in a transaction, as often as it takes.
type Body<'a> = &'a dyn Fn() -> R<Value>;

/// What a `Table.atomic` shares with those inside it.
struct Whole {
    /// The first error of its transaction, which then can't go in.
    broken: RefCell<Option<Error>>,
    /// In a workflow: the answers of its effects.
    record: Option<Arc<Record>>,
    tries: u32,
    /// Of a `Table.update`: its table and key.
    row: Option<[Value; 2]>,
}

enum Place {
    /// The outermost: the transaction, opened by its first operation.
    Outermost(Option<Box<dyn Transaction>>),
    /// Inside another: that one's place, and whether this one's part has started.
    Inside(OwnedMutexGuard<Place>, bool),
}

/// A job or an event that waits until the transaction is in.
struct Later {
    /// A job's id. Queued again with the same key, it replaces the one before.
    id: Option<String>,
    op: String,
    args: Vec<Value>,
    /// The job went into the tables' database with the transaction: there is only the log left.
    done: bool,
}

/// The answers of a transaction's effects in a workflow: a journal of its own.
pub(crate) struct Record {
    run: Arc<dyn Journal>,
    entries: Mutex<BTreeMap<String, Entry>>,
    /// The transaction is in, and its function runs again on these.
    done: bool,
}

impl Journal for Record {
    fn run(&self) -> &str {
        self.run.run()
    }
    fn attempt(&self) -> u32 {
        self.run.attempt()
    }
    fn get(&self, pos: &str) -> Option<Entry> {
        self.entries.lock().unwrap().get(pos).cloned()
    }
    fn put(&self, pos: &str, e: Entry, _replace: bool) -> Result<Entry, Error> {
        self.entries.lock().unwrap().insert(pos.to_string(), e.clone());
        Ok(e)
    }
    fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
    fn next_index(&self, signal: &str) -> u32 {
        self.run.next_index(signal)
    }
    fn signal(&self, signal: &str, index: u32) -> Result<Option<serde_json::Value>, Error> {
        self.run.signal(signal, index)
    }
    fn now(&self) -> i64 {
        self.run.now()
    }
    fn complete(&self) -> bool {
        self.done
    }
}

impl Place {
    /// The transaction, opened if it isn't yet, with the part of whoever asks started.
    fn open(&mut self, rt: &Runtime, whole: &Whole) -> Result<&mut Box<dyn Transaction>, Error> {
        match self {
            Place::Outermost(Some(t)) => Ok(t),
            Place::Outermost(none) => {
                let row = whole.row.as_ref().map(|[t, k]| [t, k]);
                Ok(none.insert(rt.handler().clone().begin(whole.tries, row)?))
            }
            Place::Inside(outer, started) => {
                let t = outer.open(rt, whole)?;
                if !*started {
                    t.save()?;
                    *started = true;
                }
                Ok(t)
            }
        }
    }
}

impl Atomic {
    fn new(place: Place, whole: Rc<Whole>) -> Rc<Atomic> {
        Rc::new(Atomic { place: Arc::new(Turns::new(place)), whole, later: RefCell::default(), events: RefCell::default() })
    }

    fn outermost(record: Option<Arc<Record>>, tries: u32, row: Option<[Value; 2]>) -> Rc<Atomic> {
        Atomic::new(Place::Outermost(None), Rc::new(Whole { broken: RefCell::default(), record, tries, row }))
    }

    /// In a workflow: where its effects are answered from and recorded.
    pub(crate) fn journal(&self) -> Option<Arc<dyn Journal>> {
        self.whole.record.clone().map(|r| r as Arc<dyn Journal>)
    }

    pub(crate) fn event(&self, e: EffectEvent) {
        self.events.borrow_mut().push(e);
    }

    /// Wait for a turn at its transaction.
    fn turn(&self) -> OwnedMutexGuard<Place> {
        let p = self.place.clone();
        p.clone().try_lock_owned().unwrap_or_else(|_| co_await(async move { p.lock_owned().await }))
    }

    /// A table operation in its transaction.
    pub(crate) fn perform(&self, rt: &Runtime, op: &str, args: &[Value]) -> Result<Value, Error> {
        let mut place = self.turn();
        self.sound()?;
        let r = place.open(rt, &self.whole).and_then(|t| t.perform(op, args));
        r.map_err(|e| self.breaks(e))
    }

    /// An operation failed with `e`: the transaction can't go in.
    fn breaks(&self, e: Error) -> Error {
        self.whole.broken.borrow_mut().get_or_insert(e).clone()
    }

    /// Fail if an operation of its transaction has failed.
    fn sound(&self) -> Result<(), Error> {
        self.whole.broken.borrow().clone().map_or(Ok(()), Err)
    }

    /// Queue a job or an event for when it is in.
    pub(crate) fn after(&self, id: Option<String>, op: &str, args: Vec<Value>, done: bool) {
        self.then(Later { id, op: op.to_string(), args, done });
    }

    fn then(&self, l: Later) {
        let mut list = self.later.borrow_mut();
        match list.iter_mut().find(|x| l.id.is_some() && x.id == l.id) {
            Some(x) => *x = l,
            None => list.push(l),
        }
    }

    /// Its events: of one that failed, not the changes that were taken back.
    fn events(&self, failed: bool) -> Vec<EffectEvent> {
        let mut out = self.events.take();
        if failed {
            out.retain(|e| READ_OPS.contains(&e.op.as_str()) || effect_of_op(&e.op) != "Db");
        }
        out
    }
}

impl Runtime {
    /// Refuse an effect that a transaction could not take back.
    pub(crate) fn allowed_here(&self, op: &str) -> R<()> {
        if self.transaction().is_some() && reaches_outside(op) {
            return fail(
                "runtime",
                format!(
                    "{op} ran inside a transaction (db.atomic), which may run again or not go in at all, and nothing outside the database can be taken back. Do it before or after the transaction, or in a job: one queued inside it (Jobs.enqueue) runs only if it goes in"
                ),
            );
        }
        Ok(())
    }

    /// `Table.atomic(f)`: Some with what `f` gave once it is in, or None when others kept
    /// getting in its way.
    pub(crate) fn atomic(&self, args: Vec<Value>) -> R<Value> {
        let f = args.into_iter().next().unwrap_or_default();
        let f = || self.apply(&f, vec![]);
        self.check_stop()?;
        // A stopped branch is never dropped in here (task.rs): it ends its transaction first.
        let w = self.set_wait(Wait::Write);
        let r = match (self.transaction(), self.journal().cloned()) {
            (Some(outer), _) => self.atomic_inside(&outer, &f).map(Value::some),
            (None, Some(j)) => self.atomic_journaled(&j, &f).map(Value::some),
            (None, None) => self.atomic_tries(&f, None, None).0.map_or(Ok(Value::none()), |r| r.map(Value::some)),
        };
        self.set_wait(w);
        r
    }

    /// `Table.update(t, k, f)`: leave what the pure function `f` makes of a row in its place.
    pub(crate) fn update(&self, args: &[Value]) -> R<Value> {
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        let (t, k, f) = (arg(0), arg(1), arg(2));
        // The swap writes only if the row is still the one `f` got. In a transaction it always is.
        let change = || {
            for _ in 0..SWAPS {
                let row = self.perform("Table.get", vec![t.clone(), k.clone()])?;
                let next = self.apply(&f, vec![row.clone()])?;
                if self.perform("Table.swap", vec![t.clone(), k.clone(), row, next.clone()])?.truthy() {
                    return Ok(next);
                }
            }
            fail("conflict", format!("Table.update gave up: others kept changing the row ({SWAPS} tries)"))
        };
        // A workflow journals each effect on its own, and a handler in the program may answer
        // them with some that no transaction takes.
        let apart = self.journal().is_some() || ["Table.get", "Table.swap"].iter().any(|op| self.answered_here(op));
        if self.transaction().is_some() || apart {
            return change();
        }
        self.check_stop()?;
        let w = self.set_wait(Wait::Write);
        let (r, _) = self.atomic_tries(&change, None, Some([t.clone(), k.clone()]));
        self.set_wait(w);
        r.unwrap_or_else(|| fail("conflict", format!("Table.update gave up: others kept changing the row ({TRIES} tries)")))
    }

    /// Run `f` with its table operations going to `a`.
    fn within(&self, a: &Rc<Atomic>, f: Body) -> R<Value> {
        let outer = self.set_transaction(Some(a.clone()));
        let r = f();
        self.set_transaction(outer);
        r
    }

    /// Run `f` in a transaction, again as long as others get in its way: what the last try gave
    /// (None after too many), and the answers of its effects if `run` is a workflow's journal.
    /// `row` is the only one it changes, if there is one.
    fn atomic_tries(&self, f: Body, run: Option<&Arc<dyn Journal>>, row: Option<[Value; 2]>) -> (Option<R<Value>>, Option<Arc<Record>>) {
        let before = self.start();
        let (mut tries, mut made) = (0, 0);
        loop {
            let record = run.map(|j| Arc::new(Record { run: j.clone(), entries: Mutex::default(), done: false }));
            // Between tries: the deadline, a stop, and other requests' turn.
            if let Err(c) = self.between_steps() {
                return (Some(Err(c)), record);
            }
            let a = Atomic::outermost(record.clone(), tries, row.clone());
            let r = self.within(&a, f);
            match self.finish(&a, r) {
                Err(Ctl::Err(e)) if e.code == CONFLICT => tries += 1,
                Err(Ctl::Err(e)) if e.code == TABLE_MADE && made < MOST_MADE => made += 1,
                r => {
                    if r.is_err() {
                        self.tables_back_to(&before);
                    }
                    return (Some(r), record);
                }
            }
            self.back_to(&before);
            if tries == TRIES {
                return (None, record);
            }
        }
    }

    /// End the outermost transaction: in if `f` gave a value and no operation failed, else back.
    fn finish(&self, a: &Atomic, r: R<Value>) -> R<Value> {
        let tx = match &mut *a.turn() {
            Place::Outermost(t) => t.take(),
            Place::Inside(..) => None,
        };
        let r = match (a.sound(), r) {
            // `f` went on after a failed operation (in a branch of a Task.race).
            (Err(e), Ok(_)) => Err(Ctl::Err(e)),
            // Whatever `f` ended with, it has to run again.
            (Err(e), Err(_)) if e.code == CONFLICT || e.code == TABLE_MADE => Err(Ctl::Err(e)),
            (_, r) => r,
        };
        let r = r.and_then(|v| self.fits_journal(a).map(|_| v));
        let ended = match (r, tx) {
            (Ok(v), Some(tx)) => tx.commit().map(|_| v).map_err(Ctl::Err),
            (Err(c), Some(tx)) => {
                tx.rollback();
                Err(c)
            }
            (r, None) => r,
        };
        match &ended {
            Err(Ctl::Err(e)) if e.code == CONFLICT || e.code == TABLE_MADE => return ended,
            _ => a.events(ended.is_err()).into_iter().for_each(|e| self.event(e)),
        }
        let v = ended?;
        for l in a.later.take() {
            let r = if l.done {
                self.handler().jobs_went_in();
                Value::Unit
            } else {
                self.handler().perform(&l.op, &l.args)?
            };
            self.record(&l.op, l.args, r);
        }
        Ok(v)
    }

    /// `f` inside another transaction: a part of it.
    fn atomic_inside(&self, outer: &Rc<Atomic>, f: Body) -> R<Value> {
        let before = self.start();
        let a = Atomic::new(Place::Inside(outer.turn(), false), outer.whole.clone());
        let r = self.within(&a, f);
        let ended = a.sound().and_then(|_| match &mut *a.turn() {
            Place::Inside(outer, true) => outer.open(self, &a.whole)?.end(r.is_err()).map_err(|e| a.breaks(e)),
            _ => Ok(()),
        });
        a.events(r.is_err()).into_iter().for_each(|e| outer.event(e));
        let v = match r {
            Ok(v) => v,
            Err(c) => {
                self.tables_back_to(&before);
                return Err(c);
            }
        };
        ended?;
        a.later.take().into_iter().for_each(|l| outer.then(l));
        Ok(v)
    }

    /// Jobs and events of transaction `a` go out once it is in. None for any other effect.
    pub(crate) fn perform_later(&self, a: &Atomic, op: &str, args: &[Value]) -> Option<R<Value>> {
        if op == "Events.publish" {
            a.after(None, op, args.to_vec(), false);
            return Some(Ok(Value::Unit));
        }
        op.starts_with("Jobs.enqueue").then(|| {
            let (id, job) = job_entry(op, args)?;
            // Where the queue is in the tables' database, the job is a row of the transaction.
            let with_tables = self.handler().jobs_with_tables();
            if with_tables {
                let row = vec![Value::text(JOBS_TABLE), Value::text(&id), Value::Unit, Value::some(Value::text(job))];
                a.perform(self, "Table.write", &[Value::list(vec![Value::list(row)])])?;
            }
            a.after(Some(id), op, args.to_vec(), with_tables);
            // Whether a job with this key is waiting already shows only once the transaction is in.
            Ok(if op == "Jobs.enqueueOnce" { Value::Bool(true) } else { Value::Unit })
        })
    }

    // ---------- in a workflow ----------

    /// The outermost transaction of a workflow: run it and journal the answers of its effects,
    /// or run `f` on those if it is in.
    fn atomic_journaled(&self, j: &Arc<dyn Journal>, f: Body) -> R<Value> {
        const OP: &str = "Table.atomic";
        let pos = self.next_position();
        let had = self.journaled(j.as_ref(), &pos, OP)?;
        let again = |entries: BTreeMap<String, Entry>| {
            let record = Record { run: j.clone(), entries: Mutex::new(entries), done: true };
            self.within(&Atomic::outermost(Some(Arc::new(record)), 0, None), f)
        };
        match &had {
            Some(Entry { inside: Some(entries), .. }) => return again(entries.clone()),
            Some(Entry { err: Some((code, text)), attempt, .. }) if *attempt >= j.attempt() => return fail(code, text.clone()),
            _ => {}
        }
        let before = self.start();
        let (r, record) = self.atomic_tries(f, Some(j), None);
        // The workflow is tried again later, as for any effect that failed.
        let r = r.unwrap_or_else(|| fail("conflict", format!("the transaction gave up: others kept changing what it read ({TRIES} tries)")));
        let mut e = Entry { op: OP.into(), attempt: j.attempt(), ..Default::default() };
        match &r {
            Err(Ctl::Err(err)) if err.code == crate::task::STOPPED => return r,
            Err(Ctl::Err(err)) => e.err = Some((err.code.clone(), err.message())),
            // `f` failed by itself (Fail.fail): it does so again on the same answers.
            _ => e.inside = record.map(|r| r.entries.lock().unwrap().clone()),
        }
        let stood = j.put(&pos, e.clone(), had.is_some())?;
        match stood.inside {
            // Another server ran this position first: its transaction stands.
            Some(entries) if e.inside.as_ref() != Some(&entries) => {
                self.back_to(&before);
                again(entries)
            }
            _ => r,
        }
    }

    /// A transaction whose answers the journal can't keep must not go in.
    fn fits_journal(&self, a: &Atomic) -> R<()> {
        let size = a.whole.record.as_ref().map_or(0, |r| serde_json::to_string(&*r.entries.lock().unwrap()).map_or(0, |s| s.len()));
        if size > MAX_RESULT {
            return fail(
                "runtime",
                format!(
                    "a transaction in a workflow read more than {MAX_RESULT} bytes, the most a workflow's journal keeps: read less in it, or run it in a job"
                ),
            );
        }
        Ok(())
    }
}
