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
//! - [`signature`] reads a signature's CDHash (printed after signing, and
//!   in the proof record).
//!
//! Release signing, notarization and updates stay with the app (ruling 4,
//! 2026-12-07); the hardened runtime and entitlements come in roadmap 2.15.

#![forbid(unsafe_code)]

pub mod args;
pub mod bundle;
mod error;
pub mod launch;
pub mod meta;
pub mod plist;
pub mod signature;
pub mod template;

pub use error::Error;

/// Runs the tool on `args`, the arguments after the program's name.
///
/// The bundle's path is printed on stdout once it is signed, checked and
/// registered with LaunchServices, before any launch (a `--run` app's own
/// output follows it); progress goes to stderr, with a warning when the
/// bundle is in a temporary folder ([`bundle::in_temporary_folder`]).
pub fn run(args: &[String]) -> Result<(), Error> {
    let options = args::parse(args)?;
    if options.help {
        println!("{}", args::USAGE);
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
    let cdhash = signature::cdhash(&built.app)?;
    eprintln!("kui-bundle: CDHash {cdhash}");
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
