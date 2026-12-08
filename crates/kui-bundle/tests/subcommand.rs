//! The binary takes both argument shapes: cargo's, when an installed
//! `cargo-kui-bundle` runs as the `kui-bundle` subcommand (`cargo kui-bundle
//! --help` runs `cargo-kui-bundle kui-bundle --help`), and the workspace
//! alias's (`cargo run -p kui-bundle -- --help`), which has no leading word.

use std::process::{Command, Output};

fn tool(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cargo-kui-bundle"))
        .args(args)
        .output()
        .expect("run cargo-kui-bundle")
}

#[test]
fn cargo_s_subcommand_shape_and_the_alias_shape_behave_alike() {
    let alias = tool(&["--help"]);
    let subcommand = tool(&["kui-bundle", "--help"]);
    assert!(alias.status.success() && subcommand.status.success());
    assert_eq!(alias.stdout, subcommand.stdout);
    let help = String::from_utf8_lossy(&alias.stdout);
    assert!(help.starts_with("cargo kui-bundle: "), "{help}");

    // A mistake reads the same either way, and the word is dropped only
    // when it comes first.
    let alias = tool(&["--frobnicate"]);
    let subcommand = tool(&["kui-bundle", "--frobnicate"]);
    assert!(!alias.status.success() && !subcommand.status.success());
    assert_eq!(alias.stderr, subcommand.stderr);
    let late = tool(&["--help", "kui-bundle"]);
    assert!(!late.status.success());
    assert!(
        String::from_utf8_lossy(&late.stderr).contains("unexpected argument `kui-bundle`"),
        "{}",
        String::from_utf8_lossy(&late.stderr)
    );
}
