//! Incremental bounding spans for the buffer views of one descriptor heap
//! (`LVINUX_INDEX_HEAP_SPANS`): each host copy's span is kept up to date as
//! the slots that show it change, in place of joining every slot's range anew
//! at every pass (the fork measured 118,000 views of 4,200 copies, 4 ms a
//! frame).
//!
//! Ported from longroad `87feabe`, which ported it from mandy `d367675c`
//! ("index heap buffer spans as slots change"; Series X, RX 6800: the frame
//! median 4.8 ms shorter by turns), GPL-3.0. On the fork's rig (RTX 5080,
//! 5950X, 4 s turns over 41 cycles, 2026-12-02) the spans fell from 2.9 to
//! 0.7 ms a frame, the slots from 4.7 to 4.0 and the wait at the lists' close
//! from 2.0 to 1.0, lower in every cycle; the frame the same. Our legacy arm
//! is an index+dense [`super::HeapRanges`], not the fork's `Vec<Option<…>>`:
//! with the switch off the storage and the join are exactly as before.
//!
//! [`PARTS`] must stay `HEAP_ROUND`: the transposition here and
//! `HostHeap::buffer_slots_of`'s `slot % parts` both derive from it.
use super::{PARTS, Span, copy_key};
use crate::host::ByCopy;

const NONE: u32 = u32::MAX;
// A slot is either vacant (0) or contains a member index plus one. The top
// bit marks a slot that was seen in the part we are currently looking at.
const SEEN: u32 = 1 << 31;

#[derive(Default)]
struct Part {
    slots: Vec<u32>,
    revisiting: bool,
}

#[derive(Clone, Copy)]
struct Member {
    copy: u32,
    previous: u32,
    next: u32,
    from: u64,
    to: u64,
}

struct CopySpan<T> {
    span: Span<T>,
    head: u32,
    low_count: u32,
    high_count: u32,
    dirty: bool,
}

impl<T> CopySpan<T> {
    fn include(&mut self, from: u64, to: u64) {
        if self.dirty {
            return;
        }
        if from < self.span.1 {
            self.span.1 = from;
            self.low_count = 0;
        }
        if self.span.2 < to {
            self.span.2 = to;
            self.high_count = 0;
        }
        self.low_count += u32::from(from == self.span.1);
        self.high_count += u32::from(to == self.span.2);
    }

    fn exclude(&mut self, from: u64, to: u64) {
        if self.dirty {
            return;
        }
        self.low_count -= u32::from(from == self.span.1);
        self.high_count -= u32::from(to == self.span.2);
        self.dirty = self.low_count == 0 || self.high_count == 0;
    }
}

/// Slots contain only compact membership indices. Each live copy owns one
/// reference, and its members form a list so losing a unique endpoint only
/// revisits the slots of that copy. Indices are reused after unlinking.
pub(super) struct IndexedSweep<T> {
    parts: [Part; PARTS],
    members: Vec<Member>,
    vacant_members: Vec<u32>,
    copies: Vec<Option<CopySpan<T>>>,
    vacant_copies: Vec<u32>,
    by_copy: ByCopy<u32>,
    views: u32,
}

impl<T> Default for IndexedSweep<T> {
    fn default() -> Self {
        Self {
            parts: std::array::from_fn(|_| Part::default()),
            members: Vec::new(),
            vacant_members: Vec::new(),
            copies: Vec::new(),
            vacant_copies: Vec::new(),
            by_copy: ByCopy::default(),
            views: 0,
        }
    }
}

impl<T> IndexedSweep<T> {
    pub(super) fn clear(&mut self) {
        for part in &mut self.parts {
            part.slots.clear();
            part.revisiting = false;
        }
        self.members.clear();
        self.vacant_members.clear();
        self.copies.clear();
        self.vacant_copies.clear();
        self.by_copy.clear();
        self.views = 0;
    }

    /// Retain the old memberships until the part is read again. At the end
    /// of the pass, remove precisely the ones that were not seen anew.
    pub(super) fn forget_part(&mut self, part: u32) {
        let part = &mut self.parts[part as usize];
        if part.revisiting {
            for slot in &mut part.slots {
                *slot &= !SEEN;
            }
        }
        part.revisiting = true;
    }

    pub(super) fn set(&mut self, slot: u32, range: Option<Span<T>>) {
        let p = slot as usize % PARTS;
        let at = slot as usize / PARTS;
        let mark = if self.parts[p].revisiting { SEEN } else { 0 };
        let old = self.parts[p].slots.get(at).copied().unwrap_or(0) & !SEEN;
        let Some((owner, from, to)) = range else {
            if old != 0 {
                self.parts[p].slots[at] = 0;
                self.unlink(old - 1);
            }
            return;
        };

        if old != 0 {
            let member = &mut self.members[(old - 1) as usize];
            let copy = self.copies[member.copy as usize].as_mut().unwrap();
            if std::sync::Arc::ptr_eq(&copy.span.0, &owner) {
                if (member.from, member.to) != (from, to) {
                    copy.exclude(member.from, member.to);
                    (member.from, member.to) = (from, to);
                    copy.include(from, to);
                }
                self.parts[p].slots[at] = old | mark;
                return;
            }
            self.unlink(old - 1);
        }
        let member = self.link(owner, from, to);
        let slots = &mut self.parts[p].slots;
        if slots.len() <= at {
            slots.resize(at + 1, 0);
        }
        slots[at] = (member + 1) | mark;
    }

    fn link(&mut self, owner: std::sync::Arc<T>, from: u64, to: u64) -> u32 {
        let copies = &mut self.copies;
        let vacant = &mut self.vacant_copies;
        let copy = *self.by_copy.entry(copy_key(&owner)).or_insert_with(|| {
            let new = CopySpan {
                span: (owner, u64::MAX, 0),
                head: NONE,
                low_count: 0,
                high_count: 0,
                dirty: false,
            };
            if let Some(id) = vacant.pop() {
                copies[id as usize] = Some(new);
                id
            } else {
                let id = u32::try_from(copies.len()).expect("too many heap buffer copies");
                copies.push(Some(new));
                id
            }
        });
        let span = copies[copy as usize].as_mut().unwrap();
        let node = Member {
            copy,
            previous: NONE,
            next: span.head,
            from,
            to,
        };
        let index = if let Some(index) = self.vacant_members.pop() {
            self.members[index as usize] = node;
            index
        } else {
            let index = u32::try_from(self.members.len()).expect("too many heap views");
            assert!(index < SEEN - 1, "too many addressable heap views");
            self.members.push(node);
            index
        };
        if span.head != NONE {
            self.members[span.head as usize].previous = index;
        }
        span.head = index;
        span.include(from, to);
        self.views += 1;
        index
    }

    fn unlink(&mut self, index: u32) {
        let member = self.members[index as usize];
        let slot = &mut self.copies[member.copy as usize];
        let copy = slot.as_mut().unwrap();
        if member.previous == NONE {
            copy.head = member.next;
        } else {
            self.members[member.previous as usize].next = member.next;
        }
        if member.next != NONE {
            self.members[member.next as usize].previous = member.previous;
        }
        if copy.head == NONE {
            self.by_copy.remove(&copy_key(&copy.span.0));
            *slot = None;
            self.vacant_copies.push(member.copy);
        } else {
            copy.exclude(member.from, member.to);
        }
        self.vacant_members.push(index);
        self.views -= 1;
    }

    /// Reconstruct the observed slots for a diagnostic switch of backends.
    /// Finish a partially revisited part first so removed views stay absent.
    #[cfg(any(test, feature = "diagnostics", feature = "ab"))]
    pub(super) fn take_slots(&mut self, mut visit: impl FnMut(u32, Span<T>)) {
        self.finish();
        for (part_index, part) in self.parts.iter().enumerate() {
            for (row, &slot) in part.slots.iter().enumerate().filter(|(_, slot)| **slot != 0) {
                let member = &self.members[(slot - 1) as usize];
                let copy = self.copies[member.copy as usize].as_ref().expect("live member has a copy");
                visit((row * PARTS + part_index) as u32, (copy.span.0.clone(), member.from, member.to));
            }
        }
    }

    /// The slots whose live copy `f` picks, as the slots a pass would have
    /// looked at: a part forgotten for this pass (and not set again since)
    /// shows nothing, as its cells are about to be unlinked.
    pub(super) fn slots_where(&self, f: impl Fn(&std::sync::Arc<T>) -> bool) -> Vec<u32> {
        let mut slots = Vec::new();
        for (part_index, part) in self.parts.iter().enumerate() {
            for (row, &cell) in part.slots.iter().enumerate() {
                let index = cell & !SEEN;
                if index == 0 || (part.revisiting && cell & SEEN == 0) {
                    continue;
                }
                let member = &self.members[(index - 1) as usize];
                let copy = self.copies[member.copy as usize].as_ref().expect("live member has a copy");
                if f(&copy.span.0) {
                    slots.push((row * PARTS + part_index) as u32);
                }
            }
        }
        slots.sort_unstable();
        slots
    }

    pub(super) fn finish(&mut self) {
        for p in 0..PARTS {
            if !std::mem::take(&mut self.parts[p].revisiting) {
                continue;
            }
            for at in 0..self.parts[p].slots.len() {
                let slot = &mut self.parts[p].slots[at];
                if *slot & SEEN != 0 {
                    *slot &= !SEEN;
                } else if *slot != 0 {
                    let member = std::mem::take(slot) - 1;
                    self.unlink(member);
                }
            }
        }
        for copy in self.copies.iter_mut().flatten() {
            if !copy.dirty {
                continue;
            }
            (copy.span.1, copy.span.2) = (u64::MAX, 0);
            (copy.low_count, copy.high_count, copy.dirty) = (0, 0, false);
            let mut index = copy.head;
            while index != NONE {
                let member = self.members[index as usize];
                copy.include(member.from, member.to);
                index = member.next;
            }
        }
    }

    pub(super) fn views(&self) -> u32 {
        self.views
    }

    pub(super) fn len(&self) -> usize {
        self.by_copy.len()
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &Span<T>> {
        self.copies.iter().flatten().map(|copy| &copy.span)
    }

    #[cfg(test)]
    pub(super) fn storage(&self) -> (usize, usize) {
        use std::mem::size_of;
        let vectors = self
            .parts
            .iter()
            .map(|p| p.slots.capacity() * size_of::<u32>())
            .sum::<usize>()
            + self.members.capacity() * size_of::<Member>()
            + self.vacant_members.capacity() * size_of::<u32>()
            + self.copies.capacity() * size_of::<Option<CopySpan<T>>>()
            + self.vacant_copies.capacity() * size_of::<u32>();
        (size_of::<Self>() + vectors, self.by_copy.capacity())
    }
}

#[cfg(test)]
mod tests {
    use super::{IndexedSweep, PARTS, Span, copy_key};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn spans<T>(sweep: &IndexedSweep<T>) -> Vec<(usize, u64, u64)> {
        let mut all: Vec<(usize, u64, u64)> =
            sweep.values().map(|(copy, from, to)| (copy_key(copy), *from, *to)).collect();
        all.sort_unstable();
        all
    }

    /// A copy shown at both ends of a span loses the slots of one part (not
    /// set again): the dirty span is recomputed from its remaining members.
    #[test]
    fn a_forgotten_unwritten_slot_shrinks_its_copy_span() {
        let copy = Arc::new(7u32);
        let mut sweep = IndexedSweep::default();
        for slot in 0..10u32 {
            sweep.set(slot, Some((copy.clone(), 0, 10)));
        }
        for slot in 100..110u32 {
            sweep.set(slot, Some((copy.clone(), 100, 110)));
        }
        for part in 4..=13u32 {
            sweep.forget_part(part);
        }
        for slot in 0..10u32 {
            sweep.set(slot, Some((copy.clone(), 0, 10)));
        }
        sweep.finish();
        let spans: Vec<_> = sweep.values().collect();
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].1, spans[0].2), (0, 10), "a span kept a slot that no longer shows");
        assert_eq!(sweep.views(), 10);
    }

    /// Many slots on one copy are one span, keyed by the copy's address; a
    /// slot moved to another copy makes a second.
    #[test]
    fn a_copy_in_many_slots_is_one_span() {
        let one = Arc::new(1u32);
        let other = Arc::new(2u32);
        let mut sweep = IndexedSweep::default();
        sweep.set(0, Some((one.clone(), 0, 4)));
        sweep.set(1, Some((one.clone(), 2, 9)));
        sweep.set(2, Some((one.clone(), 1, 3)));
        sweep.finish();
        assert_eq!(sweep.len(), 1);
        assert_eq!(sweep.views(), 3);
        let spans: Vec<_> = sweep.values().collect();
        assert_eq!((spans[0].1, spans[0].2), (0, 9));
        assert!(
            sweep.storage().0 > std::mem::size_of::<IndexedSweep<u32>>(),
            "no room is kept for the views"
        );
        sweep.set(1, Some((other.clone(), 2, 9)));
        sweep.finish();
        assert_eq!(sweep.len(), 2);
        assert_eq!(sweep.views(), 3);
        let mut all: Vec<(u64, u64)> = sweep.values().map(|(_, from, to)| (*from, *to)).collect();
        all.sort_unstable();
        assert_eq!(all, [(0, 4), (2, 9)]);
    }

    /// Setting a slot again with the same copy keeps its member, and with
    /// another copy unlinks the old one: one view either way.
    #[test]
    fn setting_a_slot_again_keeps_one_member() {
        let first = Arc::new(1u32);
        let second = Arc::new(2u32);
        let mut sweep = IndexedSweep::default();
        for _ in 0..3 {
            sweep.set(5, Some((first.clone(), 4, 8)));
        }
        assert_eq!(sweep.views(), 1);
        sweep.set(5, Some((second.clone(), 0, 9)));
        assert_eq!(sweep.views(), 1, "the old copy kept its member");
        sweep.finish();
        assert_eq!(sweep.len(), 1);
        let spans: Vec<_> = sweep.values().collect();
        assert!(Arc::ptr_eq(&spans[0].0, &second));
        assert_eq!((spans[0].1, spans[0].2), (0, 9));
    }

    /// Clearing a copy's only slot removes its span, and a clear followed by
    /// a whole round of sets brings the spans back.
    #[test]
    fn clearing_a_slot_removes_its_span() {
        let copy = Arc::new(1u32);
        let mut sweep = IndexedSweep::default();
        sweep.set(3, Some((copy.clone(), 10, 20)));
        sweep.set(3, None);
        sweep.finish();
        assert_eq!(sweep.len(), 0);
        assert_eq!(sweep.views(), 0);
        assert_eq!(sweep.values().count(), 0);
        // The all-pass restore.
        sweep.clear();
        for slot in [0u32, 16, 32] {
            sweep.set(slot, Some((copy.clone(), 0, 4)));
        }
        sweep.finish();
        assert_eq!(sweep.len(), 1);
        assert_eq!(sweep.views(), 3);
        let spans: Vec<_> = sweep.values().collect();
        assert_eq!((spans[0].1, spans[0].2), (0, 4));
    }

    /// The slots taken over for a backend turn are the ones observed, keyed
    /// `row * PARTS + part`; a forgotten slot is not among them, and a
    /// replay of the taken slots gives the same spans.
    #[test]
    fn take_slots_turns_the_backend_without_losing_a_view() {
        let copies: Vec<Arc<u32>> = (0..3).map(Arc::new).collect();
        let mut sweep = IndexedSweep::default();
        let writes = [
            (0u32, 0usize, 0u64, 4u64),
            (17, 1, 8, 12),
            (34, 2, 16, 20),
            (100, 0, 24, 28),
            (5, 2, 32, 36),
        ];
        for &(slot, copy, from, to) in &writes {
            sweep.set(slot, Some((copies[copy].clone(), from, to)));
        }
        // Part 1 is being looked at again; its slot was not set since.
        sweep.forget_part(1);
        let mut taken: Vec<(u32, Span<u32>)> = Vec::new();
        sweep.take_slots(|slot, span| taken.push((slot, span)));
        let mut keys: Vec<u32> = taken.iter().map(|&(slot, _)| slot).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec![0, 5, 34, 100], "the row * PARTS + part inversion");
        let at = |slot: u32| taken.iter().find(|&&(s, _)| s == slot).expect("slot not taken").1.clone();
        assert_eq!((at(100).1, at(100).2), (24, 28));
        assert!(taken.iter().all(|&(slot, _)| slot != 17), "a forgotten slot was taken over");
        let mut replayed = IndexedSweep::default();
        for (slot, (copy, from, to)) in &taken {
            replayed.set(*slot, Some((copy.clone(), *from, *to)));
        }
        replayed.finish();
        assert_eq!(spans(&replayed), spans(&sweep));
        // And the reverse: the replay's slots are the ones taken again.
        let mut again: Vec<u32> = Vec::new();
        replayed.take_slots(|slot, _| again.push(slot));
        again.sort_unstable();
        assert_eq!(again, keys);
    }

    /// Pass after pass of random writes, parts forgotten, clears and
    /// finishes: the kept spans are the join over the slots a pass would
    /// have looked at, and `views` is the number of those slots.
    #[test]
    fn random_passes_match_a_map() {
        let copies: Vec<Arc<u32>> = (0..16).map(Arc::new).collect();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = |n: usize| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n
        };
        const SLOTS: u32 = 256;
        let mut sweep = IndexedSweep::default();
        let mut map: BTreeMap<u32, Span<u32>> = BTreeMap::new();
        let pick = |random: &mut dyn FnMut(usize) -> usize| -> Option<Span<u32>> {
            (random(5) != 0).then(|| {
                let from = random(1 << 16) as u64;
                (copies[random(copies.len())].clone(), from, from + 1 + random(4096) as u64)
            })
        };
        fn apply(
            sweep: &mut IndexedSweep<u32>,
            map: &mut BTreeMap<u32, Span<u32>>,
            slot: u32,
            range: Option<Span<u32>>,
        ) {
            match range {
                Some(range) => {
                    sweep.set(slot, Some(range.clone()));
                    map.insert(slot, range);
                }
                None => {
                    sweep.set(slot, None);
                    map.remove(&slot);
                }
            }
        }
        fn join(map: &BTreeMap<u32, Span<u32>>) -> Vec<(usize, u64, u64)> {
            let mut joined: BTreeMap<usize, (u64, u64)> = BTreeMap::new();
            for (copy, from, to) in map.values() {
                let span = joined.entry(copy_key(copy)).or_insert((*from, *to));
                (span.0, span.1) = (span.0.min(*from), span.1.max(*to));
            }
            joined.into_iter().map(|(k, (a, b))| (k, a, b)).collect()
        }
        for pass in 0..200u32 {
            if pass % 17 == 0 {
                sweep.clear();
                map.clear();
                for slot in (0..SLOTS).step_by(3) {
                    let range = pick(&mut random);
                    apply(&mut sweep, &mut map, slot, range);
                }
            } else {
                let part = pass % PARTS as u32;
                sweep.forget_part(part);
                map.retain(|slot, _| slot % PARTS as u32 != part);
                for slot in (0..SLOTS).filter(|slot| slot % PARTS as u32 == part) {
                    if random(6) != 0 {
                        let range = pick(&mut random);
                        apply(&mut sweep, &mut map, slot, range);
                    }
                }
                for _ in 0..random(20) {
                    let slot = random(SLOTS as usize) as u32;
                    let range = pick(&mut random);
                    apply(&mut sweep, &mut map, slot, range);
                }
            }
            sweep.finish();
            assert_eq!(spans(&sweep), join(&map), "pass {pass}");
            assert_eq!(sweep.views(), map.len() as u32, "views at pass {pass}");
        }
    }
}
