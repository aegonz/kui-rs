//! Reading `[package.metadata.kui.bundle]`: the facts each target gets, and
//! a named error for each mistake (the table, the key and the rule).

use std::path::Path;

use kui_bundle::Error;
use kui_bundle::meta::{DocumentType, Facts, Rank, Role, TargetKind, resolve};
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
            "category": "public.app-category.finance",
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
            category: Some("public.app-category.finance".to_owned()),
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
    assert_eq!(facts.build, "1.2.3", "the build defaults to the version");
    assert_eq!(facts.version, "1.2.3");
    assert!(facts.icon.is_none() && facts.category.is_none());
    assert!(facts.url_schemes.is_empty() && facts.document_types.is_empty());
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
            "category": "public.app-category.finance",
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
        Some("public.app-category.finance")
    );
    assert!(facts.url_schemes.is_empty() && facts.document_types.is_empty());
}

#[test]
fn an_examples_own_table_overrides_what_it_names() {
    let bundle = json!({
        "id": "dev.kui.ledger",
        "url_schemes": ["ledger"],
        "examples": {
            "probe": { "id": "dev.kui.probe", "name": "Probe", "url_schemes": ["kui-probe"] },
        },
    });
    let probe = resolve(&package(bundle.clone()), TargetKind::Example, "probe").expect("probe");
    assert_eq!(probe.id, "dev.kui.probe");
    assert_eq!(probe.name, "Probe");
    assert_eq!(probe.url_schemes, ["kui-probe"]);
    // Another example and the binary are untouched by it.
    let other = resolve(&package(bundle.clone()), TargetKind::Example, "menu_edit").expect("other");
    assert_eq!(other.id, "dev.kui.ledger.menu-edit");
    let bin = resolve(&package(bundle), TargetKind::Bin, "ledger").expect("bin");
    assert_eq!(bin.url_schemes, ["ledger"]);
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
        "unknown key `idd` (known keys: build, category, document_types, examples, icon, id, name, \
         url_schemes)",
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
            json!({ "id": "a.b", "category": "finance" }),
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
