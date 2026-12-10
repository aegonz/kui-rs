//! The Info.plist template: which keys a KUI dev bundle carries and why.

use crate::macho::MacosVersion;
use crate::meta::Facts;
use crate::plist::{self, Entry, Value, entry};

/// KUI's macOS floor, as `LSMinimumSystemVersion` writes it.
///
/// It is the same value as `MACOSX_DEPLOYMENT_TARGET` in the workspace's
/// `.cargo/config.toml`, which gives every KUI binary its `minos` (a test
/// holds the two equal). A bundle's own minimum is its binary's `minos`;
/// one below the floor is refused.
pub const MINIMUM_MACOS: &str = "14.0";

/// [`MINIMUM_MACOS`] as a version, to compare a binary's `minos` with (a
/// test holds the two equal).
pub const FLOOR: MacosVersion = MacosVersion {
    major: 14,
    minor: 0,
    patch: 0,
};

/// The language a KUI app's own words are in unless its table names another
/// (`development_region`), written as `CFBundleDevelopmentRegion`.
///
/// macOS gives an app the user's region with a language the app has. With
/// this key a German user of an English app gets `en_DE`: English words,
/// German separators, date order and currency, as a native app shows them.
/// A bundle that declares no language (no such key, no
/// `CFBundleLocalizations`, no `.lproj` folder), or a program run outside
/// one (`cargo run`), gets the user's own language (`de_DE`), whatever its
/// words are in.
pub const DEVELOPMENT_REGION: &str = "en";

/// The icon's file name in `Contents/Resources`, without its `.icns`.
pub const ICON_NAME: &str = "AppIcon";

/// Every key the template writes, with what sets it.
///
/// A pass-through key (`[package.metadata.kui.bundle.plist]`) may name none
/// of them, whether or not this bundle writes it: the key is the
/// template's, and its own metadata key (when it has one) is checked where
/// a pass-through value would not be.
pub const TEMPLATE_KEYS: &[(&str, &str)] = &[
    (
        "CFBundleDevelopmentRegion",
        "from `development_region`, `en` by default",
    ),
    ("CFBundleDisplayName", "from `name`"),
    ("CFBundleDocumentTypes", "from `document_types`"),
    ("CFBundleExecutable", "the target's name"),
    ("CFBundleIconFile", "from `icon`"),
    ("CFBundleIdentifier", "from `id`"),
    ("CFBundleInfoDictionaryVersion", "always `6.0`"),
    ("CFBundleName", "from `name`"),
    ("CFBundlePackageType", "always `APPL`"),
    (
        "CFBundleShortVersionString",
        "the package's version, as `major.minor.patch`",
    ),
    ("CFBundleURLTypes", "from `url_schemes`"),
    (
        "CFBundleVersion",
        "from `build`, or derived from the package's version",
    ),
    ("LSApplicationCategoryType", "from `category`"),
    (
        "LSMinimumSystemVersion",
        "the binary's own minimum (`minos`), at least KUI's floor, 14.0",
    ),
    ("NSHighResolutionCapable", "always true"),
    (
        "NSLocalNetworkUsageDescription",
        "from `local_network_usage`",
    ),
    ("NSPrincipalClass", "always `NSApplication`"),
    ("NSSupportsAutomaticTermination", "always false"),
    ("NSSupportsSuddenTermination", "always false"),
];

/// What sets `key`, if the template writes it.
pub fn template_key(key: &str) -> Option<&'static str> {
    TEMPLATE_KEYS
        .iter()
        .find_map(|(name, set_by)| (*name == key).then_some(*set_by))
}

/// The `Info.plist` text for `facts`.
///
/// Keys a value does not apply to are left out (no icon, no category, no
/// URL scheme, no document type, no Local Network text) rather than written
/// empty. The pass-through keys follow as given; the metadata reader has
/// refused any of [`TEMPLATE_KEYS`].
pub fn info_plist(facts: &Facts) -> String {
    let mut root: Vec<Entry> = vec![
        entry(
            "CFBundleDevelopmentRegion",
            Value::string(&facts.development_region),
        ),
        entry("CFBundleDisplayName", Value::string(&facts.name)),
        entry("CFBundleExecutable", Value::string(&facts.executable)),
        entry("CFBundleIdentifier", Value::string(&facts.id)),
        entry("CFBundleInfoDictionaryVersion", Value::string("6.0")),
        entry("CFBundleName", Value::string(&facts.name)),
        entry("CFBundlePackageType", Value::string("APPL")),
        entry("CFBundleShortVersionString", Value::string(&facts.version)),
        entry("CFBundleVersion", Value::string(&facts.build)),
        entry(
            "LSMinimumSystemVersion",
            Value::string(&facts.minimum_macos),
        ),
        entry("NSHighResolutionCapable", Value::Bool(true)),
        entry("NSPrincipalClass", Value::string("NSApplication")),
        // The macOS defaults, written down: the OS never ends the process
        // silently, so the app's exit hook (roadmap 1.12) runs on every quit.
        entry("NSSupportsAutomaticTermination", Value::Bool(false)),
        entry("NSSupportsSuddenTermination", Value::Bool(false)),
    ];
    if facts.icon.is_some() {
        root.push(entry("CFBundleIconFile", Value::string(ICON_NAME)));
    }
    if let Some(category) = &facts.category {
        root.push(entry("LSApplicationCategoryType", Value::string(category)));
    }
    if let Some(text) = &facts.local_network_usage {
        root.push(entry("NSLocalNetworkUsageDescription", Value::string(text)));
    }
    if !facts.url_schemes.is_empty() {
        let schemes = facts.url_schemes.iter().map(|s| Value::string(s)).collect();
        root.push(entry(
            "CFBundleURLTypes",
            Value::Array(vec![Value::Dict(vec![
                entry("CFBundleURLName", Value::string(&facts.id)),
                entry("CFBundleURLSchemes", Value::Array(schemes)),
            ])]),
        ));
    }
    if !facts.document_types.is_empty() {
        let types = facts
            .document_types
            .iter()
            .map(|doc| {
                Value::Dict(vec![
                    entry("CFBundleTypeName", Value::string(&doc.name)),
                    entry("CFBundleTypeRole", Value::string(doc.role.as_str())),
                    entry("LSHandlerRank", Value::string(doc.rank.as_str())),
                    entry(
                        "LSItemContentTypes",
                        Value::Array(doc.content_types.iter().map(|t| Value::string(t)).collect()),
                    ),
                ])
            })
            .collect();
        root.push(entry("CFBundleDocumentTypes", Value::Array(types)));
    }
    debug_assert!(
        facts
            .plist
            .iter()
            .all(|(key, _)| template_key(key).is_none()),
        "the metadata reader refuses a pass-through key the template writes"
    );
    root.extend(facts.plist.iter().cloned());
    plist::to_xml(&root)
}

/// The `Contents/PkgInfo` file: the package type and a creator code of
/// four `?`, as Xcode writes for an app with no registered creator.
pub const PKG_INFO: &str = "APPL????";
