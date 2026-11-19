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
//!   ([`SHAPE_PLAN_CACHE_LIMIT`]) keyed by face, script and features, not
//!   weight. Each face and shaping a declaration uses takes two plans, one
//!   for words of letters and one for words of only figures and
//!   punctuation; past 6 plans, the earliest are rebuilt on their next
//!   miss ([`PrewarmReport::shape_plans`]).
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

/// The text prewarm shapes per declared style to build its shape plans:
/// a Latin word, and a word of figures and the price punctuation.
pub(crate) const PREWARM_SAMPLE: &str = "Ag 0123456789.,%";

/// The shape plans [`PREWARM_SAMPLE`] builds per face and shaping: one for
/// the Latin word, one for the word with no script of its own (harfrust
/// keys it `UNKNOWN`, `harfrust-0.5.2/src/hb/buffer.rs`).
const PLANS_PER_FACE: usize = 2;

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

    /// The shape plans these styles keep in cosmic-text's plan cache: two
    /// per distinct face and shaping, among the styles shaped with plans
    /// (basic shaping uses none). cosmic-text shapes word by word and keys
    /// a plan by face, script and features, not weight
    /// (`cosmic-text-0.19.0/src/shape.rs`). A word of letters is Latin; a
    /// word of only figures and punctuation (`187.42`, `+1.3%`) has no
    /// script and takes a second plan. Weights of one face share its plans
    /// unless the face's feature variations change with weight, so for a
    /// variable face this is a floor. Past [`SHAPE_PLAN_CACHE_LIMIT`], the
    /// earliest plans are gone again before the first frame.
    ///
    /// The cache is private to cosmic-text, so no test sees a plan being
    /// built: that a declared style builds none inside a frame rests on
    /// reading cosmic-text's source, not on a test.
    #[must_use]
    pub fn shape_plans(&self) -> usize {
        let mut faces: Vec<(fontdb::ID, bool)> = self
            .styles
            .iter()
            .filter(|style| style.spec.shaping != TextShaping::Basic)
            .filter_map(|style| {
                style
                    .face
                    .map(|face| (face.id, style.spec.shaping == TextShaping::Numeric))
            })
            .collect();
        faces.sort_unstable();
        faces.dedup();
        faces.len() * PLANS_PER_FACE
    }

    /// Whether these styles need more shape plans than cosmic-text keeps:
    /// the case [`TextEngine::prewarm`] warns about.
    pub(crate) fn past_plan_cache(&self) -> bool {
        self.shape_plans() > SHAPE_PLAN_CACHE_LIMIT
    }
}

impl TextEngine {
    /// Pay every cold font cost of `specs` now: for each style, the
    /// font-match scan, the face build and the shape plan, each timed with
    /// one clock read. A declared style's first shape in a frame then pays
    /// none of them. Prewarming a style again costs only its sample shape.
    /// Warns once when `specs` need more shape plans than cosmic-text keeps
    /// ([`PrewarmReport::shape_plans`]). The declaration is the caller's:
    /// an empty `specs` warms nothing, so the host passes
    /// [`FontSpec::DEFAULT_DECLARATION`] when the app declares nothing.
    ///
    /// The contract the host's start-up follows: each window's UI thread
    /// calls this before its first frame and **before it marks itself as
    /// the UI thread** (`kui_types::FramePath::mark_current_thread`). The
    /// scans paid here are then counted as worker scans
    /// ([`FontMatchScans`](crate::FontMatchScans)), so the UI-thread count
    /// (ADR-047 rule 5) holds only scans made inside frames: those of styles
    /// no declaration named ([`Self::undeclared_scans`]). A prewarm on a
    /// thread already marked, such as an engine rebuilt after
    /// [`FontLibrary::load_font`](crate::FontLibrary::load_font) or a
    /// window whose thread was marked first, counts its scans as UI-thread
    /// scans.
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
        if report.past_plan_cache() {
            tracing::warn!(
                plans = report.shape_plans(),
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
        assert_eq!(
            report.shape_plans(),
            4,
            "Tuffy's two weights share two plans, Plex italic takes two, basic \
             shaping none"
        );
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

    /// The host's case: the default declaration against the curated host
    /// fonts, where the default family may be missing and resolve through
    /// the fallback list (to a variable `.SF NS` on the owner's Mac).
    /// Labels at other sizes and scales then scan nothing and resolve no
    /// new face.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_default_declaration_covers_labels_in_host_fonts() {
        let library = FontLibrary::builder().build();
        assert_eq!(
            library.build_info().system_fonts,
            crate::SystemFonts::Curated
        );
        let mut engine = TextEngine::new(&library);
        let report = engine.prewarm(&FontSpec::DEFAULT_DECLARATION);
        assert!(
            report
                .styles
                .iter()
                .all(|style| style.scanned && style.face.is_some()),
            "{report:?}"
        );
        let faces = engine.raster_fonts();
        let _ui = FramePath::Ui.enter();
        let before = FontMatchScans::this_thread();
        let shapes = engine.counters().shape_invocations;
        for style in [TextStyle::default(), TextStyle::default().bold()] {
            for size in [11.0, 13.0, 17.0, 24.0] {
                for (scale, width) in [(1.0, None), (2.0, Some(90.0))] {
                    let _ = engine.shape_style(
                        "AAPL 187.42 +1.3%",
                        &style.font_size(size),
                        width,
                        scale,
                    );
                }
            }
        }
        assert_eq!(
            engine.counters().shape_invocations - shapes,
            16,
            "every label shaped"
        );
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
    }

    #[test]
    fn shape_plans_count_faces_not_weights() {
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
        assert!(
            report
                .styles
                .iter()
                .all(|style| style.face.map(|face| face.id)
                    == report.styles[0].face.map(|face| face.id)),
            "one Tuffy face at seven weights"
        );
        assert_eq!(report.shape_plans(), 2, "letters and figures, every weight");
        assert!(!report.past_plan_cache());

        // Three faces, each with advanced and numeric shaping: 12 plans,
        // past what cosmic-text keeps.
        let plex = Some(FontFamily::intern("IBM Plex Sans"));
        let three: Vec<_> = [
            FontSpec::new(None, FontWeight::Normal),
            FontSpec::new(plex, FontWeight::Normal),
            FontSpec {
                style: FontStyle::Italic,
                ..FontSpec::new(plex, FontWeight::Normal)
            },
        ]
        .into_iter()
        .flat_map(|spec| {
            [
                spec,
                FontSpec {
                    shaping: TextShaping::Numeric,
                    ..spec
                },
            ]
        })
        .collect();
        // Advanced shaping alone: 6 plans, exactly what cosmic-text keeps.
        let advanced: Vec<_> = three
            .iter()
            .filter(|spec| spec.shaping == TextShaping::Advanced)
            .copied()
            .collect();
        let report = engine.prewarm(&advanced);
        assert_eq!(report.shape_plans(), SHAPE_PLAN_CACHE_LIMIT);
        assert!(!report.past_plan_cache());
        let report = engine.prewarm(&three);
        assert_eq!(report.shape_plans(), 12);
        // The decision `prewarm` warns on; the warning itself is not
        // observed (no test subscriber).
        assert!(report.past_plan_cache());
        let shapes = engine.counters().shape_invocations;
        assert_eq!(shapes, 16, "one sample shape per declared style");
    }
}
