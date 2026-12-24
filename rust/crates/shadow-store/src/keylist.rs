//! Lists of keys: which pack holds each of many objects, in one binary object (see "Lists" in
//! docs/storage.md). The index of a store names its newest packs with their keys, and the lists
//! that have all the others.
//!
//! A list is stored like a pack, as `packs/<sha256 hex of its bytes>`, and never changes. Keys are
//! hashes, so a list keeps them as the bytes they stand for, 36 for a definition with the place of
//! its pack, in order: a key is found by halving, in the bytes as they were read.
//!
//! Layout (integers little-endian):
//!
//!   magic "SHLS" | version u8 (1)
//!   packs:  count u32, then per pack: name length u8, name (UTF-8), its bytes as stored u64
//!   kinds:  count u32, then per kind: length u8, what its keys start with (UTF-8, `defs/sh2_`),
//!           bytes of a digest u8, keys u32
//!   keys:   the keys of one kind after another, each kind's in order: digest | pack u32
//!   others: count u32, then per key that doesn't end in a digest, in order: length u16,
//!           key (UTF-8), pack u32
//!
//! `pack u32` is the pack's place among the packs. Those are in the order of their names, so the
//! same packs always make the same list. An object that several of them hold is listed once.

use crate::pack::{PackError, Reader};
use std::collections::{BTreeMap, HashSet};

pub const MAGIC: &[u8; 4] = b"SHLS";
pub const VERSION: u8 = 1;
/// Bytes of a pack's place.
const PLACE: usize = 4;
/// Bytes of the shortest and the longest digest: 16 for `sh1_`, 32 for `sh2_`.
const DIGESTS: std::ops::RangeInclusive<usize> = 16..=64;

/// Read into memory. [`KeyList::parse`] made sure that every part of it is there, not that the keys
/// are in order (`check` does).
pub struct KeyList {
    bytes: Vec<u8>,
    /// Names and bytes as stored.
    packs: Vec<(String, u64)>,
    kinds: Vec<Kind>,
    others: Vec<(Box<str>, u32)>,
}

/// Keys that start the same, with digests of one length.
struct Kind {
    start: String,
    digest: usize,
    /// Where its keys are in the list's bytes, and how many.
    at: usize,
    keys: usize,
}

impl std::fmt::Debug for KeyList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeyList({} keys in {} packs)", self.len(), self.packs.len())
    }
}

fn bad(m: impl Into<String>) -> PackError {
    PackError(format!("not a valid list of packs: {}", m.into()))
}

fn is_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// What each character is as a hex digit, 0xff for all others.
const DIGITS: [u8; 256] = {
    let (mut digits, mut i) = ([0xff; 256], 0);
    while i < 16 {
        digits[b"0123456789abcdef"[i] as usize] = i as u8;
        i += 1;
    }
    digits
};

/// A key as lists have it.
pub enum Key<'a> {
    /// What comes before a digest, and the digest: its first bytes here, and how many they are.
    Digest(&'a str, [u8; 64], usize),
    /// One that doesn't end in a digest.
    Other(&'a str),
}

impl Key<'_> {
    pub fn of(key: &str) -> Key<'_> {
        let (start, hex) = key.split_at(key.rfind('_').map_or(0, |at| at + 1));
        let bytes = hex.len() / 2;
        if !(1..=u8::MAX as usize).contains(&start.len()) || !hex.len().is_multiple_of(2) || !DIGESTS.contains(&bytes) {
            return Key::Other(key);
        }
        let (mut digest, mut seen) = ([0; 64], 0);
        for (byte, two) in digest.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
            let (high, low) = (DIGITS[two[0] as usize], DIGITS[two[1] as usize]);
            seen |= high | low;
            *byte = high << 4 | low;
        }
        if seen < 16 { Key::Digest(start, digest, bytes) } else { Key::Other(key) }
    }
}

/// The key that this digest and what comes before it make.
fn key(start: &str, digest: &[u8]) -> String {
    let mut key = Vec::with_capacity(start.len() + 2 * digest.len());
    key.extend_from_slice(start.as_bytes());
    key.resize(start.len() + 2 * digest.len(), b'0');
    hex::encode_to_slice(digest, &mut key[start.len()..]).expect("two digits a byte");
    String::from_utf8(key).expect("text and hex digits")
}

/// What a list is made from.
struct Draft {
    /// How many keys it gets at most.
    most: usize,
    /// Keys by what they start with and how long their digests are: each digest with its pack's
    /// place. There are few of these, as many as a store has kinds of objects.
    kinds: Vec<(String, usize, Vec<u8>)>,
    others: BTreeMap<String, u32>,
}

impl Draft {
    fn new(most: usize) -> Draft {
        Draft { most, kinds: vec![], others: BTreeMap::new() }
    }

    fn add(&mut self, key: &str, pack: u32) {
        match Key::of(key) {
            Key::Digest(start, digest, bytes) => self.add_digest(start, &digest[..bytes], pack),
            Key::Other(key) => {
                self.others.entry(key.to_string()).or_insert(pack);
            }
        }
    }

    fn add_digest(&mut self, start: &str, digest: &[u8], pack: u32) {
        let i = self.kinds.iter().position(|(s, bytes, _)| s == start && *bytes == digest.len()).unwrap_or_else(|| {
            self.kinds.push((start.to_string(), digest.len(), Vec::with_capacity(self.most * (digest.len() + PLACE))));
            self.kinds.len() - 1
        });
        let keys = &mut self.kinds[i].2;
        keys.extend_from_slice(digest);
        keys.extend_from_slice(&pack.to_le_bytes());
    }

    fn list(mut self, packs: Vec<(String, u64)>) -> KeyList {
        self.kinds.sort();
        let mut sorted = Vec::with_capacity(self.kinds.len());
        for (start, digest, keys) in &self.kinds {
            // With its first bytes as a number each is compared much faster.
            let first = |k: &[u8]| u64::from_be_bytes(k[..8].try_into().expect("8 bytes"));
            let mut each: Vec<(u64, &[u8])> = keys.chunks_exact(digest + PLACE).map(|k| (first(k), k)).collect();
            each.sort_unstable();
            each.dedup_by_key(|&mut (_, k)| &k[..*digest]);
            sorted.push((start, *digest, each));
        }
        let keys: usize = sorted.iter().map(|(_, digest, each)| each.len() * (digest + PLACE)).sum();
        let names: usize = packs.iter().map(|(name, _)| name.len() + 9).sum();
        let mut out = Vec::with_capacity(keys + names + 1024);
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&(packs.len() as u32).to_le_bytes());
        for (name, size) in &packs {
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&size.to_le_bytes());
        }
        out.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
        for (start, digest, each) in &sorted {
            out.push(start.len() as u8);
            out.extend_from_slice(start.as_bytes());
            out.push(*digest as u8);
            out.extend_from_slice(&(each.len() as u32).to_le_bytes());
        }
        let mut kinds = Vec::with_capacity(sorted.len());
        for (start, digest, each) in sorted {
            kinds.push(Kind { start: start.clone(), digest, at: out.len(), keys: each.len() });
            each.iter().for_each(|(_, k)| out.extend_from_slice(k));
        }
        out.extend_from_slice(&(self.others.len() as u32).to_le_bytes());
        for (key, pack) in &self.others {
            out.extend_from_slice(&(key.len() as u16).to_le_bytes());
            out.extend_from_slice(key.as_bytes());
            out.extend_from_slice(&pack.to_le_bytes());
        }
        let others = self.others.into_iter().map(|(k, p)| (k.into_boxed_str(), p)).collect();
        out.shrink_to_fit();
        KeyList { bytes: out, packs, kinds, others }
    }
}

impl KeyList {
    /// The list of these packs: their names, bytes as stored, and keys.
    pub fn of<'a, K: AsRef<str> + 'a>(packs: impl IntoIterator<Item = (&'a str, u64, &'a [K])>) -> KeyList {
        let mut packs: Vec<_> = packs.into_iter().collect();
        packs.sort_by_key(|(name, ..)| *name);
        let mut draft = Draft::new(packs.iter().map(|(.., keys)| keys.len()).sum());
        for (i, (_, _, keys)) in packs.iter().enumerate() {
            keys.iter().for_each(|k| draft.add(k.as_ref(), i as u32));
        }
        draft.list(packs.into_iter().map(|(name, size, _)| (name.to_string(), size)).collect())
    }

    /// One list for all the packs of these, but for the ones in `gone`: another pack has their
    /// objects. (One that such a pack shared with a pack that stays may not be listed any more.)
    pub fn merged<'a>(lists: impl IntoIterator<Item = &'a KeyList>, gone: &HashSet<String>) -> KeyList {
        let lists: Vec<&KeyList> = lists.into_iter().collect();
        let mut packs: Vec<(String, u64)> = lists.iter().flat_map(|l| &l.packs).filter(|(name, _)| !gone.contains(name)).cloned().collect();
        packs.sort();
        packs.dedup_by(|a, b| a.0 == b.0);
        let mut draft = Draft::new(lists.iter().map(|l| l.len()).sum());
        for l in lists {
            let place = |(name, _): &(String, u64)| packs.binary_search_by(|(p, _)| p.cmp(name)).ok().map(|i| i as u32);
            let places: Vec<Option<u32>> = l.packs.iter().map(place).collect();
            let place = |old: u32| places.get(old as usize).copied().flatten();
            for k in &l.kinds {
                for i in 0..k.keys {
                    let (digest, old) = l.at(k, i);
                    if let Some(pack) = place(old) {
                        draft.add_digest(&k.start, digest, pack);
                    }
                }
            }
            for (key, old) in &l.others {
                if let Some(pack) = place(*old) {
                    draft.others.entry(key.to_string()).or_insert(pack);
                }
            }
        }
        draft.list(packs)
    }

    pub fn parse(bytes: Vec<u8>) -> Result<KeyList, PackError> {
        let mut r = Reader { b: &bytes, at: 0 };
        let cut = |_| bad("it is cut short");
        let text = |b: &[u8]| std::str::from_utf8(b).map(str::to_string).map_err(|_| bad("a name is not UTF-8"));
        if r.take(4).map_err(cut)? != MAGIC {
            return Err(bad("no SHLS magic"));
        }
        let version = r.u8().map_err(cut)?;
        if version != VERSION {
            return Err(PackError(format!("a list of packs has version {version}, newer than this build reads ({VERSION}); update shadow")));
        }
        let mut packs = vec![];
        for _ in 0..r.u32().map_err(cut)? {
            let len = r.u8().map_err(cut)? as usize;
            packs.push((text(r.take(len).map_err(cut)?)?, r.u64().map_err(cut)?));
        }
        let mut kinds = vec![];
        for _ in 0..r.u32().map_err(cut)? {
            let len = r.u8().map_err(cut)? as usize;
            let start = text(r.take(len).map_err(cut)?)?;
            let (digest, keys) = (r.u8().map_err(cut)? as usize, r.u32().map_err(cut)? as usize);
            if !DIGESTS.contains(&digest) {
                return Err(bad(format!("a digest of {digest} bytes")));
            }
            kinds.push(Kind { start, digest, at: 0, keys });
        }
        for k in &mut kinds {
            k.at = r.at;
            r.take(k.keys.checked_mul(k.digest + PLACE).ok_or_else(|| bad("too many keys"))?).map_err(cut)?;
        }
        let mut others = vec![];
        for _ in 0..r.u32().map_err(cut)? {
            let len = r.u16().map_err(cut)? as usize;
            others.push((text(r.take(len).map_err(cut)?)?.into_boxed_str(), r.u32().map_err(cut)?));
        }
        if r.at != bytes.len() {
            return Err(bad("bytes after its end"));
        }
        Ok(KeyList { packs, kinds, others, bytes })
    }

    /// Is everything in order, so that every key is found? Reading a list doesn't look at all of it.
    pub fn check(&self) -> Result<(), PackError> {
        let sorted = self.packs.is_sorted_by(|a, b| a.0 < b.0)
            && self.kinds.is_sorted_by(|a, b| (&a.start, a.digest) < (&b.start, b.digest))
            && self.kinds.iter().all(|k| (1..k.keys).all(|i| self.at(k, i - 1).0 < self.at(k, i).0))
            && self.others.is_sorted_by(|a, b| a.0 < b.0);
        if !sorted {
            return Err(bad("its keys are out of order"));
        }
        let places = self.kinds.iter().flat_map(|k| (0..k.keys).map(|i| self.at(k, i).1)).chain(self.others.iter().map(|(_, p)| *p));
        if places.into_iter().any(|p| p as usize >= self.packs.len()) {
            return Err(bad("a key is in a pack that it doesn't have"));
        }
        // Where a reader looks for a key depends on how it ends.
        if self.others.iter().any(|(k, _)| matches!(Key::of(k), Key::Digest(..))) || self.kinds.iter().any(|k| !k.start.ends_with('_')) {
            return Err(bad("a key is not where it is looked for"));
        }
        Ok(())
    }

    /// As it is stored.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The names of its packs and their bytes as stored.
    pub fn packs(&self) -> &[(String, u64)] {
        &self.packs
    }

    /// How many keys it has.
    pub fn len(&self) -> usize {
        self.kinds.iter().map(|k| k.keys).sum::<usize>() + self.others.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The digest of a kind's key and its pack's place.
    fn at(&self, k: &Kind, i: usize) -> (&[u8], u32) {
        let key = &self.bytes[k.at + i * (k.digest + PLACE)..][..k.digest + PLACE];
        let (digest, place) = key.split_at(k.digest);
        (digest, u32::from_le_bytes(place.try_into().expect("4 bytes")))
    }

    /// How many of a kind's keys come before this digest.
    fn before(&self, k: &Kind, digest: &[u8]) -> usize {
        let (mut from, mut to) = (0, k.keys);
        while from < to {
            let middle = from + (to - from) / 2;
            if self.at(k, middle).0 < digest { from = middle + 1 } else { to = middle }
        }
        from
    }

    /// The pack that has this object.
    pub fn pack_of(&self, key: &Key) -> Option<&str> {
        let place = match key {
            Key::Digest(start, digest, bytes) => {
                let k = self.kinds.iter().find(|k| k.digest == *bytes && k.start == *start)?;
                let digest = &digest[..*bytes];
                let i = self.before(k, digest);
                let (found, place) = (i < k.keys).then(|| self.at(k, i))?;
                (found == digest).then_some(place)?
            }
            Key::Other(key) => self.others[self.others.binary_search_by(|(k, _)| (**k).cmp(key)).ok()?].1,
        };
        self.packs.get(place as usize).map(|(name, _)| name.as_str())
    }

    /// The keys that start like this, each with its pack.
    pub fn starting(&self, prefix: &str) -> Vec<(String, &str)> {
        let name = |place: u32| self.packs.get(place as usize).map_or("", |(name, _)| name.as_str());
        let mut out = Vec::with_capacity(if prefix.is_empty() { self.len() } else { 0 });
        for k in &self.kinds {
            let from = match prefix.strip_prefix(k.start.as_str()) {
                Some(rest) if rest.len() > 2 * k.digest || !is_hex(rest) => continue,
                Some(rest) => self.before(k, &hex::decode(format!("{rest:0<0$}", 2 * k.digest)).expect("hex digits")),
                None if k.start.starts_with(prefix) => 0,
                None => continue,
            };
            let keys = (from..k.keys).map(|i| self.at(k, i)).map(|(digest, place)| (key(&k.start, digest), name(place)));
            out.extend(keys.take_while(|(key, _)| key.starts_with(prefix)));
        }
        let from = self.others.partition_point(|(k, _)| **k < *prefix);
        let others = self.others[from..].iter().take_while(|(k, _)| k.starts_with(prefix));
        out.extend(others.map(|(k, place)| (k.to_string(), name(*place))));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            ((self.0 >> 33) % n as u64) as usize
        }

        fn hex(&mut self, n: usize) -> String {
            (0..n).map(|_| char::from(b"0123456789abcdef"[self.below(16)])).collect()
        }

        fn key(&mut self) -> String {
            let dir = ["defs/", "ns/", "patches/"][self.below(3)];
            match self.below(10) {
                0 => format!("{dir}sh1_{}", self.hex(32)),
                1 => format!("{dir}{}", self.below(50)),
                2 => format!("{dir}sh2_{}", self.hex(63)),
                // Many that start the same.
                3 => format!("{dir}sh2_{}{}", "0".repeat(60), self.hex(4)),
                _ => format!("{dir}sh2_{}", self.hex(64)),
            }
        }

        /// Up to `most` keys in each of `n` packs.
        fn packs(&mut self, name: &str, n: usize, most: usize) -> Packs {
            (0..n).map(|i| (format!("{name}{i}"), (0..self.below(most + 1)).map(|_| self.key()).collect())).collect()
        }
    }

    /// The keys of each pack.
    type Packs = BTreeMap<String, Vec<String>>;

    fn list(m: &Packs) -> KeyList {
        KeyList::of(m.iter().map(|(name, keys)| (name.as_str(), keys.len() as u64, keys.as_slice())))
    }

    /// The list says of every key what the packs say, and has no others.
    fn same(l: &KeyList, m: &Packs) {
        l.check().unwrap();
        assert_eq!(l.packs(), m.iter().map(|(name, keys)| (name.clone(), keys.len() as u64)).collect::<Vec<_>>());
        let all: BTreeSet<&String> = m.values().flatten().collect();
        assert_eq!(l.len(), all.len());
        for k in &all {
            let pack = l.pack_of(&Key::of(k)).unwrap_or_else(|| panic!("{k} is not in the list"));
            assert!(m[pack].contains(k), "{k} is not in {pack}");
        }
        for start in ["", "defs/", "ns/sh2_", "patches/sh1_0", "defs/sh2_00", "defs/sh2_000", "defs/sh2_0x", "defs/4", "x"] {
            let found = l.starting(start);
            assert!(found.iter().all(|(k, pack)| m[*pack].contains(k)), "{start:?}");
            let keys: BTreeSet<&String> = found.iter().map(|(k, _)| k).collect();
            assert_eq!((keys.len(), keys), (found.len(), all.iter().filter(|k| k.starts_with(start)).copied().collect()), "{start:?}");
        }
    }

    #[test]
    fn a_list_knows_the_pack_of_every_key() {
        for seed in 1..=60 {
            let mut rng = Rng(seed);
            let (n, most) = (rng.below(6), [0, 3, 40, 400][seed as usize % 4]);
            let mut m = rng.packs("p", n, most);
            // An object that two packs hold.
            if n > 1 {
                let shared: Vec<String> = m["p0"].iter().take(5).cloned().collect();
                m.get_mut("p1").unwrap().extend(shared);
            }
            let l = list(&m);
            same(&l, &m);
            for _ in 0..50 {
                let k = rng.key();
                assert_eq!(l.pack_of(&Key::of(&k)).is_some(), m.values().flatten().any(|x| *x == k), "{k}");
            }
            same(&KeyList::parse(l.bytes().to_vec()).unwrap(), &m);
        }
    }

    #[test]
    fn lists_become_one_without_the_packs_that_are_gone() {
        for seed in 1..=40 {
            let mut rng = Rng(seed);
            let mut several: Vec<Packs> = (0..=rng.below(4)).map(|i| rng.packs(&format!("l{i}-"), 3, 60)).collect();
            let gone: HashSet<String> = several.iter().flat_map(|m| m.keys()).filter(|_| rng.below(3) == 0).cloned().collect();
            let theirs: HashSet<String> = several.iter().flatten().filter(|(name, _)| gone.contains(*name)).flat_map(|(_, keys)| keys).cloned().collect();
            let stay = several.iter_mut().flatten().filter(|(name, _)| !gone.contains(*name));
            stay.for_each(|(_, keys)| keys.retain(|k| !theirs.contains(k)));
            let lists: Vec<KeyList> = several.iter().map(list).collect();
            let m: Packs = several.into_iter().flatten().filter(|(name, _)| !gone.contains(name)).collect();
            let l = KeyList::merged(&lists, &gone);
            same(&l, &m);
            assert_eq!(l.bytes(), list(&m).bytes(), "the same packs make the same list");
        }
    }

    #[test]
    fn a_damaged_list_is_refused_or_finds_less() {
        let mut rng = Rng(7);
        let m = rng.packs("p", 4, 40);
        let whole = list(&m).bytes().to_vec();
        for cut in 0..whole.len() {
            assert!(KeyList::parse(whole[..cut].to_vec()).is_err(), "{cut}");
        }
        let (mut refused, mut out_of_order) = (0, 0);
        for _ in 0..10_000 {
            let mut b = whole.clone();
            for _ in 0..=rng.below(3) {
                let at = if rng.below(3) == 0 { rng.below(80) } else { rng.below(b.len()) };
                b[at] = rng.below(256) as u8;
            }
            match KeyList::parse(b) {
                Err(_) => refused += 1,
                // Nothing it says may stop the reader.
                Ok(l) => {
                    out_of_order += l.check().is_err() as usize;
                    m.values().flatten().for_each(|k| assert!(l.pack_of(&Key::of(k)).is_none_or(|pack| l.packs().iter().any(|(name, _)| name == pack))));
                    l.starting("");
                    l.starting("defs/sh2_0");
                    KeyList::merged([&l], &HashSet::new());
                }
            }
        }
        assert!(refused > 1000 && out_of_order > 1000, "{refused} {out_of_order}");
        assert!(KeyList::parse([&whole[..], &[0]].concat()).unwrap_err().0.contains("bytes after its end"));
        let mut newer = whole;
        newer[4] = 2;
        assert!(KeyList::parse(newer).unwrap_err().0.contains("version 2, newer than this build reads (1); update shadow"));
    }
}
