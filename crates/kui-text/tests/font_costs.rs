//! The cold font costs that start-up pays so frames do not, timed: the library build
//! with every host face and with the curated set, and per window the engine
//! build, the prewarm of the default declaration by part (scan, face
//! build, plan), and the first in-frame shape of a declared and of an
//! undeclared style.
//!
//! Headless and CPU only, but timed, so it is ignored by default and run
//! on a quiet machine with the bench profile:
//!
//! `cargo test --profile bench -p kui-text --test font_costs -- --ignored --nocapture --test-threads=1`
//!
//! It loads the host's fonts, so it reads this machine's library. The
//! builds alternate between the two kinds, so neither is the only one to
//! find the font files outside the page cache; the windows use each kind's
//! last build. Even the first build of a run may find the files in the page
//! cache, so a build after boot is not measured here.

use std::time::{Duration, Instant};

use kui_text::{
    FontFamily, FontLibrary, FontSpec, FontWeight, SystemFonts, TextEngine, TextShaping, TextStyle,
};

/// Windows opened against each library.
const WINDOWS: usize = 7;

/// Builds of each kind of library.
const BUILDS: usize = 5;

/// One refresh at 120 Hz: the budget a window's prewarm of the default
/// declaration is read against: over it, the library's default is wrong.
const REFRESH: Duration = Duration::from_micros(8_333);

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

fn median(mut values: Vec<Duration>) -> Duration {
    values.sort_unstable();
    values[values.len() / 2]
}

#[test]
#[ignore = "timed: run on a quiet machine with the bench profile"]
fn library_build_and_prewarm_by_part() {
    let menlo = FontSpec {
        shaping: TextShaping::Numeric,
        ..FontSpec::new(Some(FontFamily::intern("Menlo")), FontWeight::Normal)
    };
    let kinds = [SystemFonts::All, SystemFonts::Curated];
    let mut builds = [Vec::new(), Vec::new()];
    let mut libraries = Vec::new();
    for round in 0..BUILDS {
        libraries.clear();
        for (kind, system) in kinds.into_iter().enumerate() {
            let spawned = Instant::now();
            let pending = FontLibrary::builder().system_fonts(system).spawn();
            let returned = spawned.elapsed();
            let library = pending.wait().clone();
            let waited = spawned.elapsed();
            let build = library.build_info();
            println!(
                "{system:?} build {round}: {:.2} ms (scan {:.2}, curate {:.2}; {} of {} host \
                 faces; thread {:?}, user-initiated {}); spawn returned in {:.3} ms, ready \
                 after {:.2} ms",
                ms(build.elapsed),
                ms(build.system_scan),
                ms(build.curate),
                build.faces,
                build.system_faces,
                build.thread_name,
                build.user_initiated,
                ms(returned),
                ms(waited),
            );
            builds[kind].push(build.elapsed);
            libraries.push(library);
        }
    }
    let mut summaries = Vec::new();
    for (kind, system) in kinds.into_iter().enumerate() {
        let library = &libraries[kind];
        println!(
            "{system:?}: library build median of {BUILDS}: {:.2} ms",
            ms(median(builds[kind].clone()))
        );
        let (mut engines, mut prewarms, mut declared, mut undeclared) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for window in 0..WINDOWS {
            let started = Instant::now();
            let mut engine = TextEngine::new(library);
            engines.push(started.elapsed());
            let report = engine.prewarm(&FontSpec::DEFAULT_DECLARATION);
            prewarms.push(report.total());
            for style in &report.styles {
                println!(
                    "{system:?} window {window}: {:?} {:?}: scan {:.3} ms, face {:.3} ms, \
                     plan {:.3} ms (scanned {}, face first seen {})",
                    style.spec.family.map(FontFamily::name),
                    style.spec.weight,
                    ms(style.scan),
                    ms(style.face_build),
                    ms(style.plan),
                    style.scanned,
                    style.face_first_seen,
                );
            }
            let named = engine.prewarm(&[menlo]);
            println!(
                "{system:?} window {window}: Menlo numeric: scan {:.3} ms, face {:.3} ms, \
                 plan {:.3} ms",
                ms(named.scan()),
                ms(named.face_build()),
                ms(named.plan()),
            );
            let started = Instant::now();
            let _ = engine.shape_style("TEMP 187.42", &TextStyle::default().bold(), None, 2.0);
            declared.push(started.elapsed());
            let started = Instant::now();
            let _ = engine.shape_style("TEMP 187.42", &TextStyle::default().italic(), None, 2.0);
            undeclared.push(started.elapsed());
            assert_eq!(engine.undeclared_scans(), 1, "italic was not declared");
        }
        let first = prewarms[0];
        let prewarm = median(prewarms);
        summaries.push((
            system,
            median(builds[kind].clone()),
            prewarm,
            first,
            median(undeclared.clone()),
        ));
        println!(
            "{system:?}: per window (median of {WINDOWS}): engine build {:.3} ms, prewarm of the \
             default declaration {:.3} ms (first window {:.3} ms), first declared shape {:.3} ms, \
             first undeclared shape {:.3} ms",
            ms(median(engines)),
            ms(prewarm),
            ms(first),
            ms(median(declared)),
            ms(median(undeclared)),
        );
    }
    // The comparison the default `SystemFonts::Curated` rests on, against
    // one 120 Hz refresh per window.
    for (system, build, prewarm, first, undeclared) in summaries {
        println!(
            "COMPARE {system:?}: library build {:.2} ms; prewarm of the default declaration per \
             window {:.3} ms median, {:.3} ms first window ({} one refresh, {:.3} ms); first \
             undeclared shape {:.3} ms",
            ms(build),
            ms(prewarm),
            ms(first),
            if prewarm.max(first) > REFRESH {
                "over"
            } else {
                "under"
            },
            ms(REFRESH),
            ms(undeclared),
        );
    }
}
