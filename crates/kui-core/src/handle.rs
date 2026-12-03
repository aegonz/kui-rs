//! Handles: slab leases with generation ids that recycle.
//!
//! A [`Handle<T>`] names one slot of an id space by the slot's index and
//! the generation of its occupant. Freeing a slot puts its index on a free
//! list, and the next lease of that index carries the next generation. So:
//! - the id space never holds more indices than were ever live at once
//!   (plus retired ones, below): churn at a steady size reuses indices
//!   instead of growing the space;
//! - a handle kept past its occupant's end never matches the next
//!   occupant. Every lookup compares generations, so a stale handle reads
//!   nothing instead of aliasing the new value.
//!
//! Generations start at 1 and never wrap. A slot whose generation has
//! reached `u32::MAX` is retired when it is freed: its index is never
//! leased again, so no (index, generation) pair is ever handed out twice.
//! A slot is retired only after about four billion leases.
//!
//! [`Ids<T>`] is the id space alone, for tables that keep their values in
//! columns of their own (the node table). [`Slab<T>`] adds one value per
//! slot. Neither allocates once its slots exist: a lease that reuses an
//! index writes in place.
//!
//! In a release build a handle carries no identity of the space it came
//! from: another space of the same `T` with a live slot at the same index
//! and generation answers it too. Keep each handle with the table that made
//! it. A debug build tags each space and its handles, so a handle
//! from another space answers nothing there, as a stale one does; the tag
//! takes no part in equality, hashing or order, and a release build has no
//! tag at all.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::num::NonZeroU32;

/// A lease on one slot of an id space: the slot's index and its
/// occupant's generation.
///
/// It is `Copy`, compares by (index, generation), and names a `T` only as
/// a type: it holds no reference, so it is `Send` and `Sync` whatever `T`
/// is. In a release build `Option<Handle<T>>` is as small as the handle (8
/// bytes), because a generation is never 0; a debug build adds the space's
/// tag.
pub struct Handle<T> {
    index: u32,
    generation: NonZeroU32,
    /// The space that leased it (debug builds only; 0 for none).
    #[cfg(debug_assertions)]
    tag: u32,
    marker: PhantomData<fn() -> T>,
}

impl<T> Handle<T> {
    const fn new(index: u32, generation: NonZeroU32, tag: u32) -> Self {
        #[cfg(not(debug_assertions))]
        let _ = tag;
        Self {
            index,
            generation,
            #[cfg(debug_assertions)]
            tag,
            marker: PhantomData,
        }
    }

    /// The slot's index: dense, and below the id space's slot count.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.index
    }

    /// The generation of the occupant this handle names (at least 1).
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation.get()
    }

    /// Slot `index` at generation 1, from no space (a unit test's id).
    #[cfg(test)]
    pub(crate) const fn for_test(index: u32) -> Self {
        Self::new(index, NonZeroU32::MIN, 0)
    }

    /// The same slot and generation (and debug tag), named as a `U`: the
    /// read edges keep a memo's handle where a node's goes.
    pub(crate) const fn cast<U>(self) -> Handle<U> {
        Handle {
            index: self.index,
            generation: self.generation,
            #[cfg(debug_assertions)]
            tag: self.tag,
            marker: PhantomData,
        }
    }
}

impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Handle<T> {}

impl<T> PartialEq for Handle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && self.generation == other.generation
    }
}

impl<T> Eq for Handle<T> {}

impl<T> PartialOrd for Handle<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> Ord for Handle<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.index, self.generation).cmp(&(other.index, other.generation))
    }
}

impl<T> Hash for Handle<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.index.hash(state);
        self.generation.hash(state);
    }
}

impl<T> fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Handle({}v{})", self.index, self.generation)
    }
}

/// The next id space's tag (debug builds): every space gets its own on its
/// first lease, so a handle names the space that leased it.
#[cfg(debug_assertions)]
fn next_tag() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The link of a slot that is leased.
const OCCUPIED: u32 = u32::MAX;
/// The end of the free list.
const END: u32 = u32::MAX - 1;
/// The link of a slot that will never be leased again.
const RETIRED: u32 = u32::MAX - 2;

/// One slot: its generation (the occupant's, or the last occupant's while
/// it is free) and its link (`OCCUPIED`, `RETIRED`, or the next free
/// index).
#[derive(Debug, Clone, Copy)]
struct Entry {
    generation: u32,
    link: u32,
}

/// An id space for handles to `T`: recycled indices with generations, and
/// no values.
///
/// Freed indices are reused last in, first out, through a free list
/// threaded through the slots themselves, so freeing never allocates and
/// the next lease reuses the slot whose data is most likely still in the
/// cache. With nothing retired, the slot count is exactly the most slots
/// ever live at once.
pub struct Ids<T> {
    entries: Vec<Entry>,
    free: u32,
    live: u32,
    retired: u32,
    /// This space's tag, set on its first lease (debug builds; 0 before).
    /// A clone keeps it: the clone's handles are the original's.
    #[cfg(debug_assertions)]
    tag: u32,
    marker: PhantomData<fn() -> T>,
}

impl<T> Default for Ids<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Clone for Ids<T> {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            ..*self
        }
    }
}

impl<T> fmt::Debug for Ids<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ids")
            .field("live", &self.live)
            .field("slots", &self.slots())
            .field("retired", &self.retired)
            .finish()
    }
}

impl<T> Ids<T> {
    /// The most slots an id space holds. The indices above it mark the
    /// slots' states.
    pub const MAX_SLOTS: u32 = RETIRED;

    /// An empty id space.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            free: END,
            live: 0,
            retired: 0,
            #[cfg(debug_assertions)]
            tag: 0,
            marker: PhantomData,
        }
    }

    /// The tag this space's handles carry.
    #[cfg(debug_assertions)]
    const fn tag(&self) -> u32 {
        self.tag
    }

    /// A release build tags nothing.
    #[cfg(not(debug_assertions))]
    #[allow(clippy::unused_self)]
    const fn tag(&self) -> u32 {
        0
    }

    /// Whether `handle` was leased by this space.
    #[cfg(debug_assertions)]
    const fn tagged(&self, handle: Handle<T>) -> bool {
        handle.tag == self.tag
    }

    /// A release build cannot tell: every handle is taken as its own.
    #[cfg(not(debug_assertions))]
    #[allow(clippy::unused_self)]
    const fn tagged(&self, _handle: Handle<T>) -> bool {
        true
    }

    /// An empty id space with room for `slots` slots before it allocates.
    #[must_use]
    pub fn with_capacity(slots: usize) -> Self {
        Self {
            entries: Vec::with_capacity(slots),
            ..Self::new()
        }
    }

    /// Whether a lease would succeed: a slot is free, or the space has
    /// room for a new one.
    #[must_use]
    pub fn can_lease(&self) -> bool {
        self.can_lease_below(Self::MAX_SLOTS)
    }

    /// Whether a lease would succeed in a space capped at `slots` slots
    /// (at most [`Ids::MAX_SLOTS`]): a slot is free, or the space holds
    /// fewer. A space never leased past the cap has every free slot below
    /// it.
    pub(crate) fn can_lease_below(&self, slots: u32) -> bool {
        self.free != END || self.entries.len() < slots.min(Self::MAX_SLOTS) as usize
    }

    /// Lease a slot: the most recently freed one, with its generation
    /// bumped, or a new one when none is free. `None` when the space holds
    /// [`Ids::MAX_SLOTS`] slots and none is free.
    pub fn lease(&mut self) -> Option<Handle<T>> {
        #[cfg(debug_assertions)]
        if self.tag == 0 {
            self.tag = next_tag();
        }
        let index = if self.free == END {
            let index = u32::try_from(self.entries.len())
                .ok()
                .filter(|&index| index < Self::MAX_SLOTS)?;
            self.entries.push(Entry {
                generation: 1,
                link: OCCUPIED,
            });
            index
        } else {
            let index = self.free;
            let entry = &mut self.entries[index as usize];
            self.free = entry.link;
            // A slot on the free list is below u32::MAX: one at the maximum
            // is retired instead (`release`).
            entry.generation += 1;
            entry.link = OCCUPIED;
            index
        };
        self.live += 1;
        let generation = self.entries[index as usize].generation;
        Some(Handle::new(index, NonZeroU32::new(generation)?, self.tag()))
    }

    /// End a lease. Returns `false`, and changes nothing, when `handle` is
    /// stale. A slot whose generation is `u32::MAX` is retired instead of
    /// freed.
    pub fn release(&mut self, handle: Handle<T>) -> bool {
        if !self.contains(handle) {
            return false;
        }
        let entry = &mut self.entries[handle.index as usize];
        if entry.generation == u32::MAX {
            entry.link = RETIRED;
            self.retired += 1;
        } else {
            entry.link = self.free;
            self.free = handle.index;
        }
        self.live -= 1;
        true
    }

    /// Whether `handle` names its slot's current occupant (and, in a debug
    /// build, was leased by this space).
    #[must_use]
    pub fn contains(&self, handle: Handle<T>) -> bool {
        self.tagged(handle)
            && self
                .entries
                .get(handle.index as usize)
                .is_some_and(|e| e.link == OCCUPIED && e.generation == handle.generation.get())
    }

    /// The handle of slot `index`'s current occupant, if it has one.
    #[must_use]
    pub fn live_at(&self, index: u32) -> Option<Handle<T>> {
        let entry = self.entries.get(index as usize)?;
        if entry.link != OCCUPIED {
            return None;
        }
        Some(Handle::new(
            index,
            NonZeroU32::new(entry.generation)?,
            self.tag(),
        ))
    }

    /// How many slots are leased.
    #[must_use]
    pub const fn live(&self) -> u32 {
        self.live
    }

    /// How many slots the space holds, leased, free and retired: one more
    /// than the largest index it ever leased.
    #[must_use]
    pub const fn slots(&self) -> u32 {
        // At most `MAX_SLOTS` entries are ever pushed.
        self.entries.len() as u32
    }

    /// How many slots are retired.
    #[must_use]
    pub const fn retired(&self) -> u32 {
        self.retired
    }

    /// Permanently reserve one retired slot below `max_slots` (and
    /// [`Ids::MAX_SLOTS`]) for a window-owned non-node handle (such as the
    /// overlay-band emitter segment).
    ///
    /// The reserved slot is marked `RETIRED` at generation 1, never increments
    /// [`Self::live`], never appears in [`Self::contains`] or [`Self::live_at`],
    /// and can never be reused by [`Self::lease`].
    pub(crate) fn reserve_retired(&mut self, max_slots: u32) -> Option<u32> {
        let limit = max_slots.min(Self::MAX_SLOTS) as usize;
        if self.entries.len() >= limit {
            return None;
        }
        let index = u32::try_from(self.entries.len()).ok()?;
        self.entries.push(Entry {
            generation: 1,
            link: RETIRED,
        });
        self.retired += 1;
        Some(index)
    }

    /// Set slot `index`'s generation, so a test reaches the retirement
    /// path without four billion leases (and a planted mutant keeps one).
    #[cfg(any(test, feature = "mutants"))]
    pub(crate) fn set_generation_for_test(&mut self, index: u32, generation: u32) {
        self.entries[index as usize].generation = generation;
    }
}

/// Values in recycled slots, named by [`Handle<T>`].
///
/// Inserting into a reused slot writes in place, so a slab at a steady
/// size allocates nothing of its own (a `T` may still allocate).
#[derive(Clone)]
pub struct Slab<T> {
    ids: Ids<T>,
    values: Vec<Option<T>>,
}

impl<T> Default for Slab<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> fmt::Debug for Slab<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Slab")
            .field("live", &self.ids.live())
            .field("slots", &self.ids.slots())
            .finish()
    }
}

impl<T> Slab<T> {
    /// An empty slab.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ids: Ids::new(),
            values: Vec::new(),
        }
    }

    /// An empty slab with room for `slots` values before it allocates.
    #[must_use]
    pub fn with_capacity(slots: usize) -> Self {
        Self {
            ids: Ids::with_capacity(slots),
            values: Vec::with_capacity(slots),
        }
    }

    /// Store `value` and return its handle, or give the value back when
    /// the slab holds [`Ids::MAX_SLOTS`] values and none is free.
    pub fn try_insert(&mut self, value: T) -> Result<Handle<T>, T> {
        let Some(handle) = self.ids.lease() else {
            return Err(value);
        };
        let index = handle.index() as usize;
        if index == self.values.len() {
            self.values.push(Some(value));
        } else {
            self.values[index] = Some(value);
        }
        Ok(handle)
    }

    /// Store `value` and return its handle.
    ///
    /// # Panics
    ///
    /// When the slab holds [`Ids::MAX_SLOTS`] values.
    pub fn insert(&mut self, value: T) -> Handle<T> {
        let Ok(handle) = self.try_insert(value) else {
            panic!("Slab: every index is in use");
        };
        handle
    }

    /// The value `handle` names, or `None` when the handle is stale.
    #[must_use]
    pub fn get(&self, handle: Handle<T>) -> Option<&T> {
        if !self.ids.contains(handle) {
            return None;
        }
        self.values.get(handle.index() as usize)?.as_ref()
    }

    /// The value `handle` names, mutably, or `None` when it is stale.
    pub fn get_mut(&mut self, handle: Handle<T>) -> Option<&mut T> {
        if !self.ids.contains(handle) {
            return None;
        }
        self.values.get_mut(handle.index() as usize)?.as_mut()
    }

    /// Take the value `handle` names out and free its slot, or `None` when
    /// the handle is stale.
    pub fn remove(&mut self, handle: Handle<T>) -> Option<T> {
        if !self.ids.release(handle) {
            return None;
        }
        self.values[handle.index() as usize].take()
    }

    /// Whether `handle` names a value in the slab.
    #[must_use]
    pub fn contains(&self, handle: Handle<T>) -> bool {
        self.ids.contains(handle)
    }

    /// How many values the slab holds.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.ids.live() as usize
    }

    /// Whether the slab holds no value.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.ids.live() == 0
    }

    /// The id space's slot count (see [`Ids::slots`]).
    #[must_use]
    pub const fn slots(&self) -> u32 {
        self.ids.slots()
    }

    /// Every value with its handle, in index order.
    pub fn iter(&self) -> impl Iterator<Item = (Handle<T>, &T)> {
        self.values.iter().enumerate().filter_map(|(index, value)| {
            let value = value.as_ref()?;
            Some((self.ids.live_at(index as u32)?, value))
        })
    }
}

// A release build's handle is eight bytes, with or without `Option`: the
// debug tag is not in it. Checked by every release build.
#[cfg(not(debug_assertions))]
const _: () = {
    assert!(size_of::<Handle<String>>() == 8);
    assert!(size_of::<Option<Handle<String>>>() == 8);
};

#[cfg(test)]
mod tests {
    use super::*;

    /// A handle from another space answers nothing there, though
    /// its index and generation name a live slot; a clone of a space
    /// answers the original's handles. The tag takes no part in equality.
    #[test]
    #[cfg(debug_assertions)]
    fn a_handle_from_another_space_answers_nothing() {
        let (mut ours, mut theirs) = (Ids::<()>::new(), Ids::<()>::new());
        let mine = ours.lease().unwrap();
        let other = theirs.lease().unwrap();
        assert_eq!(
            (mine.index(), mine.generation()),
            (other.index(), other.generation())
        );
        assert_eq!(mine, other, "the tag is not compared");
        assert!(ours.contains(mine) && !ours.contains(other));
        assert!(!ours.release(other));
        let copy = ours.clone();
        assert!(copy.contains(mine), "a clone keeps the tag");
        let mut slab = Slab::new();
        let value = slab.insert(1);
        assert_eq!(Slab::<i32>::new().get(value), None);
        let mut second = Slab::new();
        second.insert(2);
        assert_eq!(second.get(value), None, "another slab's handle");
    }

    #[test]
    fn a_freed_index_is_reused_with_the_next_generation() {
        let mut ids = Ids::<()>::new();
        let a = ids.lease().unwrap();
        let b = ids.lease().unwrap();
        assert_eq!((a.index(), a.generation()), (0, 1));
        assert_eq!((b.index(), b.generation()), (1, 1));
        assert!(ids.release(a));
        let c = ids.lease().unwrap();
        assert_eq!((c.index(), c.generation()), (0, 2));
        assert_ne!(a, c);
        assert!(!ids.contains(a), "the old lease is stale");
        assert!(ids.contains(c));
        assert_eq!((ids.live(), ids.slots()), (2, 2));
    }

    #[test]
    fn a_stale_release_changes_nothing() {
        let mut ids = Ids::<()>::new();
        let a = ids.lease().unwrap();
        assert!(ids.release(a));
        assert!(!ids.release(a), "released twice");
        let b = ids.lease().unwrap();
        assert!(!ids.release(a), "the old lease cannot end the new one");
        assert!(ids.contains(b));
        assert_eq!(ids.live(), 1);
    }

    #[test]
    fn free_slots_are_reused_last_in_first_out() {
        let mut ids = Ids::<()>::new();
        let handles: Vec<_> = (0..4).map(|_| ids.lease().unwrap()).collect();
        ids.release(handles[1]);
        ids.release(handles[3]);
        assert_eq!(ids.lease().unwrap().index(), 3);
        assert_eq!(ids.lease().unwrap().index(), 1);
        assert_eq!(ids.lease().unwrap().index(), 4, "a new slot");
    }

    #[test]
    fn a_slot_at_the_last_generation_is_retired() {
        let mut ids = Ids::<()>::new();
        let a = ids.lease().unwrap();
        ids.set_generation_for_test(0, u32::MAX);
        let last = ids.live_at(0).unwrap();
        assert!(!ids.contains(a));
        assert_eq!(last.generation(), u32::MAX);
        assert!(ids.release(last));
        assert_eq!(ids.retired(), 1);
        let b = ids.lease().unwrap();
        assert_eq!(b.index(), 1, "the retired index is never leased again");
        assert!(ids.live_at(0).is_none());
        assert!(!ids.release(last));
        assert_eq!((ids.live(), ids.slots()), (1, 2));
    }

    #[test]
    fn the_slab_reads_nothing_through_a_stale_handle() {
        let mut slab = Slab::new();
        let a = slab.insert("first");
        assert_eq!(slab.remove(a), Some("first"));
        let b = slab.insert("second");
        assert_eq!(a.index(), b.index());
        assert_eq!(slab.get(a), None);
        assert_eq!(slab.get_mut(a), None);
        assert_eq!(slab.remove(a), None);
        assert_eq!(slab.get(b), Some(&"second"));
        *slab.get_mut(b).unwrap() = "third";
        assert_eq!(slab.iter().collect::<Vec<_>>(), [(b, &"third")]);
        assert_eq!((slab.len(), slab.slots()), (1, 1));
    }

    #[test]
    fn the_slab_refills_the_last_hole_first_and_iterates_past_holes() {
        let mut slab = Slab::with_capacity(4);
        let handles: Vec<_> = (0..4).map(|k| slab.try_insert(k).unwrap()).collect();
        assert_eq!(slab.remove(handles[1]), Some(1));
        assert_eq!(slab.remove(handles[2]), Some(2));
        assert_eq!(slab.iter().map(|(_, &v)| v).collect::<Vec<_>>(), [0, 3]);
        let again = slab.try_insert(20).unwrap();
        assert_eq!(again.index(), 2, "the last hole first");
        let seen: Vec<_> = slab.iter().map(|(h, &v)| (h.index(), v)).collect();
        assert_eq!(seen, [(0, 0), (2, 20), (3, 3)]);
        assert!(slab.contains(again) && !slab.contains(handles[1]));
        assert_eq!((slab.len(), slab.slots()), (3, 4));
    }

    #[test]
    fn a_slab_slot_at_the_last_generation_is_retired() {
        let mut slab = Slab::new();
        let a = slab.insert('a');
        slab.ids.set_generation_for_test(0, u32::MAX);
        let last = slab.ids.live_at(0).unwrap();
        assert_eq!(slab.get(a), None);
        assert_eq!(slab.remove(last), Some('a'));
        let b = slab.insert('b');
        assert_eq!(b.index(), 1, "the retired slot is never filled again");
        assert_eq!(slab.ids.retired(), 1);
        assert_eq!(slab.get(last), None);
        assert_eq!(slab.iter().map(|(h, _)| h).collect::<Vec<_>>(), [b]);
    }

    #[test]
    fn handles_and_slabs_cross_threads() {
        const fn send_sync<T: Send + Sync>() {}
        send_sync::<Handle<std::rc::Rc<()>>>();
        send_sync::<Ids<std::rc::Rc<()>>>();
        send_sync::<Slab<String>>();
    }
}
