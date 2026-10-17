//! `text_lock_churn`: 300 labels whose text changes every frame.
//!
//! The workload of PERF-23 and MR-08 (a client app's tick rewriting price
//! and size labels): every frame shapes 300 strings never seen before, in
//! layout and in the renderer, over one shared font system. The scene
//! reads `FrameMetrics::text` per frame, so it measures how many times
//! each changed string is shaped and how often the text lock is taken.
//! `text_lock_churn_2x` runs the same tree at scale factor 2, where the
//! render side shapes at physical size rather than at the layout's
//! logical size.

use kui::component::AnyView;
use kui::component::layout::{HStack, VStack};
use kui::component::primitives::TextView;
use kui::state::Observable;
use kui::{Reactive, ReactiveContext};

use crate::scene::Scene;

const COLUMNS: usize = 10;
const ROWS: usize = 30;

/// Labels per frame.
pub const LABELS: usize = COLUMNS * ROWS;

/// 300 labels rewritten every frame. See the module docs.
pub struct TextLockChurnScene {
    name: &'static str,
    scale_factor: f32,
    tick: Observable<u64>,
}

impl TextLockChurnScene {
    /// The scene at scale factor 1 (`text_lock_churn`).
    #[must_use]
    pub fn one_x() -> Self {
        Self {
            name: "text_lock_churn",
            scale_factor: 1.0,
            tick: Observable::new(0),
        }
    }

    /// The scene at scale factor 2 (`text_lock_churn_2x`).
    #[must_use]
    pub fn two_x() -> Self {
        Self {
            name: "text_lock_churn_2x",
            scale_factor: 2.0,
            tick: Observable::new(0),
        }
    }
}

/// The label at `column`, `row` on `tick`: unique across every frame of a
/// run, so no frame finds another frame's string in a cache.
#[must_use]
pub fn label(tick: u64, column: usize, row: usize) -> String {
    format!("{tick:06}.{column}{row:02}")
}

impl Scene for TextLockChurnScene {
    fn name(&self) -> &'static str {
        self.name
    }

    fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    fn deterministic_font(&self) -> bool {
        true
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let tick = self.tick.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let tick = ctx.read(&tick);
            let columns: Vec<Box<dyn AnyView>> = (0..COLUMNS)
                .map(|column| {
                    let rows: Vec<Box<dyn AnyView>> = (0..ROWS)
                        .map(|row| {
                            Box::new(TextView::new(label(tick, column, row))) as Box<dyn AnyView>
                        })
                        .collect();
                    Box::new(VStack::new(rows)) as Box<dyn AnyView>
                })
                .collect();
            HStack::new(columns)
        }))
    }

    fn tick(&self, frame: u64) {
        // The warm-up rendered tick 0; measured frame N shows tick N + 1.
        self.tick.set(frame + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The per-frame counts do not notice a scene without the bundled
    /// font: the renderer alone still shapes and locks once per label.
    #[test]
    fn both_scales_lay_out_and_render_over_the_bundled_font() {
        assert!(TextLockChurnScene::one_x().deterministic_font());
        assert!(TextLockChurnScene::two_x().deterministic_font());
    }

    #[test]
    fn labels_never_repeat_across_ticks() {
        let mut seen = std::collections::HashSet::new();
        for tick in 0..3 {
            for column in 0..COLUMNS {
                for row in 0..ROWS {
                    assert!(seen.insert(label(tick, column, row)));
                }
            }
        }
    }
}
