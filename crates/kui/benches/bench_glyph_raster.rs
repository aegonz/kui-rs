//! Cold glyph rasterization benchmarks (PERF-26 / GA5-02).
//!
//! KUI v2 V0 exit gate: a cold hinted glyph of the variable system face
//! `.SF NS` at its default weight (400) costs at most 3.3 µs once swash is
//! at 0.2.10. On swash 0.2.7 it cost 24.3 µs, because swash's hinting cache
//! never matched a variable face at its default coordinates and rebuilt the
//! hinting instance for every glyph.
//!
//! Bench ids:
//!
//! - `glyph_raster/swash_cold_hinted/sans_400/{13,24,48}px`: one
//!   `SwashCache::get_image_uncached` call per iteration, cycling through
//!   the 94 printable ASCII glyphs of the probe face at weight 400. The
//!   image is never cached; swash's hinting cache persists across
//!   iterations exactly as it does inside `GlyphRasterCache`. This is the
//!   GA5 probe's metric and the V0 exit-gate reading.
//! - `glyph_raster/raster_cache_miss/sans_400/24px`: the production path,
//!   `GlyphRasterCache::get_or_rasterize` with the LRU cleared before every
//!   call (untimed), so the reading adds the bitmap copy and LRU insert.
//!
//! macOS only. The family is pinned to the system family `.SF NS`
//! (`/System/Library/Fonts/SFNS.ttf`, PostScript names `.SFNS-*`), a
//! variable font with a `wght` axis: the face the exit gate is defined on.
//! It is not `Family::SansSerif`, because cosmic-text 0.19 maps that to
//! "Open Sans" and reaches `.SF NS` only as a fallback when Open Sans is
//! not installed. Before timing, the bench fails loudly if any probe glyph
//! resolves to a face whose PostScript name does not start with `.SFNS-`.
//! Readings compare only on the same host.
//!
//! On every other target the binary registers no benchmarks: it prints one
//! skip line to stderr and exits successfully, so `kui-perfcheck`, which
//! runs every `[[bench]]` target, still runs on Linux hosts.

#[cfg(target_os = "macos")]
mod common;

#[cfg(target_os = "macos")]
criterion::criterion_main!(macos::benches);

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("bench_glyph_raster: skipped; the .SF NS probe face exists only on macOS");
}

#[cfg(target_os = "macos")]
mod macos {
    use std::hint::black_box;

    use cosmic_text::{
        Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, SwashCache, Weight,
    };
    use criterion::{Criterion, criterion_group};
    use kui::alloc_counter::SystemCountingAllocator;
    use kui::text::{GlyphRasterCache, TextSystem};

    use crate::common::{BenchIterationPhase, iter_custom_with_fixed_alloc_sample};

    #[global_allocator]
    static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

    /// The variable macOS system family the V0 exit gate is defined on.
    const PROBE_FAMILY: &str = ".SF NS";
    /// PostScript-name prefix of every `.SF NS` face in `SFNS.ttf`; the dash
    /// excludes `.SFNSMono-*` and `.SFNSRounded-*`.
    const PROBE_POSTSCRIPT_PREFIX: &str = ".SFNS-";
    /// Physical pixel sizes swept by the GA5 probe.
    const SIZES_PX: [u16; 3] = [13, 24, 48];
    /// Size used for the production-path reading.
    const CACHE_MISS_SIZE_PX: u16 = 24;
    /// Default weight of the variable sans face: the cache-miss trigger.
    const DEFAULT_WEIGHT: u16 = 400;
    /// Fixed allocation sample per bench id.
    const ALLOCATION_SAMPLE_ITERS: u64 = 128;

    /// Cache keys for the 94 printable ASCII glyphs of the probe face.
    ///
    /// Panics unless every glyph resolved to a `.SFNS-*` face, so a font
    /// fallback can never be timed as the exit-gate reading.
    fn ascii_keys(font_system: &mut FontSystem, size_px: f32) -> Vec<CacheKey> {
        let text: String = (0x21_u8..0x7f).map(char::from).collect();
        let mut buffer = Buffer::new(font_system, Metrics::new(size_px, size_px * 1.3));
        let attrs = Attrs::new()
            .family(Family::Name(PROBE_FAMILY))
            .weight(Weight(DEFAULT_WEIGHT));
        buffer.set_text(&text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(font_system, false);
        let mut keys = Vec::new();
        for run in buffer.layout_runs() {
            for glyph in run.glyphs {
                keys.push(glyph.physical((0.0, 0.0), 1.0).cache_key);
            }
        }
        assert!(
            !keys.is_empty(),
            "the {PROBE_FAMILY:?} probe face shaped no glyphs"
        );
        for key in &keys {
            let postscript_name = font_system
                .db()
                .face(key.font_id)
                .map(|face| face.post_script_name.clone())
                .unwrap_or_default();
            assert!(
                postscript_name.starts_with(PROBE_POSTSCRIPT_PREFIX),
                "the {PROBE_FAMILY:?} family resolved glyph {} to {postscript_name:?}, not the \
                 variable system face ({PROBE_POSTSCRIPT_PREFIX}*): cosmic-text fell back to \
                 another font, so this bench would not measure the V0 exit gate",
                key.glyph_id,
            );
        }
        keys
    }

    fn bench_glyph_raster(c: &mut Criterion) {
        let mut text_system = TextSystem::new();
        let font_system = text_system.cosmic_font_system_mut();
        let mut group = c.benchmark_group("glyph_raster");

        for size in SIZES_PX {
            let keys = ascii_keys(font_system, f32::from(size));
            let id = format!("swash_cold_hinted/sans_{DEFAULT_WEIGHT}/{size}px");
            let full_id = format!("glyph_raster/{id}");
            let mut swash = SwashCache::new();
            let mut next = 0_usize;
            group.bench_function(id.as_str(), |b| {
                iter_custom_with_fixed_alloc_sample(
                    b,
                    &full_id,
                    ALLOCATION_SAMPLE_ITERS,
                    |phase| match phase {
                        BenchIterationPhase::Prepare => {}
                        BenchIterationPhase::Measure => {
                            let _ = black_box(swash.get_image_uncached(font_system, keys[next]));
                        }
                        BenchIterationPhase::After => next = (next + 1) % keys.len(),
                    },
                );
            });
        }

        let keys = ascii_keys(font_system, f32::from(CACHE_MISS_SIZE_PX));
        let id = format!("raster_cache_miss/sans_{DEFAULT_WEIGHT}/{CACHE_MISS_SIZE_PX}px");
        let full_id = format!("glyph_raster/{id}");
        let cache = GlyphRasterCache::new();
        let mut next = 0_usize;
        group.bench_function(id.as_str(), |b| {
            iter_custom_with_fixed_alloc_sample(b, &full_id, ALLOCATION_SAMPLE_ITERS, |phase| {
                match phase {
                    BenchIterationPhase::Prepare => cache.clear(),
                    BenchIterationPhase::Measure => {
                        let _ = black_box(cache.get_or_rasterize(font_system, keys[next]));
                    }
                    BenchIterationPhase::After => next = (next + 1) % keys.len(),
                }
            });
        });

        group.finish();
    }

    criterion_group!(benches, bench_glyph_raster);
}
