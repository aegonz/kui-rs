//! KUI v2 deleted-surface gate.
//!
//! Every needle in [`DELETED`] names a surface that KUI v2 removed. The
//! gate scans the workspace's Rust sources, Cargo manifests and Markdown
//! under [`ROOTS`], plus [`ROOT_FILES`], and fails on any hit. A deleted
//! surface therefore cannot come back unnoticed, and no doc comment can
//! keep advertising it (charter P8: a "closed by construction" claim needs
//! a mechanical gate). Later V1 plans append their own entries.
//!
//! Matching is textual. A needle that starts with an identifier character
//! must not be preceded by one, and a needle that ends with one must not
//! be followed by one, so `FormGroup` does not match `FormGroupState` and
//! `kui::forms` does not match `kui::forms_extra`. A trailing `*` drops the
//! trailing check and matches every identifier with that prefix
//! (`LazyVStack*` also matches `LazyVStackElement`). Needles carry path
//! context or punctuation (`render::Scene`, `kui::BlendMode`,
//! `.drawing_group(`) where the bare word survives elsewhere:
//! `kui::scene::SceneId`, `kui_perf_harness::Scene` and `usvg::BlendMode`
//! stay, and so do the renderer's `Primitive::drawing_group` and
//! `GroupEffect::DrawingGroup`. A path-context needle cannot see a bare name
//! inside a brace list (`use kui::render::{Scene, ..}`), so for `Scene` and
//! `BlendMode` the gate covers the qualified paths only.
//!
//! [`EXCLUDED`] lists the paths that name the removals on purpose.

use std::fs;
use std::path::{Path, PathBuf};

/// `(needle, why)`: the needle, then the chunk and surface that removed it.
/// Later plans append a commented group of their own.
const DELETED: &[(&str, &str)] = &[
    // deletions plan, X01 (V1-D01)
    ("kui::forms", "X01 forms"),
    ("crate::forms", "X01 forms"),
    ("FormGroupState", "X01 forms"),
    ("FormGroup", "X01 forms"),
    ("FormControl", "X01 forms"),
    ("FormArray", "X01 forms"),
    ("FormBuilder", "X01 forms"),
    ("AnyFormControl", "X01 forms"),
    ("form_text_field", "X01 forms"),
    ("ValidationError*", "X01 forms"),
    ("mod forms", "X01 forms"),
    ("FormStatus", "X01 forms"),
    ("UpdateOn", "X01 forms"),
    ("Validators", "X01 forms"),
    ("AsyncValidator", "X01 forms"),
    ("BoxValidationFuture", "X01 forms"),
    ("form_field", "X01 forms"),
    ("kui-notifications", "X01 kui-notifications"),
    ("kui_notifications", "X01 kui-notifications"),
    ("ToastCenter", "X01 kui-notifications"),
    ("GridTrack", "X01 dashboard Grid"),
    ("GridTrackSize", "X01 dashboard Grid"),
    ("DynGridCells", "X01 dashboard Grid"),
    ("GridCellElement", "X01 dashboard Grid"),
    ("GridHitResult", "X01 dashboard Grid"),
    ("GridPlacement", "X01 dashboard Grid"),
    ("MessageBus", "X01 dashboard MessageBus"),
    ("BoxedMessage", "X01 dashboard MessageBus"),
    ("with_message_bus", "X01 dashboard MessageBus"),
    ("PhaseAnimator*", "X01 PhaseAnimator"),
    ("use_phase_animator*", "X01 PhaseAnimator"),
    ("CustomLayout*", "X01 CustomLayout"),
    ("layout::protocol", "X01 CustomLayout"),
    ("SubviewPlacement", "X01 CustomLayout"),
    ("resolve_sizing_mode", "X01 CustomLayout"),
    ("SizingMode", "X01 CustomLayout"),
    ("MatchedGeometry*", "X01 MatchedGeometry"),
    ("matched_geometry*", "X01 MatchedGeometry"),
    ("record_matched_geometry*", "X01 MatchedGeometry"),
    ("previous_matched_geometry*", "X01 MatchedGeometry"),
    ("with_matched_geometry", "X01 MatchedGeometry"),
    ("set_matched_geometry", "X01 MatchedGeometry"),
    ("preview_kit", "X01 #[kui::preview]"),
    ("kui::preview", "X01 #[kui::preview]"),
    ("kui_macros::preview", "X01 #[kui::preview]"),
    ("PreviewEntry", "X01 #[kui::preview]"),
    ("PreviewFactory", "X01 #[kui::preview]"),
    ("make_preview_view", "X01 #[kui::preview]"),
    ("DrawingGroupElement", "X01 drawing_group"),
    ("DrawingGroup::new(", "X01 drawing_group"),
    (".drawing_group(", "X01 drawing_group"),
    ("render::Scene", "X01 scene IR"),
    ("SceneNode", "X01 scene IR"),
    ("ScenePaint", "X01 scene IR"),
    ("SceneLayer", "X01 scene IR"),
    ("kui::Scene", "X01 scene IR"),
    ("component_author::Scene", "X01 scene IR"),
    ("render::BlendMode", "X01 scene IR"),
    ("kui::BlendMode", "X01 scene IR"),
    ("component_author::BlendMode", "X01 scene IR"),
    ("bench_display_list", "X01 export cut"),
    // deletions plan, X02 (V1-D02)
    ("LazyVStack*", "X02 LazyVStack"),
    ("lazy_vstack", "X02 LazyVStack"),
    ("GeometryReader*", "X02 GeometryReader"),
    ("GeometryProxy", "X02 GeometryReader"),
    ("geometry_reader", "X02 GeometryReader"),
    ("ContainerQuery*", "X02 ContainerQuery"),
    ("AspectRatio*", "X02 AspectRatio"),
    ("ContentMode", "X02 AspectRatio"),
    (".aspect_ratio(", "X02 AspectRatio"),
    ("AnimatedBuilder*", "X02 AnimatedBuilder"),
    ("animated_builder", "X02 AnimatedBuilder"),
    ("TweenAnimationBuilder*", "X02 TweenAnimationBuilder"),
    ("tween_animation_builder", "X02 TweenAnimationBuilder"),
    ("AnimatedSignal", "X02 AnimatedSignal"),
    ("AnimatedSlot", "X02 AnimatedSignal"),
    ("use_animated_state*", "X02 AnimatedSignal"),
    ("ProxyAnimation", "X02 ProxyAnimation"),
    ("AlertAction", "X02 .alert"),
    ("alert_modal", "X02 .alert"),
    ("confirmation_dialog*", "X02 .alert"),
    (".alert(", "X02 .alert"),
    // demand-api (S03, V1-D06): typed frame registrations replace tickers and
    // untyped frame requests.
    (
        "TickerProvider",
        "demand-api: on_frame(Lane, Activity, f) replaces tickers",
    ),
    (
        "TickerBuilder",
        "demand-api: on_frame(Lane, Activity, f) replaces tickers",
    ),
    ("Ticker", "demand-api: FrameRegistration replaces Ticker"),
    ("new_ticker", "demand-api: on_frame(Lane, Activity, f)"),
    (
        "new_passive_ticker",
        "demand-api: on_frame(Lane, Activity, |_| ControlFlow::Continue)",
    ),
    ("create_ticker", "demand-api: on_frame(Lane, Activity, f)"),
    (
        "render_only",
        "demand-api: a required Lane subsumes render_only",
    ),
    (
        "schedules_layout",
        "demand-api: no implicit layout lane; the Lane is required",
    ),
    (
        "auto_stop_when",
        "demand-api: stop conditions live in the closure (ControlFlow::Break)",
    ),
    (
        "callback_factory",
        "demand-api: Break keeps the closure; resume() restarts it (STATE-04)",
    ),
    (
        "can_skip_idle_frame",
        "demand-api: fired-lane FrameDemand replaces the 9-input gate",
    ),
    (
        "FRAME_CALLBACK",
        "demand-api: dormant demand API with no consumer",
    ),
    (
        "frame_callback",
        "demand-api: EventOutcome::frame_callback, a dormant demand API",
    ),
    (
        "needs_frame_callback",
        "demand-api: dormant demand API with no consumer",
    ),
    (
        "AnimationController::with_options",
        "demand-api: new/with_bounds/unbounded(.., Lane, Activity)",
    ),
    (
        "TimerTask",
        "demand-api: deadline registrations (resume_at, ControlFlow::WaitUntil)",
    ),
    (
        "add_persistent",
        "demand-api: frame-callback surface with no consumer",
    ),
    (
        "add_post_frame",
        "demand-api: frame-callback surface with no consumer",
    ),
    (
        "PersistentHandle",
        "demand-api: frame-callback surface with no consumer",
    ),
    ("SchedulerPhase", "demand-api: no callbacks left to order"),
    (
        "schedule_frame",
        "demand-api: request_frame(Lane) or RedrawSignal::notify(Lane)",
    ),
    (
        "take_external_frame_request",
        "demand-api: the untyped external latch is deleted",
    ),
    (
        "request_layout_pass",
        "demand-api: request_layout(ElementId), an attributed relayout (PERF-07)",
    ),
    (
        "layout_affecting_count",
        "demand-api: registration_stats().layout",
    ),
    (
        "transient_callback_count",
        "demand-api: registration_stats().firing()",
    ),
    (
        "has_bounded_tickers",
        "demand-api: registration_stats().finite",
    ),
    (
        "handle_begin_frame",
        "demand-api: SchedulerBinding::fire(&FrameInfo, &ActivityState)",
    ),
    (
        "handle_post_frame_callbacks",
        "demand-api: the re-arm is internal (end_frame) until loop-input",
    ),
    (
        "observe_animation",
        "demand-api: MountContext::observe(anim, Lane)",
    ),
    (
        "observe_animation_paint",
        "demand-api: MountContext::observe(anim, Lane::Paint)",
    ),
    (
        "AnimationInvalidation",
        "demand-api: AnimatedField takes a Lane",
    ),
    (
        "layout_animation_active",
        "demand-api: PERF-06; relayout comes only from fired targeted lanes",
    ),
    (
        "mark_generation",
        "demand-api: C-prime re-homed onto fired lanes (V1-D21)",
    ),
    // loop-input plan (V1-D08): the V0 end-of-frame pacer and its re-arm.
    ("may_render", "loop-input: V1-D08 end-of-frame rate cap"),
    (
        "produce_wake",
        "loop-input: V1-D08 capped sleep arm (HOST-15)",
    ),
    (
        "schedule_tick_frame",
        "loop-input: V1-D08 post-frame re-arm ping",
    ),
    ("has_scheduled_frame", "loop-input: V1-D08 re-arm latch"),
    // v1-sweep K1: layout drains retain their allocation instead of moving it out.
    (
        "pub fn drain_layout_changed(",
        "K1-6: retained layout-changed scratch",
    ),
    (
        "take_layout_dirty_ids",
        "K1-6: retained reconciler layout scratch",
    ),
    // present-path plan (V1-D12, MR-05)
    (
        "wait_for_snapshot",
        "present-path dequeue-before-acquire render loop",
    ),
    // present-path review PF-14 (decision 11): presented feedback is stored
    // on the wake slot and read every iteration; it raises no wake.
    (
        "WakeReason::PRESENTED",
        "present-path: presented feedback raises no wake",
    ),
    (
        "const PRESENTED",
        "present-path: presented feedback raises no wake",
    ),
    // present-path review PF-1: every slice names its capture, and the one
    // recorder method that dropped the slice token is gone.
    (
        "with_repaint_boundary_with_delta",
        "present-path: use with_repaint_boundary_slice",
    ),
    // canary-tiers plan (V2): the replica font constant moved to scene.rs.
    (
        "CLIENT_APP_FONT",
        "canary-tiers: use kui_canary::scene::REPLICA_FONT_FAMILY",
    ),
    // K7a (V1 carry-over), PR 1: the cost window restarts on a native-period
    // change.
    (
        "set_seed",
        "K7a: StageCostEstimator::reset replaces set_seed",
    ),
    // K7a (V1 carry-over), PR 2: the profile names no rate (S-07), and a
    // transient present failure is retried until a present succeeds (H-3).
    ("LowLatency120Hz", "K7a S-07: LatencyProfile::LowLatency"),
    (
        "low_latency_120hz",
        "K7a S-07: the canary profile is low_latency",
    ),
    (
        "target_frame_budget",
        "K7a S-07: a budget follows the display's native period",
    ),
    (
        "retry_requested",
        "K7a H-3: every transient skip signals RETRY; the window task backs off",
    ),
    // text plan (V2: TX3-TX5). TX3: one TextKey and one ShapedTextCache for
    // layout, damage and render (PERF-23).
    ("ShapeCache", "TX3: use kui::text::ShapedTextCache"),
    ("ShapeKey", "TX3: use kui::text::TextKey"),
    ("TextBufferCache", "TX3: use kui::text::ShapedTextCache"),
    (
        "CacheStats",
        "TX3: ShapedTextCache::hit_count and miss_count",
    ),
    ("shape_cache", "TX3: one shaped-text cache"),
    (
        "shape_cache_hits",
        "TX3: text_cache_hits counts every lookup",
    ),
    (
        "shape_cache_misses",
        "TX3: text_cache_misses counts every lookup",
    ),
    (
        "inc_shape_cache_hit",
        "TX3: ShapedTextCache counts its lookups",
    ),
    (
        "inc_shape_cache_miss",
        "TX3: ShapedTextCache counts its lookups",
    ),
    (
        "font_db_version",
        "TX3: the cache generation replaces the frame snapshot",
    ),
    (
        "scaled_text_style_and_width",
        "TX3: shape_cached scales on a miss only",
    ),
    (
        "max_width_key_lane",
        "TX3: WidthKey::for_request is the one width lane",
    ),
    (
        "shape_or_get_cached_text",
        "TX3: shaped_text_for over shape_cached is the render side's one lookup",
    ),
    (
        "compute_metrics_uncached",
        "TX3: TextMeasurer measures through shape_cached",
    ),
    // threads plan (V2, MOD-01): every window's loop runs on its own UI
    // thread, parks on its wake slot and is never aborted or selected.
    (
        "kui-window-task-",
        "threads TH1: the loop runs on a kui-ui-<id> thread",
    ),
    (
        "recv_devtools(",
        "threads TH1: devtools requests wake the slot (DEVTOOLS)",
    ),
    (
        "attach_devtools(",
        "threads TH1: use WindowTask::open_devtools",
    ),
    (
        "harness.abort()",
        "threads TH1: a UI thread cannot be aborted",
    ),
    (
        "Teardown::Abort",
        "threads TH1: a UI thread cannot be aborted",
    ),
    // threads plan (V2, TH2): OS flags are read from the host's cell.
    (
        "OsActivityChanged",
        "threads TH2: the loop reads the OS activity cell (DLH-i)",
    ),
    (
        "seed_os_activity",
        "threads TH2: a new window's first iteration reads the cell",
    ),
    // threads plan (V2, A9): one outcome enum for every slot.
    ("SkipReason", "threads A9: kui_frame::SlotOutcome"),
    // oracle plan (V2: OR3, OR4): the GPU-15 known-defect marker, the
    // process-wide GPU error count with its reader and its test seam, and
    // the scratch key's constructor that clamped to a fixed limit.
    (
        "GPU_15",
        "oracle OR3: GPU-15 is fixed; its fixtures list no known defect",
    ),
    (
        "gpu_uncaptured_error_count",
        "oracle OR4: read GraphicsContext::gpu_errors, the device's own count",
    ),
    (
        "GPU_UNCAPTURED_ERRORS",
        "oracle OR4: GPU errors are counted per device (GpuErrorCount)",
    ),
    (
        "gpu_errors_for_test",
        "oracle OR4: UnifiedRenderer::new takes the device's GpuErrorCount",
    ),
    (
        "ScratchTextureKey::quantise",
        "oracle OR4: ScratchTexturePool::key clamps to the device's limit",
    ),
    // tables plan (one group; later tables PRs append under their own
    // sub-comment at the end of this group).
    // TB1 (EXT-09): supersession settles the completion, and the in-memory
    // source's test-only receipt log and mailbox worker are gone.
    (
        "IntentReceipt::Superseded",
        "tables TB1: supersession settles IntentCompletion",
    ),
    ("receipt_for", "tables TB1: read the receipt's completion"),
    (
        "complete_worker",
        "tables TB1: await IntentCompletion::settled",
    ),
    (
        "defer_worker_completion",
        "tables TB1: use new_with_paused_worker",
    ),
    (
        "operation_record_count",
        "tables TB1: use pending_intent_count",
    ),
    ("OperationRecord", "tables TB1: in-memory receipt log"),
    ("CompletionSignal", "tables TB1: in-memory receipt log"),
    ("OperationState", "tables TB1: in-memory receipt log"),
    ("CompletionGate", "tables TB1: in-memory receipt log"),
    ("DataWork", "tables TB1: in-memory mailbox worker"),
    ("QueryKind", "tables TB1: in-memory mailbox worker"),
    ("publish_query", "tables TB1: in-memory mailbox worker"),
    ("fail_operation", "tables TB1: in-memory mailbox worker"),
    (
        "mark_operation_complete",
        "tables TB1: in-memory mailbox worker",
    ),
    (
        "prepare_query_transition",
        "tables TB1: in-memory mailbox worker",
    ),
    // TB2: snapshots share a persistent row store; replace runs on the worker.
    (
        "retains_rows",
        "tables TB2: snapshots share a persistent row store",
    ),
    ("replace_parts", "tables TB2: replace runs on the worker"),
    // prewarm plan (V2: PW1-PW4), PR 2: the bound-pipeline tag carries the
    // public kind and variant.
    (
        "GeometryPipelineVariant",
        "prewarm PW2: kui::render::PipelineVariant",
    ),
    (
        "PipelineKind::Composite",
        "prewarm PW2: composites name their kind (PipelineKind::BlurComposite, StaticGraphic)",
    ),
    // frame-work plan (V2, FW1'): accessibility is built after publish, by
    // subtree, under the frame step's work budget.
    (
        "accessibility_tree_update_if_changed",
        "FW1': ViewContainer::accessibility_update(changed, budget)",
    ),
    (
        "rebuild_layout_and_accessibility",
        "FW1': FrameStep::rebuild_and_layout; accessibility is built after publish",
    ),
    // latency track (V2, per-event work): the process-wide focus snapshot,
    // locked and cloned on every input and frame, had no reader.
    ("focused_element_globally", "per-event work: focus snapshot"),
    ("current_window_session", "per-event work: focus snapshot"),
    ("GlobalFocusedElement", "per-event work: focus snapshot"),
    (
        "update_global_focus_snapshot",
        "per-event work: focus snapshot",
    ),
    ("WINDOW_FOCUS_STATE", "per-event work: focus snapshot"),
    // latency track (V2, host calls): the UI thread writes cursor, grab and
    // IME calls into the window's host-call cell; the main thread makes them.
    (
        "WindowHost",
        "host calls: the frame step writes HostCallCell; the host makes the calls",
    ),
    (
        "kui::host_dispatch",
        "host calls: no host call waits on the main thread; the scope is kui::host_calls",
    ),
    (
        "apply_cursor_if_changed",
        "host calls: FrameStep::apply_host_calls",
    ),
    (
        "NullHost",
        "host calls: a headless step's calls wait for FrameStep::take_host_calls",
    ),
    // latency track (V2, one-refresh target): pipelining is deleted; every
    // frame targets the next refresh.
    (
        "SchedulerConfig::pipelining",
        "one-refresh target: SchedulerConfig has no pipelining switch",
    ),
    (
        "config.pipelining",
        "one-refresh target: SchedulerConfig has no pipelining switch",
    ),
    (
        "pipelining: false",
        "one-refresh target: SchedulerConfig has no pipelining switch",
    ),
    (
        "pipelining: true",
        "one-refresh target: SchedulerConfig has no pipelining switch",
    ),
    (
        "may_pipeline",
        "one-refresh target: no frame kind pipelines",
    ),
    ("is_pipelined", "one-refresh target: info.target is V(k+1)"),
    ("t0_pipelining", "one-refresh target: t0_one_refresh_target"),
    (
        "ProMotion hold",
        "one-refresh target: no frame holds a refresh",
    ),
    (
        "frames_in_flight",
        "one-refresh target: the scheduler no longer counts unpresented frames",
    ),
    // F-65: the low-latency profile presents with Immediate on every display
    // (ADR-046 decision 30, amended 2026-11-18), so the variable-rate check
    // and the event that carried it are gone.
    (
        "DisplayCapsChanged",
        "F-65: the present mode no longer depends on the display",
    ),
    (
        "presents_at_variable_rate",
        "F-65: the present mode no longer depends on the display",
    ),
    ("PresentCaps", "F-65: no variable-rate check to track"),
    ("next_present_caps", "F-65: no variable-rate check to track"),
    ("sync_present_caps", "F-65: no variable-rate check to track"),
    (
        "reread_display_caps",
        "F-65: no variable-rate check to track",
    ),
    ("send_display_caps", "F-65: no variable-rate check to track"),
    (
        "watch_full_screen_exit",
        "F-65: the host no longer re-reads full screen at about_to_wait",
    ),
    (
        "poll_full_screen_exit",
        "F-65: the host no longer re-reads full screen at about_to_wait",
    ),
    (
        "full_screen_exits",
        "F-65: the host no longer re-reads full screen at about_to_wait",
    ),
    ("safe_for_immediate", "F-65: Immediate on every display"),
    (
        "pending_present_mode",
        "F-65: the UI thread stages no present mode",
    ),
];

/// Directories scanned, relative to the workspace root.
const ROOTS: &[&str] = &["crates", "examples", "docs"];

/// Workspace-root files scanned.
const ROOT_FILES: &[&str] = &["Cargo.toml", "architecture.md"];

/// Workspace-relative path prefixes never scanned: this gate, the dated
/// plan/spec/measurement records, and the documents that list removals.
const EXCLUDED: &[&str] = &[
    "crates/kui/tests/v2_deleted_surface_gate.rs",
    // Names the V0 pacer symbols it forbids (loop-input's P8 gate).
    "crates/kui/tests/render_cadence_gate.rs",
    "docs/superpowers/",
    "docs/perf/",
    "docs/MIGRATION-v2.md",
    "docs/v2/",
];

/// Names a new crate reuses on purpose, each allowed only under one path
/// prefix. The ban above targets the old core's type of that name.
/// `kui-text`'s owned engine (TL2) names its own shape cache `ShapeCache`, as
/// the text-lane plan specifies. This gate is deleted with the old core at HC-2.
const ALLOWED: &[(&str, &str)] = &[("ShapeCache", "crates/kui-text/")];

/// File extensions scanned.
const EXTENSIONS: &[&str] = &["rs", "toml", "md"];

#[test]
fn deleted_surfaces_do_not_reappear() {
    let root = workspace_root();
    let mut files = Vec::new();
    for dir in ROOTS {
        collect_files(&root, &root.join(dir), &mut files);
    }
    for file in ROOT_FILES {
        files.push(root.join(file));
    }
    files.sort();

    let mut hits = Vec::new();
    for file in &files {
        let relative = relative_path(&root, file);
        let body = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("could not read {relative}: {error}"));
        for (index, line) in body.lines().enumerate() {
            for (needle, reason) in DELETED {
                let allowed = ALLOWED
                    .iter()
                    .any(|(name, prefix)| name == needle && relative.starts_with(prefix));
                if !allowed && matches_needle(line, needle) {
                    hits.push(format!(
                        "{relative}:{}: `{needle}` ({reason})\n    {}",
                        index + 1,
                        line.trim()
                    ));
                }
            }
        }
    }

    assert!(
        hits.is_empty(),
        "{} reference(s) to deleted KUI v2 surfaces:\n{}",
        hits.len(),
        hits.join("\n")
    );
}

#[test]
fn needle_matching_respects_identifier_boundaries() {
    assert!(matches_needle(
        "use kui::forms::FormControl;",
        "FormControl"
    ));
    assert!(!matches_needle("impl FormGroupState for X {}", "FormGroup"));
    assert!(!matches_needle("ShaderUniforms::new(layout)", "kui::forms"));
    assert!(matches_needle(
        "let e = LazyVStackElement::new();",
        "LazyVStack*"
    ));
    assert!(!matches_needle("struct MyLazyVStack;", "LazyVStack*"));
    assert!(matches_needle("view.drawing_group()", ".drawing_group("));
    assert!(!matches_needle(
        "Primitive::drawing_group(children, hash)",
        ".drawing_group("
    ));
    assert!(!matches_needle(
        "ctx.with_drawing_group(|ctx| {})",
        ".drawing_group("
    ));
    assert!(matches_needle("use kui::render::Scene;", "render::Scene"));
    assert!(!matches_needle("use kui::scene::SceneId;", "render::Scene"));
    assert!(!matches_needle("impl Scene for Replay {}", "render::Scene"));
    assert!(matches_needle(
        "let scene = kui::Scene::new();",
        "kui::Scene"
    ));
    assert!(!matches_needle("use kui::SceneId;", "kui::Scene"));
    assert!(!matches_needle(
        "use kui_perf_harness::Scene;",
        "kui::Scene"
    ));
    assert!(!matches_needle(
        "group.blend_mode() != usvg::BlendMode::Normal",
        "kui::BlendMode"
    ));
}

#[test]
fn every_needle_is_unique_and_non_blank() {
    let mut seen = std::collections::BTreeSet::new();
    for (needle, reason) in DELETED {
        assert!(!needle.trim().is_empty(), "blank needle ({reason})");
        assert!(!reason.trim().is_empty(), "needle `{needle}` has no reason");
        assert!(seen.insert(*needle), "needle `{needle}` is listed twice");
    }
}

/// Whether `line` contains `needle` under the identifier-boundary rules
/// in the module docs.
fn matches_needle(line: &str, needle: &str) -> bool {
    let (text, prefix_only) = needle
        .strip_suffix('*')
        .map_or((needle, false), |stem| (stem, true));
    let check_before = text.bytes().next().is_some_and(is_ident_byte);
    let check_after = !prefix_only && text.bytes().last().is_some_and(is_ident_byte);
    let bytes = line.as_bytes();
    let mut from = 0;
    while let Some(offset) = line[from..].find(text) {
        let start = from + offset;
        let end = start + text.len();
        let before_ok = !check_before
            || start
                .checked_sub(1)
                .is_none_or(|index| !is_ident_byte(bytes[index]));
        let after_ok = !check_after || bytes.get(end).is_none_or(|b| !is_ident_byte(*b));
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

const fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "target" {
            continue;
        }
        let relative = relative_path(root, &path);
        if EXCLUDED.iter().any(|prefix| relative.starts_with(prefix)) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_files(root, &path, out);
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| EXTENSIONS.contains(&extension))
        {
            out.push(path);
        }
    }
}

fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root exists")
}
