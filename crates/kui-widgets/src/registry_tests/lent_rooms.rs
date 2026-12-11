//! A lent part's paint on the widgets that draw one (ADR-055, decision
//! 12): a body reads a part's room from the look in Paint, as Measure,
//! Props and its events do, never from the lent recipe, which carries its
//! fallback's room.
//!
//! Each test mounts one widget under two feels and compares their frames
//! byte for byte. The lending feel is the bare feel over a kernel whose
//! KEY and SUNKEN rooms are skewed: no side and no least size equals a
//! borrowing part's room, so a body that painted in the lent recipe's room
//! would paint elsewhere. The owning feel gives every lent catalog-0 part
//! a row of its own, the lent recipes in the part's own room: the fallback
//! rule applied by hand. Measure, Props and the events read the same room
//! under both, so one frame means the lent part paints where it measures,
//! clips and hits. A third feel owns the very lent recipes, in the
//! fallbacks' rooms: its frame differs, so the part is drawn and its room
//! shows (through Measure as well as Paint); and a switch from it to the
//! lending feel repaints to the lending feel's fresh frame.
//!
//! Paint's own read is shown at a fixed size: two feels whose hint rooms
//! share the least size and differ in insets alone give a hint inside an
//! exact box one size, yet different frames, and a switch between them
//! repaints to the fresh frame; so does a switch that changes the hint's
//! room cell and none of its recipe cells. A release build's stand-in for
//! an action pad (an unregistered panels catalog) paints the pad's labels
//! in the pad's room, not the stand-in recipe's.

use std::ptr;
use std::sync::{Arc, OnceLock};

use kui_core::layout::{EdgeInsets, Size, SizedBox};
use kui_core::numeric::Fixed;
use kui_core::phase::{Config, PAINT, Phases, StateId, TextConfig};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};

use super::{bare_of, probe_kernel};
use crate::feel::{Feel, Finish, Kernel, Layout, Part, PartRow, Recipe};
use crate::look::{RELEASE_UNREGISTERED, UNREGISTERED_HERE};
use crate::{
    ActionBay, ActionBayState, ActionPad, Component, Hint, Keymap, KeymapRow, NumField,
    NumFieldState, Seg, Segmented, SegmentedState, Text, Theme, Themes, Ui, Variant, panels, probe,
};

/// KEY's room, skewed: no side and no least size equals COMPACT's, the
/// room of the parts that lend KEY's row.
static SKEWED_KEY: Layout = Layout {
    insets: EdgeInsets {
        top: 2.0,
        right: 15.0,
        bottom: 7.0,
        left: 9.0,
    },
    min: Size::new(34.0, 32.0),
};

/// SUNKEN's room, skewed the same way against the hint's.
static SKEWED_WELL: Layout = Layout {
    insets: EdgeInsets {
        top: 1.0,
        right: 11.0,
        bottom: 6.0,
        left: 3.0,
    },
    min: Size::ZERO,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

/// The strip's presets: more than fit its width, so it shows page keys.
const DATES: [&str; 8] = [
    "JAN 17", "JAN 24", "JAN 31", "FEB 07", "FEB 14", "FEB 21", "FEB 28", "MAR 07",
];

/// The widget a test mounts, with the part it lends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A number field with steppers: `MICRO_KEY` lends KEY's row.
    NumField,
    /// A standalone hint: `HINT` lends SUNKEN's.
    Hint,
    /// An action pad's staged hint: `HINT` again.
    PadHint,
    /// A keymap row's keycap: `HINT` again.
    Keymap,
    /// A strip's page keys: `STRIP_KEY` lends KEY's.
    StripKey,
    /// A hint inside an exact box: its size is the box's whatever its room.
    FixedHint,
    /// An action pad with a label and no hint.
    PadLabel,
}

/// One widget of [`Kind`], with the states every kind may read.
#[derive(PartialEq)]
struct Screen {
    kind: Kind,
    num: StateId<NumFieldState>,
    bay: StateId<ActionBayState>,
    strip: StateId<SegmentedState>,
    numeric: StyleId,
    text: StyleId,
    small: StyleId,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        match self.kind {
            Kind::NumField => {
                ui.add(NumField::new(self.num, self.numeric).stepper(true));
            }
            Kind::Hint => {
                ui.add(Hint::text("Q", self.small));
            }
            Kind::PadHint => {
                ui.add(
                    ActionBay::new(self.bay).pad(
                        ActionPad::positive()
                            .line1("ADD", self.text)
                            .staged_hints(&[Hint::text("S", self.small)])
                            .staged(true),
                    ),
                );
            }
            Kind::Keymap => {
                ui.add(Keymap::new(
                    &[KeymapRow::text("O", "Open")],
                    self.small,
                    self.text,
                ));
            }
            Kind::FixedHint => {
                let size = Size::new(48.0, 36.0);
                ui.sized(SizedBox::new(size, size)).show(|ui| {
                    ui.add(Hint::text("Q", self.small));
                });
            }
            Kind::PadLabel => {
                ui.add(ActionBay::new(self.bay).pad(ActionPad::positive().line1("ADD", self.text)));
            }
            Kind::StripKey => {
                let segs: [Seg<Text>; 8] = DATES.map(Seg::new);
                ui.sized(SizedBox::new(Size::ZERO, Size::new(300.0, f32::INFINITY)))
                    .show(|ui| {
                        ui.add(
                            Segmented::momentary_of(self.strip, &segs, self.text)
                                .variant(Variant::Strip),
                        );
                    });
            }
        }
    }
}

/// `part`'s probe row with every recipe in `room`. Leaked.
fn in_room(part: Part, room: &'static Layout) -> PartRow {
    PartRow::of(std::array::from_fn(|f| {
        let recipe: &'static Recipe = Box::leak(Box::new(Recipe {
            layout: room,
            ..*probe::FEEL.recipe(part, Finish::ALL[f])
        }));
        recipe
    }))
}

/// The lending feel: the bare feel over the skewed kernel, with the
/// panels catalog's probe look for the action pad. Leaked.
fn lending() -> &'static Feel {
    let kernel = Kernel {
        key: in_room(Part::KEY, &SKEWED_KEY),
        sunken: in_room(Part::SUNKEN, &SKEWED_WELL),
        ..probe_kernel()
    };
    let feel = bare_of(&kernel).with_catalog(&probe::PANELS);
    assert!(feel.fits(), "the lending feel fits");
    Box::leak(Box::new(feel))
}

/// The owning feel: `lending` with every catalog-0 part it lends given a
/// row of its own, its lent recipes in its own room. Leaked.
fn owning(lending: &'static Feel) -> &'static Feel {
    let mut feel = lending.derive("owning");
    for &part in Part::ALL {
        if lending.styles(part) {
            continue;
        }
        let room = part.room();
        feel = feel.row(
            part,
            PartRow::of(std::array::from_fn(|f| {
                let recipe: &'static Recipe = Box::leak(Box::new(Recipe {
                    layout: room,
                    ..*lending.recipe(part, Finish::ALL[f])
                }));
                recipe
            })),
        );
    }
    assert!(feel.fits(), "the owning feel fits");
    Box::leak(Box::new(feel))
}

/// The fallback-room feel: `lending` with every catalog-0 part it lends
/// given the very recipes it lends as its own row, so its room is the
/// fallback's. Leaked.
fn in_fallback_room(lending: &'static Feel) -> &'static Feel {
    let mut feel = lending.derive("fallback rooms");
    for &part in Part::ALL {
        if !lending.styles(part) {
            feel = feel.row(
                part,
                PartRow::of(std::array::from_fn(|f| {
                    lending.recipe(part, Finish::ALL[f])
                })),
            );
        }
    }
    assert!(feel.fits(), "the fallback-room feel fits");
    Box::leak(Box::new(feel))
}

/// Whether `a` and `b` differ on every side and in both least sizes.
fn apart(a: &Layout, b: &Layout) -> bool {
    let ne = |x: f32, y: f32| (x - y).abs() >= 1.0;
    let (i, j) = (a.insets, b.insets);
    ne(i.top, j.top)
        && ne(i.right, j.right)
        && ne(i.bottom, j.bottom)
        && ne(i.left, j.left)
        && ne(a.min.width, b.min.width)
        && ne(a.min.height, b.min.height)
}

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// `kind` mounted under `feel`, past its first frame.
fn mount(feel: &'static Feel, kind: Kind) -> (Phases, Themes) {
    mount_in(feel, kind, &[&panels::CATALOG])
}

/// `kind` mounted under `feel` with `catalogs` registered, past its first
/// frame.
fn mount_in(
    feel: &'static Feel,
    kind: Kind,
    catalogs: &[&'static crate::catalog::Catalog],
) -> (Phases, Themes) {
    let mut declared = DeclaredStyles::new();
    let numeric = declared.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible),
    );
    let text = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let small = declared.declare(&TextStyle::default().font_size(11.0).single_line());
    let config = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(480, 320, 1.0);
    let theme = Theme::new(probe::SCHEME, probe::PALETTE, feel);
    let themes = theme.install_with(&mut unrooted.lease(), catalogs);
    let screen = {
        let mut lease = unrooted.lease();
        Screen {
            kind,
            num: lease.insert_state(|cx| NumFieldState::new(cx, Fixed::new(295, 2))),
            bay: lease.insert_state(ActionBayState::new),
            strip: lease.insert_state(SegmentedState::new),
            numeric,
            text,
            small,
        }
    };
    let mut phases = unrooted.root(themes.root(screen));
    let mut delta = FrameDelta::with_capacity(CAP);
    let frame = phases.frame(true, &mut delta);
    assert_eq!(frame.deferred, 0, "no deferred lane marks");
    (phases, themes)
}

/// Every recorded segment's bytes, through a full replay.
fn replay(phases: &mut Phases) -> Vec<(u32, Vec<u8>)> {
    let mut delta = FrameDelta::with_capacity(CAP);
    let frame = phases.frame(true, &mut delta);
    assert_eq!(frame.deferred, 0, "no deferred lane marks");
    delta
        .segments()
        .iter()
        .map(|s| {
            let bytes = delta
                .runs_of(s)
                .iter()
                .flat_map(|r| delta.run_bytes(r).iter().copied())
                .collect();
            (s.id.index(), bytes)
        })
        .collect()
}

/// Every segment's bytes of `kind` under `feel`.
fn frame_of(feel: &'static Feel, kind: Kind) -> Vec<(u32, Vec<u8>)> {
    replay(&mut mount(feel, kind).0)
}

/// Whether two frames are one, segment by segment.
fn same(a: &[(u32, Vec<u8>)], b: &[(u32, Vec<u8>)]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y)
}

/// `kind` paints the same frame under the lending feel as under the
/// owning one, after the controls: `part` is lent, then owned, and the
/// lent recipe's room is apart from the part's.
fn assert_paints_in_its_room(kind: Kind, part: Part) {
    let lending = lending();
    let owning = owning(lending);
    assert!(
        !lending.styles(part) && owning.styles(part),
        "control: {part:?} is lent, then owned"
    );
    assert!(
        apart(lending.recipe(part, Finish::Neutral).layout, part.room()),
        "control: the lent recipe's room is apart from {part:?}'s"
    );
    assert!(
        ptr::eq(lending.layout(part), part.room()) && ptr::eq(owning.layout(part), part.room()),
        "control: both feels measure {part:?} in its room"
    );
    let lent = frame_of(lending, kind);
    assert!(
        lent.iter().any(|(_, bytes)| !bytes.is_empty()),
        "control: {kind:?} paints"
    );
    let owned = frame_of(owning, kind);
    assert_eq!(lent.len(), owned.len(), "{kind:?}: one segment list");
    for ((id, a), (other, b)) in lent.iter().zip(&owned) {
        assert_eq!(id, other, "{kind:?}: one segment order");
        assert!(
            a == b,
            "{kind:?}: segment {id} paints {part:?} outside its room under the lending feel"
        );
    }
    assert!(
        !same(&frame_of(in_fallback_room(lending), kind), &owned),
        "control: {kind:?} draws {part:?}, and its room shows in the frame"
    );
}

/// A number field's steppers, `MICRO_KEY`s lent KEY's row.
#[test]
fn numfield_steppers_paint_in_their_room() {
    assert_paints_in_its_room(Kind::NumField, Part::MICRO_KEY);
}

/// A hint, lent SUNKEN's row.
#[test]
fn hint_paints_in_its_room() {
    assert_paints_in_its_room(Kind::Hint, Part::HINT);
}

/// An action pad's staged hint, lent SUNKEN's row.
#[test]
fn pad_hint_paints_in_its_room() {
    assert_paints_in_its_room(Kind::PadHint, Part::HINT);
}

/// A keymap row's keycap, a `HINT` lent SUNKEN's row.
#[test]
fn keymap_keycap_paints_in_its_room() {
    assert_paints_in_its_room(Kind::Keymap, Part::HINT);
}

/// A strip's page keys, `STRIP_KEY`s lent KEY's row.
#[test]
fn strip_page_keys_paint_in_their_room() {
    assert_paints_in_its_room(Kind::StripKey, Part::STRIP_KEY);
}

/// A switch from the fallback-room feel to the lending one keeps every
/// recipe and moves the lent parts' rooms alone: each widget measures and
/// repaints to the lending feel's fresh frame.
#[test]
fn a_room_switch_repaints_to_the_fresh_frame() {
    let lending = lending();
    let from = in_fallback_room(lending);
    for kind in [
        Kind::NumField,
        Kind::Hint,
        Kind::PadHint,
        Kind::Keymap,
        Kind::StripKey,
    ] {
        let (mut phases, themes) = mount(from, kind);
        let id = themes.add_feel(&mut phases.lease(), lending);
        assert!(themes.set_feel(&mut phases.lease(), id));
        let mut delta = FrameDelta::with_capacity(CAP);
        let before = phases.visits();
        phases.frame(false, &mut delta);
        let visits = phases.visits().since(before);
        assert!(visits.lane(PAINT) > 0, "{kind:?} repaints");
        assert!(
            same(&replay(&mut phases), &frame_of(lending, kind)),
            "{kind:?}: the switched frame is the fresh one"
        );
    }
}

/// The lending feel with `HINT` given a row of its own: the recipes it
/// lends, in a room of the hint's least size and `insets`. Leaked.
fn hint_in_insets(lending: &'static Feel, name: &'static str, insets: EdgeInsets) -> &'static Feel {
    let room: &'static Layout = Box::leak(Box::new(Layout {
        insets,
        min: Part::HINT.room().min,
    }));
    let feel = lending.derive(name).row(
        Part::HINT,
        PartRow::of(std::array::from_fn(|f| {
            let recipe: &'static Recipe = Box::leak(Box::new(Recipe {
                layout: room,
                ..*lending.recipe(Part::HINT, Finish::ALL[f])
            }));
            recipe
        })),
    );
    assert!(feel.fits(), "{name} fits");
    Box::leak(Box::new(feel))
}

/// Mount a fixed-size hint under `from`, switch to `to`: the hint
/// repaints, to `to`'s fresh frame, which differs from `from`'s.
fn fixed_hint_switch(from: &'static Feel, to: &'static Feel) {
    let fresh = frame_of(to, Kind::FixedHint);
    assert!(
        fresh.iter().any(|(_, bytes)| !bytes.is_empty()),
        "control: the hint paints"
    );
    assert!(
        !same(&frame_of(from, Kind::FixedHint), &fresh),
        "the room shows in the frame at one size: Paint reads it"
    );
    let (mut phases, themes) = mount(from, Kind::FixedHint);
    let id = themes.add_feel(&mut phases.lease(), to);
    assert!(themes.set_feel(&mut phases.lease(), id));
    let mut delta = FrameDelta::with_capacity(CAP);
    let before = phases.visits();
    phases.frame(false, &mut delta);
    assert!(
        phases.visits().since(before).lane(PAINT) > 0,
        "the hint repaints"
    );
    assert!(
        same(&replay(&mut phases), &fresh),
        "the switched frame is the fresh one"
    );
}

/// Inside an exact box a hint is one size whatever its room, so only Paint
/// reads the room's insets. Two feels whose hint rooms differ in insets
/// alone give different frames, and a switch from one to the other
/// repaints to the other's fresh frame. Then the room cell alone: the
/// fallback-room feel draws the hint with the very recipes the lending
/// feel lends it, in SUNKEN's skewed room, and the lending feel in the
/// hint's own; a switch between them writes the room cell and no recipe
/// cell, and still repaints to the fresh frame.
#[test]
fn a_room_insets_switch_at_a_fixed_size_repaints_to_the_fresh_frame() {
    let lending = lending();
    let from = hint_in_insets(
        lending,
        "insets from",
        EdgeInsets {
            top: 2.0,
            right: 3.0,
            bottom: 2.0,
            left: 3.0,
        },
    );
    let to = hint_in_insets(
        lending,
        "insets to",
        EdgeInsets {
            top: 9.0,
            right: 1.0,
            bottom: 1.0,
            left: 14.0,
        },
    );
    assert_eq!(
        from.layout(Part::HINT).min,
        to.layout(Part::HINT).min,
        "control: one least size"
    );
    fixed_hint_switch(from, to);
    let owned = in_fallback_room(lending);
    for finish in Finish::ALL {
        assert!(
            ptr::eq(
                owned.recipe(Part::HINT, finish),
                lending.recipe(Part::HINT, finish)
            ),
            "control: the same recipe cells in {finish:?}"
        );
    }
    assert!(
        apart(owned.layout(Part::HINT), lending.layout(Part::HINT)),
        "control: another room"
    );
    fixed_hint_switch(owned, lending);
}

/// Thread-local release-path flag, cleared on drop (a failed assert
/// included), so a later test on this thread takes the debug path.
struct ReleasePath;

impl ReleasePath {
    fn on() -> Self {
        RELEASE_UNREGISTERED.set(true);
        Self
    }
}

impl Drop for ReleasePath {
    fn drop(&mut self) {
        RELEASE_UNREGISTERED.set(false);
    }
}

/// A release build draws an action pad of an unregistered panels catalog
/// with its stand-in, BASE's recipe, which carries BASE's room; its labels
/// stay in the pad's own room. Two feels whose BASE rows differ in their
/// room alone paint one frame, and the release path ran in each.
#[test]
fn a_stand_in_pad_paints_its_labels_in_the_pad_room() {
    let skewed = probe::FEEL
        .derive("skewed base")
        .row(Part::BASE, in_room(Part::BASE, &SKEWED_KEY));
    assert!(skewed.fits(), "the skewed feel fits");
    let skewed: &'static Feel = Box::leak(Box::new(skewed));
    assert!(
        apart(
            probe::FEEL.recipe(Part::BASE, Finish::Neutral).layout,
            skewed.recipe(Part::BASE, Finish::Neutral).layout
        ),
        "control: the two stand-in recipes' rooms differ on every side"
    );
    let frame = |feel: &'static Feel| {
        let _release = ReleasePath::on();
        let here = UNREGISTERED_HERE.get();
        let frame = replay(&mut mount_in(feel, Kind::PadLabel, &[]).0);
        assert!(
            UNREGISTERED_HERE.get() > here,
            "control: the release path ran under {}",
            feel.name
        );
        frame
    };
    let plain = frame(&probe::FEEL);
    let moved = frame(skewed);
    assert!(
        plain.iter().any(|(_, bytes)| !bytes.is_empty()),
        "control: the pad paints"
    );
    assert!(
        same(&plain, &moved),
        "the pad's labels paint in the pad's room, not the stand-in recipe's"
    );
}
