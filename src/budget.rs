//! The memory that the lists of one report share
//! ([`crate::Options::max_retained_bytes`]).

use std::cell::Cell;
use std::rc::Rc;

/// The bytes that are left. Every list takes from the same ones before it grows, so
/// their sum is bounded whichever of them a recording fills.
#[derive(Debug, Default, Clone)]
pub(crate) struct Budget(Rc<State>);

#[derive(Debug, Default)]
struct State {
    left: Cell<usize>,
    is_exhausted: Cell<bool>,
}

impl Budget {
    pub(crate) fn new(bytes: usize) -> Self {
        let budget = Self::default();
        budget.0.left.set(bytes);
        budget
    }

    pub(crate) fn left(&self) -> usize {
        self.0.left.get()
    }

    /// Whether something did not fit.
    pub(crate) fn is_exhausted(&self) -> bool {
        self.0.is_exhausted.get()
    }

    /// Takes all of the bytes or none.
    pub(crate) fn take(&self, bytes: usize) -> bool {
        let left = self.left().checked_sub(bytes);
        match left {
            Some(left) => self.0.left.set(left),
            None => self.0.is_exhausted.set(true),
        }
        left.is_some()
    }

    /// Makes room for `n` more values in a list. Takes the bytes of the whole new
    /// capacity and `extra`, which is for what the values own or need elsewhere.
    pub(crate) fn reserve<T>(&self, list: &mut Vec<T>, n: usize, extra: usize) -> bool {
        let free = list.capacity() - list.len();
        let mut more = n.saturating_sub(free);
        if more > 0 && !list.is_empty() {
            // Twice as long while it is short and copying it costs more than the free
            // places. Near the end by half of what is left, so that the list grows in
            // few steps and the others still get some.
            const SHORT: usize = 1 << 20;
            let ahead = match size_of_val(&list[..]) < SHORT {
                true => list.len(),
                false => list.len() / 2,
            };
            let half = self.left() / size_of::<T>().max(1) / 2;
            more = more.max(ahead.max(4).min(half));
        }
        let fits = self.take(more.saturating_mul(size_of::<T>()).saturating_add(extra));
        if fits && more > 0 {
            list.reserve_exact(free + more);
        }
        fits
    }

    /// Appends a value if there is room ([`Self::reserve`]).
    pub(crate) fn push<T>(&self, list: &mut Vec<T>, value: T, extra: usize) -> bool {
        let fits = self.reserve(list, 1, extra);
        if fits {
            list.push(value);
        }
        fits
    }
}

/// Bytes for one more entry of a [`std::collections::BTreeMap`]. Its nodes can be half
/// empty.
pub(crate) const fn map_entry<K, V>() -> usize {
    2 * size_of::<(K, V)>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_take_their_capacity_from_one_budget() {
        let budget = Budget::new(10_000);
        let (mut words, mut bytes) = (Vec::<u64>::new(), Vec::<u8>::new());
        while budget.push(&mut words, 0, 3) & budget.push(&mut bytes, 0, 0) {}
        let used = 8 * words.capacity() + 3 * words.len() + bytes.capacity();
        assert_eq!(used + budget.left(), 10_000);
        assert!(budget.is_exhausted() && budget.left() < 16);
        assert!(words.len() > 600);
    }

    #[test]
    fn what_does_not_fit_takes_nothing() {
        let budget = Budget::new(64);
        let mut list = Vec::<u64>::new();
        assert!(!budget.reserve(&mut list, 9, 0) && !budget.reserve(&mut list, 1, usize::MAX));
        assert_eq!((list.capacity(), budget.left()), (0, 64));
        assert!(budget.reserve(&mut list, 8, 0));
        assert_eq!((list.capacity(), budget.left()), (8, 0));
        list.extend([0; 8]);
        assert!(!budget.push(&mut list, 0, 0));
        assert_eq!(list.len(), 8);
    }
}
