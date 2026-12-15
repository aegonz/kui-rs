//! Reading `[package.metadata.kui.bundle]`: the facts each target gets, and
//! a named error for each mistake (the table, the key and the rule).

use std::path::Path;

use kui_bundle::Error;
use kui_bundle::meta::{DocumentType, Facts, Rank, Role, TargetKind, resolve};
use kui_bundle::plist::{self, entry};
use serde_json::{Value, json};

/// One package's entry in `cargo metadata`'s JSON, with `bundle` as its
/// `[package.metadata.kui.bundle]` table. Its manifest is this crate's, so
/// the icon fixture resolves.
fn package(bundle: Value) -> Value {
    json!({
        "name": "ledger",
        "version": "1.2.3",
        "manifest_path": concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
        "targets": [
            { "name": "ledger", "kind": ["bin"] },
            { "name": "menu_edit", "kind": ["example"] },
            { "name": "probe", "kind": ["example"] },
        ],
        "metadata": { "kui": { "bundle": bundle } },
    })
}

fn icon() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png")
}

const TABLE: &str = "ledger: [package.metadata.kui.bundle]";

#[test]
fn a_binary_takes_every_key_of_the_package_table() {
    let facts = resolve(
        &package(json!({
            "id": "dev.kui.ledger",
            "name": "Ledger",
            "icon": "tests/fixtures/icon.png",
            "build": "42",
            "category": "public.app-category.productivity",
            "development_region": "de",
            "url_schemes": ["ledger"],
            "document_types": [
                { "name": "CSV file", "content_types": ["public.comma-separated-values-text"],
                  "role": "Editor", "rank": "Default" },
                { "name": "Text", "content_types": ["public.plain-text"] },
            ],
        })),
        TargetKind::Bin,
        "ledger",
    )
    .expect("resolves");
    assert_eq!(
        facts,
        Facts {
            id: "dev.kui.ledger".to_owned(),
            name: "Ledger".to_owned(),
            executable: "ledger".to_owned(),
            version: "1.2.3".to_owned(),
            build: "42".to_owned(),
            icon: Some(icon()),
            category: Some("public.app-category.productivity".to_owned()),
            development_region: "de".to_owned(),
            url_schemes: vec!["ledger".to_owned()],
            document_types: vec![
                DocumentType {
                    name: "CSV file".to_owned(),
                    role: Role::Editor,
                    rank: Rank::Default,
                    content_types: vec!["public.comma-separated-values-text".to_owned()],
                },
                // Viewer and Alternate when the table names neither: a dev
                // bundle never becomes the default app for a file type.
                DocumentType {
                    name: "Text".to_owned(),
                    role: Role::Viewer,
                    rank: Rank::Alternate,
                    content_types: vec!["public.plain-text".to_owned()],
                },
            ],
            local_network_usage: None,
            plist: Vec::new(),
            minimum_macos: "14.0".to_owned(),
        }
    );
}

#[test]
fn only_the_id_is_required() {
    let facts = resolve(
        &package(json!({ "id": "dev.kui.ledger" })),
        TargetKind::Bin,
        "ledger",
    )
    .expect("resolves");
    assert_eq!(facts.name, "ledger", "the name defaults to the target's");
    assert_eq!(
        facts.build, "1.2.390000",
        "the build derives from the version: patch 3, then 9 for a release"
    );
    assert_eq!(facts.version, "1.2.3");
    assert!(facts.icon.is_none() && facts.category.is_none());
    assert_eq!(
        facts.development_region, "en",
        "an app's words are English unless its table says otherwise"
    );
    assert!(facts.url_schemes.is_empty() && facts.document_types.is_empty());
    assert!(facts.local_network_usage.is_none() && facts.plist.is_empty());
}

/// [`package`] at another version.
fn package_at(version: &str, bundle: Value) -> Value {
    let mut package = package(bundle);
    package["version"] = json!(version);
    package
}

/// A pre-release gives Apple's forms: the short version without the
/// pre-release or the build metadata, and a build that sorts above the
/// stage before it. A binary and an example derive the same build.
#[test]
fn a_pre_release_gives_apples_version_forms() {
    for (version, short, build) in [
        ("1.0.0-alpha.1", "1.0.0", "1.0.10001"),
        ("1.0.0-beta.2", "1.0.0", "1.0.20002"),
        ("1.0.0-rc.10+abc", "1.0.0", "1.0.30010"),
        ("1.0.0", "1.0.0", "1.0.90000"),
        ("0.32.1", "0.32.1", "0.32.190000"),
    ] {
        for (kind, target) in [(TargetKind::Bin, "ledger"), (TargetKind::Example, "probe")] {
            let facts = resolve(
                &package_at(version, json!({ "id": "dev.kui.ledger" })),
                kind,
                target,
            )
            .unwrap_or_else(|error| panic!("{version} {target}: {error}"));
            assert_eq!(
                (facts.version.as_str(), facts.build.as_str()),
                (short, build),
                "{version} {target}"
            );
        }
    }
}

/// A `build` the table sets is the build, whatever the version; an
/// example's own replaces the package's.
#[test]
fn an_explicit_build_wins_over_the_derived_one() {
    let bundle = json!({
        "id": "dev.kui.ledger",
        "build": "7",
        "examples": { "probe": { "build": "1.0.30010" } },
    });
    let app = resolve(
        &package_at("1.0.0-alpha.1", bundle.clone()),
        TargetKind::Bin,
        "ledger",
    )
    .expect("resolves");
    assert_eq!((app.version.as_str(), app.build.as_str()), ("1.0.0", "7"));
    let probe = resolve(
        &package_at("1.0.0-alpha.1", bundle.clone()),
        TargetKind::Example,
        "probe",
    )
    .expect("resolves");
    assert_eq!(probe.build, "1.0.30010", "the example's own build");
    let menu = resolve(
        &package_at("1.0.0-alpha.1", bundle),
        TargetKind::Example,
        "menu_edit",
    )
    .expect("resolves");
    assert_eq!(menu.build, "7", "an example keeps the package's build");
}

/// A pre-release the build cannot encode stops the tool, naming the table,
/// the version and the fix; with a `build` set it bundles.
#[test]
fn a_pre_release_without_a_derived_build_needs_one_set() {
    for (version, why) in [
        ("1.0.0-dev", "alpha.N, beta.N or rc.N"),
        ("1.0.0-alpha", "alpha.N, beta.N or rc.N"),
        ("1.0.0-alpha.10000", "at most 9999"),
    ] {
        for (kind, target) in [(TargetKind::Bin, "ledger"), (TargetKind::Example, "probe")] {
            let error = resolve(
                &package_at(version, json!({ "id": "dev.kui.ledger" })),
                kind,
                target,
            )
            .expect_err(version)
            .to_string();
            assert!(
                error.starts_with(TABLE)
                    && error.contains(&format!("version {version:?}"))
                    && error.contains(why)
                    && error.contains("set `build`"),
                "{version} {target}: {error}"
            );
        }
        let facts = resolve(
            &package_at(version, json!({ "id": "dev.kui.ledger", "build": "12" })),
            TargetKind::Bin,
            "ledger",
        )
        .unwrap_or_else(|error| panic!("{version} with a build: {error}"));
        assert_eq!(
            (facts.version.as_str(), facts.build.as_str()),
            ("1.0.0", "12")
        );
    }
}

/// A version that is not SemVer (cargo never writes one) is refused even
/// with a `build` set: the short version needs it too.
#[test]
fn a_version_that_is_not_semver_is_refused() {
    let error = resolve(
        &package_at("1.0", json!({ "id": "dev.kui.ledger", "build": "1" })),
        TargetKind::Bin,
        "ledger",
    )
    .expect_err("1.0")
    .to_string();
    assert!(
        error.starts_with(TABLE) && error.contains("the package's version \"1.0\": is not SemVer"),
        "{error}"
    );
}

/// A `build` is Apple's form, as the derived one is: one to three integers
/// joined by `.`.
#[test]
fn a_build_is_one_to_three_integers() {
    for build in ["42", "007", "1.0.10001", "0.32.190000"] {
        let facts = resolve(
            &package(json!({ "id": "a.b", "build": build })),
            TargetKind::Bin,
            "ledger",
        )
        .unwrap_or_else(|error| panic!("{build}: {error}"));
        assert_eq!(facts.build, build);
    }
    for build in [
        "1.0.0-alpha.1",
        "1.2.3.4",
        "4a",
        "1..2",
        ".1",
        "1.",
        " 1",
        "-1",
    ] {
        fails(
            &json!({ "id": "a.b", "build": build }),
            TABLE,
            &format!("`build` = {build:?}: a build is one to three"),
        );
        fails(
            &json!({ "id": "a.b", "examples": { "probe": { "build": build } } }),
            "ledger: [package.metadata.kui.bundle.examples.probe]",
            "a build is one to three",
        );
    }
}

/// `development_region` takes a language ID as Xcode writes one, with a
/// region or a script after `-` or `_`.
#[test]
fn the_development_region_takes_language_ids() {
    for language in [
        "en",
        "de",
        "haw",
        "pt-BR",
        "zh-Hans",
        "zh_TW",
        "es-419",
        "sr-Latn-RS",
        "ca-valencia",
        "de-CH-1996",
    ] {
        let facts = resolve(
            &package(json!({ "id": "dev.kui.ledger", "development_region": language })),
            TargetKind::Bin,
            "ledger",
        )
        .expect(language);
        assert_eq!(facts.development_region, language);
    }
}

/// The pass-through table's values arrive as written, each kind as its
/// plist kind, and the Local Network text with them.
#[test]
fn pass_through_keys_and_the_local_network_text_are_read_as_written() {
    let facts = resolve(
        &package(json!({
            "id": "dev.kui.ledger",
            "local_network_usage": "Ledger reads prices from a server on your network.",
            "plist": {
                "LSUIElement": true,
                "NSAppleEventsUsageDescription": "Ledger & <friends>",
                "LSMultipleInstancesProhibited": false,
                "NSAppTransportSecurity.Level": -3,
                "LSArchitecturePriority": ["arm64", "x86_64"],
                "UIEmpty": [],
            },
        })),
        TargetKind::Bin,
        "ledger",
    )
    .expect("resolves");
    assert_eq!(
        facts.local_network_usage.as_deref(),
        Some("Ledger reads prices from a server on your network.")
    );
    let mut got = facts.plist;
    got.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        got,
        [
            entry(
                "LSArchitecturePriority",
                plist::Value::Array(vec![
                    plist::Value::string("arm64"),
                    plist::Value::string("x86_64")
                ])
            ),
            entry("LSMultipleInstancesProhibited", plist::Value::Bool(false)),
            entry("LSUIElement", plist::Value::Bool(true)),
            entry("NSAppTransportSecurity.Level", plist::Value::Integer(-3)),
            entry(
                "NSAppleEventsUsageDescription",
                plist::Value::string("Ledger & <friends>")
            ),
            entry("UIEmpty", plist::Value::Array(Vec::new())),
        ]
    );
}

/// An example takes the package's pass-through keys and Local Network text
/// unless its own table sets them, which replaces them whole.
#[test]
fn an_example_inherits_the_pass_through_table_unless_it_sets_its_own() {
    let bundle = json!({
        "id": "dev.kui.ledger",
        "local_network_usage": "the app's",
        "plist": { "LSUIElement": true, "NSFoo": "x" },
        "examples": {
            "probe": { "local_network_usage": "the probe's", "plist": { "NSBar": 1 } },
        },
    });
    let inherited =
        resolve(&package(bundle.clone()), TargetKind::Example, "menu_edit").expect("menu_edit");
    assert_eq!(inherited.local_network_usage.as_deref(), Some("the app's"));
    assert_eq!(inherited.plist.len(), 2);
    let own = resolve(&package(bundle), TargetKind::Example, "probe").expect("probe");
    assert_eq!(own.local_network_usage.as_deref(), Some("the probe's"));
    assert_eq!(own.plist, [entry("NSBar", plist::Value::Integer(1))]);
}

const PLIST_TABLE: &str = "ledger: [package.metadata.kui.bundle.plist]";

/// A pass-through key the template writes is refused by name, with what
/// sets it, whether or not this bundle writes it; so is every value kind
/// the template cannot write as given.
#[test]
fn pass_through_mistakes_name_the_key() {
    let pass = |keys: Value| json!({ "id": "a.b", "plist": keys });
    for (key, set_by) in [
        ("CFBundleIdentifier", "from `id`"),
        (
            "LSMinimumSystemVersion",
            "the binary's own minimum (`minos`), at least KUI's floor, 14.0",
        ),
        ("CFBundleURLTypes", "from `url_schemes`"),
        ("CFBundleIconFile", "from `icon`"),
        (
            "NSLocalNetworkUsageDescription",
            "from `local_network_usage`",
        ),
        (
            "CFBundleDevelopmentRegion",
            "from `development_region`, `en` by default",
        ),
        ("NSSupportsSuddenTermination", "always false"),
    ] {
        fails(
            &pass(json!({ key: "x" })),
            PLIST_TABLE,
            &format!("`{key}` is the template's ({set_by}); a pass-through key may not set it"),
        );
    }
    let kinds = "must be a string, a boolean, an integer or an array of strings";
    fails(
        &pass(json!({ "NSFoo": 1.5 })),
        PLIST_TABLE,
        &format!("`NSFoo` {kinds}"),
    );
    fails(&pass(json!({ "NSFoo": { "a": 1 } })), PLIST_TABLE, kinds);
    fails(&pass(json!({ "NSFoo": [1] })), PLIST_TABLE, kinds);
    fails(&pass(json!({ "NSFoo": [["a"]] })), PLIST_TABLE, kinds);
    fails(&pass(json!({ "NSFoo": null })), PLIST_TABLE, kinds);
    fails(&pass(json!({ "NSFoo": u64::MAX })), PLIST_TABLE, kinds);
    fails(
        &pass(json!({ "NSFoo": "a\u{1}" })),
        PLIST_TABLE,
        "`NSFoo` = \"a\\u{1}\": control characters",
    );
    fails(
        &pass(json!({ "NSFoo": ["ok", "a\u{1}"] })),
        PLIST_TABLE,
        "control characters",
    );
    fails(
        &pass(json!({ "NS Foo": "x" })),
        PLIST_TABLE,
        "`NS Foo` = \"NS Foo\": an Info.plist key is printable ASCII",
    );
    fails(
        &pass(json!({ "NSFoé": "x" })),
        PLIST_TABLE,
        "printable ASCII",
    );
    fails(&pass(json!({ "": "x" })), PLIST_TABLE, "printable ASCII");
    fails(
        &json!({ "id": "a.b", "plist": ["NSFoo"] }),
        TABLE,
        "`plist` must be a table of Info.plist keys",
    );
    fails(
        &json!({ "id": "a.b", "local_network_usage": " " }),
        TABLE,
        "`local_network_usage` = \" \": the Local Network prompt's text",
    );
    fails(
        &json!({ "id": "a.b", "local_network_usage": true }),
        TABLE,
        "`local_network_usage` must be a string",
    );
    fails(
        &json!({ "id": "a.b", "examples": { "probe": { "plist": { "CFBundleName": "x" } } } }),
        "ledger: [package.metadata.kui.bundle.examples.probe.plist]",
        "`CFBundleName` is the template's",
    );
}

/// An example gets its own id and name, keeps the app's look and build, and
/// claims none of the app's schemes or file types.
#[test]
fn an_example_derives_its_id_and_claims_nothing_of_the_apps() {
    let facts = resolve(
        &package(json!({
            "id": "dev.kui.ledger",
            "name": "Ledger",
            "icon": "tests/fixtures/icon.png",
            "build": "42",
            "category": "public.app-category.productivity",
            "development_region": "fr",
            "url_schemes": ["ledger"],
            "document_types": [{ "name": "CSV", "content_types": ["public.data"] }],
        })),
        TargetKind::Example,
        "menu_edit",
    )
    .expect("resolves");
    assert_eq!(facts.id, "dev.kui.ledger.menu-edit");
    assert_eq!(facts.name, "menu_edit");
    assert_eq!(facts.executable, "menu_edit");
    assert_eq!(facts.build, "42");
    assert_eq!(facts.icon, Some(icon()));
    assert_eq!(
        facts.category.as_deref(),
        Some("public.app-category.productivity")
    );
    assert_eq!(facts.development_region, "fr", "the app's language");
    assert!(facts.url_schemes.is_empty() && facts.document_types.is_empty());
}

#[test]
fn an_examples_own_table_overrides_what_it_names() {
    let bundle = json!({
        "id": "dev.kui.ledger",
        "url_schemes": ["ledger"],
        "examples": {
            "probe": { "id": "dev.kui.probe", "name": "Probe", "url_schemes": ["kui-probe"],
                       "development_region": "zh-Hans" },
        },
    });
    let probe = resolve(&package(bundle.clone()), TargetKind::Example, "probe").expect("probe");
    assert_eq!(probe.id, "dev.kui.probe");
    assert_eq!(probe.name, "Probe");
    assert_eq!(probe.url_schemes, ["kui-probe"]);
    assert_eq!(probe.development_region, "zh-Hans");
    // Another example and the binary are untouched by it.
    let other = resolve(&package(bundle.clone()), TargetKind::Example, "menu_edit").expect("other");
    assert_eq!(other.id, "dev.kui.ledger.menu-edit");
    assert_eq!(other.development_region, "en");
    let bin = resolve(&package(bundle), TargetKind::Bin, "ledger").expect("bin");
    assert_eq!(bin.url_schemes, ["ledger"]);
    assert_eq!(bin.development_region, "en");
}

/// `bundle` resolved for the binary must fail, and its message must name
/// the table and contain `expected`.
#[track_caller]
fn fails(bundle: &Value, table: &str, expected: &str) {
    let error = resolve(&package(bundle.clone()), TargetKind::Bin, "ledger")
        .expect_err(&bundle.to_string())
        .to_string();
    assert!(
        error.starts_with(table) && error.contains(expected),
        "{bundle} gave `{error}`; wanted `{table}...{expected}`"
    );
}

#[test]
fn a_package_without_the_table_is_told_what_to_add() {
    let mut bare = package(json!({}));
    bare["metadata"] = Value::Null;
    let error = resolve(&bare, TargetKind::Bin, "ledger").expect_err("no table");
    assert!(matches!(error, Error::NoTable { ref package } if package == "ledger"));
    assert!(
        error
            .to_string()
            .contains("has no [package.metadata.kui.bundle] table")
    );
    let not_a_table = resolve(&package(json!("x")), TargetKind::Bin, "ledger")
        .expect_err("a string")
        .to_string();
    assert_eq!(
        not_a_table,
        "ledger: [package.metadata.kui]: `bundle` must be a table"
    );
}

#[test]
fn keys_are_named_when_missing_unknown_or_of_the_wrong_type() {
    fails(&json!({ "name": "Ledger" }), TABLE, "`id` is required");
    fails(
        &json!({ "id": "a.b", "idd": "a.b" }),
        TABLE,
        "unknown key `idd` (known keys: build, category, development_region, document_types, \
         examples, icon, id, local_network_usage, name, plist, url_schemes)",
    );
    fails(&json!({ "id": 5 }), TABLE, "`id` must be a string");
    fails(
        &json!({ "id": "a.b", "url_schemes": "ledger" }),
        TABLE,
        "`url_schemes` must be an array of strings",
    );
    fails(
        &json!({ "id": "a.b", "url_schemes": [1] }),
        TABLE,
        "`url_schemes` must be an array of strings",
    );
    fails(
        &json!({ "id": "a.b", "document_types": {} }),
        TABLE,
        "`document_types` must be an array of tables",
    );
    fails(
        &json!({ "id": "a.b", "examples": [] }),
        TABLE,
        "`examples` must be a table of example tables",
    );
}

#[test]
fn values_that_break_a_rule_are_named_with_the_rule() {
    let rules = [
        (
            json!({ "id": "dev.kui ledger" }),
            "`id` = \"dev.kui ledger\": a bundle id is",
        ),
        (
            json!({ "id": "dev..kui" }),
            "`id` = \"dev..kui\": a bundle id is",
        ),
        (
            json!({ "id": "dev_kui" }),
            "`id` = \"dev_kui\": a bundle id is",
        ),
        (
            json!({ "id": "a.b", "name": "a/b" }),
            "`name` = \"a/b\": the name is",
        ),
        (
            json!({ "id": "a.b", "name": ".hidden" }),
            "`name` = \".hidden\"",
        ),
        (json!({ "id": "a.b", "name": "" }), "`name` = \"\""),
        (json!({ "id": "a.b", "name": " " }), "`name` = \" \""),
        (
            json!({ "id": "a.b", "name": "Ledger " }),
            "no space at either end",
        ),
        (
            json!({ "id": "a.b", "url_schemes": ["ok", "a\u{7}"] }),
            "`url_schemes` = \"a\\u{7}\": control characters",
        ),
        (
            json!({ "id": "a.b", "name": "a\u{7}b" }),
            "control characters",
        ),
        (
            json!({ "id": "a.b", "build": "" }),
            "`build` = \"\": must not be empty",
        ),
        (
            json!({ "id": "a.b", "category": "productivity" }),
            "a category is `public.app-category.",
        ),
        (
            json!({ "id": "a.b", "url_schemes": ["Ledger"] }),
            "`url_schemes` = \"Ledger\": a URL scheme",
        ),
        (
            json!({ "id": "a.b", "url_schemes": ["1ab"] }),
            "a URL scheme is a lowercase letter",
        ),
        (
            json!({ "id": "a.b", "url_schemes": ["https"] }),
            "may not claim a scheme",
        ),
        (
            json!({ "id": "a.b", "icon": "icon.jpg" }),
            "an icon is a `.png`",
        ),
        (
            json!({ "id": "a.b", "development_region": "English" }),
            "`development_region` = \"English\": a language ID is",
        ),
        (
            json!({ "id": "a.b", "development_region": "EN" }),
            "a language ID is",
        ),
        (
            json!({ "id": "a.b", "development_region": "e" }),
            "a language ID is",
        ),
        (
            json!({ "id": "a.b", "development_region": "" }),
            "a language ID is",
        ),
        (
            json!({ "id": "a.b", "development_region": "pt-" }),
            "a language ID is",
        ),
        (
            json!({ "id": "a.b", "development_region": "en US" }),
            "a language ID is",
        ),
        (
            json!({ "id": "a.b", "development_region": "de-latn-abcdefghi" }),
            "a language ID is",
        ),
        (
            json!({ "id": "a.b", "development_region": "pt-B" }),
            "`development_region` = \"pt-B\": a language ID is a lowercase language code of \
             two or three letters, then any subtags of two to eight letters and digits",
        ),
        (
            json!({ "id": "a.b", "development_region": "en-u-ca" }),
            "subtags of two to eight letters and digits",
        ),
        (
            json!({ "id": "a.b", "development_region": "x-private" }),
            "a language ID is",
        ),
        (
            json!({ "id": "a.b", "development_region": 5 }),
            "`development_region` must be a string",
        ),
        (
            json!({ "id": "a.b", "icon": "missing.png" }),
            "no file at that path",
        ),
    ];
    for (bundle, expected) in rules {
        fails(&bundle, TABLE, expected);
    }
}

#[test]
fn document_type_mistakes_name_the_entry() {
    let entry = "ledger: [package.metadata.kui.bundle] document_types[0]";
    let doc = |d: Value| json!({ "id": "a.b", "document_types": [d] });
    fails(
        &doc(json!({ "content_types": ["public.data"] })),
        entry,
        "`name` is required",
    );
    fails(
        &doc(json!({ "name": "CSV" })),
        entry,
        "`content_types` is required",
    );
    fails(
        &doc(json!({ "name": "CSV", "content_types": [] })),
        entry,
        "name at least one content type",
    );
    fails(
        &doc(json!({ "name": "CSV", "content_types": ["public data"] })),
        entry,
        "a content type (UTI) is",
    );
    fails(
        &doc(json!({ "name": "CSV", "content_types": ["public.data"], "role": "Owner" })),
        entry,
        "a role is one of Editor, Viewer, Shell, None",
    );
    fails(
        &doc(json!({ "name": "CSV", "content_types": ["public.data"], "rank": "Primary" })),
        entry,
        "a rank is one of Owner, Default, Alternate, None",
    );
    fails(
        &doc(json!({ "name": "CSV", "content_types": ["public.data"], "extensions": ["csv"] })),
        entry,
        "unknown key `extensions` (known keys: content_types, name, rank, role)",
    );
    fails(
        &doc(json!("CSV")),
        TABLE,
        "`document_types[0]` must be a table with `name` and `content_types`",
    );
}

#[test]
fn example_table_mistakes_name_the_example() {
    fails(
        &json!({ "id": "a.b", "examples": { "nope": {} } }),
        TABLE,
        "`examples` = \"nope\": the package has no example of that name",
    );
    fails(
        &json!({ "id": "a.b", "examples": { "probe": "x" } }),
        TABLE,
        "`examples.probe` must be a table",
    );
    // An example's table is checked even when the binary is bundled.
    fails(
        &json!({ "id": "a.b", "examples": { "probe": { "examples": {} } } }),
        "ledger: [package.metadata.kui.bundle.examples.probe]",
        "unknown key `examples`",
    );
    fails(
        &json!({ "id": "a.b", "examples": { "probe": { "url_schemes": ["HTTP"] } } }),
        "ledger: [package.metadata.kui.bundle.examples.probe]",
        "a URL scheme",
    );
}
