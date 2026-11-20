//! Parser fixtures for `BenchBaseline` (QA-03, QA-04).

use kui_perf_schema::{
    AllocGate, BenchBaseline, EntryIdentity, Metric, SchemaError, parse_bench_baseline,
};
use serde_json::{Value, json};

const VALID: &str = include_str!("fixtures/bench_baseline_valid.json");
const LEGACY: &str = include_str!("fixtures/bench_baseline_legacy_v0.json");
const TABLE: &str = "frame_steady_state/table/vertical_scroll";

fn value() -> Value {
    serde_json::from_str(VALID).expect("fixture is JSON")
}

fn parse(value: &Value) -> Result<BenchBaseline, SchemaError> {
    parse_bench_baseline(&value.to_string())
}

#[test]
fn the_valid_fixture_parses() {
    let baseline = parse_bench_baseline(VALID).expect("valid fixture");
    assert_eq!(baseline.benches.len(), 3);
    assert!(
        baseline
            .retired
            .contains("frame_steady_state/table_wheel_scroll_100k_x_10")
    );
    let table = &baseline.benches[TABLE];
    assert_eq!(table.alloc_gate, AllocGate::Exact);
    assert_eq!(table.alloc.measured().expect("measured").allocs, 256);
    assert!(matches!(table.identity, EntryIdentity::Own(_)));
    assert_eq!(
        baseline.entry_identity(table).captured_at_unix_s,
        1_790_003_600
    );
    let wall_only = &baseline.benches["clean_tree_reconcile/100"];
    assert!(!wall_only.alloc.is_measured());
    assert_eq!(baseline.entry_identity(wall_only), &baseline.identity);
}

#[test]
fn a_legacy_baseline_is_a_version_error() {
    let error = parse_bench_baseline(LEGACY).unwrap_err();
    assert!(error.is_legacy(), "{error}");
}

#[test]
fn removing_any_top_level_field_fails() {
    for key in ["identity", "benches", "retired"] {
        let mut broken = value();
        broken.as_object_mut().expect("object").remove(key);
        assert!(
            matches!(parse(&broken), Err(SchemaError::Malformed { .. })),
            "{key}"
        );
    }
    let mut unversioned = value();
    unversioned
        .as_object_mut()
        .expect("object")
        .remove("schema_version");
    assert!(parse(&unversioned).unwrap_err().is_legacy());
}

#[test]
fn an_explicit_schema_version_zero_is_malformed_not_legacy() {
    // Only a document without the field is pre-schema. A declared 0 is no
    // schema version at all, so a full update must not replace it as legacy.
    let mut zero = value();
    zero["schema_version"] = json!(0);
    let error = parse(&zero).unwrap_err();
    assert!(!error.is_legacy(), "{error}");
    assert!(matches!(error, SchemaError::Malformed { .. }), "{error}");

    let mut baseline = parse_bench_baseline(VALID).expect("valid fixture");
    baseline.schema_version = 0;
    let error = baseline.validate().unwrap_err();
    assert!(!error.is_legacy(), "{error}");
    assert!(matches!(error, SchemaError::Malformed { .. }), "{error}");
}

#[test]
fn removing_a_record_field_fails() {
    for key in ["wall_ns_median", "alloc", "alloc_gate", "identity"] {
        let mut broken = value();
        broken["benches"][TABLE]
            .as_object_mut()
            .expect("record")
            .remove(key);
        assert!(
            matches!(parse(&broken), Err(SchemaError::Malformed { .. })),
            "{key}"
        );
    }
}

#[test]
fn a_legacy_record_field_is_rejected() {
    let mut broken = value();
    broken["benches"][TABLE]["allocs_per_iter"] = json!(2);
    assert!(matches!(parse(&broken), Err(SchemaError::Malformed { .. })));
}

#[test]
fn zero_iterations_are_invalid() {
    let mut broken = value();
    broken["benches"][TABLE]["alloc"]["measured"]["iters"] = json!(0);
    assert!(matches!(parse(&broken), Err(SchemaError::Invalid { .. })));
}

#[test]
fn a_wall_only_entry_cannot_gate_exactly() {
    let mut broken = value();
    broken["benches"]["clean_tree_reconcile/100"]["alloc_gate"] = json!("exact");
    assert!(matches!(parse(&broken), Err(SchemaError::Invalid { .. })));
}

#[test]
fn an_id_cannot_be_both_measured_and_retired() {
    let mut broken = value();
    broken["retired"] = json!([TABLE]);
    assert!(matches!(parse(&broken), Err(SchemaError::Invalid { .. })));
}

#[test]
fn only_wall_only_benchmarks_may_omit_allocations() {
    let mut broken = value();
    broken["benches"]["clean_tree_reconcile/100"]["alloc"] =
        json!({"not_captured": "driver_lacks_measurement"});
    assert!(matches!(parse(&broken), Err(SchemaError::Invalid { .. })));
    assert_eq!(
        parse_bench_baseline(VALID).expect("valid").benches["clean_tree_reconcile/100"].alloc,
        Metric::NotCaptured(kui_perf_schema::NotCapturedReason::WallOnlyBenchmark)
    );
}

#[test]
fn the_valid_fixture_round_trips() {
    let baseline = parse_bench_baseline(VALID).expect("valid fixture");
    let json = serde_json::to_string_pretty(&baseline).expect("serializes");
    assert_eq!(parse_bench_baseline(&json).expect("round trip"), baseline);
}

#[test]
fn a_legacy_host_key_in_a_versioned_baseline_is_rejected() {
    let mut broken = value();
    broken["host"] = json!("Darwin arm64");
    match parse(&broken) {
        Err(SchemaError::Malformed { message, .. }) => {
            assert!(message.contains("unknown field `host`"), "{message}");
        }
        other => panic!("expected an unknown-field error, got {other:?}"),
    }
}

#[test]
fn a_repeated_top_level_key_is_rejected() {
    let body = VALID.trim_start().strip_prefix('{').expect("an object");
    let repeated = format!("{{\"retired\": [],{body}");
    match parse_bench_baseline(&repeated) {
        Err(SchemaError::Malformed { message, .. }) => {
            assert!(message.contains("duplicate field"), "{message}");
        }
        other => panic!("expected a duplicate-field error, got {other:?}"),
    }
}

#[test]
fn blank_benchmark_ids_are_rejected() {
    let mut blank_entry = value();
    let record = blank_entry["benches"][TABLE].clone();
    blank_entry["benches"][" "] = record;
    assert!(matches!(
        parse(&blank_entry),
        Err(SchemaError::Invalid { .. })
    ));
    let mut blank_retired = value();
    blank_retired["retired"] = json!([""]);
    assert!(matches!(
        parse(&blank_retired),
        Err(SchemaError::Invalid { .. })
    ));
}
