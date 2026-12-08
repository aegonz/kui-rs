//! What a kept shape plan costs in memory (F-321): a font system keeps up to
//! `SHAPE_PLAN_CACHE_LIMIT` of them, one font system per text engine.
//!
//! Read with KUI's counting allocator. Two font systems shape the same lines
//! needing 8 plans, one keeping 4 and one keeping all 8. Every other cache
//! (faces, font matches, scratch buffers) fills the same in both, and the
//! plan list's capacity is its length in both (4 and 8: a `VecDeque` grows
//! from 4 by doubling), so the difference in bytes still held is 4 whole kept
//! plans: their own bytes and their slots in the list.
#![cfg(target_os = "macos")]

use cosmic_text::{
    Attrs, Buffer, Family, Feature, FeatureTag, FontFeatures, FontSystem, Metrics, Shaping, Style,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_text::SHAPE_PLAN_CACHE_LIMIT;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const TUFFY: &[u8] = include_bytes!("../fonts/Tuffy.ttf");
const PLEX: &[u8] = include_bytes!("../fonts/IBMPlexSans-Regular.ttf");
const PLEX_ITALIC: &[u8] = include_bytes!("../fonts/IBMPlexSans-Italic.ttf");

/// kui-text's numeric shaping (`style.rs`, `NUMERIC_FEATURES`).
fn numeric() -> FontFeatures {
    let features = [
        (*b"calt", 0),
        (*b"liga", 0),
        (*b"clig", 0),
        (*b"kern", 0),
        (*b"rand", 0),
        (*b"tnum", 1),
    ];
    FontFeatures {
        features: features
            .into_iter()
            .map(|(tag, value)| Feature {
                tag: FeatureTag::new(&tag),
                value,
            })
            .collect(),
    }
}

/// Bytes allocated and not freed on this thread while `work` ran, `work`'s
/// result still alive.
fn held<T>(work: impl FnOnce() -> T) -> (T, i64) {
    let before = Snapshot::now().region(0);
    let kept = work();
    let after = Snapshot::now().region(0).since(before);
    (kept, after.alloc_bytes as i64 - after.dealloc_bytes as i64)
}

/// The bundled faces.
fn bundled() -> cosmic_text::fontdb::Database {
    let mut db = cosmic_text::fontdb::Database::new();
    for data in [TUFFY, PLEX, PLEX_ITALIC] {
        db.load_font_data(data.to_vec());
    }
    db
}

/// kui-text's four-face scene in the bundled faces: Tuffy, Tuffy with
/// numeric shaping, Plex and Plex italic. 8 plans.
fn bundled_styles() -> Vec<Attrs<'static>> {
    let tuffy = Attrs::new().family(Family::Name("Tuffy"));
    let plex = Attrs::new().family(Family::Name("IBM Plex Sans"));
    vec![
        tuffy.clone(),
        tuffy.font_features(numeric()),
        plex.clone(),
        plex.style(Style::Italic),
    ]
}

/// A font system over `db` keeping `limit` plans, after shaping a line of
/// letters and figures in each of `styles`.
fn scene(db: &cosmic_text::fontdb::Database, styles: &[Attrs], limit: usize) -> FontSystem {
    let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db.clone());
    fonts.set_shape_plan_limit(limit);
    for attrs in styles {
        let mut buffer = Buffer::new_empty(Metrics::new(26.0, 32.0));
        buffer.set_text("TEMP 187.42 +1.3%", attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut fonts, false);
    }
    fonts
}

/// The bytes a font system over `db` holds per kept plan of `styles`, which
/// need 8 plans.
fn per_plan(db: &cosmic_text::fontdb::Database, styles: &[Attrs], name: &str) -> i64 {
    // Once first, so lazily made statics (the fallback lists) fall outside
    // both readings.
    drop(scene(db, styles, SHAPE_PLAN_CACHE_LIMIT));
    let (half, half_held) = held(|| scene(db, styles, 4));
    let (all, all_held) = held(|| scene(db, styles, SHAPE_PLAN_CACHE_LIMIT));
    assert_eq!(
        all.shape_plans_built(),
        8,
        "{name}: the scene's eight plans"
    );
    // It builds at least as many: one style can reuse another's plan only
    // while it is still held (SF's weights share theirs).
    assert!(
        half.shape_plans_built() >= 8,
        "{name}: a four-plan cache builds them too"
    );
    let per_plan = (all_held - half_held) / 4;
    println!(
        "{name}: a font system keeping 4 of 8 plans holds {half_held} B, keeping all 8 holds \
         {all_held} B: {per_plan} B per kept plan, {} KiB at the limit of {SHAPE_PLAN_CACHE_LIMIT}",
        per_plan * SHAPE_PLAN_CACHE_LIMIT as i64 / 1024
    );
    per_plan
}

#[test]
fn a_kept_plan_holds_about_a_kilobyte() {
    let per_plan = per_plan(&bundled(), &bundled_styles(), "bundled");
    assert!(per_plan > 0, "keeping plans holds memory: {per_plan}");
    assert!(
        per_plan < 4 << 10,
        "a kept plan holds {per_plan} B, past 4 KiB ({} KiB per engine at the limit)",
        per_plan * SHAPE_PLAN_CACHE_LIMIT as i64 / 1024
    );
}

/// The same in host fonts: SF and Menlo at normal and bold, and SF with
/// numeric shaping. Loads every system face, so ignored: run it with
/// `--ignored --nocapture`.
#[test]
#[ignore = "loads every system face: run with --ignored --nocapture"]
fn a_kept_host_plan_holds_about_a_kilobyte() {
    let mut db = cosmic_text::fontdb::Database::new();
    db.load_system_fonts();
    let sf = Attrs::new().family(Family::Name(".SF NS"));
    let menlo = Attrs::new().family(Family::Name("Menlo"));
    let styles = vec![
        sf.clone(),
        sf.clone().weight(cosmic_text::Weight::BOLD),
        menlo.clone(),
        menlo.weight(cosmic_text::Weight::BOLD),
        sf.font_features(numeric()),
    ];
    let per_plan = per_plan(&db, &styles, "host");
    assert!(per_plan > 0, "keeping plans holds memory: {per_plan}");
}
