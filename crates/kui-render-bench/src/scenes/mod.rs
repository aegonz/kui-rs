//! The fixed scenes the renderer is measured on, and the `--scene`
//! registry.
//!
//! Each scene module lists its entries in a `SCENES` slice and [`all`] joins
//! them, so a new scene (R2a's lines, the mixed scene) adds its module and
//! one line here; the harness does not change.

use kui_records::FrameDelta;
use kui_render::{DeviceShared, WindowConfig};

use crate::harness::SceneEntry;

pub mod board;
pub mod composite;
pub mod empty;
pub mod fx;
pub mod glyphs;
pub mod keys;
pub mod lines;
pub mod list;
pub mod menu;
pub mod neumorphic;
pub mod neumorphic_keys;
pub mod quads;
pub mod quads_timed;
pub mod rows;
pub mod synthetic;
pub mod widgets;

/// Makes a grid scene, so a list of scenes builds each only when it runs.
pub type MakeGrid = fn() -> Box<dyn SceneGrid>;

/// The app side of a grid scene, one record per segment: its records as
/// they stand, the window it needs and each frame's delta.
pub trait SceneGrid {
    /// The scene's family in reports and bench IDs: `quads`, `rrect`,
    /// `lines`, `glyphs`, `ui/list`, `widgets`, `neumorphic` or
    /// `neumorphic_keys`.
    fn family(&self) -> &'static str;
    /// Its size in reports: `1k`, `145k`, `50k`, `2k` or `200` (`1k` for
    /// the 1,000 keys of `widgets`).
    fn size_name(&self) -> &'static str;
    /// Records (one per segment).
    fn records(&self) -> usize;
    /// A window's capacities for the scene.
    fn config(&self) -> WindowConfig;
    /// Everything, as a FULL delta.
    fn full(&self) -> FrameDelta;
    /// Reset `delta` and record the next frame of `phase` into it.
    fn next(&mut self, phase: quads::Phase, delta: &mut FrameDelta);
    /// The phases the acceptance run measures on the scene.
    fn phases(&self) -> &'static [quads::Phase];
    /// Put what the scene draws from on `shared` before its FULL frame (the
    /// glyph scenes' rasters); most scenes need nothing.
    fn prepare(&self, shared: &DeviceShared) {
        let _ = shared;
    }
}

/// Every registered scene.
pub fn all() -> impl Iterator<Item = &'static SceneEntry> {
    synthetic::SCENES
        .iter()
        .chain(quads_timed::SCENES)
        .chain(composite::SCENES)
        .chain(fx::SCENES)
        .chain(menu::SCENES)
}

/// The scene called `name`.
pub fn find(name: &str) -> Option<&'static SceneEntry> {
    all().find(|entry| entry.name == name)
}

/// A row named now and built by a later PR: `list` shows it as pending and
/// `run` refuses it by name, so its name and its owner are fixed before its
/// scene exists.
pub struct PendingRow {
    pub name: &'static str,
    /// The PR that builds it.
    pub owner: &'static str,
    pub about: &'static str,
}

/// The chart rows of the S2-6 audit (decision 19). Chart scenes need the
/// chart widget, so R6a fills them; R8 builds no chart scene.
pub const PENDING: &[PendingRow] = &[
    PendingRow {
        name: "chart/zoom",
        owner: "R6a",
        about: "zoom: every step a full-class frame (window 1.86 / 2.78 ms), reported, outside S2-6's pass",
    },
    PendingRow {
        name: "chart/pan_autoscale",
        owner: "R6a",
        about: "a pan whose y range moves in quantized, announced steps; reports full redraws per second",
    },
    PendingRow {
        name: "chart/pan_ring_60px",
        owner: "R6a",
        about: "a ring pan of 60 px a frame, crossing re-anchors",
    },
    PendingRow {
        name: "chart/pan_positive",
        owner: "R6a",
        about: "a ring pan towards newer bars (every S2-6 run panned towards older bars only)",
    },
];

/// The pending row called `name`.
pub fn pending(name: &str) -> Option<&'static PendingRow> {
    PENDING.iter().find(|row| row.name == name)
}
