//! The window's app undo hub: the app's edits, by group, in one order with
//! the focused text field's typing history.
//!
//! The hub lives in the window's app box (`WindowApp`), beside its run-time
//! menu titles, so every context that writes the window's state reaches it
//! through the menu words: the [`Lease`], a handler's [`EventCx`], an
//! ingest's apply through its [`Marks`]. The box is made at the window's
//! first push, field stamp or field report.
//!
//! **Storage.** One typed queue per edit type (an undo list, a redo list,
//! and a list of large edits waiting to be freed), made at that type's
//! first push: eight typed queues, then one boxed queue ([`DynEdit`]) for
//! any further type. Beside them, the groups in order and an order list of
//! which queue holds each edit, one byte an edit. A push appends to its
//! typed list and to the order list: no allocation once the lists have
//! grown to their working size, for any mix of types. Undo pops the newest
//! group's entries from the order list's back and undoes each from its
//! queue's back (last in, first out across types); Redo applies a group
//! oldest edit first.
//!
//! **Groups.** One input's pushes form one group: the dispatched input's
//! serial (`CommandBits::input`, 0 outside any input) keys the open group,
//! and a push in another input, or outside any input, opens a new one. Undo
//! and Redo seal the open group first. Each group takes the next stamp of
//! the window's one sequence, which a text field's new history groups take
//! too ([`EventCx::undo_stamp`]), so the tier whose newest group is newer
//! answers Undo ([`undo_tier`](EventCx::undo_tier)). Every new change moves
//! the window's epoch and drops the hub's redo list, but typing in a modal
//! pop-up's field (see **Modal**).
//!
//! **Limits.** At most [`UndoLimits::groups`] groups and
//! [`UndoLimits::heap_bytes`] bytes, over the undo and redo lists
//! together; the oldest group goes first, the newest is always kept. A
//! drop of more than 256 KiB of edits is not freed where it happens (an
//! input's handler): past that much in one drop, its edits wait in their
//! queue until the loop's end-of-iteration hand-off
//! ([`Phases::free_undo_drops`]). A whole list dropped is swapped out, so
//! the handler moves no edit and frees no buffer.
//!
//! **Modal.** While a modal pop-up is open over the app (a sheet, an
//! alert; [`Phases::modal_open`]), the app is out of the keys' reach, its
//! hub too: the key route passes the hub over, and the tier and the Edit
//! menu read it as empty, so a field in the sheet answers for its own
//! typing alone (design 1.12 §3.3). Pushes still land, and the hub's state
//! ([`Lease::undo_state`]) reads them: a sheet's OK may push the change it
//! makes. A new history group of a field in the pop-up (not one below it)
//! moves the window's sequence and epoch but spares the hub's redo list:
//! the sheet's typing is not the app's change, as an AppKit sheet's own
//! undo manager leaves its window's alone (F-922). The epoch still moves,
//! so an app field that keeps a redo list of its own (none in tree does)
//! loses it to the sheet's typing (F-951).
//!
//! **Running.** While the hub runs a group, the hub itself is out of the
//! box (the edits get the window's lease), and an inline flag refuses
//! every push, name, clear and limit change, with one debug-build warning
//! per run: an app usually applies a change through one function that
//! also pushes, and an edit's undo calls it.

use std::any::{Any, TypeId};
use std::collections::VecDeque;
use std::fmt;
use std::mem;
use std::time::{Duration, Instant};

use kui_types::{Command, MenuText};

use super::{CommandBits, DROPS, RUNNING, SAW_MODAL, UNDO, WARNED};
use crate::node::NodeId;
use crate::phase::{EventCx, Lease, Marks, Phases};
use crate::undo::{
    DynEdit, GroupId, Outcome, TextUndo, Tier, UndoEdit, UndoLimits, UndoMark, UndoState,
};

#[cfg(test)]
mod tests;

/// The typed queues: the first eight edit types a window pushes get one
/// each.
const TYPED: usize = 8;

/// The boxed queue's index: a ninth type's edits, and every [`DynEdit`].
const BOXED: u8 = TYPED as u8;

/// A push merges into the newest edit at most this long after the last
/// push or merge.
const MERGE_WINDOW: Duration = Duration::from_secs(1);

/// A drop of more bytes of edits than this is deferred to the loop's
/// end-of-iteration hand-off.
const DEFER_BYTES: usize = 256 << 10;

/// The most bytes one edit counts for: an app's `heap_bytes` past it reads
/// as this, so the hub's sums never overflow (one such edit is past any
/// bound, and only the newest group keeps it): 2^48 B with a 64-bit
/// `usize`, 16 MiB with a 32-bit one.
const EDIT_BYTES_CAP: usize = usize::MAX >> (usize::BITS / 4);

/// A list is shrunk at the hand-off when its capacity passes four times its
/// length, and this.
const SHRINK_FLOOR: usize = 64;

/// The window's undo sequence, the focused field's report, and the hub.
#[derive(Debug, Default)]
pub(super) struct AppUndo {
    /// The window's newest stamp, either tier's (0: none yet).
    stamp: u64,
    /// Moved by every new change.
    epoch: u32,
    /// The text field's last report ([`EventCx::set_text_undo`]), with its
    /// node: the menu counts it only while that node has the focus.
    text: Option<(NodeId, TextUndo)>,
    /// The calls refused while the hub ran a group (tests read it).
    #[cfg(test)]
    refused: u32,
    /// The groups and their edits. Taken out of the box while it runs a
    /// group.
    hub: Hub,
}

/// A group: the edits one Undo reverses.
#[derive(Clone, Copy, Debug)]
struct GroupRec {
    stamp: u64,
    /// The app's name for it ([`Lease::undo_name`]), else its first edit's.
    name: MenuText,
    named: bool,
    edits: u32,
    /// Its edits' sizes and heap bytes.
    bytes: usize,
}

/// The undo or the redo side: its groups, oldest first, and which queue
/// holds each of their edits.
#[derive(Debug, Default)]
struct Groups {
    recs: VecDeque<GroupRec>,
    /// One queue index per edit. Undo: in push order. Redo: in the order
    /// the edits were undone.
    order: VecDeque<u8>,
    bytes: usize,
}

impl Groups {
    fn clear(&mut self) {
        self.recs.clear();
        self.order.clear();
        self.bytes = 0;
    }
}

/// Which group a trim keeps whatever the limits say: the one the change
/// that trims just made or moved.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keep {
    Nothing,
    UndoTop,
    RedoTop,
}

/// An end of a queue's undo or redo list.
#[derive(Clone, Copy)]
enum End {
    UndoFront,
    UndoBack,
    RedoFront,
    RedoBack,
}

/// What a run of a group did.
#[derive(Clone, Copy, Default)]
struct Ran {
    /// An edit's target was gone: the group was rolled back and dropped.
    gone: bool,
    /// Edits wait for the end-of-iteration hand-off.
    deferred: bool,
}

/// Where an edit type's pushes go.
enum Place {
    Typed(u8),
    Boxed,
}

/// The groups, their typed queues and the hub's rules' state.
#[derive(Default)]
struct Hub {
    /// Eight typed queues, then the boxed one.
    queues: [Option<Queue>; TYPED + 1],
    /// The queue the last push used, compared first.
    last: u8,
    undo: Groups,
    redo: Groups,
    limits: UndoLimits,
    /// The input serial whose pushes join the undo list's newest group;
    /// `None` once sealed.
    open: Option<u32>,
    /// The group the last push landed in, while no undo or redo ran since:
    /// a merge and a name go there.
    landed: Option<u64>,
    /// The last push or merge.
    last_at: Option<Instant>,
    /// A ninth type was warned of.
    boxed_warned: bool,
}

impl fmt::Debug for Hub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hub")
            .field("queues", &self.queues.iter().flatten().count())
            .field("undo", &self.undo)
            .field("redo", &self.redo)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// One edit type's queue.
struct Queue {
    edit: TypeId,
    ops: Box<dyn QueueOps>,
}

impl Queue {
    fn new<E: UndoEdit>() -> Self {
        Self {
            edit: TypeId::of::<E>(),
            ops: Box::new(Typed::<E> {
                undo: VecDeque::new(),
                redo: VecDeque::new(),
                free: VecDeque::new(),
                parked: [VecDeque::new(), VecDeque::new()],
            }),
        }
    }
}

/// A typed queue's lists, as the hub runs them without knowing the type:
/// one virtual call per edit.
trait QueueOps: Any + Send {
    /// Pop the undo list's newest edit, undo it, keep it as the redo
    /// list's newest: its outcome and its bytes after.
    fn undo_back(&mut self, cx: &mut Lease<'_>) -> (Outcome, usize);
    /// Pop the redo list's newest edit, redo it, keep it as the undo
    /// list's newest: its outcome and its bytes after.
    fn redo_back(&mut self, cx: &mut Lease<'_>) -> (Outcome, usize);
    /// Pop the undo list's newest edit, undo it and drop it (a rollback).
    fn undo_drop_back(&mut self, cx: &mut Lease<'_>, defer: bool) -> Outcome;
    /// Pop the redo list's newest edit, redo it and drop it (a rollback).
    fn redo_drop_back(&mut self, cx: &mut Lease<'_>, defer: bool) -> Outcome;
    /// Drop the edit at `end` without running it.
    fn drop_one(&mut self, end: End, defer: bool);
    /// Make room for `n` more deferred edits at once, so a large drop
    /// grows the deferred list once, not by doubling, in the handler.
    fn reserve_free(&mut self, n: usize);
    /// Drop the redo list.
    fn drop_redo(&mut self, defer: bool);
    /// Drop both lists.
    fn drop_all(&mut self, defer: bool);
    /// Free the deferred edits; shrink a list grown far past its length.
    fn release(&mut self);
    /// The undo, redo and deferred lists' lengths (the deferred edits
    /// and the parked lists together).
    #[cfg(test)]
    fn lens(&self) -> [usize; 3];
}

/// One edit type's lists.
struct Typed<E> {
    undo: VecDeque<E>,
    redo: VecDeque<E>,
    /// Dropped edits waiting for the end-of-iteration hand-off, one by one
    /// (a trimmed group's, a rollback's).
    free: VecDeque<E>,
    /// Whole dropped lists waiting for the hand-off (a redo list a push
    /// cleared, both lists [`Lease::undo_clear`] dropped). A list is
    /// swapped into an empty slot and takes that slot's emptied buffer.
    parked: [VecDeque<E>; 2],
}

impl<E: UndoEdit> Typed<E> {
    /// An edit's bytes for the limits, at most [`EDIT_BYTES_CAP`].
    fn bytes(edit: &E) -> usize {
        size_of::<E>()
            .saturating_add(edit.heap_bytes())
            .min(EDIT_BYTES_CAP)
    }

    /// Defer `list` whole: swapped into an empty parked slot (no edit
    /// moves, no buffer is freed), or, with both slots taken in one
    /// iteration, appended to the second. An empty list keeps its buffer.
    fn park(parked: &mut [VecDeque<E>; 2], list: &mut VecDeque<E>) {
        if list.is_empty() {
            return;
        }
        match parked.iter_mut().find(|slot| slot.is_empty()) {
            Some(slot) => mem::swap(slot, list),
            None => parked[1].append(list),
        }
    }

    fn discard(&mut self, edit: E, defer: bool) {
        if defer {
            self.free.push_back(edit);
        } else {
            drop(edit);
        }
    }
}

impl<E: UndoEdit> QueueOps for Typed<E> {
    fn undo_back(&mut self, cx: &mut Lease<'_>) -> (Outcome, usize) {
        let Some(mut edit) = self.undo.pop_back() else {
            return (Outcome::Gone, 0);
        };
        let outcome = edit.undo(cx);
        let bytes = Self::bytes(&edit);
        self.redo.push_back(edit);
        (outcome, bytes)
    }

    fn redo_back(&mut self, cx: &mut Lease<'_>) -> (Outcome, usize) {
        let Some(mut edit) = self.redo.pop_back() else {
            return (Outcome::Gone, 0);
        };
        let outcome = edit.redo(cx);
        let bytes = Self::bytes(&edit);
        self.undo.push_back(edit);
        (outcome, bytes)
    }

    fn undo_drop_back(&mut self, cx: &mut Lease<'_>, defer: bool) -> Outcome {
        let Some(mut edit) = self.undo.pop_back() else {
            return Outcome::Gone;
        };
        let outcome = edit.undo(cx);
        self.discard(edit, defer);
        outcome
    }

    fn redo_drop_back(&mut self, cx: &mut Lease<'_>, defer: bool) -> Outcome {
        let Some(mut edit) = self.redo.pop_back() else {
            return Outcome::Gone;
        };
        let outcome = edit.redo(cx);
        self.discard(edit, defer);
        outcome
    }

    fn drop_one(&mut self, end: End, defer: bool) {
        let edit = match end {
            End::UndoFront => self.undo.pop_front(),
            End::UndoBack => self.undo.pop_back(),
            End::RedoFront => self.redo.pop_front(),
            End::RedoBack => self.redo.pop_back(),
        };
        if let Some(edit) = edit {
            self.discard(edit, defer);
        }
    }

    fn reserve_free(&mut self, n: usize) {
        self.free.reserve(n);
    }

    fn drop_redo(&mut self, defer: bool) {
        if defer {
            Self::park(&mut self.parked, &mut self.redo);
        } else {
            self.redo.clear();
        }
    }

    fn drop_all(&mut self, defer: bool) {
        self.drop_redo(defer);
        if defer {
            Self::park(&mut self.parked, &mut self.undo);
        } else {
            self.undo.clear();
        }
    }

    fn release(&mut self) {
        self.free.clear();
        for list in &mut self.parked {
            list.clear();
            shrink(list);
        }
        shrink(&mut self.undo);
        shrink(&mut self.redo);
        shrink(&mut self.free);
    }

    #[cfg(test)]
    fn lens(&self) -> [usize; 3] {
        let parked: usize = self.parked.iter().map(VecDeque::len).sum();
        [self.undo.len(), self.redo.len(), self.free.len() + parked]
    }
}

/// Shrink `list` when a burst left its capacity over four times its
/// length (and over [`SHRINK_FLOOR`]).
fn shrink<T>(list: &mut VecDeque<T>) {
    if list.capacity() > (list.len() * 4).max(SHRINK_FLOOR) {
        list.shrink_to(list.len() * 2);
    }
}

impl Hub {
    /// Queue `q`.
    fn ops(&mut self, q: u8) -> &mut dyn QueueOps {
        let queue = self.queues[usize::from(q)]
            .as_mut()
            .expect("an order entry names a queue the hub made");
        &mut *queue.ops
    }

    /// Queue `q`, as the type it was made for.
    fn typed<E: UndoEdit>(&mut self, q: u8) -> &mut Typed<E> {
        let ops: &mut dyn Any = self.ops(q);
        ops.downcast_mut()
            .expect("a queue holds the edit type it was made for")
    }

    /// Where `E`'s pushes go: its typed queue (made at its first push, the
    /// last-used one compared first), or the boxed queue for a ninth type.
    fn place<E: UndoEdit>(&mut self) -> Place {
        let id = TypeId::of::<E>();
        if id == TypeId::of::<DynEdit>() {
            self.make::<DynEdit>(BOXED);
            return Place::Typed(BOXED);
        }
        let last = &self.queues[usize::from(self.last)];
        if last.as_ref().is_some_and(|queue| queue.edit == id) {
            return Place::Typed(self.last);
        }
        for (index, slot) in self.queues[..TYPED].iter_mut().enumerate() {
            let q = index as u8;
            match slot {
                Some(queue) if queue.edit == id => {
                    self.last = q;
                    return Place::Typed(q);
                }
                Some(_) => {}
                None => {
                    *slot = Some(Queue::new::<E>());
                    self.last = q;
                    return Place::Typed(q);
                }
            }
        }
        self.make::<DynEdit>(BOXED);
        if !self.boxed_warned {
            self.boxed_warned = true;
            if cfg!(debug_assertions) {
                eprintln!(
                    "kui-core: a window pushed a ninth undo edit type; its edits are boxed \
                     (DynEdit), one allocation per push"
                );
            }
        }
        Place::Boxed
    }

    /// Make queue `q` for `E` if it is not made.
    fn make<E: UndoEdit>(&mut self, q: u8) {
        let slot = &mut self.queues[usize::from(q)];
        if slot.is_none() {
            *slot = Some(Queue::new::<E>());
        }
    }

    /// The undo or the redo side.
    const fn side(&mut self, redo: bool) -> &mut Groups {
        if redo { &mut self.redo } else { &mut self.undo }
    }

    /// No group joins or merges into the newest any more.
    const fn seal(&mut self) {
        self.open = None;
        self.landed = None;
    }

    /// Whether the hub holds nothing, as a default one: what the box holds
    /// while the hub runs a group.
    fn is_idle(&self) -> bool {
        self.undo.recs.is_empty()
            && self.redo.recs.is_empty()
            && self.queues.iter().all(Option::is_none)
    }

    /// Whether the two lists, with `groups` more groups and `bytes` more
    /// bytes, pass the limits.
    fn over(&self, groups: usize, bytes: usize) -> bool {
        let limit = self.limits.groups.max(1) as usize;
        self.undo.recs.len() + self.redo.recs.len() + groups > limit
            || self
                .undo
                .bytes
                .saturating_add(self.redo.bytes)
                .saturating_add(bytes)
                > self.limits.heap_bytes
    }

    /// Drop groups while the lists, with `groups` and `bytes` more, pass
    /// the limits: the oldest undo group first, then the redo group undone
    /// first (the farthest redo), never `keep`. The drop is one drop for
    /// the deferral: once the groups it dropped pass 256 KiB, the rest
    /// wait for the hand-off. Whether a drop was deferred.
    fn trim(&mut self, keep: Keep, groups: usize, bytes: usize) -> bool {
        let mut deferred = false;
        let mut dropped = 0;
        while self.over(groups, bytes) {
            let redo = if self.undo.recs.len() > usize::from(keep == Keep::UndoTop) {
                false
            } else if self.redo.recs.len() > usize::from(keep == Keep::RedoTop) {
                true
            } else {
                break;
            };
            let (defer, freed) = self.drop_oldest(redo, dropped);
            deferred |= defer;
            dropped = dropped.saturating_add(freed);
        }
        deferred
    }

    /// Drop the undo list's oldest group, or the redo list's first undone,
    /// after `dropped` bytes this drop. Whether its edits were deferred,
    /// and its bytes.
    fn drop_oldest(&mut self, redo: bool, dropped: usize) -> (bool, usize) {
        let side = self.side(redo);
        let Some(rec) = side.recs.pop_front() else {
            return (false, 0);
        };
        side.bytes -= rec.bytes;
        let defer = dropped.saturating_add(rec.bytes) > DEFER_BYTES;
        let edits = rec.edits as usize;
        if defer {
            let mut per_queue = [0; TYPED + 1];
            for &q in self.side(redo).order.iter().take(edits) {
                per_queue[usize::from(q)] += 1;
            }
            for (q, n) in (0..=BOXED).zip(per_queue) {
                if n > 0 {
                    self.ops(q).reserve_free(n);
                }
            }
        }
        let end = if redo { End::RedoFront } else { End::UndoFront };
        for _ in 0..edits {
            let Some(q) = self.side(redo).order.pop_front() else {
                break;
            };
            self.ops(q).drop_one(end, defer);
        }
        (defer, rec.bytes)
    }

    /// Drop the redo list: every new change does. Whether it was
    /// deferred.
    fn drop_redo(&mut self) -> bool {
        if self.redo.recs.is_empty() {
            return false;
        }
        let defer = self.redo.bytes > DEFER_BYTES;
        for queue in self.queues.iter_mut().flatten() {
            queue.ops.drop_redo(defer);
        }
        self.redo.clear();
        defer
    }

    /// Drop both lists. Whether they were deferred.
    fn clear(&mut self) -> bool {
        let defer = self.undo.bytes + self.redo.bytes > DEFER_BYTES;
        for queue in self.queues.iter_mut().flatten() {
            queue.ops.drop_all(defer);
        }
        self.undo.clear();
        self.redo.clear();
        self.seal();
        defer
    }

    /// Free the deferred edits, and shrink the lists a burst left far
    /// larger than they are.
    fn release(&mut self) {
        for queue in self.queues.iter_mut().flatten() {
            queue.ops.release();
        }
        for side in [&mut self.undo, &mut self.redo] {
            shrink(&mut side.recs);
            shrink(&mut side.order);
        }
    }

    /// The hub's books agree, on each side: one order entry per edit its
    /// groups count, each queue's list as long as the order list says,
    /// and the bytes its groups count. The tests check it after every
    /// step.
    #[cfg(test)]
    fn check(&self) {
        for (name, side, list) in [("undo", &self.undo, 0), ("redo", &self.redo, 1)] {
            let edits: usize = side.recs.iter().map(|rec| rec.edits as usize).sum();
            let bytes: usize = side.recs.iter().map(|rec| rec.bytes).sum();
            assert_eq!(
                side.order.len(),
                edits,
                "{name}: order entries, groups' edits"
            );
            assert_eq!(side.bytes, bytes, "{name}: bytes, groups' bytes");
            let mut per_queue = [0; TYPED + 1];
            for &q in &side.order {
                per_queue[usize::from(q)] += 1;
            }
            for (q, (slot, wanted)) in self.queues.iter().zip(per_queue).enumerate() {
                let held = slot.as_ref().map_or(0, |queue| queue.ops.lens()[list]);
                assert_eq!(held, wanted, "{name}: queue {q}'s list, its order entries");
            }
        }
    }

    /// Fold `edit` into the undo list's newest edit, of queue `q`.
    fn merge_top<E: UndoEdit>(&mut self, q: u8, edit: E) -> Result<(), E> {
        let (bytes, name) = {
            let top = self
                .typed::<E>(q)
                .undo
                .back_mut()
                .expect("a mergeable group holds one edit");
            top.merge(edit)?;
            (Typed::<E>::bytes(top), top.name())
        };
        if let Some(rec) = self.undo.recs.back_mut() {
            self.undo.bytes = (self.undo.bytes - rec.bytes).saturating_add(bytes);
            rec.bytes = bytes;
            if !rec.named {
                rec.name = name;
            }
        }
        Ok(())
    }

    /// Undo the newest group, its edits newest first. An edit whose target
    /// is gone rolls the group back.
    fn undo_group(&mut self, cx: &mut Lease<'_>) -> Ran {
        let Some(mut rec) = self.undo.recs.pop_back() else {
            return Ran::default();
        };
        self.undo.bytes -= rec.bytes;
        let mut bytes = 0;
        for done in 0..rec.edits {
            let Some(q) = self.undo.order.pop_back() else {
                break;
            };
            let (outcome, after) = self.ops(q).undo_back(cx);
            self.redo.order.push_back(q);
            if outcome == Outcome::Gone {
                return self.roll_back_undo(cx, rec, done);
            }
            bytes = after.saturating_add(bytes);
        }
        rec.bytes = bytes;
        self.redo.bytes = self.redo.bytes.saturating_add(bytes);
        self.redo.recs.push_back(rec);
        Ran {
            gone: false,
            deferred: self.trim(Keep::RedoTop, 0, 0),
        }
    }

    /// Redo the group undone last, its edits oldest first. An edit whose
    /// target is gone rolls the group back.
    fn redo_group(&mut self, cx: &mut Lease<'_>) -> Ran {
        let Some(mut rec) = self.redo.recs.pop_back() else {
            return Ran::default();
        };
        self.redo.bytes -= rec.bytes;
        let mut bytes = 0;
        for done in 0..rec.edits {
            let Some(q) = self.redo.order.pop_back() else {
                break;
            };
            let (outcome, after) = self.ops(q).redo_back(cx);
            self.undo.order.push_back(q);
            if outcome == Outcome::Gone {
                return self.roll_back_redo(cx, rec, done);
            }
            bytes = after.saturating_add(bytes);
        }
        rec.bytes = bytes;
        self.undo.bytes = self.undo.bytes.saturating_add(bytes);
        self.undo.recs.push_back(rec);
        Ran {
            gone: false,
            deferred: self.trim(Keep::UndoTop, 0, 0),
        }
    }

    /// `rec`'s `done` newest edits were undone and the next one's target
    /// is gone: redo those, oldest first, and drop the whole group, so it
    /// is never left half undone. A rollback step whose target is gone too
    /// is skipped, best effort.
    fn roll_back_undo(&mut self, cx: &mut Lease<'_>, rec: GroupRec, done: u32) -> Ran {
        let defer = rec.bytes > DEFER_BYTES;
        if let Some(q) = self.redo.order.pop_back() {
            self.ops(q).drop_one(End::RedoBack, defer);
        }
        let mut clean = true;
        for _ in 0..done {
            let Some(q) = self.redo.order.pop_back() else {
                break;
            };
            clean &= self.ops(q).redo_drop_back(cx, defer) == Outcome::Done;
        }
        for _ in done + 1..rec.edits {
            let Some(q) = self.undo.order.pop_back() else {
                break;
            };
            self.ops(q).drop_one(End::UndoBack, defer);
        }
        roll_back_report(clean);
        Ran {
            gone: true,
            deferred: defer,
        }
    }

    /// `rec`'s `done` oldest edits were redone and the next one's target is
    /// gone: undo those, newest first, and drop the whole group.
    fn roll_back_redo(&mut self, cx: &mut Lease<'_>, rec: GroupRec, done: u32) -> Ran {
        let defer = rec.bytes > DEFER_BYTES;
        if let Some(q) = self.undo.order.pop_back() {
            self.ops(q).drop_one(End::UndoBack, defer);
        }
        let mut clean = true;
        for _ in 0..done {
            let Some(q) = self.undo.order.pop_back() else {
                break;
            };
            clean &= self.ops(q).undo_drop_back(cx, defer) == Outcome::Done;
        }
        for _ in done + 1..rec.edits {
            let Some(q) = self.redo.order.pop_back() else {
                break;
            };
            self.ops(q).drop_one(End::RedoBack, defer);
        }
        roll_back_report(clean);
        Ran {
            gone: true,
            deferred: defer,
        }
    }
}

/// A rollback whose own steps found a target gone: logged in a debug
/// build (kui-core prints nothing in a release build).
fn roll_back_report(clean: bool) {
    if !clean && cfg!(debug_assertions) {
        eprintln!(
            "kui-core: an undo group's rollback found a target gone too; the rest was put back \
             best effort and the group dropped"
        );
    }
}

impl AppUndo {
    /// A new change: the epoch moves and the redo list goes. Whether the
    /// drop was deferred.
    fn renew(&mut self) -> bool {
        self.epoch = self.epoch.wrapping_add(1);
        self.hub.drop_redo()
    }

    /// Push `edit`, applied already: it merges into the newest edit, joins
    /// the open group (or `into`), or opens a group. The group it landed in,
    /// and whether a drop was deferred.
    fn push<E: UndoEdit>(
        &mut self,
        edit: E,
        into: Option<GroupId>,
        serial: Option<u32>,
        now: Instant,
    ) -> (GroupId, bool) {
        match self.hub.place::<E>() {
            Place::Typed(q) => self.push_typed(q, edit, into, serial, now),
            Place::Boxed => self.push_typed(BOXED, DynEdit::new(edit), into, serial, now),
        }
    }

    /// Whether a push to queue `q` at `now` may merge: the newest group
    /// holds one edit, of `q`, the last push landed there with no undo or
    /// redo since, within [`MERGE_WINDOW`], and nothing newer took a stamp
    /// (no field typing).
    fn mergeable(&self, q: u8, now: Instant) -> bool {
        let hub = &self.hub;
        hub.undo.recs.back().is_some_and(|top| {
            hub.landed == Some(top.stamp)
                && top.stamp == self.stamp
                && top.edits == 1
                && hub.undo.order.back() == Some(&q)
                && hub
                    .last_at
                    .is_some_and(|at| now.saturating_duration_since(at) <= MERGE_WINDOW)
        })
    }

    fn push_typed<E: UndoEdit>(
        &mut self,
        q: u8,
        mut edit: E,
        into: Option<GroupId>,
        serial: Option<u32>,
        now: Instant,
    ) -> (GroupId, bool) {
        let mergeable = into.is_none() && self.mergeable(q, now);
        // Every push, merged or not, is a new change.
        let mut deferred = self.renew();
        let newest = self.stamp;
        let hub = &mut self.hub;
        if mergeable {
            match hub.merge_top(q, edit) {
                Ok(()) => {
                    // The merged group now holds this input's change: the
                    // input's later pushes join it, so one Undo reverses the
                    // input whole.
                    if serial.is_some() {
                        hub.open = serial;
                    }
                    hub.last_at = Some(now);
                    deferred |= hub.trim(Keep::UndoTop, 0, 0);
                    return (GroupId(newest), deferred);
                }
                Err(next) => edit = next,
            }
        }
        let bytes = Typed::<E>::bytes(&edit);
        let joins = hub.undo.recs.back().is_some_and(|top| {
            top.stamp == newest
                && match into {
                    Some(group) => group.0 == top.stamp,
                    None => serial.is_some() && hub.open == serial,
                }
        });
        if joins {
            hub.typed::<E>(q).undo.push_back(edit);
            hub.undo.order.push_back(q);
            if let Some(top) = hub.undo.recs.back_mut() {
                top.edits += 1;
                top.bytes += bytes;
            }
            hub.undo.bytes += bytes;
            hub.landed = Some(newest);
            hub.last_at = Some(now);
            deferred |= hub.trim(Keep::UndoTop, 0, 0);
            return (GroupId(newest), deferred);
        }
        deferred |= hub.trim(Keep::Nothing, 1, bytes);
        self.stamp += 1;
        let stamp = self.stamp;
        let name = edit.name();
        let hub = &mut self.hub;
        hub.typed::<E>(q).undo.push_back(edit);
        hub.undo.order.push_back(q);
        hub.undo.recs.push_back(GroupRec {
            stamp,
            name,
            named: false,
            edits: 1,
            bytes,
        });
        hub.undo.bytes += bytes;
        hub.open = serial;
        hub.landed = Some(stamp);
        hub.last_at = Some(now);
        (GroupId(stamp), deferred)
    }

    /// Name the group the last push landed in, while it is still the
    /// window's newest change. Whether it did.
    fn name(&mut self, name: MenuText) -> bool {
        let hub = &mut self.hub;
        match hub.undo.recs.back_mut() {
            Some(top) if hub.landed == Some(top.stamp) && top.stamp == self.stamp => {
                top.name = name;
                top.named = true;
                true
            }
            _ => false,
        }
    }

    /// Drop both lists: a new change. Whether the drop was deferred.
    fn clear(&mut self) -> bool {
        self.epoch = self.epoch.wrapping_add(1);
        self.hub.clear()
    }

    /// A text field's new history group: the next stamp, a new change.
    /// The stamp, and whether the hub's redo drop was deferred. Under a
    /// modal pop-up (`modal`) the epoch moves and the hub's redo list
    /// stays: the typing is the pop-up's, not the app's.
    fn field_stamp(&mut self, modal: bool) -> (u64, bool) {
        self.stamp += 1;
        if modal {
            self.epoch = self.epoch.wrapping_add(1);
            return (self.stamp, false);
        }
        (self.stamp, self.renew())
    }

    /// The epoch and the newest stamp, as [`Self::state`] gives them. A
    /// `const fn`, so it can neither allocate nor read the clock.
    const fn mark(&self) -> UndoMark {
        UndoMark {
            epoch: self.epoch,
            newest: self.stamp,
        }
    }

    fn state(&self) -> UndoState {
        let undo = self.hub.undo.recs.back();
        let redo = self.hub.redo.recs.back();
        UndoState {
            can_undo: undo.is_some(),
            can_redo: redo.is_some(),
            undo_name: undo.map_or(MenuText::EMPTY, |group| group.name),
            redo_name: redo.map_or(MenuText::EMPTY, |group| group.name),
            undo_top: undo.map(|group| group.stamp),
            redo_top: redo.map(|group| group.stamp),
            epoch: self.epoch,
            newest: self.stamp,
        }
    }

    /// Which tier answers `command`; with `hub` false the hub is out of
    /// reach and reads as empty.
    fn tier(&self, text: &TextUndo, command: Command, hub: bool) -> Tier {
        let undo = self.hub.undo.recs.back().filter(|_| hub);
        let redo = self.hub.redo.recs.back().filter(|_| hub);
        let stamp = |group: &GroupRec| group.stamp;
        tier(text, command, undo.map(stamp), redo.map(stamp), self.epoch)
    }

    /// The Edit menu's Undo and Redo for `text`, the focused field's report
    /// (none: no tops): "Typing" where the field answers, the hub's group's
    /// name where the hub does (empty: a plain "Undo"), `None` (greyed)
    /// where neither does. The same [`tier`] the field and the key route
    /// ask, so the menu names what the key does. With `hub` false the hub
    /// is out of reach and reads as empty. While the field composes, both
    /// are greyed: the key changes nothing then.
    fn edit_titles(&self, text: &TextUndo, hub: bool) -> (Option<MenuText>, Option<MenuText>) {
        let undo = self.hub.undo.recs.back().filter(|_| hub);
        let redo = self.hub.redo.recs.back().filter(|_| hub);
        let (undo_top, redo_top) = (undo.map(|group| group.stamp), redo.map(|group| group.stamp));
        let title = |command, group: Option<&GroupRec>| match tier(
            text, command, undo_top, redo_top, self.epoch,
        ) {
            Tier::Field => Some(TYPING),
            Tier::App => group.map(|group| group.name),
            Tier::Neither => None,
        };
        (title(Command::Undo, undo), title(Command::Redo, redo))
    }
}

/// A text field's typing, in the Edit menu ("Undo Typing"). English inside
/// AppKit's localized prefix until catalogs exist (design 1.12 §3.1).
const TYPING: MenuText = MenuText::from_static("Typing");

/// Which tier answers `command`: Undo the one whose newest group is newer,
/// Redo the one whose next redo is older (it was undone last). A field's
/// redo list counts only while the epoch it recorded holds. While the
/// field composes neither does: the field keeps both keys and changes
/// nothing, so the menu greys both.
fn tier(
    text: &TextUndo,
    command: Command,
    undo: Option<u64>,
    redo: Option<u64>,
    epoch: u32,
) -> Tier {
    if text.composing {
        return Tier::Neither;
    }
    match command {
        Command::Undo => match (text.undo_top, undo) {
            (Some(field), Some(app)) if field > app => Tier::Field,
            (Some(_), None) => Tier::Field,
            (_, Some(_)) => Tier::App,
            (None, None) => Tier::Neither,
        },
        Command::Redo => match (text.redo_top.filter(|_| text.redo_epoch == epoch), redo) {
            (Some(field), Some(app)) if field < app => Tier::Field,
            (Some(_), None) => Tier::Field,
            (_, Some(_)) => Tier::App,
            (None, None) => Tier::Neither,
        },
        _ => Tier::Neither,
    }
}

impl CommandBits {
    /// A dispatched input's delivery starts: until [`Self::end_input`] its
    /// pushes form one group, keyed by `serial`, the window's count of
    /// inputs dispatched, so no new count is kept. One inline store, no
    /// box read. (The count's low 32 bits are 0 once in 2^32 inputs; that
    /// input's pushes are then a group each.)
    #[inline]
    pub(crate) const fn begin_input(&mut self, serial: u32) {
        self.input = serial;
    }

    /// The input is over, its dismissals too: a push before the next one
    /// (an ingest's apply, a deadline) is a group of its own.
    #[inline]
    pub(crate) const fn end_input(&mut self) {
        self.input = 0;
    }

    /// While the hub runs a group, `what` is refused: warned of once a run
    /// in a debug build (and counted in tests). Whether it is.
    fn refused(&mut self, what: &str) -> bool {
        if self.flags & RUNNING == 0 {
            return false;
        }
        #[cfg(test)]
        if let Some(app) = self.app.as_deref_mut() {
            app.undo.refused = app.undo.refused.wrapping_add(1);
        }
        if self.flags & WARNED == 0 {
            self.flags |= WARNED;
            if cfg!(debug_assertions) {
                eprintln!(
                    "kui-core: {what} while the window's undo hub runs an edit's undo or redo \
                     is ignored"
                );
            }
        }
        true
    }

    /// Mark the hub changed, and deferred drops waiting when `deferred`.
    const fn mark_undo(&mut self, deferred: bool) {
        self.flags |= if deferred { UNDO | DROPS } else { UNDO };
    }

    /// Push `edit` at the time `now` gives, read only once the push is
    /// not refused (tests give a planted time).
    fn undo_push<E: UndoEdit>(
        &mut self,
        edit: E,
        into: Option<GroupId>,
        now: impl FnOnce() -> Instant,
    ) -> GroupId {
        if self.refused("undo_push") {
            return GroupId::NONE;
        }
        let serial = (self.input != 0).then_some(self.input);
        let app = self.app.get_or_insert_default();
        let (group, deferred) = app.undo.push(edit, into, serial, now());
        self.mark_undo(deferred);
        group
    }

    /// [`Self::undo_push`] now: the push path's one clock read, for the
    /// merge window (design 1.12 §3.3: one read per push, a user action,
    /// not a frame). Every public push comes through here.
    fn undo_push_now<E: UndoEdit>(&mut self, edit: E, into: Option<GroupId>) -> GroupId {
        self.undo_push(edit, into, Instant::now)
    }

    fn undo_name(&mut self, name: &str) {
        if self.refused("undo_name") {
            return;
        }
        if let Some(app) = self.app.as_deref_mut()
            && app.undo.name(MenuText::new(name))
        {
            self.mark_undo(false);
        }
    }

    fn undo_clear(&mut self) {
        if self.refused("undo_clear") {
            return;
        }
        if let Some(app) = self.app.as_deref_mut() {
            app.undo.clear();
            // Waiting or not, the lists' capacities are checked at the
            // hand-off.
            self.mark_undo(true);
        }
    }

    fn set_undo_limits(&mut self, limits: UndoLimits) {
        if self.refused("set_undo_limits") {
            return;
        }
        let hub = &mut self.app.get_or_insert_default().undo.hub;
        hub.limits = limits;
        // The newest group is kept whatever it holds: the undo list's top,
        // else the group Redo applies next.
        let keep = if hub.undo.recs.is_empty() {
            Keep::RedoTop
        } else {
            Keep::UndoTop
        };
        let deferred = hub.trim(keep, 0, 0);
        self.mark_undo(deferred);
    }

    fn undo_state(&self) -> UndoState {
        self.app
            .as_deref()
            .map_or_else(UndoState::default, |app| app.undo.state())
    }

    fn undo_mark(&self) -> UndoMark {
        self.app
            .as_deref()
            .map_or_else(UndoMark::default, |app| app.undo.mark())
    }

    /// [`Marks::text_undo_void`].
    fn text_undo_void(&mut self, node: NodeId, value: u32) {
        if self.text_undo_held(node).value == value {
            self.text_undo_replace(node, TextUndo::default());
        }
    }

    /// [`EventCx::text_undo_held`]: the report held from `node`, or an
    /// empty one.
    fn text_undo_held(&self, node: NodeId) -> TextUndo {
        match self.app.as_deref().and_then(|app| app.undo.text) {
            Some((held, text)) if held == node => text,
            _ => TextUndo::default(),
        }
    }

    /// [`Marks::text_undo_replace`].
    fn text_undo_replace(&mut self, node: NodeId, text: TextUndo) {
        let Some(app) = self.app.as_deref_mut() else {
            return;
        };
        match &mut app.undo.text {
            Some((held, held_text)) if *held == node && *held_text != text => {
                *held_text = text;
            }
            _ => return,
        }
        self.mark_undo(false);
    }

    fn undo_tier(&self, text: &TextUndo, command: Command, hub: bool) -> Tier {
        match self.app.as_deref() {
            Some(app) => app.undo.tier(text, command, hub),
            None => tier(text, command, None, None, 0),
        }
    }

    /// A field's new history group: the next stamp. Should one come while
    /// the hub runs a group, it moves the sequence and the epoch only (the
    /// hub is out of the box, and its group is sealed); so does one under
    /// a modal pop-up (`modal`).
    fn field_stamp(&mut self, modal: bool) -> u64 {
        let app = self.app.get_or_insert_default();
        let (stamp, deferred) = app.undo.field_stamp(modal);
        self.mark_undo(deferred);
        stamp
    }

    /// `node`'s report, with the window's focus `focus`. A report from a
    /// node that is not the focus never displaces the focused node's (a
    /// field an ingest changed while another has the focus): it is dropped,
    /// not kept, as the menu would name the hub while the key reaches the
    /// focused field. Any other report lands, a leaving field's own in its
    /// `FocusLost` too.
    fn set_text_undo(&mut self, node: NodeId, text: TextUndo, focus: Option<NodeId>) {
        let report = Some((node, text));
        let app = self.app.get_or_insert_default();
        if let Some((held, _)) = app.undo.text
            && Some(held) == focus
            && Some(node) != focus
        {
            return;
        }
        if app.undo.text != report {
            app.undo.text = report;
            self.mark_undo(false);
        }
    }

    /// Seal the open group, then take the hub out to run its newest group
    /// (`redo`: the group undone last): `None` when it holds none, or runs
    /// one now.
    ///
    /// A run takes a stamp no group holds, so after it no group of either
    /// tier is the window's newest: a field's next typing opens a group (a
    /// new change, which drops the hub's redo list unless the field is in a
    /// modal pop-up, see the module's **Modal**), and no push joins a
    /// group that was undone. The epoch stays: a field's redo list holds.
    fn take_hub(&mut self, redo: bool) -> Option<Hub> {
        if self.flags & RUNNING != 0 {
            return None;
        }
        let app = self.app.as_deref_mut()?;
        let hub = &mut app.undo.hub;
        hub.seal();
        if hub.side(redo).recs.is_empty() {
            return None;
        }
        app.undo.stamp += 1;
        self.flags = (self.flags | RUNNING | UNDO) & !WARNED;
        Some(mem::take(&mut app.undo.hub))
    }

    /// Put the hub back after its run.
    fn put_hub(&mut self, hub: Hub, deferred: bool) {
        self.flags &= !RUNNING;
        self.mark_undo(deferred);
        let app = self.app.get_or_insert_default();
        debug_assert!(
            app.undo.hub.is_idle(),
            "a change reached the hub while it ran a group"
        );
        app.undo.hub = hub;
    }
}

/// The app undo hub, from outside a frame: a handler's, a setup's or a
/// deadline's change.
impl Lease<'_> {
    /// Push the edit that reverses a change the app just applied, onto the
    /// window's undo hub. Edits pushed during one input (one click, one
    /// command) form one group, which one Undo reverses; a push outside
    /// any input (a setup, an ingest's apply) is a group of its own. A push
    /// merges into the newest edit when [`UndoEdit::merge`] takes it.
    ///
    /// Every push drops the hub's redo list and moves the window's epoch,
    /// which voids a text field's redo list too. While the hub runs an
    /// edit's undo or redo, a push is ignored ([`GroupId::NONE`]), with one
    /// warning per run in a debug build: an edit's undo may call the app's
    /// usual apply function, which pushes.
    ///
    /// The window's first push makes its app box (once per window, if no
    /// title made it); a type's first push makes its queue (once per type
    /// per window). Then a push allocates nothing once the lists have
    /// grown, but for a window's ninth edit type, which is boxed.
    pub fn undo_push<E: UndoEdit>(&mut self, edit: E) -> GroupId {
        self.phases.marks.commands.undo_push_now(edit, None)
    }

    /// [`Self::undo_push`], joining `group` while it is still the window's
    /// newest change and not undone (a request's edit and its reply's,
    /// which arrive in different steps); otherwise the edit is a group of
    /// its own. The group it landed in.
    pub fn undo_push_into<E: UndoEdit>(&mut self, group: GroupId, edit: E) -> GroupId {
        self.phases.marks.commands.undo_push_now(edit, Some(group))
    }

    /// Name the group the last push landed in ("Split"), while it is still
    /// the window's newest change: the Edit menu shows "Undo Split".
    /// Otherwise a group shows its first edit's name
    /// ([`UndoEdit::name`]). Cut as [`MenuText::new`] cuts.
    pub fn undo_name(&mut self, name: &str) {
        self.phases.marks.commands.undo_name(name);
    }

    /// Drop the hub's undo and redo lists (a full reload of the app's
    /// data, a sign-out): a new change, which voids a text field's redo
    /// list too.
    pub fn undo_clear(&mut self) {
        self.phases.marks.commands.undo_clear();
    }

    /// The hub's bounds, over its undo and redo lists together
    /// ([`UndoLimits::DEFAULT`] until set); the lists are trimmed to them
    /// at once.
    pub fn set_undo_limits(&mut self, limits: UndoLimits) {
        self.phases.marks.commands.set_undo_limits(limits);
    }

    /// The hub as it stands: what Undo and Redo would do, and the window's
    /// sequence.
    ///
    /// While the hub runs an edit's undo or redo, it reads as empty. A
    /// modal pop-up open over the app changes nothing here: the key and the
    /// menu then pass the hub over ([`Self::undo_tier`]).
    #[must_use]
    pub fn undo_state(&self) -> UndoState {
        self.phases.marks.commands.undo_state()
    }

    /// The window's epoch and newest stamp ([`UndoState::epoch`],
    /// [`UndoState::newest`]): the two words a text field reads around each
    /// edit, without the rest of [`Self::undo_state`]. Two words copied: it
    /// allocates nothing and reads no clock.
    #[must_use]
    pub fn undo_mark(&self) -> UndoMark {
        self.phases.marks.commands.undo_mark()
    }

    /// Which tier answers `command` (Undo or Redo; any other is
    /// [`Tier::Neither`]): a text field's history as `text` reports it, or
    /// the hub. The field asks as it takes Undo or Redo, and the window as
    /// it composes the Edit menu, so the menu's title names what the key
    /// does. While the hub runs an edit's undo or redo, or a modal pop-up
    /// (a sheet, an alert) is open and not closing, the hub reads as empty,
    /// so only the field can answer.
    #[must_use]
    pub fn undo_tier(&self, text: &TextUndo, command: Command) -> Tier {
        let hub = !self.phases.modal_open();
        self.phases.marks.commands.undo_tier(text, command, hub)
    }
}

/// The app undo hub, from a handler.
impl EventCx<'_> {
    /// [`Lease::undo_push`]: the edits one input's handlers push form one
    /// group.
    pub fn undo_push<E: UndoEdit>(&mut self, edit: E) -> GroupId {
        self.lease().undo_push(edit)
    }

    /// [`Lease::undo_push_into`].
    pub fn undo_push_into<E: UndoEdit>(&mut self, group: GroupId, edit: E) -> GroupId {
        self.lease().undo_push_into(group, edit)
    }

    /// [`Lease::undo_name`].
    pub fn undo_name(&mut self, name: &str) {
        self.lease().undo_name(name);
    }

    /// [`Lease::undo_clear`].
    pub fn undo_clear(&mut self) {
        self.lease().undo_clear();
    }

    /// [`Lease::undo_state`].
    #[must_use]
    pub fn undo_state(&mut self) -> UndoState {
        self.lease().undo_state()
    }

    /// [`Lease::undo_tier`].
    #[must_use]
    pub fn undo_tier(&mut self, text: &TextUndo, command: Command) -> Tier {
        self.lease().undo_tier(text, command)
    }

    /// [`Lease::undo_mark`].
    #[must_use]
    pub fn undo_mark(&mut self) -> UndoMark {
        self.lease().undo_mark()
    }

    /// The report the window holds from this node
    /// ([`Self::set_text_undo`]): what the Edit menu names while it has the
    /// focus, and what the key it names was meant for. An empty one when
    /// the window holds another node's report, or none. A field reads it as
    /// it takes Undo or Redo, before it reports again: where the menu named
    /// its typing and the field finds it can no longer answer (the program
    /// changed its value behind it since the menu was composed), it refuses
    /// with a beep rather than let the key reach the app's edit behind it.
    #[must_use]
    pub fn text_undo_held(&mut self) -> TextUndo {
        let node = self.node();
        self.lease().phases.marks.commands.text_undo_held(node)
    }

    /// The next stamp of the window's one sequence, for a text field's new
    /// history group (typing after a caret move, a paste): a new change,
    /// so it drops the hub's redo list and moves the window's epoch, and
    /// no push merges into or joins an older group after it. For a field in
    /// a modal pop-up open over the app, the hub's redo list stays; a field
    /// below the pop-up (stamping from a deadline, say) drops it as ever
    /// (see the module's **Modal**).
    pub fn undo_stamp(&mut self) -> u64 {
        let node = self.node();
        let phases = &mut *self.lease().phases;
        let modal = phases.modal_open() && !phases.below_modal(node, None);
        phases.marks.commands.field_stamp(modal)
    }

    /// Report this node's text history after each change, undo or redo:
    /// the window composes the Edit menu from it while this node has the
    /// focus, and reads another node's held report as none, so a field that
    /// takes the focus holding nothing needs no report. An equal report
    /// marks nothing. One from a node without the focus, while the focused
    /// node's report is held (a field an ingest changed behind the focus),
    /// is dropped, not kept: a field holds its history only while it has
    /// the focus, and reports it as it changes.
    pub fn set_text_undo(&mut self, text: TextUndo) {
        let node = self.node();
        let phases = &mut *self.lease().phases;
        let focus = phases.focused();
        phases.marks.commands.set_text_undo(node, text, focus);
    }
}

/// The app undo hub, from an ingest's apply: a reply's edit, with no
/// frame, in a window that is covered or hidden too.
impl Marks {
    /// [`Lease::undo_push`]: a push outside any input is a group of its
    /// own.
    pub fn undo_push<E: UndoEdit>(&mut self, edit: E) -> GroupId {
        self.commands.undo_push_now(edit, None)
    }

    /// [`Lease::undo_push_into`]: a reply's edit joins its request's group.
    pub fn undo_push_into<E: UndoEdit>(&mut self, group: GroupId, edit: E) -> GroupId {
        self.commands.undo_push_now(edit, Some(group))
    }

    /// [`Lease::undo_name`].
    pub fn undo_name(&mut self, name: &str) {
        self.commands.undo_name(name);
    }

    /// [`Lease::undo_clear`].
    pub fn undo_clear(&mut self) {
        self.commands.undo_clear();
    }

    /// For a text widget's state, not an app: the program changed the text
    /// of `node`'s value `value` ([`TextUndo::value`]) behind its history
    /// (an app set a text field's state, an app undo wrote it back, an
    /// ingest did): a text report the window holds from `node` for that
    /// value is emptied, so the Edit menu stops naming the field's typing
    /// at once. The field drops its history itself when it next reads the
    /// value. A report for another value stays: the field shows another
    /// value now. It takes no stamp, and an empty report (or none from
    /// `node`) marks nothing.
    #[doc(hidden)]
    pub fn text_undo_void(&mut self, node: NodeId, value: u32) {
        self.commands.text_undo_void(node, value);
    }

    /// For a text widget, not an app: `node`'s own report, given outside an
    /// event (a text field's Place that finds it turned into a password
    /// field, or bound to another state; its Paint that finds the value
    /// changed behind its history): it replaces a report the window holds
    /// from `node`, so the Edit menu names what the node's key now does
    /// with no event reaching it. A report the window holds from another
    /// node, or none, stays, as `node` holds none there; an equal report
    /// marks nothing.
    #[doc(hidden)]
    pub fn text_undo_replace(&mut self, node: NodeId, text: TextUndo) {
        self.commands.text_undo_replace(node, text);
    }

    /// [`Lease::undo_state`].
    #[must_use]
    pub fn undo_state(&self) -> UndoState {
        self.commands.undo_state()
    }
}

impl Phases {
    /// Compose the Edit menu's Undo and Redo from the hub and the focused
    /// field's report, when either changed or the focus moved since the
    /// last compose, and at each call while a modal root is mounted and at
    /// the first after (its mount, close and unmount move no mark): the
    /// window calls it at its loop iteration's end, before it hands the
    /// titles to its host, and as it attaches a host. One compare of an
    /// inline byte and one of the node table's when nothing changed: the
    /// box is not read. While the hub runs a group it waits for the run's
    /// end.
    #[doc(hidden)]
    #[inline]
    pub fn compose_edit_menu(&mut self) {
        let flags = self.marks.commands.flags;
        let owed = flags & (UNDO | SAW_MODAL) != 0 || self.tree.table.has_modal();
        if flags & RUNNING == 0 && owed {
            self.compose_edit_menu_now();
        }
    }

    /// [`Self::compose_edit_menu`]'s work. The report counts only while its
    /// node has the focus and is mounted (a focus whose node unmounted is
    /// moved at the next re-test) and is not below an open modal (the
    /// focus a modal's mount leaves there is moved at the next input or
    /// re-test, and the key, which runs that check first, cannot reach
    /// it); the hub only while no modal pop-up is open (`modal_open`).
    #[cold]
    #[inline(never)]
    fn compose_edit_menu_now(&mut self) {
        let bits = &mut self.marks.commands;
        bits.flags &= !(UNDO | SAW_MODAL);
        if self.tree.table.has_modal() {
            bits.flags |= SAW_MODAL;
        }
        if bits.app.is_none() {
            return;
        }
        let hub = !self.modal_open();
        let focus = self
            .focused()
            .filter(|&node| hub || !self.below_modal(node, None));
        let table = &self.tree.table;
        let bits = &mut self.marks.commands;
        let Some(app) = bits.app.as_deref() else {
            return;
        };
        let text = match app.undo.text {
            Some((node, text)) if Some(node) == focus && table.contains(node) => text,
            _ => TextUndo::default(),
        };
        let (undo, redo) = app.undo.edit_titles(&text, hub);
        bits.set_edit_titles(undo, redo);
    }

    /// Whether a modal pop-up is open over the app: the window's root lies
    /// below a [`crate::node::NodeFlags::MODAL`] root (a sheet, an alert)
    /// that is not closing (inert while its dismissal waits or its exit
    /// plays), the question the focus trap and the keys ask
    /// (`below_modal`). The app is then out of the keys' reach, its undo
    /// hub too: the key route passes the hub over (a command nothing in
    /// reach answers beeps), and the tier and the Edit menu read it as
    /// empty (design 1.12 §3.3). One compare of the node table's modal
    /// count when none is mounted. [`Self::modal`] counts a closing one
    /// too.
    #[must_use]
    pub(crate) fn modal_open(&self) -> bool {
        self.tree.table.has_modal() && self.below_modal(self.root(), None)
    }

    /// Run the hub's newest group's undo (`Command::Undo`), or redo the
    /// group undone last (`Command::Redo`), with the window's lease: the
    /// key route's fallback when no node handled the command, a held
    /// chord's repeats included, unless a modal pop-up is open over the app
    /// (the route checks that; this call does not). The open group is
    /// sealed first, so a push and an Undo in one batch undo that push only.
    /// When an edit's target is gone ([`Outcome::Gone`]) the group is
    /// rolled back, dropped, and the window beeps.
    ///
    /// Whether the hub had a group to run: when not, the route owes the
    /// beep (but for a repeat). Any other command runs nothing.
    pub fn app_undo(&mut self, command: Command) -> bool {
        let redo = match command {
            Command::Undo => false,
            Command::Redo => true,
            _ => return false,
        };
        let Some(mut hub) = self.marks.commands.take_hub(redo) else {
            return false;
        };
        let ran = {
            let mut lease = self.lease();
            if redo {
                hub.redo_group(&mut lease)
            } else {
                hub.undo_group(&mut lease)
            }
        };
        self.marks.commands.put_hub(hub, ran.deferred);
        if ran.gone {
            self.lease().beep();
        }
        true
    }

    /// Free the edits the hub dropped and deferred (a large redo list a
    /// push cleared, groups past the limits, [`Lease::undo_clear`]), and
    /// shrink the lists a burst left far larger than they are: the loop's
    /// end-of-iteration hand-off, after the frame's present call, so no
    /// large free runs inside an input's handler. One compare of an inline
    /// byte when none wait: the gate is inlined into the caller's crate.
    #[inline]
    pub fn free_undo_drops(&mut self) {
        if self.marks.commands.flags & (DROPS | RUNNING) == DROPS {
            self.free_undo_drops_now();
        }
    }

    /// [`Self::free_undo_drops`]'s work.
    #[cold]
    #[inline(never)]
    fn free_undo_drops_now(&mut self) {
        let bits = &mut self.marks.commands;
        bits.flags &= !DROPS;
        if let Some(app) = bits.app.as_deref_mut() {
            app.undo.hub.release();
        }
    }
}
