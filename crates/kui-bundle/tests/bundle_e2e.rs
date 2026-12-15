//! End to end on macOS: the tool builds a tiny headless crate (made under
//! `target/tmp`, outside any workspace, so `--manifest-path` is the path an
//! app outside KUI takes) and checks the bundle with macOS's own tools.
//!
//! - `a_headless_crate_bundles_signs_and_checks` runs by default on macOS:
//!   one small cargo build, `codesign` and `plutil`, a few seconds; and one
//!   `--run` of the probe in the test's own process tree (no LaunchServices
//!   launch: the tool only registers the probe and asks which app opens
//!   its scheme's links).
//! - `the_minimum_macos_is_the_binarys_own` runs by default too: the probe
//!   built at deployment targets 15.0 and 13.0, then 14.0 in the 13.0
//!   build's folder (refused as reused, `cargo clean -p`, built again), in
//!   a folder outside KUI's tree (the workspace's `.cargo/config.toml`
//!   forces 14.0 on any build run from inside it). The folder is the
//!   checkout's own.
//! - `a_record_an_earlier_run_left_is_taken_out` runs by default: two small
//!   bundles registered where the minimum-macOS test builds, their folder
//!   removed with the records kept, then the start-of-test clean-up; a few
//!   `lsregister` calls.
//! - `unregistering_a_bundle_with_no_record_is_done` runs by default: one
//!   `lsregister -u` of a path LaunchServices never saw.
//! - `the_launch_modes_work_for_a_headless_probe` is ignored: it launches a
//!   process through LaunchServices (no window: the probe never starts
//!   AppKit) and holds a display assertion with `caffeinate -d`, which no
//!   floor or timing run may do. Run it alone with
//!   `cargo test -p kui-bundle --test bundle_e2e -- --ignored`.

#![cfg(target_os = "macos")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const NAME: &str = "Bundle Probe & <Co>";
const ID: &str = "dev.kui.bundle-probe";
/// The target folders the minimum-macOS test builds into.
const MINOS_TARGETS: &[&str] = &["target-15.0", "target-13.0"];

/// Writes the probe crate into a fresh `dir`: a binary that sleeps for the
/// milliseconds its first argument names, prints a line with its other
/// arguments and `PROBE_ENV`, and exits with the code `PROBE_EXIT` names;
/// an example (whose own table names German as its language), an icon, a
/// URL scheme, a document type, the Local Network text and two pass-through
/// keys. Its version is a pre-release with build metadata. What an earlier
/// run left there goes first ([`forget`]).
fn probe_crate(dir: &Path, targets: &[&str]) {
    forget(dir, targets);
    fs::create_dir_all(dir.join("src")).expect("probe src");
    fs::create_dir_all(dir.join("examples")).expect("probe examples");
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[workspace]\n\n\
             [package]\nname = \"kui-bundle-probe\"\nversion = \"0.3.1-rc.2+probe\"\nedition = \"2024\"\n\
             publish = false\n\n\
             [package.metadata.kui.bundle]\nid = \"{ID}\"\nname = \"{NAME}\"\nicon = \"icon.png\"\n\
             url_schemes = [\"kui-bundle-probe\"]\n\
             document_types = [{{ name = \"Probe file\", content_types = [\"public.plain-text\"] }}]\n\
             local_network_usage = \"The probe & <LAN>.\"\n\n\
             [package.metadata.kui.bundle.plist]\nLSRequiresNativeExecution = true\nNSProbeLevel = 7\n\n\
             [package.metadata.kui.bundle.examples.side]\ndevelopment_region = \"de\"\n"
        ),
    )
    .expect("probe manifest");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::copy(fixtures.join("probe_main.rs"), dir.join("src/main.rs")).expect("probe main");
    fs::write(dir.join("examples/side.rs"), "fn main() {}\n").expect("probe example");
    fs::copy(fixtures.join("icon.png"), dir.join("icon.png")).expect("probe icon");
}

/// Runs the tool on the probe crate in `dir` with `args`, as the workspace's
/// alias does (no leading `kui-bundle`).
fn kui_bundle(dir: &Path, args: &[&str]) -> Output {
    kui_bundle_in(dir, args, None)
}

/// [`kui_bundle`], with the tool's `TMPDIR` set to `temp` if given.
fn kui_bundle_in(dir: &Path, args: &[&str], temp: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-kui-bundle"));
    command
        .arg("--manifest-path")
        .arg(dir.join("Cargo.toml"))
        .args(args)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .current_dir(dir);
    if let Some(temp) = temp {
        command.env("TMPDIR", temp);
    }
    command.output().expect("run kui-bundle")
}

/// What the tool's temporary-folder warning says.
const TEMPORARY: &str = "is in a temporary folder, where macOS binds no URL scheme";

/// The probe's URL scheme.
const SCHEME: &str = "kui-bundle-probe";

/// The bundle's path: the first line the tool prints on stdout (a `--run`
/// app's own output follows it).
fn bundle_path(output: &Output) -> PathBuf {
    assert!(
        output.status.success(),
        "kui-bundle failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    PathBuf::from(stdout.lines().next().expect("a path on stdout"))
}

/// The bundles in `dir`'s target folders: `target`, and each
/// `target-<name>` a test builds into, every profile's.
fn bundles_in(dir: &Path) -> Vec<PathBuf> {
    let mut apps = Vec::new();
    let Ok(folders) = fs::read_dir(dir) else {
        return apps;
    };
    for folder in folders.flatten() {
        if !folder.file_name().to_string_lossy().starts_with("target") {
            continue;
        }
        for profile in ["debug", "release"] {
            let Ok(entries) = fs::read_dir(folder.path().join(profile).join("bundle")) else {
                continue;
            };
            apps.extend(entries.flatten().map(|app| app.path()));
        }
    }
    apps.sort();
    apps
}

/// Removes what an earlier run left in `dir` (one stopped part way), its
/// bundles out of LaunchServices' database; so do the records of the
/// bundles a test makes in each of `targets` (its target folders), should
/// one outlive its bundle: a run stopped after its folder went and before
/// its `-u` ([`take_out`]). Only paths inside `dir` are touched.
fn forget(dir: &Path, targets: &[&str]) {
    // The path LaunchServices keeps, with no symbolic link in it, from the
    // folder `dir` is in: `dir` itself may be gone.
    let real = match (dir.parent().map(fs::canonicalize), dir.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => dir.to_owned(),
    };
    take_out(dir);
    assert!(!dir.exists(), "remove the old probe");
    for target in targets {
        let made = ["debug", "release"]
            .map(|profile| format!("{target}/{profile}/bundle/{NAME}.app"))
            .into_iter()
            .chain([format!("{target}/debug/bundle/side.app")]);
        for app in made {
            let _ = unregister(&real.join(app));
        }
    }
}

/// A probe folder of `kind` in the temporary folder (outside KUI's tree),
/// one per checkout: named for `workspace`, so the next run in the same
/// checkout (with the same temporary folder) finds what an earlier one
/// left, and two checkouts never share one. A checkout removed after a run
/// was stopped leaves that run's records. Two runs in one checkout at once
/// share the folder, as the tests in `CARGO_TARGET_TMPDIR` do.
fn probe_in_temp(kind: &str, workspace: &Path) -> PathBuf {
    // FNV-1a: the same name on every run and toolchain.
    let checkout = workspace
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    std::env::temp_dir().join(format!("kui-bundle-{kind}-{checkout:016x}"))
}

/// KUI's checkout, with no symbolic link in its path.
fn workspace() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

/// What `lsregister -u` says when LaunchServices finds nothing to take out
/// at `app` (`kLSApplicationNotFoundErr`). For a path with no bundle on it,
/// as [`take_out`] asks: no record holds that path (`-u` on a registered
/// bundle that is no longer on disk succeeds, and a second `-u` then says
/// this).
fn nothing_to_take_out(app: &Path) -> String {
    format!("failed to scan {}: -10814", app.display())
}

/// Takes `app` out of LaunchServices' database: `Ok(true)` when it did,
/// `Ok(false)` when LaunchServices finds nothing to take out at that path;
/// any other failure is an error. Asked once the bundle is gone
/// ([`take_out`]).
fn unregister(app: &Path) -> Result<bool, String> {
    let output = Command::new(kui_bundle::bundle::LSREGISTER)
        .arg("-u")
        .arg(app)
        .output()
        .map_err(|e| format!("lsregister -u {}: {e}", app.display()))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Ok(true)
    } else if stderr.contains(&nothing_to_take_out(app)) {
        Ok(false)
    } else {
        Err(format!("{output:?}"))
    }
}

/// Removes the probe crate in `dir` and takes the bundles it held out of
/// LaunchServices' database (the tool registers each bundle it makes,
/// `lsregister -f`), so the probe's scheme is not left claimed; each
/// bundle's answer, in [`bundles_in`]'s order.
///
/// The folder goes first. `lsregister -u` on a bundle still on disk reads
/// it first ("from spotlight"), and that read can fail (-10814) for a
/// bundle just laid out again (the debug bundle, by a run that does not
/// register it), its record left in place. On a path with no bundle, `-u`
/// takes out the path's record by itself: the path LaunchServices keeps,
/// with no symbolic link in it (`/private/var/folders`, not `/var/folders`,
/// for a probe in the temporary folder), so each is resolved first.
fn take_out(dir: &Path) -> Vec<Result<bool, String>> {
    let apps: Vec<PathBuf> = bundles_in(dir)
        .into_iter()
        .map(|app| fs::canonicalize(&app).unwrap_or(app))
        .collect();
    let _ = fs::remove_dir_all(dir);
    apps.iter().map(PathBuf::as_path).map(unregister).collect()
}

/// [`take_out`], checked: every bundle is tried before a failure is
/// reported, so one failure leaves no other bundle registered, and the
/// folder is gone. At least one record must be taken out: every test
/// leaves a bundle whose last run registered it (the release bundle,
/// `side.app`, the minimum-macOS bundle), so a tool that stops registering
/// fails here.
fn clean_up(dir: &Path) {
    let unregistered = take_out(dir);
    assert!(!dir.exists(), "{} is still there", dir.display());
    let failed: Vec<&String> = unregistered
        .iter()
        .filter_map(|r| r.as_ref().err())
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
    assert!(
        unregistered.contains(&Ok(true)),
        "no bundle under {} was registered",
        dir.display()
    );
}

/// A probe crate's folder, cleaned up ([`clean_up`]) when dropped, also
/// when a test fails part way (then without asserting: a second panic
/// would abort the test binary).
struct ProbeDir(PathBuf);

impl Drop for ProbeDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            take_out(&self.0);
        } else {
            clean_up(&self.0);
        }
    }
}

/// The CDHash the tool printed after signing, checked against the one
/// `codesign -d` reads from `app`.
fn printed_cdhash(output: &Output, app: &Path) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let printed = stderr
        .lines()
        .find_map(|line| line.strip_prefix("kui-bundle: CDHash "))
        .unwrap_or_else(|| panic!("no CDHash printed:\n{stderr}"))
        .to_owned();
    let details = tool("/usr/bin/codesign", &["-d", "-vvv"], app);
    let details = String::from_utf8_lossy(&details.stderr);
    assert!(
        details
            .lines()
            .any(|line| line == format!("CDHash={printed}")),
        "printed {printed}; codesign -d says:\n{details}"
    );
    printed
}

/// The tool printed one line for the probe's scheme after registering it:
/// "links open this bundle", or a warning naming the other app they open
/// (a copy another checkout or test registered, which LaunchServices may
/// prefer) or saying none does (a bundle in a temporary folder). Which one
/// is LaunchServices' choice, and a run elsewhere may change it at any
/// time, so the line is checked for its own sense: a named other app is
/// not this bundle. The control: the tool's question, asked for `https`,
/// names an app, so the asking works on this machine.
fn which_app_opens_the_scheme(output: &Output, app: &Path) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("kui-bundle: ") && line.contains(&format!(" {SCHEME}: ")))
        .collect();
    assert_eq!(lines.len(), 1, "one line for the scheme: {stderr}");
    let line = lines[0];
    let other = format!("kui-bundle: warning: {SCHEME}: links open ");
    if line != format!("kui-bundle: {SCHEME}: links open this bundle")
        && line != format!("kui-bundle: warning: {SCHEME}: no app opens its links")
    {
        let named = line
            .strip_prefix(&other)
            .and_then(|rest| rest.split_once(", not this bundle"))
            .map(|(named, _)| PathBuf::from(named))
            .unwrap_or_else(|| panic!("not one of the three lines: {line}"));
        assert_ne!(
            fs::canonicalize(&named).unwrap_or(named),
            fs::canonicalize(app).expect("the bundle"),
            "a warning names another app: {line}"
        );
    }
    let https = kui_bundle::bundle::apps_opening(&["https".to_owned()]).expect("asked");
    assert!(
        https[0]
            .as_deref()
            .is_some_and(|browser| browser.extension().is_some_and(|ext| ext == "app")),
        "{https:?}"
    );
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

/// Signed ad hoc, with the bundle's id; the strict check passes.
fn signed_ad_hoc_with_the_id(app: &Path) {
    let verify = tool(
        "/usr/bin/codesign",
        &["--verify", "--strict", "--verbose=2"],
        app,
    );
    assert!(
        verify.status.success(),
        "{}",
        String::from_utf8_lossy(&verify.stderr)
    );
    let details = tool("/usr/bin/codesign", &["-dv"], app);
    let details = String::from_utf8_lossy(&details.stderr);
    assert!(details.contains("Signature=adhoc"), "{details}");
    assert!(details.contains(&format!("Identifier={ID}")), "{details}");
}

/// A path LaunchServices holds no record of, as a bundle whose record is
/// already gone: `lsregister -u` fails with -10814 (the control: the case
/// is that one), and [`unregister`] takes it as done. The control fails if
/// a later macOS answers otherwise: then read `unregister` again rather
/// than loosen it.
#[test]
fn unregistering_a_bundle_with_no_record_is_done() {
    let app = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "kui-bundle-never-registered-{}.app",
        std::process::id()
    ));
    let raw = Command::new(kui_bundle::bundle::LSREGISTER)
        .arg("-u")
        .arg(&app)
        .output()
        .expect("run lsregister");
    assert!(!raw.status.success(), "{raw:?}");
    assert!(
        String::from_utf8_lossy(&raw.stderr).contains(&nothing_to_take_out(&app)),
        "{raw:?}"
    );
    assert_eq!(unregister(&app), Ok(false));
}

/// Bundles whose folder went while their records stayed (a run stopped
/// between the two) leave LaunchServices at the next run's start
/// ([`forget`]). They sit where the minimum-macOS test builds, one per
/// target folder, in the temporary folder, reached through a symbolic
/// link (`/var/folders`); each record is the resolved path's. The control
/// first: with nothing laid out, `-u` finds each kept record and takes it
/// out. The second round registers the same way and is taken to keep its
/// records too (checking would take them out). The folder's name comes
/// from the checkout's path, so another checkout gets another folder.
#[test]
fn a_record_an_earlier_run_left_is_taken_out() {
    assert_eq!(
        probe_in_temp("left", Path::new("/a")).file_name(),
        Some(std::ffi::OsStr::new("kui-bundle-left-07d66707b49cd92d"))
    );
    let workspace = workspace();
    let dir = probe_in_temp("left", &workspace);
    assert_ne!(dir, probe_in_temp("left", &workspace.join("other")));
    let leave = || {
        let _ = fs::remove_dir_all(&dir);
        let real: Vec<PathBuf> = MINOS_TARGETS
            .iter()
            .map(|target| {
                let app = dir
                    .join(target)
                    .join("debug/bundle")
                    .join(format!("{NAME}.app"));
                fs::create_dir_all(app.join("Contents/MacOS")).expect("left bundle");
                fs::write(
                    app.join("Contents/Info.plist"),
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>CFBundleIdentifier</key><string>dev.kui.bundle-probe-left</string>\
                     <key>CFBundleExecutable</key><string>left</string>\
                     <key>CFBundlePackageType</key><string>APPL</string></dict></plist>\n",
                )
                .expect("left plist");
                fs::copy("/usr/bin/true", app.join("Contents/MacOS/left"))
                    .expect("left executable");
                let registered = Command::new(kui_bundle::bundle::LSREGISTER)
                    .arg("-f")
                    .arg(&app)
                    .output()
                    .expect("run lsregister");
                assert!(registered.status.success(), "{registered:?}");
                fs::canonicalize(&app).unwrap()
            })
            .collect();
        fs::remove_dir_all(&dir).expect("remove the left folder");
        real
    };
    // Every path is asked before an assertion fails, so a failing run
    // leaves no record behind: each `-u` takes out what it finds.
    let control: Vec<_> = leave().iter().map(|app| unregister(app)).collect();
    assert_eq!(control, [Ok(true), Ok(true)], "the control");
    let left = leave();
    forget(&dir, MINOS_TARGETS);
    let kept: Vec<_> = left
        .iter()
        .filter(|app| unregister(app) != Ok(false))
        .collect();
    assert!(kept.is_empty(), "{kept:?} kept");
}

#[test]
fn a_headless_crate_bundles_signs_and_checks() {
    let probe = ProbeDir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("kui-bundle-e2e"));
    let dir = probe.0.as_path();
    probe_crate(dir, &["target"]);
    // `--check` prints the Info.plist and builds nothing: no target folder
    // yet. The bundle built next carries the same text (both at the floor).
    let checked = kui_bundle(dir, &["--check"]);
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    assert!(!dir.join("target").exists(), "--check built something");
    let first = kui_bundle(dir, &[]);
    let app = bundle_path(&first);
    assert_eq!(
        app,
        dir.join("target/debug/bundle").join(format!("{NAME}.app"))
    );
    let stderr = String::from_utf8_lossy(&first.stderr);
    assert!(
        stderr.contains("signed, checked and registered"),
        "registered: {stderr}"
    );
    // The temporary-folder warning comes exactly when the bundle is in
    // one: a checkout or target folder under /tmp or $TMPDIR puts the probe
    // there. With the tool's TMPDIR set to the probe's own folder it is,
    // and the warning must come (the control).
    let temporary = kui_bundle::bundle::in_temporary_folder(&app, &std::env::temp_dir());
    assert_eq!(stderr.contains(TEMPORARY), temporary, "{stderr}");
    let first_cdhash = printed_cdhash(&first, &app);
    // The control lays the bundle out again from the same build: the
    // checks below read its copy, the same inputs signed alike (the CDHash
    // checks compare with `first`'s).
    let in_temp = kui_bundle_in(dir, &[], Some(dir));
    assert_eq!(bundle_path(&in_temp), app);
    assert!(kui_bundle::bundle::in_temporary_folder(&app, dir));
    let warned = String::from_utf8_lossy(&in_temp.stderr);
    assert!(warned.contains(TEMPORARY), "{warned}");
    which_app_opens_the_scheme(&first, &app);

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
    // The version is a pre-release with build metadata, as `cargo metadata`
    // gives it: Apple's forms are three integers, the build sorting above
    // the release candidate before it.
    assert_eq!(plist_value(&plist, "CFBundleShortVersionString"), "0.3.1");
    assert_eq!(plist_value(&plist, "CFBundleVersion"), "0.3.130002");
    assert_eq!(plist_value(&plist, "LSMinimumSystemVersion"), "14.0");
    assert_eq!(
        String::from_utf8_lossy(&checked.stdout),
        fs::read_to_string(&plist).unwrap()
    );
    // English unless the table names another language: a German user gets
    // en_DE, English words with German marks.
    assert_eq!(plist_value(&plist, "CFBundleDevelopmentRegion"), "en");
    assert_eq!(plist_value(&plist, "CFBundleIconFile"), "AppIcon");
    assert_eq!(
        plist_value(&plist, "CFBundleURLTypes.0.CFBundleURLSchemes.0"),
        "kui-bundle-probe"
    );
    assert_eq!(
        plist_value(&plist, "CFBundleDocumentTypes.0.LSHandlerRank"),
        "Alternate"
    );
    assert_eq!(
        plist_value(&plist, "NSLocalNetworkUsageDescription"),
        "The probe & <LAN>."
    );
    assert_eq!(plist_value(&plist, "LSRequiresNativeExecution"), "true");
    assert_eq!(plist_value(&plist, "NSProbeLevel"), "7");
    let converted = tool("/usr/bin/plutil", &["-convert", "xml1", "-o", "-"], &plist);
    assert_eq!(
        String::from_utf8_lossy(&converted.stdout),
        fs::read_to_string(&plist).unwrap()
    );

    signed_ad_hoc_with_the_id(&app);

    // A second run starts from nothing: a stale file is gone. Nothing
    // changed, so it signs to the same CDHash (ad hoc signing hashes the
    // contents only).
    fs::write(contents.join("stale.txt"), "left over").unwrap();
    let second = kui_bundle(dir, &[]);
    assert_eq!(bundle_path(&second), app);
    assert!(!contents.join("stale.txt").exists());
    assert_eq!(printed_cdhash(&second, &app), first_cdhash);

    // The control: the strict check fails on a bundle changed after signing,
    // so its pass above is not vacuous.
    fs::write(&plist, fs::read_to_string(&plist).unwrap() + "\n").unwrap();
    let tampered = tool("/usr/bin/codesign", &["--verify", "--strict"], &app);
    assert!(
        !tampered.status.success(),
        "codesign accepted a changed Info.plist"
    );

    // A given `.icns` is copied as it is: bytes iconutil never writes (the
    // copy does not parse the file), with the `.png` gone, so only the copy
    // can put them in the bundle.
    let mut given = icns.clone();
    given.extend_from_slice(b"kui-bundle copy marker");
    fs::write(dir.join("icon.icns"), &given).unwrap();
    fs::remove_file(dir.join("icon.png")).unwrap();
    let manifest = dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("icon.png", "icon.icns")).unwrap();
    let changed = kui_bundle(dir, &[]);
    let app = bundle_path(&changed);
    assert_eq!(
        fs::read(app.join("Contents/Resources/AppIcon.icns")).unwrap(),
        given
    );
    // A changed resource is a changed CDHash.
    assert_ne!(printed_cdhash(&changed, &app), first_cdhash);

    run_and_sign(dir, &app);
    release_and_example(dir);

    // A metadata mistake stops the tool before it builds, naming the key.
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("url_schemes", "url_schemez")).unwrap();
    let error = kui_bundle(dir, &[]);
    assert!(!error.status.success());
    let stderr = String::from_utf8_lossy(&error.stderr);
    assert!(
        stderr
            .contains("kui-bundle-probe: [package.metadata.kui.bundle]: unknown key `url_schemez`"),
        "{stderr}"
    );
}

/// `LSMinimumSystemVersion` is the binary's own `minos`: the probe built at
/// deployment target 15.0 writes 15.0 (`vtool` reads the same `minos`, the
/// control that the build really is 15.0); built at 13.0, below KUI's
/// floor, it is refused with the fix. The probe lives outside KUI's tree
/// and the tool runs there: inside it, the workspace's config would force
/// 14.0. Each target gets its own target folder, so the second build is
/// not the first one's output. Then 14.0 in the 13.0 build's folder: cargo
/// reuses that build (nothing in the probe's graph reads the variable), so
/// the refusal names `cargo clean -p`, after which the build is at 14.0.
/// The folder's bundles, `target-15.0`'s too, leave LaunchServices at the
/// end, or when the test fails part way ([`ProbeDir`]); the folder is the
/// checkout's own ([`probe_in_temp`]), so a run stopped before that is
/// cleaned up by the next one in the checkout ([`forget`], over every
/// target folder this test builds into: checked at the end).
#[test]
fn the_minimum_macos_is_the_binarys_own() {
    let workspace = workspace();
    let probe = ProbeDir(probe_in_temp("minos", &workspace));
    let dir = &probe.0;
    probe_crate(dir, MINOS_TARGETS);
    assert!(
        !fs::canonicalize(dir).unwrap().starts_with(&workspace),
        "{} is inside KUI's tree",
        dir.display()
    );
    let in_folder = |target: &str, folder: &str| {
        Command::new(env!("CARGO_BIN_EXE_cargo-kui-bundle"))
            .arg("--manifest-path")
            .arg(dir.join("Cargo.toml"))
            .env("CARGO_TARGET_DIR", dir.join(folder))
            .env("MACOSX_DEPLOYMENT_TARGET", target)
            .current_dir(dir)
            .output()
            .expect("run kui-bundle")
    };
    let at = |target: &str| in_folder(target, &format!("target-{target}"));
    let app = bundle_path(&at("15.0"));
    assert_eq!(
        plist_value(&app.join("Contents/Info.plist"), "LSMinimumSystemVersion"),
        "15.0"
    );
    let build = tool(
        "/usr/bin/vtool",
        &["-show-build"],
        &app.join("Contents/MacOS/kui-bundle-probe"),
    );
    let build = String::from_utf8_lossy(&build.stdout);
    assert!(
        build
            .lines()
            .any(|line| line.split_whitespace().eq(["minos", "15.0"])),
        "{build}"
    );

    let refused = at("13.0");
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("is built to run on macOS 13.0 and later, below KUI's floor, 14.0")
            && stderr.contains("MACOSX_DEPLOYMENT_TARGET=14.0 or higher")
            && !stderr.contains("cargo reused"),
        "{stderr}"
    );
    assert!(
        !dir.join("target-13.0/debug/bundle").exists(),
        "a refused bundle was laid out"
    );

    let again = in_folder("14.0", "target-13.0");
    // rustc 1.96 tracks MACOSX_DEPLOYMENT_TARGET only for crates that read
    // it (objc2), so cargo reuses the probe's 13.0 build. Should a later
    // toolchain relink it, the run passes at 14.0 and the reuse case cannot
    // be shown here.
    let floor = if again.status.success() {
        bundle_path(&again)
    } else {
        let stderr = String::from_utf8_lossy(&again.stderr);
        assert!(
            stderr.contains("is built to run on macOS 13.0 and later, below KUI's floor")
                && stderr.contains("cargo reused an earlier build of it")
                && stderr.contains("`cargo clean -p kui-bundle-probe`"),
            "{stderr}"
        );
        let cleaned = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .args(["clean", "-p", "kui-bundle-probe", "--manifest-path"])
            .arg(dir.join("Cargo.toml"))
            .env("CARGO_TARGET_DIR", dir.join("target-13.0"))
            .current_dir(dir)
            .output()
            .expect("run cargo clean");
        assert!(cleaned.status.success(), "{cleaned:?}");
        bundle_path(&in_folder("14.0", "target-13.0"))
    };
    assert_eq!(
        plist_value(&floor.join("Contents/Info.plist"), "LSMinimumSystemVersion"),
        "14.0"
    );
    // Both registered bundles are found for the clean-up, the one outside
    // `target` too, and each is in a folder the next run's start covers.
    let apps = bundles_in(dir);
    for app in &apps {
        assert!(
            MINOS_TARGETS
                .iter()
                .any(|target| app.starts_with(dir.join(target))),
            "{app:?} is outside {MINOS_TARGETS:?}"
        );
    }
    for folder in ["target-15.0", "target-13.0"] {
        let bundle = Path::new(folder)
            .join("debug/bundle")
            .join(format!("{NAME}.app"));
        assert!(
            apps.iter().any(|app| app.ends_with(&bundle)),
            "{bundle:?} not in {apps:?}"
        );
    }
}

/// `--run` runs the inner executable here, its output on the tool's stdout
/// after the bundle's path, with the arguments and variables given; its
/// exit with an error is the tool's error. `--sign` reaches codesign, and
/// codesign's failure is the tool's, named.
fn run_and_sign(dir: &Path, app: &Path) {
    let ran = kui_bundle(
        dir,
        &["--run", "--env", "PROBE_ENV=x y", "--", "0", "a b", "c"],
    );
    assert_eq!(bundle_path(&ran), app);
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout).lines().nth(1),
        Some("probe ran [\"a b\", \"c\"] env=x y")
    );
    let failed = kui_bundle(dir, &["--run", "--env", "PROBE_EXIT=3"]);
    assert!(!failed.status.success());
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains("exited with an error (exit status: 3)"),
        "{stderr}"
    );

    let unsigned = kui_bundle(dir, &["--sign", "kui no such identity"]);
    assert!(!unsigned.status.success(), "signed with no identity");
    let stderr = String::from_utf8_lossy(&unsigned.stderr);
    assert!(
        stderr.contains("codesign --sign \"kui no such identity\" failed"),
        "{stderr}"
    );
}

/// The release profile's bundle goes under its own folder; an example gets
/// its own folder name and derived id, beside the binary's, none of the
/// app's URL schemes, and the language its own table names.
fn release_and_example(dir: &Path) {
    let release = bundle_path(&kui_bundle(dir, &["--release"]));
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

    let side = bundle_path(&kui_bundle(dir, &["--example", "side"]));
    assert_eq!(side, dir.join("target/debug/bundle/side.app"));
    let side_plist = side.join("Contents/Info.plist");
    assert_eq!(
        plist_value(&side_plist, "CFBundleIdentifier"),
        format!("{ID}.side")
    );
    assert_eq!(plist_value(&side_plist, "CFBundleDevelopmentRegion"), "de");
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
}

#[test]
#[ignore = "launches processes through LaunchServices and holds a display assertion; run alone"]
fn the_launch_modes_work_for_a_headless_probe() {
    let probe = ProbeDir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("kui-bundle-launch"));
    let dir = probe.0.as_path();
    probe_crate(dir, &["target"]);

    // A plain `--open --wait`: through LaunchServices, the output in the
    // given files (relative to the tool's folder), the variable and the
    // arguments passed.
    let opened = kui_bundle(
        dir,
        &[
            "--open",
            "--wait",
            "--stdout",
            "open-out.txt",
            "--stderr",
            "open-err.txt",
            "--env",
            "PROBE_ENV=opened",
            "--",
            "200",
            "x",
        ],
    );
    bundle_path(&opened);
    assert_eq!(
        fs::read_to_string(dir.join("open-out.txt")).expect("the app's stdout"),
        "probe ran [\"x\"] env=opened\n"
    );

    // The proof launch, spelled out; `--launch` is the same three flags.
    // The probe runs 3 s; a reading every second sees it several times.
    let output = kui_bundle(
        dir,
        &[
            "--open",
            "--wait",
            "--record-assertions",
            "--record-every",
            "1",
            "--env",
            "PROBE_ENV=secret",
            "--",
            "3000",
        ],
    );
    let app = bundle_path(&output);
    let root = app.parent().unwrap();
    let record = fs::read_to_string(root.join(format!("{NAME}.launch.txt"))).expect("the record");
    // The record names the code it judged: the running pid's CDHash, the
    // one the tool signed.
    let cdhash = printed_cdhash(&output, &app);
    let signed = format!("signed: CDHash {cdhash}\n");
    let launched = format!(
        "launched: CDHash {cdhash} (codesign -d and --verify on the app's pid after reading 1), \
         the same as signed\n"
    );
    for line in [
        "no role pin",
        "caffeinate -d -w",
        "app environment set: [\"PROBE_ENV\"] (values not recorded)",
        "control (PreventUserIdleDisplaySleep owned by caffeinate's pid) seen; assertions owned \
         by or made for the app's pid: none; app still running after it: yes, priority ",
        "the app's priority, `ps -o pri,nice`, is read after each reading",
        signed.as_str(),
        launched.as_str(),
        "verdict: PASS",
    ] {
        assert!(
            record.contains(line),
            "the record lacks `{line}`:\n{record}"
        );
    }
    assert!(
        !record.contains("secret"),
        "a variable's value was recorded"
    );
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
    assert_eq!(stdout, "probe ran [] env=secret\n");
    // Kept for the evidence folder; the next run replaces it.
    let evidence = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kui-bundle-launch-record.txt");
    fs::write(evidence, &record).unwrap();

    // `--launch` alone: one reading (`--record-every 0`), still a pass.
    let once = kui_bundle(dir, &["--launch", "--record-every", "0", "--", "1500"]);
    bundle_path(&once);
    let record = fs::read_to_string(root.join(format!("{NAME}.launch.txt"))).expect("the record");
    assert!(record.contains("readings: 1 (the first only)"), "{record}");
    assert!(record.contains("verdict: PASS"), "{record}");
}
