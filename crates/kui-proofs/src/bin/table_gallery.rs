//! A table's totals row and pinned first column, to look at: 20,000
//! parcels a data worker orders and sums, in a window narrower than their
//! columns. A sideways wheel scrolls every column but the parcel number;
//! the keys above the table filter the depots, and the totals row follows.
//! It judges nothing and runs until its window closes.
//!
//! ```text
//! cargo run -p kui-proofs --release --bin table_gallery
//! ```

#[allow(dead_code)]
#[path = "../table_scene.rs"]
mod table_scene;

use std::process::ExitCode;
use std::sync::Arc;

use kui_app::{SetupCx, run};

fn main() -> ExitCode {
    let fonts = Arc::new(
        kui_text::FontLibraryBuilder::default()
            .system_fonts(kui_text::SystemFonts::Curated)
            .icon_sets(kui_theme_rubber::RUBBER_GLYPHS.sets())
            .build(),
    );
    let opened = run(table_scene::options(fonts), |cx: &mut SetupCx<'_>| {
        table_scene::opened(cx.lease()).0
    });
    match opened {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("table_gallery: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The scene opened headless, with no window: its worker is a real
/// thread, so each test waits for its publications, a counted number of
/// 2 ms ticks at most.
#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use kui_core::layout::Size;
    use kui_core::phase::{Action, Phases, StateId};
    use kui_records::{DeltaCapacity, FrameDelta};
    use kui_text::FontLibraryBuilder;

    use super::table_scene::{self, DEPOTS, FIGURES, PARCELS, Parcel, SIZE, Shelf, keep};

    /// The window's size in points, as [`SIZE`] gives it.
    const W: u16 = 520;
    const H: u16 = 520;

    /// The most ticks a wait takes: about a minute of them, counted, so a
    /// paused process never fails it by the clock.
    const TICKS: u32 = 30_000;

    struct Scene {
        phases: Phases,
        delta: FrameDelta,
        st: StateId<Shelf>,
        first: bool,
    }

    impl Scene {
        /// The scene at the window's size, its parcels published and its
        /// figures' numeric table landed.
        fn open() -> Self {
            let fonts = Arc::new(
                FontLibraryBuilder::default()
                    .icon_sets(kui_theme_rubber::RUBBER_GLYPHS.sets())
                    .build(),
            );
            let mut unrooted = Phases::unrooted(table_scene::config(fonts), || {}, |_| {});
            assert_eq!(
                SIZE,
                Size::new(f32::from(W), f32::from(H)),
                "the window's size"
            );
            unrooted.set_viewport(u32::from(W), u32::from(H), 1.0);
            let (root, st) = table_scene::opened(&mut unrooted.lease());
            let mut scene = Self {
                phases: unrooted.root(root),
                delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
                st,
                first: true,
            };
            scene.wait("the parcels and the figures", |s| {
                let engine = s.phases.text_mut().expect("the text engine");
                engine.drain_numeric();
                let figures = engine.numeric(FIGURES).is_some();
                figures && s.count() == PARCELS
            });
            scene
        }

        fn frame(&mut self) {
            self.delta.reset();
            self.phases.frame(self.first, &mut self.delta);
            self.first = false;
        }

        /// Frames, a 2 ms tick apart, until `ready` holds: at most
        /// [`TICKS`] ticks, never a deadline on the clock.
        fn wait(&mut self, what: &str, mut ready: impl FnMut(&mut Self) -> bool) {
            for _ in 0..TICKS {
                self.frame();
                if ready(self) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            panic!("{what}: not within {TICKS} ticks");
        }

        /// The rows the table shows, its sums and its sideways offset.
        fn read(&mut self) -> (u32, [i128; 2], f32) {
            let lease = self.phases.lease();
            let table = &lease.state(self.st).expect("the shelf").table;
            let sums = table.totals(&lease);
            (
                table.count(&lease),
                [sums[0], sums[1]],
                table.sideways(&lease),
            )
        }

        fn count(&mut self) -> u32 {
            self.read().0
        }

        /// A filter key's click: keep the first `depots` depots.
        fn keep(&mut self, depots: u8) {
            self.phases
                .lease()
                .fire(&Action::new(self.st, depots, keep), ());
        }
    }

    /// The parcels of the first `depots` depots, and their weight and
    /// volume, summed afresh.
    fn expected(depots: u8) -> (u32, [i128; 2]) {
        let kept = (0..PARCELS)
            .map(Parcel::seeded)
            .filter(|p| p.depot < depots);
        kept.fold((0, [0, 0]), |(n, [grams, volume]), p| {
            let sums = [grams + i128::from(p.grams), volume + i128::from(p.volume())];
            (n + 1, sums)
        })
    }

    /// The totals row sums the weight and the volume of the parcels the
    /// filter keeps, through the worker's publications: every depot, four,
    /// one, and every depot again.
    ///
    /// Breaks if the scene's spec sums other columns, or a filter key does
    /// not reach the worker.
    #[test]
    fn the_totals_follow_the_depot_filter() {
        let mut scene = Scene::open();
        let (count, sums) = expected(DEPOTS);
        assert_eq!(count, PARCELS, "control: every parcel is in a depot");
        assert_eq!(scene.read().1, sums, "every parcel's sums");
        for depots in [4, 1, DEPOTS] {
            let (count, sums) = expected(depots);
            assert!(count > 0, "control: depot {depots} holds parcels");
            scene.keep(depots);
            scene.wait("the filter's publication", |s| s.count() == count);
            assert_eq!(scene.read().1, sums, "the first {depots} depots' sums");
        }
    }

    /// At the window's size the columns overflow the table, so the others
    /// scroll sideways past the pinned parcel number; widened until they
    /// fit, the table is whole and back at the start.
    ///
    /// Breaks if the scene's table does not pin its first column, or its
    /// columns fit the window (nothing to scroll).
    #[test]
    fn the_columns_past_the_number_scroll_sideways() {
        let mut scene = Scene::open();
        let st = scene.st;
        let moved = scene
            .phases
            .lease()
            .update(st, |s: &mut Shelf, marks| s.table.set_sideways(marks, 40.0));
        assert_eq!(moved, Some(true), "the offset is written");
        scene.frame();
        assert_eq!(scene.read().2, 40.0, "the columns scroll sideways");
        scene.phases.set_viewport(1_600, u32::from(H), 1.0);
        scene.frame();
        assert_eq!(scene.read().2, 0.0, "the columns fit: whole, at the start");
    }
}
