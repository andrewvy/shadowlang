//! A List's items.
//!
//! Lists are values: adding to one makes another and leaves the first as it was. If each kept a
//! copy of every item, a loop that builds a list, or a `Map`, which std keeps as a sorted list,
//! would take time with the square of its length. So a long list is kept in blocks of up to
//! [BLOCK] items under a balanced tree, and shares the blocks it has in common with the lists it
//! was made from: adding or changing an item, joining two lists and cutting one copy a block or
//! two and the few nodes above them, whoever else holds the list.
//!
//! A list that fits in one block is just that, a `Vec`. How a list was built can't be seen by
//! programs: two with the same items in the same order are equal, however their blocks are cut.

use crate::value::{Value, take_apart};
use std::collections::VecDeque;
use std::sync::Arc;

/// The most items in one block.
pub(crate) const BLOCK: usize = 64;
/// Where two lists are joined, a block with fewer items than this is filled from the one beside it.
const SMALL: usize = BLOCK / 4;

/// A List's items: iterate over it, or ask it by position (`get`, `[i]`).
#[derive(Clone, Default)]
pub struct Items {
    /// All but the last items, if there are more than a block.
    front: Option<Arc<Node>>,
    /// The last items, at most a block of them: adding one copies only these.
    tail: Block,
}

/// Items beside each other in memory.
#[derive(Clone, Default)]
struct Block(Vec<Value>);

impl Drop for Block {
    fn drop(&mut self) {
        if self.0.iter().any(Value::nests) {
            take_apart(std::mem::take(&mut self.0));
        }
    }
}

enum Node {
    /// 1 to [BLOCK] items.
    Block(Block),
    /// The items of `left`, then those of `right`, whose heights differ by one at most.
    Fork { len: usize, mid: usize, height: u8, left: Arc<Node>, right: Arc<Node> },
}

impl Node {
    fn len(&self) -> usize {
        match self {
            Node::Block(b) => b.0.len(),
            Node::Fork { len, .. } => *len,
        }
    }
    fn height(&self) -> u8 {
        match self {
            Node::Block(_) => 0,
            Node::Fork { height, .. } => *height,
        }
    }
    fn first_block(&self) -> &[Value] {
        match self {
            Node::Block(b) => &b.0,
            Node::Fork { left, .. } => left.first_block(),
        }
    }
    fn last_block(&self) -> &[Value] {
        match self {
            Node::Block(b) => &b.0,
            Node::Fork { right, .. } => right.last_block(),
        }
    }
}

// ---------- the tree ----------

fn block(xs: Vec<Value>) -> Arc<Node> {
    Arc::new(Node::Block(Block(xs)))
}

/// One block, or two if there are more items than it may hold (but no more than two may).
fn blocks(mut xs: Vec<Value>) -> Arc<Node> {
    if xs.len() <= BLOCK {
        return block(xs);
    }
    let rest = xs.split_off(xs.len() / 2);
    xs.shrink_to_fit();
    fork(block(xs), block(rest))
}

fn fork(left: Arc<Node>, right: Arc<Node>) -> Arc<Node> {
    let mid = left.len();
    Arc::new(Node::Fork { len: mid + right.len(), mid, height: 1 + left.height().max(right.height()), left, right })
}

/// What a fork holds; None for a block.
fn parts(n: &Arc<Node>) -> Option<(Arc<Node>, Arc<Node>)> {
    match &**n {
        Node::Block(_) => None,
        Node::Fork { left, right, .. } => Some((left.clone(), right.clone())),
    }
}

/// `l` then `r`, whose heights differ by two at most.
fn balance(l: Arc<Node>, r: Arc<Node>) -> Arc<Node> {
    if l.height() > r.height() + 1
        && let Some((a, b)) = parts(&l)
    {
        return match parts(&b) {
            Some((x, y)) if b.height() > a.height() => fork(fork(a, x), fork(y, r)),
            _ => fork(a, fork(b, r)),
        };
    }
    if r.height() > l.height() + 1
        && let Some((a, b)) = parts(&r)
    {
        return match parts(&a) {
            Some((x, y)) if a.height() > b.height() => fork(fork(l, x), fork(y, b)),
            _ => fork(fork(l, a), b),
        };
    }
    fork(l, r)
}

/// `l` then `r`, of any heights: the lower one goes in beside a part of the other as high as it is.
fn join(l: Arc<Node>, r: Arc<Node>) -> Arc<Node> {
    if l.height() > r.height() + 1
        && let Some((a, b)) = parts(&l)
    {
        return balance(a, join(b, r));
    }
    if r.height() > l.height() + 1
        && let Some((a, b)) = parts(&r)
    {
        return balance(join(l, a), b);
    }
    fork(l, r)
}

/// `l` then `r`. Small blocks where they meet become one, so that cutting and joining a list
/// again and again doesn't leave it in crumbs.
fn meet(l: Option<Arc<Node>>, r: Option<Arc<Node>>) -> Option<Arc<Node>> {
    let (l, r) = match (l, r) {
        (Some(l), Some(r)) => (l, r),
        (l, r) => return l.or(r),
    };
    let (xs, ys) = (l.last_block(), r.first_block());
    let n = xs.len() + ys.len();
    if n > BLOCK && xs.len() >= SMALL && ys.len() >= SMALL {
        return Some(join(l, r));
    }
    let mut all = Vec::with_capacity(n);
    all.extend_from_slice(xs);
    all.extend_from_slice(ys);
    let middle = blocks(all);
    let left = match before(&l, l.len() - xs.len()) {
        Some(l) => join(l, middle),
        None => middle,
    };
    Some(match after(&r, ys.len()) {
        Some(r) => join(left, r),
        None => left,
    })
}

/// The first `n` items of `node`; None for none.
fn before(node: &Arc<Node>, n: usize) -> Option<Arc<Node>> {
    if n == 0 {
        return None;
    }
    if n >= node.len() {
        return Some(node.clone());
    }
    match &**node {
        Node::Block(b) => Some(block(b.0[..n].to_vec())),
        Node::Fork { mid, left, right, .. } => match n.checked_sub(*mid).and_then(|n| before(right, n)) {
            Some(r) => Some(join(left.clone(), r)),
            None => before(left, n),
        },
    }
}

/// `node` without its first `n` items; None if there are no others.
fn after(node: &Arc<Node>, n: usize) -> Option<Arc<Node>> {
    if n == 0 {
        return Some(node.clone());
    }
    if n >= node.len() {
        return None;
    }
    match &**node {
        Node::Block(b) => Some(block(b.0[n..].to_vec())),
        Node::Fork { mid, left, right, .. } => match after(left, n) {
            Some(l) => Some(join(l, right.clone())),
            None => after(right, n - mid),
        },
    }
}

/// `xs` with the first `old` items from `i` on (none or one) taken out, and `new` in their place.
fn changed(xs: &[Value], i: usize, old: usize, new: Option<Value>) -> Vec<Value> {
    let mut out = Vec::with_capacity(xs.len() - old + usize::from(new.is_some()));
    out.extend_from_slice(&xs[..i]);
    out.extend(new);
    out.extend_from_slice(&xs[i + old..]);
    out
}

/// The same for the items of `node`, which holds position `i`; None if there are none left.
fn change(node: &Arc<Node>, i: usize, old: usize, new: Option<Value>) -> Option<Arc<Node>> {
    // A block that has become small is filled from the one beside it.
    let beside = |l: Option<Arc<Node>>, r: Option<Arc<Node>>| match (l, r) {
        (Some(l), Some(r)) if l.height() > 0 && r.height() > 0 => Some(join(l, r)),
        (l, r) => meet(l, r),
    };
    match &**node {
        Node::Block(b) => Some(changed(&b.0, i, old, new)).filter(|xs| !xs.is_empty()).map(blocks),
        Node::Fork { mid, left, right, .. } if i < *mid => beside(change(left, i, old, new), Some(right.clone())),
        Node::Fork { mid, left, right, .. } => beside(Some(left.clone()), change(right, i - mid, old, new)),
    }
}

/// Blocks under a tree as low as can be.
fn tree(blocks: &[Arc<Node>]) -> Option<Arc<Node>> {
    match blocks {
        [] => None,
        [one] => Some(one.clone()),
        _ => {
            let (l, r) = blocks.split_at(blocks.len() / 2);
            tree(l).zip(tree(r)).map(|(l, r)| fork(l, r))
        }
    }
}

// ---------- the list ----------

impl Items {
    pub fn len(&self) -> usize {
        self.front.as_ref().map_or(0, |f| f.len()) + self.tail.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tail.0.is_empty() && self.front.is_none()
    }

    pub fn get(&self, mut i: usize) -> Option<&Value> {
        let Some(mut node) = self.front.as_ref() else { return self.tail.0.get(i) };
        if i >= node.len() {
            return self.tail.0.get(i - node.len());
        }
        loop {
            match &**node {
                Node::Block(b) => return b.0.get(i),
                Node::Fork { mid, left, .. } if i < *mid => node = left,
                Node::Fork { mid, right, .. } => {
                    i -= mid;
                    node = right;
                }
            }
        }
    }

    pub fn first(&self) -> Option<&Value> {
        self.get(0)
    }

    pub fn last(&self) -> Option<&Value> {
        self.tail.0.last().or_else(|| self.front.as_ref()?.last_block().last())
    }

    #[inline]
    pub fn iter(&self) -> Iter<'_> {
        let tail = self.tail.0.iter();
        match self.front.as_deref() {
            None => Iter { head: tail, between: VecDeque::new(), count: 0, back: Default::default() },
            Some(f) => Iter { head: Default::default(), between: VecDeque::from([f]), count: f.len(), back: tail },
        }
    }

    /// The items in a `Vec` of their own.
    pub fn to_vec(&self) -> Vec<Value> {
        let mut out = Vec::with_capacity(self.len());
        self.copy_into(&mut out);
        out
    }

    /// Add the items to `out`, a block at a time.
    pub(crate) fn copy_into(&self, out: &mut Vec<Value>) {
        let mut it = self.iter();
        loop {
            out.extend_from_slice(it.head.as_slice());
            if !it.next_block() {
                break;
            }
        }
    }

    /// These items and `v`.
    pub(crate) fn append(&self, v: Value) -> Items {
        let xs = &self.tail.0;
        if xs.len() == BLOCK {
            return Items { front: meet(self.front.clone(), Some(block(xs.clone()))), tail: Block(vec![v]) };
        }
        let mut tail = Vec::with_capacity(xs.len() + 1);
        tail.extend_from_slice(xs);
        tail.push(v);
        Items { front: self.front.clone(), tail: Block(tail) }
    }

    /// These items, then `other`'s.
    pub(crate) fn concat(&self, other: &Items) -> Items {
        let (xs, ys) = (&self.tail.0, &other.tail.0);
        if let Some(f) = &other.front {
            let all = if xs.is_empty() { self.front.clone() } else { meet(self.front.clone(), Some(block(xs.clone()))) };
            return Items { front: meet(all, Some(f.clone())), tail: Block(ys.clone()) };
        }
        let mut all = Vec::with_capacity(xs.len() + ys.len());
        all.extend_from_slice(xs);
        all.extend_from_slice(ys);
        if all.len() <= BLOCK {
            return Items { front: self.front.clone(), tail: Block(all) };
        }
        let tail = all.split_off(BLOCK);
        all.shrink_to_fit();
        Items { front: meet(self.front.clone(), Some(block(all))), tail: Block(tail) }
    }

    /// The first `n` items, or all if there are fewer.
    pub(crate) fn take(&self, n: usize) -> Items {
        let long = self.front.as_ref().map_or(0, |f| f.len());
        if n > long {
            let n = (n - long).min(self.tail.0.len());
            return Items { front: self.front.clone(), tail: Block(self.tail.0[..n].to_vec()) }.settled();
        }
        Items { front: self.front.as_ref().and_then(|f| before(f, n)), tail: Block::default() }.settled()
    }

    /// The items without the first `n`.
    pub(crate) fn skip(&self, n: usize) -> Items {
        let long = self.front.as_ref().map_or(0, |f| f.len());
        if n >= long {
            let n = (n - long).min(self.tail.0.len());
            return Items { front: None, tail: Block(self.tail.0[n..].to_vec()) };
        }
        Items { front: self.front.as_ref().and_then(|f| after(f, n)), tail: Block(self.tail.0.clone()) }.settled()
    }

    /// These items with `v` before the one at `i` (at the end if there are `i`).
    pub(crate) fn insert(&self, i: usize, v: Value) -> Items {
        if i == self.len() { self.append(v) } else { self.changed(i, 0, Some(v)) }
    }

    /// These items with `v` in the place of the one at `i`.
    pub(crate) fn replace(&self, i: usize, v: Value) -> Items {
        self.changed(i, 1, Some(v))
    }

    /// These items without the one at `i`.
    pub(crate) fn remove(&self, i: usize) -> Items {
        self.changed(i, 1, None)
    }

    fn changed(&self, i: usize, old: usize, new: Option<Value>) -> Items {
        let xs = &self.tail.0;
        let (front, tail) = match &self.front {
            // The tail joins the rest, so that the next change there doesn't copy it again.
            Some(f) if i < f.len() => {
                let f = change(f, i, old, new);
                (if xs.is_empty() { f } else { meet(f, Some(block(xs.clone()))) }, Vec::new())
            }
            f => {
                let long = f.as_ref().map_or(0, |f| f.len());
                let tail = changed(xs, i - long, old, new);
                if tail.len() <= BLOCK { (f.clone(), tail) } else { (meet(f.clone(), Some(blocks(tail))), Vec::new()) }
            }
        };
        Items { front, tail: Block(tail) }.settled()
    }

    /// The same items, as one block where they fit in one.
    fn settled(self) -> Items {
        match &self.front {
            Some(f) if f.len() + self.tail.0.len() <= BLOCK => Items { front: None, tail: Block(self.to_vec()) },
            _ => self,
        }
    }

    /// Move the items that nobody else holds into `todo`, leaving none here.
    pub(crate) fn drain_into(&mut self, todo: &mut Vec<Value>) {
        // No deeper than the tree is high.
        fn node(n: Arc<Node>, todo: &mut Vec<Value>) {
            // One that others still hold stays whole, and so does all below it.
            match Arc::into_inner(n) {
                Some(Node::Block(mut b)) => todo.append(&mut b.0),
                Some(Node::Fork { left, right, .. }) => {
                    node(left, todo);
                    node(right, todo);
                }
                None => {}
            }
        }
        todo.append(&mut self.tail.0);
        if let Some(n) = self.front.take() {
            node(n, todo);
        }
    }
}

impl From<Vec<Value>> for Items {
    fn from(mut xs: Vec<Value>) -> Items {
        if xs.len() <= BLOCK {
            return Items { front: None, tail: Block(xs) };
        }
        // Cut from the end, so that nothing moves twice.
        let full = (xs.len() - 1) / BLOCK;
        let tail = Block(xs.split_off(full * BLOCK));
        let mut blocks: Vec<_> = (1..full).rev().map(|i| block(xs.split_off(i * BLOCK))).collect();
        // The first ones move too, out of memory for all of them.
        let mut first = Vec::with_capacity(BLOCK);
        first.append(&mut xs);
        blocks.push(block(first));
        blocks.reverse();
        Items { front: tree(&blocks), tail }
    }
}

impl std::ops::Index<usize> for Items {
    type Output = Value;
    fn index(&self, i: usize) -> &Value {
        self.get(i).unwrap_or_else(|| panic!("item {i} of a list of {}", self.len()))
    }
}

/// No items, for a value that is not a list (`as_list().unwrap_or_default()`).
impl Default for &Items {
    fn default() -> Self {
        static NONE: Items = Items { front: None, tail: Block(Vec::new()) };
        &NONE
    }
}

impl<'a> IntoIterator for &'a Items {
    type Item = &'a Value;
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

/// The items of a list in order, from either end.
#[derive(Clone)]
pub struct Iter<'a> {
    /// The block being read from its start.
    head: std::slice::Iter<'a, Value>,
    /// What is between the two, first to last, and how many items that is.
    between: VecDeque<&'a Node>,
    count: usize,
    /// The block being read from its end.
    back: std::slice::Iter<'a, Value>,
}

impl Iter<'_> {
    /// Go on to the next block, once `head` is read; false if there is none.
    #[cold]
    fn next_block(&mut self) -> bool {
        while let Some(n) = self.between.pop_front() {
            match n {
                Node::Block(b) => {
                    self.count -= b.0.len();
                    self.head = b.0.iter();
                    return true;
                }
                Node::Fork { left, right, .. } => {
                    self.between.push_front(right);
                    self.between.push_front(left);
                }
            }
        }
        self.head = std::mem::take(&mut self.back);
        self.head.len() > 0
    }

    /// The same from the end.
    #[cold]
    fn block_before(&mut self) -> bool {
        while let Some(n) = self.between.pop_back() {
            match n {
                Node::Block(b) => {
                    self.count -= b.0.len();
                    self.back = b.0.iter();
                    return true;
                }
                Node::Fork { left, right, .. } => {
                    self.between.push_back(left);
                    self.between.push_back(right);
                }
            }
        }
        self.back = std::mem::take(&mut self.head);
        self.back.len() > 0
    }
}

impl<'a> Iterator for Iter<'a> {
    type Item = &'a Value;

    #[inline]
    fn next(&mut self) -> Option<&'a Value> {
        loop {
            if let Some(v) = self.head.next() {
                return Some(v);
            }
            if !self.next_block() {
                return None;
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.head.len() + self.count + self.back.len();
        (n, Some(n))
    }

    #[inline]
    fn fold<B, F: FnMut(B, &'a Value) -> B>(mut self, first: B, mut f: F) -> B {
        let mut acc = first;
        loop {
            acc = std::mem::take(&mut self.head).fold(acc, &mut f);
            if !self.next_block() {
                return acc;
            }
        }
    }
}

impl DoubleEndedIterator for Iter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(v) = self.back.next_back() {
                return Some(v);
            }
            if !self.block_before() {
                return None;
            }
        }
    }
}

impl ExactSizeIterator for Iter<'_> {}

#[cfg(test)]
mod tests {
    use super::*;

    fn ints(xs: &Items) -> Vec<i64> {
        xs.iter().map(|v| v.as_int().unwrap()).collect()
    }

    fn of(xs: std::ops::Range<i64>) -> Items {
        Items::from(xs.map(Value::Int).collect::<Vec<_>>())
    }

    /// Every length and height is as said, blocks hold 1 to BLOCK items, and no fork leans.
    fn sound(xs: &Items) {
        fn node(n: &Node) -> (usize, u8, usize) {
            match n {
                Node::Block(b) => {
                    assert!((1..=BLOCK).contains(&b.0.len()), "a block of {}", b.0.len());
                    (b.0.len(), 0, 1)
                }
                Node::Fork { len, mid, height, left, right } => {
                    let (l, r) = (node(left), node(right));
                    assert_eq!((*len, *mid, *height), (l.0 + r.0, l.0, 1 + l.1.max(r.1)));
                    assert!(l.1.abs_diff(r.1) <= 1, "a fork of heights {} and {}", l.1, r.1);
                    (*len, *height, l.2 + r.2)
                }
            }
        }
        assert!(xs.tail.0.len() <= BLOCK);
        if let Some(f) = &xs.front {
            let (len, _, _) = node(f);
            assert_eq!(xs.len(), len + xs.tail.0.len());
            assert!(xs.len() > BLOCK, "{} items in a tree", xs.len());
        }
    }

    /// How many blocks a list is in.
    fn count(xs: &Items) -> usize {
        fn node(n: &Node) -> usize {
            match n {
                Node::Block(_) => 1,
                Node::Fork { left, right, .. } => node(left) + node(right),
            }
        }
        xs.front.as_deref().map_or(0, node) + 1
    }

    /// Numbers that look random and are the same every time.
    struct Draw(u64);
    impl Draw {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % n.max(1)
        }
    }

    #[test]
    fn a_list_does_as_a_vec_does() {
        let mut draw = Draw(7);
        let sizes = [0, 1, 2, 15, 16, 17, 63, 64, 65, 127, 128, 129, 200, 1000];
        let mut lists: Vec<(Items, Vec<i64>)> = vec![(Items::default(), vec![])];
        for round in 0..6000 {
            let (xs, model) = lists[draw.below(lists.len())].clone();
            let (ys, other) = lists[draw.below(lists.len())].clone();
            let n = draw.below(model.len() + 3);
            let i = draw.below(model.len());
            let (made, want) = match draw.below(9) {
                0 => {
                    let k = sizes[draw.below(sizes.len())] as i64;
                    (of(round..round + k), (round..round + k).collect())
                }
                1 | 2 => (xs.append(Value::Int(round)), model.iter().copied().chain([round]).collect()),
                3 => (xs.take(n), model.iter().copied().take(n).collect()),
                4 => (xs.skip(n), model.iter().copied().skip(n).collect()),
                5 => {
                    let i = draw.below(model.len() + 1);
                    let mut want = model;
                    want.insert(i, round);
                    (xs.insert(i, Value::Int(round)), want)
                }
                6 if !model.is_empty() => {
                    let mut want = model;
                    want[i] = round;
                    (xs.replace(i, Value::Int(round)), want)
                }
                7 if !model.is_empty() => {
                    let mut want = model;
                    want.remove(i);
                    (xs.remove(i), want)
                }
                _ if model.len() + other.len() < 5000 => (xs.concat(&ys), [model, other].concat()),
                _ => continue,
            };
            let want: Vec<i64> = want;
            sound(&made);
            assert_eq!((made.len(), made.is_empty(), ints(&made)), (want.len(), want.is_empty(), want.clone()));
            assert_eq!(made.iter().len(), want.len());
            assert_eq!(made.iter().rev().map(|v| v.as_int().unwrap()).collect::<Vec<_>>(), want.iter().rev().copied().collect::<Vec<_>>());
            let int = |v: Option<&Value>| v.and_then(Value::as_int);
            assert_eq!((int(made.first()), int(made.last())), (want.first().copied(), want.last().copied()));
            for _ in 0..4 {
                let i = draw.below(want.len() + 2);
                assert_eq!(int(made.get(i)), want.get(i).copied());
            }
            // From both ends at once, as far as where they meet.
            let (mut a, mut b) = (made.iter(), want.iter());
            while a.len() > 0 {
                let from_start = draw.below(2) == 0;
                let (x, y) = if from_start { (a.next(), b.next()) } else { (a.next_back(), b.next_back()) };
                assert_eq!(int(x), y.copied());
            }
            assert!(a.next().is_none() && a.next_back().is_none());
            if lists.len() < 40 {
                lists.push((made, want));
            } else {
                let i = draw.below(lists.len());
                lists[i] = (made, want);
            }
        }
    }

    #[test]
    fn a_list_changed_one_item_at_a_time_shares_and_stays_in_full_blocks() {
        // Built by adding, its blocks are full.
        let mut xs = Items::default();
        for i in 0..10_000 {
            xs = xs.append(Value::Int(i));
        }
        sound(&xs);
        assert_eq!(count(&xs), 10_000_usize.div_ceil(BLOCK));
        // Built by inserting anywhere, as std's Map does, they are half full at least on average.
        let (mut draw, mut ys, mut model) = (Draw(3), Items::default(), Vec::new());
        for i in 0..10_000 {
            let at = draw.below(model.len() + 1);
            ys = ys.take(at).append(Value::Int(i)).concat(&ys.skip(at));
            model.insert(at, i);
        }
        sound(&ys);
        assert_eq!(ints(&ys), model);
        assert!(count(&ys) <= 2 * 10_000 / BLOCK, "{} blocks", count(&ys));
        // One more item leaves nearly all of the list where it was.
        for more in [ys.take(5000).append(Value::Int(-1)).concat(&ys.skip(5000)), ys.insert(5000, Value::Int(-1))] {
            let same = ys.iter().zip(more.iter()).take(4000).filter(|(a, b)| std::ptr::eq(*a, *b)).count();
            assert_eq!(same, 4000);
        }
        // A list made by changes where it stands is as full, and stays so as items go.
        let (mut zs, mut model) = (Items::default(), Vec::new());
        for i in 0..10_000 {
            let at = draw.below(model.len() + 1);
            zs = zs.insert(at, Value::Int(i));
            model.insert(at, i);
        }
        sound(&zs);
        assert_eq!(ints(&zs), model);
        assert!(count(&zs) <= 2 * 10_000 / BLOCK, "{} blocks", count(&zs));
        while model.len() > 1000 {
            let at = draw.below(model.len());
            zs = zs.remove(at);
            model.remove(at);
        }
        sound(&zs);
        assert_eq!(ints(&zs), model);
        assert!(count(&zs) <= 1000 / SMALL, "{} blocks", count(&zs));
    }
}
