//! PERF-26 / GA5-02 regression guard for cold glyph rasterization.
//!
//! swash 0.2.7 compared a cached hinting instance's effective coords (`[]`
//! at a variable font's default location) with the cache key's normalized
//! coords, so the default weight of a variable face never hit the hinting
//! cache: every cold glyph rebuilt the instance (24.3 µs against 2.1-3.3 µs
//! per glyph on an M4 Pro). swash 0.2.8 and later key entries by the
//! requested coords.
//!
//! This test rasterizes through the production path,
//! `GlyphRasterCache::get_or_rasterize` with its LRU cleared so every call
//! rasterizes, for the default weight (400) and for an off-default control
//! weight (401) of the same face. It asserts the default weight is not a
//! cache-miss outlier. The check is a ratio, so it does not depend on host
//! speed, load or the dev profile's `opt-level = 1`. The absolute V0 exit
//! reading (at most 3.3 µs) comes from `benches/bench_glyph_raster.rs`.
//!
//! macOS only. The probe face is pinned to the system family `.SF NS`
//! (`/System/Library/Fonts/SFNS.ttf`, PostScript names `.SFNS-*`), a
//! variable font with a `wght` axis and no `fpgm`: the configuration that
//! exposed the miss. It is not `Family::SansSerif`, because cosmic-text
//! 0.19 maps that to "Open Sans" and reaches `.SF NS` only as a fallback
//! when Open Sans is not installed. The preconditions fail loudly if the
//! pin resolves to any other face.

#![cfg(target_os = "macos")]

use std::time::Instant;

use cosmic_text::{Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, Weight};
use kui::text::{GlyphRasterCache, TextSystem};

/// The variable macOS system face whose default-weight miss is PERF-26.
const PROBE_FAMILY: &str = ".SF NS";
/// PostScript-name prefix of every `.SF NS` face in `SFNS.ttf`; the dash
/// excludes `.SFNSMono-*` and `.SFNSRounded-*`.
const PROBE_POSTSCRIPT_PREFIX: &str = ".SFNS-";
/// Physical pixel size of the probe glyphs (12 pt text at 2x).
const SIZE_PX: f32 = 24.0;
/// Default weight of the variable face: the cache-miss trigger.
const DEFAULT_WEIGHT: u16 = 400;
/// Same face at non-default normalized coords, which always hit the cache.
const CONTROL_WEIGHT: u16 = 401;
/// Measured passes per weight; the fastest pass is kept.
const PASSES: usize = 7;
/// Measured default/control ratios on an M4 Pro, dev and release profiles
/// alike: about 7-8x on swash 0.2.7 and 0.7-0.9x on swash 0.2.10.
const MAX_DEFAULT_TO_CONTROL_RATIO: f64 = 2.0;

/// Cache keys for the 94 printable ASCII glyphs of the probe face.
fn ascii_keys(font_system: &mut FontSystem, weight: u16) -> Vec<CacheKey> {
    let text: String = (0x21_u8..0x7f).map(char::from).collect();
    let mut buffer = Buffer::new(font_system, Metrics::new(SIZE_PX, SIZE_PX * 1.3));
    let attrs = Attrs::new()
        .family(Family::Name(PROBE_FAMILY))
        .weight(Weight(weight));
    buffer.set_text(&text, &attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(font_system, false);
    let mut keys = Vec::new();
    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            keys.push(glyph.physical((0.0, 0.0), 1.0).cache_key);
        }
    }
    keys
}

fn face_postscript_name(font_system: &FontSystem, font_id: cosmic_text::fontdb::ID) -> String {
    font_system
        .db()
        .face(font_id)
        .map(|face| face.post_script_name.clone())
        .unwrap_or_default()
}

fn has_wght_axis(font_system: &mut FontSystem, key: CacheKey) -> bool {
    let wght = u32::from_be_bytes(*b"wght");
    font_system
        .get_font(key.font_id, key.font_weight)
        .is_some_and(|font| font.as_swash().variations().any(|axis| axis.tag() == wght))
}

/// One pass: clear the LRU, rasterize every key, return ns per glyph.
fn cold_ns_per_glyph(
    cache: &GlyphRasterCache,
    font_system: &mut FontSystem,
    keys: &[CacheKey],
) -> f64 {
    cache.clear();
    let start = Instant::now();
    let mut rasterized = 0_u32;
    for key in keys {
        if cache.get_or_rasterize(font_system, *key).is_some() {
            rasterized += 1;
        }
    }
    let elapsed = start.elapsed();
    assert!(rasterized > 0, "no probe glyph rasterized");
    elapsed.as_nanos() as f64 / f64::from(rasterized)
}

#[test]
fn default_weight_of_a_variable_face_hits_the_hinting_cache() {
    let mut text_system = TextSystem::new();
    let font_system = text_system.cosmic_font_system_mut();
    let default_keys = ascii_keys(font_system, DEFAULT_WEIGHT);
    let control_keys = ascii_keys(font_system, CONTROL_WEIGHT);
    // Both sets must be non-empty: all(...) over an empty set is true, so an
    // empty control (or default) set would pass the font_id and
    // has_wght_axis preconditions below vacuously.
    assert!(
        !default_keys.is_empty(),
        "the {PROBE_FAMILY} probe face shaped no default ({DEFAULT_WEIGHT}) glyphs"
    );
    assert!(
        !control_keys.is_empty(),
        "the {PROBE_FAMILY} probe face shaped no control ({CONTROL_WEIGHT}) glyphs"
    );
    let probe_face = default_keys[0].font_id;
    let postscript_name = face_postscript_name(font_system, probe_face);
    assert!(
        postscript_name.starts_with(PROBE_POSTSCRIPT_PREFIX),
        "the {PROBE_FAMILY:?} family resolved to {postscript_name:?}, not the variable \
         system face ({PROBE_POSTSCRIPT_PREFIX}*): cosmic-text fell back to another font, \
         so this test would not measure PERF-26",
    );
    let all_keys = || default_keys.iter().chain(&control_keys);
    assert!(
        all_keys().all(|key| key.font_id == probe_face),
        "every default ({DEFAULT_WEIGHT}) and control ({CONTROL_WEIGHT}) glyph must resolve \
         to the probe face {postscript_name:?}, but one resolved to {:?}",
        all_keys()
            .find(|key| key.font_id != probe_face)
            .map(|key| face_postscript_name(font_system, key.font_id)),
    );
    assert!(
        all_keys().all(|key| has_wght_axis(font_system, *key)),
        "the {PROBE_FAMILY} probe face ({postscript_name}) must be a variable font \
         with a wght axis for every default and control glyph",
    );

    let cache = GlyphRasterCache::new();
    // Warm-up pass per weight: a hinting-cache hit needs an existing entry.
    let _ = cold_ns_per_glyph(&cache, font_system, &default_keys);
    let _ = cold_ns_per_glyph(&cache, font_system, &control_keys);

    let mut default_best = f64::INFINITY;
    let mut control_best = f64::INFINITY;
    for _ in 0..PASSES {
        default_best = default_best.min(cold_ns_per_glyph(&cache, font_system, &default_keys));
        control_best = control_best.min(cold_ns_per_glyph(&cache, font_system, &control_keys));
    }
    let ratio = default_best / control_best;
    assert!(
        ratio <= MAX_DEFAULT_TO_CONTROL_RATIO,
        "cold hinted raster of the default-weight variable face costs {ratio:.1}x the \
         off-default control ({default_best:.0} ns vs {control_best:.0} ns per glyph): \
         swash's hinting cache misses at default coords (PERF-26; needs swash >= 0.2.8)",
    );
}
