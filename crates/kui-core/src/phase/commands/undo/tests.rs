//! The app undo hub at kui-core's level (design 1.12 §9, tests 9-14,
//! 40-42, 44-46 and 48): groups by input, one order across edit types and
//! with a text field's history, merging, the limits, rollback, re-entry
//! and deferred drops. Inputs are marked as the key route's `one()` marks
//! them (`begin_input` and `end_input`), and Undo and Redo run as the
//! route's fallback runs them ([`Phases::app_undo`]), each as one input.

use std::mem;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kui_types::{Command, CommandIndex, MenuText};

use super::super::{DROPS, RUNNING, UNDO, WindowApp};
use super::{BOXED, DEFER_BYTES, MERGE_WINDOW, TYPED, TYPING};
use crate::inbox::{Inbox, Never};
use crate::node::{MountSpec, NodeId, NodeKind};
use crate::phase::{Config, Lease, Marks, Phases, StateId};
use crate::slots::At;
use crate::undo::{DynEdit, GroupId, Outcome, TextUndo, Tier, UndoEdit, UndoLimits, UndoMark};

/// The app's data: four values, and a log of each edit's undo (`-tag`)
/// and redo (`+tag`).
#[derive(Default)]
struct Doc {
    values: [i32; 4],
    log: Vec<String>,
    /// Tags whose target a sync removed: their undo and redo answer
    /// `Gone`.
    gone: Vec<String>,
    /// The groups an ingest's pushes landed in.
    landed: Vec<GroupId>,
    /// The groups pushes during a run returned.
    refused: Vec<GroupId>,
    /// Each merged nudge's token address, as its undo saw it.
    tokens: Vec<usize>,
}

/// Write `values[slot] = value` as `tag`'s undo (`sign` `-`) or redo
/// (`+`), unless its target is gone.
fn apply(
    cx: &mut Lease<'_>,
    doc: StateId<Doc>,
    tag: &str,
    sign: char,
    at: (usize, i32),
) -> Outcome {
    cx.update(doc, |doc, _| {
        if doc.gone.iter().any(|gone| gone == tag) {
            return Outcome::Gone;
        }
        doc.values[at.0] = at.1;
        doc.log.push(format!("{sign}{tag}"));
        Outcome::Done
    })
    .unwrap_or(Outcome::Gone)
}

/// The app's own edit: `values[slot]` from `from` to `to`. Never merges.
struct Set {
    doc: StateId<Doc>,
    tag: String,
    slot: usize,
    from: i32,
    to: i32,
}

impl UndoEdit for Set {
    fn name(&self) -> MenuText {
        MenuText::new(&self.tag)
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        apply(cx, self.doc, &self.tag, '-', (self.slot, self.from))
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        apply(cx, self.doc, &self.tag, '+', (self.slot, self.to))
    }
}

/// Another edit type per `N`, as a library's ("Move Tile"): a `Set`
/// inside.
struct Kind<const N: usize>(Set);

impl<const N: usize> UndoEdit for Kind<N> {
    fn name(&self) -> MenuText {
        self.0.name()
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.0.undo(cx)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.0.redo(cx)
    }
}

/// A slider's nudge: merges with the next nudge of its slot, taking its
/// target and its token (moved: the token's box is the next one's).
struct Nudge {
    set: Set,
    token: Box<u64>,
}

impl UndoEdit for Nudge {
    fn name(&self) -> MenuText {
        self.set.name()
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        let token = (&raw const *self.token).addr();
        cx.update(self.set.doc, |doc, _| doc.tokens.push(token));
        self.set.undo(cx)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.set.redo(cx)
    }

    fn merge(&mut self, next: Self) -> Result<(), Self> {
        if next.set.slot != self.set.slot {
            return Err(next);
        }
        self.set.to = next.set.to;
        self.token = next.token;
        Ok(())
    }
}

/// A window with no root and the app's data.
fn window() -> (Phases, StateId<Doc>) {
    let config = Config {
        cells: 64,
        nodes: 64,
        rows: 64,
        ..Config::default()
    };
    let mut phases = Phases::new(config, || {}, ());
    let doc = phases.lease().insert_state(|_| Doc::default());
    (phases, doc)
}

/// Apply `values[slot] = to` as the app does: the edit that reverses it.
fn change(phases: &mut Phases, doc: StateId<Doc>, tag: &str, slot: usize, to: i32) -> Set {
    let from = phases
        .lease()
        .update(doc, |doc, _| mem::replace(&mut doc.values[slot], to))
        .expect("the doc");
    Set {
        doc,
        tag: tag.to_owned(),
        slot,
        from,
        to,
    }
}

/// One dispatched input, marked as the key route's `one()` marks it; the
/// hub's books are checked after it.
fn input<R>(phases: &mut Phases, during: impl FnOnce(&mut Phases) -> R) -> R {
    phases.visits.dispatch();
    let serial = phases.visits.dispatches() as u32;
    phases.marks.commands.begin_input(serial);
    let out = during(phases);
    phases.marks.commands.end_input();
    if let Some(app) = phases.marks.commands.app.as_deref() {
        app.undo.hub.check();
    }
    out
}

/// A push at `at` (the hub's clock for merging).
fn push_at(phases: &mut Phases, edit: impl UndoEdit, at: Instant) -> GroupId {
    phases.marks.commands.undo_push(edit, None, || at)
}

/// Undo, as one input: whether the hub ran a group.
fn undo(phases: &mut Phases) -> bool {
    input(phases, |phases| phases.app_undo(Command::Undo))
}

/// Redo, as one input.
fn redo(phases: &mut Phases) -> bool {
    input(phases, |phases| phases.app_undo(Command::Redo))
}

/// The log since the last read.
fn log(phases: &mut Phases, doc: StateId<Doc>) -> Vec<String> {
    phases
        .lease()
        .update(doc, |doc, _| mem::take(&mut doc.log))
        .expect("the doc")
}

fn values(phases: &mut Phases, doc: StateId<Doc>) -> [i32; 4] {
    phases.lease().state(doc).expect("the doc").values
}

/// The window's app box.
fn app(phases: &Phases) -> &WindowApp {
    phases.marks.commands.app.as_deref().expect("the app box")
}

/// The hub's undo and redo groups.
fn groups(phases: &Phases) -> (usize, usize) {
    let hub = &app(phases).undo.hub;
    (hub.undo.recs.len(), hub.redo.recs.len())
}

/// A nudge of slot 0 from `from` to `to`, applied.
fn nudge(phases: &mut Phases, doc: StateId<Doc>, to: i32) -> Nudge {
    Nudge {
        set: change(phases, doc, "nudge", 0, to),
        token: Box::new(0),
    }
}

/// Test 9: groups undo newest first and redo oldest first; a group's
/// edits undo in reverse and redo in push order, across edit types.
#[test]
fn hub_undo_redo_order() {
    let (mut phases, doc) = window();
    input(&mut phases, |phases| {
        let a1 = change(phases, doc, "a1", 0, 1);
        phases.lease().undo_push(a1);
        let a2 = Kind::<1>(change(phases, doc, "a2", 1, 2));
        phases.lease().undo_push(a2);
    });
    input(&mut phases, |phases| {
        let b1 = change(phases, doc, "b1", 2, 3);
        phases.lease().undo_push(b1);
        let b2 = Kind::<1>(change(phases, doc, "b2", 3, 4));
        phases.lease().undo_push(b2);
        let b3 = change(phases, doc, "b3", 0, 5);
        phases.lease().undo_push(b3);
    });
    assert_eq!(groups(&phases), (2, 0));
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-b3", "-b2", "-b1"]);
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-a2", "-a1"], "across two types");
    assert_eq!(values(&mut phases, doc), [0; 4]);
    assert!(!undo(&mut phases), "nothing left to undo");
    assert!(redo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["+a1", "+a2"]);
    assert!(redo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["+b1", "+b2", "+b3"]);
    assert!(!redo(&mut phases), "nothing left to redo");
    assert_eq!(values(&mut phases, doc), [5, 2, 3, 4]);
}

/// Test 10: three pushes in one handler are one Undo, named as the app
/// names it, else by the first edit; a push outside any input is a group
/// of its own.
#[test]
fn input_is_one_group() {
    let (mut phases, doc) = window();
    let groups_seen = input(&mut phases, |phases| {
        let a = change(phases, doc, "a", 0, 1);
        let first = phases.lease().undo_push(a);
        let b = change(phases, doc, "b", 1, 2);
        let second = phases.lease().undo_push(b);
        phases.lease().undo_name("Split");
        let c = change(phases, doc, "c", 2, 3);
        let third = phases.lease().undo_push(c);
        [first, second, third]
    });
    assert_eq!(groups_seen[0], groups_seen[1], "one group");
    assert_eq!(groups_seen[1], groups_seen[2], "one group");
    assert_eq!(phases.lease().undo_state().undo_name.as_str(), "Split");
    let d = change(&mut phases, doc, "d", 3, 4);
    phases.lease().undo_push(d);
    assert_eq!(groups(&phases), (2, 0), "outside any input: its own group");
    assert_eq!(
        phases.lease().undo_state().undo_name.as_str(),
        "d",
        "an unnamed group shows its first edit's name"
    );
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-d"]);
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-c", "-b", "-a"], "one Undo");
    assert_eq!(values(&mut phases, doc), [0; 4]);
    assert_eq!(phases.lease().undo_state().redo_name.as_str(), "Split");
    assert!(!undo(&mut phases));
}

/// Test 11: ten nudges within a second merge into one group, the merged
/// edit holding the last nudge's token (moved, not cloned); an undo, a
/// field's stamp, another push or a pause between two nudges stops the
/// merge.
#[test]
fn merge_burst() {
    let (mut phases, doc) = window();
    let start = Instant::now();
    let mut last = 0;
    for i in 1..=10 {
        let edit = nudge(&mut phases, doc, i);
        last = (&raw const *edit.token).addr();
        let at = start + Duration::from_millis(50) * i.unsigned_abs();
        input(&mut phases, |phases| push_at(phases, edit, at));
    }
    assert_eq!(groups(&phases), (1, 0), "ten nudges, one group");
    assert!(undo(&mut phases));
    assert_eq!(values(&mut phases, doc), [0; 4], "back before the first");
    assert_eq!(log(&mut phases, doc), ["-nudge"]);
    let tokens = phases
        .lease()
        .update(doc, |doc, _| mem::take(&mut doc.tokens))
        .expect("the doc");
    assert_eq!(tokens, [last], "the last nudge's token, moved");
    assert!(redo(&mut phases));
    assert_eq!(values(&mut phases, doc)[0], 10);

    // An undo between: the redone group is sealed.
    let (mut phases, doc) = window();
    let at = Instant::now();
    let first = nudge(&mut phases, doc, 1);
    input(&mut phases, |phases| push_at(phases, first, at));
    assert!(undo(&mut phases));
    assert!(redo(&mut phases));
    let second = nudge(&mut phases, doc, 2);
    input(&mut phases, |phases| push_at(phases, second, at));
    assert_eq!(groups(&phases), (2, 0), "an undo between");

    // A text field's new group between.
    let (mut phases, doc) = window();
    let first = nudge(&mut phases, doc, 1);
    input(&mut phases, |phases| push_at(phases, first, at));
    input(&mut phases, |phases| {
        phases.marks.commands.field_stamp(false)
    });
    let second = nudge(&mut phases, doc, 2);
    input(&mut phases, |phases| push_at(phases, second, at));
    assert_eq!(groups(&phases), (2, 0), "a field's stamp between");

    // Another push between.
    let (mut phases, doc) = window();
    let first = nudge(&mut phases, doc, 1);
    input(&mut phases, |phases| push_at(phases, first, at));
    let other = change(&mut phases, doc, "other", 1, 5);
    input(&mut phases, |phases| push_at(phases, other, at));
    let second = nudge(&mut phases, doc, 2);
    input(&mut phases, |phases| push_at(phases, second, at));
    assert_eq!(groups(&phases), (3, 0), "another push between");

    // A pause longer than the merge window.
    let (mut phases, doc) = window();
    let first = nudge(&mut phases, doc, 1);
    input(&mut phases, |phases| push_at(phases, first, at));
    let second = nudge(&mut phases, doc, 2);
    let later = at + MERGE_WINDOW + Duration::from_millis(1);
    input(&mut phases, |phases| push_at(phases, second, later));
    assert_eq!(groups(&phases), (2, 0), "a pause between");
}

/// A field's stamp under a modal pop-up moves the sequence and the epoch
/// but spares the hub's redo list, which still runs; the same stamp with
/// none open empties it.
#[test]
fn a_modal_field_stamp_spares_redo() {
    let (mut phases, doc) = window();
    let a = change(&mut phases, doc, "a", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(a));
    assert!(undo(&mut phases));
    let before = phases.lease().undo_state();
    assert!(before.can_redo);
    input(&mut phases, |phases| {
        phases.marks.commands.field_stamp(true)
    });
    let after = phases.lease().undo_state();
    assert!(after.can_redo, "the redo list stays");
    assert!(after.newest > before.newest, "the sequence moves");
    assert_eq!(after.epoch, before.epoch.wrapping_add(1), "the epoch moves");
    assert!(redo(&mut phases), "it runs");
    assert!(undo(&mut phases));
    input(&mut phases, |phases| {
        phases.marks.commands.field_stamp(false)
    });
    assert!(
        !phases.lease().undo_state().can_redo,
        "with none open it empties"
    );
}

/// Test 12: every push, merged or not, empties the hub's redo list and
/// moves the epoch, which voids a text field's redo list.
#[test]
fn push_drops_redo() {
    let (mut phases, doc) = window();
    let a = change(&mut phases, doc, "a", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(a));
    let b = change(&mut phases, doc, "b", 1, 2);
    input(&mut phases, |phases| phases.lease().undo_push(b));
    assert!(undo(&mut phases));
    assert!(phases.lease().undo_state().can_redo);
    let c = change(&mut phases, doc, "c", 2, 3);
    input(&mut phases, |phases| phases.lease().undo_push(c));
    let state = phases.lease().undo_state();
    assert!(!state.can_redo, "a push empties the redo list");
    assert!(!redo(&mut phases));

    // A merged push: the field's redo list, recorded at this epoch,
    // answers Redo until the push.
    let at = Instant::now();
    let first = nudge(&mut phases, doc, 7);
    input(&mut phases, |phases| push_at(phases, first, at));
    let epoch = phases.lease().undo_state().epoch;
    let field = TextUndo {
        undo_top: None,
        redo_top: Some(1),
        redo_epoch: epoch,
        composing: false,
        value: 0,
    };
    assert_eq!(phases.lease().undo_tier(&field, Command::Redo), Tier::Field);
    let second = nudge(&mut phases, doc, 8);
    input(&mut phases, |phases| push_at(phases, second, at));
    assert_eq!(groups(&phases).0, 3, "merged");
    let state = phases.lease().undo_state();
    assert_eq!(state.epoch, epoch.wrapping_add(1), "a merged push moves it");
    assert_eq!(
        phases.lease().undo_tier(&field, Command::Redo),
        Tier::Neither,
        "the field's redo list is void"
    );
}

/// Grows on the heap as it is undone (its redo data), by `big` bytes.
struct Grow {
    set: Set,
    big: usize,
    undone: bool,
}

impl UndoEdit for Grow {
    fn name(&self) -> MenuText {
        self.set.name()
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.undone = true;
        self.set.undo(cx)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.undone = false;
        self.set.redo(cx)
    }

    fn heap_bytes(&self) -> usize {
        if self.undone { self.big } else { 0 }
    }
}

/// Test 13: the 101st group drops the first; the byte bound counts the
/// undo and redo lists together, dropping the oldest undo group, then the
/// farthest redo, never the group just moved.
#[test]
fn limits_drop_oldest() {
    let (mut phases, doc) = window();
    for i in 0..=100 {
        let edit = change(&mut phases, doc, &format!("g{i}"), 0, i);
        input(&mut phases, |phases| phases.lease().undo_push(edit));
    }
    assert_eq!(groups(&phases), (100, 0));
    for _ in 0..100 {
        assert!(undo(&mut phases));
    }
    assert!(!undo(&mut phases), "the first group went");
    let undone = log(&mut phases, doc);
    assert_eq!(undone.len(), 100);
    assert_eq!(undone.last().map(String::as_str), Some("-g1"));
    assert_eq!(values(&mut phases, doc)[0], 0, "g1's from: g0's value");

    let (mut phases, doc) = window();
    phases.lease().set_undo_limits(UndoLimits {
        groups: 100,
        heap_bytes: 1 << 20,
    });
    for (slot, tag) in ["a", "b", "c"].into_iter().enumerate() {
        let edit = Grow {
            set: change(&mut phases, doc, tag, slot, 1),
            big: 600 << 10,
            undone: false,
        };
        input(&mut phases, |phases| phases.lease().undo_push(edit));
    }
    assert!(undo(&mut phases));
    assert_eq!(groups(&phases), (2, 1), "600 KiB: within the bound");
    assert!(undo(&mut phases));
    assert_eq!(
        groups(&phases),
        (0, 1),
        "1.2 MiB over undo and redo: a, then c dropped; b kept"
    );
    assert!(!undo(&mut phases), "a went");
    assert!(redo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-c", "-b", "+b"]);
    assert!(!redo(&mut phases), "c went");
}

/// Test 14: a group's third edit undone finds its target gone: the two
/// undone before it are redone, the group is dropped and the window
/// beeps, its state as before the Undo; a Redo rolls back the same way.
#[test]
fn gone_rolls_back() {
    let (mut phases, doc) = window();
    let before = change(&mut phases, doc, "before", 3, 9);
    phases.lease().undo_push(before);
    input(&mut phases, |phases| {
        for (slot, tag) in ["x", "y", "z"].into_iter().enumerate() {
            let edit = change(phases, doc, tag, slot, 1);
            phases.lease().undo_push(edit);
        }
    });
    assert!(!phases.take_beep());
    let held = values(&mut phases, doc);
    phases
        .lease()
        .update(doc, |doc, _| doc.gone.push("x".to_owned()));
    assert!(undo(&mut phases), "the hub had a group");
    assert_eq!(log(&mut phases, doc), ["-z", "-y", "+y", "+z"]);
    assert_eq!(values(&mut phases, doc), held, "as before the Undo");
    assert!(phases.take_beep(), "a beep");
    assert_eq!(
        groups(&phases),
        (1, 0),
        "the group dropped, the one before kept"
    );
    assert_eq!(phases.lease().undo_state().undo_name.as_str(), "before");

    // A Redo whose second edit's target is gone.
    let (mut phases, doc) = window();
    input(&mut phases, |phases| {
        for (slot, tag) in ["p", "q", "r"].into_iter().enumerate() {
            let edit = change(phases, doc, tag, slot, 1);
            phases.lease().undo_push(edit);
        }
    });
    assert!(undo(&mut phases));
    let held = values(&mut phases, doc);
    log(&mut phases, doc);
    phases
        .lease()
        .update(doc, |doc, _| doc.gone.push("q".to_owned()));
    assert!(redo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["+p", "-p"]);
    assert_eq!(values(&mut phases, doc), held, "as before the Redo");
    assert!(phases.take_beep());
    assert_eq!(groups(&phases), (0, 0));
}

/// Test 40: two clicks that each push, in one dispatched batch (no step
/// between them): two groups.
#[test]
fn two_inputs_two_groups() {
    let (mut phases, doc) = window();
    let a = change(&mut phases, doc, "a", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(a));
    let b = change(&mut phases, doc, "b", 1, 2);
    input(&mut phases, |phases| phases.lease().undo_push(b));
    assert_eq!(groups(&phases), (2, 0));
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-b"]);
    assert_eq!(values(&mut phases, doc), [1, 0, 0, 0]);
}

/// Test 41: a push and an Undo in one batch undo that push only; Undo and
/// Redo seal the group they leave newest, so a nudge after a Redo does
/// not merge into the redone one.
#[test]
fn push_then_undo_one_batch() {
    let (mut phases, doc) = window();
    let early = change(&mut phases, doc, "early", 1, 5);
    phases.lease().undo_push(early);
    let at = Instant::now();
    let first = nudge(&mut phases, doc, 1);
    input(&mut phases, |phases| push_at(phases, first, at));
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-nudge"]);
    assert_eq!(
        values(&mut phases, doc),
        [0, 5, 0, 0],
        "early's change stays"
    );
    assert!(redo(&mut phases));
    let second = nudge(&mut phases, doc, 2);
    input(&mut phases, |phases| push_at(phases, second, at));
    assert_eq!(groups(&phases), (3, 0), "sealed: no merge after the Redo");
    assert!(undo(&mut phases));
    assert_eq!(
        values(&mut phases, doc),
        [1, 5, 0, 0],
        "the second nudge only"
    );
    // A Redo with nothing to redo seals too. A run also takes a stamp, so
    // only this case shows the seal on its own.
    let third = nudge(&mut phases, doc, 3);
    input(&mut phases, |phases| push_at(phases, third, at));
    assert!(!redo(&mut phases), "nothing to redo");
    let fourth = nudge(&mut phases, doc, 4);
    input(&mut phases, |phases| push_at(phases, fourth, at));
    assert_eq!(
        groups(&phases),
        (4, 0),
        "sealed: no merge after an empty Redo"
    );
}

/// An ingest's event: a reply that sets a value, its edit pushed by the
/// apply, into a named group or its own.
struct Reply {
    doc: StateId<Doc>,
    tag: &'static str,
    slot: usize,
    to: i32,
    into: Option<GroupId>,
}

/// The apply: the change, then its edit.
fn reply(doc: &mut Doc, marks: &mut Marks, reply: &mut Reply) {
    let from = mem::replace(&mut doc.values[reply.slot], reply.to);
    let edit = Set {
        doc: reply.doc,
        tag: reply.tag.to_owned(),
        slot: reply.slot,
        from,
        to: reply.to,
    };
    let group = match reply.into {
        Some(group) => marks.undo_push_into(group, edit),
        None => marks.undo_push(edit),
    };
    doc.landed.push(group);
}

/// Test 42: an ingest apply's push after a handler's push in the same step
/// is a group of its own; `undo_push_into` joins a named group while it is
/// the window's newest, and opens its own once it is not.
#[test]
fn ingest_push_own_group() {
    let (mut phases, doc) = window();
    let (inbox, tx) = Inbox::new(phases.changes(), 8, Never);
    phases.lease().own_inbox(inbox, doc, reply);
    let a = change(&mut phases, doc, "a", 0, 1);
    let clicked = input(&mut phases, |phases| phases.lease().undo_push(a));
    let send = |tag, slot, into| Reply {
        doc,
        tag,
        slot,
        to: 2,
        into,
    };
    assert!(tx.push(send("b", 1, None)).is_ok());
    assert_eq!(phases.ingest(), 1);
    let landed = phases.lease().state(doc).expect("the doc").landed.clone();
    assert_ne!(landed[0], clicked, "its own group");
    assert_eq!(groups(&phases), (2, 0));
    assert!(tx.push(send("c", 2, Some(landed[0]))).is_ok());
    assert_eq!(phases.ingest(), 1);
    let landed = phases.lease().state(doc).expect("the doc").landed.clone();
    assert_eq!(landed[1], landed[0], "joined the named group");
    assert!(tx.push(send("d", 3, Some(clicked))).is_ok());
    assert_eq!(phases.ingest(), 1);
    let landed = phases.lease().state(doc).expect("the doc").landed.clone();
    assert_ne!(landed[2], clicked, "no longer the newest: its own group");
    assert_eq!(groups(&phases), (3, 0));
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-d"]);
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-c", "-b"]);
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-a"]);
}

/// Test 44 (and the Undo half of test 16, at this level): Categorize,
/// typing in a field, Undo, Undo, Redo redoes Categorize first, then the
/// typing; each step's tier is what the menu would show.
#[test]
fn redo_order_across_tiers() {
    let (mut phases, doc) = window();
    let categorize = change(&mut phases, doc, "Categorize", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(categorize));
    let typed = input(&mut phases, |phases| {
        phases.marks.commands.field_stamp(false)
    });
    let mut field = TextUndo {
        undo_top: Some(typed),
        redo_top: None,
        redo_epoch: 0,
        composing: false,
        value: 0,
    };
    let tier =
        |phases: &mut Phases, field: &TextUndo, command| phases.lease().undo_tier(field, command);
    assert_eq!(
        tier(&mut phases, &field, Command::Undo),
        Tier::Field,
        "typing is newer"
    );
    // The field undoes its typing, recording the epoch.
    field = TextUndo {
        undo_top: None,
        redo_top: Some(typed),
        redo_epoch: phases.lease().undo_state().epoch,
        composing: false,
        value: 0,
    };
    assert_eq!(tier(&mut phases, &field, Command::Undo), Tier::App);
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-Categorize"]);
    assert_eq!(
        tier(&mut phases, &field, Command::Redo),
        Tier::App,
        "Categorize was undone last"
    );
    assert!(redo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["+Categorize"]);
    assert_eq!(
        tier(&mut phases, &field, Command::Redo),
        Tier::Field,
        "then the typing"
    );
    assert_eq!(tier(&mut phases, &field, Command::Copy), Tier::Neither);
    let none = TextUndo::default();
    assert!(undo(&mut phases));
    assert_eq!(tier(&mut phases, &none, Command::Undo), Tier::Neither);
}

/// Test 45: a library's edit, the app's, the library's again, undone in
/// reverse and redone in order, each type in its own typed queue; a ninth
/// type still lands, boxed.
#[test]
fn mixed_types_one_stack() {
    let (mut phases, doc) = window();
    let tile = Kind::<1>(change(&mut phases, doc, "t1", 0, 1));
    input(&mut phases, |phases| phases.lease().undo_push(tile));
    let own = change(&mut phases, doc, "c", 1, 2);
    input(&mut phases, |phases| phases.lease().undo_push(own));
    let tile = Kind::<1>(change(&mut phases, doc, "t2", 0, 3));
    input(&mut phases, |phases| phases.lease().undo_push(tile));
    let typed = |phases: &Phases| {
        app(phases).undo.hub.queues[..TYPED]
            .iter()
            .flatten()
            .count()
    };
    assert_eq!(typed(&phases), 2, "two types, two typed queues");
    assert!(
        app(&phases).undo.hub.queues[usize::from(BOXED)].is_none(),
        "no box"
    );
    for _ in 0..3 {
        assert!(undo(&mut phases));
    }
    assert_eq!(log(&mut phases, doc), ["-t2", "-c", "-t1"]);
    for _ in 0..3 {
        assert!(redo(&mut phases));
    }
    assert_eq!(log(&mut phases, doc), ["+t1", "+c", "+t2"]);

    /// Apply a change and push its edit, as one input.
    fn push<E: UndoEdit>(phases: &mut Phases, edit: impl FnOnce(&mut Phases) -> E) {
        input(phases, |phases| {
            let edit = edit(phases);
            phases.lease().undo_push(edit)
        });
    }
    push(&mut phases, |phases| {
        Kind::<2>(change(phases, doc, "k2", 2, 1))
    });
    push(&mut phases, |phases| {
        Kind::<3>(change(phases, doc, "k3", 2, 2))
    });
    push(&mut phases, |phases| {
        Kind::<4>(change(phases, doc, "k4", 2, 3))
    });
    push(&mut phases, |phases| {
        Kind::<5>(change(phases, doc, "k5", 2, 4))
    });
    push(&mut phases, |phases| {
        Kind::<6>(change(phases, doc, "k6", 2, 5))
    });
    push(&mut phases, |phases| {
        Kind::<7>(change(phases, doc, "k7", 2, 6))
    });
    assert_eq!(typed(&phases), 8, "eight types");
    push(&mut phases, |phases| {
        Kind::<8>(change(phases, doc, "k8", 3, 7))
    });
    let boxed = app(&phases).undo.hub.queues[usize::from(BOXED)]
        .as_ref()
        .expect("a ninth type is boxed");
    assert_eq!(boxed.ops.lens(), [1, 0, 0]);
    assert!(undo(&mut phases));
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-k8", "-k7"], "one stack");
    assert_eq!(values(&mut phases, doc), [3, 2, 5, 0]);
}

/// Undoes by calling the app's apply function, which pushes, names and
/// clears as it does outside a run.
struct Reenter(Set);

impl UndoEdit for Reenter {
    fn name(&self) -> MenuText {
        self.0.name()
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        let again = Set {
            doc: self.0.doc,
            tag: "again".to_owned(),
            slot: 2,
            from: 0,
            to: 1,
        };
        let group = cx.undo_push(again);
        cx.undo_name("Again");
        cx.undo_clear();
        cx.update(self.0.doc, |doc, _| doc.refused.push(group));
        self.0.undo(cx)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.0.redo(cx)
    }
}

/// Test 46: an edit's undo that pushes, names and clears: nothing lands,
/// each call is refused with one warning for the run, and the box is the
/// one the window had.
#[test]
fn push_during_run_ignored() {
    let (mut phases, doc) = window();
    let edit = Reenter(change(&mut phases, doc, "r", 0, 1));
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    let boxed: *const WindowApp = app(&phases);
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-r"]);
    assert_eq!(
        phases.lease().state(doc).expect("the doc").refused,
        [GroupId::NONE]
    );
    assert_eq!(app(&phases).undo.refused, 3, "push, name and clear");
    assert_ne!(
        phases.marks.commands.flags & super::super::WARNED,
        0,
        "warned"
    );
    assert!(std::ptr::eq(boxed, app(&phases)), "no new box");
    assert_eq!(groups(&phases), (0, 1), "the group undone, nothing pushed");
    let hub = &app(&phases).undo.hub;
    assert_eq!(
        hub.queues.iter().flatten().count(),
        1,
        "no queue for the push"
    );
    assert!(redo(&mut phases));
    assert_eq!(
        phases.marks.commands.flags & super::super::WARNED,
        0,
        "the next run warns again"
    );
    let state = phases.lease().undo_state();
    assert!(state.can_undo);
    assert_eq!(state.undo_name.as_str(), "r");
}

/// Counts its drops; holds `bytes` of heap.
struct Big {
    bytes: Vec<u8>,
    drops: Arc<AtomicUsize>,
}

impl Drop for Big {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

impl UndoEdit for Big {
    fn name(&self) -> MenuText {
        MenuText::from_static("Big")
    }

    fn undo(&mut self, _: &mut Lease<'_>) -> Outcome {
        Outcome::Done
    }

    fn redo(&mut self, _: &mut Lease<'_>) -> Outcome {
        Outcome::Done
    }

    fn heap_bytes(&self) -> usize {
        self.bytes.capacity()
    }
}

/// Test 48: a push that clears a 16 MiB redo list, in an input's handler,
/// frees none of it there: it is freed at the loop's end-of-iteration
/// hand-off. A small redo list is dropped where it goes.
#[test]
fn large_drop_after_present() {
    let (mut phases, doc) = window();
    let drops = Arc::new(AtomicUsize::new(0));
    let big = |size: usize| Big {
        bytes: vec![0; size],
        drops: Arc::clone(&drops),
    };
    input(&mut phases, |phases| {
        for _ in 0..16 {
            phases.lease().undo_push(big(1 << 20));
        }
    });
    assert_eq!(
        groups(&phases),
        (1, 0),
        "the newest group kept past the bound"
    );
    assert!(undo(&mut phases));
    let small = change(&mut phases, doc, "small", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(small));
    assert_eq!(
        drops.load(Ordering::Relaxed),
        0,
        "nothing freed in the handler"
    );
    assert_eq!(groups(&phases), (1, 0));
    phases.free_undo_drops();
    assert_eq!(drops.load(Ordering::Relaxed), 16, "freed at the hand-off");
    phases.free_undo_drops();
    assert_eq!(drops.load(Ordering::Relaxed), 16, "once");

    // A redo list under the bound goes where it is cleared.
    input(&mut phases, |phases| {
        phases.lease().undo_push(big(DEFER_BYTES / 2))
    });
    assert!(undo(&mut phases));
    let other = change(&mut phases, doc, "other", 1, 1);
    input(&mut phases, |phases| phases.lease().undo_push(other));
    assert_eq!(
        drops.load(Ordering::Relaxed),
        17,
        "a small drop is not deferred"
    );
}

/// A merge inside an input makes that input's group the open one: a nudge
/// that merges into the last input's nudge, then another edit in the same
/// input, are one group, which one Undo reverses whole.
#[test]
fn merge_then_push_one_group() {
    let (mut phases, doc) = window();
    let at = Instant::now();
    let first = nudge(&mut phases, doc, 1);
    input(&mut phases, |phases| push_at(phases, first, at));
    input(&mut phases, |phases| {
        let second = nudge(phases, doc, 2);
        push_at(phases, second, at);
        let other = change(phases, doc, "other", 1, 5);
        push_at(phases, other, at);
    });
    assert_eq!(groups(&phases), (1, 0), "the merge and the push after it");
    assert!(undo(&mut phases));
    assert_eq!(values(&mut phases, doc), [0; 4], "both inputs reversed");
    assert_eq!(log(&mut phases, doc), ["-other", "-nudge"]);
    assert!(!undo(&mut phases));
}

/// A limit change keeps the newest group whatever it holds: a bound under
/// one group's bytes drops the older groups, never the newest; with the
/// undo list empty, never the group Redo applies next.
#[test]
fn limit_change_keeps_newest() {
    let tiny = UndoLimits {
        groups: 100,
        heap_bytes: 1,
    };
    let (mut phases, doc) = window();
    for (slot, tag) in ["a", "b"].into_iter().enumerate() {
        let edit = change(&mut phases, doc, tag, slot, 1);
        input(&mut phases, |phases| phases.lease().undo_push(edit));
    }
    phases.lease().set_undo_limits(tiny);
    assert_eq!(groups(&phases), (1, 0), "a dropped, b kept");
    assert_eq!(phases.lease().undo_state().undo_name.as_str(), "b");

    phases.lease().set_undo_limits(UndoLimits::DEFAULT);
    let c = change(&mut phases, doc, "c", 2, 1);
    input(&mut phases, |phases| phases.lease().undo_push(c));
    assert!(undo(&mut phases));
    assert!(undo(&mut phases));
    assert_eq!(groups(&phases), (0, 2));
    phases.lease().set_undo_limits(tiny);
    assert_eq!(groups(&phases), (0, 1), "c (the farthest redo) dropped");
    app(&phases).undo.hub.check();
    assert!(redo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-c", "-b", "+b"]);
}

/// A trim is one drop for the deferral: one push that evicts twenty
/// groups of 100 KiB frees the first ones in the handler only while they
/// stay within 256 KiB together; the rest wait for the hand-off.
#[test]
fn trim_defers_past_256k() {
    let (mut phases, _) = window();
    let drops = Arc::new(AtomicUsize::new(0));
    let big = |size: usize| Big {
        bytes: vec![0; size],
        drops: Arc::clone(&drops),
    };
    phases.lease().set_undo_limits(UndoLimits {
        groups: 100,
        heap_bytes: 2112 << 10,
    });
    for _ in 0..20 {
        input(&mut phases, |phases| {
            phases.lease().undo_push(big(100 << 10))
        });
    }
    assert_eq!(groups(&phases), (20, 0));
    input(&mut phases, |phases| phases.lease().undo_push(big(2 << 20)));
    assert_eq!(groups(&phases), (1, 0), "all twenty dropped");
    assert_eq!(
        drops.load(Ordering::Relaxed),
        2,
        "200 KiB freed in the handler, the rest deferred"
    );
    assert_ne!(phases.marks.commands.flags & DROPS, 0);
    phases.free_undo_drops();
    assert_eq!(drops.load(Ordering::Relaxed), 20, "freed at the hand-off");
}

/// `undo_clear` outside a run: both lists and their queues empty, a new
/// change (the epoch moves), and the hand-off owed (its capacities are
/// checked). Past 256 KiB nothing is freed in the handler; under it, the
/// edits go at once.
#[test]
fn clear_empties_both_lists() {
    let (mut phases, _) = window();
    let drops = Arc::new(AtomicUsize::new(0));
    let big = |size: usize| Big {
        bytes: vec![0; size],
        drops: Arc::clone(&drops),
    };
    for _ in 0..3 {
        input(&mut phases, |phases| {
            phases.lease().undo_push(big(100 << 10))
        });
    }
    assert!(undo(&mut phases));
    assert_eq!(groups(&phases), (2, 1));
    let epoch = phases.lease().undo_state().epoch;
    phases.marks.commands.flags &= !DROPS;
    input(&mut phases, |phases| phases.lease().undo_clear());
    assert_eq!(groups(&phases), (0, 0));
    let state = phases.lease().undo_state();
    assert!(!state.can_undo && !state.can_redo);
    assert_eq!(state.epoch, epoch.wrapping_add(1), "a new change");
    assert_ne!(phases.marks.commands.flags & DROPS, 0, "the hand-off owed");
    assert_eq!(drops.load(Ordering::Relaxed), 0, "300 KiB: deferred");
    let queue = |phases: &Phases| {
        app(phases).undo.hub.queues[0]
            .as_ref()
            .expect("Big's queue")
            .ops
            .lens()
    };
    assert_eq!(queue(&phases), [0, 0, 3]);
    phases.free_undo_drops();
    assert_eq!(drops.load(Ordering::Relaxed), 3);
    assert_eq!(queue(&phases), [0, 0, 0]);

    input(&mut phases, |phases| phases.lease().undo_push(big(1 << 10)));
    input(&mut phases, |phases| phases.lease().undo_clear());
    assert_eq!(
        drops.load(Ordering::Relaxed),
        4,
        "a small clear frees at once"
    );
    assert_eq!(queue(&phases), [0, 0, 0]);
}

/// A rollback drops the edits it never reached: the Gone edit is the
/// group's newest, so the two behind it are dropped untouched, and the
/// next Undo reverses the group before it. The same for a Redo whose
/// first edit is gone.
#[test]
fn rollback_drops_the_rest() {
    let (mut phases, doc) = window();
    let before = change(&mut phases, doc, "before", 3, 9);
    input(&mut phases, |phases| phases.lease().undo_push(before));
    input(&mut phases, |phases| {
        for (slot, tag) in ["x", "y", "z"].into_iter().enumerate() {
            let edit = change(phases, doc, tag, slot, 1);
            phases.lease().undo_push(edit);
        }
    });
    phases
        .lease()
        .update(doc, |doc, _| doc.gone.push("z".to_owned()));
    assert!(undo(&mut phases));
    assert!(phases.take_beep());
    assert_eq!(
        log(&mut phases, doc),
        Vec::<String>::new(),
        "nothing undone"
    );
    assert_eq!(groups(&phases), (1, 0));
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-before"]);
    assert_eq!(values(&mut phases, doc), [1, 1, 1, 0]);

    let (mut phases, doc) = window();
    input(&mut phases, |phases| {
        for (slot, tag) in ["p", "q", "r"].into_iter().enumerate() {
            let edit = change(phases, doc, tag, slot, 1);
            phases.lease().undo_push(edit);
        }
    });
    let after = change(&mut phases, doc, "after", 3, 1);
    input(&mut phases, |phases| phases.lease().undo_push(after));
    assert!(undo(&mut phases));
    assert!(undo(&mut phases));
    log(&mut phases, doc);
    phases
        .lease()
        .update(doc, |doc, _| doc.gone.push("p".to_owned()));
    assert!(redo(&mut phases));
    assert!(phases.take_beep());
    assert_eq!(
        log(&mut phases, doc),
        Vec::<String>::new(),
        "nothing redone"
    );
    assert_eq!(groups(&phases), (0, 1));
    assert!(redo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["+after"]);
}

/// A field's report marks the hub changed (the window composes its Edit
/// menu from it) only when it differs from the last; a push marks it too.
#[test]
fn field_report_marks_on_change() {
    let (mut phases, doc) = window();
    let node = NodeId::for_test(1);
    let report = TextUndo {
        undo_top: Some(1),
        redo_top: None,
        redo_epoch: 0,
        composing: false,
        value: 0,
    };
    let bits = &mut phases.marks.commands;
    bits.set_text_undo(node, report, None);
    assert_ne!(bits.flags & UNDO, 0, "a first report");
    bits.flags &= !UNDO;
    bits.set_text_undo(node, report, None);
    assert_eq!(bits.flags & UNDO, 0, "an equal report marks nothing");
    bits.set_text_undo(NodeId::for_test(2), report, None);
    assert_ne!(bits.flags & UNDO, 0, "another node's");
    bits.flags &= !UNDO;
    let changed = TextUndo {
        undo_top: Some(2),
        ..report
    };
    bits.set_text_undo(NodeId::for_test(2), changed, None);
    assert_ne!(bits.flags & UNDO, 0, "a changed report");
    bits.flags &= !UNDO;
    let edit = change(&mut phases, doc, "a", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    assert_ne!(phases.marks.commands.flags & UNDO, 0, "a push");
}

/// A program's write voids the window's report from the field it wrote,
/// for the value it wrote (the Edit menu stops naming its typing), marking
/// the menu once; a void of an empty report, of another node's, or of the
/// field's report for another value (one it showed before a rebind) marks
/// nothing.
#[test]
fn a_program_write_voids_the_fields_report() {
    let (mut phases, _doc) = window();
    let node = NodeId::for_test(1);
    let report = TextUndo {
        undo_top: Some(1),
        value: 7,
        ..TextUndo::default()
    };
    let emptied = TextUndo::default();
    let bits = &mut phases.marks.commands;
    assert!(bits.app.is_none(), "the no-box arm");
    bits.text_undo_void(node, 7);
    assert_eq!(bits.flags & UNDO, 0, "no window box: nothing to void");
    assert!(bits.app.is_none(), "and none made");
    bits.set_text_undo(node, report, None);
    bits.flags &= !UNDO;
    bits.text_undo_void(NodeId::for_test(2), 7);
    assert_eq!(bits.flags & UNDO, 0, "another node's write");
    assert_eq!(app(&phases).undo.text, Some((node, report)), "kept");
    let bits = &mut phases.marks.commands;
    bits.text_undo_void(node, 6);
    assert_eq!(bits.flags & UNDO, 0, "a write to another value");
    assert_eq!(app(&phases).undo.text, Some((node, report)), "kept");
    let bits = &mut phases.marks.commands;
    bits.text_undo_void(node, 7);
    assert_ne!(bits.flags & UNDO, 0, "the field's write");
    assert_eq!(
        app(&phases).undo.text,
        Some((node, emptied)),
        "emptied, still the field's"
    );
    let bits = &mut phases.marks.commands;
    bits.flags &= !UNDO;
    bits.text_undo_void(node, 7);
    assert_eq!(bits.flags & UNDO, 0, "an empty report marks nothing");
    assert_eq!(app(&phases).undo.text, Some((node, emptied)));
}

/// What the window holds from a node is what that node reads back
/// (`EventCx::text_undo_held`): its own report, or an empty one while the
/// window holds another node's report, or none.
#[test]
fn a_node_reads_back_only_its_own_report() {
    let (mut phases, _doc) = window();
    let node = NodeId::for_test(1);
    let report = TextUndo {
        undo_top: Some(1),
        value: 3,
        ..TextUndo::default()
    };
    let bits = &mut phases.marks.commands;
    assert_eq!(
        bits.text_undo_held(node),
        TextUndo::default(),
        "no window box"
    );
    bits.set_text_undo(node, report, None);
    assert_eq!(bits.text_undo_held(node), report, "its own");
    assert_eq!(
        bits.text_undo_held(NodeId::for_test(2)),
        TextUndo::default(),
        "another node's"
    );
}

/// A field's report given outside an event replaces the report the window
/// holds from that field, marking the menu once; it leaves another node's
/// report as it is, makes no window box, and an equal report marks
/// nothing.
#[test]
fn a_fields_report_outside_an_event_replaces_only_its_own() {
    let (mut phases, _doc) = window();
    let node = NodeId::for_test(1);
    let both = TextUndo {
        undo_top: Some(1),
        redo_top: Some(2),
        redo_epoch: 3,
        composing: false,
        value: 4,
    };
    let undo_only = TextUndo {
        undo_top: Some(1),
        ..TextUndo::default()
    };
    let bits = &mut phases.marks.commands;
    bits.text_undo_replace(node, undo_only);
    assert_eq!(bits.flags & UNDO, 0, "no window box: nothing to replace");
    assert!(bits.app.is_none(), "and none made");
    bits.set_text_undo(node, both, None);
    bits.flags &= !UNDO;
    bits.text_undo_replace(NodeId::for_test(2), undo_only);
    assert_eq!(bits.flags & UNDO, 0, "another node's report");
    assert_eq!(app(&phases).undo.text, Some((node, both)), "kept");
    let bits = &mut phases.marks.commands;
    bits.text_undo_replace(node, undo_only);
    assert_ne!(bits.flags & UNDO, 0, "the field's own");
    assert_eq!(app(&phases).undo.text, Some((node, undo_only)), "replaced");
    let bits = &mut phases.marks.commands;
    bits.flags &= !UNDO;
    bits.text_undo_replace(node, undo_only);
    assert_eq!(bits.flags & UNDO, 0, "an equal report marks nothing");
}

/// The two words a field reads around an edit are the state's epoch and
/// newest stamp, through pushes, undos, redos and a clear.
#[test]
fn undo_mark_is_the_states_epoch_and_newest() {
    let (mut phases, doc) = window();
    let mark = |phases: &mut Phases| {
        let state = phases.lease().undo_state();
        let mark = phases.lease().undo_mark();
        assert_eq!((mark.epoch, mark.newest), (state.epoch, state.newest));
    };
    assert_eq!(
        phases.lease().undo_mark(),
        UndoMark::default(),
        "no window box yet"
    );
    mark(&mut phases);
    let edit = change(&mut phases, doc, "a", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    mark(&mut phases);
    assert!(undo(&mut phases));
    mark(&mut phases);
    assert!(redo(&mut phases));
    mark(&mut phases);
    phases.lease().undo_clear();
    mark(&mut phases);
    assert_ne!(phases.lease().undo_mark(), UndoMark::default());
}

/// A hub run takes a stamp no group holds: a field's group is not the
/// window's newest after it (its typing opens a group, which drops the
/// hub's redo list), a name given after a field's stamp names nothing,
/// and a reply's push into a request's group that was undone and redone
/// makes a group of its own.
#[test]
fn hub_run_takes_a_stamp() {
    let (mut phases, doc) = window();
    let a = change(&mut phases, doc, "a", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(a));
    let field = input(&mut phases, |phases| {
        phases.marks.commands.field_stamp(false)
    });
    phases.lease().undo_name("Renamed");
    assert_eq!(
        phases.lease().undo_state().undo_name.as_str(),
        "a",
        "a field's stamp came after the push"
    );
    assert_eq!(phases.lease().undo_state().newest, field);
    // The app runs Undo outside the key route (a toolbar's button).
    assert!(undo(&mut phases));
    let state = phases.lease().undo_state();
    assert!(
        state.newest > field,
        "the field's group is no longer newest"
    );
    assert!(state.can_redo);
    input(&mut phases, |phases| {
        phases.marks.commands.field_stamp(false)
    });
    assert!(
        !phases.lease().undo_state().can_redo,
        "typing is a new change"
    );

    let (mut phases, doc) = window();
    let request = change(&mut phases, doc, "request", 0, 1);
    let group = input(&mut phases, |phases| phases.lease().undo_push(request));
    assert!(undo(&mut phases));
    assert!(redo(&mut phases));
    let reply = change(&mut phases, doc, "reply", 1, 1);
    let landed = phases.marks.undo_push_into(group, reply);
    assert_ne!(landed, group, "a group of its own");
    assert_eq!(groups(&phases), (2, 0));
}

/// An explicit `DynEdit` goes to the boxed queue, as a ninth type's edits
/// do, keeps its edit's name, and undoes like any other.
#[test]
fn dyn_edit_is_boxed() {
    let (mut phases, doc) = window();
    let edit = DynEdit::new(change(&mut phases, doc, "boxed", 0, 3));
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    let hub = &app(&phases).undo.hub;
    let boxed = hub.queues[usize::from(BOXED)]
        .as_ref()
        .expect("the boxed queue");
    assert_eq!(boxed.ops.lens(), [1, 0, 0]);
    assert_eq!(
        hub.queues[..TYPED].iter().flatten().count(),
        0,
        "no typed queue"
    );
    assert_eq!(phases.lease().undo_state().undo_name.as_str(), "boxed");
    assert!(undo(&mut phases));
    assert_eq!(log(&mut phases, doc), ["-boxed"]);
    assert_eq!(values(&mut phases, doc)[0], 0);
}

/// The Edit pair as the window hands it to its host: each item's name, or
/// `None` while greyed. A take carries only the entries that changed, so
/// this keeps the last ones it read.
#[derive(Default)]
struct Shown {
    names: [MenuText; 2],
    edit: u8,
}

impl Shown {
    fn read(&mut self, phases: &mut Phases) -> (Option<String>, Option<String>) {
        if let Some((edit, changed)) = phases.take_menu_titles() {
            self.edit = edit;
            for (entry, text, _) in changed {
                if entry == CommandIndex::UNDO_TITLE || entry == CommandIndex::REDO_TITLE {
                    self.names[entry] = text;
                }
            }
        }
        let item = |entry: usize| {
            (self.edit >> entry & 1 == 1).then(|| self.names[entry].as_str().to_owned())
        };
        (
            item(CommandIndex::UNDO_TITLE),
            item(CommandIndex::REDO_TITLE),
        )
    }
}

fn named(undo: Option<&str>, redo: Option<&str>) -> (Option<String>, Option<String>) {
    (undo.map(str::to_owned), redo.map(str::to_owned))
}

/// While the focused field composes, Cmd-Z changes nothing there, so the
/// Edit menu greys both titles, whichever tier would answer otherwise; the
/// key route's tier is neither, so the menu and the key agree by
/// construction.
#[test]
fn a_composition_greys_both_titles() {
    let (mut phases, doc) = window();
    let edit = change(&mut phases, doc, "cat", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    assert!(undo(&mut phases));
    let edit = change(&mut phases, doc, "dog", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    let titles = |phases: &Phases, text: &TextUndo| app(phases).undo.edit_titles(text, true);
    let typed = TextUndo {
        undo_top: Some(app(&phases).undo.stamp + 1),
        ..TextUndo::default()
    };
    assert_eq!(
        titles(&phases, &typed).0,
        Some(TYPING),
        "the field's typing"
    );
    let composing = TextUndo {
        composing: true,
        ..typed
    };
    assert_eq!(
        titles(&phases, &composing),
        (None, None),
        "over the field's"
    );
    let composing = TextUndo {
        composing: true,
        ..TextUndo::default()
    };
    assert_ne!(titles(&phases, &TextUndo::default()), (None, None));
    assert_eq!(titles(&phases, &composing), (None, None), "over the hub's");
    // The key route asks the same tier: neither answers.
    for command in [Command::Undo, Command::Redo] {
        assert_eq!(
            app(&phases).undo.tier(&composing, command, true),
            Tier::Neither,
            "{command:?}"
        );
    }
}

/// The Edit menu names the tier that answers: "Typing" where the field's
/// report is newer, the hub's group's name where the hub's is, and greys
/// what neither can do. A plain push's group shows its edit's name.
#[test]
fn edit_titles_name_the_tier() {
    let (mut phases, doc) = window();
    let none = TextUndo::default();
    assert_eq!(
        phases
            .marks
            .commands
            .app
            .as_deref()
            .map(|app| app.undo.edit_titles(&none, true)),
        None,
        "no box yet"
    );
    let edit = change(&mut phases, doc, "cat", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    let titles = |phases: &Phases, text: &TextUndo| app(phases).undo.edit_titles(text, true);
    let cat = Some(MenuText::new("cat"));
    assert_eq!(titles(&phases, &none), (cat, None), "the hub's group");
    let newer = TextUndo {
        undo_top: Some(app(&phases).undo.stamp + 1),
        ..none
    };
    assert_eq!(
        titles(&phases, &newer),
        (Some(super::TYPING), None),
        "the field's"
    );
    let older = TextUndo {
        undo_top: Some(0),
        ..none
    };
    assert_eq!(titles(&phases, &older), (cat, None), "the hub's is newer");
    assert!(undo(&mut phases));
    assert_eq!(titles(&phases, &none), (None, cat), "after an Undo");
}

/// Redo names the field's typing where the field undid last (its redo is
/// older than the hub's), while the epoch it recorded holds; a group the
/// app named shows its name.
#[test]
fn edit_titles_name_redo_and_named_groups() {
    let (mut phases, doc) = window();
    let titles = |phases: &Phases, text: &TextUndo| app(phases).undo.edit_titles(text, true);
    let typed = input(&mut phases, |phases| {
        phases.marks.commands.field_stamp(false)
    });
    let edit = change(&mut phases, doc, "cat", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    // Undo reaches the hub's group first, then the field's.
    assert!(undo(&mut phases));
    let undone = TextUndo {
        undo_top: None,
        redo_top: Some(typed),
        redo_epoch: app(&phases).undo.epoch,
        composing: false,
        value: 0,
    };
    let cat = Some(MenuText::new("cat"));
    assert_eq!(
        titles(&phases, &undone),
        (None, Some(super::TYPING)),
        "the field's redo: undone last"
    );
    let stale = TextUndo {
        redo_epoch: undone.redo_epoch.wrapping_sub(1),
        ..undone
    };
    assert_eq!(titles(&phases, &stale), (None, cat), "a stale epoch");
    input(&mut phases, |phases| {
        let edit = change(phases, doc, "dog", 1, 2);
        phases.lease().undo_push(edit);
        phases.lease().undo_name("Split");
    });
    assert_eq!(
        titles(&phases, &TextUndo::default()),
        (Some(MenuText::new("Split")), None),
        "a named group"
    );
}

/// The compose counts the report only while its node has the focus: a
/// mounted node's newer report, with the focus elsewhere, leaves the hub's
/// title.
#[test]
fn compose_counts_the_focused_report_only() {
    let (mut phases, doc) = window();
    let mut shown = Shown::default();
    let edit = change(&mut phases, doc, "cat", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    let root = phases.lease().root();
    let node = phases
        .lease()
        .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
        .expect("a mount");
    let newer = TextUndo {
        undo_top: Some(app(&phases).undo.stamp + 1),
        ..TextUndo::default()
    };
    let focus = phases.focused();
    assert_ne!(focus, Some(node), "not the focus");
    phases.marks.commands.set_text_undo(node, newer, focus);
    phases.compose_edit_menu();
    assert_eq!(shown.read(&mut phases), named(Some("cat"), None));
}

/// The compose runs only while the hub or the report changed or the focus
/// moved (the inline flag), and never while the hub runs a group: then it
/// leaves the titles and the flag for the run's end.
#[test]
fn compose_follows_the_flag() {
    let (mut phases, doc) = window();
    let mut shown = Shown::default();
    phases.compose_edit_menu();
    assert_eq!(shown.read(&mut phases), (None, None), "no box: nothing");
    let edit = change(&mut phases, doc, "cat", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    phases.compose_edit_menu();
    assert_eq!(shown.read(&mut phases), named(Some("cat"), None));
    assert_eq!(
        phases.marks.commands.flags & UNDO,
        0,
        "the compose clears it"
    );

    let planted = Some(MenuText::new("planted"));
    phases.marks.commands.set_edit_titles(planted, None);
    phases.compose_edit_menu();
    assert_eq!(
        shown.read(&mut phases),
        named(Some("planted"), None),
        "no change: no compose"
    );

    phases.marks.commands.flags |= UNDO | RUNNING;
    phases.compose_edit_menu();
    assert_eq!(
        shown.read(&mut phases),
        named(Some("planted"), None),
        "a run"
    );
    assert_ne!(
        phases.marks.commands.flags & UNDO,
        0,
        "kept for the run's end"
    );
    phases.marks.commands.flags &= !RUNNING;
    phases.compose_edit_menu();
    assert_eq!(
        shown.read(&mut phases),
        named(Some("cat"), None),
        "after it"
    );
}

/// A report from a node that is not the focus never displaces the focused
/// node's; a leaving field's own report (the focus already moved) lands.
#[test]
fn unfocused_report_keeps_the_focused() {
    let (mut phases, _) = window();
    let (a, b) = (NodeId::for_test(1), NodeId::for_test(2));
    let report = |top| TextUndo {
        undo_top: Some(top),
        redo_top: None,
        redo_epoch: 0,
        composing: false,
        value: 0,
    };
    let bits = &mut phases.marks.commands;
    bits.set_text_undo(a, report(1), Some(a));
    bits.flags &= !UNDO;
    bits.set_text_undo(b, report(2), Some(a));
    assert_eq!(
        bits.app.as_deref().map(|app| app.undo.text),
        Some(Some((a, report(1)))),
        "b's report while a has the focus"
    );
    assert_eq!(bits.flags & UNDO, 0, "and no mark");
    bits.set_text_undo(a, TextUndo::default(), Some(b));
    assert_eq!(
        bits.app.as_deref().map(|app| app.undo.text),
        Some(Some((a, TextUndo::default()))),
        "a's own, as it leaves"
    );
    bits.set_text_undo(b, report(2), Some(b));
    assert_eq!(
        bits.app.as_deref().map(|app| app.undo.text),
        Some(Some((b, report(2)))),
        "the new focus's"
    );
}

/// A focus move marks the Edit menu for a compose only in a window with
/// an app box: one with no history and no report has nothing to show.
#[test]
fn focus_move_marks_a_window_with_a_box() {
    let (mut phases, doc) = window();
    phases.marks.commands.focus_moved();
    assert_eq!(phases.marks.commands.flags & UNDO, 0, "no box");
    let edit = change(&mut phases, doc, "cat", 0, 1);
    input(&mut phases, |phases| phases.lease().undo_push(edit));
    phases.compose_edit_menu();
    assert_eq!(phases.marks.commands.flags & UNDO, 0);
    phases.marks.commands.focus_moved();
    assert_ne!(phases.marks.commands.flags & UNDO, 0, "a box");
}
