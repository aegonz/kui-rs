//! End to end on macOS: the tool builds a tiny headless crate (made under
//! `target/tmp`, outside any workspace, so `--manifest-path` is the path an
//! app outside KUI takes) and checks the bundle with macOS's own tools.
//!
//! - `a_headless_crate_bundles_signs_and_checks` runs by default on macOS:
//!   one small cargo build, `codesign` and `plutil`, a few seconds.
//! - `the_launch_proof_passes_for_a_headless_probe` is ignored: it launches
//!   a process through LaunchServices (no window: the probe never starts
//!   AppKit) and holds a display assertion with `caffeinate -d`, which no
//!   floor or timing run may do. Run it alone with
//!   `cargo test -p kui-bundle --test bundle_e2e -- --ignored`.

#![cfg(target_os = "macos")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const NAME: &str = "Bundle Probe & <Co>";
const ID: &str = "dev.kui.bundle-probe";

/// Writes the probe crate into a fresh `dir`: a binary that sleeps for the
/// milliseconds its first argument names and prints a line, an example, an
/// icon, a URL scheme and a document type.
fn probe_crate(dir: &Path) {
    if dir.exists() {
        fs::remove_dir_all(dir).expect("remove the old probe");
    }
    fs::create_dir_all(dir.join("src")).expect("probe src");
    fs::create_dir_all(dir.join("examples")).expect("probe examples");
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[workspace]\n\n\
             [package]\nname = \"kui-bundle-probe\"\nversion = \"0.3.1\"\nedition = \"2024\"\n\
             publish = false\n\n\
             [package.metadata.kui.bundle]\nid = \"{ID}\"\nname = \"{NAME}\"\nicon = \"icon.png\"\n\
             url_schemes = [\"kui-bundle-probe\"]\n\
             document_types = [{{ name = \"Probe file\", content_types = [\"public.plain-text\"] }}]\n"
        ),
    )
    .expect("probe manifest");
    fs::write(
        dir.join("src/main.rs"),
        "fn main() {\n    let ms = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(0);\n    \
         std::thread::sleep(std::time::Duration::from_millis(ms));\n    println!(\"probe ran\");\n}\n",
    )
    .expect("probe main");
    fs::write(dir.join("examples/side.rs"), "fn main() {}\n").expect("probe example");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png"),
        dir.join("icon.png"),
    )
    .expect("probe icon");
}

/// Runs the tool on the probe crate in `dir` with `args`.
fn kui_bundle(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kui-bundle"))
        .arg("--manifest-path")
        .arg(dir.join("Cargo.toml"))
        .args(args)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .current_dir(dir)
        .output()
        .expect("run kui-bundle")
}

/// The bundle's path: the last line the tool prints on stdout.
fn bundle_path(output: &Output) -> PathBuf {
    assert!(
        output.status.success(),
        "kui-bundle failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    PathBuf::from(stdout.lines().last().expect("a path on stdout"))
}

fn tool(program: &str, args: &[&str], path: &Path) -> Output {
    Command::new(program)
        .args(args)
        .arg(path)
        .output()
        .expect("run a macOS tool")
}

fn plist_value(plist: &Path, key: &str) -> String {
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(plist)
        .output()
        .expect("plutil -extract");
    assert!(output.status.success(), "no {key} in {}", plist.display());
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn a_headless_crate_bundles_signs_and_checks() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kui-bundle-e2e");
    probe_crate(&dir);
    let app = bundle_path(&kui_bundle(&dir, &[]));
    assert_eq!(
        app,
        dir.join("target/debug/bundle").join(format!("{NAME}.app"))
    );

    let contents = app.join("Contents");
    let plist = contents.join("Info.plist");
    assert!(contents.join("MacOS/kui-bundle-probe").is_file());
    assert_eq!(
        fs::read_to_string(contents.join("PkgInfo")).unwrap(),
        "APPL????"
    );
    let icns = fs::read(contents.join("Resources/AppIcon.icns")).expect("the icon");
    assert_eq!(&icns[..4], b"icns", "iconutil wrote an .icns");

    // plutil accepts the file, reads every value back unescaped, and writes
    // the same text when it converts it: the writer's form is plutil's own.
    assert!(tool("/usr/bin/plutil", &["-lint"], &plist).status.success());
    assert_eq!(plist_value(&plist, "CFBundleIdentifier"), ID);
    assert_eq!(plist_value(&plist, "CFBundleName"), NAME);
    assert_eq!(plist_value(&plist, "CFBundleShortVersionString"), "0.3.1");
    assert_eq!(plist_value(&plist, "LSMinimumSystemVersion"), "14.0");
    assert_eq!(plist_value(&plist, "CFBundleIconFile"), "AppIcon");
    assert_eq!(
        plist_value(&plist, "CFBundleURLTypes.0.CFBundleURLSchemes.0"),
        "kui-bundle-probe"
    );
    assert_eq!(
        plist_value(&plist, "CFBundleDocumentTypes.0.LSHandlerRank"),
        "Alternate"
    );
    let converted = tool("/usr/bin/plutil", &["-convert", "xml1", "-o", "-"], &plist);
    assert_eq!(
        String::from_utf8_lossy(&converted.stdout),
        fs::read_to_string(&plist).unwrap()
    );

    // Signed ad hoc, with the bundle's id; the strict check passes.
    let verify = tool(
        "/usr/bin/codesign",
        &["--verify", "--strict", "--verbose=2"],
        &app,
    );
    assert!(
        verify.status.success(),
        "{}",
        String::from_utf8_lossy(&verify.stderr)
    );
    let details = tool("/usr/bin/codesign", &["-dv"], &app);
    let details = String::from_utf8_lossy(&details.stderr);
    assert!(details.contains("Signature=adhoc"), "{details}");
    assert!(details.contains(&format!("Identifier={ID}")), "{details}");

    // A second run starts from nothing: a stale file is gone.
    fs::write(contents.join("stale.txt"), "left over").unwrap();
    assert_eq!(bundle_path(&kui_bundle(&dir, &[])), app);
    assert!(!contents.join("stale.txt").exists());

    // The control: the strict check fails on a bundle changed after signing,
    // so its pass above is not vacuous.
    fs::write(&plist, fs::read_to_string(&plist).unwrap() + "\n").unwrap();
    let tampered = tool("/usr/bin/codesign", &["--verify", "--strict"], &app);
    assert!(
        !tampered.status.success(),
        "codesign accepted a changed Info.plist"
    );

    // A given `.icns` is copied as it is (the one iconutil just made serves).
    let icns_path = dir.join("icon.icns");
    fs::write(&icns_path, &icns).unwrap();
    let manifest = dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("icon.png", "icon.icns")).unwrap();
    let app = bundle_path(&kui_bundle(&dir, &[]));
    assert_eq!(
        fs::read(app.join("Contents/Resources/AppIcon.icns")).unwrap(),
        icns
    );

    // The release profile: the bundle goes under its own folder.
    let release = bundle_path(&kui_bundle(&dir, &["--release"]));
    assert_eq!(
        release,
        dir.join("target/release/bundle")
            .join(format!("{NAME}.app"))
    );
    assert!(
        tool("/usr/bin/codesign", &["--verify", "--strict"], &release)
            .status
            .success()
    );

    // An example: its own folder name and derived id, beside the binary's.
    let side = bundle_path(&kui_bundle(&dir, &["--example", "side"]));
    assert_eq!(side, dir.join("target/debug/bundle/side.app"));
    let side_plist = side.join("Contents/Info.plist");
    assert_eq!(
        plist_value(&side_plist, "CFBundleIdentifier"),
        format!("{ID}.side")
    );
    assert!(
        !Command::new("/usr/bin/plutil")
            .args(["-extract", "CFBundleURLTypes", "raw", "-o", "-"])
            .arg(&side_plist)
            .output()
            .unwrap()
            .status
            .success(),
        "an example claims none of the app's URL schemes"
    );

    // A metadata mistake stops the tool before it builds, naming the key.
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("url_schemes", "url_schemez")).unwrap();
    let error = kui_bundle(&dir, &[]);
    assert!(!error.status.success());
    let stderr = String::from_utf8_lossy(&error.stderr);
    assert!(
        stderr
            .contains("kui-bundle-probe: [package.metadata.kui.bundle]: unknown key `url_schemez`"),
        "{stderr}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "launches a process through LaunchServices and holds a display assertion; run alone"]
fn the_launch_proof_passes_for_a_headless_probe() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kui-bundle-launch");
    probe_crate(&dir);
    // The probe runs 3 s; a reading every second sees it several times.
    let output = kui_bundle(&dir, &["--launch", "--launch-every", "1", "--", "3000"]);
    let app = bundle_path(&output);
    let root = app.parent().unwrap();
    let record = fs::read_to_string(root.join(format!("{NAME}.launch.txt"))).expect("the record");
    for line in [
        "no role pin",
        "caffeinate -d -w",
        "control (PreventUserIdleDisplaySleep owned by caffeinate's pid) seen; assertions owned \
         by or made for the app's pid: none; app still running after it: yes",
        "verdict: PASS",
    ] {
        assert!(
            record.contains(line),
            "the record lacks `{line}`:\n{record}"
        );
    }
    let readings = record
        .lines()
        .find_map(|l| l.strip_prefix("readings: "))
        .and_then(|l| l.split_whitespace().next())
        .and_then(|n| n.parse::<usize>().ok())
        .expect("a readings line");
    assert!(
        readings >= 2,
        "{readings} reading(s) over a 3 s run:\n{record}"
    );
    assert!(
        !record.contains("NOT SEEN"),
        "every reading saw the control:\n{record}"
    );
    let stdout = fs::read_to_string(root.join(format!("{NAME}.stdout.txt"))).expect("stdout");
    assert_eq!(stdout, "probe ran\n");
    // Kept for the evidence folder; the next run replaces it.
    let evidence = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kui-bundle-launch-record.txt");
    fs::write(evidence, record).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}
