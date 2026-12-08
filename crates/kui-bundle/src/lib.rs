//! kui-bundle: builds a KUI program through cargo and packages it as an
//! ad hoc signed macOS `.app` for development and tests (roadmap 1.11b,
//! extending F-559). Run it as `cargo kui-bundle` inside KUI's workspace;
//! the crate's README has the metadata keys and the signing recipe.
//!
//! - [`meta`] reads the bundle facts from `[package.metadata.kui.bundle]`.
//! - [`template`] writes the Info.plist through [`plist`]'s XML writer.
//! - [`bundle`] builds the target and lays out, signs and checks the bundle.
//! - [`launch`] is the proof launch (`--launch`).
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
pub mod template;

pub use error::Error;

/// Runs the tool on `args`, the arguments after the program's name. The
/// bundle's path is printed last on stdout; progress goes to stderr.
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
        "kui-bundle: {} ({}) signed and checked",
        built.app.display(),
        built.facts.id
    );
    if options.launch {
        let record = launch::launch(&built, &options.launch_args, options.launch_every)?;
        eprintln!("kui-bundle: launch proof passed: {}", record.display());
    }
    println!("{}", built.app.display());
    Ok(())
}
