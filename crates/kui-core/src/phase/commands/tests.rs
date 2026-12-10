//! A window's run-time menu titles: written from a lease, a `Props` body
//! and an ingest's apply, stamped per entry, and taken once per change.

use kui_types::{CheckedBar, CommandId, CommandIndex, Item, Menu, MenuText, assert_bar};

use super::super::cx::Marks;
use super::super::{Body, Config, FrameDelta, LaneBits, PROPS, Phases, PropsCx, Rd, lane};
use super::CommandBits;
use crate::inbox::{Inbox, Never};

/// Retitled: entry 2.
const TOTALS: CommandId = CommandId(1);
/// Retitled and gated: entry 3.
const SYNC: CommandId = CommandId(2);
/// Gated only.
const BOLD: CommandId = CommandId(3);

const BAR: CheckedBar = assert_bar(&[
    Menu::app(&[]),
    Menu::new(
        "View",
        &[
            Item::new("Show Totals", TOTALS).retitled(),
            Item::new("Sync", SYNC).hint("S").gated().retitled(),
            Item::new("Bold", BOLD).gated(),
        ],
    ),
    Menu::Edit,
]);

fn phases(root: impl Body) -> Phases {
    let config = Config {
        cells: 64,
        nodes: 64,
        rows: 64,
        menu_bar: &BAR,
        ..Config::default()
    };
    Phases::new(config, || {}, root)
}

/// A changed entry as a take hands it over: its entry, text and stamp.
type Entry = (usize, String, u32);

/// What a take hands over: the Edit pair's bits and each changed entry.
fn taken(phases: &mut Phases) -> Option<(u8, Vec<Entry>)> {
    phases.take_menu_titles().map(|(edit, changed)| {
        let changed = changed
            .map(|(entry, text, stamp)| (entry, text.as_str().to_owned(), stamp))
            .collect();
        (edit, changed)
    })
}

/// The window's titles' box.
fn has_box(phases: &Phases) -> bool {
    phases.marks.commands.app.is_some()
}

/// The menu words grew by the box and the flags; the input serial took
/// their padding, so `Marks` grew by 8 bytes, once.
#[test]
fn the_words_hold_the_box_inline() {
    assert_eq!(size_of::<CommandBits>(), 40);
    assert_eq!(size_of::<Marks>(), 72);
}

/// A title written through the lease is taken once with the next stamp;
/// an equal one marks nothing; a window that writes none has no box and
/// takes nothing, with one compare.
#[test]
fn a_title_is_stamped_and_taken_once() {
    let mut phases = phases(());
    assert_eq!(taken(&mut phases), None, "nothing written");
    phases.lease().set_command_title(TOTALS, "");
    assert!(
        !has_box(&phases),
        "an empty title is the declared one: no box"
    );
    assert_eq!(taken(&mut phases), None);
    phases.lease().set_command_title(TOTALS, "Hide Totals");
    assert!(has_box(&phases), "the first title makes the box");
    assert_eq!(
        taken(&mut phases),
        Some((0, vec![(2, "Hide Totals".to_owned(), 1)]))
    );
    assert_eq!(taken(&mut phases), None, "taken");
    phases.lease().set_command_title(TOTALS, "Hide Totals");
    assert_eq!(taken(&mut phases), None, "an equal title marks nothing");
    let mut lease = phases.lease();
    lease.set_command_title(TOTALS, "Show Totals");
    lease.set_command_title(TOTALS, "Hide Totals");
    assert_eq!(
        taken(&mut phases),
        Some((0, vec![(2, "Hide Totals".to_owned(), 3)])),
        "two writes in one step: the newer, with its stamp"
    );
    let long = "Totals ".repeat(20);
    phases.lease().set_command_title(TOTALS, &long);
    let (_, changed) = taken(&mut phases).expect("a change");
    assert_eq!(
        changed[0].1,
        MenuText::new(&long).as_str(),
        "cut as MenuText"
    );
}

/// A retitled item's title is taken at its entry, a gated one's too, and
/// each entry keeps its own stamp: a change to one retitled item hands
/// over that entry only.
#[test]
fn retitled_app_item() {
    let mut phases = phases(());
    let mut lease = phases.lease();
    lease.set_command_title(TOTALS, "Hide Totals");
    lease.set_command_title(SYNC, "Sync Now");
    assert_eq!(
        taken(&mut phases),
        Some((
            0,
            vec![
                (2, "Hide Totals".to_owned(), 1),
                (3, "Sync Now".to_owned(), 2)
            ]
        ))
    );
    phases.lease().set_command_title(SYNC, "Syncing");
    assert_eq!(
        taken(&mut phases),
        Some((0, vec![(3, "Syncing".to_owned(), 3)])),
        "the other entry stays"
    );
}

/// The Edit pair: enabled with an action's name, or greyed with none;
/// the bits alone changing hand over no entry.
#[test]
fn the_edit_pair_is_set_by_the_hub() {
    let mut phases = phases(());
    let commands = &mut phases.marks.commands;
    commands.set_edit_titles(None, None);
    assert!(!has_box(&phases), "greyed with no box: nothing to hold");
    let commands = &mut phases.marks.commands;
    commands.set_edit_titles(Some(MenuText::from_static("Move")), None);
    assert_eq!(
        taken(&mut phases),
        Some((0b01, vec![(CommandIndex::UNDO_TITLE, "Move".to_owned(), 1)]))
    );
    let commands = &mut phases.marks.commands;
    commands.set_edit_titles(Some(MenuText::from_static("Move")), Some(MenuText::EMPTY));
    assert_eq!(
        taken(&mut phases),
        Some((0b11, vec![])),
        "Redo enabled with a plain title: the bits only"
    );
    let commands = &mut phases.marks.commands;
    commands.set_edit_titles(None, None);
    assert_eq!(
        taken(&mut phases),
        Some((0b00, vec![(CommandIndex::UNDO_TITLE, String::new(), 2)])),
        "greyed: plain titles"
    );
}

/// A root whose `Props` writes Show Totals' title from its field.
struct Bridge {
    shown: bool,
}

impl Body for Bridge {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_command_title(TOTALS, if self.shown { "Hide Totals" } else { "" });
    }
}

/// A `Props` body writes a title as its frame runs, and an ingest's apply
/// as it drains, covered with no frame too.
#[test]
fn props_and_an_ingest_write_titles() {
    let mut phases = phases(Bridge { shown: true });
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    let (_, changed) = taken(&mut phases).expect("the first frame's Props");
    assert_eq!(changed, [(2, "Hide Totals".to_owned(), 1)]);
    let st = phases.lease().insert_state(|_| 0_u8);
    let (inbox, tx) = Inbox::new(phases.changes(), 8, Never);
    phases
        .lease()
        .own_inbox(inbox, st, |_: &mut u8, marks: &mut Marks, now: &mut u32| {
            marks.set_command_title(SYNC, &format!("Synced {now}"));
        });
    tx.push(7).expect("room");
    phases.set_occluded(true);
    assert_eq!(phases.ingest(), 1, "a covered window's ingest");
    let (_, changed) = taken(&mut phases).expect("the apply's title");
    assert_eq!(changed, [(3, "Synced 7".to_owned(), 2)], "with no frame");
    phases.set_occluded(false);
    let mut lease = phases.lease();
    let root = lease.root();
    lease.body_mut::<Bridge>(root).expect("the bridge").shown = false;
    lease.dirty(root, LaneBits::from_bits(1 << PROPS));
    delta.reset();
    phases.frame(false, &mut delta);
    let (_, changed) = taken(&mut phases).expect("the next Props");
    assert_eq!(
        changed,
        [(2, String::new(), 3)],
        "back to the declared title"
    );
}

/// A release build ignores a title for an id the bar does not retitle:
/// no box, nothing to take.
#[test]
#[cfg(not(debug_assertions))]
fn retitled_app_item_ignores_others_in_release() {
    let mut phases = phases(());
    phases.lease().set_command_title(BOLD, "Bolder");
    assert!(!has_box(&phases));
    assert_eq!(taken(&mut phases), None);
}

/// An id the bar does not retitle is refused, not ignored, in a debug
/// build: a gated item too.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "set_command_title: CommandId(3) is not a retitled item")]
fn retitled_app_item_refuses_a_gated_item() {
    let mut phases = phases(());
    phases.lease().set_command_title(BOLD, "Bolder");
}
