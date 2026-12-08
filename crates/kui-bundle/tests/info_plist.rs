//! The Info.plist template, as golden text: every key, the escaping, the
//! URL-type and document-type arrays, and the minimum-version key, which
//! must equal the workspace's `MACOSX_DEPLOYMENT_TARGET`.

use std::path::{Path, PathBuf};

use kui_bundle::meta::{DocumentType, Facts, Rank, Role};
use kui_bundle::template::{MINIMUM_MACOS, info_plist};

fn minimal() -> Facts {
    Facts {
        id: "dev.kui.example".to_owned(),
        name: "Example".to_owned(),
        executable: "example".to_owned(),
        version: "0.1.0".to_owned(),
        build: "0.1.0".to_owned(),
        icon: None,
        category: None,
        url_schemes: Vec::new(),
        document_types: Vec::new(),
    }
}

const MINIMAL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
\t<key>CFBundleDevelopmentRegion</key>
\t<string>en</string>
\t<key>CFBundleDisplayName</key>
\t<string>Example</string>
\t<key>CFBundleExecutable</key>
\t<string>example</string>
\t<key>CFBundleIdentifier</key>
\t<string>dev.kui.example</string>
\t<key>CFBundleInfoDictionaryVersion</key>
\t<string>6.0</string>
\t<key>CFBundleName</key>
\t<string>Example</string>
\t<key>CFBundlePackageType</key>
\t<string>APPL</string>
\t<key>CFBundleShortVersionString</key>
\t<string>0.1.0</string>
\t<key>CFBundleVersion</key>
\t<string>0.1.0</string>
\t<key>LSMinimumSystemVersion</key>
\t<string>14.0</string>
\t<key>NSHighResolutionCapable</key>
\t<true/>
\t<key>NSPrincipalClass</key>
\t<string>NSApplication</string>
\t<key>NSSupportsAutomaticTermination</key>
\t<false/>
\t<key>NSSupportsSuddenTermination</key>
\t<false/>
</dict>
</plist>
";

#[test]
fn a_minimal_bundle_writes_the_template_and_nothing_else() {
    assert_eq!(info_plist(&minimal()), MINIMAL);
}

fn full() -> Facts {
    Facts {
        id: "dev.kui.ledger".to_owned(),
        name: "Ledger & <Debts>".to_owned(),
        executable: "ledger".to_owned(),
        version: "1.2.3".to_owned(),
        build: "42".to_owned(),
        icon: Some(PathBuf::from("/icon.png")),
        category: Some("public.app-category.finance".to_owned()),
        url_schemes: vec!["ledger".to_owned(), "ledger-dev".to_owned()],
        document_types: vec![
            DocumentType {
                name: "CSV file".to_owned(),
                role: Role::Editor,
                rank: Rank::Alternate,
                content_types: vec!["public.comma-separated-values-text".to_owned()],
            },
            DocumentType {
                name: "OFX statement".to_owned(),
                role: Role::Viewer,
                rank: Rank::Owner,
                content_types: vec!["com.example.ofx".to_owned(), "com.example.qfx".to_owned()],
            },
        ],
    }
}

const FULL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
\t<key>CFBundleDevelopmentRegion</key>
\t<string>en</string>
\t<key>CFBundleDisplayName</key>
\t<string>Ledger &amp; &lt;Debts&gt;</string>
\t<key>CFBundleDocumentTypes</key>
\t<array>
\t\t<dict>
\t\t\t<key>CFBundleTypeName</key>
\t\t\t<string>CSV file</string>
\t\t\t<key>CFBundleTypeRole</key>
\t\t\t<string>Editor</string>
\t\t\t<key>LSHandlerRank</key>
\t\t\t<string>Alternate</string>
\t\t\t<key>LSItemContentTypes</key>
\t\t\t<array>
\t\t\t\t<string>public.comma-separated-values-text</string>
\t\t\t</array>
\t\t</dict>
\t\t<dict>
\t\t\t<key>CFBundleTypeName</key>
\t\t\t<string>OFX statement</string>
\t\t\t<key>CFBundleTypeRole</key>
\t\t\t<string>Viewer</string>
\t\t\t<key>LSHandlerRank</key>
\t\t\t<string>Owner</string>
\t\t\t<key>LSItemContentTypes</key>
\t\t\t<array>
\t\t\t\t<string>com.example.ofx</string>
\t\t\t\t<string>com.example.qfx</string>
\t\t\t</array>
\t\t</dict>
\t</array>
\t<key>CFBundleExecutable</key>
\t<string>ledger</string>
\t<key>CFBundleIconFile</key>
\t<string>AppIcon</string>
\t<key>CFBundleIdentifier</key>
\t<string>dev.kui.ledger</string>
\t<key>CFBundleInfoDictionaryVersion</key>
\t<string>6.0</string>
\t<key>CFBundleName</key>
\t<string>Ledger &amp; &lt;Debts&gt;</string>
\t<key>CFBundlePackageType</key>
\t<string>APPL</string>
\t<key>CFBundleShortVersionString</key>
\t<string>1.2.3</string>
\t<key>CFBundleURLTypes</key>
\t<array>
\t\t<dict>
\t\t\t<key>CFBundleURLName</key>
\t\t\t<string>dev.kui.ledger</string>
\t\t\t<key>CFBundleURLSchemes</key>
\t\t\t<array>
\t\t\t\t<string>ledger</string>
\t\t\t\t<string>ledger-dev</string>
\t\t\t</array>
\t\t</dict>
\t</array>
\t<key>CFBundleVersion</key>
\t<string>42</string>
\t<key>LSApplicationCategoryType</key>
\t<string>public.app-category.finance</string>
\t<key>LSMinimumSystemVersion</key>
\t<string>14.0</string>
\t<key>NSHighResolutionCapable</key>
\t<true/>
\t<key>NSPrincipalClass</key>
\t<string>NSApplication</string>
\t<key>NSSupportsAutomaticTermination</key>
\t<false/>
\t<key>NSSupportsSuddenTermination</key>
\t<false/>
</dict>
</plist>
";

#[test]
fn every_key_with_the_url_and_document_type_arrays() {
    assert_eq!(info_plist(&full()), FULL);
}

/// The markup characters reach the file escaped wherever they appear, and
/// quotes and non-ASCII text pass through as they are.
#[test]
fn text_is_escaped_in_every_string() {
    let mut facts = minimal();
    facts.name = "A&B <C> \"D\" 'É'".to_owned();
    facts.build = "1<2".to_owned();
    facts.document_types = vec![DocumentType {
        name: "Tom & Jerry's <file>".to_owned(),
        role: Role::Viewer,
        rank: Rank::Alternate,
        content_types: vec!["public.data".to_owned()],
    }];
    let xml = info_plist(&facts);
    assert!(xml.contains("<string>A&amp;B &lt;C&gt; \"D\" 'É'</string>"));
    assert!(xml.contains("<string>1&lt;2</string>"));
    assert!(xml.contains("<string>Tom &amp; Jerry's &lt;file&gt;</string>"));
    // Every `&` in the text starts an entity, and no raw `<` sits inside a
    // string: an unescaped one would end the element early.
    for line in xml.lines().filter(|l| l.contains("<string>")) {
        let inner = line
            .trim()
            .strip_prefix("<string>")
            .and_then(|l| l.strip_suffix("</string>"))
            .expect("one string per line");
        assert!(!inner.contains(['<', '>']), "unescaped markup in {line}");
        for (at, _) in inner.match_indices('&') {
            let rest = &inner[at..];
            assert!(
                rest.starts_with("&amp;") || rest.starts_with("&lt;") || rest.starts_with("&gt;"),
                "a bare `&` in {line}"
            );
        }
    }
}

/// The minimum-version key is written for every bundle, with KUI's floor.
#[test]
fn every_bundle_carries_the_minimum_macos_version() {
    let key = "\t<key>LSMinimumSystemVersion</key>\n\t<string>14.0</string>\n";
    assert!(info_plist(&minimal()).contains(key));
    assert!(info_plist(&full()).contains(key));
    assert_eq!(MINIMUM_MACOS, "14.0");
}

/// `LSMinimumSystemVersion` and the `minos` every KUI binary carries come
/// from one number: the workspace's `MACOSX_DEPLOYMENT_TARGET`. A floor
/// moved in `.cargo/config.toml` alone would make bundles the loader
/// refuses on the machines the plist admits.
#[test]
fn the_minimum_version_is_the_workspaces_deployment_target() {
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cargo/config.toml");
    let text = std::fs::read_to_string(&config).expect("read the workspace's .cargo/config.toml");
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("MACOSX_DEPLOYMENT_TARGET"))
        .expect("the config sets MACOSX_DEPLOYMENT_TARGET");
    let value = line
        .split_once("value = \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(value, _)| value)
        .expect("MACOSX_DEPLOYMENT_TARGET = { value = \"..\" }");
    assert_eq!(value, MINIMUM_MACOS);
}
