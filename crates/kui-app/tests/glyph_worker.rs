//! The `testing` accessor for a device's raster worker
//! ([`kui_app::testing::start_glyph_worker`]): it starts the product's
//! worker once per device, rasters with the product's source, and frees
//! the device when its guard drops. Needs a Metal adapter: no adapter is
//! a failure. The device is the test's own, so no other test's worker
//! serves it. A static family asked at two weights rasters each glyph
//! once (F-712).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use kui_app::testing::start_glyph_worker;
use kui_frame::counted::Counted;
use kui_records::GlyphKeyBits;
use kui_render::{DeviceOptions, DeviceShared};
use kui_text::testing::{PLEX_SANS_FAMILY, plex_sans};
use kui_text::{DeclaredStyles, TextEngine, TextStyle};

/// How long a raster wait runs, in counted time (kui-frame's `Counted`): a
/// stop of the test run (a timing check's freeze) counts at most one poll
/// gap of it.
const MUST_COME: Duration = Duration::from_mins(1);

#[test]
fn the_accessor_starts_the_product_worker_once_a_device() {
    let device = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the test needs a Metal adapter"));
    let fonts = Arc::new(plex_sans());
    let first = start_glyph_worker(&device, &fonts).expect("the device's first worker");
    assert!(
        start_glyph_worker(&device, &fonts).is_none(),
        "one worker a device"
    );
    // The product's source rasters the prewarm keys of a declared style.
    let mut declared = DeclaredStyles::new();
    declared.declare(
        &TextStyle::default()
            .font_family(PLEX_SANS_FAMILY)
            .font_size(16.0),
    );
    let (mut engine, _) = TextEngine::prepared(&fonts, &declared);
    let mut keys = Vec::new();
    engine.prewarm_glyphs(2.0, &mut keys);
    assert!(keys.len() > 90, "the ASCII set: {}", keys.len());
    let queued = device.prewarm_glyphs(
        keys.iter()
            .map(|key| GlyphKeyBits::from_words(key.to_bits())),
    );
    assert_eq!(queued as usize, keys.len());
    // `queued` drops when a raster is placed, `rastered` rises when its
    // chunk ends: wait for both.
    let mut waited = Counted::start();
    while {
        let stats = device.glyph_atlas_stats();
        stats.queued > 0 || stats.rastered < keys.len() as u64
    } {
        assert!(
            waited.read() < MUST_COME,
            "the worker rasters the prewarm: {:?}",
            device.glyph_atlas_stats()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let stats = device.glyph_atlas_stats();
    assert_eq!(stats.rastered, keys.len() as u64, "{stats:?}");
    assert!(stats.rasters > 0 && stats.raster_bytes > 0, "{stats:?}");
    assert_eq!(
        (stats.unknown_face, stats.raster_failed, stats.malformed),
        (0, 0, 0),
        "{stats:?}"
    );
    drop(first);
    assert!(
        start_glyph_worker(&device, &fonts).is_some(),
        "a dropped guard frees the device for another worker"
    );
}

/// One string in a static family at 400 and at 700 (F-712): IBM Plex
/// Sans, bundled as Regular alone, draws both in its one face, so the two
/// shapes give the same keys, and the atlas makes one entry and one raster
/// a glyph, not one a weight.
#[test]
fn a_static_family_at_two_weights_rasters_each_glyph_once() {
    let device = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the test needs a Metal adapter"));
    let fonts = Arc::new(plex_sans());
    let _worker = start_glyph_worker(&device, &fonts).expect("the device's first worker");
    let mut engine = TextEngine::new(&fonts);
    let regular = TextStyle::default()
        .font_family(PLEX_SANS_FAMILY)
        .font_size(16.0);
    let [at_400, at_700] = [regular, regular.bold()].map(|style| {
        let shaped = engine.shape_style("Sphinx of black quartz", &style, None, 2.0);
        (shaped.glyph_runs().iter())
            .flat_map(|run| run.located())
            .map(|(key, _)| key)
            .collect::<Vec<_>>()
    });
    assert_eq!(at_400, at_700, "the same keys at both weights");
    // N: the glyphs of one weight's shape, each key once.
    let glyphs = at_400.iter().collect::<HashSet<_>>().len() as u64;
    let queued = device.prewarm_glyphs(
        (at_400.iter().chain(&at_700)).map(|key| GlyphKeyBits::from_words(key.to_bits())),
    );
    assert_eq!(u64::from(queued), glyphs, "N keys queued, not 2N");
    let mut waited = Counted::start();
    while {
        let stats = device.glyph_atlas_stats();
        stats.queued > 0 || stats.rastered < glyphs
    } {
        assert!(
            waited.read() < MUST_COME,
            "the worker rasters the keys: {:?}",
            device.glyph_atlas_stats()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let stats = device.glyph_atlas_stats();
    assert_eq!(
        (u64::from(stats.entries), stats.rastered),
        (glyphs, glyphs),
        "N entries and N rasters: {stats:?}"
    );
}
