//! kui-bundle: builds a KUI program through cargo and packages it as an
//! ad hoc signed macOS `.app` for development and tests (roadmap 1.11b,
//! extending F-559). Run it as `cargo kui-bundle`: inside KUI's workspace
//! through the workspace's alias, anywhere else once installed
//! (`cargo install --path crates/kui-bundle` puts `cargo-kui-bundle` where
//! cargo finds subcommands). The crate's README has the metadata keys and
//! the signing recipe.
//!
//! - [`meta`] reads the bundle facts from `[package.metadata.kui.bundle]`.
//! - [`template`] writes the Info.plist through [`plist`]'s XML writer.
//! - [`bundle`] builds the target and lays out, signs and checks the bundle.
//! - [`launch`] launches the bundle: `--open`, `--run`, and F-559's proof
//!   record (`--open --wait --record-assertions`, or `--launch`).
//! - [`macho`] reads the lowest macOS a built binary runs on (its
//!   `minos`), which the bundle's `LSMinimumSystemVersion` is taken from.
//! - [`signature`] reads a signature's CDHash (printed after signing, and
//!   in the proof record).
//! - [`version`] maps the package's SemVer version to the Info.plist's two
//!   version keys, which Apple reads as up to three integers.
//!
//! Release signing, notarization and updates stay with the app (ruling 4,
//! 2026-12-07); the hardened runtime and entitlements come in roadmap 2.15.

#![forbid(unsafe_code)]

pub mod args;
pub mod bundle;
mod error;
pub mod launch;
pub mod macho;
pub mod meta;
pub mod plist;
pub mod signature;
pub mod template;
pub mod version;

pub use error::Error;

/// Runs the tool on `args`, the arguments after the program's name.
///
/// The bundle's path is printed on stdout once it is signed, checked and
/// registered with LaunchServices, before any launch (a `--run` app's own
/// output follows it); progress goes to stderr, with a warning when the
/// bundle is in a temporary folder ([`bundle::in_temporary_folder`]), and
/// a line for each URL scheme saying which app its links open, a warning
/// when that is another copy or none ([`bundle::scheme_lines`]).
pub fn run(args: &[String]) -> Result<(), Error> {
    let options = args::parse(args)?;
    if options.help {
        println!("{}", args::USAGE);
        return Ok(());
    }
    if options.check {
        // Nothing is built, so no macOS tool runs: this works anywhere.
        let facts = bundle::facts(&options)?;
        eprintln!(
            "kui-bundle: {} ({}): the Info.plist its metadata resolves to; nothing built \
             (LSMinimumSystemVersion is KUI's floor here: a build writes its binary's own \
             minimum when that is higher, and refuses a binary built below the floor: set \
             MACOSX_DEPLOYMENT_TARGET)",
            facts.name, facts.id
        );
        print!("{}", template::info_plist(&facts));
        return Ok(());
    }
    if !cfg!(target_os = "macos") {
        return Err(Error::Usage(
            "kui-bundle makes macOS bundles, with macOS's own tools: run it on macOS".to_owned(),
        ));
    }
    let built = bundle::bundle(&options)?;
    eprintln!(
        "kui-bundle: {} ({}) signed, checked and registered",
        built.app.display(),
        built.facts.id
    );
    if bundle::in_temporary_folder(&built.app, &std::env::temp_dir()) {
        eprintln!(
            "kui-bundle: warning: {} is in a temporary folder, where macOS binds no URL scheme \
             to an app even once registered: its links will not open it. Build it elsewhere \
             (CARGO_TARGET_DIR, or the target-dir in a cargo config).",
            built.app.display()
        );
    }
    println!("{}", built.app.display());
    // The hash the signature names the code by: an unchanged build signs to
    // the same one, so equal hashes say two runs made the same code.
    let cdhash = signature::cdhash_of_path(&built.app)?;
    eprintln!("kui-bundle: CDHash {cdhash}");
    // Which app a link that names none opens: this bundle, or a copy
    // another checkout registered (the bundle works either way). Asked
    // after the path is out, for the scripts that wait for it.
    let schemes = &built.facts.url_schemes;
    match bundle::apps_opening(schemes) {
        Ok(opening) => {
            for line in bundle::scheme_lines(&built.app, schemes, &opening) {
                eprintln!("{line}");
            }
        }
        Err(error) => {
            eprintln!("kui-bundle: which app opens the bundle's links is unknown: {error}")
        }
    }
    let (env, app_args) = (&options.env, &options.app_args);
    match &options.launch {
        args::Launch::None => {}
        args::Launch::Open(how) => {
            if let Some(every) = how.record {
                let record = launch::prove(&built, &cdhash, how, every, env, app_args)?;
                eprintln!("kui-bundle: launch proof passed: {}", record.display());
            } else {
                launch::open(&built, how, env, app_args)?;
            }
        }
        args::Launch::Run => launch::run(&built, env, app_args)?,
    }
    Ok(())
}

/// A process of a test's own: this test binary, or a copy of it, running
/// only [`test_process::sleeps_when_asked`], which sleeps the time given.
/// No other program on the machine runs from that path, so a test that
/// finds processes by their path finds this one alone.
#[cfg(test)]
mod test_process {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    /// The variable that holds the time to sleep, in milliseconds.
    const SLEEP_MS: &str = "KUI_BUNDLE_TEST_SLEEP_MS";

    /// A command that runs `program` (this test binary or a copy of it)
    /// for about `ms` milliseconds.
    pub fn sleeper(program: &Path, ms: u64) -> Command {
        let mut command = Command::new(program);
        command
            .args([
                "test_process::sleeps_when_asked",
                "--exact",
                "--test-threads=1",
                "--quiet",
            ])
            .env(SLEEP_MS, ms.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Sleeps when [`sleeper`] started this process; otherwise returns at
    /// once.
    #[test]
    fn sleeps_when_asked() {
        if let Some(ms) = std::env::var(SLEEP_MS).ok().and_then(|ms| ms.parse().ok()) {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
}
