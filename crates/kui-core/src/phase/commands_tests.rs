//! The app's menu words in a window: written from a lease, from a `Props`
//! body and from an ingest's apply, and taken once per change.

use kui_types::{CheckedBar, CommandId, Item, Menu, assert_bar};

use super::*;
use crate::inbox::{Inbox, Never};

/// Gated: bit 0 of the enabled word.
const BOLD: CommandId = CommandId(1);
/// Checkable: bit 0 of the checked word.
const GRID: CommandId = CommandId(2);
/// Gated and checkable: bit 1 of each word.
const LIVE: CommandId = CommandId(3);
/// Neither.
const ABOUT: CommandId = CommandId(4);

const BAR: CheckedBar = assert_bar(&[
    Menu::app(&[Item::new("About Notes", ABOUT)]),
    Menu::new(
        "Format",
        &[
            Item::new("Bold", BOLD).gated(),
            Item::new("Show Grid", GRID).checkable(),
            Item::new("Live", LIVE).gated().checkable(),
        ],
    ),
]);

/// Every gated item enabled, none checked.
const FIRST: (u64, u64) = (u64::MAX, 0);

fn config() -> Config {
    Config {
        cells: 64,
        nodes: 64,
        rows: 64,
        menu_bar: &BAR,
        ..Config::default()
    }
}

/// A root whose `Props` writes Bold's and Grid's bits from its fields, as a
/// menu bridge does.
struct Bridge {
    bold: bool,
    grid: bool,
}

impl Body for Bridge {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_command_enabled(BOLD, self.bold);
        cx.set_command_checked(GRID, self.grid);
    }
}

fn frame(phases: &mut Phases) {
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
}

/// The first take carries the words as they start; then only a write that
/// changes a bit is taken, once, with the bit at its item's place.
#[test]
fn a_change_is_taken_once() {
    let mut phases = Phases::new(config(), || {}, ());
    assert_eq!(phases.take_command_words(), Some(FIRST), "the first take");
    assert_eq!(phases.take_command_words(), None, "nothing written");
    let mut lease = phases.lease();
    lease.set_command_enabled(BOLD, true);
    lease.set_command_checked(GRID, false);
    assert_eq!(phases.take_command_words(), None, "no bit changed");
    let mut lease = phases.lease();
    lease.set_command_enabled(LIVE, false);
    lease.set_command_checked(LIVE, true);
    assert_eq!(
        phases.take_command_words(),
        Some((!0b10, 0b10)),
        "Live's bits, the second of each"
    );
    assert_eq!(phases.take_command_words(), None, "taken");
    let mut lease = phases.lease();
    lease.set_command_enabled(LIVE, true);
    lease.set_command_checked(LIVE, false);
    assert_eq!(phases.take_command_words(), Some(FIRST), "back");
    phases.lease().set_command_checked(GRID, true);
    assert_eq!(
        phases.take_command_words(),
        Some((u64::MAX, 0b1)),
        "a check alone"
    );
    phases.lease().set_command_enabled(BOLD, false);
    assert_eq!(
        phases.take_command_words(),
        Some((!0b1, 0b1)),
        "an enable alone"
    );
}

/// The words read as they stand, written or not, and the read takes
/// nothing: the take after it still carries a change, once.
#[test]
fn a_read_takes_nothing() {
    let mut phases = Phases::new(config(), || {}, ());
    assert_eq!(phases.command_words(), FIRST, "as they start");
    assert_eq!(phases.take_command_words(), Some(FIRST), "the first take");
    let mut lease = phases.lease();
    lease.set_command_enabled(LIVE, false);
    lease.set_command_checked(GRID, true);
    let written = (!0b10, 0b1);
    assert_eq!(phases.command_words(), written, "as written");
    assert_eq!(phases.command_words(), written, "read again");
    assert_eq!(phases.take_command_words(), Some(written), "still taken");
    assert_eq!(phases.take_command_words(), None, "once");
    assert_eq!(phases.command_words(), written, "a take changes nothing");
}

/// A `Props` body writes the words as its frame runs, and an ingest's apply
/// as it drains, covered with no frame too.
#[test]
fn props_and_an_ingest_write_the_words() {
    let mut phases = Phases::new(
        config(),
        || {},
        Bridge {
            bold: false,
            grid: true,
        },
    );
    let _ = phases.take_command_words();
    frame(&mut phases);
    assert_eq!(
        phases.take_command_words(),
        Some((!0b1, 0b1)),
        "the first frame's Props"
    );
    let mut lease = phases.lease();
    let root = lease.root();
    lease.body_mut::<Bridge>(root).expect("the bridge").bold = true;
    lease.dirty(root, LaneBits::from_bits(1 << PROPS));
    frame(&mut phases);
    assert_eq!(phases.take_command_words(), Some((u64::MAX, 0b1)));
    let st = phases.lease().insert_state(|_| 0_u8);
    let (inbox, tx) = Inbox::new(phases.changes(), 8, Never);
    phases.lease().own_inbox(
        inbox,
        st,
        |_: &mut u8, marks: &mut Marks, live: &mut bool| {
            marks.set_command_enabled(LIVE, *live);
            marks.set_command_checked(LIVE, *live);
        },
    );
    tx.push(false).expect("room");
    phases.set_occluded(true);
    assert_eq!(phases.ingest(), 1, "a covered window's ingest");
    assert_eq!(
        phases.take_command_words(),
        Some((!0b10, 0b1)),
        "Live disabled and unchecked by the apply, with no frame"
    );
    tx.push(true).expect("room");
    phases.set_occluded(false);
    frame(&mut phases);
    assert_eq!(
        phases.take_command_words(),
        Some((u64::MAX, 0b11)),
        "a frame's ingest"
    );
}

/// An id the bar does not gate is refused, not ignored, in a debug build.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "set_command_enabled: CommandId(2) is not a gated item")]
fn an_item_the_bar_does_not_gate_is_refused() {
    let mut phases = Phases::new(config(), || {}, ());
    phases.lease().set_command_enabled(GRID, false);
}

/// An id the bar does not make checkable is refused, not ignored, in a
/// debug build.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "set_command_checked: CommandId(4) is not a checkable item")]
fn an_item_the_bar_does_not_check_is_refused() {
    let mut phases = Phases::new(config(), || {}, ());
    phases.lease().set_command_checked(ABOUT, true);
}
