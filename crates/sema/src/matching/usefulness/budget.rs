//! What the checks of one `match` may spend (RFC-0008 §4.4 #3).
//!
//! Every step the checks take, and every word of memory they allocate, is
//! paid for out of one [`Budget`], at [`Budget::charge`], before it is
//! taken; past [`MAX_WORK`] the checks stop before taking more. The lists
//! and maps the search builds are [`Paid`] and [`PaidMap`]: only a budget
//! makes one, and one grows only by paying for the room first, so the
//! limit bounds both the time and the memory of the checks. A scan of the
//! source, `crates/sema/tests/match_allocations.rs`, keeps the rest of the
//! checks from allocating any other way.

use std::borrow::Borrow;
use std::cell::Cell;
use std::collections::HashMap;
use std::collections::hash_map::IterMut;
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// The most work the checks of one `match` may take: a unit per step of
/// the search, per row a step looks at, and per word of memory allocated.
pub(crate) const MAX_WORK: usize = 10_000_000;

/// The checks of a `match` would take more than [`MAX_WORK`]: what they
/// were to decide is not known.
#[derive(Debug)]
pub(crate) struct TooComplex;

/// What a check finds, unless it runs out of work.
pub(crate) type Checked<T> = Result<T, TooComplex>;

/// The memory paid for out of a budget, in words.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Usage {
    /// All that was paid for.
    pub(crate) allocated: usize,
    /// What the lists and maps paid for hold now.
    pub(crate) held: usize,
    /// The most they held at once.
    pub(crate) peak_held: usize,
}

/// The usage a budget shares with its lists and maps: each gives back
/// what it holds when it is dropped.
struct Meter(Rc<Cell<Usage>>);

impl Meter {
    fn share(&self) -> Meter {
        Meter(Rc::clone(&self.0))
    }

    fn take(&self, words: usize) {
        let mut usage = self.0.get();
        usage.allocated = usage.allocated.saturating_add(words);
        usage.held = usage.held.saturating_add(words);
        usage.peak_held = usage.peak_held.max(usage.held);
        self.0.set(usage);
    }

    fn give(&self, words: usize) {
        let mut usage = self.0.get();
        usage.held = usage.held.saturating_sub(words);
        self.0.set(usage);
    }
}

/// The work the checks of one `match` may still take.
pub(crate) struct Budget {
    spent: usize,
    limit: usize,
    meter: Meter,
}

impl Budget {
    pub(crate) fn new(limit: usize) -> Budget {
        Budget {
            spent: 0,
            limit,
            meter: Meter(Rc::new(Cell::new(Usage::default()))),
        }
    }

    /// Counts `amount` of work; past the limit, the checks give up. Every
    /// step and every allocation of the checks is counted here, before it
    /// is taken.
    pub(crate) fn charge(&mut self, amount: usize) -> Checked<()> {
        self.spent = self.spent.saturating_add(amount);
        if self.spent > self.limit {
            return Err(TooComplex);
        }
        Ok(())
    }

    /// Gives up as [`Budget::charge`] does when that would, and counts
    /// nothing otherwise.
    pub(crate) fn afford(&mut self, amount: usize) -> Checked<()> {
        if self.spent.saturating_add(amount) > self.limit {
            return self.charge(amount);
        }
        Ok(())
    }

    /// The bytes of text that the work which can still be taken pays for.
    pub(crate) fn left_bytes(&self) -> usize {
        self.limit
            .saturating_sub(self.spent)
            .saturating_mul(size_of::<usize>())
    }

    /// The work counted so far.
    #[cfg(test)]
    pub(crate) fn spent(&self) -> usize {
        self.spent
    }

    #[cfg(test)]
    pub(crate) fn usage(&self) -> Usage {
        self.meter.0.get()
    }

    /// An empty list, which takes no memory until it grows.
    pub(crate) fn list<T>(&self) -> Paid<T> {
        Paid {
            items: Vec::new(),
            paid: 0,
            meter: self.meter.share(),
        }
    }

    /// A list of `items`, paid for before it is built.
    pub(crate) fn list_of<I>(&mut self, items: I) -> Checked<Paid<I::Item>>
    where
        I: IntoIterator,
        I::IntoIter: ExactSizeIterator,
    {
        let mut list = self.list();
        list.add_all(self, items)?;
        Ok(list)
    }

    /// An empty map, which takes no memory until it grows.
    pub(crate) fn map<K, V>(&self) -> PaidMap<K, V> {
        PaidMap {
            map: HashMap::new(),
            paid: 0,
            meter: self.meter.share(),
        }
    }
}

/// The words one value of `T` takes, at least one.
pub(in crate::matching) fn words_of<T>() -> usize {
    size_of::<T>().div_ceil(size_of::<usize>()).max(1)
}

/// The words `bytes` bytes of text take.
pub(in crate::matching) fn text_words(bytes: usize) -> usize {
    bytes.div_ceil(size_of::<usize>())
}

/// The words of the table a map allocates for room for `room` entries of
/// `T`: four slots for up to three, eight for up to seven, else a slot for
/// every seven eighths of an entry rounded up to a power of two; and a
/// control byte per slot, and sixteen.
fn table_words<T>(room: usize) -> usize {
    let slots = match room {
        0 => return 0,
        1..=3 => 4,
        4..=7 => 8,
        _ => (room.saturating_mul(8) / 7).next_power_of_two(),
    };
    slots
        .saturating_mul(words_of::<T>())
        .saturating_add(slots.div_ceil(size_of::<usize>()))
        .saturating_add(2)
}

/// A list whose memory was paid for, out of a [`Budget`], before it was
/// allocated.
pub(crate) struct Paid<T> {
    items: Vec<T>,
    /// How many items its memory was paid for.
    paid: usize,
    meter: Meter,
}

impl<T> Paid<T> {
    /// Makes room for `more` items, paying for it first: for as much as it
    /// needs, or twice what it has, so that adding the items one at a time
    /// costs a constant amount each.
    fn room(&mut self, budget: &mut Budget, more: usize) -> Checked<()> {
        let needed = self.items.len().saturating_add(more);
        if needed <= self.paid {
            return Ok(());
        }
        let room = needed.max(self.paid.saturating_mul(2));
        let words = (room - self.paid).saturating_mul(words_of::<T>());
        budget.charge(words)?;
        self.meter.take(words);
        self.items.reserve_exact(room - self.items.len());
        self.paid = room;
        Ok(())
    }

    pub(crate) fn add(&mut self, budget: &mut Budget, item: T) -> Checked<()> {
        self.room(budget, 1)?;
        self.items.push(item);
        Ok(())
    }

    /// Adds `items`, paying for all of them first.
    pub(crate) fn add_all<I>(&mut self, budget: &mut Budget, items: I) -> Checked<()>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        let items = items.into_iter();
        self.room(budget, items.len())?;
        for item in items {
            // Paid for already, unless the iterator yields more than it said.
            self.add(budget, item)?;
        }
        Ok(())
    }

    pub(crate) fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }

    /// Drops the items past the first `len`, keeping the room they took.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.items.truncate(len);
    }

    pub(crate) fn dedup(&mut self)
    where
        T: PartialEq,
    {
        self.items.dedup();
    }

    /// The last `count` items, moved into a list of their own.
    pub(crate) fn split_last(&mut self, budget: &mut Budget, count: usize) -> Checked<Paid<T>> {
        let at = self.items.len().saturating_sub(count);
        let mut last = Paid {
            items: Vec::new(),
            paid: 0,
            meter: self.meter.share(),
        };
        last.room(budget, self.items.len() - at)?;
        last.items.extend(self.items.drain(at..));
        Ok(last)
    }

    /// A copy, paid for before it is made.
    pub(crate) fn copy(&self, budget: &mut Budget) -> Checked<Paid<T>>
    where
        T: Copy,
    {
        let mut copy = Paid {
            items: Vec::new(),
            paid: 0,
            meter: self.meter.share(),
        };
        copy.add_all(budget, self.items.iter().copied())?;
        Ok(copy)
    }
}

impl<T> Deref for Paid<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.items
    }
}

impl<T> DerefMut for Paid<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.items
    }
}

impl<T> Borrow<[T]> for Paid<T> {
    fn borrow(&self) -> &[T] {
        &self.items
    }
}

impl<T: PartialEq> PartialEq for Paid<T> {
    fn eq(&self, other: &Paid<T>) -> bool {
        self.items == other.items
    }
}

impl<T: Eq> Eq for Paid<T> {}

impl<T: Hash> Hash for Paid<T> {
    /// As the slice of its items hashes, which it borrows as.
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.items.as_slice().hash(state);
    }
}

impl<T> Drop for Paid<T> {
    fn drop(&mut self) {
        self.meter.give(self.paid.saturating_mul(words_of::<T>()));
    }
}

/// A map whose memory was paid for, out of a [`Budget`], before it was
/// allocated: when it is full, for a table of twice the room.
pub(crate) struct PaidMap<K, V> {
    map: HashMap<K, V>,
    /// How many entries its memory was paid for.
    paid: usize,
    meter: Meter,
}

impl<K: Eq + Hash, V> PaidMap<K, V> {
    pub(crate) fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.map.get(key)
    }

    pub(crate) fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.map.get_mut(key)
    }

    pub(crate) fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.map.contains_key(key)
    }

    pub(crate) fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        self.map.iter_mut()
    }

    /// Puts `value` at `key`, paying first for room when the map is full.
    pub(crate) fn put(&mut self, budget: &mut Budget, key: K, value: V) -> Checked<Option<V>> {
        if self.map.len() >= self.paid && !self.map.contains_key(&key) {
            let room = self.paid.saturating_mul(2).max(3);
            let words =
                table_words::<(K, V)>(room).saturating_sub(table_words::<(K, V)>(self.paid));
            budget.charge(words)?;
            self.meter.take(words);
            self.map.reserve(room - self.map.len());
            self.paid = room;
        }
        Ok(self.map.insert(key, value))
    }
}

impl<K, V> Drop for PaidMap<K, V> {
    fn drop(&mut self) {
        self.meter.give(table_words::<(K, V)>(self.paid));
    }
}
