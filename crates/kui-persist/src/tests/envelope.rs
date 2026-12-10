//! The envelope's layout, and how a file is read by its version.

use serde_json::json;

use super::{Layout, Prefs, TempDir, envelope_of, open, prefs, save, wrote};
use crate::envelope::{Decoded, decode, encode};
use crate::{Opened, Persisted};

/// The pretty file is the layout `to_writer_pretty` gives the whole
/// envelope, with `data` one level in, and `encode` says where `data`
/// starts. The compact file is one line. The control: the two differ, and
/// each parses back to the same value.
#[test]
fn layout_is_readable_and_data_starts_where_encode_says() {
    let value = prefs("dark", 13);
    let mut pretty = Vec::new();
    let start = encode(&value, "prefs", 1, 1_765_310_000, true, &mut pretty).expect("encode");
    let expected = "{\n  \"kui_persist\": 1,\n  \"name\": \"prefs\",\n  \"version\": 1,\n  \
                    \"written_unix\": 1765310000,\n  \"data\": {\n    \"theme\": \"dark\",\n    \
                    \"font_size\": 13,\n    \"recent\": [\n      \"notes.txt\",\n      \
                    \"plan.md\"\n    ]\n  }\n}\n";
    assert_eq!(String::from_utf8(pretty.clone()).expect("UTF-8"), expected);
    assert!(pretty[start..].starts_with(b"{\n    \"theme\""));

    let mut compact = Vec::new();
    let start = encode(&value, "prefs", 1, 1_765_310_000, false, &mut compact).expect("encode");
    assert_eq!(
        String::from_utf8(compact.clone()).expect("UTF-8"),
        "{\"kui_persist\":1,\"name\":\"prefs\",\"version\":1,\"written_unix\":1765310000,\
         \"data\":{\"theme\":\"dark\",\"font_size\":13,\"recent\":[\"notes.txt\",\"plan.md\"]}}"
    );
    assert!(compact[start..].starts_with(b"{\"theme\""));
    assert_ne!(pretty, compact);
    for bytes in [&pretty, &compact] {
        match decode::<Prefs>(bytes, "prefs", 1) {
            Ok(Decoded::Current(read)) => assert_eq!(read, value),
            _ => panic!("the file did not read back"),
        }
    }
}

/// A saved value reopens equal, from an envelope that names the
/// store, its version and the envelope's format. A second save with no
/// change writes nothing.
#[test]
fn persist_roundtrip_and_version() {
    let dir = TempDir::new("roundtrip");
    let value = prefs("dark", 13);
    {
        let (store, opened) = open::<Prefs>(&dir);
        assert_eq!(opened, Opened::Defaulted(crate::Why::Missing));
        save(&store, value.clone());
        assert!(!wrote(&store), "an unchanged store wrote");
    }
    let envelope = envelope_of(&dir, "prefs.json");
    assert_eq!(envelope["kui_persist"], 1);
    assert_eq!(envelope["name"], "prefs");
    assert_eq!(envelope["version"], Prefs::VERSION);
    assert!(envelope["written_unix"].as_u64().expect("written_unix") > 1_700_000_000);
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(store.read(Clone::clone), value);
}

/// A file whose `data` comes before its version (a hand edit) reads the
/// same; unknown envelope fields are ignored.
#[test]
fn field_order_and_unknown_fields() {
    let bytes = br#"{"data":{"font_size":11,"columns":[1]},"note":"x","version":3,
                     "name":"layout","kui_persist":1}"#;
    match decode::<Layout>(bytes, "layout", 3) {
        Ok(Decoded::Current(layout)) => assert_eq!(
            layout,
            Layout {
                font_size: 11,
                columns: vec![1]
            }
        ),
        _ => panic!("the reordered file did not read"),
    }
    let older = br#"{"data":{"size":11},"version":1,"name":"layout","kui_persist":1}"#;
    assert!(matches!(
        decode::<Layout>(older, "layout", 3),
        Ok(Decoded::Older { from: 1, .. })
    ));
}

/// What is not this store's envelope is refused, not guessed at: another
/// store's name, a version or format of 0, a field twice, a missing field,
/// trailing bytes, a value that does not fit the type. The control: the
/// same file with the fault removed reads.
#[test]
fn malformed_envelopes_are_refused() {
    let good = json!({"kui_persist": 1, "name": "prefs", "version": 1,
                      "data": {"theme": "a", "font_size": 1, "recent": []}});
    let good_bytes = serde_json::to_vec(&good).expect("json");
    assert!(matches!(
        decode::<Prefs>(&good_bytes, "prefs", 1),
        Ok(Decoded::Current(_))
    ));
    let mut cases: Vec<Vec<u8>> = Vec::new();
    for (field, bad) in [
        ("name", json!("other")),
        ("version", json!(0)),
        ("kui_persist", json!(0)),
        ("data", json!({"theme": 3})),
    ] {
        let mut file = good.clone();
        file[field] = bad;
        cases.push(serde_json::to_vec(&file).expect("json"));
    }
    for missing in ["kui_persist", "name", "version", "data"] {
        let mut file = good.clone();
        file.as_object_mut().expect("object").remove(missing);
        cases.push(serde_json::to_vec(&file).expect("json"));
    }
    cases.push(br#"{"kui_persist":1,"name":"prefs","version":1,"version":1,"data":{}}"#.to_vec());
    let mut trailing = good_bytes.clone();
    trailing.extend_from_slice(b" {}");
    cases.push(trailing);
    cases.push(good_bytes[..good_bytes.len() - 1].to_vec());
    cases.push(b"[]".to_vec());
    for case in cases {
        assert!(
            decode::<Prefs>(&case, "prefs", 1).is_err(),
            "accepted {}",
            String::from_utf8_lossy(&case)
        );
    }
}

/// A newer build's file reads as newer whatever its data: a higher
/// version, or a newer envelope laid out in a way this build cannot know
/// (fields of other types, a field twice, bytes after it, no name). The
/// control: the same faults in a file of this build's format and version
/// are refused.
#[test]
fn newer_files_are_known_by_version_or_format() {
    let higher = br#"{"kui_persist":1,"name":"prefs","version":9,"data":{"anything":[1,2]}}"#;
    assert!(matches!(
        decode::<Prefs>(higher, "prefs", 1),
        Ok(Decoded::Newer { version: 9 })
    ));
    // At this build's own version: only the envelope's format says newer.
    let format = br#"{"kui_persist":2,"name":"prefs","version":1,"payload":"elsewhere"}"#;
    assert!(matches!(
        decode::<Prefs>(format, "prefs", 1),
        Ok(Decoded::Newer { version: 1 })
    ));
    let newer: [&[u8]; 6] = [
        br#"{"kui_persist":2,"name":{"id":"prefs"},"version":3,"data":{}}"#,
        br#"{"name":"prefs","version":"3.1","kui_persist":2}"#,
        br#"{"kui_persist":2,"kui_persist":2,"version":3}"#,
        b"{\"kui_persist\":2,\"version\":3}\nchecksum 1f2e",
        br#"{"kui_persist":1,"version":9}"#,
        br#"{"kui_persist":1,"name":["x"],"version":9,"data":1}"#,
    ];
    for bytes in newer {
        assert!(
            matches!(
                decode::<Prefs>(bytes, "prefs", 1),
                Ok(Decoded::Newer { .. })
            ),
            "not newer: {}",
            String::from_utf8_lossy(bytes)
        );
    }
    // The contract's edge: a format that is not a whole number, or bytes
    // before the object, is not a newer envelope but a bad file.
    let refused: [&[u8]; 7] = [
        br#"{"kui_persist":2.0,"name":"prefs","version":3,"data":{}}"#,
        br#"{"kui_persist":"2","name":"prefs","version":3,"data":{}}"#,
        b"kui 2\n{\"kui_persist\":2,\"version\":3}",
        br#"{"kui_persist":1,"name":{"id":"prefs"},"version":1,"data":{}}"#,
        br#"{"kui_persist":1,"kui_persist":1,"name":"prefs","version":1,"data":{}}"#,
        br#"{"kui_persist":1,"name":"prefs","version":"1","data":{}}"#,
        b"{\"kui_persist\":1,\"name\":\"prefs\",\"version\":1}\nchecksum 1f2e",
    ];
    for bytes in refused {
        assert!(
            decode::<Prefs>(bytes, "prefs", 1).is_err(),
            "accepted: {}",
            String::from_utf8_lossy(bytes)
        );
    }
}

/// A store's name is matched without regard to case, as the file is found
/// on a case-blind volume.
#[test]
fn the_name_ignores_case() {
    let file = br#"{"kui_persist":1,"name":"PREFS","version":1,
                    "data":{"theme":"a","font_size":1,"recent":[]}}"#;
    assert!(matches!(
        decode::<Prefs>(file, "prefs", 1),
        Ok(Decoded::Current(_))
    ));
}
