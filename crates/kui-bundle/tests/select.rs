//! Choosing the package and target, finding the executable in cargo's
//! messages, and where the bundle goes.

use std::path::{Path, PathBuf};

use kui_bundle::args::{Options, parse};
use kui_bundle::bundle::{artifact_executable, bundle_root, select};
use kui_bundle::meta::TargetKind;
use serde_json::{Value, json};

fn member(name: &str, dir: &str, targets: &[(&str, &str)]) -> Value {
    let targets: Vec<Value> = targets
        .iter()
        .map(|(name, kind)| json!({ "name": name, "kind": [kind] }))
        .collect();
    json!({ "name": name, "manifest_path": format!("{dir}/Cargo.toml"), "targets": targets })
}

/// A workspace: an app with one binary and an example, a tool crate with two
/// binaries, a library, and a second package with an example named like
/// the app's.
fn workspace() -> Value {
    json!({ "packages": [
        member("app", "/ws/app", &[("app", "bin"), ("demo", "example"), ("app", "lib")]),
        member("tools", "/ws/tools", &[("one", "bin"), ("two", "bin")]),
        member("core", "/ws/core", &[("core", "lib")]),
        member("other", "/ws/other", &[("demo", "example")]),
    ]})
}

fn options(line: &str) -> Options {
    let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
    parse(&args).expect("arguments parse")
}

fn chosen(line: &str) -> Result<(String, TargetKind, String), String> {
    let metadata = workspace();
    select(&metadata, &options(line), Path::new("/nowhere"))
        .map(|(package, kind, target)| (package["name"].as_str().unwrap().to_owned(), kind, target))
        .map_err(|e| e.to_string())
}

#[test]
fn a_named_target_finds_its_package() {
    assert_eq!(
        chosen("--bin app"),
        Ok(("app".to_owned(), TargetKind::Bin, "app".to_owned()))
    );
    assert_eq!(
        chosen("--bin two"),
        Ok(("tools".to_owned(), TargetKind::Bin, "two".to_owned()))
    );
    assert_eq!(
        chosen("-p other --example demo"),
        Ok(("other".to_owned(), TargetKind::Example, "demo".to_owned()))
    );
    // A package alone: its one binary.
    assert_eq!(
        chosen("-p app"),
        Ok(("app".to_owned(), TargetKind::Bin, "app".to_owned()))
    );
}

#[test]
fn each_ambiguity_or_absence_is_named() {
    let cases = [
        (
            "--example demo",
            "example `demo` is in packages app, other: name one with -p",
        ),
        ("--bin nope", "no package in the workspace has a bin `nope`"),
        (
            "-p nope",
            "no package `nope` in the workspace (its packages: app, tools, core, other)",
        ),
        ("-p core --bin app", "package `core` has no bin `app`"),
        (
            "-p tools",
            "package `tools` has several binaries (one, two): name one with --bin",
        ),
        (
            "-p core",
            "package `core` has no binary: name an example with --example",
        ),
        (
            "",
            "name a package with -p, or a target with --bin or --example",
        ),
    ];
    for (line, expected) in cases {
        let error = chosen(line).expect_err(line);
        assert!(error.contains(expected), "`{line}` gave `{error}`");
    }
}

/// With no `-p` and no target, the package whose folder holds the current
/// directory; and the workspace's only package when there is one.
#[test]
fn the_default_package_follows_the_current_directory() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let metadata = json!({ "packages": [
        member("here", dir.to_str().unwrap(), &[("here", "bin")]),
        member("there", "/ws/there", &[("there", "bin")]),
    ]});
    let (package, _, target) =
        select(&metadata, &options(""), &dir.join("src")).expect("the cwd's package");
    assert_eq!(
        (package["name"].as_str(), target.as_str()),
        (Some("here"), "here")
    );
    // A root package's folder holds its member's: the nearest one wins, in
    // either order.
    let crates = dir.parent().unwrap().to_str().unwrap();
    for (first, second) in [("outer", "inner"), ("inner", "outer")] {
        let folder = |name: &str| {
            if name == "outer" {
                crates.to_owned()
            } else {
                dir.to_str().unwrap().to_owned()
            }
        };
        let nested = json!({ "packages": [
            member(first, &folder(first), &[(first, "bin")]),
            member(second, &folder(second), &[(second, "bin")]),
        ]});
        let (package, _, _) =
            select(&nested, &options(""), &dir.join("src")).expect("the nearest package");
        assert_eq!(package["name"], "inner", "listed {first} first");
    }
    let alone = json!({ "packages": [member("solo", "/ws/solo", &[("solo", "bin")])] });
    let (package, _, _) = select(&alone, &options(""), Path::new("/nowhere")).expect("only one");
    assert_eq!(package["name"], "solo");
}

#[test]
fn the_executable_comes_from_the_targets_compiler_artifact() {
    let message = |reason: &str, name: &str, kind: &str, exe: Value| json!({ "reason": reason, "target": { "name": name, "kind": [kind] }, "executable": exe });
    let exe = json!("/t/debug/examples/demo");
    assert_eq!(
        artifact_executable(
            &message("compiler-artifact", "demo", "example", exe.clone()),
            TargetKind::Example,
            "demo"
        ),
        Some(PathBuf::from("/t/debug/examples/demo"))
    );
    // Another target, another kind, a library (no executable), or another
    // message: none is taken.
    for (reason, name, kind, exe) in [
        ("compiler-artifact", "other", "example", exe.clone()),
        ("compiler-artifact", "demo", "bin", exe.clone()),
        ("compiler-artifact", "demo", "example", Value::Null),
        ("build-finished", "demo", "example", exe),
    ] {
        assert_eq!(
            artifact_executable(
                &message(reason, name, kind, exe),
                TargetKind::Example,
                "demo"
            ),
            None
        );
    }
}

#[test]
fn the_bundle_goes_under_the_profiles_folder() {
    assert_eq!(
        bundle_root(Path::new("/t/release/app"), TargetKind::Bin).expect("bin"),
        Path::new("/t/release/bundle")
    );
    assert_eq!(
        bundle_root(Path::new("/t/debug/examples/demo"), TargetKind::Example).expect("example"),
        Path::new("/t/debug/bundle")
    );
    assert!(bundle_root(Path::new("/t/debug/demo"), TargetKind::Example).is_err());
}
