//! View container for managing a declarative UI tree.
//!
//! The [`ViewContainer`] owns one retained root blueprint and its associated
//! component tree, including the unified overlay layer.
//!
//! # Architecture
//!
//! ```text
//! ViewContainer
//!   ├── OverlayHost (retained root blueprint produced once)
//!   ├── Reconciler (manages the unified element tree:
//!   │     OverlayHostElement → user view + OverlayLayerElement)
//!   └── RenderContext (collects primitives for GPU)
//! ```
//!
//! # Example
//!
//! ```ignore
//! use kui::view_host::ViewContainer;
//! use kui::layout::Size;
//!
//! let view_factory = Box::new(|| {
//!     VStack::new((
//!         TextView::new("Hello"),
//!         Button::text("Click"),
//!     ))
//! });
//! let mut container = ViewContainer::new(view_factory, handle, tx);
//!
//! // Handle input events
//! container.handle_input(event);
//!
//! // Layout the view tree
//! container.layout(Size::new(800.0, 600.0));
//!
//! // Render and get primitives
//! let primitives = container.render();
//! ```

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Instant;

use accesskit::{Action, ActionData, ActionRequest, Node, NodeId, TreeId, TreeUpdate};
use parking_lot::RwLock;
use smallvec::SmallVec;

use crate::accessibility::{self, AccessibilityNode};
use crate::animation::{AnimationPolicy, SystemAnimationClock};
use crate::app::wake::WakeSlot;
use crate::app::{ClipboardService, MemoryClipboardService};
use crate::command::CommandRegistry;
use crate::component::AnyElement;
use crate::component::ComponentServices;
#[cfg(feature = "test-introspection")]
use crate::component::DirtyKind;
use crate::component::LayoutCtx;
use crate::component::{
    AnyView, BuildContext, EventContext, EventOutcome, EventPhase, EventTimestamp, FocusReason,
    InputEvent, PointerGestureEvent, PointerSignalEvent,
};
#[cfg(feature = "test-introspection")]
use crate::composites::{
    GridDiagnosticsSnapshot, GridPosition, RealizedGridCellSnapshot, VirtualGridElement,
};
use crate::environment::{AnyThemeController, Environment, SystemColorScheme};
use crate::event::{MOMENTUM_PHASE_HANDOFF_WINDOW, WheelSequenceId};
use crate::frame::{DeferredWork, FrameWorkBudget};
use crate::gesture::{DragPhase, Gesture, GestureArena, PressPhase};
use crate::input::{CursorStyle, Key, KeyboardEvent, NamedKey};
use crate::interaction::{
    ElementId, FocusBehavior, FocusDirection, FocusDomain, FocusIndicatorPolicy, FocusManager,
    FocusedElement, InteractionState, OverlayFocusRestore, SessionRequestScope, SessionRequestSink,
};
use crate::layout::owner::LayoutOwner;
use crate::layout::{BoxConstraints, EdgeInsets, Point, Rect, Size};
use crate::lifecycle::{MountContext, RuntimeContext};
use crate::metrics;
use crate::overlay::host::{OverlayHost, OverlayHostElement};
use crate::overlay::layer::OverlayLayerElement;
use crate::overlay::{
    FocusScopeBehavior, OverlayDismissCallback, OverlayId, OverlayKind, OverlayRequest,
    OverlayRequestKey, OverlayShowOptions,
};
use crate::reactive::{DirtyRegistry, RetainedSetPeak};
use crate::reconciler::Reconciler;
use crate::render::{FrameSnapshot, Primitive, RecordedPrimitives, RenderContext};
use crate::responsive::{ViewportMetrics, install_root_metrics};
use crate::scene::SceneId;
use crate::scheduler::{RedrawSignal, SchedulerBinding};
use crate::spatial::{SpatialEntry, SpatialIndex};
use crate::state::StateStorage;

mod accessibility_tree;
pub use accessibility_tree::AccessibilityEmit;
use accessibility_tree::{A11ySubtree, AccessibilityTarget, SentSubtree};
mod event_dispatch;
mod event_path;
mod hit_test;
mod keyboard_dispatch;
mod overlay_integration;
mod rebuild;
mod session_dispatch;

/// Dispatch channel an element-level event was delivered through.
///
/// Used by the cfg-gated [`DispatchObserver`] hook so test harnesses
/// (currently only `kui-test`) can assert which channel a synthetic
/// input event reached its target through — closing the test gap that
/// previously allowed misrouted events to look correct because tests
/// only called `on_event` directly without verifying the dispatch
/// contract.
///
/// The variants map one-to-one onto the per-element entry points in the
/// dispatch pipeline:
///
/// - [`DispatchChannel::Event`]: target-phase or synthetic delivery via
///   [`AnyElement::on_event`](crate::component::AnyElement::on_event).
/// - [`DispatchChannel::PointerSignal`]: stateless wheel or precision-scroll
///   samples — delivered via
///   [`AnyElement::on_pointer_signal`](crate::component::AnyElement::on_pointer_signal).
/// - [`DispatchChannel::PointerGesture`]: stateful trackpad pan/zoom
///   lifecycle — delivered via
///   [`AnyElement::on_pointer_gesture`](crate::component::AnyElement::on_pointer_gesture).
///   Distinct from [`DispatchChannel::Gesture`] (recognizer arena) and
///   [`DispatchChannel::PointerSignal`] (stateless scroll samples).
/// - [`DispatchChannel::PassiveHoverMove`]: phase-less continuous movement
///   delivered to the topmost passive-hover target via
///   [`AnyElement::on_passive_hover_move`](crate::component::AnyElement::on_passive_hover_move).
/// - [`DispatchChannel::Capture`]: capture-phase delivery via
///   [`AnyElement::on_capture`](crate::component::AnyElement::on_capture).
/// - [`DispatchChannel::Bubble`]: bubble-phase delivery via
///   [`AnyElement::on_bubble`](crate::component::AnyElement::on_bubble).
/// - [`DispatchChannel::Gesture`]: gesture-arena delivery via
///   [`AnyElement::on_gesture`](crate::component::AnyElement::on_gesture).
#[cfg(any(test, feature = "test-introspection"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchChannel {
    /// Target-phase or synthetic event delivered via `on_event`.
    Event,
    /// Stateless wheel or precision-scroll sample delivered via
    /// `on_pointer_signal`.
    PointerSignal,
    /// Stateful trackpad pan/zoom lifecycle delivered via
    /// `on_pointer_gesture`. Note: distinct from
    /// [`DispatchChannel::Gesture`], which is the recognizer-arena
    /// delivery channel.
    PointerGesture,
    /// Phase-less movement delivered to the topmost passive-hover target.
    PassiveHoverMove,
    /// Capture-phase delivery via `on_capture`.
    Capture,
    /// Bubble-phase delivery via `on_bubble`.
    Bubble,
    /// Gesture-arena delivery via `on_gesture`.
    Gesture,
}

/// Cfg-gated observer invoked at every per-element dispatch site so
/// tests can record which element received which event through which
/// channel.
///
/// Production builds (without the `test-introspection` feature and
/// outside `#[cfg(test)]`) do not compile this trait, the matching
/// observer field on [`ViewContainer`], or the no-op recording calls in
/// the dispatcher — so this is zero cost when off.
///
/// Install a recorder via [`ViewContainer::set_dispatch_observer`].
/// The current sole consumer is `kui-test`'s `Harness`, which wraps an
/// `Arc<Mutex<DispatchRecorder>>` so tests can read the captured tuples
/// after the dispatcher returns.
#[cfg(any(test, feature = "test-introspection"))]
pub trait DispatchObserver: Send + 'static {
    /// Record a single per-element dispatch. Called immediately after
    /// the dispatcher invokes the element's per-channel entry point.
    ///
    /// `element_id` is the element that received the event (the
    /// dispatcher's `current_id` for capture/bubble; the target for
    /// target-phase). `event_kind` is a stable `&'static` discriminant
    /// name like `"Scroll"` or `"MouseButton"` produced by the
    /// dispatch-side helpers — useful for human-readable assertions
    /// without bringing the full event payload into the recorder.
    fn record(
        &mut self,
        element_id: crate::interaction::ElementId,
        channel: DispatchChannel,
        event_kind: &'static str,
    );
}

/// A boxed, once-per-window function that creates the retained root blueprint.
///
/// Dynamic descriptions belong in [`crate::reactive::Reactive::scope`]. The
/// root factory is consumed during [`ViewContainer`] construction and can
/// therefore never become an implicit whole-window subscription boundary.
pub type ViewFactory = Box<dyn FnOnce() -> Box<dyn AnyView> + Send>;

/// Explicit causes that are allowed to invalidate the complete retained root.
///
/// Element and reactive invalidations are routed by exact [`ElementId`] through
/// [`DirtyRegistry`]. Keeping the exceptional full-tree causes closed makes a
/// stray boolean unable to silently bulldoze the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FullTreeReconcileReason {
    Environment,
    Theme,
    SizeClass,
}

fn root_environment(mut environment: Environment) -> Environment {
    let scale_factor = environment
        .get::<ViewportMetrics>()
        .map_or(1.0, |metrics| metrics.scale_factor);
    install_root_metrics(&mut environment, Size::ZERO, scale_factor);
    environment
}

/// Runtime binding for a declarative overlay request.
#[derive(Clone)]
struct DeclarativeOverlayState {
    overlay_id: OverlayId,
    /// Provider content generation last synced through the full
    /// fresh-props path (audit C-019). While a re-emitted request
    /// carries the same generation, the provider has not rebuilt since
    /// that sync — its content props are unchanged by construction — so
    /// the sync skips the content build + force-marked reconcile and
    /// only updates the overlay's presentation (kind, dismiss policies).
    content_generation: u64,
    /// For a popup or tooltip whose request names an anchor element, that
    /// element and its local rect in the last request applied to the layer
    /// entry. The post-layout refresh resolves the entry's anchor to window
    /// coordinates from this rect, so while a request names the same element
    /// with the same rect the entry's anchor is the current resolution of
    /// it. A move of bounds without a layout pass checks the element against
    /// the moved subtree. `None` for an overlay whose kind carries its anchor
    /// as it is.
    local_anchor: Option<(ElementId, Rect)>,
    on_dismiss: Option<OverlayDismissCallback>,
    on_pop_attempt: Option<crate::overlay::OverlayPopAttemptCallback>,
}

#[derive(Clone)]
struct PendingFocusRestore {
    target: FocusedElement,
    visible: bool,
}

/// Which geometry snapshot may answer positional queries right now.
///
/// A completed layout makes cached bounds in the live tree internally
/// consistent, even when the R-tree still represents an older frame. A
/// reconcile can then install a new topology before layout has assigned that
/// topology's bounds. During that window no positional snapshot is trusted:
/// walking the live tree would combine new identities with the previous
/// layout's positional slots, while retaining an R-tree would preserve stale
/// participation and ancestor-routing contracts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpatialGeometryAuthority {
    /// The live element topology has completed layout and exact tree queries
    /// are sound. The R-tree may still be lazily stale.
    LiveTree,
    /// The live topology awaits layout. No geometry snapshot is trustworthy,
    /// so positional queries miss safely until layout completes.
    AwaitingLayout,
}

/// Inline path storage for identity-latched gesture targets. Sixteen matches
/// the dispatch stack's hot-path capacity but is not a depth limit: unusually
/// deep trees spill safely to the heap.
type LatchedPath = SmallVec<[usize; 16]>;

/// Provenance of a direct pointer gesture transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GestureSource {
    /// Framework callers without host wheel-sequence metadata.
    Independent,
    /// Direct phase of one host-identified wheel sequence.
    Wheel(WheelSequenceId),
}

/// Identity-owned direct gesture routing state.
#[derive(Clone, Debug)]
struct PointerGestureLatch {
    source: GestureSource,
    target_id: ElementId,
    path: LatchedPath,
}

/// Brief direct-to-momentum handoff state for one wheel sequence.
#[derive(Clone, Debug)]
struct MomentumHandoffCandidate {
    sequence_id: WheelSequenceId,
    target_id: ElementId,
    path: LatchedPath,
    deadline: Instant,
}

/// Identity-owned routing state for an active OS momentum tail.
#[derive(Clone, Debug)]
struct ActiveMomentumTarget {
    sequence_id: WheelSequenceId,
    target_id: ElementId,
    path: LatchedPath,
}

/// The most settle passes one `layout()` call runs after its post-layout
/// hover refresh. One pass finishes the reaction to a hover change; a second
/// covers a reaction that moves content and so changes the hover once more.
/// A reaction that keeps moving content under the pointer changes the hover
/// on every pass, so the bound stops it and leaves the rest to the next frame.
const MAX_HOVER_SETTLE_PASSES: u8 = 2;

/// The hover changes the post-layout hover refresh dispatched inside the
/// current `layout()` call, which that call finishes before it returns.
#[derive(Clone, Copy, Debug, Default)]
struct HoverSettle {
    /// The refresh is dispatching a hover change. Its reactions' redraw
    /// requests are this frame's work, so they ask for no next frame.
    dispatching: bool,
    /// A hover change was dispatched since the last settle pass.
    changed: bool,
    /// A dispatched reaction asked for a redraw that was held back.
    redraw_deferred: bool,
    /// A settle left no work and so dropped a held-back redraw request,
    /// counting on the render that follows `layout()` in a frame. Read by
    /// [`ViewContainer::layout_outside_frame`], whose callers render nothing.
    redraw_dropped: bool,
    /// A settle loop is running: the `layout()` calls it makes do not start
    /// another one.
    settling: bool,
}

/// Container that manages a retained root blueprint and its component tree.
///
/// The constructor consumes its factory exactly once. Reconciliation always
/// borrows the same blueprint; independently reactive descriptions live in
/// retained `ReactiveScope` elements.
pub struct ViewContainer {
    /// The immutable root blueprint retained for this window's lifetime.
    root_blueprint: OverlayHost,
    /// The reconciler for managing the element tree.
    reconciler: Reconciler,
    /// Per-node layout cache, relayout-boundary topology, and incremental dirty
    /// queue for the current layout engine.
    layout_owner: LayoutOwner,
    /// The frame step's work budget (FW1'): the loop's clock, and the
    /// step's deadline while a step runs. Layout and rebuild read it.
    work: FrameWorkBudget,
    /// What this frame's view rebuilds deferred (FW1'): the rebuild's, and
    /// those of the anchored overlays the layout refreshes. An element's
    /// layout deferrals wait in the layout owner. Drained with them by
    /// [`Self::take_deferred_work_into`] in a frame step; outside one, the
    /// rebuild or layout that deferred re-arms them as it returns
    /// ([`Self::rearm_deferred_outside_step`]).
    deferred_work: Vec<DeferredWork>,
    /// Retained buffer the owner's relayout-boundary queue is swapped into by
    /// [`Self::drain_dirty_boundaries`]. Always empty between drains; its
    /// capacity ping-pongs with the owner's queue so an incremental frame's
    /// enqueue/drain cycle never allocates.
    dirty_boundary_scratch: Vec<ElementId>,
    /// Mapping from declarative overlay request keys to active overlay instances.
    declarative_overlays: HashMap<OverlayRequestKey, DeclarativeOverlayState>,
    /// Centralized interaction state (hover, capture, focus).
    interaction_state: InteractionState,
    /// Container-local session ownership request transport.
    session_request_sink: SessionRequestSink,
    /// Exact top-level raw-event/deadline dispatch generation currently open.
    active_session_request_scope: Option<SessionRequestScope>,
    /// Central keyboard focus state across the main tree and overlays.
    focus_manager: FocusManager,
    /// The environment with theme and settings. A frame's reconcile and
    /// overlay sync hold it as a shared snapshot, one reference-count
    /// increment; a write copies it only while such a snapshot is alive.
    environment: Arc<Environment>,
    /// Optional live app theme controller.
    theme_controller: Option<Arc<dyn AnyThemeController>>,
    /// The window's registration on `theme_controller`, detached on drop.
    theme_signal: Option<crate::environment::ThemeSignalHandle>,
    /// Last installed theme revision.
    theme_revision: u64,
    /// Current window/container size.
    size: Size,
    /// Computed bounds for the root element.
    root_bounds: Rect,
    /// Exceptional full-tree invalidation. Exact element work lives in
    /// `DirtyRegistry`; there is deliberately no un-attributed rebuild bool.
    full_tree_reconcile_reason: Option<FullTreeReconcileReason>,
    /// One-shot lifecycle work for mounting the retained blueprint. This is
    /// not an invalidation cause and is permanently cleared by mount or
    /// terminal `clear_root` teardown.
    root_mount_pending: bool,
    /// Whether the container needs layout.
    needs_layout: bool,
    /// Whether the last layout pass ran past its clean early-out; the
    /// frame step copies it into the frame's class.
    laid_out: bool,
    /// Whether the last rebuild ran the tree's reconcile; the frame step
    /// copies it into the frame's class.
    reconciled: bool,
    /// Whether the next layout pass must be a FULL relayout (drop the owner
    /// cache, re-measure the whole tree) rather than an incremental one
    /// (layout-engine-v2 Phase 6). Defaults true (first frame) and is set by
    /// every *coarse* layout trigger whose changed elements are NOT captured
    /// by the per-element dirty signals the incremental path marks — resize,
    /// theme, safe-area, an event-requested layout, overlay structure. Cleared
    /// only at the end of a full pass. A content-only frame (state/factory
    /// rebuild, tree shape stable) leaves it false and takes the incremental
    /// path. Conservative by construction: when in doubt, full is correct.
    needs_full_relayout: bool,
    /// The reconciler `structural_version` the last layout pass ran against.
    /// A change means the tree topology moved (insert/remove/replace), so the
    /// owner's parent/depth links are stale and a full relayout is required.
    last_layout_structural_version: u64,
    /// Single hover tracker covering the unified tree (user view +
    /// overlay subtrees). Drives MouseLeft / PointerEntered synthesis
    /// when the hovered element changes.
    hover: crate::interaction::HoverTracker,
    /// Passive hover tracker for overlay anchors that should observe hover
    /// without becoming the interactive pointer/click target.
    passive_hover: crate::interaction::HoverTracker,
    /// Cached path to currently focused element.
    cached_focus_path: Option<Vec<usize>>,
    /// Active scene for scene-scoped commands in this window.
    active_scene_id: Option<SceneId>,
    /// Whether scene context has been chosen by focus/pointer/removal.
    scene_context_initialized: bool,
    /// Focus target cleared because it temporarily became non-focusable and
    /// requested restoration when it becomes focusable again.
    pending_focus_restore: Option<PendingFocusRestore>,
    /// Runtime context for spawning async tasks.
    runtime_context: RuntimeContext,
    /// Handle to request redraws (for async state updates). Derived from
    /// the [`SchedulerBinding`]; the window's `WakeSlot` it signals lives
    /// privately inside the binding (ADR-008).
    redraw_signal: RedrawSignal,
    /// Per-window service handles (scheduler, clipboard, command registry,
    /// announcer). Owned as a single
    /// [`ComponentServices`] so widgets and contexts thread one cheap handle
    /// instead of growing a new field for every service. Always populated with
    /// the scheduler, clipboard, command registry and announcer by the
    /// container constructors.
    services: ComponentServices,
    /// Sink paired with the [`Announcer`] inside [`Self::services`]. Drained
    /// on each accessibility tree update to surface live-region messages as
    /// virtual nodes.
    announcer_sink: crate::accessibility::AnnouncerSink,
    /// Whether an accessibility `TreeUpdate` has been emitted yet. The first
    /// produced frame must emit to establish the AccessKit tree; thereafter
    /// `accessibility_update` change-gates the rebuild.
    a11y_emitted_once: bool,
    /// Focused element at the last accessibility emit. A focus move with no
    /// tree/layout change (e.g. Tab) still requires a fresh emit.
    a11y_last_focus: Option<ElementId>,
    /// Set whenever the a11y tree may have changed via a non-rebuild path —
    /// `layout()` actually moving bounds (full relayout, or an incremental
    /// drain that re-laid ≥1 boundary), or an event flagging
    /// `needs_accessibility` (in-place semantic update) — and cleared when the
    /// a11y gate emits. Lets a paint-only frame skip the O(tree) a11y rebuild.
    a11y_dirty: bool,
    /// Hover changes the post-layout hover refresh dispatched, which the
    /// same `layout()` call settles before it returns.
    hover_settle: HoverSettle,
    /// Assistive-technology activation latch (audit G7), shared with the
    /// window's AccessKit activation/deactivation handlers via `Arc`. While
    /// `false`, [`Self::accessibility_update`] skips the O(tree) AccessKit
    /// build AND the cross-thread send entirely — AccessKit's
    /// `update_if_active` would discard the update anyway.
    /// The handler flips it on AT connect and pokes a redraw; the next
    /// produced frame emits one whole tree whatever the work budget (FW1'),
    /// satisfying the deferred-activation contract of
    /// `ActivationHandler::request_initial_tree -> None`.
    ///
    /// Defaults to active for containers built without a window (tests and
    /// offscreen harnesses have no platform activation callback); the
    /// windowed path installs an initially-inactive latch via
    /// [`Self::set_accessibility_activation`].
    a11y_activation: Arc<std::sync::atomic::AtomicBool>,
    /// Latch value observed on the previous gate evaluation. An
    /// inactive→active transition forces one full emit regardless of the
    /// change gates.
    a11y_was_active: bool,
    /// Monotonic id salt for announcement virtual nodes (audit C-040).
    /// Platform adapters announce on `node_added` (or a value-CHANGED
    /// `node_updated`) — re-using one id for a repeated identical
    /// announcement would diff as a no-change update and be silently
    /// dropped, so every drained announcement gets a fresh NodeId.
    /// Atomic because [`Self::accessibility_tree_update`] takes `&self`
    /// (matching the sink's interior mutability).
    a11y_announcement_seq: std::sync::atomic::AtomicU64,
    /// Side table resolving every emitted accessibility NodeId back to its
    /// backing element (or a virtual child owned by that element). A retained
    /// element may deliberately project a stable semantic NodeId that differs
    /// from its physical `ElementId`; routing through this table preserves
    /// actions when recycler slots move without conflating semantic and
    /// physical identity. Each entry carries the subtree it was built in
    /// (FW1'): an emit replaces the entries of the subtrees it built, and a
    /// subtree AccessKit holds keeps those it was last sent with, so actions
    /// on its nodes still route. A query ([`Self::accessibility_tree_update`])
    /// replaces the table whole. Mutex (not `&mut`) because that query takes
    /// `&self`, matching the announcer sink's interior mutability.
    a11y_targets: parking_lot::Mutex<HashMap<u64, (A11ySubtree, AccessibilityTarget)>>,
    /// The subtrees AccessKit holds and the root each was last sent with, in
    /// the tree's order (FW1'). Only [`Self::accessibility_update`] writes it.
    a11y_sent: Vec<SentSubtree>,
    /// Subtrees a budgeted emit left to build, oldest first (FW1').
    a11y_pending: Vec<A11ySubtree>,
    /// Number of AccessKit updates (whole or by subtree) built by the
    /// per-frame gate ([`Self::accessibility_update`]). Direct
    /// `accessibility_tree_update` calls (test harness queries) do not
    /// count. Test-only introspection, mirroring
    /// `spatial_index_rebuild_invocations`.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    a11y_tree_builds: u64,
    /// Safe-area insets the window host wants the root layout to start from.
    /// Default zero; embedders publish system bars (custom titlebar, notch,
    /// on-screen keyboard) here and the root [`LayoutContext`] threads it to
    /// every descendant via `cx.safe_area_insets()`. Each
    /// [`crate::component::layout::SafeAreaInset`] modifier inside the tree
    /// adds its own reservation on top.
    root_safe_area_insets: EdgeInsets,
    /// The frame's work-start instant, [`FrameInfo::now`]: build, layout and
    /// render sample it, and so does the rebuild's long-press pump.
    /// `FrameStep::run` sets it before [`SchedulerBinding::fire`], which
    /// admits parked registrations by the same instant, so a consumer that
    /// compares a stored deadline sees every registration that fired this
    /// frame as due.
    ///
    /// It is one of three clocks a frame carries:
    /// - `FrameInfo::now` (this): the loop's clock sample, or V(k) for a
    ///   frame labelled into a slot that begins just after the sample.
    ///   Deadlines compare against it.
    /// - `FrameInfo::begin`, which [`SchedulerBinding::current_frame_time`]
    ///   holds: V(k), the start of the frame's slot, at or before `now`.
    ///   The registry's wake and stats read it.
    /// - The loop's raw clock sample, which only stamps the frame's metrics
    ///   (`ProduceStart`) and measures its cost `u`. It is `now` except in
    ///   the labelled case, where it lies up to the scheduler's jitter
    ///   tolerance (250 us) before V(k).
    ///
    /// [`FrameInfo::now`]: crate::frame::FrameInfo::now
    animation_time: Instant,
    /// Per-window frame scheduler. Owns the frame registrations whose
    /// `registration_stats()` the test harness reads to decide when
    /// `pump_until_idle` settles.
    scheduler: Arc<SchedulerBinding>,
    /// Registry of dirty element IDs (shared with reactive state primitives).
    dirty_registry: Arc<DirtyRegistry>,
    /// Central state storage for element-local state (`Signal<T>`).
    state_storage: Arc<RwLock<StateStorage>>,
    /// R-tree spatial index for O(log n) hit-testing.
    spatial_index: SpatialIndex,
    /// R-tree spatial index for passive hover anchors such as tooltips.
    passive_hover_index: SpatialIndex,
    /// Unclipped candidates below declared rigid-translation children.
    /// Queried only while attributed offset-only geometry is pending.
    translated_spatial_index: SpatialIndex,
    /// Passive-hover counterpart to `translated_spatial_index`.
    translated_passive_hover_index: SpatialIndex,
    /// Maps every `ElementId` to its path in the element tree, populated
    /// during layout alongside the spatial index. Capture routing and
    /// `PointerSession::holder` resolution read paths from here at
    /// dispatch time; unlike the spatial R-tree, this index includes
    /// non-hit-testing ancestors so a gesture's holder can sit above the
    /// element actually receiving the press.
    ///
    /// Paths are [`Arc<[usize]>`] so routing refreshes and spatial-index walks
    /// share one allocation per element instead of cloning a `Vec` for each.
    /// Every completed layout refreshes this map independently of the R-tree:
    /// layout-time virtualizers may recycle or compact children without
    /// advancing the reconciler's structural version. Unchanged paths reuse
    /// their existing `Arc`; removed ids are pruned by the live census.
    /// Both id maps use FxHash: routing and every spatial walk hash ids on
    /// the frame path, ids are internal (no HashDoS exposure), and a fixed
    /// hasher keeps the pass at which churn regrows a map seed-independent.
    id_to_path: rustc_hash::FxHashMap<ElementId, Arc<[usize]>>,
    /// Maps hit-test-participating ElementIds to their absolute bounds at the
    /// last spatial-index build. Outside-press blur reads pointer targets here.
    id_to_bounds: rustc_hash::FxHashMap<ElementId, Rect>,
    /// `Reconciler::tree_version` at the time `rebuild_spatial_index`
    /// last ran. If the current tree_version matches AND
    /// `layout_changed_since_last_index_rebuild` is false, the cached
    /// indices are still valid — skip the rebuild.
    ///
    /// See ADR-018 (forthcoming) for the cache invariant.
    cached_structural_version: Option<u64>,
    /// Set by any path that may shift element bounds. While true *and* the live
    /// tree has completed layout, point queries use exact current geometry and
    /// defer R-tree materialization. Structural reconciliation instead switches
    /// [`spatial_geometry_authority`](Self::spatial_geometry_authority) to a
    /// safe-miss state until the new topology completes layout.
    layout_changed_since_last_index_rebuild: bool,
    /// Separates a lazily stale index backed by valid live-tree geometry from a
    /// reconciled topology whose cached bounds still belong to the previous
    /// layout. See [`SpatialGeometryAuthority`].
    spatial_geometry_authority: SpatialGeometryAuthority,
    /// Rigid translations rooted at declared moving content children,
    /// accumulated since the last spatial-index build. Valid only while
    /// `spatial_change_is_translations` is true.
    translated_subtrees: SmallVec<[hit_test::SpatialTranslation; 2]>,
    /// True when every geometry mutation since the last index build is fully
    /// represented by `translated_subtrees`. Any unattributed mutation clears
    /// this mode and uses the conservative live-tree fallback.
    spatial_change_is_translations: bool,
    /// Gesture arena for recognizing high-level gestures.
    gesture_arena: GestureArena,
    /// Element that started the current gesture (receives gesture events).
    ///
    /// The id is the source of truth; the path is a positional cache
    /// re-verified against the id on every dispatch (audit G2 — the
    /// capture-channel discipline).
    gesture_target: Option<(ElementId, LatchedPath)>,
    /// Identity-owned target for the current direct pointer gesture. Source
    /// tagging prevents late terminal phases from closing a newer transaction.
    pointer_gesture_latch: Option<PointerGestureLatch>,
    /// Direct-wheel owner awaiting the first phase of its OS momentum tail.
    momentum_handoff_candidate: Option<MomentumHandoffCandidate>,
    /// Identity-owned target for the active OS momentum tail.
    active_momentum_target: Option<ActiveMomentumTarget>,
    /// Wall-clock one-shot for the active press's long-press deadline
    /// (audit G3). Armed when a press with a pending long-press starts
    /// (the scrollbar idle-fade deadline pattern); the deadline registration
    /// parks until `started_at + long_press_min_duration` and then fires a
    /// Rebuild frame, whose rebuild pumps
    /// [`Self::pump_long_press_deadline`]. Dropped (cancelling the
    /// registration) on release / cancel / slop-poisoning, and after the fire.
    pub(super) long_press_timer: Option<crate::scheduler::FrameRegistration>,
    /// Deadline the armed `long_press_timer` targets, used to skip
    /// re-registering for an unchanged deadline.
    long_press_deadline_armed: Option<Instant>,
    /// Actual input timestamp that armed the current long-press deadline.
    /// Deadline-fired session promotion reuses it instead of fabricating a
    /// timestamp for ownership cleanup.
    long_press_source_timestamp: Option<EventTimestamp>,
    // --- Reusable buffers to avoid per-frame allocations ---
    /// Reusable render context (cleared and reused each frame).
    render_ctx: RenderContext,
    /// Reusable path storage for spatial and focus tree traversals.
    spatial_path: Vec<usize>,
    /// Ping-pong consumer storage for paint-only dirty ids. The registry
    /// swaps its producer set with this retained frame set so both hash-table
    /// capacities remain warm across frames.
    paint_dirty_scratch: rustc_hash::FxHashSet<ElementId>,
    paint_dirty_scratch_peak: RetainedSetPeak,
    /// Retained consumer half of the accessibility-only dirty lane.
    accessibility_dirty_scratch: rustc_hash::FxHashSet<ElementId>,
    accessibility_dirty_scratch_peak: RetainedSetPeak,
    /// Retained consumer halves of the reconciler and registry layout lanes.
    /// Both full and incremental layout return these capacities for reuse.
    scratch_layout_dirty: rustc_hash::FxHashSet<ElementId>,
    scratch_layout_dirty_peak: RetainedSetPeak,
    scratch_layout_changed: rustc_hash::FxHashSet<ElementId>,
    scratch_layout_changed_peak: RetainedSetPeak,
    /// Overlay-bookkeeping changed outside the rebuild flow (audit G8):
    /// the event-path dismissal drain (`process_overlay_dismiss_requests`)
    /// removed declarative entries / started exits, so the next `rebuild()`
    /// must still take the declarative overlay sync (collect the requests,
    /// then `run_overlay_sync` when a request or a live declarative overlay
    /// remains) even on a frame with no rebuild-dirty work. All other
    /// overlay-request mutations happen during recompose
    /// (`should_rebuild_tree`), so paint-only frames skip the full-tree
    /// overlay-request collection entirely.
    overlay_sync_pending: bool,
    /// Live overlay-provider element ids (audit C-019), fed by the
    /// mount lifecycle: every `MountContext` this container creates
    /// carries a handle, so the lifecycle wrapper registers providers
    /// on each mount walk — including the layout-time walks lazy
    /// containers run with retained context clones. The overlay sync
    /// resolves these ids through `id_to_path` (O(providers x depth))
    /// instead of collecting requests via a whole-tree walk per frame;
    /// ids that stop resolving are pruned after a fresh `id_to_path`
    /// rebuild proves them unreachable.
    overlay_providers: crate::component::OverlayProviderRegistry,
    /// Reusable id snapshot buffer for the registry-based overlay
    /// collection (cleared and refilled per pass, capacity retained).
    overlay_provider_scratch: Vec<ElementId>,
    /// Reusable buffer for the same collection's providers resolved to
    /// their tree paths and sorted into walk order. Emptied after each
    /// pass so it holds no path between passes; its capacity is kept, so
    /// a pass whose providers emit no request allocates nothing.
    overlay_provider_paths: Vec<(Arc<[usize]>, ElementId)>,
    /// Whether the next post-render paint-flag clear may take the
    /// aggregate-gated scoped walk (audit I2) instead of the full tree
    /// walk. `true` only while every `needs_paint` set since the last
    /// clear is aggregate-covered — i.e. came from registry paint-kind
    /// marks, whose mark paths maintain `descendant_needs_paint` on
    /// ancestors, or event paint outcomes (ADR-016), whose automatic mark
    /// is followed by a walk of the delivery path that sets it. Poisoned
    /// (set `false`) by every channel that can set paint flags WITHOUT
    /// the aggregate: the long-press deadline pump, accessibility actions,
    /// recompose frames (rebuild-implied paint + fresh builds), overlay
    /// sync, and any layout pass that gets past its early-out
    /// (layout-implied paint + layout-time builds). A handler's own call
    /// to a public `DirtyFlags::mark_*` method, wherever it runs, is
    /// caught at the clear instead (`marks_at_last_clear`). In debug
    /// builds every scoped clear is followed by a whole-tree check that
    /// no `needs_paint` survived it. Consumed and re-armed by
    /// `render_recorded` after each clear: the clear itself restores
    /// the clean-slate baseline the flag describes.
    scoped_paint_clear_ok: bool,
    /// [`crate::component::uncovered_paint_marks`] as read at the last
    /// paint-flag clear. A different reading at the next clear means some
    /// handler on this thread called a public `DirtyFlags::mark_*` method
    /// in between (an input handler, a command from menu glue, a focus
    /// event of a programmatic request, a timer), so that clear must be
    /// the full walk whatever the frame's classification said.
    marks_at_last_clear: u64,
    /// Scoped clears the mark-count comparison turned into full walks: the
    /// frame's classification missed a mark no aggregate covered. Read by
    /// [`Self::paint_clear_overrides`].
    paint_clear_overrides: u64,
    /// The [`crate::component::interactive::auto_focus_arm_generation`]
    /// value this container last claimed before scanning for pending
    /// auto-focus (audit G8). Every site that arms an
    /// `AutoFocusElement` bumps the global generation; a match here
    /// proves the post-layout `apply_pending_auto_focus` walk would
    /// find nothing.
    auto_focus_generation_seen: u64,
    /// The [`crate::state::focus_request_generation`] value this
    /// container last claimed before walking for programmatic focus
    /// requests (audit G8). `request_focus` / `request_blur` bump the
    /// global generation; a mismatch here means a request may be pending
    /// somewhere in the tree.
    focus_request_generation_seen: u64,
    /// Whether the focus gates read the censuses of the arms made on this
    /// thread instead of the process-wide ones
    /// ([`Self::scope_focus_censuses_to_thread`]). Test-only.
    #[cfg(test)]
    thread_focus_censuses: bool,
    /// Reusable scratch for the per-layout environment snapshot. Each
    /// `layout()` needs an owned `Environment` decoupled from `self` (so the
    /// `&mut self` overlay refresh can run while the layout/overlay contexts
    /// hold it by reference). Rather than copy the environment into a fresh
    /// `Environment` — an `FxHashMap` allocation every frame — we `clone_from`
    /// into this buffer (which reuses its capacity, see
    /// `Environment::clone_from`), `mem::take` it out for the frame, and put
    /// it back before returning so the capacity persists across frames.
    scratch_frame_environment: Environment,
    /// Cfg-gated dispatch-channel observer. `kui-test` installs an
    /// `Arc<Mutex<DispatchRecorder>>`-backed observer here so tests can
    /// assert which channel (Event / PointerSignal / PointerGesture / Capture /
    /// Bubble / Gesture) delivered a synthetic event to a given element. Always
    /// `None` in production builds — the field itself is `#[cfg]`-gated
    /// so it does not exist there at all.
    #[cfg(any(test, feature = "test-introspection"))]
    dispatch_observer: Option<Box<dyn DispatchObserver>>,
    /// Per-container counter of how many times the outer
    /// `rebuild_spatial_index` *executed its rebuild path* (cache
    /// misses). Cache hits do NOT bump this counter — that's the whole
    /// point: a quiet-frame test asserts this stays flat across
    /// successive pumps.
    ///
    /// Gated to test builds because the production global metric
    /// (`spatial_rebuild_count`) ticks three times per call (once per
    /// inner R-tree rebuild) and requires the `metrics` cargo feature.
    /// This counter sidesteps both and is observable per-container.
    #[cfg(any(test, feature = "test-introspection"))]
    spatial_index_rebuild_invocations: u64,
    /// Per-container counter of how many times `rebuild_spatial_index`
    /// actually re-loaded the R-trees via `bulk_load` (a true cache
    /// miss *and* a change in the collected entries). Distinct from
    /// [`Self::spatial_index_rebuild_invocations`]: that counts every
    /// time the outer cache gate fell through and we re-walked the
    /// tree; this counts only the frames where the walk produced
    /// entries that differed from the trees' current contents, forcing
    /// the two `bulk_load` allocations. A layout-every-frame app whose
    /// interactive bounds are stationary (charts) bumps the former on
    /// every frame but should leave this flat.
    #[cfg(any(test, feature = "test-introspection"))]
    spatial_index_bulk_rebuilds: u64,
    /// Number of full-tree overlay-request collection walks
    /// (`collect_overlay_requests`) this container has run, counted at
    /// the two call sites (declarative sync + anchored refresh).
    /// Audit G8 pins that paint-only frames leave this flat. Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    overlay_collect_walks: u64,
    /// Number of ELEMENTS visited across all overlay-request collection
    /// passes (audit C-019). Distinct from
    /// [`Self::overlay_collect_walks`], which counts collection PASSES:
    /// this counter measures walk breadth, so the C-019 pin can assert
    /// that per-frame collection work tracks the number of live overlay
    /// providers rather than the size of the element tree. Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    overlay_collect_visits: u64,
    /// Number of times the incremental relayout drain had to resolve a
    /// boundary element via the full-tree DFS fallback instead of the
    /// `id_to_path` index (audit G8). Stays flat when the index serves
    /// every boundary. Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    boundary_dfs_fallbacks: u64,
    /// Number of path nodes visited while validating active pointer-session
    /// holders after layout. The routing census must keep this O(depth).
    #[cfg(any(test, feature = "test-introspection"))]
    session_validation_path_visits: u64,
    /// Number of full-tree focus scans (`apply_pending_auto_focus` /
    /// `apply_pending_focus_requests`) initiated by the per-frame layout
    /// pass (audit G8). Lazy, event-driven chain refreshes (Tab
    /// traversal, removal restoration) do not count. Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    layout_focus_walks: u64,
    /// Number of layout passes that took the FULL branch (owner cache
    /// cleared, whole tree re-measured) rather than the incremental
    /// boundary drain. Audit C-019 pins that positional-only overlay
    /// updates (a follow-cursor tooltip tracking the pointer) stay off
    /// this counter. Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    full_relayout_passes: u64,
    /// Number of settle passes run after a post-layout hover refresh that
    /// dispatched a hover change. A layout that changes no hover runs none.
    /// Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    hover_settle_passes: u64,
    /// Reusable spatial-index collection buffers: the unified
    /// (click+scroll) entry vector and the passive-hover entry vector,
    /// each double-buffered (current + next) for the entry-equality skip.
    /// Held across frames so the steady-state rebuild path neither
    /// reallocates the entry vectors nor reconstructs path `Arc`s when
    /// the topology is unchanged. See `rebuild_spatial_index`.
    spatial_scratch: hit_test::SpatialScratch,
    /// Overflow events from the most recent layout pass, retained across frames
    /// so the debug overlay keeps drawing while layout is cached.
    last_overflow_events: Vec<crate::layout::LayoutOverflowEvent>,
    /// Sink kept alive when the overlay is enabled (None otherwise).
    _overlay_sink_guard: Option<crate::layout::OverflowSinkGuard>,
}

impl ViewContainer {
    /// Create a new container with a view factory.
    ///
    /// # Arguments
    ///
    /// * `view_factory` - Closure that produces the root view
    /// * `runtime_handle` - Tokio runtime handle for spawning async tasks
    /// * `wake` - The window's wake slot; frame requests signal it
    pub fn new(
        view_factory: ViewFactory,
        runtime_handle: tokio::runtime::Handle,
        wake: Arc<WakeSlot>,
    ) -> Self {
        Self::with_runtime_context(view_factory, RuntimeContext::new(runtime_handle), wake)
    }

    /// Create a container from KUI's shared runtime context.
    #[allow(clippy::too_many_lines)] // Per-window field initialization, including dirty tables and peaks.
    pub fn with_runtime_context(
        view_factory: ViewFactory,
        runtime_context: RuntimeContext,
        wake: Arc<WakeSlot>,
    ) -> Self {
        let root_blueprint = OverlayHost::new(view_factory());
        // The window's wake slot enters here and is held only by the
        // scheduler binding; everything else requests frames through
        // RedrawSignal::notify (ADR-008).
        let scheduler = SchedulerBinding::new(Arc::new(SystemAnimationClock) as Arc<_>, wake);
        let redraw_signal = scheduler.redraw_signal();
        let dirty_registry = Arc::new(DirtyRegistry::with_redraw_signal(redraw_signal.clone()));
        scheduler.attach_dirty_registry(&dirty_registry);
        let (announcer, announcer_sink) = crate::accessibility::Announcer::pair();

        // Create state storage for element-local state (`Signal<T>`)
        let state_storage = Arc::new(RwLock::new(StateStorage::new(
            dirty_registry.clone(),
            redraw_signal.clone(),
        )));

        // Every production unmount walk tears state down through this
        // storage, so its retirement log is the per-element removal feed for
        // the layout owner (`forget_retired_layout_nodes`).
        state_storage.write().log_retired_elements();

        // Create reconciler and set up state cleanup on unmount
        let mut reconciler = Reconciler::with_runtime(runtime_context.clone());
        reconciler.set_state_storage(state_storage.clone());

        Self {
            root_blueprint,
            reconciler,
            layout_owner: LayoutOwner::new(),
            work: FrameWorkBudget::default(),
            deferred_work: Vec::new(),
            dirty_boundary_scratch: Vec::new(),
            declarative_overlays: HashMap::new(),
            interaction_state: InteractionState::new(),
            session_request_sink: SessionRequestSink::new(),
            active_session_request_scope: None,
            focus_manager: FocusManager::new(),
            environment: Arc::new(root_environment(Environment::new())),
            theme_controller: None,
            theme_signal: None,
            theme_revision: 0,
            size: Size::ZERO,
            root_bounds: Rect::ZERO,
            full_tree_reconcile_reason: None,
            root_mount_pending: true,
            needs_layout: true,
            laid_out: false,
            reconciled: false,
            needs_full_relayout: true,
            last_layout_structural_version: 0,
            hover: crate::interaction::HoverTracker::new(),
            passive_hover: crate::interaction::HoverTracker::new(),
            cached_focus_path: None,
            active_scene_id: None,
            scene_context_initialized: false,
            pending_focus_restore: None,
            runtime_context,
            redraw_signal,
            services: ComponentServices::new()
                .with_scheduler(Arc::clone(&scheduler))
                .with_clipboard(MemoryClipboardService::shared())
                .with_command_registry(CommandRegistry::new())
                .with_announcer(announcer),
            announcer_sink,
            a11y_emitted_once: false,
            a11y_last_focus: None,
            a11y_dirty: false,
            hover_settle: HoverSettle::default(),
            a11y_activation: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            a11y_was_active: false,
            a11y_announcement_seq: std::sync::atomic::AtomicU64::new(0),
            a11y_targets: parking_lot::Mutex::new(HashMap::new()),
            a11y_sent: Vec::new(),
            a11y_pending: Vec::new(),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            a11y_tree_builds: 0,
            root_safe_area_insets: EdgeInsets::ZERO,
            animation_time: Instant::now(),
            scheduler,
            dirty_registry,
            state_storage,
            spatial_index: SpatialIndex::new(),
            passive_hover_index: SpatialIndex::new(),
            translated_spatial_index: SpatialIndex::new(),
            translated_passive_hover_index: SpatialIndex::new(),
            id_to_path: rustc_hash::FxHashMap::default(),
            id_to_bounds: rustc_hash::FxHashMap::default(),
            // No prior rebuild: first call must miss the cache.
            cached_structural_version: None,
            // First rebuild must execute regardless of tree_version
            // (the indices start empty, so even an empty tree needs
            // the rebuild path to update `cached_tree_version`).
            layout_changed_since_last_index_rebuild: true,
            // No topology has completed layout yet; positional queries must
            // remain safe misses until the first spatial frame is seeded.
            spatial_geometry_authority: SpatialGeometryAuthority::AwaitingLayout,
            translated_subtrees: SmallVec::new(),
            spatial_change_is_translations: false,
            gesture_arena: Self::create_gesture_arena(),
            gesture_target: None,
            pointer_gesture_latch: None,
            momentum_handoff_candidate: None,
            active_momentum_target: None,
            long_press_timer: None,
            long_press_deadline_armed: None,
            long_press_source_timestamp: None,
            // Reusable buffers - pre-allocate with reasonable capacity
            render_ctx: RenderContext::with_capacity(256),
            spatial_path: Vec::with_capacity(16),
            paint_dirty_scratch: rustc_hash::FxHashSet::default(),
            paint_dirty_scratch_peak: RetainedSetPeak::default(),
            accessibility_dirty_scratch: rustc_hash::FxHashSet::default(),
            accessibility_dirty_scratch_peak: RetainedSetPeak::default(),
            scratch_layout_dirty: rustc_hash::FxHashSet::default(),
            scratch_layout_dirty_peak: RetainedSetPeak::default(),
            scratch_layout_changed: rustc_hash::FxHashSet::default(),
            scratch_layout_changed_peak: RetainedSetPeak::default(),
            overlay_sync_pending: false,
            overlay_providers: crate::component::OverlayProviderRegistry::new(),
            overlay_provider_scratch: Vec::new(),
            overlay_provider_paths: Vec::new(),
            scoped_paint_clear_ok: true,
            marks_at_last_clear: 0,
            paint_clear_overrides: 0,
            auto_focus_generation_seen: 0,
            focus_request_generation_seen: 0,
            #[cfg(test)]
            thread_focus_censuses: false,
            scratch_frame_environment: Environment::new(),
            #[cfg(any(test, feature = "test-introspection"))]
            dispatch_observer: None,
            #[cfg(any(test, feature = "test-introspection"))]
            spatial_index_rebuild_invocations: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            spatial_index_bulk_rebuilds: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            overlay_collect_walks: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            overlay_collect_visits: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            boundary_dfs_fallbacks: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            session_validation_path_visits: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            layout_focus_walks: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            full_relayout_passes: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            hover_settle_passes: 0,
            spatial_scratch: hit_test::SpatialScratch::default(),
            last_overflow_events: Vec::new(),
            _overlay_sink_guard: crate::view_host::debug_overlay::overlay_enabled()
                .then(crate::layout::install_overflow_sink),
        }
    }

    /// Create a container with a custom environment.
    ///
    /// # Arguments
    ///
    /// * `view_factory` - Closure that produces the root view
    /// * `environment` - Custom environment with theme and settings
    /// * `runtime_handle` - Tokio runtime handle for spawning async tasks
    /// * `wake` - The window's wake slot; frame requests signal it
    pub fn with_environment(
        view_factory: ViewFactory,
        environment: Environment,
        runtime_handle: tokio::runtime::Handle,
        wake: Arc<WakeSlot>,
    ) -> Self {
        Self::with_environment_and_runtime_context(
            view_factory,
            environment,
            RuntimeContext::new(runtime_handle),
            wake,
        )
    }

    /// Create a container with a custom environment and runtime context.
    #[allow(clippy::too_many_lines)] // Per-window field initialization, including dirty tables and peaks.
    pub fn with_environment_and_runtime_context(
        view_factory: ViewFactory,
        environment: Environment,
        runtime_context: RuntimeContext,
        wake: Arc<WakeSlot>,
    ) -> Self {
        let root_blueprint = OverlayHost::new(view_factory());
        let environment = root_environment(environment);
        // The window's wake slot enters here and is held only by the
        // scheduler binding; everything else requests frames through
        // RedrawSignal::notify (ADR-008).
        let scheduler = SchedulerBinding::new(Arc::new(SystemAnimationClock) as Arc<_>, wake);
        let redraw_signal = scheduler.redraw_signal();
        let dirty_registry = Arc::new(DirtyRegistry::with_redraw_signal(redraw_signal.clone()));
        scheduler.attach_dirty_registry(&dirty_registry);
        let (announcer, announcer_sink) = crate::accessibility::Announcer::pair();

        // Create state storage for element-local state (Signal<T>)
        let state_storage = Arc::new(RwLock::new(StateStorage::new(
            dirty_registry.clone(),
            redraw_signal.clone(),
        )));

        // Every production unmount walk tears state down through this
        // storage, so its retirement log is the per-element removal feed for
        // the layout owner (`forget_retired_layout_nodes`).
        state_storage.write().log_retired_elements();

        // Create reconciler and set up state cleanup on unmount
        let mut reconciler = Reconciler::with_runtime(runtime_context.clone());
        reconciler.set_state_storage(state_storage.clone());

        Self {
            root_blueprint,
            reconciler,
            layout_owner: LayoutOwner::new(),
            work: FrameWorkBudget::default(),
            deferred_work: Vec::new(),
            dirty_boundary_scratch: Vec::new(),
            declarative_overlays: HashMap::new(),
            interaction_state: InteractionState::new(),
            session_request_sink: SessionRequestSink::new(),
            active_session_request_scope: None,
            focus_manager: FocusManager::new(),
            environment: Arc::new(environment),
            theme_controller: None,
            theme_signal: None,
            theme_revision: 0,
            size: Size::ZERO,
            root_bounds: Rect::ZERO,
            full_tree_reconcile_reason: None,
            root_mount_pending: true,
            needs_layout: true,
            laid_out: false,
            reconciled: false,
            needs_full_relayout: true,
            last_layout_structural_version: 0,
            hover: crate::interaction::HoverTracker::new(),
            passive_hover: crate::interaction::HoverTracker::new(),
            cached_focus_path: None,
            active_scene_id: None,
            scene_context_initialized: false,
            pending_focus_restore: None,
            runtime_context,
            redraw_signal,
            services: ComponentServices::new()
                .with_scheduler(Arc::clone(&scheduler))
                .with_clipboard(MemoryClipboardService::shared())
                .with_command_registry(CommandRegistry::new())
                .with_announcer(announcer),
            announcer_sink,
            a11y_emitted_once: false,
            a11y_last_focus: None,
            a11y_dirty: false,
            hover_settle: HoverSettle::default(),
            a11y_activation: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            a11y_was_active: false,
            a11y_announcement_seq: std::sync::atomic::AtomicU64::new(0),
            a11y_targets: parking_lot::Mutex::new(HashMap::new()),
            a11y_sent: Vec::new(),
            a11y_pending: Vec::new(),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            a11y_tree_builds: 0,
            root_safe_area_insets: EdgeInsets::ZERO,
            animation_time: Instant::now(),
            scheduler,
            dirty_registry,
            state_storage,
            spatial_index: SpatialIndex::new(),
            passive_hover_index: SpatialIndex::new(),
            translated_spatial_index: SpatialIndex::new(),
            translated_passive_hover_index: SpatialIndex::new(),
            id_to_path: rustc_hash::FxHashMap::default(),
            id_to_bounds: rustc_hash::FxHashMap::default(),
            // No prior rebuild: first call must miss the cache.
            cached_structural_version: None,
            // First rebuild must execute regardless of tree_version
            // (the indices start empty, so even an empty tree needs
            // the rebuild path to update `cached_tree_version`).
            layout_changed_since_last_index_rebuild: true,
            // No topology has completed layout yet; positional queries must
            // remain safe misses until the first spatial frame is seeded.
            spatial_geometry_authority: SpatialGeometryAuthority::AwaitingLayout,
            translated_subtrees: SmallVec::new(),
            spatial_change_is_translations: false,
            gesture_arena: Self::create_gesture_arena(),
            gesture_target: None,
            pointer_gesture_latch: None,
            momentum_handoff_candidate: None,
            active_momentum_target: None,
            long_press_timer: None,
            long_press_deadline_armed: None,
            long_press_source_timestamp: None,
            // Reusable buffers - pre-allocate with reasonable capacity
            render_ctx: RenderContext::with_capacity(256),
            spatial_path: Vec::with_capacity(16),
            paint_dirty_scratch: rustc_hash::FxHashSet::default(),
            paint_dirty_scratch_peak: RetainedSetPeak::default(),
            accessibility_dirty_scratch: rustc_hash::FxHashSet::default(),
            accessibility_dirty_scratch_peak: RetainedSetPeak::default(),
            scratch_layout_dirty: rustc_hash::FxHashSet::default(),
            scratch_layout_dirty_peak: RetainedSetPeak::default(),
            scratch_layout_changed: rustc_hash::FxHashSet::default(),
            scratch_layout_changed_peak: RetainedSetPeak::default(),
            overlay_sync_pending: false,
            overlay_providers: crate::component::OverlayProviderRegistry::new(),
            overlay_provider_scratch: Vec::new(),
            overlay_provider_paths: Vec::new(),
            scoped_paint_clear_ok: true,
            marks_at_last_clear: 0,
            paint_clear_overrides: 0,
            auto_focus_generation_seen: 0,
            focus_request_generation_seen: 0,
            #[cfg(test)]
            thread_focus_censuses: false,
            scratch_frame_environment: Environment::new(),
            #[cfg(any(test, feature = "test-introspection"))]
            dispatch_observer: None,
            #[cfg(any(test, feature = "test-introspection"))]
            spatial_index_rebuild_invocations: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            spatial_index_bulk_rebuilds: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            overlay_collect_walks: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            overlay_collect_visits: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            boundary_dfs_fallbacks: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            session_validation_path_visits: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            layout_focus_walks: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            full_relayout_passes: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            hover_settle_passes: 0,
            spatial_scratch: hit_test::SpatialScratch::default(),
            last_overflow_events: Vec::new(),
            _overlay_sink_guard: crate::view_host::debug_overlay::overlay_enabled()
                .then(crate::layout::install_overflow_sink),
        }
    }

    /// Get the environment.
    #[inline]
    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    /// Get a mutable reference to the environment.
    #[inline]
    pub fn environment_mut(&mut self) -> &mut Environment {
        self.request_full_tree_reconcile(FullTreeReconcileReason::Environment);
        Arc::make_mut(&mut self.environment)
    }

    /// Install a dispatch-channel observer. The observer's
    /// [`DispatchObserver::record`] method is invoked at every
    /// per-element dispatch site so tests can assert which channel
    /// (`Event` / `PointerSignal` / `PointerGesture` / `PassiveHoverMove` /
    /// `Capture` / `Bubble` / `Gesture`)
    /// delivered an event to a given element.
    ///
    /// Only one observer is held at a time; calling this replaces any
    /// previously-installed observer.
    ///
    /// This method is cfg-gated and only exists in `#[cfg(test)]` or
    /// when the `test-introspection` feature is enabled. Production
    /// builds never carry the field.
    #[cfg(any(test, feature = "test-introspection"))]
    pub fn set_dispatch_observer(&mut self, observer: Box<dyn DispatchObserver>) {
        self.dispatch_observer = Some(observer);
    }

    /// Number of times `rebuild_spatial_index` *actually rebuilt* the
    /// spatial indices for this container (cache misses). Cache hits do
    /// not bump this counter. Test-only — production builds do not
    /// carry the underlying field.
    ///
    /// Phase 1.2 of the allocation-reduction plan pins the contract
    /// that this stays flat across quiet pump frames, where neither
    /// `Reconciler::tree_version` nor the layout-bounds dirtiness
    /// flag has advanced.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn spatial_index_rebuild_invocations(&self) -> u64 {
        self.spatial_index_rebuild_invocations
    }

    /// Number of times `rebuild_spatial_index` actually re-loaded the
    /// R-trees via `bulk_load` for this container — a cache miss whose
    /// freshly-collected entries differed from the trees' current
    /// contents. Frames where the walk produced byte-identical entries
    /// (stationary interactive bounds under a per-frame layout, e.g.
    /// charts) do NOT bump this counter even though
    /// [`Self::spatial_index_rebuild_invocations`] does. Test-only —
    /// production builds do not carry the underlying field.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn spatial_index_bulk_rebuilds(&self) -> u64 {
        self.spatial_index_bulk_rebuilds
    }

    /// Number of layout passes that took the FULL branch (owner cache
    /// cleared, whole tree re-measured) for this container. Audit C-019
    /// pins that positional-only overlay updates — a follow-cursor
    /// tooltip tracking pointer moves — do not bump this counter.
    /// Test-only — production builds do not carry the underlying field.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn full_relayout_passes(&self) -> u64 {
        self.full_relayout_passes
    }

    /// Number of settle passes `layout()` ran after a post-layout hover
    /// refresh that dispatched a hover change. Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn hover_settle_passes(&self) -> u64 {
        self.hover_settle_passes
    }

    /// Exact retained layout-owner element census. Test-only introspection for
    /// proving that scoped structural updates prune every stale owner record.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn layout_owner_node_ids_snapshot(&self) -> rustc_hash::FxHashSet<ElementId> {
        self.layout_owner.node_ids_snapshot()
    }

    /// Exact pending layout-owner queue. Test-only introspection for checking
    /// that its ordered queue and membership set remain synchronized.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn layout_owner_pending_ids_snapshot(&self) -> Vec<ElementId> {
        self.layout_owner.pending_layout_ids_snapshot()
    }

    /// Exact pending layout-owner membership set. Test-only introspection for
    /// checking that scoped structural pruning leaves no stale boundary IDs.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn layout_owner_pending_set_snapshot(&self) -> rustc_hash::FxHashSet<ElementId> {
        self.layout_owner.pending_layout_set_snapshot()
    }

    /// Internal helper for the cfg-gated dispatch-channel recording.
    ///
    /// Invoked at every per-element dispatch site (capture/target/bubble,
    /// pointer-signal, gesture, synthetic Event delivery) immediately
    /// after the dispatcher invokes the matching element entry point.
    /// `element_id` is optional so callers in the capture/bubble walks
    /// can pass through `path.node_at(depth).id` without an extra check.
    #[cfg(any(test, feature = "test-introspection"))]
    #[inline]
    pub(crate) fn record_dispatch(
        &mut self,
        element_id: Option<ElementId>,
        channel: DispatchChannel,
        event_kind: &'static str,
    ) {
        if let (Some(observer), Some(id)) = (self.dispatch_observer.as_mut(), element_id) {
            observer.record(id, channel, event_kind);
        }
    }

    /// Install the assistive-technology activation latch shared with the
    /// window's AccessKit handlers (audit G7).
    ///
    /// The windowed path creates one `Arc<AtomicBool>` per window,
    /// starting `false`: the activation handler stores `true` on AT
    /// connect (and requests a redraw), the deactivation handler stores
    /// `false` on disconnect (platforms that deliver it — macOS does
    /// not), and the per-frame accessibility gate reads it to skip the
    /// O(tree) AccessKit build + cross-thread send while no AT is
    /// listening. Containers that never receive a latch default to active so
    /// tests and offscreen tools can request accessibility output directly.
    pub fn set_accessibility_activation(&mut self, latch: Arc<std::sync::atomic::AtomicBool>) {
        self.a11y_activation = latch;
    }

    /// Number of AccessKit updates (whole or by subtree) built by the
    /// per-frame accessibility gate ([`Self::accessibility_update`]).
    /// Stays flat while the activation latch is inactive and across
    /// change-gated skips. Test-only — production builds do not carry the
    /// underlying field.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn a11y_tree_build_invocations(&self) -> u64 {
        self.a11y_tree_builds
    }

    /// Number of full-tree overlay-request collection walks this
    /// container has run (audit G8). Paint-only frames must leave this
    /// flat. Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn overlay_collect_walk_invocations(&self) -> u64 {
        self.overlay_collect_walks
    }

    /// Number of elements visited across all overlay-request collection
    /// passes (audit C-019). Steady-state frames must scale this with
    /// the number of live overlay providers, not with tree size.
    /// Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn overlay_collect_visit_count(&self) -> u64 {
        self.overlay_collect_visits
    }

    /// Number of incremental-relayout boundary resolutions that fell
    /// back to the full-tree DFS instead of the `id_to_path` index
    /// (audit G8). Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn boundary_dfs_fallback_invocations(&self) -> u64 {
        self.boundary_dfs_fallbacks
    }

    /// Path-node visits used to validate active pointer sessions after layout.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn session_validation_path_visits(&self) -> u64 {
        self.session_validation_path_visits
    }

    /// Number of full-tree focus scans initiated by the per-frame layout
    /// pass (audit G8). Content frames with no focus requests must leave
    /// this flat. Test-only.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn layout_focus_walk_invocations(&self) -> u64 {
        self.layout_focus_walks
    }

    /// Gate this container's focus scans on the arms made on the calling
    /// thread only. The censuses are process-wide, so another thread's
    /// arm opens every container's gate, and the scan it opens applies a
    /// pending request whether or not its arm site notified. A test whose
    /// gate must stay shut (the debug census checks) scopes its container
    /// to its own thread, which then makes every arm the container sees.
    /// Test-only.
    #[cfg(test)]
    pub(crate) fn scope_focus_censuses_to_thread(&mut self) {
        self.thread_focus_censuses = true;
    }

    /// The auto-focus arm census the post-layout gate compares with its
    /// claim: process-wide, or under test this thread's once
    /// [`Self::scope_focus_censuses_to_thread`] was called.
    #[inline]
    fn auto_focus_census(&self) -> u64 {
        #[cfg(test)]
        if self.thread_focus_censuses {
            return crate::component::interactive::thread_auto_focus_arm_generation();
        }
        crate::component::interactive::auto_focus_arm_generation()
    }

    /// The focus-request census the gates compare with their claim:
    /// process-wide, or under test this thread's once
    /// [`Self::scope_focus_censuses_to_thread`] was called.
    #[inline]
    fn focus_request_census(&self) -> u64 {
        #[cfg(test)]
        if self.thread_focus_censuses {
            return crate::state::thread_focus_request_generation();
        }
        crate::state::focus_request_generation()
    }

    /// Borrow the live-region announcer used by the host's accessibility pump.
    #[inline]
    pub fn announcer(&self) -> &crate::accessibility::Announcer {
        self.services
            .announcer()
            .expect("ViewContainer always installs an announcer")
    }

    /// Install or replace the clipboard backend for this container.
    ///
    /// The container installs `MemoryClipboardService` by default (so tests
    /// and headless renders stay isolated). The real app overrides it with
    /// `SystemClipboardService` via `App::with_clipboard`.
    #[inline]
    pub fn set_clipboard(&mut self, clipboard: Arc<dyn ClipboardService>) {
        self.services.set_clipboard(clipboard);
    }

    /// The clipboard backend installed on this container. Defaults to
    /// `MemoryClipboardService`; `None` only if the services were constructed
    /// without one.
    #[inline]
    pub fn clipboard(&self) -> Option<&Arc<dyn ClipboardService>> {
        self.services.clipboard()
    }

    /// Set the frame timestamp used by animation contexts.
    ///
    /// Set the per-frame animation timestamp. Pure setter — callers that
    /// also want to fire frame registrations must route through
    /// [`SchedulerBinding::fire`] (production code does this from
    /// `FrameStep::run`; the test harness wraps the same
    /// pairing in `Harness::advance_time` + `pump`).
    ///
    /// `needs_layout` is no longer toggled here. The container's
    /// `layout()` pass always runs `prune_completed_removals` against
    /// the current animation time; fired Layout registrations reach it as
    /// attributed marks on the dirty registry.
    #[inline]
    pub fn set_animation_time(&mut self, animation_time: Instant) {
        self.animation_time = animation_time;
    }

    /// Borrow this container's scheduler binding. Tests and tools read
    /// `registration_stats()` and `next_wake()` here.
    #[inline]
    pub fn scheduler(&self) -> &Arc<SchedulerBinding> {
        &self.scheduler
    }

    /// Publish window-level safe-area insets seen by the root layout pass.
    ///
    /// Window/host code (custom titlebar bridge, notch metrics, on-screen
    /// keyboard listener) calls this to inset the safe area for the entire
    /// view tree. Descendants observe the cumulative inset via
    /// [`LayoutContext::safe_area_insets`]; in-tree
    /// [`crate::component::layout::SafeAreaInset`] modifiers add their own
    /// reservations on top. Marks the container for relayout if the value
    /// actually changed.
    pub fn set_root_safe_area_insets(&mut self, insets: EdgeInsets) {
        if self.root_safe_area_insets != insets {
            self.root_safe_area_insets = insets;
            self.needs_layout = true;
            // Safe-area insets reshape the whole tree's available space.
            self.needs_full_relayout = true;
            self.redraw_signal.notify(crate::frame::Lane::Layout);
        }
    }

    /// Current root safe-area insets published by the window host.
    #[inline]
    pub const fn root_safe_area_insets(&self) -> EdgeInsets {
        self.root_safe_area_insets
    }

    /// Read-only view of the underlying [`Reconciler`]. Exposed so audit /
    /// debug helpers (e.g. [`crate::accessibility::audit_accessibility`])
    /// can walk the element tree without needing internal access.
    #[inline]
    pub const fn reconciler(&self) -> &Reconciler {
        &self.reconciler
    }

    /// Mutable tree access for deterministic integration-test probes.
    ///
    /// This is intentionally absent from production builds: callers can
    /// otherwise bypass the container's dirty, layout, and lifecycle gates.
    #[cfg(any(feature = "test-introspection", feature = "bench-internals"))]
    pub fn reconciler_mut(&mut self) -> &mut Reconciler {
        &mut self.reconciler
    }

    /// Make the next frame lay the whole tree out again with the layout
    /// cache dropped. Nothing is rebuilt: no view's `rebuild` runs and no
    /// repaint-boundary capture is revoked.
    ///
    /// Test-only (`incremental-oracle`). The A5 oracle's fresh harness calls
    /// it after copying in the scroll offset it took from the incremental
    /// harness, under `kui::incremental_oracle::set_bypass_caches`, so its
    /// reference frame comes from `View::build` and a cache-free layout.
    #[cfg(feature = "incremental-oracle")]
    pub fn force_full_relayout(&mut self) {
        self.needs_layout = true;
        self.needs_full_relayout = true;
    }

    /// Make the next frame reconcile the whole tree: every element is marked
    /// rebuild-dirty (repaint-boundary captures revoked), so no subtree is
    /// dirty-skipped and every view's `rebuild` runs against the current
    /// state. It is the path an environment change takes
    /// (`request_full_tree_reconcile`), and asks for a frame the same way.
    ///
    /// Test-only (`incremental-oracle`). The A5 oracle's fresh harness calls
    /// it after copying in the pointer position, so the hover the move
    /// changed reaches every view through a full reconcile, not through the
    /// reconciler's dirty-path skip, the one incremental skip that
    /// `kui::incremental_oracle::set_bypass_caches` does not reach.
    #[cfg(feature = "incremental-oracle")]
    pub fn force_full_tree_reconcile(&mut self) {
        self.request_full_tree_reconcile(FullTreeReconcileReason::Environment);
    }

    #[cfg(feature = "test-introspection")]
    fn collect_virtual_grids<'a>(
        element: &'a dyn AnyElement,
        grids: &mut Vec<&'a VirtualGridElement>,
    ) {
        if let Some(grid) = element.as_any().downcast_ref::<VirtualGridElement>() {
            grids.push(grid);
        }
        for child in element.children() {
            Self::collect_virtual_grids(child.as_ref(), grids);
        }
    }

    #[cfg(feature = "test-introspection")]
    fn find_virtual_grid_mut(element: &mut dyn AnyElement) -> Option<&mut VirtualGridElement> {
        if element.as_any().is::<VirtualGridElement>() {
            return element.as_any_mut().downcast_mut::<VirtualGridElement>();
        }
        for child in element.children_mut() {
            if let Some(grid) = Self::find_virtual_grid_mut(child.as_element_mut()) {
                return Some(grid);
            }
        }
        None
    }

    #[cfg(feature = "test-introspection")]
    fn only_virtual_grid(&self) -> &VirtualGridElement {
        let root = self
            .reconciler
            .root()
            .expect("expected exactly one VirtualGrid, found 0");
        let mut grids = Vec::new();
        Self::collect_virtual_grids(root, &mut grids);
        assert_eq!(
            grids.len(),
            1,
            "expected exactly one VirtualGrid, found {}",
            grids.len(),
        );
        grids[0]
    }

    /// Testing-only retained cells for the exact single grid in the root tree.
    #[cfg(feature = "test-introspection")]
    pub fn realized_virtual_grid_cells(&self) -> Vec<RealizedGridCellSnapshot> {
        self.only_virtual_grid().realized_cells_snapshot()
    }

    /// Testing-only side-effect-free diagnostics for the exact single grid.
    #[cfg(feature = "test-introspection")]
    pub fn virtual_grid_diagnostics(&self) -> GridDiagnosticsSnapshot {
        self.only_virtual_grid().diagnostics_snapshot()
    }

    /// Testing-only mutation of the exact single root grid. This attributes a
    /// layout to the grid and marks paint without dirtying the view factory.
    #[cfg(feature = "test-introspection")]
    pub fn set_root_grid_position(&mut self, position: GridPosition) {
        let count = {
            let Some(root) = self.reconciler.root() else {
                panic!("expected exactly one VirtualGrid, found 0");
            };
            let mut grids = Vec::new();
            Self::collect_virtual_grids(root, &mut grids);
            grids.len()
        };
        assert_eq!(count, 1, "expected exactly one VirtualGrid, found {count}");
        let (id, result) = {
            let root = self
                .reconciler
                .root_mut()
                .expect("grid count established a root");
            let grid =
                Self::find_virtual_grid_mut(root).expect("grid count established one mutable grid");
            (grid.element_id(), grid.set_position(position))
        };
        result.expect("set_grid_position requires a legal position");
        self.dirty_registry.record_layout_changed(id);
        self.dirty_registry
            .mark_dirty_with_kind(id, DirtyKind::Paint);
    }

    /// Install a live theme controller for this container.
    pub fn set_theme_controller(&mut self, controller: Arc<dyn AnyThemeController>) {
        self.theme_signal = Some(controller.attach_redraw_signal(self.redraw_signal.clone()));
        controller.install(Arc::make_mut(&mut self.environment));
        self.theme_revision = controller.revision();
        self.theme_controller = Some(controller);
        self.request_full_tree_reconcile(FullTreeReconcileReason::Theme);
        self.needs_layout = true;
        // A theme swap can change fonts/metrics tree-wide; the changed
        // elements are not individually dirty-tracked, so force a full pass.
        self.needs_full_relayout = true;
    }

    /// Apply a system color-scheme update. It arrives as a window event,
    /// outside a frame. The controller's change asks this container's
    /// attached signal for the `Rebuild` frame that reconciles the theme;
    /// the sync here only installs and marks.
    pub fn set_system_color_scheme(&mut self, scheme: SystemColorScheme) -> bool {
        let Some(controller) = self.theme_controller.clone() else {
            return false;
        };
        if !controller.set_system_color_scheme(scheme) {
            return false;
        }
        self.sync_theme_controller();
        true
    }

    /// Install the controller's theme when its revision moved since the last
    /// install, and mark the whole tree for the next rebuild's reconcile.
    /// Returns whether it installed one.
    ///
    /// It asks for no frame. The controller moves its revision only together
    /// with a `Rebuild` request to every attached window signal, this
    /// container's included (`set_theme_controller` attaches it), so the
    /// change already asked for its frame. `rebuild()` calls the sync before
    /// it takes the reconcile reasons, so that frame reconciles the theme,
    /// and a request from there would only make the next frame draw the same
    /// pixels again.
    fn sync_theme_controller(&mut self) -> bool {
        let Some(controller) = self.theme_controller.clone() else {
            return false;
        };
        let revision = controller.revision();
        if revision == self.theme_revision {
            return false;
        }
        controller.install(Arc::make_mut(&mut self.environment));
        self.theme_revision = revision;
        self.mark_full_tree_reconcile(FullTreeReconcileReason::Theme);
        self.needs_layout = true;
        // Theme revision change — same rationale as `set_theme_controller`.
        self.needs_full_relayout = true;
        true
    }

    /// Borrow the overlay layer that owns every active overlay's
    /// element subtree, the optional per-modal `BarrierElement`s, and
    /// the lifecycle metadata table. Returns `None` before the first
    /// rebuild (no reconciler root yet).
    #[inline]
    pub fn overlay_layer(&self) -> Option<&OverlayLayerElement> {
        Self::overlay_layer_static(&self.reconciler)
    }

    /// Mutable counterpart to [`Self::overlay_layer`]. Returning unrestricted
    /// layer access assumes topology or presentation may change, so it requires
    /// a full layout before live-tree geometry becomes authoritative again.
    pub fn overlay_layer_mut(&mut self) -> Option<&mut OverlayLayerElement> {
        Self::overlay_layer_static(&self.reconciler)?;
        self.mark_spatial_tree_awaiting_layout();
        self.needs_layout = true;
        self.needs_full_relayout = true;
        Self::overlay_layer_mut_static(&mut self.reconciler)
    }

    /// Static helper for the mutable layer accessor — split-borrows
    /// from `&mut self.reconciler` so call sites can hold the layer
    /// alongside other `&mut self.field` borrows. Used by routing /
    /// reconciliation paths inside `event_dispatch.rs` and
    /// `overlay_integration.rs`.
    #[inline]
    fn overlay_layer_mut_static(reconciler: &mut Reconciler) -> Option<&mut OverlayLayerElement> {
        reconciler
            .root_mut()?
            .as_any_mut()
            .downcast_mut::<OverlayHostElement>()?
            .overlay_layer_mut()
    }

    /// Static helper for the immutable layer accessor.
    #[inline]
    fn overlay_layer_static(reconciler: &Reconciler) -> Option<&OverlayLayerElement> {
        reconciler
            .root()?
            .as_any()
            .downcast_ref::<OverlayHostElement>()?
            .overlay_layer()
    }

    /// Schedule a structural overlay change through the layer's retained
    /// layout island while keeping routing and owner state aligned with the
    /// newly installed topology.
    fn prepare_overlay_structure_for_scoped_layout(&mut self) {
        self.needs_layout = true;
        self.mark_spatial_tree_awaiting_layout();
        self.refresh_id_to_path();
        self.release_capture_if_missing();
        self.clear_unreachable_pointer_ownership();
        let id_to_path = &self.id_to_path;
        self.layout_owner
            .retain_live(|id| id_to_path.contains_key(&id));
        let layer_id = crate::component::Element::element_id(
            self.overlay_layer()
                .expect("overlay structure requires a mounted overlay layer"),
        );
        self.dirty_registry.record_layout_changed(layer_id);
        self.a11y_dirty = true;
    }

    /// Get the dirty registry used by this container.
    ///
    /// Note: low-level element state and explicit reactive scopes bind to this
    /// registry during build/rebuild.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let (counter, value) = ctx.element_state(0, || 0);
    /// let binding = ctx.state_ref().binding(counter);
    /// ```
    #[inline]
    pub fn dirty_registry(&self) -> Arc<DirtyRegistry> {
        self.dirty_registry.clone()
    }

    /// Read the work budget on `clock`, the window loop's clock (FW1').
    pub(crate) fn set_work_clock(&mut self, clock: Arc<dyn kui_frame::Clock>) {
        self.work.set_clock(clock);
    }

    /// A frame step began: its work budget ends at `deadline` (FW1').
    pub(crate) const fn begin_frame_work(&mut self, deadline: Instant) {
        self.work.open(deadline);
    }

    /// The frame step ended: work outside it is unbounded.
    pub(crate) const fn end_frame_work(&mut self) {
        self.work.close();
    }

    /// Move what this frame's rebuild and layout deferred into `out`,
    /// rebuild's first (FW1'). The frame step applies them after publish.
    pub fn take_deferred_work_into(&mut self, out: &mut Vec<DeferredWork>) {
        out.append(&mut self.deferred_work);
        self.layout_owner.take_deferred_into(out);
    }

    /// Re-arm what a rebuild or layout deferred while no frame step runs
    /// (ADR-047 rule 2). A step takes its own pass's deferrals and
    /// re-arms them after publish; a pass outside a step (an event's
    /// pending layout, the devtools pump) has no step to do that, so each
    /// lane item marks its target here, as the step's re-arm does, and the
    /// dirty registry's wake makes the frame that continues it. The budget
    /// is unbounded outside a step, so only work that defers without a
    /// failing budget check gets here. Inside a step this does nothing.
    fn rearm_deferred_outside_step(&mut self) {
        if self.work.is_open() {
            return;
        }
        self.layout_owner
            .take_deferred_into(&mut self.deferred_work);
        for &work in &self.deferred_work {
            if let DeferredWork::Lane { target, lane } = work {
                self.dirty_registry.mark_lane(target, lane);
            }
        }
        // Cleared, not consumed: the buffer is the next pass's.
        self.deferred_work.clear();
    }

    /// Release oversized dirty buffers when parking with the link stopped.
    ///
    /// The window task calls this after Idle or a stopped-link WaitUntil,
    /// outside frame production, using the loop's existing clock sample.
    /// Two 2-second windows retain recent drain peaks regardless of check
    /// frequency. Tables shrink above 16 times that peak, with a 64-id floor;
    /// a one-off spike expires after 2 to 4 seconds of quiet. After a long
    /// gap without checks, expiry takes one full checked window.
    /// Consumer ids have already been applied; producer and reconciler pending
    /// ids are preserved if new work races with parking.
    pub(crate) fn shrink_idle_capacity(&mut self, now: Instant) {
        self.dirty_registry.shrink_idle_capacity(now);
        self.reconciler.shrink_idle_capacity(now);
        for (set, peak) in [
            (
                &mut self.paint_dirty_scratch,
                &mut self.paint_dirty_scratch_peak,
            ),
            (
                &mut self.accessibility_dirty_scratch,
                &mut self.accessibility_dirty_scratch_peak,
            ),
            (
                &mut self.scratch_layout_dirty,
                &mut self.scratch_layout_dirty_peak,
            ),
            (
                &mut self.scratch_layout_changed,
                &mut self.scratch_layout_changed_peak,
            ),
        ] {
            peak.record(set.len());
            set.clear();
            DirtyRegistry::shrink_idle_set(set, peak, now);
        }
    }

    /// `true` if the dirty registry holds any pending mark (paint, layout,
    /// or structural). The producer's clean-frame gate uses this to detect
    /// that a non-input wake produced no damage and can skip the frame.
    #[inline]
    pub fn has_pending_dirty(&self) -> bool {
        self.dirty_registry.has_dirty()
    }

    /// Get the current size.
    #[inline]
    pub fn size(&self) -> Size {
        self.size
    }

    /// The runtime context the container dispatches lifecycle callbacks
    /// against. Exposed for test harnesses that need to observe
    /// cleanup-spawn progress (see
    /// [`crate::lifecycle::RuntimeContext::in_flight_cleanup_count`]).
    #[inline]
    pub fn runtime_context(&self) -> &crate::lifecycle::RuntimeContext {
        &self.runtime_context
    }

    /// Mark the widget as needing a rebuild.
    ///
    /// Call this when the widget's state has changed and its view needs updating.
    #[inline]
    /// Unmount the entire element tree and clear the root, freeing any
    /// resources owned by mounted elements. Used by test harnesses on
    /// teardown so the unmount walk runs while the caller still has a
    /// live tokio runtime to drain spawn-on-unmount cleanup tasks.
    pub fn clear_root(&mut self) {
        let pointer_outcome = self.cancel_active_pointer_gesture(
            self.interaction_state
                .cursor_position()
                .unwrap_or(Point::ZERO),
            EventTimestamp::now(),
        );
        self.apply_event_result(&pointer_outcome);
        self.clear_wheel_continuation();
        self.reconciler.clear();
        self.full_tree_reconcile_reason = None;
        self.root_mount_pending = false;
        self.needs_layout = false;
    }

    fn request_full_tree_reconcile(&mut self, reason: FullTreeReconcileReason) {
        self.mark_full_tree_reconcile(reason);
        self.request_redraw();
    }

    /// Mark a full-tree reconcile for the next rebuild without asking for a
    /// frame: the caller is inside a frame step whose rebuild takes the mark
    /// (a geometry change the step applies), asks for the frame itself
    /// (`update_viewport_geometry`), or the frame has already been asked for
    /// elsewhere (for a theme sync outside a frame, by the controller's
    /// `Rebuild` request to the attached signal; see `sync_theme_controller`).
    fn mark_full_tree_reconcile(&mut self, reason: FullTreeReconcileReason) {
        self.full_tree_reconcile_reason = Some(reason);
        self.reconciler.force_full_tree_reconcile();
    }

    #[cfg(test)]
    fn pending_full_tree_reconcile_reason(&self) -> Option<FullTreeReconcileReason> {
        self.full_tree_reconcile_reason
    }

    /// Request a redraw from the render loop.
    ///
    /// This is used for visual state changes that don't go through reactive state,
    /// such as hover state changes, focus changes, and press state changes.
    ///
    /// Routes through `RedrawSignal::notify`, whose bit in the window's
    /// `WakeSlot` coalesces repeated calls into one wake.
    #[inline]
    fn request_redraw(&self) {
        self.redraw_signal.notify(crate::frame::Lane::Rebuild);
    }

    /// Accept an event's incremental target only when the current mounted tree
    /// proves that it is the producing element/session holder or an ancestor.
    /// The target must also belong to `LayoutOwner`; dynamic chrome such as a
    /// scrollbar can be a routed source without owning a layout-cache node.
    fn event_layout_target_is_scoped(&self, target: ElementId, source: ElementId) -> bool {
        if self.layout_owner.layout_root(target).is_none() {
            return false;
        }
        let (Some(target_path), Some(source_path)) =
            (self.id_to_path.get(&target), self.id_to_path.get(&source))
        else {
            return false;
        };
        source_path.starts_with(target_path.as_ref())
            && self.element_id_at_index_path(target_path) == Some(target)
            && self.element_id_at_index_path(source_path) == Some(source)
    }

    /// Resolve a cached index path against the live tree and return its leaf id.
    /// This identity check prevents a stale `id_to_path` entry from authorizing
    /// attribution after structural churn moved a different element into it.
    fn element_id_at_index_path(&self, path: &[usize]) -> Option<ElementId> {
        self.element_at_index_path(path)
            .map(|element| element.element_id())
    }

    /// Follow an index path from the root through the live tree.
    fn element_at_index_path(&self, path: &[usize]) -> Option<&dyn AnyElement> {
        let mut element = self.reconciler.root()?;
        for &index in path {
            element = element.children().get(index)?.as_ref();
        }
        Some(element)
    }

    /// Apply framework-level invalidation requested by an event target.
    fn apply_event_result(&mut self, result: &EventOutcome) {
        metrics::metrics().record_event_invalidation_bits(result.invalidation.bits() as u64);
        match result.focus {
            crate::component::EventFocus::None => {}
            crate::component::EventFocus::Focus(target_id) => {
                self.apply_focus_request(target_id);
            }
            crate::component::EventFocus::Clear => {
                self.clear_main_focus(FocusReason::Programmatic);
            }
        }
        if result.needs_layout() {
            self.needs_layout = true;
            // Some offset-only layout targets (VirtualGrid) update
            // cached child bounds synchronously before returning LAYOUT. The
            // existing R-trees are therefore already stale during the
            // event-batch window, before the requested layout can run.
            self.mark_spatial_geometry_unknown();
            let validated_target = result.layout_target.filter(|&target| {
                result
                    .layout_source
                    .is_some_and(|source| self.event_layout_target_is_scoped(target, source))
            });
            if let Some(id) = validated_target {
                self.dirty_registry.record_layout_changed(id);
            } else {
                // Custom/unattributed event layout remains conservative.
                self.needs_full_relayout = true;
            }
        }
        if result.needs_hit_test() && !result.needs_layout() && !result.needs_rebuild() {
            // HIT_TEST without LAYOUT means element bounds shifted under a
            // stationary pointer (most commonly a scroll). A rigid attributed
            // translation is recorded against the last spatial frame and uses
            // bounded raw-index queries; unknown mutations retain the sound
            // live-tree fallback. Neither path rebuilds both R-trees here.
            if result
                .translated_subtree
                .is_none_or(|translation| !self.register_translated_subtree(translation))
            {
                self.mark_spatial_geometry_unknown();
            }
            // An anchored overlay follows its anchor element's window rect
            // only through the refresh after a layout pass, and these bounds
            // moved without one: lay out when the move may carry a shown
            // overlay's anchor element. A scroll elsewhere lays nothing out.
            // An outcome with REBUILD never reaches here: REBUILD implies
            // LAYOUT, which set `needs_layout` above.
            if self.moved_bounds_may_carry_an_overlay_anchor(
                result
                    .translated_subtree
                    .map(|translation| translation.root_id),
            ) {
                self.needs_layout = true;
            }
            self.rehit_test_hover_at_cursor_from_authoritative_geometry();
            self.interaction_state.invalidate_cursor();
            self.refresh_cursor_for_current_position();
        }
        if result.needs_accessibility() {
            // A semantic update with no rebuild and no layout (e.g. an in-place
            // value/state change) still changes the a11y tree — mark it so the
            // accessibility change-gate emits on the next produced frame.
            self.a11y_dirty = true;
        }
        if result.needs_redraw()
            || result.needs_accessibility()
            || result.is_capture_request()
            || result.is_release_request()
        {
            if self.hover_settle.dispatching {
                // A reaction to a hover change the post-layout refresh found
                // is this frame's work: `layout()` settles it before the
                // frame renders, so it asks for no next frame. A caller that
                // lays out without rendering asks for that frame through
                // `layout_outside_frame`.
                self.hover_settle.redraw_deferred = true;
            } else {
                self.request_redraw();
            }
        }
    }

    /// Check if the widget needs a rebuild.
    #[inline]
    pub fn needs_rebuild(&self) -> bool {
        self.root_mount_pending
            || self.full_tree_reconcile_reason.is_some()
            || self.dirty_registry.has_rebuild_dirty()
            || self.overlay_providers.sync_requested()
    }

    /// Check if the container needs layout.
    #[inline]
    pub fn needs_layout(&self) -> bool {
        self.needs_layout
    }

    /// `true` if an input entry point or an overlay dismissal has queued a
    /// declarative overlay sync for the next [`Self::rebuild`]. That sync
    /// takes the input-synced path, gated by provider generation. A frame
    /// that starts with this, [`Self::needs_rebuild`],
    /// [`Self::has_pending_dirty`] and [`Self::needs_layout`] all `false`
    /// takes the catch-all sync instead, which rebuilds every requested
    /// overlay's content.
    #[inline]
    pub fn overlay_sync_pending(&self) -> bool {
        self.overlay_sync_pending
    }

    /// Resize the container while preserving its current display scale.
    pub fn resize(&mut self, size: Size) {
        let scale_factor = self
            .environment
            .get::<ViewportMetrics>()
            .map_or(1.0, |metrics| metrics.scale_factor);
        self.update_viewport_geometry(size, scale_factor);
    }

    /// Apply the complete logical window geometry published by the native
    /// host, outside a frame step. KUI lays out in logical points, but
    /// display scale is still part of the root environment and accessibility
    /// coordinate contract. A change that needs a full-tree reconcile asks
    /// for a frame.
    pub(crate) fn update_viewport_geometry(&mut self, size: Size, scale_factor: f32) {
        if self.apply_viewport_geometry(size, scale_factor) {
            self.request_redraw();
        }
    }

    /// [`Self::update_viewport_geometry`] inside a frame step that rebuilds
    /// and lays out next (PPD-7): the full-tree reconcile is marked for that
    /// rebuild, and no frame is requested. A request here would set its
    /// lane bit after the step's `fire` drained the lanes, and the loop
    /// would produce a second frame with nothing new in it.
    pub(crate) fn update_viewport_geometry_in_frame(&mut self, size: Size, scale_factor: f32) {
        self.apply_viewport_geometry(size, scale_factor);
    }

    /// Apply the geometry. Returns whether it marked a full-tree reconcile.
    fn apply_viewport_geometry(&mut self, size: Size, scale_factor: f32) -> bool {
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let previous_metrics = self
            .environment
            .get::<ViewportMetrics>()
            .copied()
            .unwrap_or_default();
        let size_changed = self.size != size;
        let scale_changed = previous_metrics.scale_factor != scale_factor;
        if !size_changed && !scale_changed {
            return false;
        }

        self.size = size;
        install_root_metrics(Arc::make_mut(&mut self.environment), size, scale_factor);
        let next_size_class = self
            .environment
            .get::<ViewportMetrics>()
            .map(|metrics| metrics.size_class);

        // Scale participates in Environment-backed descriptions and in the
        // AccessKit root transform, so it invalidates the root even when the
        // logical size and size class are unchanged. For a size-only change,
        // preserve the existing narrow size-class invalidation contract.
        let reconcile = if scale_changed {
            Some(FullTreeReconcileReason::Environment)
        } else if Some(previous_metrics.size_class) != next_size_class {
            Some(FullTreeReconcileReason::SizeClass)
        } else {
            None
        };
        if let Some(reason) = reconcile {
            self.mark_full_tree_reconcile(reason);
        }

        self.needs_layout = true;
        // A size or scale change changes the root geometry contract. Run one
        // complete layout so cached measurements and native projections agree.
        self.needs_full_relayout = true;
        // The layer may not exist yet during early lifecycle (before the
        // first rebuild stitches in the host). `layout()` sets the window
        // size on the layer every pass, so this update is best-effort.
        if let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler) {
            layer.set_window_size(size);
        }
        reconcile.is_some()
    }

    /// Read-only O(depth) check that walking `path`'s child indices from
    /// `root` lands on an element whose id is `id`. The mutable twin
    /// [`Self::element_at_verified_path_mut`] may only be called after
    /// this returned `true` for the same root/path (no mutation in
    /// between) — split this way because a failed mutable walk cannot
    /// release its borrow of `root` for a DFS fallback under NLL.
    fn path_leaf_is(
        root: &dyn AnyElement,
        path: &[usize],
        id: crate::interaction::ElementId,
    ) -> bool {
        let mut current = root;
        for &idx in path {
            match current.children().get(idx) {
                Some(child) => current = child.as_ref(),
                None => return false,
            }
        }
        current.element_id() == id
    }

    /// Mutable O(depth) walk down `path` from `root`. Caller contract:
    /// the path was verified via [`Self::path_leaf_is`] against this
    /// exact tree state — see that method's docs.
    fn element_at_verified_path_mut<'a>(
        root: &'a mut dyn AnyElement,
        path: &[usize],
    ) -> &'a mut dyn AnyElement {
        let mut current = root;
        for &idx in path {
            current = current
                .children_mut()
                .get_mut(idx)
                .expect("path verified against this exact tree by path_leaf_is")
                .as_element_mut();
        }
        current
    }

    /// Resolve an `ElementId` to its `&mut dyn AnyElement` by walking the tree
    /// from `node`. Fallback for the incremental drain when the
    /// `id_to_path` entry is missing or stale (audit G8) — the common
    /// path resolves boundaries through the index in O(depth).
    fn find_element_mut(
        node: &mut dyn AnyElement,
        id: crate::interaction::ElementId,
    ) -> Option<&mut dyn AnyElement> {
        if node.element_id() == id {
            return Some(node);
        }
        for child in node.children_mut() {
            if let Some(found) = Self::find_element_mut(child.as_element_mut(), id) {
                return Some(found);
            }
        }
        None
    }

    /// Immutable twin of [`Self::find_element_mut`].
    fn find_element(
        node: &dyn AnyElement,
        id: crate::interaction::ElementId,
    ) -> Option<&dyn AnyElement> {
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_focus_search_visit();
        if node.element_id() == id {
            return Some(node);
        }
        for child in node.children() {
            if let Some(found) = Self::find_element(child.as_ref(), id) {
                return Some(found);
            }
        }
        None
    }

    /// Whether the currently focused element consumes committed text
    /// (audit C-004). The window task polls this after event processing
    /// and mirrors the answer into `winit::Window::set_ime_allowed`, so
    /// the OS input method is active exactly while a text input is
    /// focused. Overlay-hosted text inputs are covered: overlays live in
    /// the unified element tree under the reconciler root.
    ///
    /// One [`Self::focused_text_input`] lookup, without the caret.
    pub fn focused_element_accepts_text_input(&self) -> bool {
        self.focused_lookup()
            .is_some_and(|(element, _)| element.accepts_text_input())
    }

    /// The focused text input's caret in window logical coordinates: where
    /// the OS input method opens its candidate window. `None` when nothing
    /// is focused, when the focused element has no caret
    /// (`Focusable::ime_cursor_area`), before layout, or when the cached
    /// focus path does not lead to the focused element.
    ///
    /// One [`Self::focused_text_input`] lookup.
    pub fn focused_ime_cursor_area(&self) -> Option<Rect> {
        self.focused_text_input().ime_cursor_area
    }

    /// What the host mirrors of the focused element, from one lookup:
    /// whether it takes text, and, when it does, its caret in window
    /// logical coordinates.
    ///
    /// The frame step asks on every produced frame and after every input,
    /// so the element is resolved through the cached focus path in
    /// O(depth), adding each child's cached bounds for its window
    /// position: no search and no allocation. The path is a positional
    /// cache that a tree change can move under before layout re-validates
    /// it, so its leaf is accepted only when it is the focused id. On a
    /// mismatch the tree is searched, so the IME switch still follows the
    /// focused element wherever it moved; the caret is then `None`, since
    /// the cached bounds along the path describe the old positions. The
    /// next layout re-validates the path, and the caret is reported again.
    pub fn focused_text_input(&self) -> FocusedTextInput {
        let Some((element, bounds)) = self.focused_lookup() else {
            return FocusedTextInput::default();
        };
        if !element.accepts_text_input() {
            return FocusedTextInput::default();
        }
        let ime_cursor_area = bounds.and_then(|bounds| {
            element
                .ime_cursor_area(bounds.size)
                .map(|caret| caret.offset(bounds.origin.x, bounds.origin.y))
        });
        FocusedTextInput {
            accepts_text_input: true,
            ime_cursor_area,
        }
    }

    /// The focused element, and its window bounds when the cached focus
    /// path led to it after layout. See [`Self::focused_text_input`].
    fn focused_lookup(&self) -> Option<(&dyn AnyElement, Option<Rect>)> {
        #[cfg(test)]
        count_focus_lookup();
        let focused_id = self.interaction_state.focused()?;
        let root = self.reconciler.root()?;
        if let Some((element, bounds)) = self
            .cached_focus_path
            .as_deref()
            .and_then(|path| Self::walk_with_bounds(root, self.root_bounds, path))
            .filter(|(element, _)| element.element_id() == focused_id)
        {
            let laid_out =
                self.spatial_geometry_authority != SpatialGeometryAuthority::AwaitingLayout;
            return Some((element, laid_out.then_some(bounds)));
        }
        Self::find_element(root, focused_id).map(|element| (element, None))
    }

    /// The element at `path` under `root` and its window bounds, from each
    /// parent's cached child bounds. A child with no cached bounds counts
    /// as empty at its parent's origin.
    fn walk_with_bounds<'a>(
        root: &'a dyn AnyElement,
        root_bounds: Rect,
        path: &[usize],
    ) -> Option<(&'a dyn AnyElement, Rect)> {
        let mut element = root;
        let mut origin = root_bounds.origin;
        let mut size = root_bounds.size;
        for &index in path {
            let local = element
                .cached_child_bounds()
                .get(index)
                .copied()
                .unwrap_or(Rect::ZERO);
            element = element.children().get(index)?.as_ref();
            origin = Point::new(origin.x + local.origin.x, origin.y + local.origin.y);
            size = local.size;
        }
        Some((element, Rect::new(origin, size)))
    }

    /// Forget the layout-owner records of every element retired since the
    /// last drain.
    ///
    /// The owner is otherwise pruned only by `clear()` on full relayouts and
    /// by `retain_live` on overlay-structure changes. Layout-time recycling
    /// (`VirtualGrid`, the table header recycler) retires cells without
    /// advancing `structural_version`, so scrolling and autoscroll frames stay
    /// incremental and would keep every recycled cell's record forever. The
    /// unmount walk logs each torn-down id in the per-window state storage
    /// (the teardown handle every production unmount path already carries);
    /// this drains that log in place and forgets each id: O(retired) per
    /// call, no scan, and no allocation in steady state.
    ///
    /// Runs at the end of every [`Self::rebuild`] and twice per
    /// [`Self::layout`] (before the dirty marks, and after the root and
    /// overlay passes), so the log never carries more than one entry point's
    /// retirements, whichever of the two a host calls.
    fn forget_retired_layout_nodes(&mut self) {
        let layout_owner = &mut self.layout_owner;
        self.state_storage
            .write()
            .drain_retired_elements(|id| layout_owner.forget(id));
    }

    fn full_relayout_for_live_boundary(
        &mut self,
        root_constraints: BoxConstraints,
        env: &Environment,
        transaction: &crate::animation::Transaction,
    ) -> Size {
        #[cfg(any(test, feature = "test-introspection"))]
        {
            self.full_relayout_passes += 1;
        }
        self.layout_owner.clear();
        let mut ctx = LayoutCtx::new(
            &mut self.layout_owner,
            env,
            transaction,
            self.animation_time,
            Some(&self.services),
            Some(&self.runtime_context),
            Some(&self.state_storage),
            self.root_safe_area_insets,
        )
        .with_budget(self.work.budget());
        let root = self
            .reconciler
            .root_mut()
            .expect("live boundary has a root");
        ctx.layout_child_dyn(root, root_constraints, true)
    }

    /// Re-lay every enqueued relayout boundary (layout-engine-v2 Phase 6). Each
    /// boundary is re-measured in isolation at its recorded constraints (the
    /// root constraints for the root boundary). This is sound because every
    /// relayout boundary in the tree is size-stable under fixed constraints —
    /// tight or `sized_by_parent` (verified: the only `parent_uses_size=false`
    /// site, `effects/mask`, is also tight) — so the boundary's own size cannot
    /// change, leaving its parent's cached child-rect valid. Returns the
    /// (possibly updated) root size plus whether ANY boundary was actually
    /// re-laid — the "did this pass move bounds" signal the accessibility
    /// change-gate scopes `a11y_dirty` on (audit G7).
    fn drain_dirty_boundaries(
        &mut self,
        root_constraints: BoxConstraints,
        env: &Environment,
        transaction: &crate::animation::Transaction,
    ) -> (Size, bool) {
        let mut dirty = std::mem::take(&mut self.dirty_boundary_scratch);
        let drained = self.relay_dirty_boundaries(root_constraints, env, transaction, &mut dirty);
        dirty.clear();
        self.dirty_boundary_scratch = dirty;
        drained
    }

    /// Body of [`Self::drain_dirty_boundaries`]; `dirty` is the retained
    /// drain buffer, handed back (cleared) on every exit path by the caller.
    fn relay_dirty_boundaries(
        &mut self,
        root_constraints: BoxConstraints,
        env: &Environment,
        transaction: &crate::animation::Transaction,
        dirty: &mut Vec<ElementId>,
    ) -> (Size, bool) {
        let mut relaid_any = false;
        let mut root_size = self.root_bounds.size;
        let main_root_id = self.reconciler.root().map(|root| root.element_id());
        // A boundary's relayout marks nothing new, so one pass suffices; the
        // loop is a defensive guard against a future element marking during
        // layout.
        let mut guard = 0u8;
        loop {
            dirty.clear();
            self.layout_owner.drain_dirty_boundaries_into(dirty);
            if dirty.is_empty() {
                break;
            }
            guard += 1;
            debug_assert!(guard <= 8, "incremental relayout drain did not converge");
            if guard > 8 {
                break;
            }
            for &id in dirty.iter() {
                // Skipped if a shallower boundary's relayout already cleared it.
                if !self.layout_owner.node_needs_layout(id) {
                    continue;
                }
                let mut malformed_owner = false;
                match (main_root_id, self.layout_owner.layout_root(id)) {
                    (Some(main), Some(owner_root))
                        if owner_root != main
                            && self.layout_owner.is_deferred_layout_root(owner_root) =>
                    {
                        let promoted = self.layout_owner.promote_needs_layout_to_root(id);
                        debug_assert_eq!(promoted, Some(owner_root));
                        if promoted == Some(owner_root) {
                            // Overlay content is a separately-scoped layout
                            // island. Leave its complete dirty path for
                            // `layout_overlays`, which runs below with the
                            // entry's constraints and anchor environment.
                            relaid_any = true;
                            continue;
                        }
                        malformed_owner = true;
                    }
                    (Some(main), Some(owner_root)) if owner_root == main => {}
                    _ => malformed_owner = true,
                }

                if malformed_owner {
                    let boundary_is_live = self
                        .reconciler
                        .root()
                        .is_some_and(|root| Self::find_element(root, id).is_some());
                    if !boundary_is_live {
                        self.layout_owner.clear_subtree_needs_layout(id);
                        continue;
                    }

                    // A still-live boundary with broken owner topology cannot
                    // be replayed safely in isolation. Fall back to the same
                    // full-root pass used by the coarse layout path; the later
                    // overlay pass then rebuilds each scoped island as well.
                    root_size =
                        self.full_relayout_for_live_boundary(root_constraints, env, transaction);
                    return (root_size, true);
                }
                let Some((parent, depth)) = self.layout_owner.node_topology(id) else {
                    continue;
                };
                let constraints = if parent.is_none() {
                    root_constraints
                } else {
                    match self.layout_owner.last_constraints(id) {
                        Some(c) => c,
                        None => continue,
                    }
                };
                let relaid = {
                    // Resolve the boundary via the id->path index first
                    // (audit G8): `finalize_rebuild` refreshed
                    // `id_to_path` for this frame's tree, so the common
                    // case is an O(depth) walk down verified child
                    // indices instead of an O(n) full-tree DFS per
                    // boundary. The read-only verification pass confirms
                    // the leaf is still `id` (G2 discipline — paths are
                    // positional caches); only a missing or stale entry
                    // falls back to the DFS.
                    let path = self.id_to_path.get(&id).cloned();
                    let path_verified = path.as_deref().is_some_and(|p| {
                        self.reconciler
                            .root()
                            .is_some_and(|root| Self::path_leaf_is(root, p, id))
                    });
                    #[cfg(any(test, feature = "test-introspection"))]
                    if !path_verified {
                        self.boundary_dfs_fallbacks += 1;
                    }
                    let Some(root) = self.reconciler.root_mut() else {
                        break;
                    };
                    let node = if path_verified {
                        let p = path.as_deref().expect("path_verified implies Some");
                        Some(Self::element_at_verified_path_mut(root, p))
                    } else {
                        Self::find_element_mut(root, id)
                    };
                    let Some(node) = node else {
                        // Topology drift (id not in the tree) — clear and skip.
                        self.layout_owner.clear_subtree_needs_layout(id);
                        continue;
                    };
                    let mut ctx = LayoutCtx::new(
                        &mut self.layout_owner,
                        env,
                        transaction,
                        self.animation_time,
                        Some(&self.services),
                        Some(&self.runtime_context),
                        Some(&self.state_storage),
                        self.root_safe_area_insets,
                    )
                    .at_node(parent, depth.saturating_sub(1))
                    .with_budget(self.work.budget());
                    ctx.layout_child_dyn(node, constraints, true)
                };
                relaid_any = true;
                if parent.is_none() {
                    root_size = relaid;
                }
                self.layout_owner.clear_subtree_needs_layout(id);
            }
        }
        (root_size, relaid_any)
    }

    /// Lay out and place every overlay in the layer, through a fresh
    /// `LayoutCtx`: the root-layout ctx is dropped by then, and the anchor
    /// refresh that runs before needs `&mut self`. Overlay subtrees record
    /// into the same owner as the main tree. Returns whether an element
    /// inside an overlay may have moved: an overlay was placed elsewhere or
    /// its content was laid out again (see
    /// [`OverlayLayerElement::layout_overlays`]).
    fn layout_overlay_layer(
        &mut self,
        environment: &Environment,
        transaction: &crate::animation::Transaction,
    ) -> bool {
        let mut ctx = LayoutCtx::new(
            &mut self.layout_owner,
            environment,
            transaction,
            self.animation_time,
            Some(&self.services),
            Some(&self.runtime_context),
            Some(&self.state_storage),
            self.root_safe_area_insets,
        )
        .with_budget(self.work.budget());
        let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler) else {
            return false;
        };
        // Ensure the layer's window_size matches the container's current
        // size — `resize()` may have fired before the layer existed.
        layer.set_window_size(self.size);
        layer.layout_overlays(&mut ctx)
    }

    /// Perform layout on the element tree.
    ///
    /// Returns the computed size of the root element. Outside a frame step,
    /// the layout marks the target of the work it deferred on its lane as
    /// it returns, since no step takes that work.
    pub fn layout(&mut self) -> Size {
        let size = self.layout_pass();
        self.rearm_deferred_outside_step();
        size
    }

    /// Whether the last rebuild ran the tree's reconcile, whether or not
    /// it changed anything.
    #[cfg_attr(not(feature = "metrics"), allow(dead_code))]
    pub(crate) const fn reconciled(&self) -> bool {
        self.reconciled
    }

    /// Whether the last layout pass ran past its clean early-out, as a
    /// pure paint frame's does not.
    #[cfg_attr(not(feature = "metrics"), allow(dead_code))]
    pub(crate) const fn laid_out(&self) -> bool {
        self.laid_out
    }

    /// [`Self::layout`]'s pass.
    #[allow(clippy::too_many_lines)] // frame-orchestration method: prune → animation gate → incremental/full layout → focus → overlays → hover settle
    fn layout_pass(&mut self) -> Size {
        profiling::scope!("ViewContainer::layout");
        // The main view tree's `prune_completed_removals` is an O(tree)
        // recursive walk. Gate it on the retained-removal census (a single
        // relaxed atomic load — see `component::retained`) so the full-tree
        // descent and its `LifecycleContext` build are skipped on the common
        // path where nothing is mid-exit-transition.
        //
        // The overlay layer is NOT census-gated: it keeps dismissed-but-
        // animating overlays in its own small `entries` list behind a separate
        // `exiting` flag that the census does not track, so its prune (bounded
        // by overlay count, not tree size) must run whenever a layer exists.
        // The census still covers any `RetainedRemovals` *inside* overlay
        // content, since it counts every instance process-wide.
        let main_prune_pending = crate::component::retained::any_retained_removals_live();
        let overlay_prune_pending = Self::overlay_layer_static(&self.reconciler).is_some();
        let (main_tree_pruned, overlay_entries_pruned) =
            if main_prune_pending || overlay_prune_pending {
                let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
                    self.animation_time,
                    self.runtime_context.clone(),
                )
                .with_state_storage(Some(self.state_storage.clone()));
                let main_tree_pruned =
                    main_prune_pending && self.reconciler.prune_completed_removals(&lifecycle_ctx);
                let overlay_entries_pruned = Self::overlay_layer_mut_static(&mut self.reconciler)
                    .is_some_and(|layer| layer.prune_completed_removals(&lifecycle_ctx));
                (main_tree_pruned, overlay_entries_pruned)
            } else {
                (false, false)
            };
        if main_tree_pruned {
            self.needs_layout = true;
            // Completed main-tree removal mutates topology outside the retained
            // overlay island, so the conservative whole-root fallback remains.
            self.needs_full_relayout = true;
        }
        if overlay_entries_pruned {
            // Overlay entry removal has a precise retained owner: refresh the
            // live census and replay only the layer island. If main-tree
            // pruning also occurred above, its full-layout fallback still wins.
            self.prepare_overlay_structure_for_scoped_layout();
        }
        // Forget elements retired since the last drain (events dispatched
        // after the last rebuild, which drains its own, and the removals
        // pruned just above) before this frame's dirty marks, so a mark on a
        // dead id is a no-op instead of dirtying the live ancestors its stale
        // record still links to. Runs ahead of the early-out so the
        // retirement log never outlives a quiet frame.
        self.forget_retired_layout_nodes();

        if self.dirty_registry.has_layout_changed() {
            self.needs_layout = true;
        }
        if !self.needs_layout && self.reconciler.has_root() {
            self.laid_out = false;
            return self.root_bounds.size;
        }

        self.needs_layout = false;
        self.laid_out = true;
        // A layout pass that gets past the early-out can set paint flags
        // with no ancestor aggregate (`mark_layout` implies paint;
        // layout-time child builds — VirtualGrid cells — start
        // `needs_paint`), so the next paint-flag clear must be the
        // full walk (audit I2). Pure paint ticks never reach here: paint
        // marks set no layout work.
        self.poison_scoped_paint_clear();
        // `a11y_dirty` is NOT set here (audit G7): a layout pass that
        // re-lays nothing moves no bounds, so it must not force an a11y
        // emit. The branches below set it when bounds actually move — a
        // full relayout ran, the incremental drain re-laid ≥1 boundary,
        // or the anchored-overlay refresh changed an overlay.

        // Preserve whether a usable spatial frame exists before marking its
        // geometry stale. The first layout eagerly seeds the indices; later
        // layouts keep them lazily stale until a positional operation needs
        // an indexed query. Current-geometry routing and post-layout hover use
        // exact live-tree queries during that window.
        let had_spatial_frame = self.cached_structural_version.is_some();
        self.mark_spatial_geometry_unknown();

        if self.reconciler.root().is_some() {
            let animation_policy = self
                .environment
                .get::<AnimationPolicy>()
                .copied()
                .unwrap_or_default();
            // Snapshot the environment once per layout into a reused scratch
            // buffer (see `scratch_frame_environment`). `clone_from` reuses the
            // buffer's `FxHashMap` capacity instead of allocating a fresh map
            // every frame; `mem::take` hands it out as an owned local so the
            // `&mut self` overlay refresh below can run while the layout/overlay
            // contexts borrow it. It is put back before the function returns so
            // the capacity persists across frames.
            self.scratch_frame_environment.clone_from(&self.environment);
            let frame_environment = std::mem::take(&mut self.scratch_frame_environment);
            let transaction =
                crate::animation::Transaction::default().with_policy(animation_policy);
            let root_constraints = BoxConstraints::loose(self.size);

            // Always drain both per-frame change sources so their accumulators
            // can't grow unbounded; the full path clears them. The two are
            // unioned: `root_changed` is the root rebuild's own change (the root
            // never passes through `reconcile_any_with_outcome`), and
            // `diff_changed` is the precise set of every other element whose
            // reconcile reported a change this frame.
            let mut root_changed = std::mem::take(&mut self.scratch_layout_dirty);
            let mut diff_changed = std::mem::take(&mut self.scratch_layout_changed);
            self.reconciler
                .drain_layout_dirty_ids_into(&mut root_changed);
            self.dirty_registry
                .drain_layout_changed_into(&mut diff_changed);
            self.scratch_layout_dirty_peak.record(root_changed.len());
            self.scratch_layout_changed_peak.record(diff_changed.len());

            // ── layout-engine-v2 Phase 6: incremental vs full relayout ──
            // A FULL pass drops the owner cache and re-measures the whole tree;
            // it runs on the first frame, on any coarse trigger
            // (`needs_full_relayout`: resize/theme/safe-area/event),
            // and on any topology change (`structural_version` moved). A CONTENT
            // frame keeps the cache warm, marks only the changed subtrees, and
            // re-lays just their relayout boundaries — clean siblings are
            // absorbed by owner cache hits, so cost is O(changed) not O(tree).
            let structural_version = self.reconciler.structural_version();
            let structural_changed = structural_version != self.last_layout_structural_version;
            let (size, bounds_moved) = if self.needs_full_relayout || structural_changed {
                #[cfg(any(test, feature = "test-introspection"))]
                {
                    self.full_relayout_passes += 1;
                }
                self.layout_owner.clear();
                let mut ctx = LayoutCtx::new(
                    &mut self.layout_owner,
                    &frame_environment,
                    &transaction,
                    self.animation_time,
                    Some(&self.services),
                    Some(&self.runtime_context),
                    Some(&self.state_storage),
                    self.root_safe_area_insets,
                )
                .with_budget(self.work.budget());
                let root = self.reconciler.root_mut().expect("root present");
                // Single-pass: layout_child measures + positions the whole tree.
                (ctx.layout_child_dyn(root, root_constraints, true), true)
            } else {
                // Mark the precise set of changed elements; `mark_needs_layout`
                // walks each up to its nearest relayout boundary and enqueues
                // it. Unchanged siblings are never marked, so they stay cache
                // hits when the boundary re-lays.
                for id in root_changed.iter().chain(diff_changed.iter()) {
                    self.layout_owner.mark_needs_layout(*id);
                }
                // Re-lay only the enqueued relayout boundaries.
                self.drain_dirty_boundaries(root_constraints, &frame_environment, &transaction)
            };
            // Return both consumer halves on either layout path. Dropping a
            // drained set here would make the next publication allocate.
            root_changed.clear();
            diff_changed.clear();
            self.scratch_layout_dirty = root_changed;
            self.scratch_layout_changed = diff_changed;
            // Node bounds carried by the a11y tree moved (full pass, or an
            // incremental drain that re-laid ≥1 boundary) → the
            // accessibility change-gate must emit this frame (audit G7).
            self.a11y_dirty |= bounds_moved;
            self.last_layout_structural_version = structural_version;
            self.needs_full_relayout = false;
            self.root_bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);

            // The focus tab-order is no longer collected eagerly here
            // (audit G8): the chain is refreshed lazily at its two
            // consumption points — Tab traversal and removal-time focus
            // restoration — via `refresh_focus_chain_cache`, so the
            // traversal always sees the CURRENT tree and quiet frames pay
            // no O(tree) collection at all.

            self.reconciler.clear_needs_layout();

            // Anchor refresh only updates already-installed declarative
            // overlays; the rebuild sync owns creation. With none installed,
            // every collected request would be skipped, so avoid collecting
            // providers and allocating an unused BuildContext.
            let mut anchors_in_overlays = false;
            if !self.declarative_overlays.is_empty() {
                // An anchored-overlay refresh that changed an overlay moves
                // overlay bounds/content the a11y tree carries (audit G7).
                let refresh = self.refresh_declarative_anchor_overlays(&frame_environment);
                self.a11y_dirty |= refresh.changed;
                anchors_in_overlays = refresh.anchor_in_overlay;
            }
            let mut overlay_geometry_changed =
                self.layout_overlay_layer(&frame_environment, &transaction);
            // The refresh resolved an anchor inside an overlay's content
            // against that overlay's placement and content layout from
            // before this pass. When this pass placed an overlay elsewhere or
            // laid its content out again (a reflow can move an anchor inside
            // unchanged overlay bounds), resolve such anchors and place the
            // overlays again, so a popup inside a modal follows the modal and
            // its content on this frame. Each round settles one more level of
            // nesting; a round that changes no anchor ends it. A pass that
            // touched no overlay geometry runs no extra round.
            let mut rounds = self.overlay_layer().map_or(0, OverlayLayerElement::len);
            while anchors_in_overlays && overlay_geometry_changed && rounds > 0 {
                rounds -= 1;
                let refresh = self.refresh_declarative_anchor_overlays(&frame_environment);
                self.a11y_dirty |= refresh.changed;
                if !refresh.changed {
                    break;
                }
                overlay_geometry_changed =
                    self.layout_overlay_layer(&frame_environment, &transaction);
            }
            // Layout-time recycling (VirtualGrid cells, table headers) and the
            // anchored-overlay refresh above retire elements mid-frame without
            // a structural change; forget them now so the owner leaves every
            // layout pass holding exactly the live tree.
            self.forget_retired_layout_nodes();

            // Capture overflow events for the debug overlay AFTER overlay
            // layout (popovers/menus) so their overflow is drawn on the same
            // frame, not one frame late. Only drain when this container owns
            // the sink (is_owner) — nested installs (e.g. the kui-test
            // harness) share the sink but must not have their events stolen.
            if let Some(guard) = &self._overlay_sink_guard
                && guard.is_owner()
            {
                let drained = crate::layout::drain_layout_overflows();
                if self.hover_settle.settling {
                    // A hover settle pass re-lays only what the reactions
                    // asked for, so it keeps the events the frame's own pass
                    // recorded and adds those it has not seen.
                    for event in drained {
                        if !self.last_overflow_events.contains(&event) {
                            self.last_overflow_events.push(event);
                        }
                    }
                } else {
                    self.last_overflow_events = drained;
                }
            }

            // Every subtree in the unified tree now has geometry for this
            // topology. Exact live-tree queries are sound again; later index
            // materialization may remain deferred.
            self.spatial_geometry_authority = SpatialGeometryAuthority::LiveTree;

            // Seed the spatial indices on the first laid-out frame. Later
            // layout passes refresh routing identity immediately but defer the
            // expensive entry collection and R-tree bulk loads until a
            // positional input actually needs indexed geometry. Stateless
            // wheel/gesture routing and stationary-hover reconciliation use
            // exact current-tree queries while the index is stale.
            if had_spatial_frame {
                self.refresh_id_to_path();
            } else {
                self.rebuild_spatial_index();
            }
            if self.declarative_overlays.is_empty() {
                // Empty-overlay frames skipped anchor collection above, but
                // its stale-provider cleanup is still needed after layout-time
                // recycling. Use the same freshly indexed live-tree membership
                // as the collector's fallback, without allocating requests.
                let id_to_path = &self.id_to_path;
                self.overlay_providers
                    .retain_live(|id| id_to_path.contains_key(&id));
            }

            // Refresh hover paths from current geometry after layout. This
            // keeps cached paths live even while R-tree materialization is
            // deferred.
            self.refresh_hover_path_after_layout();
            self.refresh_passive_hover_path_after_layout();
            self.release_capture_if_missing();
            if let Some(outcome) = self.cancel_invalid_pointer_session_after_layout() {
                self.apply_event_result(&outcome);
            }
            self.refresh_focus_path_after_layout();
            // Census-gated focus scans (audit G8). Pending auto-focus and
            // element-held programmatic requests can only appear through
            // arm sites that bump a process-wide generation: the
            // `AutoFocus` wrapper and `FocusState::request_focus`/
            // `request_blur` bump internally, and custom `Focusable`
            // implementations arming plain element fields are contractually
            // required to call `kui::state::notify_auto_focus_armed()` /
            // `notify_focus_request_armed()` (see the census paragraphs on
            // `Focusable::auto_focus_pending` / `pending_focus_request`).
            // A frame whose generations match the last claimed values
            // provably has nothing to scan for, so the two O(tree) walks
            // are skipped — the common content-tick case. The generation
            // is claimed BEFORE the walk: an arm or request landing
            // mid-walk leaves the generation ahead of the claim, so the
            // next layout-body frame rescans. Debug builds verify every
            // skip with the same traversal the scan would have used, so a
            // contract violation fails loud at the gate instead of
            // silently never applying focus.
            let auto_focus_generation = self.auto_focus_census();
            if auto_focus_generation != self.auto_focus_generation_seen {
                self.auto_focus_generation_seen = auto_focus_generation;
                #[cfg(any(test, feature = "test-introspection"))]
                {
                    self.layout_focus_walks += 1;
                }
                // Drain ALL pending arms: each pass applies one element's
                // auto-focus, and the generation is already claimed, so a
                // single pass would strand the rest of a multi-arm frame
                // (the ungated code re-walked every layout and drained
                // them one frame at a time). Bounded defensively — each
                // iteration clears one pending flag, so the loop
                // terminates at the number of armed elements.
                let mut guard = 0u8;
                while self.apply_pending_auto_focus() {
                    guard += 1;
                    debug_assert!(guard < 64, "auto-focus drain did not converge");
                    if guard >= 64 {
                        break;
                    }
                }
            } else {
                #[cfg(debug_assertions)]
                self.debug_assert_no_uncensused_auto_focus();
            }
            let request_generation = self.focus_request_census();
            if request_generation != self.focus_request_generation_seen {
                self.focus_request_generation_seen = request_generation;
                #[cfg(any(test, feature = "test-introspection"))]
                {
                    self.layout_focus_walks += 1;
                }
                self.apply_pending_focus_requests();
            } else {
                #[cfg(debug_assertions)]
                self.debug_assert_no_uncensused_focus_requests();
            }
            self.refresh_active_scene_after_layout();
            // Layout may have moved elements under a stationary pointer, so
            // mark the cursor dirty to force a re-walk regardless of whether
            // the pointer position itself changed.
            self.interaction_state.invalidate_cursor();
            self.refresh_cursor_for_current_position();

            // Put the environment snapshot buffer back so `clone_from` can reuse
            // its `FxHashMap` capacity next frame (see `scratch_frame_environment`).
            self.scratch_frame_environment = frame_environment;
            if self.hover_settle.changed && !self.hover_settle.settling {
                self.settle_hover_reactions();
                return self.root_bounds.size;
            }
            return size;
        }

        self.size
    }

    /// Finish, inside this `layout()` call, the reactions to the hover
    /// changes its post-layout hover refresh dispatched.
    ///
    /// The refresh runs after the frame's rebuild and layout passes, so the
    /// work a reaction asks for (a hover binding's rebuild and paint marks, a
    /// scrollbar's relayout) would otherwise wait for the next frame: the
    /// hover would show a frame late, or the next frame would draw again what
    /// this one already shows. Each pass rebuilds when the reactions left
    /// marks and lays out when they asked for layout. A pass whose layout
    /// changes the hover again runs one more, up to
    /// [`MAX_HOVER_SETTLE_PASSES`]. A layout that changes no hover runs none,
    /// so frames without a hover change pay nothing.
    fn settle_hover_reactions(&mut self) {
        profiling::scope!("ViewContainer::settle_hover_reactions");
        self.hover_settle.settling = true;
        let mut passes = 0_u8;
        while self.hover_settle.changed && passes < MAX_HOVER_SETTLE_PASSES {
            self.hover_settle.changed = false;
            passes += 1;
            #[cfg(any(test, feature = "test-introspection"))]
            {
                self.hover_settle_passes += 1;
            }
            if self.needs_rebuild() || self.dirty_registry.has_dirty() {
                // The frame hands its own rebuild's result to the
                // accessibility gate; a tree this pass changed reaches the
                // gate through `a11y_dirty`.
                self.a11y_dirty |= self.rebuild();
            }
            if self.needs_layout || self.dirty_registry.has_layout_changed() {
                self.layout();
            }
        }
        self.hover_settle.settling = false;
        // Work left past the bound waits for the next frame, as it did before
        // this settle step. Its marks woke the window when they were made; a
        // held-back redraw request has not, so it is made now. With no work
        // left the request is dropped, which is sound only when a render
        // follows this `layout()` call, as in the frame step and the test
        // harness's pump; `layout_outside_frame` makes the request for a
        // caller that renders nothing.
        let left = std::mem::take(&mut self.hover_settle.changed)
            || self.needs_layout
            || self.needs_rebuild();
        let deferred = std::mem::take(&mut self.hover_settle.redraw_deferred);
        if deferred && left {
            self.request_redraw();
        }
        self.hover_settle.redraw_dropped |= deferred && !left;
    }

    /// [`Self::layout`] for a caller that renders nothing after it: an
    /// event's pending layout completed before routing
    /// (`complete_pending_layout_for_identity_geometry`) or the devtools
    /// pump. When that layout settles a hover change and leaves no work, the
    /// settle drops the reactions' held-back redraw request, counting on the
    /// frame's render to paint them; with no render to follow, this asks for
    /// that frame instead.
    pub(crate) fn layout_outside_frame(&mut self) {
        self.hover_settle.redraw_dropped = false;
        self.layout();
        if std::mem::take(&mut self.hover_settle.redraw_dropped) {
            self.request_redraw();
        }
    }

    /// Render the view tree and return the collected primitives.
    ///
    /// Returns a slice of primitives. The slice is valid until the next call to `render()`.
    pub fn render(&mut self) -> &[Primitive] {
        self.render_recorded().primitives()
    }

    /// Render the view tree and return primitives with stable ids for damage diffing.
    ///
    /// Returns recorded primitives. The slice is valid until the next call to `render_recorded()`.
    pub fn render_recorded(&mut self) -> RecordedPrimitives<'_> {
        profiling::scope!("ViewContainer::render_recorded");

        // Clear and reuse the render context (avoids allocation)
        self.render_ctx.clear();
        self.render_ctx.set_animation_time(self.animation_time);
        self.render_ctx.set_environment(&self.environment);

        // Set viewport for visibility culling - only render what's on screen
        let viewport = crate::layout::Viewport::new(crate::layout::Rect::new(
            crate::layout::Point::ZERO,
            self.size,
        ));
        self.render_ctx.set_viewport(viewport);

        // Render the element tree
        if let Some(root) = self.reconciler.root() {
            root.render(&mut self.render_ctx, self.root_bounds.size);
        }

        // Draw the debug overlay on top of every frame when enabled.
        if crate::view_host::debug_overlay::overlay_enabled() {
            crate::view_host::debug_overlay::draw_overflow_overlay(
                &mut self.render_ctx,
                &self.last_overflow_events,
            );
        }

        // The paint pass has now consumed the paint-dirty flags. Clear them
        // so the next quiet frame sees the tree paint-clean and any
        // `RepaintBoundary` can re-validate its retained primitive cache.
        // Nothing reads `needs_paint` / `descendant_needs_paint` after this
        // point in the frame (the sole reader,
        // `RepaintBoundary::cache_is_valid`, ran during the render walk
        // above), so clearing here is the symmetric close of the dirty
        // lifecycle — mirroring the reconciler's `clear_rebuild` and the
        // layout memo's `clear_layout`.
        //
        // Audit I2: a pure paint tick — no recompose, no input that marked
        // flags outside the aggregate, layout early-outed; the
        // idle-dashboard and crosshair hot paths — clears via the
        // aggregate-gated scoped walk (O(marked paths)). Any frame that
        // touched an unclassified flag channel poisoned
        // `scoped_paint_clear_ok` and pays the full walk, whose O(tree)
        // cost is dominated by whatever poisoned it. The clear itself
        // restores the clean-slate baseline, so the flag re-arms here.
        //
        // A handler that called a public `DirtyFlags::mark_*` method since
        // the last clear set a flag no aggregate covers, wherever it ran
        // (input dispatch, `dispatch_command`, the focus events of a
        // drained focus request, a timer); the mark count moved, and the
        // full walk is the only clear that reaches it.
        let marks = crate::component::uncovered_paint_marks();
        let marked = std::mem::replace(&mut self.marks_at_last_clear, marks) != marks;
        let classified_scoped = std::mem::replace(&mut self.scoped_paint_clear_ok, true);
        if classified_scoped && marked {
            self.paint_clear_overrides = self.paint_clear_overrides.wrapping_add(1);
        }
        if classified_scoped && !marked {
            self.reconciler.clear_paint_flags_scoped();
            // A flag the scoped walk left behind was set by a channel that
            // neither maintained the aggregate nor poisoned the walk; it
            // would stay set and repaint every frame.
            #[cfg(debug_assertions)]
            self.reconciler.assert_no_paint_flag_left();
        } else {
            self.reconciler.clear_paint_flags();
        }

        self.render_ctx.recorded_primitives()
    }

    /// Disqualify the next paint-flag clear from the scoped walk (audit
    /// I2): the caller set (or may have set) `needs_paint` somewhere
    /// without maintaining the `descendant_needs_paint` ancestor
    /// aggregate, so only the full-tree clear is guaranteed to reach it.
    #[inline]
    pub(super) fn poison_scoped_paint_clear(&mut self) {
        self.scoped_paint_clear_ok = false;
    }

    /// Paint-flag clears that the frame's classification left scoped but
    /// that took the full walk because a public `DirtyFlags::mark_*` call
    /// had been made since the last clear. A frame that ran a reconcile or
    /// a real layout pass is classified full anyway and is not counted, so
    /// this counts the marks only the mark-count comparison caught: for
    /// example a handler that marks its own flags on a pointer move.
    #[must_use]
    pub fn paint_clear_overrides(&self) -> u64 {
        self.paint_clear_overrides
    }

    /// Render the view tree and return an owned [`FrameSnapshot`] of the
    /// recorded output (primitives, ids, boundary slices, layer tree).
    ///
    /// The window-level fields (`frame_id`, `viewport`, `scale_factor`,
    /// `pending_geometry`) are left at defaults for the caller to fill;
    /// only the producing window task knows them. Unlike the borrowed
    /// [`render_recorded`](Self::render_recorded), the result owns its
    /// buffers so it can outlive the next render and cross to the
    /// render thread.
    ///
    /// This shell-less form clones the recorded stream (the cross-frame
    /// `RenderContext` keeps its buffers), so cold callers stay cheap on
    /// the NEXT recording; the steady-state produce path uses
    /// [`Self::render_owned_snapshot_reusing`], which moves the stream
    /// instead (audit C-017).
    pub fn render_owned_snapshot(&mut self) -> FrameSnapshot {
        self.render_owned_snapshot_reusing(None)
    }

    /// [`Self::render_owned_snapshot`] with snapshot-shell recycling
    /// (audit C7): when `shell` is `Some`, the recorded stream MOVES
    /// into the shell and the shell's spent buffers go back to the
    /// render context for the next recording (audit C-017) — no
    /// per-primitive clone at all, where the original C7 refill still
    /// deep-cloned the full stream (including a fresh children `Vec`
    /// per clipped `Group`) every produced frame. The window task feeds
    /// shells back from the frame mailbox's recycling pool
    /// (displaced-on-publish and consumed-after-present).
    pub fn render_owned_snapshot_reusing(&mut self, shell: Option<FrameSnapshot>) -> FrameSnapshot {
        match shell {
            Some(mut shell) => {
                // Run the full render pass (paint-flag lifecycle included);
                // the borrowed view is dropped so the context can hand its
                // buffers over.
                let _ = self.render_recorded();
                self.render_ctx.take_recording_into(&mut shell);
                shell
            }
            None => {
                let recorded = self.render_recorded();
                FrameSnapshot::from_recording(
                    recorded.primitives().to_vec(),
                    recorded.ids().to_vec(),
                    recorded.boundary_slices().to_vec(),
                    recorded.layer_tree().cloned(),
                )
            }
        }
    }

    /// Get the interaction state.
    #[inline]
    pub fn interaction_state(&self) -> &InteractionState {
        &self.interaction_state
    }

    /// Get the focus manager.
    #[inline]
    pub fn focus_manager(&self) -> &FocusManager {
        &self.focus_manager
    }

    /// Return the currently focused target in this view host.
    ///
    /// After the unified-tree migration there is exactly one focus chain
    /// across the user view, modal barriers, and overlay subtrees — the
    /// `FocusBehavior::ScopeRoot` markers on barriers prevent leakage.
    #[inline]
    pub fn focused_element(&self) -> Option<FocusedElement> {
        self.focus_manager.focused().cloned()
    }

    /// Return the active explicit scene for scene-scoped commands.
    ///
    /// `None` means the window root is the implicit active scene.
    #[inline]
    pub fn active_scene_id(&self) -> Option<&SceneId> {
        self.active_scene_id.as_ref()
    }

    /// Window-space bounds of any element in the current frame.
    ///
    /// First consults the spatial-index cache (populated only for elements
    /// that participate in pointer hit testing); if not found there, walks
    /// the element tree using cached child bounds. This lets out-of-crate
    /// tooling (notably `kui-test`) resolve bounds for *any* element with a
    /// stable id, including layout-passthrough wrappers and other non-hit-
    /// testing nodes.
    ///
    /// Returns `None` if the element is not in the current frame or if
    /// layout has not yet run.
    pub fn element_bounds(&self, id: ElementId) -> Option<Rect> {
        if self.spatial_geometry_authority == SpatialGeometryAuthority::AwaitingLayout {
            return None;
        }

        // Offset-only scrolling updates the live cached child bounds before
        // the deferred spatial-index refresh. During a laid-out live-tree
        // window the tree is the geometry authority; returning `id_to_bounds`
        // would expose the pre-scroll rectangle to tooling and accessibility
        // queries. The reconcile-before-layout window is rejected above
        // independently of this stale flag.
        if !self.layout_changed_since_last_index_rebuild
            && let Some(bounds) = self.bounds_for_id(id)
        {
            return Some(bounds);
        }
        self.element_bounds_current_geometry(id)
    }

    /// Exact live-tree bounds for layout-internal consumers that have already
    /// established the relevant subtree's current geometry. External callers
    /// must use [`Self::element_bounds`] so a reconcile-before-layout window
    /// cannot expose mixed topology and cached slots.
    pub(super) fn element_bounds_current_geometry(&self, id: ElementId) -> Option<Rect> {
        let root = self.reconciler.root()?;
        Self::find_element_bounds(root, self.root_bounds, id)
    }

    fn find_element_bounds(
        element: &dyn crate::component::AnyElement,
        absolute_bounds: Rect,
        target: ElementId,
    ) -> Option<Rect> {
        if element.element_id() == target {
            return Some(absolute_bounds);
        }
        let child_bounds_cache = element.cached_child_bounds();
        for (index, child) in element.children().iter().enumerate() {
            let local = child_bounds_cache.get(index).copied().unwrap_or(Rect::ZERO);
            let child_abs = Rect::new(
                Point::new(
                    absolute_bounds.origin.x + local.origin.x,
                    absolute_bounds.origin.y + local.origin.y,
                ),
                local.size,
            );
            if let Some(found) = Self::find_element_bounds(child.as_ref(), child_abs, target) {
                return Some(found);
            }
        }
        None
    }

    /// Find the first element in the current tree whose
    /// [`AnyElement::key_hash`](crate::component::AnyElement::key_hash)
    /// matches `key_hash`, returning `(ElementId, window-space bounds)`.
    ///
    /// Walks the element tree in pre-order; the first match wins. Element
    /// trees produced by reconciliation are guaranteed to have at most
    /// one element per `key_hash` within a container (the keyed
    /// reconciliation path enforces uniqueness inside `ForEach` and
    /// `KeyedListElement`), but two unrelated subtrees may legally
    /// share a key. Callers that need to assert uniqueness should walk
    /// the tree themselves.
    pub fn find_element_by_key_hash(&self, key_hash: u64) -> Option<(ElementId, Rect)> {
        let root = self.reconciler.root()?;
        Self::find_keyed(root, self.root_bounds, key_hash)
    }

    fn find_keyed(
        element: &dyn crate::component::AnyElement,
        absolute_bounds: Rect,
        target: u64,
    ) -> Option<(ElementId, Rect)> {
        if element.key_hash() == Some(target) {
            return Some((element.element_id(), absolute_bounds));
        }
        let child_bounds_cache = element.cached_child_bounds();
        for (index, child) in element.children().iter().enumerate() {
            let local = child_bounds_cache.get(index).copied().unwrap_or(Rect::ZERO);
            let child_abs = Rect::new(
                Point::new(
                    absolute_bounds.origin.x + local.origin.x,
                    absolute_bounds.origin.y + local.origin.y,
                ),
                local.size,
            );
            if let Some(found) = Self::find_keyed(child.as_ref(), child_abs, target) {
                return Some(found);
            }
        }
        None
    }

    /// Get a mutable reference to the interaction state.
    #[inline]
    pub fn interaction_state_mut(&mut self) -> &mut InteractionState {
        &mut self.interaction_state
    }
}

/// The focused element as the host mirrors it: see
/// [`ViewContainer::focused_text_input`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FocusedTextInput {
    /// Whether the focused element takes committed text: IME is allowed.
    pub accepts_text_input: bool,
    /// Its caret in window logical coordinates, when it takes text and its
    /// position is known.
    pub ime_cursor_area: Option<Rect>,
}

#[cfg(test)]
thread_local! {
    static FOCUS_LOOKUPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_focus_lookup() {
    FOCUS_LOOKUPS.with(|lookups| lookups.set(lookups.get() + 1));
}

/// Focused-element lookups made on this thread so far (`test`): each walks
/// the cached focus path, or searches the tree on a mismatch. Read by the
/// frame step's host-call tests, which need `testing`.
#[cfg(all(test, feature = "testing"))]
pub(crate) fn focus_lookups() -> u64 {
    FOCUS_LOOKUPS.with(std::cell::Cell::get)
}

#[cfg(test)]
mod tests;
