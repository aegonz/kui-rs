//! The dashboard's parts: the pieces of dense panels.
//!
//! They are a two-sided table row's half and centre cell, and the action
//! bay with its pads. They are catalog-0 parts for now; the dashboard
//! catalog ([`CatalogId::DASHBOARD`](kui_core::node::CatalogId::DASHBOARD))
//! takes them later under these names, so a call site names them once.

use crate::catalog::local;
use crate::feel::Part;

/// One half of a two-sided table row: hover/pressed/selected look
/// (table-owned node).
pub const HALF_ROW: Part = Part::widget(local::HALF_ROW);

/// The centre column's cell in a two-sided table row: a flat face, sunken
/// with accent ink when selected (table-owned node).
pub const CENTER_CELL: Part = Part::widget(local::CENTER_CELL);

/// Action pad bay cushion.
pub const ACTION_BAY: Part = Part::widget(local::ACTION_BAY);

/// Action pad (positioned, refusable, flush `SEGMENT_RING`).
pub const ACTION_PAD: Part = Part::widget(local::ACTION_PAD);
