//! The command line, parsed by hand: a few dozen flags, named like cargo's
//! and `open`'s.

use std::path::PathBuf;
use std::time::Duration;

use crate::Error;
use crate::launch::{DEFAULT_EVERY, MAX_EVERY};
use crate::meta::TargetKind;

/// The help text.
pub const USAGE: &str = "\
cargo kui-bundle: build a KUI program and package it as an ad hoc signed macOS .app

Usage: cargo kui-bundle [options] [--open [open options] | --run] [-- <args for the app>]

Options:
  -p, --package <name>       the package (default: the one holding the target)
      --bin <name>           bundle this binary (default: the package's one binary)
      --example <name>       bundle this example
      --release              build with the release profile
      --profile <name>       build with this profile
      --features <list>      features to build with
      --locked               pass --locked to cargo
      --manifest-path <path> the Cargo.toml to read (an app outside this workspace)
      --sign <identity>      codesign identity (default: -, ad hoc)
      --check                print the Info.plist the metadata resolves to and
                             build nothing (LSMinimumSystemVersion: KUI's floor;
                             a build writes its binary's own when higher, and
                             refuses one built below the floor: set
                             MACOSX_DEPLOYMENT_TARGET)
  -h, --help                 print this text

Launching (optional, after the bundle is signed, checked and registered):
      --open                 launch through LaunchServices, as a user would: open -n
      --stdout <file>        with --open: the app's stdout goes to this file
      --stderr <file>        with --open: the app's stderr goes to this file
      --env <K=V>            set an environment variable for the app (repeatable)
      --wait                 with --open: wait until the app exits (open -W)
      --record-assertions    with --open --wait: F-559's proof record. A separate
                             caffeinate -d keeps the display awake and pmset -g
                             assertions is read while the app runs; it must show no
                             assertion owned by or made for the app's pid
      --record-every <s>     seconds between readings (default 5; 0: one reading,
                             when the app appears; at most 86400)
      --launch               the proof launch: --open --wait --record-assertions
      --run                  run Contents/MacOS/<exe> in this terminal, with its
                             stdout and stderr in view (the bundle's id, the
                             terminal's privacy grants)

The bundle facts come from [package.metadata.kui.bundle] in the package's
Cargo.toml (see crates/kui-bundle/README.md). The bundle is written to
<target-dir>/<profile>/bundle/<Name>.app, signed, checked and registered with
LaunchServices (lsregister -f) on every run; its path is printed on stdout
then, before any launch. In a temporary folder (/tmp, /var/folders) macOS binds
no URL scheme to it: the tool warns.";

/// The argument cargo puts first when it runs this binary as the
/// `kui-bundle` subcommand (`cargo kui-bundle ...` runs
/// `cargo-kui-bundle kui-bundle ...`).
pub const SUBCOMMAND: &str = "kui-bundle";

/// The cargo profile to build with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Profile {
    Dev,
    Release,
    Named(String),
}

impl Profile {
    /// The arguments that select this profile on a cargo command line.
    pub fn cargo_args(&self) -> Vec<&str> {
        match self {
            Self::Dev => Vec::new(),
            Self::Release => vec!["--release"],
            Self::Named(name) => vec!["--profile", name],
        }
    }
}

/// What happens after the bundle is signed and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// Nothing: the bundle is made.
    None,
    /// `--open`: through LaunchServices.
    Open(Open),
    /// `--run`: the inner executable, in the terminal.
    Run,
}

/// How `--open` launches.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Open {
    /// `--stdout`: the file the app's stdout goes to.
    pub stdout: Option<PathBuf>,
    /// `--stderr`: the file the app's stderr goes to.
    pub stderr: Option<PathBuf>,
    /// `--wait`: wait for the app to exit (`open -W`).
    pub wait: bool,
    /// `--record-assertions`: F-559's proof record, with the time between
    /// two readings (`--record-every`; zero: one reading).
    pub record: Option<Duration>,
}

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// `-p`/`--package`.
    pub package: Option<String>,
    /// `--bin` or `--example`, with the target's name.
    pub target: Option<(TargetKind, String)>,
    /// `--release` or `--profile`; the dev profile without either.
    pub profile: Profile,
    /// `--features`.
    pub features: Option<String>,
    /// `--locked`.
    pub locked: bool,
    /// `--manifest-path`.
    pub manifest_path: Option<PathBuf>,
    /// `--sign`: the codesign identity, `-` (ad hoc) by default.
    pub sign: String,
    /// `--open`, `--run` or neither.
    pub launch: Launch,
    /// `--env`: the variables set for the launched app, in order.
    pub env: Vec<(String, String)>,
    /// The arguments after `--`, passed to the launched app.
    pub app_args: Vec<String>,
    /// `--check`: print the Info.plist and build nothing.
    pub check: bool,
    /// `-h`/`--help`.
    pub help: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            package: None,
            target: None,
            profile: Profile::Dev,
            features: None,
            locked: false,
            manifest_path: None,
            sign: "-".to_owned(),
            launch: Launch::None,
            env: Vec::new(),
            app_args: Vec::new(),
            check: false,
            help: false,
        }
    }
}

/// The launch flags as given, checked against each other once all are read.
#[derive(Default)]
struct Given {
    open: bool,
    run: bool,
    wait: bool,
    record: bool,
    every: Option<Duration>,
    stdout: Option<PathBuf>,
    stderr: Option<PathBuf>,
}

/// Parses the arguments after the program's name.
///
/// A first argument `kui-bundle` is dropped: cargo passes it when it runs
/// the installed binary as its subcommand, while the workspace's alias
/// (`cargo run -p kui-bundle --`) does not. No option can be that word, so
/// both shapes parse alike.
pub fn parse(args: &[String]) -> Result<Options, Error> {
    let args = match args.split_first() {
        Some((first, rest)) if first == SUBCOMMAND => rest,
        _ => args,
    };
    let mut options = Options::default();
    let mut given = Given::default();
    let mut profile_given = false;
    let mut sign_given = false;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            options.app_args = rest.by_ref().cloned().collect();
            break;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, Error> {
            if let Some(value) = inline.clone() {
                return Ok(value);
            }
            // `-` alone is a value: `--sign -` is the ad hoc identity.
            match rest.next() {
                Some(value) if value == "-" || !value.starts_with('-') => Ok(value.clone()),
                _ => Err(Error::Usage(format!("`{name}` needs a value"))),
            }
        };
        match flag {
            "--locked"
            | "--release"
            | "--open"
            | "--run"
            | "--wait"
            | "--record-assertions"
            | "--launch"
            | "--check"
            | "-h"
            | "--help"
                if inline.is_some() =>
            {
                return Err(Error::Usage(format!("`{flag}` takes no value")));
            }
            "-p" | "--package" => options.package = Some(value(flag)?),
            "--bin" | "--example" => {
                if options.target.is_some() {
                    return Err(Error::Usage(
                        "name one target: `--bin` or `--example`, once".to_owned(),
                    ));
                }
                let kind = if flag == "--bin" {
                    TargetKind::Bin
                } else {
                    TargetKind::Example
                };
                options.target = Some((kind, value(flag)?));
            }
            "--release" | "--profile" => {
                if profile_given {
                    return Err(Error::Usage(
                        "name one profile: `--release` or `--profile`, once".to_owned(),
                    ));
                }
                profile_given = true;
                options.profile = if flag == "--release" {
                    Profile::Release
                } else {
                    match value(flag)?.as_str() {
                        "dev" => Profile::Dev,
                        "release" => Profile::Release,
                        name => Profile::Named(name.to_owned()),
                    }
                };
            }
            "--features" => options.features = Some(value(flag)?),
            "--manifest-path" => options.manifest_path = Some(PathBuf::from(value(flag)?)),
            "--sign" => {
                options.sign = value(flag)?;
                sign_given = true;
            }
            "--stdout" => given.stdout = Some(PathBuf::from(value(flag)?)),
            "--stderr" => given.stderr = Some(PathBuf::from(value(flag)?)),
            "--env" => options.env.push(env_pair(&value(flag)?)?),
            "--record-every" => given.every = Some(interval(&value(flag)?)?),
            "--locked" => options.locked = true,
            "--open" => given.open = true,
            "--run" => given.run = true,
            "--wait" => given.wait = true,
            "--record-assertions" => given.record = true,
            "--launch" => {
                given.open = true;
                given.wait = true;
                given.record = true;
            }
            "--check" => options.check = true,
            "-h" | "--help" => options.help = true,
            other if other.starts_with('-') => {
                return Err(Error::Usage(format!(
                    "unknown option `{other}` (see --help)"
                )));
            }
            other => {
                return Err(Error::Usage(format!(
                    "unexpected argument `{other}` (see --help)"
                )));
            }
        }
    }
    finish(options, given, sign_given)
}

/// The rules between flags, once the whole line is read.
fn finish(mut options: Options, given: Given, sign_given: bool) -> Result<Options, Error> {
    // `--help` prints the help whatever else the line asks for; an unknown
    // option or a missing value above still comes first.
    if options.help {
        return Ok(options);
    }
    if options.check {
        check_only(&options, &given, sign_given)?;
    }
    options.launch = launch(given)?;
    if options.launch == Launch::None {
        if !options.app_args.is_empty() {
            return Err(Error::Usage(
                "arguments after `--` go to the launched app: add `--open` or `--run`".to_owned(),
            ));
        }
        if !options.env.is_empty() {
            return Err(Error::Usage(
                "`--env` sets a variable for the launched app: add `--open` or `--run`".to_owned(),
            ));
        }
    }
    Ok(options)
}

/// `--check` builds and signs nothing, so it refuses what only a built
/// bundle uses: a launch flag, `--sign`, `--env` and the app's arguments.
fn check_only(options: &Options, given: &Given, sign_given: bool) -> Result<(), Error> {
    let launches = given.open
        || given.run
        || given.wait
        || given.record
        || given.every.is_some()
        || given.stdout.is_some()
        || given.stderr.is_some();
    if launches || sign_given || !options.env.is_empty() || !options.app_args.is_empty() {
        return Err(Error::Usage(
            "`--check` prints the Info.plist and builds nothing: it takes no launch flag, \
             `--sign`, `--env` or arguments after `--`"
                .to_owned(),
        ));
    }
    Ok(())
}

/// `--env`'s `NAME=VALUE`, split at the first `=`.
fn env_pair(pair: &str) -> Result<(String, String), Error> {
    match pair.split_once('=') {
        Some((name, text)) if !name.is_empty() => Ok((name.to_owned(), text.to_owned())),
        _ => Err(Error::Usage(format!(
            "`--env` takes NAME=VALUE, not `{pair}`"
        ))),
    }
}

/// `--record-every`'s whole seconds, at most [`MAX_EVERY`]; zero is one
/// reading.
fn interval(text: &str) -> Result<Duration, Error> {
    text.parse::<u64>()
        .ok()
        .filter(|seconds| *seconds <= MAX_EVERY.as_secs())
        .map(Duration::from_secs)
        .ok_or_else(|| {
            Error::Usage(format!(
                "`--record-every` takes whole seconds from 0 (one reading) to {}, not `{text}`",
                MAX_EVERY.as_secs()
            ))
        })
}

/// The launch the flags ask for, or the rule two of them break.
fn launch(given: Given) -> Result<Launch, Error> {
    let usage = |text: &str| Err(Error::Usage(text.to_owned()));
    if given.open && given.run {
        return usage(
            "`--open` (LaunchServices) and `--run` (this terminal) are two ways to launch: \
             pick one",
        );
    }
    let open_only = [
        (given.stdout.is_some(), "--stdout"),
        (given.stderr.is_some(), "--stderr"),
        (given.wait, "--wait"),
        (given.record, "--record-assertions"),
    ];
    if !given.open
        && let Some((_, flag)) = open_only.iter().find(|(set, _)| *set)
    {
        return Err(Error::Usage(if given.run {
            format!("`{flag}` is an `--open` option; `--run` keeps the app in this terminal")
        } else {
            format!("`{flag}` is an `--open` option: add `--open`")
        }));
    }
    if given.every.is_some() && !given.record {
        return usage(if given.run {
            "`--record-every` paces the proof record, which needs `--open`; `--run` keeps the \
             app in this terminal"
        } else if given.open {
            "`--record-every` paces the proof record: add `--record-assertions`"
        } else {
            "`--record-every` paces the proof record: add `--launch` (or `--open --wait \
             --record-assertions`)"
        });
    }
    if given.record && !given.wait {
        return usage(
            "`--record-assertions` reads while the app runs: add `--wait` (or use `--launch`)",
        );
    }
    Ok(if given.open {
        Launch::Open(Open {
            stdout: given.stdout,
            stderr: given.stderr,
            wait: given.wait,
            record: given.record.then(|| given.every.unwrap_or(DEFAULT_EVERY)),
        })
    } else if given.run {
        Launch::Run
    } else {
        Launch::None
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::{Launch, Open, Options, Profile, parse};
    use crate::meta::TargetKind;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn defaults_build_the_dev_profile_and_sign_ad_hoc() {
        let options = parse(&[]).expect("no arguments parse");
        assert_eq!(options, Options::default());
        assert_eq!(options.sign, "-");
        assert_eq!(options.profile, Profile::Dev);
        assert_eq!(options.launch, Launch::None);
    }

    /// Cargo runs an installed `cargo-kui-bundle` with `kui-bundle` first;
    /// the workspace's alias runs it without. Both parse alike, and only a
    /// first `kui-bundle` is dropped.
    #[test]
    fn the_subcommand_and_the_alias_shapes_parse_alike() {
        for line in [
            "-p app --example probe --open --wait -- one",
            "--help",
            "",
            "--run --env A=1",
        ] {
            let alias = parse(&args(line)).expect(line);
            let subcommand = parse(&args(&format!("kui-bundle {line}"))).expect(line);
            assert_eq!(alias, subcommand, "`{line}`");
        }
        let error = parse(&args("-p app kui-bundle")).expect_err("not first");
        assert!(
            error
                .to_string()
                .contains("unexpected argument `kui-bundle`")
        );
        let error = parse(&args("kui-bundle kui-bundle")).expect_err("only one is dropped");
        assert!(
            error
                .to_string()
                .contains("unexpected argument `kui-bundle`")
        );
    }

    /// `--help` beside a flag that breaks a launch rule still asks for the
    /// help; an unknown option is still named.
    #[test]
    fn help_wins_over_a_launch_rule() {
        for line in ["--help --wait", "--wait -h", "--run --open --help"] {
            assert!(parse(&args(line)).expect(line).help, "`{line}`");
        }
        assert!(parse(&args("--help --frobnicate")).is_err());
    }

    #[test]
    fn reads_every_flag_in_both_spellings() {
        let options = parse(&args(
            "-p app --example menu_edit --profile=profiling --features a,b --locked \
             --manifest-path=../x/Cargo.toml --sign Dev --open --stdout out.txt \
             --stderr=err.txt --env A=1 --env=B=x=y --wait --record-assertions \
             --record-every 2 -- one two",
        ))
        .expect("parses");
        assert_eq!(options.package.as_deref(), Some("app"));
        assert_eq!(
            options.target,
            Some((TargetKind::Example, "menu_edit".to_owned()))
        );
        assert_eq!(options.profile, Profile::Named("profiling".to_owned()));
        assert_eq!(options.features.as_deref(), Some("a,b"));
        assert!(options.locked);
        assert_eq!(
            options.manifest_path.as_deref(),
            Some(Path::new("../x/Cargo.toml"))
        );
        assert_eq!(options.sign, "Dev");
        assert_eq!(
            options.launch,
            Launch::Open(Open {
                stdout: Some("out.txt".into()),
                stderr: Some("err.txt".into()),
                wait: true,
                record: Some(Duration::from_secs(2)),
            })
        );
        assert_eq!(
            options.env,
            [
                ("A".to_owned(), "1".to_owned()),
                ("B".to_owned(), "x=y".to_owned())
            ]
        );
        assert_eq!(options.app_args, ["one", "two"]);
        assert!(!options.check);
        let check = parse(&args(
            "-p app --example menu_edit --release --locked --check",
        ))
        .expect("parses");
        assert!(check.check && check.launch == Launch::None && check.sign == "-");
        assert_eq!(
            parse(&args("--sign -")).expect("parses").sign,
            "-",
            "`-` alone is a value"
        );
        let release = parse(&args("--bin app --release")).expect("parses");
        assert_eq!(release.profile, Profile::Release);
        assert_eq!(release.profile.cargo_args(), ["--release"]);
        assert_eq!(
            parse(&args("--profile dev")).expect("parses").profile,
            Profile::Dev
        );
    }

    /// `--launch` is the three proof flags; `--record-every 0` is one
    /// reading; a plain `--open` neither waits nor records; `--run` takes
    /// arguments and variables.
    #[test]
    fn reads_the_launch_modes() {
        let proof = Launch::Open(Open {
            wait: true,
            record: Some(super::DEFAULT_EVERY),
            ..Open::default()
        });
        assert_eq!(parse(&args("--launch")).expect("parses").launch, proof);
        assert_eq!(
            parse(&args("--open --wait --record-assertions"))
                .expect("parses")
                .launch,
            proof
        );
        let once = parse(&args("--launch --record-every=0")).expect("parses");
        assert_eq!(
            once.launch,
            Launch::Open(Open {
                wait: true,
                record: Some(Duration::ZERO),
                ..Open::default()
            })
        );
        let day = parse(&args("--launch --record-every 86400")).expect("the bound itself");
        assert!(
            matches!(day.launch, Launch::Open(Open { record: Some(d), .. }) if d.as_secs() == 86_400)
        );
        assert_eq!(
            parse(&args("--open -- x")).expect("parses").launch,
            Launch::Open(Open::default())
        );
        let run = parse(&args("--run --env K=V -- a b")).expect("parses");
        assert_eq!(run.launch, Launch::Run);
        assert_eq!(run.app_args, ["a", "b"]);
        assert_eq!(run.env, [("K".to_owned(), "V".to_owned())]);
    }

    #[test]
    fn names_each_mistake() {
        let cases = [
            ("--bin", "`--bin` needs a value"),
            ("--bin --release", "`--bin` needs a value"),
            ("--bin a --example b", "name one target"),
            ("--release --profile x", "name one profile"),
            ("--frobnicate", "unknown option `--frobnicate`"),
            ("stray", "unexpected argument `stray`"),
            ("--launch=yes", "`--launch` takes no value"),
            ("--release=bogus", "`--release` takes no value"),
            ("--open=x", "`--open` takes no value"),
            ("--run=x", "`--run` takes no value"),
            ("--wait=x", "`--wait` takes no value"),
            (
                "--record-assertions=x",
                "`--record-assertions` takes no value",
            ),
            ("--launch --record-every 1.5", "takes whole seconds"),
            (
                "--launch --record-every -1",
                "`--record-every` needs a value",
            ),
            ("--launch --record-every 86401", "to 86400, not `86401`"),
            (
                "--launch --record-every 18446744073709551615",
                "to 86400, not",
            ),
            ("--record-every 2", "add `--launch`"),
            (
                "--run --record-every 2",
                "`--run` keeps the app in this terminal",
            ),
            (
                "--open --wait --record-every 2",
                "add `--record-assertions`",
            ),
            ("--open --record-assertions", "add `--wait`"),
            ("--record-assertions --wait", "add `--open`"),
            ("--wait", "`--wait` is an `--open` option: add `--open`"),
            ("--stdout f", "`--stdout` is an `--open` option"),
            ("--run --stderr f", "`--run` keeps the app in this terminal"),
            ("--open --run", "pick one"),
            ("--launch --run", "pick one"),
            ("--env A=1", "add `--open` or `--run`"),
            ("--open --env A", "`--env` takes NAME=VALUE, not `A`"),
            ("--open --env =1", "`--env` takes NAME=VALUE, not `=1`"),
            ("--bin a -- x", "add `--open` or `--run`"),
            ("--check=x", "`--check` takes no value"),
            ("--check --launch", "`--check` prints the Info.plist"),
            ("--check --wait", "`--check` prints the Info.plist"),
            (
                "--check --record-every 2",
                "`--check` prints the Info.plist",
            ),
            ("--check --sign -", "`--check` prints the Info.plist"),
            ("--check --env A=1", "`--check` prints the Info.plist"),
            ("--check -- x", "`--check` prints the Info.plist"),
        ];
        for (line, expected) in cases {
            let error = parse(&args(line)).expect_err(line).to_string();
            assert!(
                error.contains(expected),
                "`{line}` gave `{error}`, wanted `{expected}`"
            );
        }
    }
}
