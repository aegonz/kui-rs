//! A window's text engine (`Config::text`): built and prewarmed with the
//! window, the declared styles' ids the same in every window, built on
//! one thread and taken over by the thread that runs the frames, and the
//! glyph prewarm.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::phase::{Body, Config, Phases, TextConfig};
use kui_text::{
    DeclaredStyles, FontLibrary, FontSpec, FontWeight, GlyphRasterizer, PRINTABLE_ASCII,
    RasterImage, StyleId, SystemFonts, TextShaping, TextStyle,
};

/// A root that does nothing.
struct Root;

impl Body for Root {}

fn library() -> Arc<FontLibrary> {
    static LIBRARY: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIBRARY.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// IBM Plex Sans over the curated host fonts, built once.
fn over_host() -> Arc<FontLibrary> {
    static LIBRARY: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIBRARY.get_or_init(|| Arc::new(kui_text::testing::plex_sans_over_host())))
}

/// Three declared styles, and their ids.
fn declared() -> (DeclaredStyles, [StyleId; 3]) {
    let mut declared = DeclaredStyles::new();
    let ids = [
        TextStyle::default().font_size(13.0),
        TextStyle::default().bold(),
        TextStyle::default().font_size(21.0),
    ]
    .map(|style| declared.declare(&style));
    (declared, ids)
}

fn window(declared: DeclaredStyles) -> Phases {
    let config = Config::default().with_text(TextConfig::new(library(), declared));
    Phases::new(config, || {}, Root)
}

/// No `Config::text`, no engine: nothing to prewarm or shape.
#[test]
fn a_window_without_text_has_no_engine() {
    let mut phases = Phases::new(Config::default(), || {}, Root);
    assert!(phases.text().is_none() && phases.text_mut().is_none());
    assert!(phases.prewarm_report().is_none());
    let mut keys = Vec::new();
    phases.prewarm_glyphs(2.0, &mut keys);
    assert!(keys.is_empty());
}

/// With no style declared, the window prewarms the default declaration's
/// specs and its glyph prewarm appends nothing.
#[test]
fn a_window_with_no_declared_style_prewarms_the_default_declaration() {
    let mut phases = window(DeclaredStyles::new());
    let report = phases.prewarm_report().expect("a window with text");
    assert_eq!(report.styles.len(), FontSpec::DEFAULT_DECLARATION.len());
    let mut keys = Vec::new();
    phases.prewarm_glyphs(2.0, &mut keys);
    assert!(keys.is_empty());
}

/// Each window registers the declared styles first and in order, so a
/// declared id names the same style in each; the prewarm report has a
/// style a declared spec.
#[test]
fn every_window_gives_a_declared_style_its_declared_id() {
    let (styles, ids) = declared();
    let mut first = window(styles.clone());
    let second = window(styles.clone());
    for (id, style) in ids.iter().zip(styles.styles()) {
        assert_eq!(first.text().unwrap().text_style(*id), Some(style));
        assert_eq!(second.text().unwrap().text_style(*id), Some(style));
    }
    let report = first.prewarm_report().expect("prewarmed in `Phases::new`");
    assert_eq!(report.styles.len(), styles.specs().len());
    let engine = first.text_mut().unwrap();
    assert_eq!(engine.style(&styles.styles()[1]), ids[1]);
    assert_eq!(engine.style(&TextStyle::default().italic()).index(), 3);
}

/// Built on one thread (the runner's main thread), which may use the
/// engine and prewarm glyphs until it releases it, the window's engine is
/// taken over by the thread that runs its frames.
#[test]
fn a_window_built_on_one_thread_shapes_on_the_thread_of_its_frames() {
    let (styles, ids) = declared();
    let (mut phases, keys) = std::thread::spawn(move || {
        let mut phases = window(styles);
        let mut keys = Vec::new();
        phases.prewarm_glyphs(2.0, &mut keys);
        // The app's setup may register a style of its own, and a raster
        // thread rasters the prewarmed keys with the library's faces.
        let engine = phases.text_mut().unwrap();
        let _ = engine.style(&TextStyle::default().italic());
        let mut faces = library().raster_faces();
        assert!(keys.iter().all(|&key| faces.font(key).is_ok()));
        // The last style's `…` in its last bin.
        let key = *keys.last().expect("keys");
        let mut image = RasterImage::new();
        let drew = faces.rasterize(key, &mut GlyphRasterizer::new(), &mut image);
        assert_eq!(drew, Ok(true), "the key's face draws it");
        phases.release_text();
        (phases, keys)
    })
    .join()
    .expect("the window builds");
    // Three styles of one face (two sizes, and bold): each printable ASCII
    // character and the ellipsis, in four bins.
    assert_eq!(
        keys.len(),
        3 * 4 * (PRINTABLE_ASCII.len() + 1),
        "{} keys",
        keys.len()
    );
    let shaped = phases
        .text_mut()
        .unwrap()
        .shape("TEMP 187.42", ids[0], None, 2.0)
        .expect("a declared style");
    assert!(!shaped.displayed_runs().is_empty());
    // A scale change's prewarm on the frames' thread.
    let mut more = keys.clone();
    phases.prewarm_glyphs(1.5, &mut more);
    assert!(more.len() > keys.len());
}

/// Unreleased, the engine stays the thread's that built the window: a
/// debug build stops at a use from another.
#[cfg(debug_assertions)]
#[test]
fn an_unreleased_window_engine_stays_with_the_thread_that_built_it() {
    let (styles, ids) = declared();
    let mut phases = std::thread::spawn(move || {
        let mut phases = window(styles);
        phases.prewarm_glyphs(2.0, &mut Vec::new());
        phases
    })
    .join()
    .expect("the window builds");
    let used = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = phases.text_mut().unwrap().shape("TEMP", ids[0], None, 2.0);
    }));
    assert!(used.is_err(), "the building thread still owns it");
}

/// The start-up costs the PR text states (release, `--ignored
/// --nocapture`), over a one-face library, the default (curated system
/// fonts) and every system font: a window's `Phases::new` with text,
/// first and then again (F-198: the runner pays a later window's on the
/// main thread, which stalls the first window's event pump once), and
/// the glyph prewarm.
#[test]
#[ignore = "timing; run: cargo test --release -p kui-core --test text -- --ignored --nocapture"]
fn start_up_costs() {
    let median = |mut times: Vec<Duration>| {
        times.sort_unstable();
        times[times.len() / 2]
    };
    let libraries = [
        ("one face", library()),
        ("curated", Arc::new(FontLibrary::builder().build())),
        (
            "all system fonts",
            Arc::new(
                FontLibrary::builder()
                    .system_fonts(SystemFonts::All)
                    .build(),
            ),
        ),
    ];
    for (name, fonts) in libraries {
        let open = |styles: DeclaredStyles| {
            let config = Config::default().with_text(TextConfig::new(Arc::clone(&fonts), styles));
            let start = Instant::now();
            let phases = Phases::new(config, || {}, Root);
            (phases, start.elapsed())
        };
        // Three styles over three specs: regular, bold and numeric.
        let mut styles = DeclaredStyles::new();
        styles.declare(&TextStyle::default().font_size(13.0));
        styles.declare(&TextStyle::default().bold());
        styles.declare(
            &FontSpec {
                shaping: TextShaping::Numeric,
                ..FontSpec::new(None, FontWeight::Normal)
            }
            .text_style(),
        );
        let (_first, first) = open(styles.clone());
        let mut windows = Vec::new();
        let mut opens = Vec::new();
        for _ in 0..11 {
            let (phases, took) = open(styles.clone());
            windows.push(phases);
            opens.push(took);
        }
        let report = windows[0].prewarm_report().expect("a window with text");
        let parts = (report.scan(), report.face_build(), report.plan());
        let mut prewarms = Vec::new();
        let mut again = Vec::new();
        let mut held = 0;
        for phases in &mut windows {
            let mut keys = Vec::new();
            let start = Instant::now();
            phases.prewarm_glyphs(2.0, &mut keys);
            prewarms.push(start.elapsed());
            let start = Instant::now();
            phases.prewarm_glyphs(1.5, &mut keys);
            again.push(start.elapsed());
            held = keys.len();
        }
        // The default declaration's two specs as styles: the default size,
        // regular and bold.
        let mut two = DeclaredStyles::new();
        two.declare(&TextStyle::default());
        two.declare(&TextStyle::default().bold());
        let (mut phases, default_open) = open(two);
        let mut keys = Vec::new();
        let start = Instant::now();
        phases.prewarm_glyphs(2.0, &mut keys);
        let default_prewarm = start.elapsed();
        eprintln!(
            "{name}: three specs: first open {first:?}, a later open {:?} (median of 11; \
             one's scan {:?}, face build {:?}, plan {:?}), glyph prewarm {:?} at 2.0 and {:?} \
             at 1.5 ({held} keys over both); the default size regular and bold: open \
             {default_open:?}, glyph prewarm {default_prewarm:?} ({} keys)",
            median(opens),
            parts.0,
            parts.1,
            parts.2,
            median(prewarms),
            median(again),
            keys.len()
        );
    }
}

/// How many shapes the `core/layout_text_*` loads make once warm, in the
/// window engine's cache: the shapes made and evicted over 4,096 frames,
/// after 2,048 frames that fill the cache and take the resizing load
/// twice round its 1,024 widths. A load asks the same lookups whatever the
/// cache keeps, so fewer shapes is a higher hit rate. The resizing load
/// cycles 10,240 note shapes besides its 990 one-line labels, more than
/// the cache holds: the row that shows what the cache's eviction keeps.
/// The cutting load (`resize_cut`, its notes on one line) cycles as many
/// cuts, and so does its twin stepping 397 pixels a frame
/// (`resize_cut_jump`), which visits the same 1,024 widths in another
/// order. The resize with its notes bold (`resize_bold`) cycles as many
/// note shapes as the resizing load. The resizes whose notes walk the
/// fallback faces under each shaping (`tofu_resize`, `tofu_basic_resize`,
/// over the host's curated fonts) cycle as many note shapes. The counts
/// are exact, the same in every run, so the test asserts them: the labels
/// are never made again once warm (10 shapes a frame are the notes, all
/// evicted again), and the other loads make none. Long, so ignored: run it
/// in release with `--ignored --nocapture`.
#[test]
#[ignore = "long: run in release with --ignored --nocapture"]
fn the_text_loads_shapes_once_warm() {
    use kui_core::ab::{TextLoad, TextStep};

    const WARM: u64 = 2_048;
    const FRAMES: u64 = 4_096;
    let cycles = (10 * FRAMES, 10 * FRAMES);
    for (name, make, once_warm) in [
        (
            "layout_text_1k",
            (|| TextLoad::new(TextStep::Tick, library())) as fn() -> TextLoad,
            (0, 0),
        ),
        (
            "layout_text_resize_1k",
            || TextLoad::new(TextStep::Resize, library()),
            cycles,
        ),
        (
            "layout_text_resize_seen_1k",
            || TextLoad::new(TextStep::ResizeSeen, library()),
            (0, 0),
        ),
        (
            "layout_text_resize_cut_1k",
            || TextLoad::resize_cut(library()),
            cycles,
        ),
        (
            "layout_text_resize_cut_jump_1k",
            || TextLoad::resize_cut_jump(library()),
            cycles,
        ),
        (
            "layout_text_resize_bold_1k",
            || TextLoad::resize_bold(library()),
            cycles,
        ),
        (
            "layout_text_tofu_resize_1k",
            || TextLoad::tofu_resize(over_host()),
            cycles,
        ),
        (
            "layout_text_tofu_basic_resize_1k",
            || TextLoad::tofu_basic_resize(over_host()),
            cycles,
        ),
    ] {
        let mut load = make();
        for k in 1..=WARM {
            load.frame(k);
        }
        let (shapes, evictions) = load.shapes();
        assert!(shapes > 0, "anchor: {name} shaped while warming");
        assert_eq!(
            evictions > 0,
            once_warm == cycles,
            "anchor: {name}: only the resizing loads fill the cache ({evictions} evictions)"
        );
        for k in WARM + 1..=WARM + FRAMES {
            load.frame(k);
        }
        let (made, evicted) = load.shapes();
        let (made, evicted) = (made - shapes, evicted - evictions);
        println!(
            "{name}: {made} shapes, {evicted} evictions in {FRAMES} frames once warm \
             ({:.2} shapes a frame)",
            made as f64 / FRAMES as f64
        );
        assert_eq!((made, evicted), once_warm, "{name}");
    }
}
