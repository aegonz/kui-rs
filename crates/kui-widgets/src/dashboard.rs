//! The dashboard catalog: the parts of dense panels, and their kinds.
//!
//! They are a two-sided table row's half and centre cell, and the action
//! bay with its pads, in their own catalog ([`CatalogId::DASHBOARD`]). An
//! app that draws them registers [`CATALOG`] (`kui::App::catalog`, or
//! [`crate::Theme::install_with`]); a feel styles them with a
//! [`crate::feel::CatalogLook`] of it. Three fall back to catalog-0 parts;
//! the action pad, positioned and refusable, is required of every feel the
//! app installs once the catalog is registered.

use kui_core::node::CatalogId;

use crate::catalog::{Catalog, PartId, PartSpec, SEGMENT_TONES, declare_parts, room};
use crate::feel::Part;

declare_parts! {
    catalog CatalogId::DASHBOARD;
    /// The dashboard catalog's part specs, by local index.
    static SPECS;
    consts free;

    /// One half of a two-sided table row: hover/pressed/selected look
    /// (table-owned node). Falls back to [`Part::ROW`].
    HALF_ROW = PartSpec::new(5, &room::NONE).falls_back_to(Part::ROW.id());
    /// The centre column's cell in a two-sided table row: a flat face, sunken
    /// with accent ink when selected (table-owned node). Falls back to
    /// [`Part::SUNKEN`].
    CENTER_CELL = PartSpec::new(3, &room::NONE).falls_back_to(Part::SUNKEN.id());
    /// Action pad bay cushion. Falls back to [`Part::RAISED`].
    ACTION_BAY = PartSpec::new(4, &room::WELL).falls_back_to(Part::RAISED.id());
    /// Action pad (positioned, refusable, flush `SEGMENT_RING`): required.
    ACTION_PAD = PartSpec::new(5, &room::KEY)
        .interactive(Part::SEGMENT_RING.id())
        .positioned()
        .refusable()
        .toned(SEGMENT_TONES);
}

/// The dashboard catalog: its parts and the action pad family's kinds.
///
/// kui-widgets owns the id; kui-dashboard's own kinds still number below
/// local `0x80` in it until they move to an id of their own, and its kind
/// names leave them out.
pub static CATALOG: Catalog = Catalog::new(
    CatalogId::DASHBOARD,
    "dashboard",
    crate::kinds::dashboard::NAMES,
    &SPECS,
);
