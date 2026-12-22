//! What was used last, up to a limit: for the memories that a long-lived server keeps.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Values by key, each with a weight. The ones used last stay, `max` in all and never less than
/// half of that; what is put in or asked for again counts as used.
///
/// They are in two halves. What is used goes into the younger one. Once that is full it is the
/// older one, and what was left in there, unused since, goes. So a use costs a look or two in a
/// map, however much there is.
pub struct Recent<K, V> {
    young: HashMap<K, (V, usize)>,
    old: HashMap<K, (V, usize)>,
    /// What the younger half weighs.
    weight: usize,
    half: usize,
}

impl<K: Hash + Eq, V> Recent<K, V> {
    pub fn new(max: usize) -> Recent<K, V> {
        Recent { young: HashMap::new(), old: HashMap::new(), weight: 0, half: max / 2 }
    }

    pub fn get<Q: Hash + Eq + ?Sized>(&mut self, k: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        if !self.young.contains_key(k) {
            let (k, (v, weight)) = self.old.remove_entry(k)?;
            self.put(k, v, weight);
        }
        self.young.get(k).map(|(v, _)| v)
    }

    /// Keep `v`, in place of what `k` had. One that weighs more than half of the limit would push
    /// everything else out: it is not kept.
    pub fn put(&mut self, k: K, v: V, weight: usize) {
        self.remove(&k);
        if weight > self.half {
            return;
        }
        if self.weight + weight > self.half {
            self.old = std::mem::take(&mut self.young);
            self.weight = 0;
        }
        self.weight += weight;
        self.young.insert(k, (v, weight));
    }

    pub fn remove<Q: Hash + Eq + ?Sized>(&mut self, k: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        if let Some((v, weight)) = self.young.remove(k) {
            self.weight -= weight;
            return Some(v);
        }
        self.old.remove(k).map(|(v, _)| v)
    }

    /// Let go of every value that `keep` says no to.
    pub fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        self.old.retain(|k, _| keep(k));
        self.young.retain(|k, (_, weight)| {
            let kept = keep(k);
            if !kept {
                self.weight -= *weight;
            }
            kept
        });
    }
}

/// A number that nothing else in this process has: for one of several that share a memory to
/// tell what is its own.
pub fn number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A memory with one limit for all that use it, however many projects a server has. Each uses it
/// through a [`Share`] of its own.
pub struct Shared<V>(Mutex<Recent<(u64, String), V>>);

impl<V> Shared<V> {
    pub fn new(max: usize) -> Shared<V> {
        Shared(Mutex::new(Recent::new(max)))
    }
}

/// What one of them has there. The others don't see it, and it goes with this.
pub struct Share<V: 'static> {
    all: &'static Shared<V>,
    number: u64,
}

impl<V: Clone> Share<V> {
    pub fn of(all: &'static Shared<V>) -> Share<V> {
        Share { all, number: number() }
    }

    pub fn get(&self, k: &str) -> Option<V> {
        self.all.0.lock().unwrap().get(&(self.number, k.to_string())).cloned()
    }

    pub fn put(&self, k: &str, v: V, weight: usize) {
        self.all.0.lock().unwrap().put((self.number, k.to_string()), v, weight);
    }
}

impl<V> Drop for Share<V> {
    fn drop(&mut self) {
        self.all.0.lock().unwrap().retain(|(number, _)| *number != self.number);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::LazyLock;

    fn kept(r: &Recent<u32, u32>) -> Vec<u32> {
        let mut ks: Vec<u32> = r.young.keys().chain(r.old.keys()).copied().collect();
        ks.sort_unstable();
        ks
    }

    fn got(r: &mut Recent<u32, u32>, k: u32) -> Option<u32> {
        r.get(&k).copied()
    }

    #[test]
    fn what_was_used_last_stays_and_never_more_than_the_limit() {
        let mut r = Recent::new(8);
        for k in 0..100 {
            r.put(k, k, 1);
            assert_eq!(got(&mut r, 0), Some(0), "used all along");
            let ks = kept(&r);
            assert!(ks.len() <= 8 && ks.len() > (k as usize).min(3), "{ks:?}");
            assert!((k.saturating_sub(2)..=k).all(|k| ks.contains(&k)), "{ks:?}");
        }
        assert_eq!(got(&mut r, 50), None);
    }

    #[test]
    fn a_value_has_the_weight_it_came_with() {
        let mut r = Recent::new(10);
        r.put(1, 1, 3);
        r.put(1, 2, 5);
        assert_eq!((got(&mut r, 1), r.weight), (Some(2), 5), "in place of the first");
        r.put(2, 2, 6);
        assert_eq!((got(&mut r, 2), got(&mut r, 1)), (None, Some(2)), "too heavy to be kept, and it pushed nothing out");
        r.put(3, 3, 1);
        assert_eq!((r.weight, kept(&r)), (1, vec![1, 3]));
        assert_eq!((r.remove(&3), r.remove(&3), r.weight), (Some(3), None, 0));
        assert_eq!(got(&mut r, 1), Some(2));
        assert_eq!((r.weight, r.old.len()), (5, 0), "used again, so in the younger half");
    }

    #[test]
    fn some_can_be_let_go_of_at_once() {
        let mut r = Recent::new(8);
        for k in 0..6 {
            r.put(k, k, 1);
        }
        assert_eq!((r.young.len(), r.old.len()), (2, 4));
        r.retain(|k| k % 2 == 0);
        assert_eq!((kept(&r), r.weight), (vec![0, 2, 4], 1));
    }

    #[test]
    fn those_who_share_have_one_limit_and_see_only_their_own() {
        static ALL: LazyLock<Shared<u32>> = LazyLock::new(|| Shared::new(4));
        let count = || {
            let all = ALL.0.lock().unwrap();
            all.young.len() + all.old.len()
        };
        let (a, b) = (Share::of(&ALL), Share::of(&ALL));
        a.put("k", 1, 1);
        assert_eq!((a.get("k"), b.get("k")), (Some(1), None));
        b.put("k", 2, 1);
        assert_eq!((a.get("k"), b.get("k"), count()), (Some(1), Some(2), 2));
        drop(a);
        assert_eq!((b.get("k"), count()), (Some(2), 1), "it left nothing behind");
        let c = Share::of(&ALL);
        for k in 0..10 {
            c.put(&k.to_string(), k, 1);
        }
        assert_eq!((b.get("k"), c.get("9")), (None, Some(9)), "the others need the room");
        assert!(count() <= 4);
    }

    /// What was there under a key goes even where the new value is not kept: it is out of date.
    #[test]
    fn an_old_value_never_outlives_a_new_one() {
        let mut r = Recent::new(10);
        r.put(1, 1, 1);
        r.put(1, 2, 9);
        assert_eq!(got(&mut r, 1), None);
        r.put(1, 1, 5);
        r.put(2, 2, 5);
        assert!(r.old.contains_key(&1));
        r.put(1, 3, 9);
        assert_eq!((got(&mut r, 1), got(&mut r, 2)), (None, Some(2)));
    }
}
