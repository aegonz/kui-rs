//! The Edit menu's Undo and Redo follow the window's app undo hub and the
//! focused text field's report (design 1.12 §3.3, U1b): composed at the
//! loop iteration's end, after the frame, and handed to the host's cell
//! with no wake. The edits the hub dropped are freed there too, outside
//! any handler, a covered window's as well.

use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kui_app::CoreWindow;
use kui_app::testing::{Env, Harness};
use kui_core::inbox::{Inbox, Never};
use kui_core::input::{Event, Handled};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::phase::{Body, Config, EventCx, Lease, Marks};
use kui_core::slots::At;
use kui_core::undo::{Outcome, TextUndo, UndoEdit, UndoLimits};
use kui_frame::COVERED_INGEST_PERIOD;
use kui_host::app::host_calls::{HostCall, HostCallCell};
use kui_host::app::window_loop::UiCore;
use kui_host::event::WindowEvent;
use kui_host::window::WindowId;
use kui_types::{Command, CommandIndex, MenuText};

/// An app edit that only names its group.
struct Named(&'static str);

impl UndoEdit for Named {
    fn name(&self) -> MenuText {
        MenuText::from_static(self.0)
    }

    fn undo(&mut self, _: &mut Lease<'_>) -> Outcome {
        Outcome::Done
    }

    fn redo(&mut self, _: &mut Lease<'_>) -> Outcome {
        Outcome::Done
    }
}

/// The Edit pair as the host's cell holds it: each item's name, or `None`
/// while greyed.
type Pair = (Option<String>, Option<String>);

fn menu(calls: &HostCallCell) -> Pair {
    let titles = calls.titles();
    let item = |undo: bool, entry: usize| {
        titles
            .history(undo)
            .then(|| titles.entry(entry).0.as_str().to_owned())
    };
    (
        item(true, CommandIndex::UNDO_TITLE),
        item(false, CommandIndex::REDO_TITLE),
    )
}

fn pair(undo: Option<&str>, redo: Option<&str>) -> Pair {
    (undo.map(str::to_owned), redo.map(str::to_owned))
}

/// A window with an empty root and a counting host cell attached.
fn attached() -> (Harness, Arc<HostCallCell>) {
    let (calls, _sink) = HostCallCell::counting(WindowId::next());
    let cell = Arc::clone(&calls);
    let harness = Harness::with_attached(Env::PANEL, Config::default(), (), |core: CoreWindow| {
        core.with_host_calls(cell)
    });
    (harness, calls)
}

/// A text field's stand-in: as it takes the focus it opens a typing group
/// when told to (`fresh`), and reports its history's top. It reports
/// nothing as it loses the focus.
struct Field {
    fresh: bool,
    top: Option<u64>,
}

impl Body for Field {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::FocusGained { .. }) {
            if mem::take(&mut self.fresh) {
                self.top = Some(cx.undo_stamp());
            }
            cx.set_text_undo(TextUndo {
                undo_top: self.top,
                ..TextUndo::default()
            });
        }
        Handled::No
    }
}

/// Ask for the focus on `to` and run the steps it lands in.
fn focus(harness: &mut Harness, to: Option<NodeId>) {
    harness.edit(|lease| lease.focus(to));
    harness.steps(2);
}

/// Test 19: the menu names the tier that answers ⌘Z, and follows the
/// focus. The focused field's report counts while it has the focus and is
/// mounted: a blur or an unmount gives the menu back to the hub, with no
/// report from the field, an unmount even before the re-test that moves
/// the focus.
#[test]
fn menu_tracks_focus() {
    let (mut harness, calls) = attached();
    let root = harness.root();
    let field = harness.edit(|lease| {
        lease.undo_push(Named("Categorize"));
        let spec = MountSpec {
            flags: NodeFlags::FOCUSABLE,
            ..MountSpec::new(NodeKind::new(1))
        };
        let field = Field {
            fresh: true,
            top: None,
        };
        lease
            .mount(Some(root), At::End, spec, field)
            .expect("a mount")
    });
    harness.steps(4);
    assert_eq!(menu(&calls), pair(Some("Categorize"), None), "the push");
    focus(&mut harness, Some(field));
    assert_eq!(
        menu(&calls),
        pair(Some("Typing"), None),
        "1: the field's group"
    );
    focus(&mut harness, None);
    assert_eq!(menu(&calls), pair(Some("Categorize"), None), "2: blurred");
    focus(&mut harness, Some(field));
    assert_eq!(menu(&calls), pair(Some("Typing"), None), "3: focused again");
    focus(&mut harness, None);
    harness.edit(|lease| lease.undo_push(Named("Rename")));
    harness.steps(2);
    focus(&mut harness, Some(field));
    assert_eq!(
        menu(&calls),
        pair(Some("Rename"), None),
        "4: the push is newer than the field's group"
    );
    focus(&mut harness, None);
    harness.edit(|lease| {
        lease.body_mut::<Field>(field).expect("the field").fresh = true;
    });
    focus(&mut harness, Some(field));
    assert_eq!(menu(&calls), pair(Some("Typing"), None), "5: a new group");
    // 6: the field unmounts.
    // The unmount, and a change that marks the menu in the same edit (any
    // change of the history does: a limits change here), before the next
    // re-test moves the focus.
    harness.edit(|lease| {
        lease.unmount(field).expect("an unmount");
        lease.set_undo_limits(UndoLimits::DEFAULT);
    });
    assert_eq!(harness.core().phases().focused(), Some(field), "no re-test");
    assert_eq!(menu(&calls), pair(Some("Rename"), None), "6: unmounted");
    harness.steps(2);
    assert_eq!(harness.core().phases().focused(), None, "the re-test");
    assert_eq!(menu(&calls), pair(Some("Rename"), None), "6: re-tested");
}

/// A covered window's inbox: each event pushes its edit.
struct Feed;

fn push_named(_: &mut Feed, marks: &mut Marks, edit: &mut Option<Named>) {
    if let Some(edit) = edit.take() {
        marks.undo_push(edit);
    }
}

/// The menu follows the history: Undo and Redo name the group each would
/// run, and grey with nothing to do. One end-of-iteration hand-off
/// composes before it publishes, and a covered window's ingest retitles
/// the menu too, with no frame.
#[test]
fn menu_follows_history() {
    let (mut harness, calls) = attached();
    let (inbox, feed) = Inbox::new(harness.core().changes(), 2, Never);
    harness.edit(|lease| {
        let st = lease.insert_state(|_| Feed);
        lease.own_inbox(inbox, st, push_named);
        lease.undo_push(Named("Categorize"));
    });
    harness.steps(4);
    assert_eq!(menu(&calls), pair(Some("Categorize"), None), "the push");
    let mut app_undo = |command| {
        assert!(harness.core_mut().phases_mut().app_undo(command));
        harness.steps(2);
        menu(&calls)
    };
    assert_eq!(app_undo(Command::Undo), pair(None, Some("Categorize")));
    assert_eq!(app_undo(Command::Redo), pair(Some("Categorize"), None));
    harness.edit(|lease| lease.undo_clear());
    harness.steps(2);
    assert_eq!(menu(&calls), pair(None, None), "nothing left");
    // A window that parks after one hand-off shows what it composed.
    harness
        .core_mut()
        .phases_mut()
        .lease()
        .undo_push(Named("Order"));
    <CoreWindow as UiCore<()>>::hand_off(harness.core_mut());
    assert_eq!(menu(&calls), pair(Some("Order"), None), "one hand-off");

    harness.send(WindowEvent::Occluded { occluded: true });
    let covered = harness.now();
    harness.run_until(covered);
    let presents = harness.presents();
    // The covered window parks after the ingest's iteration: only that
    // iteration's hand-off publishes.
    assert!(feed.try_push(Some(Named("Rename"))).is_ok(), "room");
    harness.run_until(covered + 2 * COVERED_INGEST_PERIOD);
    assert_eq!(menu(&calls), pair(Some("Rename"), None), "covered");
    assert_eq!(harness.presents(), presents, "no frame while covered");
}

/// The Edit menu's Undo and Redo, with no node to handle them, run the
/// group their titles name, and a held chord's repeats the ones before it.
/// With nothing left a press beeps, and a repeat does not.
#[test]
fn the_menus_command_runs_the_group_it_names() {
    let (mut harness, calls) = attached();
    harness.edit(|lease| {
        for name in ["Move", "Sort", "Merge"] {
            lease.undo_push(Named(name));
        }
    });
    harness.steps(4);
    assert_eq!(menu(&calls), pair(Some("Merge"), None), "the pushes");
    let mut send = |command, repeat| {
        drop(calls.take());
        harness.command_repeat(command, repeat);
        harness.steps(2);
        let beeped = calls.take().in_order().any(|call| call == HostCall::Beep);
        (menu(&calls), beeped)
    };
    let (undo, redo) = (Command::Undo, Command::Redo);
    assert_eq!(
        send(undo, false),
        (pair(Some("Sort"), Some("Merge")), false)
    );
    assert_eq!(send(undo, true), (pair(Some("Move"), Some("Sort")), false));
    assert_eq!(send(undo, true), (pair(None, Some("Move")), false));
    assert_eq!(send(undo, true), (pair(None, Some("Move")), false));
    assert_eq!(send(undo, false), (pair(None, Some("Move")), true));
    assert_eq!(send(redo, false), (pair(Some("Move"), Some("Sort")), false));
}

/// A step that changes no history, report or focus copies no title: the
/// cell's generation holds. The setup's history shows as the cell is
/// attached, before the window's first step.
#[test]
fn clean_step_composes_nothing() {
    let (calls, _sink) = HostCallCell::counting(WindowId::next());
    let cell = Arc::clone(&calls);
    let mut harness =
        Harness::with_attached(Env::PANEL, Config::default(), (), |mut core: CoreWindow| {
            core.phases_mut().lease().undo_push(Named("Categorize"));
            let core = core.with_host_calls(Arc::clone(&cell));
            assert_eq!(menu(&cell), pair(Some("Categorize"), None), "attached");
            core
        });
    harness.steps(4);
    let generation = calls.titles().generation();
    harness.edit(|_| {});
    harness.steps(8);
    assert_eq!(calls.titles().generation(), generation, "a clean step");
    assert_eq!(menu(&calls), pair(Some("Categorize"), None));
}

/// A 64 KiB edit that counts its drops.
struct Blob {
    bytes: Vec<u8>,
    freed: Arc<AtomicUsize>,
}

impl Blob {
    fn new(freed: &Arc<AtomicUsize>) -> Self {
        Self {
            bytes: vec![0; 64 << 10],
            freed: Arc::clone(freed),
        }
    }
}

impl Drop for Blob {
    fn drop(&mut self) {
        self.freed.fetch_add(1, Ordering::Relaxed);
    }
}

impl UndoEdit for Blob {
    fn name(&self) -> MenuText {
        MenuText::from_static("Blob")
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

type Seen = Arc<Mutex<Vec<usize>>>;

/// The root: a click pushes a blob, and notes what was freed by then.
struct Pad {
    freed: Arc<AtomicUsize>,
    seen: Seen,
}

impl Body for Pad {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Click { .. }) {
            cx.undo_push(Blob::new(&self.freed));
            let freed = self.freed.load(Ordering::Relaxed);
            self.seen.lock().expect("seen").push(freed);
            return Handled::Yes;
        }
        Handled::No
    }
}

/// A covered window's inbox of blobs: the apply notes what was freed by
/// then.
struct Blobs {
    freed: Arc<AtomicUsize>,
    seen: Vec<usize>,
}

fn push_blob(blobs: &mut Blobs, marks: &mut Marks, blob: &mut Option<Blob>) {
    if let Some(blob) = blob.take() {
        marks.undo_push(blob);
        blobs.seen.push(blobs.freed.load(Ordering::Relaxed));
    }
}

/// Ten blobs pushed and undone: a 640 KiB redo list, which the next push
/// drops. What was freed before it.
fn redo_list(harness: &mut Harness, freed: &Arc<AtomicUsize>) -> usize {
    let phases = harness.core_mut().phases_mut();
    for _ in 0..10 {
        phases.lease().undo_push(Blob::new(freed));
    }
    for _ in 0..10 {
        assert!(phases.app_undo(Command::Undo));
    }
    freed.load(Ordering::Relaxed)
}

/// A push that drops a 640 KiB redo list frees none of it where it runs:
/// not in a click's handler or that step's frame (all of it after the
/// frame, by the step's end), not in a covered window's ingest (all by
/// that iteration's end), and not in a lease's edit (all after the next
/// iteration).
#[test]
fn drops_freed_at_iteration_end() {
    let freed = Arc::new(AtomicUsize::new(0));
    let in_frame: Seen = Arc::default();
    let tap = (Arc::clone(&freed), Arc::clone(&in_frame));
    let seen: Seen = Arc::default();
    let pad = Pad {
        freed: Arc::clone(&freed),
        seen: Arc::clone(&seen),
    };
    let mut harness = Harness::tapped(Env::PANEL, Config::default(), pad, move |_| {
        let freed = tap.0.load(Ordering::Relaxed);
        tap.1.lock().expect("frames").push(freed);
    });
    let root = harness.root();
    let (inbox, blobs) = Inbox::new(harness.core().changes(), 2, Never);
    let st = harness.edit(|lease| {
        lease
            .set_flags(root, NodeFlags::POINTER)
            .expect("the root takes the pointer");
        let st = lease.insert_state(|_| Blobs {
            freed: Arc::clone(&freed),
            seen: Vec::new(),
        });
        lease.own_inbox(inbox, st, push_blob);
        st
    });
    harness.steps(4);

    // A click.
    let before = redo_list(&mut harness, &freed);
    in_frame.lock().expect("frames").clear();
    harness.pointer_click(10.0, 10.0);
    harness.step();
    assert_eq!(*seen.lock().expect("seen"), [before], "in the handler");
    let frames = mem::take(&mut *in_frame.lock().expect("frames"));
    assert!(!frames.is_empty(), "the click's step built a frame");
    assert!(
        frames.iter().all(|&n| n == before),
        "in the frame: {frames:?}"
    );
    assert_eq!(freed.load(Ordering::Relaxed), before + 10, "the step's end");

    // A covered window's ingest.
    let before = redo_list(&mut harness, &freed);
    harness.send(WindowEvent::Occluded { occluded: true });
    let covered = harness.now();
    harness.run_until(covered);
    assert!(blobs.try_push(Some(Blob::new(&freed))).is_ok(), "room");
    harness.run_until(covered + 2 * COVERED_INGEST_PERIOD);
    let lease = harness.core_mut().lease();
    let applied = lease.state(st).expect("the state").seen.clone();
    assert_eq!(applied, [before], "in the apply");
    assert_eq!(freed.load(Ordering::Relaxed), before + 10, "covered");
    harness.send(WindowEvent::Occluded { occluded: false });
    harness.steps(16);

    // A lease's edit.
    let before = redo_list(&mut harness, &freed);
    harness.edit(|lease| lease.undo_push(Blob::new(&freed)));
    assert_eq!(freed.load(Ordering::Relaxed), before, "in the edit");
    harness.steps(2);
    assert_eq!(freed.load(Ordering::Relaxed), before + 10, "next iteration");
}

/// A modal root takes the app's history out of the menu: mounted and
/// unmounted with the focus nowhere, it moves no focus and marks nothing,
/// and the loop's compose follows it all the same (design 1.12 §3.3).
#[test]
fn a_modal_greys_the_apps_history() {
    let (mut harness, calls) = attached();
    harness.edit(|lease| lease.undo_push(Named("Categorize")));
    harness.steps(4);
    assert_eq!(menu(&calls), pair(Some("Categorize"), None));
    let modal = harness.edit(|lease| {
        let spec = MountSpec {
            flags: NodeFlags::MODAL | NodeFlags::POINTER | NodeFlags::KEYS,
            ..MountSpec::new(NodeKind::new(1))
        };
        lease.mount(None, At::End, spec, ()).expect("a modal root")
    });
    harness.steps(2);
    assert_eq!(harness.core().phases().focused(), None);
    assert_eq!(menu(&calls), pair(None, None), "greyed");
    let generation = calls.titles().generation();
    harness.edit(|_| {});
    harness.steps(8);
    assert_eq!(
        calls.titles().generation(),
        generation,
        "the steps under it compose, and publish nothing new"
    );
    harness.edit(|lease| lease.unmount(modal).expect("an unmount"));
    harness.steps(2);
    assert_eq!(menu(&calls), pair(Some("Categorize"), None), "back");
}
