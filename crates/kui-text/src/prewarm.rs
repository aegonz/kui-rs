//! Declared font styles and what prewarming them cost.
//!
//! An app declares the styles it draws ([`FontSpec`]); each window's
//! engine prewarms them at UI-thread start, before the first frame
//! ([`TextEngine::prewarm`](crate::TextEngine::prewarm)), so a declared
//! style's first shape inside a frame pays no font cost: no font-match
//! scan, no face build, no shape-plan build. What cosmic-text 0.19.0 keeps
//! per engine limits it (`cosmic-text-0.19.0/src/font/system.rs`,
//! `src/shape.rs`):
//!
//! - The match and face caches are private to each `FontSystem`, so each
//!   window's engine pays its own scan per declared style.
//! - The match cache clears all of itself at 256 entries.
//! - The shape-plan cache is a 6-entry FIFO
//!   ([`SHAPE_PLAN_CACHE_LIMIT`]): past 6 (face, shaping) pairs, the
//!   earliest pairs' plans are rebuilt on their next miss.
//! - Undeclared styles and fallback scripts still pay on their first frame;
//!   the engine counts the scans of undeclared styles and warns once.
//!
//! Prewarm is start-up code and reads the clock, which the engine's own
//! files may not (`engine_api_gate`), so its timing lives here.

use std::time::{Duration, Instant};

use crate::engine::TextEngine;
use crate::family::FontFamily;
use crate::raster::FaceKey;
use crate::style::{FontStyle, FontWeight, TextShaping, TextStyle};

/// cosmic-text 0.19.0's `NUM_SHAPE_PLANS`: the shape plans one engine
/// keeps, first in, first out (`cosmic-text-0.19.0/src/shape.rs:84`).
pub const SHAPE_PLAN_CACHE_LIMIT: usize = 6;

/// The text prewarm shapes per declared style to build its shape plan:
/// Latin, with figures and the price punctuation.
pub(crate) const PREWARM_SAMPLE: &str = "Ag 0123456789.,%";

/// A font style an app declares at start-up: the fields that pick a face
/// and a shape plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontSpec {
    /// The family; `None` is the default family (sans-serif).
    pub family: Option<FontFamily>,
    /// The weight.
    pub weight: FontWeight,
    /// Normal or italic.
    pub style: FontStyle,
    /// The shaping, which picks the plan's features.
    pub shaping: TextShaping,
}

impl FontSpec {
    /// The declaration an app that declares nothing gets: the default
    /// family at normal and at bold weight.
    pub const DEFAULT_DECLARATION: [Self; 2] = [
        Self::new(None, FontWeight::Normal),
        Self::new(None, FontWeight::Bold),
    ];

    /// `family` at `weight`, upright, with advanced shaping.
    #[must_use]
    pub const fn new(family: Option<FontFamily>, weight: FontWeight) -> Self {
        Self {
            family,
            weight,
            style: FontStyle::Normal,
            shaping: TextShaping::Advanced,
        }
    }

    /// The spec `style` is drawn with.
    #[must_use]
    pub const fn of(style: &TextStyle) -> Self {
        Self {
            family: style.shape.family,
            weight: style.shape.weight,
            style: style.shape.style,
            shaping: style.shape.shaping,
        }
    }

    /// This spec as a text style, every other field the default.
    #[must_use]
    pub fn text_style(&self) -> TextStyle {
        let mut style = TextStyle::default();
        style.shape.family = self.family;
        style.shape.weight = self.weight;
        style.shape.style = self.style;
        style.shape.shaping = self.shaping;
        style
    }
}

/// What prewarming one declared style cost, by part, on the engine's
/// thread. Each part is one clock read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StylePrewarm {
    /// The style.
    pub spec: FontSpec,
    /// The face its first word resolves to, if any.
    pub face: Option<FaceKey>,
    /// Whether the engine scanned the font database for it: `false` when
    /// an earlier prewarm or shape had.
    pub scanned: bool,
    /// Whether the face was new to the engine.
    pub face_new: bool,
    /// The font-match scan (`FontSystem::get_font_matches`).
    pub scan: Duration,
    /// Resolving and building the face (`Font::new` and its shaper data).
    pub face_build: Duration,
    /// Shaping a short Latin sample once: the shape plan, and the shape.
    pub plan: Duration,
}

impl StylePrewarm {
    /// The three parts together.
    #[must_use]
    pub fn total(&self) -> Duration {
        self.scan + self.face_build + self.plan
    }
}

/// What a [`TextEngine::prewarm`](crate::TextEngine::prewarm) cost, one
/// entry per declared style in declaration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrewarmReport {
    /// One per declared style.
    pub styles: Vec<StylePrewarm>,
}

impl PrewarmReport {
    /// Every style's parts together.
    #[must_use]
    pub fn total(&self) -> Duration {
        self.styles.iter().map(StylePrewarm::total).sum()
    }

    /// The scans together.
    #[must_use]
    pub fn scan(&self) -> Duration {
        self.styles.iter().map(|style| style.scan).sum()
    }

    /// The face builds together.
    #[must_use]
    pub fn face_build(&self) -> Duration {
        self.styles.iter().map(|style| style.face_build).sum()
    }

    /// The plan shapes together.
    #[must_use]
    pub fn plan(&self) -> Duration {
        self.styles.iter().map(|style| style.plan).sum()
    }

    /// The distinct (face, shaping) pairs that need a shape plan (basic
    /// shaping uses none). Past [`SHAPE_PLAN_CACHE_LIMIT`], the earliest
    /// pairs' plans are gone again before the first frame.
    #[must_use]
    pub fn plan_pairs(&self) -> usize {
        let mut pairs: Vec<(FaceKey, bool)> = self
            .styles
            .iter()
            .filter(|style| style.spec.shaping != TextShaping::Basic)
            .filter_map(|style| {
                style
                    .face
                    .map(|face| (face, style.spec.shaping == TextShaping::Numeric))
            })
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        pairs.len()
    }
}

impl TextEngine {
    /// Pay every cold font cost of `specs` now: for each style, the
    /// font-match scan, the face build and the shape plan, each timed with
    /// one clock read. A declared style's first shape in a frame then pays
    /// none of them. Prewarming a style again costs only its sample shape.
    /// Warns once when `specs` need more shape plans than cosmic-text keeps
    /// ([`SHAPE_PLAN_CACHE_LIMIT`]).
    ///
    /// The contract the host's start-up follows: each window's UI thread
    /// calls this before its first frame and **before it marks itself as
    /// the UI thread** (`kui_types::FramePath::mark_current_thread`). The
    /// scans paid here are then counted as worker scans
    /// ([`FontMatchScans`](crate::FontMatchScans)), so the UI-thread count
    /// (ADR-047 rule 5) holds only scans made inside frames: those of styles
    /// no declaration named ([`Self::undeclared_scans`]).
    pub fn prewarm(&mut self, specs: &[FontSpec]) -> PrewarmReport {
        let mut report = PrewarmReport {
            styles: Vec::with_capacity(specs.len()),
        };
        for spec in specs {
            let mut laps = [None; 4];
            let mut next = laps.iter_mut();
            let (face, scanned, face_new) = self.prewarm_style(spec, || {
                if let Some(lap) = next.next() {
                    *lap = Some(Instant::now());
                }
            });
            let [
                Some(started),
                Some(scanned_at),
                Some(built_at),
                Some(planned_at),
            ] = laps
            else {
                unreachable!("prewarm_style laps four times");
            };
            report.styles.push(StylePrewarm {
                spec: *spec,
                face,
                scanned,
                face_new,
                scan: scanned_at - started,
                face_build: built_at - scanned_at,
                plan: planned_at - built_at,
            });
        }
        self.mark_prewarmed();
        let pairs = report.plan_pairs();
        if pairs > SHAPE_PLAN_CACHE_LIMIT {
            tracing::warn!(
                pairs,
                limit = SHAPE_PLAN_CACHE_LIMIT,
                "declared styles need more shape plans than cosmic-text keeps; the earliest \
                 are rebuilt on their first frame"
            );
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use kui_types::FramePath;

    use super::*;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
    use crate::{FontLibrary, FontMatchScans, TextEngine};

    fn library() -> FontLibrary {
        bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build()
    }

    /// The default declaration, and IBM Plex Sans italic for figures and
    /// upright with basic shaping: four match keys.
    fn declared() -> Vec<FontSpec> {
        let plex = Some(FontFamily::intern("IBM Plex Sans"));
        let mut specs = FontSpec::DEFAULT_DECLARATION.to_vec();
        specs.push(FontSpec {
            style: FontStyle::Italic,
            shaping: TextShaping::Numeric,
            ..FontSpec::new(plex, FontWeight::Normal)
        });
        specs.push(FontSpec {
            shaping: TextShaping::Basic,
            ..FontSpec::new(plex, FontWeight::Normal)
        });
        specs
    }

    /// One frame's text in every declared style, at two sizes and widths.
    fn frame(engine: &mut TextEngine) {
        for spec in declared() {
            for (size, width) in [(13.0, None), (21.0, Some(40.0))] {
                let style = spec.text_style().font_size(size);
                let _ = engine.shape_style("AAPL 187.42 +1.3%", &style, width, 2.0);
            }
        }
    }

    #[test]
    fn the_default_declaration_is_the_default_family_at_normal_and_bold() {
        let [normal, bold] = FontSpec::DEFAULT_DECLARATION;
        assert_eq!(normal, FontSpec::of(&TextStyle::default()));
        assert_eq!(bold, FontSpec::of(&TextStyle::default().bold()));
        assert_eq!(FontSpec::of(&bold.text_style()), bold);
    }

    #[test]
    fn a_declared_style_scans_zero_times_inside_a_frame() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let before = FontMatchScans::this_thread();
        let report = engine.prewarm(&declared());
        let prewarm = FontMatchScans::this_thread().since(before);
        assert_eq!(
            prewarm.worker, 4,
            "one scan per match key, before the frame"
        );
        assert_eq!(
            report.styles.iter().filter(|style| style.scanned).count(),
            4
        );
        let faces = engine.raster_fonts();
        assert_eq!(
            faces.len(),
            4,
            "Tuffy at two weights, Plex upright and italic"
        );

        let ui = FramePath::Ui.enter();
        let before = FontMatchScans::this_thread();
        frame(&mut engine);
        assert_eq!(
            FontMatchScans::this_thread().since(before),
            FontMatchScans::ZERO,
            "no scan inside the frame"
        );
        assert!(
            engine.raster_fonts().same_snapshot(&faces),
            "no face resolved inside the frame"
        );
        assert_eq!(engine.undeclared_scans(), 0);
        // An undeclared style still scans in its frame, and is counted.
        let _ = engine.shape_style("x", &TextStyle::default().italic(), None, 1.0);
        let _ = engine.shape_style(
            "x",
            &TextStyle::default().weight(FontWeight::Light),
            None,
            1.0,
        );
        assert_eq!(engine.undeclared_scans(), 2);
        drop(ui);

        // Control: without prewarm, the same frame scans each key on the
        // UI thread.
        let mut cold = TextEngine::new(&library);
        let _ui = FramePath::Ui.enter();
        let before = FontMatchScans::this_thread();
        frame(&mut cold);
        assert_eq!(FontMatchScans::this_thread().since(before).ui_thread, 4);
        assert_eq!(cold.undeclared_scans(), 0, "only counted after a prewarm");
    }

    #[test]
    fn prewarm_reports_each_part() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let report = engine.prewarm(&declared());
        assert_eq!(report.styles.len(), 4);
        for style in &report.styles {
            assert!(style.scanned && style.face_new, "{style:?}");
            assert!(style.face.is_some(), "{style:?}");
            assert!(style.scan > Duration::ZERO, "{style:?}");
            assert!(style.face_build > Duration::ZERO, "{style:?}");
            assert!(style.plan > Duration::ZERO, "{style:?}");
        }
        assert_eq!(
            report.total(),
            report.scan() + report.face_build() + report.plan()
        );
        let tuffy = report.styles[0].face.expect("a face");
        let name = &library.db.face(tuffy.id).expect("a face").post_script_name;
        assert!(name.contains("Tuffy"), "the default family: {name}");
        assert_eq!(report.styles[1].face.map(|face| face.weight.0), Some(700));
        assert_eq!(report.plan_pairs(), 3, "basic shaping needs no plan");
        // Again: every cold part is paid.
        let again = engine.prewarm(&declared());
        for style in &again.styles {
            assert!(!style.scanned && !style.face_new, "{style:?}");
        }
        assert_eq!(
            again
                .styles
                .iter()
                .map(|style| style.face)
                .collect::<Vec<_>>(),
            report
                .styles
                .iter()
                .map(|style| style.face)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn plan_pairs_count_past_the_plan_cache() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let weights = [
            FontWeight::Thin,
            FontWeight::ExtraLight,
            FontWeight::Light,
            FontWeight::Normal,
            FontWeight::Medium,
            FontWeight::SemiBold,
            FontWeight::Bold,
        ];
        let specs: Vec<_> = weights
            .iter()
            .map(|weight| FontSpec::new(None, *weight))
            .collect();
        let report = engine.prewarm(&specs);
        assert_eq!(report.plan_pairs(), SHAPE_PLAN_CACHE_LIMIT + 1);
        let numeric: Vec<_> = specs
            .iter()
            .map(|spec| FontSpec {
                shaping: TextShaping::Numeric,
                ..*spec
            })
            .chain(specs.iter().copied())
            .collect();
        assert_eq!(
            engine.prewarm(&numeric).plan_pairs(),
            14,
            "each variant is a plan"
        );
        let shapes = engine.counters().shape_invocations;
        assert_eq!(shapes, 21, "one sample shape per declared style");
    }
}
