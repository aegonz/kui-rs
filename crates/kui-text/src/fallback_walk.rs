//! Tests: what a character no face has costs a shape miss (F-741), recorded,
//! not gated on time.
//!
//! A character the run's face lacks walks the fallback faces: the family's,
//! the run's scripts' families, the common families, then every face. U+0378
//! (unassigned) is in no face, so it walks them all; U+27F3 is only in Apple
//! Symbols, which a curated library reaches in the walk's last stage. Under
//! Advanced shaping each face walked builds or finds a shape plan, and the
//! engine keeps [`SHAPE_PLAN_CACHE_LIMIT`] plans first in, first out, so a
//! long walk can evict the plans the declared styles' prewarm built. The
//! first such miss in an engine also opens each face it walks.
//!
//! The test prints, per shaping: the first miss's time and plans built (the
//! cold walk), a later miss's (the best of five), and how many of the
//! declared styles' plans each evicted, read as the plans their next shapes
//! build again. It asserts only what does not depend on the clock.

#![cfg(target_os = "macos")]

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::library::tests::PLEX;
use crate::{
    FontLibrary, FontSpec, FontStyle, FontWeight, SHAPE_PLAN_CACHE_LIMIT, SystemFonts, TextEngine,
    TextShaping,
};

/// IBM Plex Sans as the default family over the curated host fonts.
fn library() -> &'static FontLibrary {
    static LIBRARY: OnceLock<FontLibrary> = OnceLock::new();
    LIBRARY.get_or_init(|| {
        FontLibrary::builder()
            .system_fonts(SystemFonts::Curated)
            .font_data(PLEX)
            .default_family("IBM Plex Sans")
            .build()
    })
}

/// The declared styles: the default family at 400 and 700, upright, and at
/// 400, italic, each with Advanced shaping.
fn declared() -> [FontSpec; 3] {
    [
        FontSpec::new(None, FontWeight::Normal),
        FontSpec::new(None, FontWeight::Bold),
        FontSpec {
            style: FontStyle::Italic,
            ..FontSpec::new(None, FontWeight::Normal)
        },
    ]
}

/// The plans `engine` builds shaping each declared style's letters and
/// figures again, in texts it has not shaped: the declared plans the cache
/// no longer holds.
fn declared_rebuilt(engine: &mut TextEngine, round: usize) -> u64 {
    let before = engine.shape_plans_built();
    for spec in declared() {
        let style = spec.text_style();
        let _ = engine.shape_style(&format!("Label {round}"), &style, None, 1.0);
        let _ = engine.shape_style(&format!("{round}.25"), &style, None, 1.0);
    }
    engine.shape_plans_built() - before
}

/// One miss of `text` in `shaping`: its time, the plans it built, and how
/// many of its glyphs are the missing glyph.
fn miss(engine: &mut TextEngine, text: &str, shaping: TextShaping) -> (Duration, u64, usize) {
    let style = FontSpec {
        shaping,
        ..FontSpec::new(None, FontWeight::Normal)
    }
    .text_style();
    let before = engine.shape_plans_built();
    let start = Instant::now();
    let shaped = engine.shape_style(text, &style, None, 1.0);
    let elapsed = start.elapsed();
    let missing = (shaped.glyph_runs().iter())
        .flat_map(|run| run.located())
        .filter(|(key, _)| key.glyph_id() == 0)
        .count();
    (elapsed, engine.shape_plans_built() - before, missing)
}

/// Under each shaping, in an engine of its own after the declared styles'
/// prewarm: the first miss of a note holding U+27F3 and U+0378 (the cold
/// walk) and later misses of such notes, each with the declared plans it
/// evicted. U+0378 stays the missing glyph under both shapings. Under
/// Advanced shaping U+27F3 draws from Apple Symbols.
#[test]
fn a_character_no_face_has_walks_every_face_on_each_miss() {
    let library = library();
    for shaping in [TextShaping::Advanced, TextShaping::Basic] {
        let mut engine = TextEngine::new(library);
        let _ = engine.prewarm(&declared());
        let declared_plans = engine.shape_plans_built();
        assert_eq!(declared_rebuilt(&mut engine, 0), 0, "{shaping:?}: warm");

        let (cold, cold_plans, cold_missing) =
            miss(&mut engine, "Note 1: \u{27F3} \u{0378}", shaping);
        let cold_evicted = declared_rebuilt(&mut engine, 1);
        let mut later = (Duration::MAX, 0, 0, 0);
        for round in 2..7 {
            let (elapsed, plans, missing) = miss(
                &mut engine,
                &format!("Note {round}: \u{27F3} \u{0378}"),
                shaping,
            );
            let evicted = declared_rebuilt(&mut engine, round);
            if elapsed < later.0 {
                later = (elapsed, plans, missing, evicted);
            }
        }
        println!(
            "fallback walk, {shaping:?} shaping, plan cache {SHAPE_PLAN_CACHE_LIMIT}: declared \
             plans {declared_plans}; first miss {cold:?}, {cold_plans} plans built, \
             {cold_evicted} declared plans evicted; later miss (best of 5) {:?}, {} plans \
             built, {} declared plans evicted; missing glyphs {cold_missing} then {}",
            later.0, later.1, later.3, later.2,
        );
        assert!(cold_missing >= 1, "{shaping:?}: U+0378 is in no face");
        if shaping == TextShaping::Advanced {
            assert_eq!(cold_missing, 1, "Advanced: U+27F3 draws from Apple Symbols");
        } else {
            assert_eq!(cold_plans + later.1, 0, "Basic shaping builds no plan");
            assert_eq!(cold_evicted + later.3, 0, "Basic shaping evicts no plan");
        }
    }
}
