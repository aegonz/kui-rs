//! The command line, parsed by hand: a dozen flags, named like cargo's.

use std::path::PathBuf;
use std::time::Duration;

use crate::Error;
use crate::launch::DEFAULT_EVERY;
use crate::meta::TargetKind;

/// The help text.
pub const USAGE: &str = "\
kui-bundle: build a KUI program and package it as an ad hoc signed macOS .app

Usage: cargo kui-bundle [options] [-- <args for --launch>]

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
      --launch               launch the bundle as a proof run (F-559): open -n -W,
                             a separate caffeinate -d, and a pmset -g assertions record
      --launch-every <s>     seconds between assertion readings (default 5; 0: read
                             once, when the app appears)
  -h, --help                 print this text

The bundle facts come from [package.metadata.kui.bundle] in the package's
Cargo.toml (see crates/kui-bundle/README.md). The bundle is written to
<target-dir>/<profile>/bundle/<Name>.app; its path is the last line printed.";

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
    /// `--launch`.
    pub launch: bool,
    /// `--launch-every`: the time between two assertion readings; `None`
    /// reads once, when the app appears.
    pub launch_every: Option<Duration>,
    /// The arguments after `--`, passed to the launched app.
    pub launch_args: Vec<String>,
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
            launch: false,
            launch_every: Some(DEFAULT_EVERY),
            launch_args: Vec::new(),
            help: false,
        }
    }
}

/// Parses the arguments after the program's name.
pub fn parse(args: &[String]) -> Result<Options, Error> {
    let mut options = Options::default();
    let mut profile_given = false;
    let mut every_given = false;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            options.launch_args = rest.by_ref().cloned().collect();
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
            "--locked" | "--launch" | "--release" | "-h" | "--help" if inline.is_some() => {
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
            "--sign" => options.sign = value(flag)?,
            "--launch-every" => {
                let seconds: u64 = value(flag)?.parse().map_err(|_| {
                    Error::Usage("`--launch-every` takes whole seconds (0: one reading)".to_owned())
                })?;
                every_given = true;
                options.launch_every = (seconds > 0).then(|| Duration::from_secs(seconds));
            }
            "--locked" => options.locked = true,
            "--launch" => options.launch = true,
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
    if !options.launch_args.is_empty() && !options.launch {
        return Err(Error::Usage(
            "arguments after `--` go to the launched app: add `--launch`".to_owned(),
        ));
    }
    if every_given && !options.launch {
        return Err(Error::Usage(
            "`--launch-every` paces the launch proof: add `--launch`".to_owned(),
        ));
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::{Options, Profile, parse};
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
    }

    #[test]
    fn reads_every_flag_in_both_spellings() {
        let options = parse(&args(
            "-p app --example menu_edit --profile=profiling --features a,b --locked \
             --manifest-path=../x/Cargo.toml --sign Dev --launch --launch-every 2 -- one two",
        ))
        .expect("parses");
        assert_eq!(options.package.as_deref(), Some("app"));
        assert_eq!(
            options.target,
            Some((TargetKind::Example, "menu_edit".to_owned()))
        );
        assert_eq!(options.profile, Profile::Named("profiling".to_owned()));
        assert_eq!(options.features.as_deref(), Some("a,b"));
        assert!(options.locked && options.launch);
        assert_eq!(
            options.manifest_path.as_deref(),
            Some(std::path::Path::new("../x/Cargo.toml"))
        );
        assert_eq!(options.sign, "Dev");
        assert_eq!(options.launch_args, ["one", "two"]);
        assert_eq!(
            options.launch_every,
            Some(std::time::Duration::from_secs(2))
        );
        let once = parse(&args("--launch --launch-every=0")).expect("parses");
        assert_eq!(once.launch_every, None);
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
            ("--launch --launch-every 1.5", "takes whole seconds"),
            ("--launch-every 2", "add `--launch`"),
            ("--bin a -- x", "add `--launch`"),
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
