//! Migrations: the chain, the original kept aside, a refusal, the rules.

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Layout, TempDir, bytes, envelope_bytes, envelope_of, open, plant, save, wrote};
use crate::{MigrateError, Migration, OpenError, Opened, Persisted, Store, StoreOptions, Why};

fn v1_file() -> Vec<u8> {
    envelope_bytes("layout", 1, &json!({"size": 12}))
}

fn migrated() -> Layout {
    Layout {
        font_size: 12,
        columns: vec![120, 80],
    }
}

/// A version 1 file loads as version 3 through both steps, and
/// the next save writes version 3, which then loads as it is.
#[test]
fn migration_chain() {
    let dir = TempDir::new("chain");
    plant(&dir, "layout.json", &v1_file());
    {
        let (store, opened) = open::<Layout>(&dir);
        assert_eq!(opened, Opened::Migrated { from: 1 });
        assert_eq!(store.read(Clone::clone), migrated());
        store.update(|layout| layout.font_size = 13);
        assert!(wrote(&store));
    }
    assert_eq!(envelope_of(&dir, "layout.json")["version"], 3);
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(store.read(|layout| layout.font_size), 13);
}

/// After a migration and two saves (the second replaces the
/// `.bak` the first made of the original), `layout.v1.json` still holds
/// the original's bytes. A later migration from the same version keeps the
/// first original.
#[test]
fn migration_keeps_original() {
    let dir = TempDir::new("keeps-original");
    let original = v1_file();
    plant(&dir, "layout.json", &original);
    {
        let (store, _) = open::<Layout>(&dir);
        assert!(!dir.file("layout.v1.json").exists(), "kept before any save");
        store.update(|layout| layout.font_size = 13);
        assert!(wrote(&store));
        store.update(|layout| layout.font_size = 14);
        assert!(wrote(&store));
    }
    assert_eq!(envelope_of(&dir, "layout.json.bak")["version"], 3);
    assert_eq!(bytes(&dir, "layout.v1.json"), original);

    let second = envelope_bytes("layout", 1, &json!({"size": 30}));
    plant(&dir, "layout.json", &second);
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Migrated { from: 1 });
    save(&store, migrated());
    assert_eq!(bytes(&dir, "layout.v1.json"), original);
}

/// An older `.bak` behind a bad file is migrated too, and the `.bak` is
/// what is kept aside.
#[test]
fn a_migrated_bak_is_kept_aside() {
    let dir = TempDir::new("bak-aside");
    plant(&dir, "layout.json", b"torn");
    plant(&dir, "layout.json.bak", &v1_file());
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::FromBackup(Why::Corrupt));
    assert_eq!(store.read(Clone::clone), migrated());
    save(&store, migrated());
    assert_eq!(bytes(&dir, "layout.v1.json"), v1_file());
}

fn refused(from: u32, message: &str) -> Why {
    Why::Refused {
        from,
        error: MigrateError::new(message),
    }
}

/// A migration that refuses the file makes it a bad file: renamed to
/// `.bad`, and the `.bak` or the default loads. The store says which step
/// refused it and what the step said, of the main file and of a `.bak`.
#[test]
fn a_refused_migration_is_a_bad_file() {
    let dir = TempDir::new("refused");
    let file = envelope_bytes("layout", 1, &json!({"no_size": true}));
    plant(&dir, "layout.json", &file);
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Defaulted(refused(1, "no size")));
    assert_eq!(store.read(Clone::clone), Layout::default());
    assert_eq!(bytes(&dir, "layout.json.bad"), file);

    // The second step refuses a version 2 file; a good `.bak` loads.
    let dir = TempDir::new("refused-second");
    plant(
        &dir,
        "layout.json",
        &envelope_bytes("layout", 2, &json!([1])),
    );
    plant(&dir, "layout.json.bak", &v1_file());
    let (_store, opened) = open::<Layout>(&dir);
    assert_eq!(
        opened,
        Opened::FromBackup(refused(2, "the value is not an object"))
    );

    // With no main file, the `.bak`'s own reason.
    let dir = TempDir::new("refused-bak");
    plant(&dir, "layout.json.bak", &file);
    let (_store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Defaulted(refused(1, "no size")));

    // With both files bad, the main file's reason, whichever it is.
    let dir = TempDir::new("refused-main-torn-bak");
    plant(&dir, "layout.json", &file);
    plant(&dir, "layout.json.bak", b"{\"kui_persist\": 1, \"na");
    let (_store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Defaulted(refused(1, "no size")));
    let dir = TempDir::new("torn-main-refused-bak");
    plant(&dir, "layout.json", b"{\"kui_persist\": 1, \"na");
    plant(&dir, "layout.json.bak", &file);
    let (_store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::Corrupt));

    // A version 1 file that the first step takes and the second refuses:
    // `from` names the refusing step, not the file's version.
    let dir = TempDir::new("refused-later");
    plant(
        &dir,
        "picky.json",
        &envelope_bytes("picky", 1, &json!({"size": 1})),
    );
    let (_store, opened) = open::<Picky>(&dir);
    assert_eq!(opened, Opened::Defaulted(refused(2, "step two")));
}

/// A store whose second step refuses every file.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Picky {
    size: u32,
}

impl Persisted for Picky {
    const NAME: &'static str = "picky";
    const VERSION: u32 = 3;

    fn migrations() -> &'static [Migration] {
        &[|_| Ok(()), |_| Err(MigrateError::new("step two"))]
    }
}

/// A store holding a number past 64 bits, with one empty migration.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Wide {
    id: u128,
    low: i128,
}

impl Persisted for Wide {
    const NAME: &'static str = "wide";
    const VERSION: u32 = 2;

    fn migrations() -> &'static [Migration] {
        &[|_| Ok(())]
    }
}

/// The limit `Persisted`'s docs state: a number past 64 bits (a large
/// `u128`, a low `i128`) loads from a file the store wrote (read straight
/// into the type), but not through a `serde_json::Value`, which an older
/// file and a file with `data` first are read through: there it is a
/// float, and the file is bad.
#[test]
fn a_number_past_64_bits_loads_only_straight_into_the_type() {
    let dir = TempDir::new("wide");
    let wide = || Wide {
        id: u128::MAX,
        low: i128::MIN,
    };
    {
        let (store, _) = open::<Wide>(&dir);
        save(&store, wide());
    }
    let (store, opened) = open::<Wide>(&dir);
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(store.read(|w| (w.id, w.low)), (wide().id, wide().low));
    drop(store);

    // The control: the same files with small numbers load.
    let data_first = |id: &str, low: &str| {
        format!(
            "{{\"data\": {{\"id\": {id}, \"low\": {low}}}, \"kui_persist\": 1, \"name\": \"wide\", \"version\": 2, \"written_unix\": 0}}"
        )
    };
    let older = |id: &str, low: &str| {
        format!(
            "{{\"kui_persist\": 1, \"name\": \"wide\", \"version\": 1, \"written_unix\": 0, \"data\": {{\"id\": {id}, \"low\": {low}}}}}"
        )
    };
    let (max, min) = (u128::MAX.to_string(), i128::MIN.to_string());
    let corrupt = Opened::Defaulted(Why::Corrupt);
    let cases = [
        ("data-first", data_first("7", "-7"), Opened::Loaded),
        ("older", older("7", "-7"), Opened::Migrated { from: 1 }),
        ("data-first-max", data_first(&max, "-7"), corrupt.clone()),
        ("data-first-min", data_first("7", &min), corrupt.clone()),
        ("older-max", older(&max, "-7"), corrupt.clone()),
        ("older-min", older("7", &min), corrupt),
    ];
    for (tag, file, expected) in cases {
        let dir = TempDir::new(tag);
        plant(&dir, "wide.json", file.as_bytes());
        let (_store, opened) = open::<Wide>(&dir);
        assert_eq!(opened, expected, "{tag}");
    }
}

/// A store whose migration panics on the file it is given.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Fragile {
    size: u32,
}

impl Persisted for Fragile {
    const NAME: &'static str = "fragile";
    const VERSION: u32 = 2;

    fn migrations() -> &'static [Migration] {
        &[fragile_v1_to_v2]
    }
}

/// Panics on purpose, for the test below; a real migration returns
/// [`MigrateError`] instead (under `panic = "abort"` this one would stop
/// the app at every launch). Unwind-only: tests build with unwinding.
fn fragile_v1_to_v2(value: &mut serde_json::Value) -> Result<(), MigrateError> {
    if !value.is_object() {
        return Err(MigrateError::new("not an object"));
    }
    let size = value["size"]
        .as_u64()
        .expect("a size, as every v1 file has");
    value["size"] = json!(size * 2);
    Ok(())
}

/// A migration that panics on a file (in a build that unwinds) makes it a
/// bad file: moved aside, and the store opens on its default, rather than
/// a panic out of every launch. The control: a file it can migrate loads.
#[test]
fn a_panicking_migration_is_a_bad_file() {
    let dir = TempDir::new("panicking");
    let file = envelope_bytes("fragile", 1, &json!({"width": 3}));
    plant(&dir, "fragile.json", &file);
    let (store, opened) = open::<Fragile>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::Corrupt));
    assert_eq!(store.read(|f| f.size), 0);
    assert_eq!(bytes(&dir, "fragile.json.bad"), file);
    drop(store);

    plant(
        &dir,
        "fragile.json",
        &envelope_bytes("fragile", 1, &json!({"size": 3})),
    );
    let (store, opened) = open::<Fragile>(&dir);
    assert_eq!(opened, Opened::Migrated { from: 1 });
    assert_eq!(store.read(|f| f.size), 6);
}

macro_rules! schema_type {
    ($ty:ident, $name:expr, $version:expr, $steps:expr) => {
        #[derive(Default, Serialize, Deserialize)]
        struct $ty;
        impl Persisted for $ty {
            const NAME: &'static str = $name;
            const VERSION: u32 = $version;
            fn migrations() -> &'static [Migration] {
                $steps
            }
        }
    };
}

fn step(value: &mut serde_json::Value) -> Result<(), MigrateError> {
    if value.is_null() {
        return Err(MigrateError::new("no value"));
    }
    Ok(())
}

schema_type!(Escapes, "../up", 1, &[]);
schema_type!(Hidden, ".hidden", 1, &[]);
schema_type!(Empty, "", 1, &[]);
schema_type!(Zero, "zero", 0, &[]);
schema_type!(Short, "short", 3, &[step]);
schema_type!(Long, "long", 1, &[step]);
schema_type!(Dotted, "prefs.v1", 1, &[]);
schema_type!(Fine, "fine-v2_x", 2, &[step]);

fn schema_error<T: Persisted>(dir: &TempDir) -> bool {
    matches!(
        Store::<T>::open(dir.path(), StoreOptions::default()),
        Err(OpenError::Schema(_))
    )
}

/// A type that breaks the trait's rules is refused before the disk is
/// touched: the folder is not even made. The control: a type that keeps
/// them opens.
#[test]
fn schema_rules_are_checked_first() {
    let dir = TempDir::new("schema");
    assert!(schema_error::<Escapes>(&dir));
    assert!(schema_error::<Hidden>(&dir));
    assert!(schema_error::<Empty>(&dir));
    assert!(schema_error::<Zero>(&dir));
    assert!(schema_error::<Short>(&dir));
    assert!(schema_error::<Long>(&dir));
    assert!(schema_error::<Dotted>(&dir));
    assert!(!dir.path().exists());
    assert!(Store::<Fine>::open(dir.path(), StoreOptions::default()).is_ok());
}

/// A panic payload whose own drop panics.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's drop");
    }
}

/// A store whose migration panics with a [`Bomb`].
#[derive(Debug, Default, Serialize, Deserialize)]
struct Mined {
    size: u32,
}

impl Persisted for Mined {
    const NAME: &'static str = "mined";
    const VERSION: u32 = 2;

    fn migrations() -> &'static [Migration] {
        // Unwind-only, as `fragile_v1_to_v2`.
        &[|_| std::panic::panic_any(Bomb)]
    }
}

/// A caught panic's payload is forgotten, not dropped: a payload whose
/// drop panics would otherwise panic out of the open.
#[test]
fn a_caught_panic_payload_is_forgotten() {
    let dir = TempDir::new("mined");
    plant(
        &dir,
        "mined.json",
        &envelope_bytes("mined", 1, &json!({"size": 1})),
    );
    let opened = std::panic::catch_unwind(|| open::<Mined>(&dir).1);
    assert_eq!(
        opened.expect("a panic left the open"),
        Opened::Defaulted(Why::Corrupt)
    );
}
