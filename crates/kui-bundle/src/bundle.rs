//! Choosing the program, building it through cargo, and laying out, signing
//! and checking its bundle.

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::Error;
use crate::args::Options;
use crate::macho;
use crate::meta::{self, Facts, TargetKind};
use crate::template::{self, FLOOR};

/// macOS's own tools, by absolute path so `PATH` cannot swap one.
pub const CODESIGN: &str = "/usr/bin/codesign";
pub const PLUTIL: &str = "/usr/bin/plutil";
/// LaunchServices' registration tool.
pub const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/\
                              LaunchServices.framework/Support/lsregister";
/// The script runner that asks LaunchServices which app opens a scheme's
/// links ([`apps_opening`]).
pub const OSASCRIPT: &str = "/usr/bin/osascript";
const SIPS: &str = "/usr/bin/sips";
const ICONUTIL: &str = "/usr/bin/iconutil";

/// The icon set `iconutil` turns into an `.icns`: each size in points, at
/// 1x and 2x.
const ICON_SIZES: [u32; 5] = [16, 32, 128, 256, 512];

/// A bundle laid out, signed and checked.
#[derive(Debug, Clone)]
pub struct Built {
    /// The `.app` folder.
    pub app: PathBuf,
    /// The facts its Info.plist was written from.
    pub facts: Facts,
}

impl Built {
    /// The executable inside the bundle.
    pub fn executable(&self) -> PathBuf {
        self.app
            .join("Contents")
            .join("MacOS")
            .join(&self.facts.executable)
    }
}

/// Builds the program `options` names and makes its bundle.
pub fn bundle(options: &Options) -> Result<Built, Error> {
    let metadata = cargo_metadata(options)?;
    let cwd = std::env::current_dir().map_err(|e| Error::io("reading the current directory", e))?;
    let (package, kind, target) = select(&metadata, options, &cwd)?;
    let mut facts = meta::resolve(package, kind, &target)?;
    let package_name = package["name"].as_str().unwrap_or_default();
    let (executable, reused) = build(options, package_name, kind, &target)?;
    facts.minimum_macos = minimum_macos(&executable, reused, package_name)?;
    let root = bundle_root(&executable, kind)?;
    let app = root.join(format!("{}.app", facts.name));
    lay_out(&app, &executable, &facts)?;
    sign(&app, &options.sign)?;
    verify(&app)?;
    register(&app)?;
    Ok(Built { app, facts })
}

/// The facts of the program `options` names, from the metadata alone
/// (`--check`): nothing is built. Its `LSMinimumSystemVersion` is KUI's
/// floor; [`bundle`] writes the built binary's own.
pub fn facts(options: &Options) -> Result<Facts, Error> {
    let metadata = cargo_metadata(options)?;
    let cwd = std::env::current_dir().map_err(|e| Error::io("reading the current directory", e))?;
    let (package, kind, target) = select(&metadata, options, &cwd)?;
    meta::resolve(package, kind, &target)
}

/// The bundle's `LSMinimumSystemVersion`: the built binary's own `minos`,
/// so the plist never admits a macOS the loader refuses. One below KUI's
/// floor is refused: KUI's code assumes the floor's APIs. `reused` is
/// cargo's `fresh` flag for the executable (`package` names the fix then).
fn minimum_macos(executable: &Path, reused: bool, package: &str) -> Result<String, Error> {
    let minos = macho::minimum_macos(executable)?;
    if minos < FLOOR {
        return Err(Error::Binary(below_floor(
            executable, minos, reused, package,
        )));
    }
    Ok(minos.to_string())
}

/// The refusal of a binary built below KUI's floor. When cargo reused an
/// earlier build, the deployment target alone may not relink it (rustc
/// does not track the variable; only a dependency that reads it, such as
/// objc2, makes cargo rebuild), so the fix names `cargo clean -p` too.
fn below_floor(
    executable: &Path,
    minos: macho::MacosVersion,
    reused: bool,
    package: &str,
) -> String {
    let reuse = if reused {
        format!(
            "; cargo reused an earlier build of it, which the deployment target alone may not \
             relink: run `cargo clean -p {package}` (with the same manifest and target folder) \
             first"
        )
    } else {
        String::new()
    };
    format!(
        "{} is built to run on macOS {minos} and later, below KUI's floor, {FLOOR}: build it \
         with MACOSX_DEPLOYMENT_TARGET={FLOOR} or higher (KUI's workspace sets it in \
         .cargo/config.toml){reuse}",
        executable.display()
    )
}

/// The cargo the tool runs: `$CARGO` (cargo sets it for the programs it
/// runs), else `cargo` from `PATH`.
fn cargo() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo")))
}

/// Runs `command` to the end; a failure carries its status and output.
fn run(what: &str, command: &mut Command) -> Result<Output, Error> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::io(format!("starting {what}"), e))?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(Error::Tool {
            what: what.to_owned(),
            detail: format!(
                "{}\n{}{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .trim_end()
            .to_owned(),
        })
    }
}

fn cargo_metadata(options: &Options) -> Result<Value, Error> {
    let mut command = cargo();
    command.args(["metadata", "--format-version", "1", "--no-deps"]);
    if let Some(path) = &options.manifest_path {
        command.arg("--manifest-path").arg(path);
    }
    if options.locked {
        command.arg("--locked");
    }
    let output = run("cargo metadata", &mut command)?;
    serde_json::from_slice(&output.stdout).map_err(|e| Error::Tool {
        what: "reading cargo metadata".to_owned(),
        detail: e.to_string(),
    })
}

fn name_of(package: &Value) -> &str {
    package["name"].as_str().unwrap_or_default()
}

/// The package and target to bundle. With `--no-deps`, `cargo metadata`
/// lists the workspace's members alone.
///
/// - The package: `-p`; else the one holding the named target; else the
///   one whose manifest `--manifest-path` names, or whose folder holds the
///   current directory; else the workspace's only package.
/// - The target: `--bin`/`--example`; else the package's one binary.
pub fn select<'a>(
    metadata: &'a Value,
    options: &Options,
    cwd: &Path,
) -> Result<(&'a Value, TargetKind, String), Error> {
    let packages: Vec<&Value> = metadata["packages"]
        .as_array()
        .map(|all| all.iter().collect())
        .unwrap_or_default();
    let names = || {
        packages
            .iter()
            .map(|p| name_of(p))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let package = match &options.package {
        Some(wanted) => {
            let found = packages.iter().find(|p| name_of(p) == wanted);
            Some(*found.ok_or_else(|| {
                Error::Target(format!(
                    "no package `{wanted}` in the workspace (its packages: {})",
                    names()
                ))
            })?)
        }
        None => None,
    };
    if let Some((kind, target)) = &options.target {
        let kind_name = kind.cargo_kind();
        let package = if let Some(package) = package {
            if !meta::targets(package, *kind).contains(target) {
                return Err(Error::Target(format!(
                    "package `{}` has no {kind_name} `{target}` (its {kind_name}s: {})",
                    name_of(package),
                    meta::targets(package, *kind).join(", ")
                )));
            }
            package
        } else {
            let holders: Vec<&Value> = packages
                .iter()
                .copied()
                .filter(|p| meta::targets(p, *kind).contains(target))
                .collect();
            match holders.as_slice() {
                [one] => *one,
                [] => {
                    return Err(Error::Target(format!(
                        "no package in the workspace has a {kind_name} `{target}`"
                    )));
                }
                several => {
                    let held: Vec<&str> = several.iter().map(|p| name_of(p)).collect();
                    return Err(Error::Target(format!(
                        "{kind_name} `{target}` is in packages {}: name one with -p",
                        held.join(", ")
                    )));
                }
            }
        };
        return Ok((package, *kind, target.clone()));
    }
    let package = match package {
        Some(package) => package,
        None => default_package(&packages, options, cwd).ok_or_else(|| {
            Error::Target(format!(
                "name a package with -p, or a target with --bin or --example (packages: {})",
                names()
            ))
        })?,
    };
    let bins = meta::targets(package, TargetKind::Bin);
    match bins.as_slice() {
        [one] => Ok((package, TargetKind::Bin, one.clone())),
        [] => Err(Error::Target(format!(
            "package `{}` has no binary: name an example with --example",
            name_of(package)
        ))),
        several => Err(Error::Target(format!(
            "package `{}` has several binaries ({}): name one with --bin",
            name_of(package),
            several.join(", ")
        ))),
    }
}

fn default_package<'a>(packages: &[&'a Value], options: &Options, cwd: &Path) -> Option<&'a Value> {
    let manifest_dir = |p: &Value| {
        p["manifest_path"]
            .as_str()
            .and_then(|m| Path::new(m).parent())
            .map(Path::to_path_buf)
    };
    if let Some(path) = &options.manifest_path {
        let wanted = fs::canonicalize(path).ok()?;
        if let Some(found) = packages.iter().find(|p| {
            p["manifest_path"]
                .as_str()
                .and_then(|m| fs::canonicalize(m).ok())
                .is_some_and(|m| m == wanted)
        }) {
            return Some(*found);
        }
    } else if let Ok(cwd) = fs::canonicalize(cwd) {
        // The nearest package folder, as cargo picks the nearest manifest:
        // a root package's folder also holds its members' folders.
        let nearest = packages
            .iter()
            .filter_map(|p| {
                let dir = fs::canonicalize(manifest_dir(p)?).ok()?;
                cwd.starts_with(&dir)
                    .then(|| (dir.components().count(), *p))
            })
            .max_by_key(|(depth, _)| *depth);
        if let Some((_, found)) = nearest {
            return Some(found);
        }
    }
    match packages {
        [one] => Some(*one),
        _ => None,
    }
}

/// Builds the target and returns the executable's path, read from cargo's
/// `compiler-artifact` message, and whether cargo reused it (the message's
/// `fresh`). Cargo's diagnostics go to the terminal.
fn build(
    options: &Options,
    package: &str,
    kind: TargetKind,
    target: &str,
) -> Result<(PathBuf, bool), Error> {
    let mut command = cargo();
    command.arg("build");
    if let Some(path) = &options.manifest_path {
        command.arg("--manifest-path").arg(path);
    }
    command
        .args(["-p", package, kind.flag(), target])
        .args(options.profile.cargo_args());
    if let Some(features) = &options.features {
        command.args(["--features", features]);
    }
    if options.locked {
        command.arg("--locked");
    }
    command
        .arg("--message-format=json-render-diagnostics")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = command
        .spawn()
        .map_err(|e| Error::io("starting cargo build", e))?;
    let mut executable = None;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            let line = match line {
                Ok(line) => line,
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::io("reading cargo build's messages", e));
                }
            };
            if let Ok(message) = serde_json::from_str::<Value>(&line)
                && let Some(path) = artifact_executable(&message, kind, target)
            {
                executable = Some((path, message["fresh"].as_bool().unwrap_or(false)));
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| Error::io("waiting for cargo build", e))?;
    if !status.success() {
        return Err(Error::Tool {
            what: "cargo build".to_owned(),
            detail: format!("{status} (its messages are above)"),
        });
    }
    executable.ok_or_else(|| Error::Tool {
        what: "cargo build".to_owned(),
        detail: format!(
            "cargo named no executable for {} `{target}`",
            kind.cargo_kind()
        ),
    })
}

/// The executable a `compiler-artifact` message names, when the message is
/// for `target` of kind `kind`.
pub fn artifact_executable(message: &Value, kind: TargetKind, target: &str) -> Option<PathBuf> {
    let for_target = message["reason"] == "compiler-artifact"
        && message["target"]["name"] == target
        && message["target"]["kind"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|k| k == kind.cargo_kind()));
    if !for_target {
        return None;
    }
    message["executable"].as_str().map(PathBuf::from)
}

/// `<target-dir>/<profile>/bundle`: a binary is built into
/// `<target-dir>/<profile>/`, an example into `<target-dir>/<profile>/examples/`.
pub fn bundle_root(executable: &Path, kind: TargetKind) -> Result<PathBuf, Error> {
    let parent = executable.parent();
    let profile_dir = match kind {
        TargetKind::Bin => parent,
        TargetKind::Example => parent
            .filter(|dir| dir.file_name().is_some_and(|name| name == "examples"))
            .and_then(Path::parent),
    };
    profile_dir
        .map(|dir| dir.join("bundle"))
        .ok_or_else(|| Error::Tool {
            what: "cargo build".to_owned(),
            detail: format!(
                "the executable {} is not where cargo puts a {}",
                executable.display(),
                kind.cargo_kind()
            ),
        })
}

/// Writes the bundle from nothing: a stale file from an earlier layout
/// never survives into a new one.
fn lay_out(app: &Path, executable: &Path, facts: &Facts) -> Result<(), Error> {
    if app.exists() {
        fs::remove_dir_all(app).map_err(|e| Error::io(format!("removing {}", app.display()), e))?;
    }
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    fs::create_dir_all(&macos)
        .map_err(|e| Error::io(format!("creating {}", macos.display()), e))?;
    // A copy, never a link: codesign rewrites the file it signs.
    let inside = macos.join(&facts.executable);
    fs::copy(executable, &inside).map_err(|e| {
        Error::io(
            format!("copying {} to {}", executable.display(), inside.display()),
            e,
        )
    })?;
    write(&contents.join("Info.plist"), &template::info_plist(facts))?;
    write(&contents.join("PkgInfo"), template::PKG_INFO)?;
    if let Some(icon) = &facts.icon {
        let resources = contents.join("Resources");
        fs::create_dir_all(&resources)
            .map_err(|e| Error::io(format!("creating {}", resources.display()), e))?;
        let icns = resources.join(format!("{}.icns", template::ICON_NAME));
        write_icon(icon, &icns, app)?;
    }
    Ok(())
}

fn write(path: &Path, text: &str) -> Result<(), Error> {
    fs::write(path, text).map_err(|e| Error::io(format!("writing {}", path.display()), e))
}

/// Copies an `.icns`, or makes one from a `.png` with `sips` (each size of
/// the icon set) and `iconutil`, in a scratch icon set beside the bundle.
fn write_icon(icon: &Path, icns: &Path, app: &Path) -> Result<(), Error> {
    let is_icns = icon
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("icns"));
    if is_icns {
        fs::copy(icon, icns).map_err(|e| Error::io(format!("copying {}", icon.display()), e))?;
        return Ok(());
    }
    let iconset = app.with_extension("iconset");
    if iconset.exists() {
        fs::remove_dir_all(&iconset)
            .map_err(|e| Error::io(format!("removing {}", iconset.display()), e))?;
    }
    fs::create_dir_all(&iconset)
        .map_err(|e| Error::io(format!("creating {}", iconset.display()), e))?;
    for size in ICON_SIZES {
        for scale in [1, 2] {
            let pixels = (size * scale).to_string();
            let suffix = if scale == 2 { "@2x" } else { "" };
            let file = iconset.join(format!("icon_{size}x{size}{suffix}.png"));
            run(
                "sips (resizing the icon)",
                Command::new(SIPS)
                    .args(["-s", "format", "png", "-z", &pixels, &pixels])
                    .arg(icon)
                    .arg("--out")
                    .arg(&file),
            )?;
        }
    }
    run(
        "iconutil",
        Command::new(ICONUTIL)
            .args(["-c", "icns"])
            .arg(&iconset)
            .arg("-o")
            .arg(icns),
    )?;
    fs::remove_dir_all(&iconset)
        .map_err(|e| Error::io(format!("removing {}", iconset.display()), e))
}

/// Signs the bundle: ad hoc with `-`, or with a named identity.
fn sign(app: &Path, identity: &str) -> Result<(), Error> {
    run(
        &format!("codesign --sign {identity:?}"),
        Command::new(CODESIGN)
            .args(["--force", "--sign", identity])
            .arg(app),
    )
    .map(drop)
}

/// Registers the signed bundle with LaunchServices (`lsregister -f`, on
/// every run), so its URL schemes and document types work at once: a link
/// to a scheme of a bundle LaunchServices has never seen fails (-10814),
/// and `-f` registers it even when its version is unchanged.
fn register(app: &Path) -> Result<(), Error> {
    run("lsregister -f", Command::new(LSREGISTER).arg("-f").arg(app)).map(drop)
}

/// The script [`apps_opening`] runs (JavaScript for Automation): for each
/// scheme it is given, the path of the app AppKit's `NSWorkspace` says
/// opens `<scheme>://` links, or `null`, as one JSON list. It asks only:
/// no window, no launch, nothing registered.
const WHICH_APP: &str = r#"ObjC.import("AppKit");
function run(schemes) {
  const workspace = $.NSWorkspace.sharedWorkspace;
  return JSON.stringify(schemes.map((scheme) => {
    const url = $.NSURL.URLWithString(scheme + "://");
    if (url.isNil()) return null;
    const app = workspace.URLForApplicationToOpenURL(url);
    return app.isNil() ? null : app.path.js;
  }));
}"#;

/// How long [`apps_opening`] waits for its answer (about 0.1-0.4 s) before
/// it gives up, counted as [`output_within`] counts.
const WHICH_APP_LIMIT: Duration = Duration::from_secs(5);

/// The app LaunchServices opens each of `schemes`' links with, in order
/// (`None` where none does), asked through `osascript`, waiting at most
/// 5 s.
///
/// That is the app a link that names none reaches (a browser's sign-in
/// redirect, `open <url>`). Every checkout that bundles the same app
/// registers a copy that claims its schemes, so this may be a stale copy
/// from another (the host-seam note's risk 2); the tool prints it after
/// registering ([`scheme_lines`]).
///
/// The 5 s are of the tool's own running, counted by the wait's polls: a
/// stopped run (such as Ctrl-Z or a test fence) counts as one poll.
pub fn apps_opening(schemes: &[String]) -> Result<Vec<Option<PathBuf>>, Error> {
    if schemes.is_empty() {
        return Ok(Vec::new());
    }
    let what = "osascript (which app opens the bundle's links)";
    let output = output_within(
        what,
        Command::new(OSASCRIPT)
            .args(["-l", "JavaScript", "-e", WHICH_APP])
            .args(schemes),
        WHICH_APP_LIMIT,
    )?;
    let text = String::from_utf8_lossy(&output.stdout);
    read_apps(&text, schemes.len()).ok_or_else(|| Error::Tool {
        what: what.to_owned(),
        detail: format!("not a list of {} paths: {}", schemes.len(), text.trim()),
    })
}

/// [`WHICH_APP`]'s answer for `count` schemes: a path or `None` for each,
/// or `None` for an answer of any other shape.
fn read_apps(text: &str, count: usize) -> Option<Vec<Option<PathBuf>>> {
    let apps: Value = serde_json::from_str(text.trim()).ok()?;
    let apps = apps.as_array().filter(|apps| apps.len() == count)?;
    apps.iter()
        .map(|app| match app {
            Value::Null => Some(None),
            Value::String(path) => Some(Some(PathBuf::from(path))),
            _ => None,
        })
        .collect()
}

/// How often [`output_within`] looks at its child: well under
/// [`POLL_MOST`], so a run nothing stops counts its wall-clock time whole.
const POLL: Duration = Duration::from_millis(5);

/// The most one of [`output_within`]'s polls counts toward its limit.
const POLL_MOST: Duration = Duration::from_millis(100);

/// The time a waiter has waited, counted by its own polls: each adds the
/// time since the one before, but at most [`POLL_MOST`]. A process stopped
/// and resumed with its child (Ctrl-Z, or a test run that a timing check's
/// fence stops for minutes) counts little of the stop, so the
/// child's answer, due a moment after the resume, is still awaited; a child
/// that never answers runs the limit out all the same.
struct Waited {
    last: Instant,
    total: Duration,
}

impl Waited {
    fn since(start: Instant) -> Self {
        Self {
            last: start,
            total: Duration::ZERO,
        }
    }

    /// The time waited by `now`, this poll's share added.
    fn at(&mut self, now: Instant) -> Duration {
        self.total += now.saturating_duration_since(self.last).min(POLL_MOST);
        self.last = now;
        self.total
    }
}

/// [`run`], waiting at most `limit` for `command` to exit, in the time its
/// own polls count ([`Waited`]): past it the child is killed and the call
/// fails. Its output is read once it has exited, so it must fit the pipes
/// (a few lines).
fn output_within(what: &str, command: &mut Command, limit: Duration) -> Result<Output, Error> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::io(format!("starting {what}"), e))?;
    let mut waited = Waited::since(Instant::now());
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| Error::io(format!("waiting for {what}"), e))?
        {
            break status;
        }
        if waited.at(Instant::now()) > limit {
            // Best effort: the error below is what matters.
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Tool {
                what: what.to_owned(),
                detail: format!("no answer within {limit:?}"),
            });
        }
        std::thread::sleep(POLL);
    };
    let mut output = Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    let reading = |e| Error::io(format!("reading {what}"), e);
    if let Some(mut out) = child.stdout.take() {
        out.read_to_end(&mut output.stdout).map_err(reading)?;
    }
    if let Some(mut err) = child.stderr.take() {
        err.read_to_end(&mut output.stderr).map_err(reading)?;
    }
    if status.success() {
        Ok(output)
    } else {
        Err(Error::Tool {
            what: what.to_owned(),
            detail: format!("{status}\n{}", String::from_utf8_lossy(&output.stderr))
                .trim_end()
                .to_owned(),
        })
    }
}

/// `path` for a POSIX shell: in single quotes, each `'` in it written
/// `'\''`.
fn shell_quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// What the tool prints for each of `schemes` once `app` is registered,
/// given the apps that open their links ([`apps_opening`]).
///
/// A line that says its links open this bundle, or a warning that names
/// the copy they open instead (with the two ways round it), or that no app
/// opens them.
pub fn scheme_lines(app: &Path, schemes: &[String], opening: &[Option<PathBuf>]) -> Vec<String> {
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let this = resolved(app);
    schemes
        .iter()
        .zip(opening)
        .map(|(scheme, opens)| match opens {
            Some(other) if resolved(other) == this => {
                format!("kui-bundle: {scheme}: links open this bundle")
            }
            Some(other) => format!(
                "kui-bundle: warning: {scheme}: links open {}, not this bundle (another copy \
                 claims the scheme): name this one (open -a {} '{scheme}://...'), or take that \
                 one out (lsregister -u {})",
                other.display(),
                shell_quoted(app),
                shell_quoted(other)
            ),
            None => format!("kui-bundle: warning: {scheme}: no app opens its links"),
        })
        .collect()
}

/// Whether `app` is in a temporary folder, where macOS binds no URL scheme
/// to an app.
///
/// The folders are `/tmp`, `/var/folders` and `temp` (the process's
/// `$TMPDIR`). LaunchServices binds no scheme there even to a registered
/// app (F-680): its links never open it. Each path is read as
/// given and with its links resolved (`/tmp` is `/private/tmp`).
pub fn in_temporary_folder(app: &Path, temp: &Path) -> bool {
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut folders = vec![
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/var/folders"),
        PathBuf::from("/private/var/folders"),
    ];
    if temp.is_absolute() && temp != Path::new("/") {
        folders.push(temp.to_path_buf());
        folders.push(resolved(temp));
    }
    let app_resolved = resolved(app);
    folders
        .iter()
        .any(|folder| app.starts_with(folder) || app_resolved.starts_with(folder))
}

/// The two checks every bundle passes before the tool reports it.
fn verify(app: &Path) -> Result<(), Error> {
    run(
        "codesign --verify",
        Command::new(CODESIGN)
            .args(["--verify", "--strict", "--verbose=2"])
            .arg(app),
    )?;
    run(
        "plutil -lint",
        Command::new(PLUTIL)
            .arg("-lint")
            .arg(app.join("Contents").join("Info.plist")),
    )
    .map(drop)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::{
        POLL, POLL_MOST, WHICH_APP_LIMIT, Waited, below_floor, in_temporary_folder, output_within,
        read_apps, scheme_lines,
    };
    use crate::macho::MacosVersion;

    /// A binary below the floor is refused with the deployment target to
    /// set; when cargo reused an earlier build, the refusal also names
    /// `cargo clean -p <package>`, as the variable alone may not relink it.
    #[test]
    fn a_reused_build_below_the_floor_names_cargo_clean() {
        let v13 = MacosVersion {
            major: 13,
            minor: 0,
            patch: 0,
        };
        let path = Path::new("/b/target/debug/probe");
        let built = below_floor(path, v13, false, "probe");
        assert!(
            built.contains("/b/target/debug/probe is built to run on macOS 13.0 and later")
                && built.contains("MACOSX_DEPLOYMENT_TARGET=14.0 or higher")
                && !built.contains("cargo clean"),
            "{built}"
        );
        let reused = below_floor(path, v13, true, "probe");
        assert!(
            reused.starts_with(&built)
                && reused.contains("cargo reused an earlier build")
                && reused.contains("`cargo clean -p probe`"),
            "{reused}"
        );
    }

    /// The system's temporary folders, through their links or not, and the
    /// process's own (`$TMPDIR`), are temporary; a build folder elsewhere
    /// is not, nor is every path when `$TMPDIR` is unset or the root.
    #[test]
    fn the_temporary_folders_are_named() {
        let none = Path::new("");
        for app in [
            "/tmp/x/target/debug/bundle/A.app",
            "/var/folders/ab/cd/T/A.app",
            "/private/var/folders/ab/cd/T/A.app",
        ] {
            assert!(in_temporary_folder(Path::new(app), none), "{app}");
        }
        let temp = Path::new("/scratch/own-temp");
        assert!(in_temporary_folder(
            Path::new("/scratch/own-temp/b/A.app"),
            temp
        ));
        for app in [
            "/Volumes/build/app/target/debug/bundle/A.app",
            "/tmpfiles/A.app",
            "/scratch/own-temporary/A.app",
        ] {
            assert!(!in_temporary_folder(Path::new(app), temp), "{app}");
            assert!(
                !in_temporary_folder(Path::new(app), Path::new("/")),
                "{app}"
            );
        }
    }

    /// A scheme whose links open the bundle just built says so; one whose
    /// links open another copy warns and names it, with the two ways round
    /// it; one no app opens warns too. The paths are compared as written
    /// when they do not exist.
    #[test]
    fn each_scheme_says_which_app_its_links_open() {
        let app = Path::new("/w/one/target/debug/bundle/A.app");
        let other = Path::new("/w/two/target/debug/bundle/A.app");
        let schemes = ["one".to_owned(), "two".to_owned(), "three".to_owned()];
        let lines = scheme_lines(
            app,
            &schemes,
            &[Some(app.to_path_buf()), Some(other.to_path_buf()), None],
        );
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "kui-bundle: one: links open this bundle");
        assert_eq!(
            lines[1],
            "kui-bundle: warning: two: links open /w/two/target/debug/bundle/A.app, not this \
             bundle (another copy claims the scheme): name this one (open -a \
             '/w/one/target/debug/bundle/A.app' 'two://...'), or take that one out (lsregister \
             -u '/w/two/target/debug/bundle/A.app')"
        );
        assert_eq!(
            lines[2],
            "kui-bundle: warning: three: no app opens its links"
        );
        // A quote in a path is written so the command still pastes.
        let quoted = scheme_lines(
            Path::new("/w/it's/A.app"),
            &schemes[..1],
            &[Some(other.to_path_buf())],
        );
        assert!(
            quoted[0].contains(r"open -a '/w/it'\''s/A.app' 'one://...'"),
            "{quoted:?}"
        );
    }

    /// The answer holds a path or `null` for each scheme; any other shape
    /// (another kind of item, another length, no JSON) is no answer.
    #[test]
    fn the_answer_is_a_path_or_null_for_each_scheme() {
        assert_eq!(
            read_apps("[\"/w/A.app\",null]\n", 2),
            Some(vec![Some(PathBuf::from("/w/A.app")), None])
        );
        assert_eq!(read_apps("[\"/w/A.app\",1]", 2), None);
        assert_eq!(read_apps("[\"/w/A.app\"]", 2), None);
        assert_eq!(read_apps("not json", 1), None);
    }

    /// A tool that answers in time gives its output; one that does not is
    /// killed at the limit and the call fails, an hour before it would have
    /// exited: the call returning at all says so, with no wall-clock bound
    /// (a test run stopped for minutes would run one out).
    #[test]
    fn a_slow_tool_is_given_up_at_the_limit() {
        let output = output_within(
            "echo",
            Command::new("/bin/echo").arg("answer"),
            Duration::from_secs(5),
        )
        .expect("in time");
        assert_eq!(output.stdout, b"answer\n");

        let late = output_within(
            "sleep",
            Command::new("/bin/sleep").arg("3600"),
            Duration::from_millis(50),
        );
        match late {
            Err(crate::Error::Tool { what, detail }) => {
                assert_eq!(what, "sleep");
                assert_eq!(detail, "no answer within 50ms");
            }
            other => panic!("not given up at the limit: {other:?}"),
        }
    }

    /// The wait counts its own polls' gaps, each at most [`POLL_MOST`]: a
    /// gap of ten minutes (the waiter stopped and resumed) counts as one
    /// poll's most, and the gaps around it count whole.
    #[test]
    fn a_stop_counts_as_one_poll_at_most() {
        let start = Instant::now();
        let mut waited = Waited::since(start);
        let ms = Duration::from_millis;
        assert_eq!(waited.at(start + ms(5)), ms(5));
        assert_eq!(
            waited.at(start + ms(5) + Duration::from_mins(10)),
            ms(5) + POLL_MOST
        );
        assert_eq!(
            waited.at(start + ms(10) + Duration::from_mins(10)),
            ms(10) + POLL_MOST
        );
        // A reading that goes back adds nothing.
        assert_eq!(waited.at(start), ms(10) + POLL_MOST);
    }

    /// With nothing stopped, the counted wait is the wall-clock one: polled
    /// every [`POLL`] on a clock the test moves, a child that never answers
    /// runs [`WHICH_APP_LIMIT`] out between the limit and one poll past it.
    #[test]
    fn a_plain_hang_ends_at_the_limit() {
        let start = Instant::now();
        let mut waited = Waited::since(start);
        let mut now = start;
        let ended = loop {
            now += POLL;
            if waited.at(now) > WHICH_APP_LIMIT {
                break now - start;
            }
            assert!(now - start < Duration::from_mins(1), "never ran out");
        };
        assert!(
            ended > WHICH_APP_LIMIT && ended <= WHICH_APP_LIMIT + POLL,
            "{ended:?}"
        );
    }
}
