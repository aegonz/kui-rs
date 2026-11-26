//! `render/feel_switch_1k`'s scene: a window of 1,000 keys whose feel
//! switches each frame (`kui_widgets::ab`'s board), recorded by the
//! window's own phases and applied and drawn by kui-render.
//!
//! Each tick re-records every key, about 3,000 quads in 1,000 segment
//! writes, so the row measures the switch end to end: the phases' Paint,
//! the store's apply with the re-layering of the changed runs, and the
//! encode. The board's frames assert their visit counts and segment writes
//! (kui-widgets' `ab` module), so a switch that drew nothing new stops the
//! run.

use kui_core::paint::CornerRadii;
use kui_records::FrameDelta;
use kui_render::WindowConfig;
use kui_theme_rubber::{DARK_TITANIUM, RUBBER, THEME};
use kui_widgets::ab::{KEYS, ThemeLoad, ThemeStep};
use kui_widgets::feel::{Feel, Finish, Part, Recipe};
use kui_widgets::theme::{Scheme, Srgb, Token};

use super::SceneGrid;
use super::quads::{Phase, SCALE, TARGET};

/// The quads a key draws at rest under Soft Rubber today (outer shadows
/// and the face).
const KEY_QUADS: usize = 3;

static SWITCH_KEY: Recipe = Recipe {
    radius: CornerRadii::all(6.0),
    ..*RUBBER.recipe(Part::Key, Finish::Neutral)
};
static SWITCH_DOME: Recipe = Recipe {
    radius: CornerRadii::all(6.0),
    ..*RUBBER.recipe(Part::Key, Finish::Primary)
};
static SWITCH_RING: Recipe = Recipe {
    radius: CornerRadii::all(6.0),
    ..*RUBBER.recipe(Part::FocusRing, Finish::Neutral)
};
pub(crate) static SWITCH: Feel = RUBBER
    .derive("bench switch")
    .part(Part::Key, &SWITCH_KEY)
    .with(Part::Key, Finish::Primary, &SWITCH_DOME)
    .part(Part::FocusRing, &SWITCH_RING);
pub(crate) static OVERRIDE: Feel =
    RUBBER
        .derive("bench override")
        .with(Part::Key, Finish::Primary, &SWITCH_DOME);
pub(crate) const NIGHT: Scheme = DARK_TITANIUM
    .derive("bench night")
    .with(Token::Bg, Srgb::hex(0x20_24_2a))
    .with(Token::PressLo, Srgb::hex(0x10_12_18));

/// The board, its feel switched one way or back each tick.
pub struct FeelSwitch {
    load: ThemeLoad,
}

impl FeelSwitch {
    /// The board on the bench's target, past its first frame.
    #[must_use]
    pub fn new() -> Self {
        Self {
            load: ThemeLoad::with_theme(
                ThemeStep::Feel,
                TARGET.0,
                TARGET.1,
                SCALE,
                THEME,
                &SWITCH,
                NIGHT,
            ),
        }
    }
}

impl Default for FeelSwitch {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneGrid for FeelSwitch {
    fn family(&self) -> &'static str {
        "widgets"
    }

    fn size_name(&self) -> &'static str {
        "1k"
    }

    fn records(&self) -> usize {
        KEYS * KEY_QUADS
    }

    fn config(&self) -> WindowConfig {
        WindowConfig {
            max_quads: (self.records() as u32).next_power_of_two(),
            max_lines: 1024,
            max_glyphs: 1024,
            max_rows: 64,
            max_segments: (2 * KEYS as u32).next_power_of_two(),
            scale: SCALE,
            ..WindowConfig::default()
        }
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        self.load.replay(&mut delta);
        delta
    }

    /// The tick switches the feel; every other phase is static.
    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        if phase == Phase::Tick {
            self.load.frame_into(delta);
        }
    }

    fn phases(&self) -> &'static [Phase] {
        &[Phase::Tick]
    }
}

#[cfg(test)]
mod tests {
    use kui_records::KindId;

    use super::*;

    /// The quads `delta`'s segment writes hold.
    fn quads(delta: &FrameDelta) -> usize {
        delta
            .segments()
            .iter()
            .flat_map(|write| delta.runs_of(write))
            .filter(|run| run.kind == KindId::Quad)
            .map(|run| run.count as usize)
            .sum()
    }

    /// The first frame draws every key, [`KEY_QUADS`] quads each, and each
    /// tick records every key again: what the row measures. A static phase
    /// records nothing.
    #[test]
    fn each_tick_records_every_key() {
        let mut scene = FeelSwitch::new();
        let full = scene.full();
        assert_eq!(full.segments().len(), KEYS);
        assert_eq!(quads(&full), scene.records(), "the quads the row sizes");
        let mut delta = FrameDelta::new();
        for _ in 0..4 {
            scene.next(Phase::Tick, &mut delta);
            assert_eq!(delta.segments().len(), KEYS);
            assert_eq!(quads(&delta), scene.records());
        }
        scene.next(Phase::Static, &mut delta);
        assert!(delta.segments().is_empty());
    }
}
