//! The boxes a window uses again: a body's at the next mount of its type
//! ([`super::Tree`]), a state's at the next state of its type
//! ([`super::state::States`]), a memo's at the next memo of its type
//! ([`super::memo::Memos`]), each kind from a pool of its own. Once a
//! window has made the boxes a menu or a list's rows need, mounting them
//! again allocates nothing.
//!
//! **Emptied, not overwritten.** A value is dropped when its node or state
//! goes, as a plain box would drop it: one that holds an `Arc`, a channel
//! or a guard keeps it no longer than it did. What stays is the memory. Safe
//! code can drop a box's value and keep the box in one way: the box of an
//! array of one is a slice's box, and that is a `Vec`'s memory, whose
//! `clear` drops the value ([`emptied`]); [`boxed`] goes back. Each step
//! moves the pointer alone. So a pooled value lives in a `[T; 1]`, which has
//! `T`'s size and address: reading it costs what reading a `Box<T>` did.
//!
//! **The limit.** The spare boxes of one pool hold at most [`SPARE_BYTES`],
//! with their places in the lists. Past it, each box put back frees as much
//! again, of the type used the longest time ago: the boxes of a large page
//! that left for good make room for a menu's, and the frame that unmounts
//! frees as many boxes as it would have freed with no pool, never all of
//! them at once. By age, not by size: the type a window uses all the time,
//! which may be the largest, keeps its boxes. The other way round, a menu
//! last opened before a large page came gives up its boxes as that page
//! leaves, and allocates once more at its next opening.
//!
//! **An unmount allocates nothing.** Each type's list gets a place for
//! every box of the type when the box is made, in a frame that allocates
//! anyway. The places of boxes in use are not in the limit: a pointer's
//! size three times for a body, for as many as the window ever had at once
//! and the limit could hold. They go with the type's last box.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use super::reconcile::KeyHasher;

/// The most one pool's spare boxes hold, in bytes.
pub(super) const SPARE_BYTES: usize = 1 << 20;

/// The most one spare box holds: a larger one is freed, as keeping it would
/// free many others at once.
const BOX_BYTES: usize = SPARE_BYTES / 16;

/// What is kept beside an emptied box, for the next value in it.
pub(super) trait Beside: Send + 'static {
    /// The bytes it holds on the heap.
    fn heap(&self) -> usize;
}

/// Nothing: a body's.
impl Beside for () {
    fn heap(&self) -> usize {
        0
    }
}

/// `value` boxed, in `room` (an emptied box's, [`emptied`]) when there is
/// one.
pub(super) fn boxed<T>(room: Option<Vec<T>>, value: T) -> Box<[T; 1]> {
    let Some(mut room) = room else {
        return Box::new([value]);
    };
    room.push(value);
    // The room is for exactly one, so neither step moves the value.
    match room.into_boxed_slice().try_into() {
        Ok(boxed) => boxed,
        Err(_) => unreachable!("one value was pushed into an empty room"),
    }
}

/// Drop `boxed`'s value and keep its memory.
fn emptied<T>(boxed: Box<[T; 1]>) -> Vec<T> {
    let mut room = (boxed as Box<[T]>).into_vec();
    room.clear();
    room
}

/// The spare boxes of one type.
struct Shelf<T, X> {
    spare: Vec<(Vec<T>, X)>,
    /// The boxes of this type there are, spare and in use: what
    /// [`Self::spare`] has room for, up to the limit. One that is lost (its
    /// value panicked as it dropped) stays counted: room to spare.
    made: usize,
}

impl<T, X: Beside> Shelf<T, X> {
    /// The bytes a spare box holds, with its place here.
    fn bytes(beside: &X) -> usize {
        size_of::<T>() + size_of::<(Vec<T>, X)>() + beside.heap()
    }
}

/// A [`Shelf`], whatever its type.
trait AnyShelf<X>: Any + Send {
    /// Empty `boxed`, one of this type, and keep it. Returns its bytes, 0
    /// when it holds more than [`BOX_BYTES`] and is freed.
    fn put(&mut self, boxed: Box<dyn Any>, beside: X) -> usize;
    /// Free one spare box. Returns its bytes, 0 when there is none.
    fn free_one(&mut self) -> usize;
}

impl<T: Send + 'static, X: Beside> AnyShelf<X> for Shelf<T, X> {
    fn put(&mut self, boxed: Box<dyn Any>, beside: X) -> usize {
        let Ok(boxed) = boxed.downcast::<[T; 1]>() else {
            unreachable!("a box goes to its own type's shelf");
        };
        let bytes = Self::bytes(&beside);
        if bytes > BOX_BYTES {
            self.made -= 1;
            return 0;
        }
        self.spare.push((emptied(boxed), beside));
        bytes
    }

    fn free_one(&mut self) -> usize {
        let Some((_, beside)) = self.spare.pop() else {
            return 0;
        };
        self.made -= 1;
        if self.made == 0 {
            self.spare = Vec::new();
        }
        Self::bytes(&beside)
    }
}

/// A type's shelf in its pool.
struct Kept<X> {
    shelf: Box<dyn AnyShelf<X>>,
    /// What its spare boxes hold ([`Shelf::bytes`]).
    bytes: usize,
    /// The pool's count of takes as of the last one here.
    used: u64,
}

/// A window's spare boxes, by the type they held, each with an `X` beside it.
pub(super) struct Pool<X> {
    shelves: Vec<Kept<X>>,
    /// The shelf of the boxes of a `[T; 1]`, by its type's id.
    by_type: HashMap<TypeId, u32, BuildHasherDefault<KeyHasher>>,
    /// What all the spare boxes hold.
    bytes: usize,
    /// How many times a box was asked for.
    takes: u64,
    /// The shelf that frees while the pool is past its limit, and its
    /// [`Kept::used`] when it was chosen ([`Self::trim`]).
    oldest: (usize, u64),
}

impl<X> Default for Pool<X> {
    fn default() -> Self {
        Self {
            shelves: Vec::new(),
            by_type: HashMap::default(),
            bytes: 0,
            takes: 0,
            oldest: (0, 0),
        }
    }
}

impl<X: Beside> Pool<X> {
    /// A spare box for a `T` ([`boxed`]) and what was kept beside it.
    /// `None` when there is none: the caller makes one, which is counted
    /// here, its place on the shelf taken.
    pub(super) fn take<T: Send + 'static>(&mut self) -> Option<(Vec<T>, X)> {
        let at = match self.by_type.get(&TypeId::of::<[T; 1]>()) {
            Some(&at) => at,
            None => self.add_shelf::<T>(),
        };
        self.takes += 1;
        let kept = &mut self.shelves[at as usize];
        kept.used = self.takes;
        let boxes: &mut dyn Any = &mut *kept.shelf;
        let boxes = boxes
            .downcast_mut::<Shelf<T, X>>()
            .expect("a shelf holds its own type");
        if let Some((room, beside)) = boxes.spare.pop() {
            let bytes = Shelf::<T, X>::bytes(&beside);
            kept.bytes -= bytes;
            self.bytes -= bytes;
            return Some((room, beside));
        }
        boxes.made += 1;
        let most = SPARE_BYTES / (size_of::<T>() + size_of::<(Vec<T>, X)>()) + 1;
        boxes.spare.reserve(boxes.made.min(most));
        None
    }

    /// A shelf for the boxes of `T`s, which this pool has seen none of yet.
    #[cold]
    #[inline(never)]
    fn add_shelf<T: Send + 'static>(&mut self) -> u32 {
        let at = u32::try_from(self.shelves.len()).expect("fewer than 2^32 types");
        self.shelves.push(Kept {
            shelf: Box::new(Shelf::<T, X> {
                spare: Vec::new(),
                made: 0,
            }),
            bytes: 0,
            used: 0,
        });
        self.by_type.insert(TypeId::of::<[T; 1]>(), at);
        at
    }

    /// Drop the value `boxed` holds, now, and keep its box with `beside`.
    /// A box no [`Self::take`] counted is freed.
    pub(super) fn put(&mut self, boxed: Box<dyn Any>, beside: X) {
        let Some(&at) = self.by_type.get(&(*boxed).type_id()) else {
            return;
        };
        let kept = &mut self.shelves[at as usize];
        let bytes = kept.shelf.put(boxed, beside);
        kept.bytes += bytes;
        self.bytes += bytes;
        if self.bytes > SPARE_BYTES {
            self.trim();
        }
    }

    /// Free spare boxes until the rest are within the limit: of the type
    /// whose last take is the oldest, until it has none left or is taken
    /// from, and then of the next. So the types are looked through once for
    /// a whole type's boxes, not once a box.
    #[cold]
    #[inline(never)]
    fn trim(&mut self) {
        while self.bytes > SPARE_BYTES {
            let (at, used) = self.oldest;
            let kept = &self.shelves[at];
            if kept.bytes == 0 || kept.used != used {
                let oldest = self
                    .shelves
                    .iter()
                    .enumerate()
                    .filter(|(_, kept)| kept.bytes > 0)
                    .min_by_key(|(_, kept)| kept.used)
                    .map(|(at, kept)| (at, kept.used));
                self.oldest = oldest.expect("a pool past its limit holds a box");
            }
            let kept = &mut self.shelves[self.oldest.0];
            let freed = kept.shelf.free_one();
            kept.bytes -= freed;
            self.bytes -= freed;
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// A value that says when it is dropped: the count of `0` falls.
    struct Held(#[expect(dead_code, reason = "held, not read")] Arc<()>);

    /// A `T` of the pool's: a spare box's, or a new one.
    #[expect(clippy::unnecessary_box_returns, reason = "the pool keeps the box")]
    fn make<T: Send + 'static>(pool: &mut Pool<()>, value: T) -> Box<[T; 1]> {
        let room = pool.take().map(|(room, ())| room);
        boxed(room, value)
    }

    fn spare<X>(pool: &Pool<X>) -> usize {
        pool.bytes
    }

    /// The same box comes back for the next value of its type, and another
    /// type of the same size gets its own.
    #[test]
    fn a_box_goes_to_the_next_value_of_its_type() {
        let mut pool = Pool::default();
        let first = make(&mut pool, 1_u64);
        let at = &raw const first[0];
        pool.put(first, ());
        let other = make(&mut pool, 1_i64);
        assert!(
            !std::ptr::addr_eq(&raw const other[0], at),
            "another type's"
        );
        let again = make(&mut pool, 2_u64);
        assert!(std::ptr::eq(&raw const again[0], at), "the same box");
        assert_eq!(*again, [2]);
        assert_eq!(spare(&pool), 0, "none left");
    }

    /// The value is dropped as it is put back, not when its box is used
    /// again.
    #[test]
    fn a_value_is_dropped_as_its_box_is_put_back() {
        let mut pool = Pool::default();
        let held = Arc::new(());
        let value = make(&mut pool, Held(Arc::clone(&held)));
        assert_eq!(Arc::strong_count(&held), 2);
        pool.put(value, ());
        assert_eq!(Arc::strong_count(&held), 1, "dropped");
        assert!(spare(&pool) > 0, "its box kept");
    }

    /// A value no larger than nothing, and one aligned past the word, go
    /// round as any other.
    #[test]
    fn values_of_no_size_and_of_a_large_alignment_go_round() {
        #[derive(Debug, PartialEq)]
        #[repr(align(128))]
        struct Wide(u8);
        let mut pool = Pool::default();
        for round in 0..3 {
            let none = make(&mut pool, ());
            let wide = make(&mut pool, Wide(round));
            assert_eq!(wide[0], Wide(round));
            assert_eq!((&raw const wide[0]).addr() % 128, 0);
            pool.put(none, ());
            pool.put(wide, ());
        }
    }

    /// A value whose drop panics takes its box with it, and the pool's
    /// counts stay right.
    #[test]
    fn a_value_that_panics_as_it_drops_loses_its_box_alone() {
        struct Panics(bool);
        impl Drop for Panics {
            fn drop(&mut self) {
                assert!(!self.0, "planted");
            }
        }
        let mut pool = Pool::default();
        let [good, bad] = [false, true].map(|panics| make(&mut pool, Panics(panics)));
        let put = std::panic::AssertUnwindSafe(|| pool.put(bad, ()));
        assert!(std::panic::catch_unwind(put).is_err());
        assert_eq!(spare(&pool), 0);
        pool.put(good, ());
        assert_eq!(spare(&pool), Shelf::<Panics, ()>::bytes(&()));
        assert!(pool.take::<Panics>().is_some(), "the other's box");
        assert!(pool.take::<Panics>().is_none());
        assert_eq!(spare(&pool), 0);
    }

    /// What is kept beside a box counts in the pool's bytes, and comes back
    /// with it; with more than [`BOX_BYTES`] beside it, the box is freed.
    #[test]
    fn what_is_kept_beside_a_box_counts() {
        struct Lists(Vec<u8>);
        impl Beside for Lists {
            fn heap(&self) -> usize {
                self.0.capacity()
            }
        }
        let mut pool = Pool::default();
        for _ in 0..2 {
            assert!(pool.take::<u64>().is_none());
        }
        pool.put(Box::new([1_u64]), Lists(Vec::with_capacity(100)));
        let per = size_of::<u64>() + size_of::<(Vec<u64>, Lists)>();
        assert_eq!(spare(&pool), per + 100);
        pool.put(Box::new([2_u64]), Lists(Vec::with_capacity(BOX_BYTES)));
        assert_eq!(spare(&pool), per + 100, "too large to keep");
        let (_, lists) = pool.take::<u64>().expect("the first");
        assert_eq!(lists.0.capacity(), 100);
        assert_eq!(spare(&pool), 0);
    }

    /// However many boxes come back, the spare ones stay within the limit,
    /// and a put frees about as much as it brings: none empties the pool.
    #[test]
    fn the_spare_boxes_stay_within_the_limit() {
        let mut pool = Pool::default();
        let large: Vec<_> = (0..3_000)
            .map(|_| make(&mut pool, [0_u8; 1 << 10]))
            .collect();
        let mut before = 0;
        for one in large {
            pool.put(one, ());
            assert!(spare(&pool) <= SPARE_BYTES);
            assert!(spare(&pool) + (2 << 10) > before, "one out at most");
            before = spare(&pool);
        }
        assert!(before > SPARE_BYTES - (2 << 10), "full");
    }

    /// With the pool full of a type that left, the boxes of one that comes
    /// and goes are kept: the old ones make the room.
    #[test]
    fn a_full_pool_makes_room_for_the_type_in_use() {
        let mut pool = Pool::default();
        let large: Vec<_> = (0..3_000)
            .map(|_| make(&mut pool, [0_u8; 1 << 10]))
            .collect();
        let small: Vec<_> = (0..100_u64).map(|i| make(&mut pool, i)).collect();
        for one in large {
            pool.put(one, ());
        }
        for one in small {
            pool.put(one, ());
        }
        for i in 0..100_u64 {
            assert!(pool.take::<u64>().is_some(), "box {i} was kept");
        }
        assert!(pool.take::<u64>().is_none(), "and no more");
    }

    /// Past the limit, the type used the longest time ago frees, down to
    /// its last box, then the next one.
    #[test]
    fn the_type_used_the_longest_ago_frees_first() {
        const EACH: usize = 1 << 12;
        type Old = [u8; EACH];
        type Mid = [u16; EACH / 2];
        type New = [u32; EACH / 4];
        let mut pool = Pool::default();
        let old: Vec<_> = (0..20).map(|_| make::<Old>(&mut pool, [0; _])).collect();
        let mid: Vec<_> = (0..20).map(|_| make::<Mid>(&mut pool, [0; _])).collect();
        let new: Vec<_> = (0..300).map(|_| make::<New>(&mut pool, [0; _])).collect();
        for one in mid {
            pool.put(one, ());
        }
        for one in old {
            pool.put(one, ());
        }
        let held = |pool: &Pool<()>| -> Vec<usize> {
            let per = Shelf::<Old, ()>::bytes(&());
            pool.shelves.iter().map(|kept| kept.bytes / per).collect()
        };
        assert_eq!(held(&pool), [20, 20, 0]);
        let most = SPARE_BYTES / Shelf::<Old, ()>::bytes(&());
        let mut new = new.into_iter();
        for one in new.by_ref().take(most - 30) {
            pool.put(one, ());
        }
        assert_eq!(held(&pool), [10, 20, most - 30], "the old type's alone");
        for one in new.by_ref().take(15) {
            pool.put(one, ());
        }
        assert_eq!(held(&pool), [0, 15, most - 15], "then the next one's");
        // The middle one used again: it is the oldest no more.
        let (room, ()) = pool.take::<Mid>().expect("one of the 15");
        pool.put(boxed(Some(room), [0; EACH / 2]), ());
        pool.put(new.next().expect("more than fit"), ());
        assert_eq!(held(&pool), [0, 15, most - 15], "the new type's own");
    }

    /// A box past [`BOX_BYTES`] is freed: keeping it would free the others.
    #[test]
    #[expect(clippy::large_stack_arrays, reason = "a value of the limit's size")]
    fn a_box_too_large_to_keep_frees_no_other() {
        let mut pool = Pool::default();
        let small = make(&mut pool, 7_u64);
        pool.put(small, ());
        let before = spare(&pool);
        let huge = make(&mut pool, [0_u8; BOX_BYTES]);
        pool.put(huge, ());
        assert_eq!(spare(&pool), before);
        assert!(pool.take::<[u8; BOX_BYTES]>().is_none());
        assert!(pool.take::<u64>().is_some());
    }

    /// A list has room for every box of its type from when the box is
    /// made, so putting them all back grows none.
    #[test]
    fn a_list_has_room_for_every_box_made() {
        fn room(pool: &Pool<()>) -> usize {
            let shelf: &dyn Any = &*pool.shelves[0].shelf;
            let shelf = shelf
                .downcast_ref::<Shelf<u64, ()>>()
                .expect("the one type");
            shelf.spare.capacity()
        }
        let mut pool = Pool::default();
        let boxes: Vec<_> = (0..100_u64).map(|i| make(&mut pool, i)).collect();
        let before = room(&pool);
        assert!(before >= 100);
        for one in boxes {
            pool.put(one, ());
        }
        assert_eq!(room(&pool), before);
    }
}
