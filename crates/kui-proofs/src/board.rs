//! Shared 1,000-key feel-switch board used by both the on-screen window proof
//! (`crates/kui-proofs/src/bin/theme_switch.rs`) and its headless twin
//! (`crates/kui-app/tests/theme_switch.rs`).
//!
//! Matches `kui_widgets::ab`'s 1,000-key layout (25 rows × 40 `Button`s, one in
//! ten `Finish::Primary`, `Rubber` ↔ `SWITCH` with squarer corners in the same
//! layout statics).

use kui_core::phase::Config;
use kui_theme_rubber::RUBBER;
use kui_widgets::feel::Corners;
use kui_widgets::feel::Recipe;
use kui_widgets::{Button, Component, Feel, Finish, Lay, Look, Part, Ui};

/// Keys on the board: 25 rows of 40.
pub const KEYS: usize = 1_000;
/// Keys per row.
const ROW: usize = 40;
/// Every tenth key is `Finish::Primary`.
const PRIMARY_EVERY: usize = 10;

/// Rubber's neutral key with squarer corners (same layout statics as `RUBBER`).
static SWITCH_KEY: Recipe = Recipe {
    radius: Corners::all(6.0),
    ..*RUBBER.recipe(Part::KEY, Finish::Neutral)
};
/// Rubber's primary dome with squarer corners.
static SWITCH_DOME: Recipe = Recipe {
    radius: Corners::all(6.0),
    ..*RUBBER.recipe(Part::KEY, Finish::Primary)
};
/// Rubber's focus ring with squarer corners.
static SWITCH_RING: Recipe = Recipe {
    radius: Corners::all(6.0),
    ..*RUBBER.recipe(Part::FOCUS_RING, Finish::Neutral)
};

/// Second feel differing in every key/ring recipe with identical layout statics.
pub static SWITCH: Feel = RUBBER
    .derive("window proof switch")
    .part(Part::KEY, &SWITCH_KEY)
    .with(Part::KEY, Finish::Primary, &SWITCH_DOME)
    .part(Part::FOCUS_RING, &SWITCH_RING);

/// The 1,000-key board (25 rows × 40 keys, ~1,356 × 846 points).
#[derive(PartialEq)]
pub struct Board;

impl Component for Board {
    fn view(&self, ui: &mut Ui<'_>) {
        // Allows headless tests to settle an initial frame before `Root::set_look`
        // installs the theme; a no-op once the theme look is set before frame 1.
        if ui.current_look() == Look::BARE {
            return;
        }
        ui.column().gap(4.0).show(|ui| {
            for row in 0..KEYS / ROW {
                ui.row().key(row as u64).gap(4.0).show(|ui| {
                    for i in row * ROW..(row + 1) * ROW {
                        let finish = if i % PRIMARY_EVERY == 0 {
                            Finish::Primary
                        } else {
                            Finish::Neutral
                        };
                        ui.add(Button::new(()).finish(finish).key(i as u64));
                    }
                });
            }
        });
    }
}

/// Phase table config sized for the 1,000-key board without growth.
pub fn board_config() -> Config {
    Config {
        nodes: 2 * KEYS,
        rows: 64,
        ..Config::default()
    }
}
