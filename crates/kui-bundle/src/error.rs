//! The tool's one error type. Each metadata error names the package's table
//! and the key, so a mistake in `Cargo.toml` is found without reading code.

use std::fmt;

/// Everything that stops a bundle.
#[derive(Debug)]
pub enum Error {
    /// The command line is wrong; the text says how.
    Usage(String),
    /// The package has no `[package.metadata.kui.bundle]` table.
    NoTable { package: String },
    /// A table holds a key the tool does not know (a typo, usually).
    UnknownKey {
        table: String,
        key: String,
        known: &'static [&'static str],
    },
    /// A key holds the wrong kind of value.
    WrongType {
        table: String,
        key: String,
        expected: &'static str,
    },
    /// A required key is missing.
    MissingKey { table: String, key: &'static str },
    /// A key's value breaks a rule; `why` states the rule.
    BadValue {
        table: String,
        key: String,
        value: String,
        why: &'static str,
    },
    /// The package's version has no Info.plist form the tool can derive;
    /// `why` says why and names the fix.
    Version {
        table: String,
        version: String,
        why: &'static str,
    },
    /// A pass-through key names a key the template writes; `set_by` says
    /// what sets it.
    TemplateKey {
        table: String,
        key: String,
        set_by: &'static str,
    },
    /// The program to bundle could not be chosen; the text says why.
    Target(String),
    /// The built binary cannot be bundled as it is; the text says why.
    Binary(String),
    /// A command the tool runs failed or said something unexpected.
    Tool { what: String, detail: String },
    /// A file operation failed.
    Io {
        what: String,
        source: std::io::Error,
    },
    /// A launch failed, the run app exited with an error, or the launch
    /// proof did not pass (its record says why).
    Launch(String),
}

impl Error {
    /// An [`Error::Io`] naming what was being done.
    pub fn io(what: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            what: what.into(),
            source,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(text) | Self::Target(text) | Self::Binary(text) | Self::Launch(text) => {
                f.write_str(text)
            }
            Self::NoTable { package } => write!(
                f,
                "package `{package}` has no [package.metadata.kui.bundle] table: add one to its \
                 Cargo.toml with at least `id = \"com.example.app\"`"
            ),
            Self::UnknownKey { table, key, known } => write!(
                f,
                "{table}: unknown key `{key}` (known keys: {})",
                known.join(", ")
            ),
            Self::WrongType {
                table,
                key,
                expected,
            } => write!(f, "{table}: `{key}` must be {expected}"),
            Self::MissingKey { table, key } => write!(f, "{table}: `{key}` is required"),
            Self::BadValue {
                table,
                key,
                value,
                why,
            } => write!(f, "{table}: `{key}` = {value:?}: {why}"),
            Self::Version {
                table,
                version,
                why,
            } => write!(f, "{table}: the package's version {version:?}: {why}"),
            Self::TemplateKey { table, key, set_by } => write!(
                f,
                "{table}: `{key}` is the template's ({set_by}); a pass-through key may not set it"
            ),
            Self::Tool { what, detail } => write!(f, "{what} failed: {detail}"),
            Self::Io { what, source } => write!(f, "{what}: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
