//! The bundle facts an app declares in its `Cargo.toml`, under
//! `[package.metadata.kui.bundle]`, read from one package's entry in
//! `cargo metadata`'s JSON. Every key and rule is in the crate's README.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::Error;
use crate::plist;
use crate::template::{DEVELOPMENT_REGION, MINIMUM_MACOS, template_key};
use crate::version::{SemVer, is_bundle_version};

/// The keys of the package's table.
pub const PACKAGE_KEYS: &[&str] = &[
    "build",
    "category",
    "development_region",
    "document_types",
    "examples",
    "icon",
    "id",
    "local_network_usage",
    "name",
    "plist",
    "url_schemes",
];

/// The keys of an example's own table: the package's, less `examples`.
pub const EXAMPLE_KEYS: &[&str] = &[
    "build",
    "category",
    "development_region",
    "document_types",
    "icon",
    "id",
    "local_network_usage",
    "name",
    "plist",
    "url_schemes",
];

/// The keys of one entry of `document_types`.
pub const DOCUMENT_KEYS: &[&str] = &["content_types", "name", "rank", "role"];

/// Schemes a dev bundle may not claim: registering one would take the
/// browser's, Finder's or Mail's links.
pub const REFUSED_SCHEMES: &[&str] = &["file", "http", "https", "mailto"];

/// Which kind of cargo target is bundled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Bin,
    Example,
}

impl TargetKind {
    /// The cargo flag that names a target of this kind.
    pub const fn flag(self) -> &'static str {
        match self {
            Self::Bin => "--bin",
            Self::Example => "--example",
        }
    }

    /// The kind as `cargo metadata` and cargo's build messages list it.
    pub const fn cargo_kind(self) -> &'static str {
        match self {
            Self::Bin => "bin",
            Self::Example => "example",
        }
    }
}

/// What a document type lets the app do with the file (`CFBundleTypeRole`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Editor,
    Viewer,
    Shell,
    None,
}

impl Role {
    /// The Info.plist value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Editor => "Editor",
            Self::Viewer => "Viewer",
            Self::Shell => "Shell",
            Self::None => "None",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::Editor, Self::Viewer, Self::Shell, Self::None]
            .into_iter()
            .find(|role| role.as_str() == text)
    }
}

/// How strongly the app claims a document type (`LSHandlerRank`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rank {
    Owner,
    Default,
    Alternate,
    None,
}

impl Rank {
    /// The Info.plist value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "Owner",
            Self::Default => "Default",
            Self::Alternate => "Alternate",
            Self::None => "None",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::Owner, Self::Default, Self::Alternate, Self::None]
            .into_iter()
            .find(|rank| rank.as_str() == text)
    }
}

/// One file type the app opens (an entry of `CFBundleDocumentTypes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentType {
    /// `CFBundleTypeName`.
    pub name: String,
    /// `CFBundleTypeRole`; `Viewer` unless the table says otherwise.
    pub role: Role,
    /// `LSHandlerRank`; `Alternate` unless the table says otherwise, so a
    /// dev bundle never becomes the default app for a file type.
    pub rank: Rank,
    /// `LSItemContentTypes`: one or more uniform type identifiers.
    pub content_types: Vec<String>,
}

/// Everything the bundle of one target says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// `CFBundleIdentifier`.
    pub id: String,
    /// `CFBundleName` and `CFBundleDisplayName`, and the `.app` folder's name.
    pub name: String,
    /// The cargo target's name: the executable's file name.
    pub executable: String,
    /// `CFBundleShortVersionString`: the package's version as
    /// `major.minor.patch` ([`crate::version`]).
    pub version: String,
    /// `CFBundleVersion`: the table's `build`, else one derived from the
    /// package's version that sorts as SemVer does ([`SemVer::build`]).
    pub build: String,
    /// The icon file (absolute), `.png` or `.icns`.
    pub icon: Option<PathBuf>,
    /// `LSApplicationCategoryType`.
    pub category: Option<String>,
    /// `CFBundleDevelopmentRegion`: the language of the app's own words,
    /// [`DEVELOPMENT_REGION`] (`en`) unless the table names another.
    pub development_region: String,
    /// `CFBundleURLTypes`' schemes.
    pub url_schemes: Vec<String>,
    /// `CFBundleDocumentTypes`.
    pub document_types: Vec<DocumentType>,
    /// `NSLocalNetworkUsageDescription`: the text of the Local Network
    /// prompt, for an app that talks to a host on the LAN.
    pub local_network_usage: Option<String>,
    /// The pass-through keys (`[package.metadata.kui.bundle.plist]`), as
    /// given; none is one of the template's.
    pub plist: Vec<plist::Entry>,
    /// `LSMinimumSystemVersion`: KUI's floor when read from the metadata;
    /// the bundle step sets the built binary's own `minos` (a lower one
    /// than the floor is refused).
    pub minimum_macos: String,
}

/// What one table says; every key is optional at this level.
#[derive(Debug, Default)]
struct Table {
    id: Option<String>,
    name: Option<String>,
    icon: Option<PathBuf>,
    build: Option<String>,
    category: Option<String>,
    development_region: Option<String>,
    url_schemes: Option<Vec<String>>,
    document_types: Option<Vec<DocumentType>>,
    local_network_usage: Option<String>,
    plist: Option<Vec<plist::Entry>>,
}

/// The facts for the target `target` of kind `kind` in `package`.
///
/// `package` is one entry of `cargo metadata`'s `packages`. The whole table
/// is checked, the tables of other examples included, so a mistake is found
/// on any run.
pub fn resolve(package: &Value, kind: TargetKind, target: &str) -> Result<Facts, Error> {
    let package_name = package_text(package, "name")?;
    let version_text = package_text(package, "version")?;
    let manifest = Path::new(package_text(package, "manifest_path")?);
    let dir = manifest.parent().unwrap_or_else(|| Path::new("."));
    let label = format!("{package_name}: [package.metadata.kui.bundle]");
    let Some(value) = package
        .get("metadata")
        .and_then(|metadata| metadata.get("kui"))
        .and_then(|kui| kui.get("bundle"))
    else {
        return Err(Error::NoTable {
            package: package_name.to_owned(),
        });
    };
    let Value::Object(map) = value else {
        return Err(Error::WrongType {
            table: format!("{package_name}: [package.metadata.kui]"),
            key: "bundle".to_owned(),
            expected: "a table",
        });
    };
    let base = Table::parse(&label, map, PACKAGE_KEYS, dir)?;
    let mut examples = parse_examples(package_name, &label, map, package, dir)?;
    let Some(id) = base.id else {
        return Err(Error::MissingKey {
            table: label,
            key: "id",
        });
    };
    let version_error = |why| Error::Version {
        table: label.clone(),
        version: version_text.to_owned(),
        why,
    };
    // Cargo writes only SemVer versions, so this refusal is for a
    // hand-made metadata entry.
    let version = SemVer::parse(version_text)
        .ok_or_else(|| version_error("is not SemVer (`major.minor.patch`, no leading zero)"))?;
    // Derived only when no table sets `build`: a version the build cannot
    // encode still bundles with one set.
    let build = |set: Option<String>| match set {
        Some(build) => Ok(build),
        None => version.build().map_err(version_error),
    };
    let facts = match kind {
        TargetKind::Bin => Facts {
            id,
            name: base.name.unwrap_or_else(|| target.to_owned()),
            executable: target.to_owned(),
            version: version.short(),
            build: build(base.build)?,
            icon: base.icon,
            category: base.category,
            development_region: base
                .development_region
                .unwrap_or_else(|| DEVELOPMENT_REGION.to_owned()),
            url_schemes: base.url_schemes.unwrap_or_default(),
            document_types: base.document_types.unwrap_or_default(),
            local_network_usage: base.local_network_usage,
            plist: base.plist.unwrap_or_default(),
            minimum_macos: MINIMUM_MACOS.to_owned(),
        },
        TargetKind::Example => {
            let own = examples.remove(target).unwrap_or_default();
            let id = if let Some(id) = own.id {
                id
            } else {
                let derived = example_id(&id, target);
                check_id(
                    &format!("{label} (the id derived for example `{target}`)"),
                    "id",
                    &derived,
                )?;
                derived
            };
            Facts {
                id,
                name: own.name.unwrap_or_else(|| target.to_owned()),
                executable: target.to_owned(),
                version: version.short(),
                build: build(own.build.or(base.build))?,
                icon: own.icon.or(base.icon),
                category: own.category.or(base.category),
                // The example's words are the app's, in the app's language.
                development_region: own
                    .development_region
                    .or(base.development_region)
                    .unwrap_or_else(|| DEVELOPMENT_REGION.to_owned()),
                // An example claims no scheme or file type of the app's:
                // it would take the app's links.
                url_schemes: own.url_schemes.unwrap_or_default(),
                document_types: own.document_types.unwrap_or_default(),
                // These describe what the program does, as the icon and the
                // category do: an example's own table replaces them whole.
                local_network_usage: own.local_network_usage.or(base.local_network_usage),
                plist: own.plist.or(base.plist).unwrap_or_default(),
                minimum_macos: MINIMUM_MACOS.to_owned(),
            }
        }
    };
    Ok(facts)
}

/// The id an example gets when its table names none: the package's id and
/// the example's name, `_` (not allowed in a bundle id) made `-`.
pub fn example_id(package_id: &str, example: &str) -> String {
    format!("{package_id}.{}", example.replace('_', "-"))
}

/// The names of `package`'s targets of kind `kind`, in manifest order.
pub fn targets(package: &Value, kind: TargetKind) -> Vec<String> {
    package
        .get("targets")
        .and_then(Value::as_array)
        .map(|targets| {
            targets
                .iter()
                .filter(|target| {
                    target
                        .get("kind")
                        .and_then(Value::as_array)
                        .is_some_and(|kinds| {
                            kinds.iter().any(|k| k.as_str() == Some(kind.cargo_kind()))
                        })
                })
                .filter_map(|target| target.get("name").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn package_text<'a>(package: &'a Value, field: &str) -> Result<&'a str, Error> {
    package
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Tool {
            what: "reading cargo metadata".to_owned(),
            detail: format!("a package has no `{field}`"),
        })
}

fn parse_examples(
    package_name: &str,
    label: &str,
    map: &Map<String, Value>,
    package: &Value,
    dir: &Path,
) -> Result<BTreeMap<String, Table>, Error> {
    let mut out = BTreeMap::new();
    let Some(value) = map.get("examples") else {
        return Ok(out);
    };
    let Value::Object(examples) = value else {
        return Err(Error::WrongType {
            table: label.to_owned(),
            key: "examples".to_owned(),
            expected: "a table of example tables",
        });
    };
    let known = targets(package, TargetKind::Example);
    for (name, value) in examples {
        if !known.contains(name) {
            return Err(bad(
                label,
                "examples",
                name,
                "the package has no example of that name",
            ));
        }
        let Value::Object(own) = value else {
            return Err(Error::WrongType {
                table: label.to_owned(),
                key: format!("examples.{name}"),
                expected: "a table",
            });
        };
        let own_label = format!("{package_name}: [package.metadata.kui.bundle.examples.{name}]");
        out.insert(
            name.clone(),
            Table::parse(&own_label, own, EXAMPLE_KEYS, dir)?,
        );
    }
    Ok(out)
}

impl Table {
    fn parse(
        label: &str,
        map: &Map<String, Value>,
        known: &'static [&'static str],
        dir: &Path,
    ) -> Result<Self, Error> {
        refuse_unknown(label, map, known)?;
        let id = string(label, map, "id")?;
        if let Some(id) = &id {
            check_id(label, "id", id)?;
        }
        let name = string(label, map, "name")?;
        if let Some(name) = &name {
            check_name(label, name)?;
        }
        let icon = match string(label, map, "icon")? {
            Some(path) => Some(check_icon(label, dir, &path)?),
            None => None,
        };
        let build = string(label, map, "build")?;
        if let Some(build) = &build {
            if build.is_empty() {
                return Err(bad(label, "build", build, "must not be empty"));
            }
            if !is_bundle_version(build) {
                return Err(bad(
                    label,
                    "build",
                    build,
                    "a build is one to three integers joined by `.` (Apple's CFBundleVersion \
                     form), e.g. `42` or `1.0.10001`",
                ));
            }
        }
        let category = string(label, map, "category")?;
        if let Some(category) = &category {
            check_category(label, category)?;
        }
        let development_region = string(label, map, "development_region")?;
        if let Some(language) = &development_region {
            check_language(label, language)?;
        }
        let url_schemes = strings(label, map, "url_schemes")?;
        for scheme in url_schemes.iter().flatten() {
            check_scheme(label, scheme)?;
        }
        let document_types = match map.get("document_types") {
            None => None,
            Some(Value::Array(items)) => Some(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| parse_document_type(label, index, item))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            Some(_) => {
                return Err(Error::WrongType {
                    table: label.to_owned(),
                    key: "document_types".to_owned(),
                    expected: "an array of tables",
                });
            }
        };
        let local_network_usage = string(label, map, "local_network_usage")?;
        if let Some(text) = &local_network_usage
            && text.trim().is_empty()
        {
            return Err(bad(
                label,
                "local_network_usage",
                text,
                "the Local Network prompt's text must say why the app talks to the LAN",
            ));
        }
        let plist = match map.get("plist") {
            None => None,
            Some(Value::Object(keys)) => Some(parse_pass_through(label, keys)?),
            Some(_) => {
                return Err(Error::WrongType {
                    table: label.to_owned(),
                    key: "plist".to_owned(),
                    expected: "a table of Info.plist keys",
                });
            }
        };
        Ok(Self {
            id,
            name,
            icon,
            build,
            category,
            development_region,
            url_schemes,
            document_types,
            local_network_usage,
            plist,
        })
    }
}

/// The pass-through keys of a `plist` table: strings, booleans, integers and
/// arrays of strings, written as given. A key must be printable ASCII (every
/// Info.plist key is; it also keeps the writer's sort order `plutil`'s), and
/// may not be one the template writes.
fn parse_pass_through(label: &str, keys: &Map<String, Value>) -> Result<Vec<plist::Entry>, Error> {
    let table = format!("{}.plist]", label.strip_suffix(']').unwrap_or(label));
    let mut out = Vec::with_capacity(keys.len());
    for (key, value) in keys {
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(bad(
                &table,
                key,
                key,
                "an Info.plist key is printable ASCII with no space",
            ));
        }
        if let Some(set_by) = template_key(key) {
            return Err(Error::TemplateKey {
                table,
                key: key.clone(),
                set_by,
            });
        }
        let wrong = || Error::WrongType {
            table: table.clone(),
            key: key.clone(),
            expected: "a string, a boolean, an integer or an array of strings",
        };
        let value = match value {
            Value::String(text) => {
                check_text(&table, key, text)?;
                plist::Value::String(text.clone())
            }
            Value::Bool(flag) => plist::Value::Bool(*flag),
            Value::Number(number) => plist::Value::Integer(number.as_i64().ok_or_else(wrong)?),
            Value::Array(items) => plist::Value::Array(
                items
                    .iter()
                    .map(|item| match item {
                        Value::String(text) => {
                            check_text(&table, key, text)?;
                            Ok(plist::Value::String(text.clone()))
                        }
                        _ => Err(wrong()),
                    })
                    .collect::<Result<_, _>>()?,
            ),
            Value::Null | Value::Object(_) => return Err(wrong()),
        };
        out.push((key.clone(), value));
    }
    Ok(out)
}

fn parse_document_type(label: &str, index: usize, value: &Value) -> Result<DocumentType, Error> {
    let Value::Object(map) = value else {
        return Err(Error::WrongType {
            table: label.to_owned(),
            key: format!("document_types[{index}]"),
            expected: "a table with `name` and `content_types`",
        });
    };
    let label = format!("{label} document_types[{index}]");
    refuse_unknown(&label, map, DOCUMENT_KEYS)?;
    let Some(name) = string(&label, map, "name")? else {
        return Err(Error::MissingKey {
            table: label,
            key: "name",
        });
    };
    if name.is_empty() {
        return Err(bad(&label, "name", &name, "must not be empty"));
    }
    let Some(content_types) = strings(&label, map, "content_types")? else {
        return Err(Error::MissingKey {
            table: label,
            key: "content_types",
        });
    };
    if content_types.is_empty() {
        return Err(bad(
            &label,
            "content_types",
            "[]",
            "name at least one content type (UTI)",
        ));
    }
    for content_type in &content_types {
        if !is_reverse_dns(content_type) {
            return Err(bad(
                &label,
                "content_types",
                content_type,
                "a content type (UTI) is letters, digits and `-`, in parts joined by `.`",
            ));
        }
    }
    let role = match string(&label, map, "role")? {
        None => Role::Viewer,
        Some(text) => Role::parse(&text).ok_or_else(|| {
            bad(
                &label,
                "role",
                &text,
                "a role is one of Editor, Viewer, Shell, None",
            )
        })?,
    };
    let rank = match string(&label, map, "rank")? {
        None => Rank::Alternate,
        Some(text) => Rank::parse(&text).ok_or_else(|| {
            bad(
                &label,
                "rank",
                &text,
                "a rank is one of Owner, Default, Alternate, None",
            )
        })?,
    };
    Ok(DocumentType {
        name,
        role,
        rank,
        content_types,
    })
}

fn bad(label: &str, key: &str, value: &str, why: &'static str) -> Error {
    Error::BadValue {
        table: label.to_owned(),
        key: key.to_owned(),
        value: value.to_owned(),
        why,
    }
}

fn refuse_unknown(
    label: &str,
    map: &Map<String, Value>,
    known: &'static [&'static str],
) -> Result<(), Error> {
    match map.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(Error::UnknownKey {
            table: label.to_owned(),
            key: key.clone(),
            known,
        }),
        None => Ok(()),
    }
}

/// Refuses a control character: XML 1.0 cannot carry one, so no
/// Info.plist could hold the value.
fn check_text(label: &str, key: &str, text: &str) -> Result<(), Error> {
    if text.chars().any(char::is_control) {
        return Err(bad(
            label,
            key,
            text,
            "control characters cannot be written in an Info.plist (XML 1.0)",
        ));
    }
    Ok(())
}

fn string(label: &str, map: &Map<String, Value>, key: &str) -> Result<Option<String>, Error> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => {
            check_text(label, key, text)?;
            Ok(Some(text.clone()))
        }
        Some(_) => Err(Error::WrongType {
            table: label.to_owned(),
            key: key.to_owned(),
            expected: "a string",
        }),
    }
}

fn strings(label: &str, map: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>, Error> {
    let wrong = || Error::WrongType {
        table: label.to_owned(),
        key: key.to_owned(),
        expected: "an array of strings",
    };
    match map.get(key) {
        None => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => {
                    check_text(label, key, text)?;
                    Ok(text.clone())
                }
                _ => Err(wrong()),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(wrong()),
    }
}

/// Letters, digits and `-`, in non-empty parts joined by `.`: the rule for a
/// bundle id and for a uniform type identifier.
fn is_reverse_dns(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn check_id(label: &str, key: &str, id: &str) -> Result<(), Error> {
    if is_reverse_dns(id) {
        Ok(())
    } else {
        Err(bad(
            label,
            key,
            id,
            "a bundle id is letters, digits and `-`, in parts joined by `.` (Apple's rule; no \
             empty part)",
        ))
    }
}

fn check_name(label: &str, name: &str) -> Result<(), Error> {
    if name.trim().is_empty()
        || name.trim() != name
        || name.starts_with('.')
        || name.contains(['/', ':'])
    {
        Err(bad(
            label,
            "name",
            name,
            "the name is the `.app` folder's name: not blank, no `/` or `:`, not starting with \
             `.`, no space at either end",
        ))
    } else {
        Ok(())
    }
}

fn check_category(label: &str, category: &str) -> Result<(), Error> {
    let ok = category
        .strip_prefix("public.app-category.")
        .is_some_and(is_reverse_dns);
    if ok {
        Ok(())
    } else {
        Err(bad(
            label,
            "category",
            category,
            "a category is `public.app-category.<name>`, e.g. `public.app-category.productivity`",
        ))
    }
}

/// A language ID as `CFBundleDevelopmentRegion` takes it: a lowercase
/// language code of two or three letters, then any subtags of two to eight
/// letters and digits, each after a `-` or `_` (`en`, `pt-BR`, `zh-Hans`,
/// `es-419`, `ca-valencia`). A one-character subtag is refused: in a language
/// ID it only opens an extension (`-u-`, `-x-`), which a bundle's own
/// language has no use for, and a region cut short (`pt-B`) is a typo. The
/// old English names are refused: macOS still reads them (`English` gives a
/// German user `en_DE`), but a language ID is the current form.
fn check_language(label: &str, language: &str) -> Result<(), Error> {
    let mut parts = language.split(['-', '_']);
    let code = parts.next().unwrap_or_default();
    let ok = (2..=3).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_lowercase())
        && parts.all(|tag| {
            (2..=8).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    if ok {
        Ok(())
    } else {
        Err(bad(
            label,
            "development_region",
            language,
            "a language ID is a lowercase language code of two or three letters, then any \
             subtags of two to eight letters and digits after `-` or `_` (`en`, `de`, \
             `pt-BR`, `zh-Hans`)",
        ))
    }
}

fn check_scheme(label: &str, scheme: &str) -> Result<(), Error> {
    let mut bytes = scheme.bytes();
    let syntax = matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'+' | b'-' | b'.'));
    if !syntax {
        return Err(bad(
            label,
            "url_schemes",
            scheme,
            "a URL scheme is a lowercase letter, then lowercase letters, digits, `+`, `-` and `.` \
             (RFC 3986)",
        ));
    }
    if REFUSED_SCHEMES.contains(&scheme) {
        return Err(bad(
            label,
            "url_schemes",
            scheme,
            "a dev bundle may not claim a scheme the browser, Finder or Mail owns",
        ));
    }
    Ok(())
}

fn check_icon(label: &str, dir: &Path, value: &str) -> Result<PathBuf, Error> {
    let path = dir.join(value);
    let extension = path
        .extension()
        .and_then(OsStr::to_str)
        .map(str::to_ascii_lowercase);
    if !matches!(extension.as_deref(), Some("png" | "icns")) {
        return Err(bad(
            label,
            "icon",
            value,
            "an icon is a `.png` (converted) or a `.icns` (copied)",
        ));
    }
    if !path.is_file() {
        return Err(bad(
            label,
            "icon",
            value,
            "no file at that path (it is relative to the package's Cargo.toml)",
        ));
    }
    Ok(path)
}
