//! The cursor: the hover target's answer at the pointer, in its own
//! coordinates, then its ancestors' up the chain, only `CURSOR` nodes
//! asked; the captor's first; given
//! once per change, kept when the pointer leaves, and asked again at the
//! hover re-test.

use super::dispatch_tests::{CAPTURES, Pad, TAKES, Win, down, mv, stamp, up};
use super::*;
use crate::input::{CursorIcon, Input};

/// `node` gets `POINTER` and `CURSOR` beside its own flags and answers
/// `cursor` (`edge` near its right edge).
fn set(w: &mut Win, node: NodeId, cursor: CursorIcon, edge: Option<CursorIcon>) {
    let old = w.phases.tree.table.node(node).unwrap().flags();
    let mut lease = w.phases.lease();
    let flags = old | NodeFlags::POINTER | NodeFlags::CURSOR;
    lease.set_flags(node, flags).unwrap();
    let pad = lease.body_mut::<Pad>(node).unwrap();
    pad.cursor = Some(cursor);
    pad.edge = edge;
}

/// The hover target answers first, at the pointer in its own coordinates;
/// a node with no answer leaves it to its ancestors on the chain, and with
/// none it is the default. Each change is given once.
#[test]
fn the_cursor_is_the_targets_then_its_chains() {
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(root, "card", [100.0, 100.0, 400.0, 400.0], TAKES);
    let field = w.add(card, "field", [50.0, 50.0, 200.0, 30.0], TAKES);
    w.add(card, "label", [50.0, 200.0, 100.0, 30.0], TAKES);
    set(&mut w, card, CursorIcon::Pointer, None);
    set(&mut w, field, CursorIcon::Text, Some(CursorIcon::ColResize));
    w.frame();
    assert_eq!(w.phases.take_cursor(), None, "nothing asked yet");
    // The field spans 150 to 350 in the window: 300 is 150 in its own.
    w.send(&[mv(300.0, 160.0)]);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Text));
    assert_eq!(w.phases.take_cursor(), None, "given once");
    w.send(&[mv(310.0, 165.0)]);
    assert_eq!(w.phases.take_cursor(), None, "the same cursor");
    w.send(&[mv(348.0, 160.0)]);
    assert_eq!(
        w.phases.take_cursor(),
        Some(CursorIcon::ColResize),
        "its edge, in its own coordinates"
    );
    w.send(&[mv(200.0, 310.0)]);
    assert_eq!(
        w.phases.take_cursor(),
        Some(CursorIcon::Pointer),
        "the label has none: the card's"
    );
    w.send(&[mv(700.0, 700.0)]);
    assert_eq!(
        w.phases.take_cursor(),
        Some(CursorIcon::Default),
        "no chain"
    );
}

/// Only a `CURSOR` node is asked: the card's answer shows over a field
/// without it, whatever the field would say, until the field gets the
/// flag and again once it loses it; each change re-tests the chain at once
/// (it asks for no frame). A chain with no `CURSOR` node is not walked.
#[test]
fn only_a_cursor_node_is_asked() {
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(root, "card", [100.0, 100.0, 400.0, 400.0], TAKES);
    let field = w.add(card, "field", [50.0, 50.0, 200.0, 30.0], TAKES);
    set(&mut w, card, CursorIcon::Pointer, None);
    w.phases.lease().body_mut::<Pad>(field).unwrap().cursor = Some(CursorIcon::Text);
    w.frame();
    w.phases.rehover(w.now);
    w.send(&[mv(200.0, 160.0)]);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Pointer));
    set(&mut w, field, CursorIcon::Text, None);
    w.phases.rehover(w.now);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Text));
    w.phases
        .lease()
        .set_flags(field, NodeFlags::POINTER)
        .unwrap();
    w.phases.rehover(w.now);
    assert_eq!(
        w.phases.take_cursor(),
        Some(CursorIcon::Pointer),
        "the flag cleared"
    );
    assert!(w.phases.asks(), "the card has it");
    w.phases
        .lease()
        .set_flags(card, NodeFlags::POINTER)
        .unwrap();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Default));
    assert!(!w.phases.asks(), "no CURSOR node on the chain");
}

/// A captor answers first while it holds the pointer, wherever the pointer
/// goes, even over a deeper target of its own; once the capture ends the
/// chain under the pointer answers.
#[test]
fn a_captor_answers_first() {
    let mut w = Win::new();
    let root = w.root();
    let list = w.add(root, "list", [100.0, 100.0, 300.0, 300.0], CAPTURES);
    let row = w.add(list, "row", [0.0, 0.0, 300.0, 50.0], TAKES);
    let pane = w.add(root, "pane", [500.0, 100.0, 300.0, 300.0], TAKES);
    set(&mut w, list, CursorIcon::Grab, None);
    set(&mut w, row, CursorIcon::Text, None);
    set(&mut w, pane, CursorIcon::Crosshair, None);
    w.frame();
    w.send(&[mv(110.0, 110.0)]);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Text));
    w.send(&[down(110.0, 110.0)]);
    assert_eq!(w.phases.captor(), Some(list));
    assert_eq!(
        w.phases.take_cursor(),
        Some(CursorIcon::Grab),
        "the captor's"
    );
    w.send(&[mv(600.0, 150.0)]);
    assert_eq!(w.phases.take_cursor(), None, "still the captor's");
    w.send(&[up(600.0, 150.0)]);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Crosshair));
}

/// A captor is asked on its own `CURSOR`, though the chain it froze had no
/// `CURSOR` node: a drag handle that sets the flag once it holds the
/// pointer shows its answer at the next move.
#[test]
fn a_captor_is_asked_without_a_cursor_chain() {
    let mut w = Win::new();
    let root = w.root();
    let handle = w.add(root, "handle", [100.0, 100.0, 50.0, 50.0], CAPTURES);
    w.phases.lease().body_mut::<Pad>(handle).unwrap().cursor = Some(CursorIcon::Grabbing);
    w.frame();
    w.send(&[mv(110.0, 110.0)]);
    assert_eq!(w.phases.take_cursor(), None, "not asked: the default kept");
    w.send(&[down(110.0, 110.0)]);
    assert_eq!(w.phases.captor(), Some(handle));
    set(&mut w, handle, CursorIcon::Grabbing, None);
    w.send(&[mv(300.0, 300.0)]);
    assert!(!w.phases.asks(), "the frozen chain");
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Grabbing));
}

/// The pointer leaving the window keeps the cursor, so coming back over
/// the same node sends nothing; the hover re-test after a frame that moved
/// the node away asks again.
#[test]
fn a_leave_keeps_the_cursor_and_the_re_test_asks_again() {
    let mut w = Win::new();
    let root = w.root();
    let chip = w.add(root, "chip", [100.0, 100.0, 50.0, 50.0], TAKES);
    set(&mut w, chip, CursorIcon::Pointer, None);
    w.frame();
    w.send(&[mv(110.0, 110.0)]);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Pointer));
    w.send(&[Input::Leave { stamp: stamp() }]);
    assert_eq!(w.phases.take_cursor(), None, "a leave keeps it");
    w.send(&[mv(120.0, 120.0)]);
    assert_eq!(w.phases.take_cursor(), None, "back over the chip");
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[0] = [300.0, 300.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    w.frame();
    assert_eq!(w.phases.take_cursor(), None, "not before the re-test");
    w.phases.rehover(w.now);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Default));
}
