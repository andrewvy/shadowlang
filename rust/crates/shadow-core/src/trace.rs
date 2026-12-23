//! Where in the code a run failed, and through which calls it got there.
//!
//! An error gathers its places on the way out: each function that it leaves adds the expression it
//! was at. A run that goes well does nothing for it. Whoever shows the error finds the places in
//! the code and says them with a namespace's names (`shadow_codebase::places`).

use crate::ast::{Def, Expr};
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

/// So many places are kept at each end, where the run failed and where it began. The calls between
/// those are only counted.
pub const ENDS: usize = 10;

/// An expression in the code of a definition.
#[derive(Clone)]
pub struct Place {
    /// The hash of the definition or, for one of a cycle, that of the cycle.
    pub cycle: Arc<str>,
    pub def: Arc<Def>,
    /// Its address, by which it is found in `def` again. It is only compared.
    address: usize,
    /// So many calls in a row were made here, each by the one before.
    pub times: usize,
    /// So many calls lie between this place and the one before it, further in, that nobody kept.
    pub between: usize,
}

impl Place {
    /// Whether `e`, which is in `def`, is this expression.
    pub fn is(&self, e: &Expr) -> bool {
        address(e) == self.address
    }
}

pub fn address(e: &Expr) -> usize {
    std::ptr::from_ref(e) as usize
}

impl fmt::Debug for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{:x} x{} +{}", self.cycle, self.address, self.times, self.between)
    }
}

/// The places that an error came through, from the one where the run failed outwards.
#[derive(Clone, Debug, Default)]
pub struct Trace {
    first: Vec<Place>,
    last: VecDeque<Place>,
    /// Whether it is known where the function is that the error is in now.
    here: bool,
}

/// Errors are the same if they say the same, wherever they come from.
impl PartialEq for Trace {
    fn eq(&self, _: &Trace) -> bool {
        true
    }
}

impl Trace {
    /// The function that the error is in is at this expression, unless something inside the
    /// expression has said where it is.
    pub fn at(&mut self, cycle: &Arc<str>, def: &Arc<Def>, address: usize) {
        self.calls(cycle, def, address, 0);
    }

    /// As `at`, after `between` calls that nobody kept.
    pub fn calls(&mut self, cycle: &Arc<str>, def: &Arc<Def>, address: usize, between: usize) {
        if std::mem::replace(&mut self.here, true) {
            return;
        }
        let before = self.last.back_mut().or(self.first.last_mut());
        if let Some(p) = before.filter(|p| between == 0 && p.address == address && Arc::ptr_eq(&p.def, def)) {
            p.times += 1;
            return;
        }
        let place = Place { cycle: cycle.clone(), def: def.clone(), address, times: 1, between };
        if self.first.len() < ENDS {
            self.first.push(place);
            return;
        }
        self.last.push_back(place);
        if self.last.len() > ENDS
            && let (Some(out), Some(next)) = (self.last.pop_front(), self.last.front_mut())
        {
            next.between += out.between + out.times;
        }
    }

    /// The error leaves the function it is in, for the one that called it.
    pub fn leave(&mut self) {
        self.here = false;
    }

    pub fn places(&self) -> impl Iterator<Item = &Place> {
        self.first.iter().chain(&self.last)
    }

    /// The same for every error that comes through these places, as long as a trace of one is kept.
    pub fn key(&self) -> Vec<(usize, usize, usize)> {
        self.places().map(|p| (p.address, p.times, p.between)).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.first.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_both_ends() {
        let def: Def = serde_json::from_str(r#"{"kind":"fn","sig":{"t":"Unit"},"body":{"k":"local","i":0}}"#).unwrap();
        let (cycle, def): (Arc<str>, _) = ("h".into(), Arc::new(def));
        let mut t = Trace::default();
        let mut call = |address, between| {
            t.calls(&cycle, &def, address, between);
            t.at(&cycle, &def, 999);
            t.leave();
        };
        call(1, 0);
        call(1, 0);
        (2..40).for_each(|n| call(n, usize::from(n == 20)));
        let told = t.key();
        let (first, last) = told.split_at(ENDS);
        assert_eq!(first[..2], [(1, 2, 0), (2, 1, 0)]);
        assert_eq!(first[ENDS - 1], (10, 1, 0));
        // 11 to 29, and one call that whoever noted 20 had only counted.
        assert_eq!(last[0], (30, 1, 20));
        assert_eq!(last[ENDS - 1], (39, 1, 0));
        assert_eq!(last.len(), ENDS);
    }
}
