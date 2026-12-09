//! Parts as data: each [`Part`] is a handle to its [`PartSpec`].
//!
//! A spec holds the static facts a widget mounts by and a feel is checked
//! by: the part's cap, its focus ring, its shape and which finishes it
//! tones. Catalog 0's specs are [`WIDGET_PARTS`], one per part in
//! local-index order.
//!
//! A part's id names its catalog and its index in that catalog
//! ([`PartId`]), as a node kind does ([`kui_core::node::NodeKind`]). Every
//! part is a catalog-0 part for now, the dashboard's four included
//! ([`crate::dashboard`]).

use std::fmt;

use kui_core::node::CatalogId;

use crate::feel::{FINISHES, Finish, PARTS, Part};

/// A part's id: its catalog and its index in the catalog (its local
/// index). It packs as catalog `<< 8 |` local ([`Self::get`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PartId {
    catalog: CatalogId,
    local: u8,
}

impl PartId {
    /// Part `local` of `catalog`.
    #[must_use]
    pub const fn of(catalog: CatalogId, local: u8) -> Self {
        Self { catalog, local }
    }

    /// The catalog the part belongs to.
    #[must_use]
    pub const fn catalog(self) -> CatalogId {
        self.catalog
    }

    /// The part's index in its catalog.
    #[must_use]
    pub const fn local(self) -> u8 {
        self.local
    }

    /// The packed id: catalog `<< 8 |` local.
    #[must_use]
    pub const fn get(self) -> u16 {
        ((self.catalog.get() as u16) << 8) | self.local as u16
    }
}

/// What a part's recipes draw, as [`crate::Feel::fits`] checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shape {
    /// A box: a face, its shadows, border and seams.
    Box,
    /// A focus ring around a control: ring layers only.
    Ring,
    /// A focus ring drawn inside its control: ring layers with `grow <= 0`.
    FlushRing,
}

/// A set of [`Finish`]es, one bit each.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FinishSet(u8);

impl FinishSet {
    /// No finish.
    pub const NONE: Self = Self(0);

    /// The set of `finishes`.
    #[must_use]
    pub const fn of(finishes: &[Finish]) -> Self {
        let mut bits = 0;
        let mut i = 0;
        while i < finishes.len() {
            bits |= 1 << finishes[i] as u8;
            i += 1;
        }
        Self(bits)
    }

    /// Whether `finish` is in the set.
    #[must_use]
    pub const fn contains(self, finish: Finish) -> bool {
        self.0 & (1 << finish as u8) != 0
    }
}

impl fmt::Debug for FinishSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set()
            .entries(Finish::ALL.iter().filter(|&&finish| self.contains(finish)))
            .finish()
    }
}

/// A part's static facts. [`Part`] reads every fact from here, so no code
/// matches on parts.
#[derive(Debug)]
pub struct PartSpec {
    /// The part's id.
    pub id: PartId,
    /// Its name, as `Debug` prints the part.
    pub name: &'static str,
    /// The most records a recipe of the part may draw in one state
    /// ([`Part::cap`]).
    pub cap: u8,
    /// The chassis rows a node drawing the part owns: 2 for an interactive
    /// part (`row(0)` affine for the press, `row(1)` opacity for fades), 0
    /// otherwise ([`Part::chassis`]).
    pub rows: u8,
    /// The focus-ring part drawn for a standalone interactive node of the
    /// part ([`Part::ring`]). A catalog-0 ring part.
    pub ring: Option<PartId>,
    /// What its recipes draw.
    pub shape: Shape,
    /// Whether it joins a contiguous positioned run ([`Part::positioned`]).
    pub positioned: bool,
    /// Whether its refused state must stay distinct ([`Part::refusable`]).
    pub refusable: bool,
    /// The finishes with a recipe of their own in the shipped feels
    /// ([`Part::toned`]).
    pub toned: FinishSet,
}

/// Catalog 0's local indices, in table order.
pub(crate) mod local {
    pub(crate) const KEY: u8 = 0;
    pub(crate) const FOCUS_RING: u8 = 1;
    pub(crate) const FIELD_RING: u8 = 2;
    pub(crate) const BASE: u8 = 3;
    pub(crate) const SUNKEN: u8 = 4;
    pub(crate) const RAISED: u8 = 5;
    pub(crate) const FLOAT: u8 = 6;
    pub(crate) const ROW: u8 = 7;
    pub(crate) const HALF_ROW: u8 = 8;
    pub(crate) const CENTER_CELL: u8 = 9;
    pub(crate) const ROW_MARK: u8 = 10;
    pub(crate) const TABLE_HEAD: u8 = 11;
    pub(crate) const MICRO_KEY: u8 = 12;
    pub(crate) const SEGMENT_GROUP_IN_ROW: u8 = 13;
    pub(crate) const SEGMENT_GROUP: u8 = 14;
    pub(crate) const GROUP_SEGMENT: u8 = 15;
    pub(crate) const SEGMENT_RING: u8 = 16;
    pub(crate) const HINT: u8 = 17;
    pub(crate) const STRIP: u8 = 18;
    pub(crate) const STRIP_SEGMENT: u8 = 19;
    pub(crate) const STRIP_KEY: u8 = 20;
    pub(crate) const ACTION_BAY: u8 = 21;
    pub(crate) const ACTION_PAD: u8 = 22;
    pub(crate) const CHIP: u8 = 23;
    pub(crate) const LED: u8 = 24;
    pub(crate) const READOUT: u8 = 25;
}

/// A catalog-0 spec with no ring, rows, position, refusal or tone.
const fn plain(local: u8, name: &'static str, cap: u8) -> PartSpec {
    PartSpec {
        id: PartId::of(CatalogId::WIDGETS, local),
        name,
        cap,
        rows: 0,
        ring: None,
        shape: Shape::Box,
        positioned: false,
        refusable: false,
        toned: FinishSet::NONE,
    }
}

/// `spec` as an interactive part: two chassis rows and focus ring `ring`.
const fn interactive(spec: PartSpec, ring: u8) -> PartSpec {
    PartSpec {
        rows: 2,
        ring: Some(PartId::of(CatalogId::WIDGETS, ring)),
        ..spec
    }
}

/// `spec` with its own recipes in `finishes`.
const fn toned(spec: PartSpec, finishes: &[Finish]) -> PartSpec {
    PartSpec {
        toned: FinishSet::of(finishes),
        ..spec
    }
}

/// `spec` as a positioned part (seams and radii by position in a run).
const fn positioned(spec: PartSpec) -> PartSpec {
    PartSpec {
        positioned: true,
        ..spec
    }
}

/// `spec` as a refusable part.
const fn refusable(spec: PartSpec) -> PartSpec {
    PartSpec {
        refusable: true,
        ..spec
    }
}

/// `spec` with shape `shape`.
const fn shaped(spec: PartSpec, shape: Shape) -> PartSpec {
    PartSpec { shape, ..spec }
}

const KEY_TONES: &[Finish] = &[Finish::Primary, Finish::Positive, Finish::Negative];
const SEGMENT_TONES: &[Finish] = &[Finish::Positive, Finish::Negative, Finish::Warning];
const STATUS_TONES: &[Finish] = &[
    Finish::Primary,
    Finish::Positive,
    Finish::Negative,
    Finish::Warning,
];

/// Catalog 0's part specs, by local index.
pub static WIDGET_PARTS: [PartSpec; PARTS] = {
    use local as l;
    [
        toned(
            interactive(plain(l::KEY, "KEY", 5), l::FOCUS_RING),
            KEY_TONES,
        ),
        shaped(plain(l::FOCUS_RING, "FOCUS_RING", 1), Shape::Ring),
        shaped(plain(l::FIELD_RING, "FIELD_RING", 1), Shape::Ring),
        plain(l::BASE, "BASE", 1),
        plain(l::SUNKEN, "SUNKEN", 3),
        plain(l::RAISED, "RAISED", 4),
        plain(l::FLOAT, "FLOAT", 4),
        plain(l::ROW, "ROW", 5),
        plain(l::HALF_ROW, "HALF_ROW", 5),
        plain(l::CENTER_CELL, "CENTER_CELL", 3),
        toned(
            plain(l::ROW_MARK, "ROW_MARK", 1),
            &[Finish::Primary, Finish::Warning],
        ),
        plain(l::TABLE_HEAD, "TABLE_HEAD", 1),
        interactive(plain(l::MICRO_KEY, "MICRO_KEY", 4), l::FOCUS_RING),
        plain(l::SEGMENT_GROUP_IN_ROW, "SEGMENT_GROUP_IN_ROW", 5),
        plain(l::SEGMENT_GROUP, "SEGMENT_GROUP", 5),
        toned(
            positioned(interactive(
                plain(l::GROUP_SEGMENT, "GROUP_SEGMENT", 4),
                l::SEGMENT_RING,
            )),
            SEGMENT_TONES,
        ),
        shaped(plain(l::SEGMENT_RING, "SEGMENT_RING", 1), Shape::FlushRing),
        plain(l::HINT, "HINT", 3),
        plain(l::STRIP, "STRIP", 5),
        toned(
            positioned(interactive(
                plain(l::STRIP_SEGMENT, "STRIP_SEGMENT", 4),
                l::SEGMENT_RING,
            )),
            SEGMENT_TONES,
        ),
        interactive(plain(l::STRIP_KEY, "STRIP_KEY", 4), l::FOCUS_RING),
        plain(l::ACTION_BAY, "ACTION_BAY", 4),
        toned(
            refusable(positioned(interactive(
                plain(l::ACTION_PAD, "ACTION_PAD", 5),
                l::SEGMENT_RING,
            ))),
            SEGMENT_TONES,
        ),
        toned(plain(l::CHIP, "CHIP", 4), STATUS_TONES),
        toned(plain(l::LED, "LED", 2), STATUS_TONES),
        toned(
            refusable(plain(l::READOUT, "READOUT", 5)),
            &[Finish::Positive, Finish::Negative],
        ),
    ]
};

/// Whether every spec in [`WIDGET_PARTS`] is catalog 0's and sits at its
/// own local index, so a [`Part`]'s local index finds its spec and its
/// feel row.
const fn widget_parts_local_matches_index() -> bool {
    let mut i = 0;
    while i < PARTS {
        let id = WIDGET_PARTS[i].id;
        if id.get() != PartId::of(CatalogId::WIDGETS, i as u8).get() {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether every spec's ring is a catalog-0 ring part (not a box), so
/// [`Part::ring`] finds it by its local index.
const fn widget_rings_are_ring_parts() -> bool {
    let mut i = 0;
    while i < PARTS {
        if let Some(ring) = WIDGET_PARTS[i].ring {
            let ring_local = ring.local() as usize;
            let in_widgets = ring.catalog().get() == CatalogId::WIDGETS.get();
            if !in_widgets
                || ring_local >= PARTS
                || matches!(WIDGET_PARTS[ring_local].shape, Shape::Box)
            {
                return false;
            }
        }
        i += 1;
    }
    true
}

/// Whether a part owns two chassis rows exactly when it takes a ring (an
/// interactive part), and none otherwise.
const fn widget_rows_match_rings() -> bool {
    let mut i = 0;
    while i < PARTS {
        let spec = &WIDGET_PARTS[i];
        let rows = if spec.ring.is_some() { 2 } else { 0 };
        if spec.rows != rows {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(
    widget_parts_local_matches_index(),
    "WIDGET_PARTS holds catalog 0's specs at their local indices"
);
const _: () = assert!(
    widget_rings_are_ring_parts(),
    "a part's ring is a catalog-0 ring part"
);
const _: () = assert!(
    widget_rows_match_rings(),
    "a part owns chassis rows exactly when it takes a ring"
);
const _: () = assert!(FINISHES <= 8, "a FinishSet holds one bit per finish");
const _: () = assert!(
    size_of::<Part>() == 2 * size_of::<usize>() && size_of::<Option<Part>>() == size_of::<Part>(),
    "a part is two words: its id and its spec reference (16 bytes on 64-bit targets)"
);

impl Part {
    /// Catalog 0's part at local index `local`.
    pub(crate) const fn widget(local: u8) -> Self {
        Self::of(&WIDGET_PARTS[local as usize])
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::{WIDGET_PARTS, local};
    use crate::dashboard;
    use crate::feel::{Finish, PARTS, Part};

    /// Every catalog-0 part constant, its name and its local index: a third
    /// list beside `local` and [`WIDGET_PARTS`], so a constant pointing at
    /// another part's spec, or a spec named for another part, fails.
    const NAMED: [(Part, &str, u8); PARTS] = [
        (Part::KEY, "KEY", local::KEY),
        (Part::FOCUS_RING, "FOCUS_RING", local::FOCUS_RING),
        (Part::FIELD_RING, "FIELD_RING", local::FIELD_RING),
        (Part::BASE, "BASE", local::BASE),
        (Part::SUNKEN, "SUNKEN", local::SUNKEN),
        (Part::RAISED, "RAISED", local::RAISED),
        (Part::FLOAT, "FLOAT", local::FLOAT),
        (Part::ROW, "ROW", local::ROW),
        (dashboard::HALF_ROW, "HALF_ROW", local::HALF_ROW),
        (dashboard::CENTER_CELL, "CENTER_CELL", local::CENTER_CELL),
        (Part::ROW_MARK, "ROW_MARK", local::ROW_MARK),
        (Part::TABLE_HEAD, "TABLE_HEAD", local::TABLE_HEAD),
        (Part::MICRO_KEY, "MICRO_KEY", local::MICRO_KEY),
        (
            Part::SEGMENT_GROUP_IN_ROW,
            "SEGMENT_GROUP_IN_ROW",
            local::SEGMENT_GROUP_IN_ROW,
        ),
        (Part::SEGMENT_GROUP, "SEGMENT_GROUP", local::SEGMENT_GROUP),
        (Part::GROUP_SEGMENT, "GROUP_SEGMENT", local::GROUP_SEGMENT),
        (Part::SEGMENT_RING, "SEGMENT_RING", local::SEGMENT_RING),
        (Part::HINT, "HINT", local::HINT),
        (Part::STRIP, "STRIP", local::STRIP),
        (Part::STRIP_SEGMENT, "STRIP_SEGMENT", local::STRIP_SEGMENT),
        (Part::STRIP_KEY, "STRIP_KEY", local::STRIP_KEY),
        (dashboard::ACTION_BAY, "ACTION_BAY", local::ACTION_BAY),
        (dashboard::ACTION_PAD, "ACTION_PAD", local::ACTION_PAD),
        (Part::CHIP, "CHIP", local::CHIP),
        (Part::LED, "LED", local::LED),
        (Part::READOUT, "READOUT", local::READOUT),
    ];

    #[test]
    fn each_constant_points_at_its_own_spec() {
        let mut seen = [false; PARTS];
        for (part, name, local) in NAMED {
            let i = usize::from(local);
            assert_eq!(part.spec().name, name, "{name}'s spec");
            assert_eq!(part.id().local(), local, "{name}'s local index");
            assert!(
                std::ptr::eq(part.spec(), &raw const WIDGET_PARTS[i]),
                "{name} reads WIDGET_PARTS[{i}]"
            );
            assert!(!seen[i], "{name} is listed once");
            seen[i] = true;
        }
    }

    /// Each part's facts, as the part enum's match arms gave them before the
    /// handle (read from that enum and pinned here, so a changed fact is a
    /// reviewed edit of this list).
    const FACTS: &str = "\
KEY: cap 5, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {Primary, Positive, Negative}
FOCUS_RING: cap 1, rows 0, ring None, Ring, positioned false, refusable false, toned {}
FIELD_RING: cap 1, rows 0, ring None, Ring, positioned false, refusable false, toned {}
BASE: cap 1, rows 0, ring None, Box, positioned false, refusable false, toned {}
SUNKEN: cap 3, rows 0, ring None, Box, positioned false, refusable false, toned {}
RAISED: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}
FLOAT: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}
ROW: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}
HALF_ROW: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}
CENTER_CELL: cap 3, rows 0, ring None, Box, positioned false, refusable false, toned {}
ROW_MARK: cap 1, rows 0, ring None, Box, positioned false, refusable false, toned {Primary, Warning}
TABLE_HEAD: cap 1, rows 0, ring None, Box, positioned false, refusable false, toned {}
MICRO_KEY: cap 4, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {}
SEGMENT_GROUP_IN_ROW: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}
SEGMENT_GROUP: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}
GROUP_SEGMENT: cap 4, rows 2, ring Some(SEGMENT_RING), Box, positioned true, refusable false, toned {Positive, Negative, Warning}
SEGMENT_RING: cap 1, rows 0, ring None, FlushRing, positioned false, refusable false, toned {}
HINT: cap 3, rows 0, ring None, Box, positioned false, refusable false, toned {}
STRIP: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}
STRIP_SEGMENT: cap 4, rows 2, ring Some(SEGMENT_RING), Box, positioned true, refusable false, toned {Positive, Negative, Warning}
STRIP_KEY: cap 4, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {}
ACTION_BAY: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}
ACTION_PAD: cap 5, rows 2, ring Some(SEGMENT_RING), Box, positioned true, refusable true, toned {Positive, Negative, Warning}
CHIP: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {Primary, Positive, Negative, Warning}
LED: cap 2, rows 0, ring None, Box, positioned false, refusable false, toned {Primary, Positive, Negative, Warning}
READOUT: cap 5, rows 0, ring None, Box, positioned false, refusable true, toned {Positive, Negative}
";

    #[test]
    fn facts_are_pinned() {
        let mut out = String::new();
        for part in Part::ALL {
            let spec = part.spec();
            writeln!(
                out,
                "{part:?}: cap {}, rows {}, ring {:?}, {:?}, positioned {}, refusable {}, toned {:?}",
                part.cap(),
                spec.rows,
                part.ring(),
                part.shape(),
                part.positioned(),
                part.refusable(),
                spec.toned,
            )
            .expect("a String takes every write");
        }
        assert_eq!(out, FACTS);
        for part in Part::ALL {
            for finish in Finish::ALL {
                assert_eq!(part.toned(finish), part.spec().toned.contains(finish));
            }
        }
    }
}
