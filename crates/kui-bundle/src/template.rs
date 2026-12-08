//! The Info.plist template: which keys a KUI dev bundle carries and why.

use crate::meta::Facts;
use crate::plist::{self, Value};

/// KUI's macOS floor, written as `LSMinimumSystemVersion`.
///
/// It is the same value as `MACOSX_DEPLOYMENT_TARGET` in the workspace's
/// `.cargo/config.toml`, which gives every KUI binary its `minos` (a test
/// holds the two equal).
pub const MINIMUM_MACOS: &str = "14.0";

/// The icon's file name in `Contents/Resources`, without its `.icns`.
pub const ICON_NAME: &str = "AppIcon";

/// The `Info.plist` text for `facts`. Keys a value does not apply to are left
/// out (no icon, no category, no URL scheme, no document type) rather than
/// written empty.
pub fn info_plist(facts: &Facts) -> String {
    let mut root: Vec<(&'static str, Value)> = vec![
        ("CFBundleDevelopmentRegion", Value::string("en")),
        ("CFBundleDisplayName", Value::string(&facts.name)),
        ("CFBundleExecutable", Value::string(&facts.executable)),
        ("CFBundleIdentifier", Value::string(&facts.id)),
        ("CFBundleInfoDictionaryVersion", Value::string("6.0")),
        ("CFBundleName", Value::string(&facts.name)),
        ("CFBundlePackageType", Value::string("APPL")),
        ("CFBundleShortVersionString", Value::string(&facts.version)),
        ("CFBundleVersion", Value::string(&facts.build)),
        ("LSMinimumSystemVersion", Value::string(MINIMUM_MACOS)),
        ("NSHighResolutionCapable", Value::Bool(true)),
        ("NSPrincipalClass", Value::string("NSApplication")),
        // The macOS defaults, written down: the OS never ends the process
        // silently, so the app's exit hook (roadmap 1.12) runs on every quit.
        ("NSSupportsAutomaticTermination", Value::Bool(false)),
        ("NSSupportsSuddenTermination", Value::Bool(false)),
    ];
    if facts.icon.is_some() {
        root.push(("CFBundleIconFile", Value::string(ICON_NAME)));
    }
    if let Some(category) = &facts.category {
        root.push(("LSApplicationCategoryType", Value::string(category)));
    }
    if !facts.url_schemes.is_empty() {
        let schemes = facts.url_schemes.iter().map(|s| Value::string(s)).collect();
        root.push((
            "CFBundleURLTypes",
            Value::Array(vec![Value::Dict(vec![
                ("CFBundleURLName", Value::string(&facts.id)),
                ("CFBundleURLSchemes", Value::Array(schemes)),
            ])]),
        ));
    }
    if !facts.document_types.is_empty() {
        let types = facts
            .document_types
            .iter()
            .map(|doc| {
                Value::Dict(vec![
                    ("CFBundleTypeName", Value::string(&doc.name)),
                    ("CFBundleTypeRole", Value::string(doc.role.as_str())),
                    ("LSHandlerRank", Value::string(doc.rank.as_str())),
                    (
                        "LSItemContentTypes",
                        Value::Array(doc.content_types.iter().map(|t| Value::string(t)).collect()),
                    ),
                ])
            })
            .collect();
        root.push(("CFBundleDocumentTypes", Value::Array(types)));
    }
    plist::to_xml(&root)
}

/// The `Contents/PkgInfo` file: the package type and a creator code of
/// four `?`, as Xcode writes for an app with no registered creator.
pub const PKG_INFO: &str = "APPL????";
