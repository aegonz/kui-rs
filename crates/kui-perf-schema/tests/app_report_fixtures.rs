//! Parser fixtures for `AppReport` (QA-01, TL-08): valid, missing,
//! malformed and legacy documents.

use kui_perf_schema::{
    AppReport, CompileCounts, DriverMode, Metric, NotCapturedReason, SchemaError, parse_app_report,
};
use serde_json::{Value, json};

const OFFSCREEN: &str = include_str!("fixtures/app_offscreen_valid.json");
const WINDOWED: &str = include_str!("fixtures/app_windowed_valid.json");
const LEGACY: &str = include_str!("fixtures/app_legacy_v0.json");

fn value(fixture: &str) -> Value {
    serde_json::from_str(fixture).expect("fixture is JSON")
}

fn parse(value: &Value) -> Result<AppReport, SchemaError> {
    parse_app_report(&value.to_string())
}

fn at<'a>(value: &'a mut Value, path: &[&str]) -> &'a mut Value {
    path.iter().fold(value, |node, key| {
        node.get_mut(*key)
            .unwrap_or_else(|| panic!("fixture has no {key}"))
    })
}

fn remove(value: &mut Value, path: &[&str], key: &str) {
    at(value, path)
        .as_object_mut()
        .expect("an object")
        .remove(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"));
}

fn assert_invalid(result: Result<AppReport, SchemaError>, needle: &str) {
    match result {
        Err(SchemaError::Invalid { field, message, .. }) => assert!(
            field.contains(needle) || message.contains(needle),
            "{field}: {message}"
        ),
        other => panic!("expected an Invalid error mentioning {needle}, got {other:?}"),
    }
}

#[test]
fn the_offscreen_fixture_parses_with_observed_zeros() {
    let report = parse_app_report(OFFSCREEN).expect("valid offscreen fixture");
    assert_eq!(report.mode, DriverMode::Offscreen);
    assert_eq!(report.frames, 600);
    assert_eq!(report.render_vertices.measured().expect("measured").p95, 0);
    assert_eq!(
        report.delivery,
        Metric::NotCaptured(NotCapturedReason::OffscreenDriver)
    );
    assert_eq!(
        report.frame_timings,
        Metric::NotCaptured(NotCapturedReason::NoWindowTask)
    );
}

#[test]
fn the_windowed_fixture_parses_with_delivery_and_frame_timings() {
    let report = parse_app_report(WINDOWED).expect("valid windowed fixture");
    assert_eq!(report.mode, DriverMode::Windowed);
    assert_eq!(
        report
            .delivery
            .measured()
            .expect("delivery")
            .present_submission_count,
        600
    );
    let timings = report.frame_timings.measured().expect("frame timings");
    assert_eq!(timings.records, 610);
    assert_eq!(timings.link_slots.slots_missed, 40);
}

#[test]
fn reports_round_trip() {
    for fixture in [OFFSCREEN, WINDOWED] {
        let report = parse_app_report(fixture).expect("valid fixture");
        let json = serde_json::to_string(&report).expect("serializes");
        assert_eq!(parse_app_report(&json).expect("round trip"), report);
    }
}

#[test]
fn removing_any_top_level_field_fails() {
    for fixture in [OFFSCREEN, WINDOWED] {
        let valid = value(fixture);
        let keys: Vec<String> = valid.as_object().expect("object").keys().cloned().collect();
        assert_eq!(
            keys.len(),
            24,
            "every required AppReport field is in the fixture"
        );
        for key in keys {
            let mut broken = valid.clone();
            remove(&mut broken, &[], &key);
            match parse(&broken) {
                Err(error) if key == "schema_version" => assert!(error.is_legacy(), "{error}"),
                Err(SchemaError::Malformed { message, .. }) => assert!(
                    message.contains(&format!("missing field `{key}`")),
                    "{key}: {message}"
                ),
                other => panic!("removing {key} must fail as malformed, got {other:?}"),
            }
        }
    }
}

#[test]
fn a_missing_hard_metric_is_never_read_as_zero() {
    // The QA-01 reproduction dropped these four fields and passed as five
    // -100% "improved" rows.
    for key in [
        "allocs_per_frame",
        "alloc_bytes_per_frame",
        "render_primitives",
        "render_vertices",
    ] {
        let mut broken = value(OFFSCREEN);
        remove(&mut broken, &[], key);
        assert!(
            matches!(parse(&broken), Err(SchemaError::Malformed { .. })),
            "{key}"
        );
    }
}

#[test]
fn removing_a_nested_required_field_fails() {
    let cases: [(&str, &[&str], &str); 4] = [
        (
            WINDOWED,
            &["delivery", "measured"],
            "sampler_missed_submission_count",
        ),
        (WINDOWED, &["frame_timings", "measured", "spans"], "ui_ns"),
        (OFFSCREEN, &["wall_ns", "measured"], "samples"),
        (OFFSCREEN, &["identity"], "calibration_id"),
    ];
    for (fixture, path, key) in cases {
        let mut broken = value(fixture);
        remove(&mut broken, path, key);
        assert!(
            matches!(parse(&broken), Err(SchemaError::Malformed { .. })),
            "{path:?}.{key}"
        );
    }
}

#[test]
fn disordered_percentiles_are_rejected() {
    let mut broken = value(OFFSCREEN);
    *at(&mut broken, &["wall_ns", "measured", "p50"]) = json!(99_999_999);
    assert_invalid(parse(&broken), "out of order");
}

#[test]
fn an_empty_population_is_rejected() {
    let mut broken = value(OFFSCREEN);
    *at(&mut broken, &["render_primitives", "measured"]) =
        json!({"samples": 0, "p50": 0, "p95": 0, "p99": 0, "max": 0, "mean": 0});
    assert_invalid(parse(&broken), "empty population");
}

#[test]
fn a_per_frame_population_must_match_frames() {
    let mut broken = value(OFFSCREEN);
    *at(&mut broken, &["layout_ns", "measured", "samples"]) = json!(599);
    assert_invalid(parse(&broken), "599 samples, expected 600");
}

#[test]
fn unknown_fields_and_reasons_are_rejected() {
    let mut extra = value(OFFSCREEN);
    at(&mut extra, &[])
        .as_object_mut()
        .expect("object")
        .insert("host".to_owned(), json!("Darwin arm64"));
    assert!(matches!(parse(&extra), Err(SchemaError::Malformed { .. })));
    let mut reason = value(OFFSCREEN);
    *at(&mut reason, &["delivery"]) = json!({"not_captured": "because"});
    assert!(matches!(parse(&reason), Err(SchemaError::Malformed { .. })));
}

#[test]
fn a_legacy_report_is_a_version_error() {
    let error = parse_app_report(LEGACY).unwrap_err();
    assert!(error.is_legacy(), "{error}");
    assert!(error.to_string().contains("pre-schema"), "{error}");
}

#[test]
fn a_future_version_is_rejected_without_the_legacy_hint() {
    let mut future = value(OFFSCREEN);
    *at(&mut future, &["schema_version"]) = json!(2);
    let error = parse(&future).unwrap_err();
    assert!(
        matches!(error, SchemaError::Version { found: 2, .. }),
        "{error}"
    );
    assert!(!error.is_legacy());
}

#[test]
fn an_explicit_schema_version_zero_is_malformed_not_legacy() {
    // Only a document without the field is pre-schema. A declared 0 is no
    // schema version at all, so a full update must not replace it as legacy.
    let mut zero = value(OFFSCREEN);
    *at(&mut zero, &["schema_version"]) = json!(0);
    let error = parse(&zero).unwrap_err();
    assert!(!error.is_legacy(), "{error}");
    assert!(matches!(error, SchemaError::Malformed { .. }), "{error}");
    assert!(!error.to_string().contains("pre-schema"), "{error}");

    let mut report = parse_app_report(OFFSCREEN).expect("valid offscreen fixture");
    report.schema_version = 0;
    let error = report.validate().unwrap_err();
    assert!(!error.is_legacy(), "{error}");
    assert!(matches!(error, SchemaError::Malformed { .. }), "{error}");
}

#[test]
fn a_non_counting_allocator_cannot_carry_allocation_metrics() {
    let mut dhat = value(OFFSCREEN);
    *at(&mut dhat, &["instrumentation", "allocator"]) = json!("not_counting");
    assert_invalid(parse(&dhat), "counting allocator");
}

#[test]
fn delivery_must_match_the_driver() {
    let mut offscreen = value(OFFSCREEN);
    *at(&mut offscreen, &["delivery"]) = value(WINDOWED)["delivery"].clone();
    assert_invalid(parse(&offscreen), "delivery");
    let mut windowed = value(WINDOWED);
    *at(&mut windowed, &["delivery"]) = json!({"not_captured": "driver_lacks_measurement"});
    assert_invalid(parse(&windowed), "delivery");
}

#[test]
fn the_frame_boundary_must_match_the_driver() {
    let mut broken = value(OFFSCREEN);
    *at(&mut broken, &["instrumentation", "frame_boundary"]) = json!("store_last");
    assert_invalid(parse(&broken), "frame_boundary");
}

#[test]
fn a_frame_timings_ring_overflow_is_rejected() {
    let mut broken = value(WINDOWED);
    *at(
        &mut broken,
        &["frame_timings", "measured", "records_dropped"],
    ) = json!(12);
    assert_invalid(parse(&broken), "records_dropped");
}

#[test]
fn allocation_totals_must_cover_every_frame() {
    let mut broken = value(OFFSCREEN);
    *at(&mut broken, &["alloc_totals", "measured", "iters"]) = json!(599);
    assert_invalid(parse(&broken), "alloc_totals");
}

#[test]
fn a_repeated_key_is_rejected_not_last_wins() {
    let body = OFFSCREEN.trim_start().strip_prefix('{').expect("an object");
    for prefix in [r#""scene": "other","#, r#""schema_version": 2,"#] {
        let repeated = format!("{{{prefix}{body}");
        match parse_app_report(&repeated) {
            Err(SchemaError::Malformed { message, .. }) => {
                assert!(message.contains("duplicate field"), "{prefix}: {message}");
            }
            other => panic!("{prefix}: expected a duplicate-field error, got {other:?}"),
        }
    }
}

#[test]
fn a_blank_scene_name_is_rejected() {
    let mut blank = value(OFFSCREEN);
    *at(&mut blank, &["scene"]) = json!("   ");
    assert_invalid(parse(&blank), "scene");
}

#[test]
fn a_windowed_report_cannot_claim_exact_allocation_totals() {
    let mut windowed = value(WINDOWED);
    *at(&mut windowed, &["alloc_totals"]) = json!({"measured": {
        "iters": 600, "allocs": 1, "deallocs": 1, "alloc_bytes": 8, "dealloc_bytes": 8
    }});
    assert_invalid(parse(&windowed), "alloc_totals");
}

#[test]
fn an_offscreen_report_has_no_frame_timings() {
    let mut offscreen = value(OFFSCREEN);
    *at(&mut offscreen, &["frame_timings"]) = value(WINDOWED)["frame_timings"].clone();
    assert_invalid(parse(&offscreen), "frame_timings");
}

#[test]
fn delivery_counts_must_agree() {
    let delivery = &["delivery", "measured"];
    let mut samples = value(WINDOWED);
    *at(
        &mut samples,
        &[
            "delivery",
            "measured",
            "publish_to_present_submission_sample_count",
        ],
    ) = json!(7);
    assert_invalid(parse(&samples), "publish_to_present_submission");

    let mut ratio = value(WINDOWED);
    *at(&mut ratio, &["delivery", "measured", "delivery_ratio_ppm"]) = json!(5_000_000);
    assert_invalid(parse(&ratio), "delivery_ratio_ppm");

    let mut more_samples_than_submissions = value(WINDOWED);
    *at(
        &mut more_samples_than_submissions,
        &["delivery", "measured", "present_submission_count"],
    ) = json!(599);
    assert_invalid(
        parse(&more_samples_than_submissions),
        "publish_to_present_submission_sample_count",
    );

    let mut empty = value(WINDOWED);
    let section = at(&mut empty, delivery);
    section["publish_to_present_submission_sample_count"] = json!(0);
    section["publish_to_present_submission_ns"] = json!({"not_captured": "no_presented_frames"});
    section["render_thread_present_submission_ns"] = json!({"not_captured": "no_presented_frames"});
    parse(&empty).expect("no latency sample and no distribution is consistent");
    at(&mut empty, delivery)["render_thread_present_submission_ns"] =
        value(WINDOWED)["delivery"]["measured"]["render_thread_present_submission_ns"].clone();
    assert_invalid(parse(&empty), "render_thread_present_submission_ns");
}

#[test]
fn a_stage_that_was_never_stamped_parses_and_round_trips() {
    let mut unstamped = value(WINDOWED);
    *at(
        &mut unstamped,
        &["frame_timings", "measured", "spans", "a11y_ns"],
    ) = json!({"not_captured": "stage_not_stamped"});
    let report = parse(&unstamped).expect("records exist but the stage was not stamped");
    assert_eq!(
        report
            .frame_timings
            .measured()
            .expect("frame timings")
            .spans
            .a11y_ns,
        Metric::NotCaptured(NotCapturedReason::StageNotStamped)
    );
    let json = serde_json::to_string(&report).expect("serializes");
    assert_eq!(parse_app_report(&json).expect("round trip"), report);
}

#[test]
fn the_text_counters_are_required() {
    for key in ["shape_invocations", "text_lock_acquisitions"] {
        let mut broken = value(OFFSCREEN);
        remove(&mut broken, &["text"], key);
        assert!(
            matches!(parse(&broken), Err(SchemaError::Malformed { .. })),
            "text.{key}"
        );
    }
    let report = parse_app_report(WINDOWED).expect("valid windowed fixture");
    assert_eq!(report.text.shape_invocations, 1800);
    assert_eq!(report.text.text_lock_acquisitions, 2400);
}

#[test]
fn a_report_without_counts_or_startup_reads_zero_compiles_and_no_startup() {
    let report = parse(&value(WINDOWED)).expect("the windowed fixture parses");
    assert_eq!(report.compiles, CompileCounts::default());
    assert_eq!(
        report.startup,
        Metric::NotCaptured(NotCapturedReason::StageNotStamped)
    );
}

#[test]
fn a_windowed_report_carries_its_startup_timeline() {
    let mut report = value(WINDOWED);
    report["startup"] = json!({"measured": {"stamps": [
        {"stage": "process_start", "since_start_ns": 0},
        {"stage": "first_present", "since_start_ns": 412_000_000_u64}
    ]}});
    report["compiles"] = json!({
        "pipeline_compiles_frame_path": 0,
        "pipeline_compiles_worker": 24,
        "font_match_scans_ui_thread": 0,
        "font_match_scans_render_thread": 0,
        "font_match_scans_worker": 3
    });
    let parsed = parse(&report).expect("valid");
    let timeline = parsed.startup.measured().expect("measured");
    assert_eq!(timeline.stamp("first_present"), Some(412_000_000));
    assert_eq!(timeline.stamp("window_created"), None);
    assert_eq!(parsed.compiles.pipeline_compiles_worker, 24);
}

#[test]
fn an_offscreen_report_with_a_startup_timeline_is_rejected() {
    let mut report = value(OFFSCREEN);
    report["startup"] = json!({"measured": {"stamps": [
        {"stage": "process_start", "since_start_ns": 0}
    ]}});
    assert_invalid(parse(&report), "startup");
}

#[test]
fn a_repeated_or_blank_startup_stage_is_rejected() {
    for stamps in [
        json!([{"stage": "first_present", "since_start_ns": 1},
               {"stage": "first_present", "since_start_ns": 2}]),
        json!([{"stage": " ", "since_start_ns": 1}]),
    ] {
        let mut report = value(WINDOWED);
        report["startup"] = json!({"measured": {"stamps": stamps}});
        assert_invalid(parse(&report), "startup");
    }
}
