//! Captures kui-locale's fixtures (roadmap 1.9): for each of
//! `kui_locale::testing::FIXTURE_IDS`, the OS's raw facts, its output for
//! the sample set and its answers to the capture's questions, written as
//! `<id>.facts` into kui-locale's `testing` folder (or the folder given),
//! and reports each one's fallbacks and what kui-locale's self-check
//! would force.
//!
//! ```text
//! cargo run -p kui-host --example locale_capture [-- <folder>]
//! ```
//!
//! Each fixture names an identifier, never the current locale, so the user's
//! own settings reach none of them: what a fixture holds depends on the OS
//! version alone, which its `os` line names. Opens no window.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::path::PathBuf;

    use kui_host::app::locale_source::{os_version, read_goldens, read_probes, read_raw};
    use kui_locale::testing::{FIXTURE_IDS, Fixture};
    use kui_locale::{Fallbacks, Locale, samples};

    let folder = std::env::args_os().nth(1).map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../kui-locale/testing"),
        PathBuf::from,
    );
    let os = os_version();
    for id in FIXTURE_IDS {
        let fixture = Fixture {
            os: os.clone(),
            raw: read_raw(Some(id)),
            goldens: read_goldens(Some(id)).into_iter().collect(),
            probes: read_probes(Some(id)).into_iter().collect(),
        };
        if fixture.raw.id != id {
            eprintln!("{id}: the OS names it {}", fixture.raw.id);
            return std::process::ExitCode::FAILURE;
        }
        let path = folder.join(format!("{id}.facts"));
        if let Err(e) = std::fs::write(&path, fixture.to_text()) {
            eprintln!("{}: {e}", path.display());
            return std::process::ExitCode::FAILURE;
        }
        // The fixture report: the fallbacks the derivation takes and the
        // ones the self-check would force (none, for a fixture KUI writes
        // as the OS does).
        let (locale, taken) = Locale::from_raw(&fixture.raw);
        let golden = |key: &str| fixture.goldens.get(key).map(String::as_str);
        let checked = samples::check(&fixture.raw, &locale, taken, &golden);
        let names = |f: Fallbacks| f.names().collect::<Vec<_>>().join(", ");
        println!(
            "{id}: {} currencies, {} goldens, {} probes, fallbacks [{}], checked [{}] -> {}",
            fixture.raw.currencies.len(),
            fixture.goldens.len(),
            fixture.probes.len(),
            names(taken),
            names(checked),
            path.display()
        );
    }
    println!("captured on {os}");
    std::process::ExitCode::SUCCESS
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("locale_capture reads macOS's formatters: macOS only");
}
