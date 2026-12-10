//! The empty scene (F-320): the root row and a one-entry palette, no
//! records.
//!
//! Drawn whole every frame (`render_full`, nothing new), it is the
//! renderer's floor: a frame's fixed cost, the completion check, the
//! begin, an apply of nothing, the target's clear pass and the submit,
//! most of it wgpu's. On its own row a wgpu or vendored-patch bump shows
//! its cost apart from the scenes'.

use kui_records::{FrameDelta, PaletteEntry, QuadRec};
use kui_render::WindowConfig;

use super::SceneGrid;
use super::quads::{self, Phase};

/// Nothing to draw.
pub struct EmptyScene {
    palette: [PaletteEntry; 1],
}

impl EmptyScene {
    /// The root row at the scenes' scale and one palette entry.
    pub fn new() -> Self {
        Self {
            palette: [PaletteEntry::from_color(quads::color(1))],
        }
    }
}

impl Default for EmptyScene {
    fn default() -> Self {
        Self::new()
    }
}

/// The empty scene's family.
pub const FAMILY: &str = "empty";

impl SceneGrid for EmptyScene {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn size_name(&self) -> &'static str {
        "0"
    }

    fn records(&self) -> usize {
        0
    }

    /// The smallest capacities the other scenes use.
    fn config(&self) -> WindowConfig {
        WindowConfig {
            max_quads: 4096,
            max_rows: 16,
            max_segments: 4096,
            ..WindowConfig::default()
        }
    }

    fn full(&self) -> FrameDelta {
        quads::full_delta::<QuadRec>(&[], &self.palette)
    }

    /// Every frame is empty.
    fn next(&mut self, _phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
    }

    fn phases(&self) -> &'static [Phase] {
        &[Phase::Static]
    }
}
