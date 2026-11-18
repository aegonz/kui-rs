//! Top-level test driver.
//!
//! [`Harness`] runs a window's production frame loop
//! (`kui::app::testing::HeadlessLoop`: the window's `FrameStep` under its
//! `FrameScheduler`, on a manual clock and a 120 Hz link by default) on a
//! current-thread tokio runtime with paused time, plus a synthetic timestamp
//! generator. It exposes deterministic `pump` driving, one native slot per
//! pump, so tests can build a view, dispatch synthetic input, and assert on
//! the resulting tree, dirty flags, or primitive list — all without
//! instantiating wgpu or winit.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use kui::app::testing::{HeadlessConfig, HeadlessLink, HeadlessLoop};
use kui::component::{
    AnyView, EventOutcome, EventTimestamp, InputEvent, PointerGestureEvent, PointerSignalEvent,
};
use kui::composites::{GridDiagnosticsSnapshot, GridPosition, TableIndex};
use kui::environment::Environment;
use kui::event::WheelSequenceEvent;
use kui::frame::{ActivityState, FOREGROUND, FrameDemand, FrameInfo, FrameKind, Lane, SlotIndex};
use kui::input::CursorStyle;
use kui::interaction::ElementId;
use kui::layout::{
    LayoutOverflowEvent, OverflowSinkGuard, Rect, Size, drain_layout_overflows,
    install_overflow_sink, peek_layout_overflow_count,
};
use kui::reactive::DirtyRegistry;
use kui::render::{FrameSnapshot, RecordedPrimitives};
use kui::scheduler::RegistrationStats;
use kui::view_host::{ViewContainer, ViewFactory};
use kui::{AnimationClock, FakeAnimationClock};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::internal::{DispatchRecorder, SharedRecorder, TestRuntime, TimestampCursor};
use crate::state::DirtyObserver;

pub use crate::internal::DispatchRecord;
pub use kui::view_host::DispatchChannel;

/// Per-phase wall-clock breakdown of a single [`Harness::pump_timed`].
///
/// The split mirrors the rebuild / layout / render phase boundaries
/// that `app::window_task` measures in production, so a perf harness
/// can attribute frame time to the same buckets the rendering
/// pipeline does at runtime.
#[derive(Debug, Clone, Copy, Default)]
pub struct PumpTiming {
    pub rebuild: Duration,
    pub layout: Duration,
    pub render: Duration,
}

/// One retained cell in the single root [`kui::composites::VirtualGrid`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RealizedGridCell {
    pub row: TableIndex,
    pub col: TableIndex,
    pub element_id: ElementId,
}

/// The top-level test driver.
///
/// Construct via [`Harness::new`] or [`Harness::builder`]. Each dispatching
/// helper except the `*_settle_once` and `*_unpumped` ones and
/// `scroll_momentum` pumps until idle afterwards, so tests can chain
/// assertions without explicit `pump` calls. `advance_time` moves the clock
/// and runs no frame. Read frames after a pump: `render()`, `snapshot()` and
/// `render_to_image()` read the newest captured frame.
pub struct Harness {
    /// What runs the harness's frames. Declared first, so the container
    /// drops before the runtime it spawns on.
    core: Core,
    /// Tokio runtime plus wake slot. The harness uses it to advance
    /// tokio's paused clock (`advance_time`) so production-spawned
    /// `tokio::time::sleep` futures (tooltip delay, scrollbar idle fade,
    /// caret-blink wake schedule) wake at the right virtual time.
    runtime: TestRuntime,
    /// The legacy pump's frame count: one per pump, whichever method ran
    /// it, and one per render outside a pump (`Self::frames_rendered`). The
    /// frame loop counts its published frames itself.
    frames_rendered: u64,
    /// The activity reported to the frame policy: a key window by default.
    activity: ActivityState,
    /// The union of the lanes the most recent pump's frames fired; empty
    /// after a pump that fired nothing.
    last_fired_lanes: FrameDemand,
    timestamps: TimestampCursor,
    /// Live [`DirtyObserver`] accumulator buffers. Held weakly so a
    /// dropped observer is garbage-collected at the next pump without
    /// needing explicit cleanup from the test. Shared with the frame
    /// loop's rebuild observer, which feeds it before each produced
    /// frame's rebuild.
    dirty_observers: Arc<DirtyObserverList>,
    /// Configured scale factor. Set via [`HarnessBuilder::scale_factor`],
    /// defaults to 1.0. Consumed by pixel rendering to size the
    /// physical-pixel target texture.
    #[cfg_attr(not(feature = "pixels"), allow(dead_code))]
    scale_factor: f32,
    /// Shared bundled `TextSystem` from
    /// [`HarnessBuilder::deterministic_font`], or `None` when not
    /// requested. The environment's `TextMeasurer` wraps this same
    /// system, and the pixel renderer reuses it so layout and
    /// rasterization shape against one font db — mirroring production,
    /// where the windowed renderer and layout measurer share a single
    /// `TextSystem`.
    #[cfg_attr(not(feature = "pixels"), allow(dead_code))]
    deterministic_text_system: Option<Arc<Mutex<kui::text::TextSystem>>>,
    /// Lazily-initialized off-screen pixel renderer. Only constructed
    /// when the `pixels` feature is enabled and
    /// [`Self::render_to_image`] is called.
    #[cfg(feature = "pixels")]
    pixel_renderer: Option<crate::pixels::PixelRenderer>,
    /// Optional user-shader registry snapshot. Populated via
    /// [`Self::register_shader`] before the pixel renderer is first
    /// constructed; later shaders are ignored once the renderer compiles
    /// its pipelines on the first `Self::render_to_image` call (feature
    /// `pixels`).
    shader_registry: kui::render::ShaderRegistry,
    /// RAII guard for the thread-local overflow sink installed at build
    /// time. Dropping the harness removes the sink. See
    /// [`Self::layout_overflows`] / [`Self::peek_layout_overflow_count`].
    _overflow_sink_guard: OverflowSinkGuard,
    /// Shared dispatch-channel record buffer. The container's
    /// [`kui::view_host::DispatchObserver`] writes here every time it
    /// invokes an element's per-channel entry point; tests read via
    /// [`Self::dispatch_log`] / [`Self::assert_received`] and clear via
    /// [`Self::clear_dispatch_log`].
    dispatch_recorder: Arc<Mutex<DispatchRecorder>>,
}

/// What runs a harness's frames (test-spine map D2 (a)).
enum Core {
    /// V1's hand-mirrored pump (`HarnessBuilder::legacy_pump`), kept while
    /// the suites migrate (test-harness plan, decision 5). HA6 deletes it.
    Legacy(Box<LegacyCore>),
    /// A window's production frame loop on a manual clock (map D2 (a)):
    /// the default.
    Frame(Box<HeadlessLoop>),
}

/// The legacy pump's state.
struct LegacyCore {
    container: ViewContainer,
    fake_clock: FakeAnimationClock,
    /// Slot counter for the `FrameInfo` each legacy pump fires.
    frame_slot: u64,
}

/// Which core [`HarnessBuilder::build`] makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoreKind {
    /// V1's hand-mirrored pump (`legacy_pump()`).
    Legacy,
    /// The production frame loop (the default).
    Frame,
}

/// The accumulator buffers of the live [`DirtyObserver`]s, held weakly.
type DirtyObserverList = Mutex<Vec<Weak<Mutex<FxHashSet<ElementId>>>>>;

/// Union the registry's dirty set into every live `DirtyObserver` and drop
/// the observers a test has dropped. Runs just before a frame's rebuild
/// drains the registry.
fn feed_observers(observers: &DirtyObserverList, registry: &DirtyRegistry) {
    let mut observers = observers.lock().expect("DirtyObserver list mutex poisoned");
    if observers.is_empty() {
        return;
    }
    let snap = registry.snapshot();
    observers.retain(|weak| {
        weak.upgrade().is_some_and(|buf| {
            buf.lock()
                .expect("DirtyObserver mutex poisoned")
                .extend(snap.iter().copied());
            true
        })
    });
}

/// Move tokio's paused clock by `dt` and run what that wakes, as V1's
/// `advance_time` did: tasks spawned by the last input register their
/// timers first, then the timers due by the new instant run, then their
/// side effects (dirty marks, frame requests) settle.
fn advance_tokio(runtime: &tokio::runtime::Runtime, dt: Duration) {
    runtime.block_on(async {
        tokio::task::yield_now().await;
        tokio::time::advance(dt).await;
        tokio::task::yield_now().await;
    });
}

/// What `Harness::pump_until_idle` waits for: V1's predicate (a rebuild, a
/// layout, dirty marks, a finite registration), plus, on the frame loop,
/// work staged on the frame step or requested on the binding.
#[derive(Clone, Copy, Debug)]
struct Pending {
    needs_rebuild: bool,
    needs_layout: bool,
    registry_dirty: bool,
    finite: bool,
    staged: bool,
}

impl Pending {
    const fn any(self) -> bool {
        self.needs_rebuild || self.needs_layout || self.registry_dirty || self.finite || self.staged
    }
}

/// A captured frame as the borrowed recording the damage and GPU paths take.
fn recorded(frame: &FrameSnapshot) -> RecordedPrimitives<'_> {
    RecordedPrimitives::with_layer_tree(
        &frame.primitives,
        &frame.primitive_ids,
        &frame.boundary_slices,
        frame.layer_root.as_ref(),
    )
}

/// Builder for [`Harness`] letting tests customize size, scale factor,
/// environment, and clock start point before construction.
pub struct HarnessBuilder {
    size: Size,
    scale_factor: f32,
    environment: Option<Environment>,
    clock_start: Option<Instant>,
    shader_registry: kui::render::ShaderRegistry,
    deterministic_font: bool,
    record_dispatch: bool,
    core: CoreKind,
    link: Option<HeadlessLink>,
}

impl Default for HarnessBuilder {
    fn default() -> Self {
        Self {
            size: Size::new(800.0, 600.0),
            scale_factor: 1.0,
            environment: None,
            clock_start: None,
            shader_registry: kui::render::ShaderRegistry::new(),
            deterministic_font: false,
            record_dispatch: true,
            core: CoreKind::Frame,
            link: None,
        }
    }
}

impl HarnessBuilder {
    /// Build a builder with default settings: 800x600 viewport, scale 1.0,
    /// default environment, and a clock starting at `Instant::now()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable or disable the test-only per-element dispatch recorder.
    ///
    /// It is enabled by default for routing assertions. Performance harnesses
    /// should disable it so timed/allocation work reflects production routing
    /// rather than mutex locking and an ever-growing diagnostic `Vec`.
    #[must_use]
    pub fn record_dispatch(mut self, record: bool) -> Self {
        self.record_dispatch = record;
        self
    }

    /// Run this harness on V1's hand-mirrored pump instead of the
    /// production frame loop. A migration marker (test-harness plan,
    /// decision 5): kui-test's suites left it in HA3, the other crates'
    /// leave it in HA4 and HA7, and HA6 deletes it.
    #[must_use]
    pub fn legacy_pump(mut self) -> Self {
        self.core = CoreKind::Legacy;
        self
    }

    /// The display link the frame loop runs. Default
    /// [`HeadlessLink::DEFAULT`] (120 Hz steady); `HeadlessLink::Script`
    /// scripts jitter, late callbacks and skips (kui-frame's `LinkScript`).
    #[must_use]
    pub fn link(mut self, link: HeadlessLink) -> Self {
        self.link = Some(link);
        self
    }

    /// Set the viewport size in logical pixels. Default is 800x600.
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.size = Size::new(width, height);
        self
    }

    /// Set the device-pixel scale factor. Default is 1.0.
    pub fn scale_factor(mut self, sf: f32) -> Self {
        self.scale_factor = sf;
        self
    }

    /// Provide a custom [`Environment`] (themes, registered services, etc.).
    pub fn environment(mut self, env: Environment) -> Self {
        self.environment = Some(env);
        self
    }

    /// Install a bundled deterministic font as the sole fallback so text
    /// measurement is bit-identical across CI hosts and developer machines.
    ///
    /// Without this, a harness has no [`kui::text::TextMeasurer`] in its
    /// environment, so `TextElement` layout falls back to a width-ignoring
    /// estimate — wrap and ellipsis become no-ops and tests asserting on
    /// them pass vacuously. Opting in injects a measurer backed by the
    /// [`crate::fonts`] font, so layout shapes against a real, fixed face.
    ///
    /// The measurer is inserted into the environment (composing with any
    /// [`Self::environment`] already provided). With the `pixels` feature,
    /// the off-screen renderer shares the *same* font system, so
    /// rasterized pixels are deterministic too — mirroring production,
    /// where layout and rendering share one `TextSystem`.
    pub fn deterministic_font(mut self) -> Self {
        self.deterministic_font = true;
        self
    }

    /// Pin the harness's virtual clock to a specific start instant. Default
    /// is `Instant::now()` at build time.
    ///
    /// On the frame loop the instant must not precede
    /// `kui_frame::timings::timing_epoch()`, which is pinned on its first
    /// read: read the epoch before the instant passed here
    /// (`HeadlessLoop::new` refuses an earlier clock).
    pub fn clock_start(mut self, start: Instant) -> Self {
        self.clock_start = Some(start);
        self
    }

    /// Register a user WGSL shader before constructing the harness.
    /// Returns the [`kui::render::ShaderId`] usable in `Primitive::Shader`
    /// or by the `.shader_fill()` / `.shader_effect()` view modifiers.
    ///
    /// The id is captured here so the test's view factory can refer to
    /// it; the pixel renderer compiles a pipeline per registered shader
    /// on the first `Harness::render_to_image` call (feature `pixels`).
    pub fn register_shader(
        &mut self,
        name: &'static str,
        source: kui::render::ShaderSource,
        schema: kui::render::ShaderSchema,
    ) -> kui::render::ShaderId {
        self.shader_registry.register(name, source, schema)
    }

    /// Read-only access to the in-progress shader registry. Useful when
    /// building [`ShaderUniforms`](kui::render::ShaderUniforms) from the
    /// just-registered layout before the harness is constructed.
    #[must_use]
    pub fn shader_registry(&self) -> &kui::render::ShaderRegistry {
        &self.shader_registry
    }

    /// Finalize the builder and return a ready-to-use [`Harness`].
    ///
    /// The provided closure is the retained root blueprint factory. It is
    /// consumed exactly once while constructing the container.
    pub fn build<F>(self, view_factory: F) -> Harness
    where
        F: FnOnce() -> Box<dyn AnyView> + Send + 'static,
    {
        assert!(
            self.core == CoreKind::Frame || self.link.is_none(),
            "kui-test: `.link(..)` needs the frame loop; drop `.legacy_pump()` or the link"
        );
        let scale_factor = self.scale_factor;
        let runtime = TestRuntime::new();
        let factory: ViewFactory = Box::new(view_factory);

        // Install the layout-overflow sink BEFORE constructing the container,
        // so the harness owns it. When the debug overlay is enabled (the
        // default under `debug_assertions`), `ViewContainer::new` installs its
        // own sink too — but as a nested non-owner it must not drain events
        // out from under `layout_overflows` / `assert_no_layout_overflows`.
        // Owning the sink here keeps every `check_local_bounds` / geometric
        // report on the shared buffer for the harness to read.
        let overflow_sink_guard = install_overflow_sink();

        // When deterministic fonts are requested, build one bundled
        // `TextSystem` and a measurer over it (so `TextElement` layout
        // shapes against it), and keep the shared handle so the pixel
        // renderer can reuse the SAME system instead of its default
        // system-font one.
        let (measurer, deterministic_text_system) = if self.deterministic_font {
            let measurer = crate::fonts::text_measurer();
            let shared = measurer.shared();
            (Some(measurer), Some(shared))
        } else {
            (None, None)
        };

        // The dispatch-channel recorder, installed before any input is
        // dispatched when requested. The container retains the boxed
        // observer for its lifetime; the `Arc` lets the harness side keep a
        // read/clear handle on the same underlying buffer. Performance
        // fixtures leave the observer detached so their allocation profile
        // matches production routing.
        let dispatch_recorder: Arc<Mutex<DispatchRecorder>> =
            Arc::new(Mutex::new(DispatchRecorder::default()));
        let recorder = self
            .record_dispatch
            .then(|| Box::new(SharedRecorder(Arc::clone(&dispatch_recorder))));
        let dirty_observers: Arc<DirtyObserverList> = Arc::default();
        let core_kind = self.core;
        let start = self.clock_start.unwrap_or_else(|| {
            if core_kind == CoreKind::Frame {
                // `HeadlessLoop::new` refuses a clock that starts before the
                // FrameTimings epoch, which is pinned on its first read: pin
                // it before the instant the clock starts from.
                let _ = kui_frame::timings::timing_epoch();
            }
            Instant::now()
        });
        let mut timestamps = TimestampCursor::new(start);
        let handle = runtime.runtime.handle().clone();
        let wake = Arc::clone(&runtime.wake);

        let core = match core_kind {
            CoreKind::Legacy => {
                let mut environment = self.environment;
                if let Some(measurer) = measurer {
                    environment
                        .get_or_insert_with(Environment::new)
                        .insert(measurer);
                }
                let mut container = match environment {
                    Some(env) => ViewContainer::with_environment(factory, env, handle, wake),
                    None => ViewContainer::new(factory, handle, wake),
                };
                if let Some(recorder) = recorder {
                    container.set_dispatch_observer(recorder);
                }
                container.resize(self.size);
                container.set_animation_time(start);
                // Mirror production: real winit windows receive
                // `Focused(true)` immediately after `window.set_visible(true)`.
                // Without this, keyboard input is gated and click activation
                // is partly stubbed, forcing every caller to dispatch
                // `WindowFocusGained` by hand.
                let focus_ts = timestamps.next();
                container.handle_input_outcome(InputEvent::WindowFocusGained {
                    timestamp: focus_ts,
                });
                Core::Legacy(Box::new(LegacyCore {
                    container,
                    fake_clock: FakeAnimationClock::new(start),
                    frame_slot: 0,
                }))
            }
            CoreKind::Frame => {
                let mut frame_loop = HeadlessLoop::new(
                    HeadlessConfig {
                        size: self.size,
                        link: self.link.unwrap_or(HeadlessLink::DEFAULT),
                        start,
                        runtime: handle,
                        wake,
                        environment: self.environment,
                        text_measurer: measurer,
                    },
                    factory,
                );
                if let Some(recorder) = recorder {
                    frame_loop.container_mut().set_dispatch_observer(recorder);
                }
                let observers = Arc::clone(&dirty_observers);
                frame_loop.set_rebuild_observer(move |registry| {
                    feed_observers(&observers, registry);
                });
                // A window gets `Focused(true)` as it shows; the loop takes it
                // as input at its start instant, as the window task's Input
                // arm does.
                let focus_ts = timestamps.next_at(start);
                frame_loop.input(InputEvent::WindowFocusGained {
                    timestamp: focus_ts,
                });
                Core::Frame(Box::new(frame_loop))
            }
        };
        Harness {
            core,
            runtime,
            frames_rendered: 0,
            activity: FOREGROUND,
            last_fired_lanes: FrameDemand::EMPTY,
            timestamps,
            dirty_observers,
            scale_factor,
            deterministic_text_system,
            #[cfg(feature = "pixels")]
            pixel_renderer: None,
            shader_registry: self.shader_registry,
            _overflow_sink_guard: overflow_sink_guard,
            dispatch_recorder,
        }
    }
}

impl Harness {
    /// Convenience constructor for [`HarnessBuilder::new`] + `build`.
    pub fn new<F>(view_factory: F) -> Self
    where
        F: FnOnce() -> Box<dyn AnyView> + Send + 'static,
    {
        HarnessBuilder::new().build(view_factory)
    }

    /// [`Harness::new`] on V1's hand-mirrored pump. A migration marker
    /// (test-harness plan, decision 5), deleted in HA6.
    pub fn legacy<F>(view_factory: F) -> Self
    where
        F: FnOnce() -> Box<dyn AnyView> + Send + 'static,
    {
        HarnessBuilder::new().legacy_pump().build(view_factory)
    }

    /// Open a builder for explicit configuration.
    pub fn builder() -> HarnessBuilder {
        HarnessBuilder::new()
    }

    /// Resize the viewport. Triggers a rebuild on size-class changes and a
    /// layout pass on every change.
    ///
    /// On the frame loop the geometry rides the next frame, as a window
    /// resize does: pump before reading sizes or bounds. The legacy pump
    /// applies it at once.
    pub fn resize(&mut self, width: f32, height: f32) {
        let size = Size::new(width, height);
        match &mut self.core {
            Core::Legacy(core) => core.container.resize(size),
            Core::Frame(frame_loop) => frame_loop.resize(size),
        }
    }

    /// Drain and return every layout-overflow event recorded on the
    /// harness's thread-local sink since the last drain.
    ///
    /// Layout containers (`Stack`, `Padding`, `SafeAreaInset`, etc.) report
    /// via the sink whenever a child's local origin sits outside the
    /// viewport-sensitive heuristic checked by
    /// [`kui::layout::CheckLocalBounds::check_local_bounds`]. This is a *report*, not
    /// an error — small viewports with natural-width children legitimately
    /// produce overflow shapes. Tests use this accessor to assert overflow
    /// happens (or does not) at a given viewport size.
    #[must_use]
    pub fn layout_overflows(&self) -> Vec<LayoutOverflowEvent> {
        drain_layout_overflows()
    }

    /// Peek at how many layout-overflow events are currently buffered on
    /// the sink without draining them.
    #[must_use]
    pub fn peek_layout_overflow_count(&self) -> usize {
        peek_layout_overflow_count()
    }

    /// Panic if the most recent layout pass produced any overflow events,
    /// naming each offending container, its size, the offending child size,
    /// and the overhang. Drains the same buffer as [`Self::layout_overflows`].
    ///
    /// Call after [`Self::pump_until_idle`] in widget/integration tests to
    /// turn a silent layout bug into a loud, located test failure.
    pub fn assert_no_layout_overflows(&self) {
        let events = drain_layout_overflows();
        if events.is_empty() {
            return;
        }
        let mut msg = format!("{} layout overflow(s) detected:\n", events.len());
        for e in &events {
            let (arrow, amount) = dominant_overhang(e);
            let _ = writeln!(
                msg,
                "  • {} size={:.0}x{:.0} child={:.0}x{:.0} overhang {} +{:.0}",
                e.container_type,
                e.container_size.width,
                e.container_size.height,
                e.child_size.width,
                e.child_size.height,
                arrow,
                amount,
            );
        }
        panic!("{msg}");
    }

    /// Run one frame slot.
    ///
    /// On the frame loop (the default) that is one native slot of the
    /// production loop, 8.333 ms at the default 120 Hz link: the loop takes
    /// the link ticks, wake bits, registrations and input a window would,
    /// and `FrameStep::run` produces a frame only when something asked for
    /// one. A clean slot publishes nothing and keeps the captured frame.
    /// With `legacy_pump()` it is V1's mirrored frame, which fires,
    /// rebuilds, lays out and records on every pump (`legacy_frame`).
    pub fn pump(&mut self) {
        if matches!(self.core, Core::Legacy(_)) {
            let _ = self.legacy_frame(|_| ());
        } else {
            let _ = self.run_slot();
        }
    }

    /// Same work as [`Self::pump`] but returns per-phase wall-clock
    /// durations for the rebuild, layout, and render steps. Useful for
    /// perf harnesses that need to attribute frame time to individual
    /// phases without re-running the work.
    ///
    /// The split mirrors `app::window_task`'s production phase boundaries.
    ///
    /// # Panics
    ///
    /// On the frame loop: it times the legacy pump's mirrored frame.
    pub fn pump_timed(&mut self) -> PumpTiming {
        assert!(
            matches!(self.core, Core::Legacy(_)),
            "kui-test: pump_timed is the legacy pump's (HA7 moves its last caller, HA6 deletes it)"
        );
        self.legacy_frame(|_| ()).0
    }

    /// Same work as [`Self::pump`], and hands the frame this pump rendered
    /// to `inspect` (primitives, ids, boundary slices and layer tree, as
    /// `ViewContainer::render_recorded` returns them).
    ///
    /// Use it to look at the frame a window would present for this pump
    /// rather than a frame rendered again afterwards: the KUI v2 A5 oracle
    /// compares the first frame after an input this way, and feeds every
    /// frame to a damage tracker.
    ///
    /// Returns `None` when the pump published nothing (a clean slot on the
    /// frame loop); the legacy pump always returns `Some`. When a slot
    /// published more than one frame, `inspect` sees the newest.
    pub fn pump_with<R>(&mut self, inspect: impl FnOnce(RecordedPrimitives<'_>) -> R) -> Option<R> {
        if matches!(self.core, Core::Legacy(_)) {
            return Some(self.legacy_frame(inspect).1);
        }
        if self.run_slot() {
            Some(inspect(recorded(self.captured())))
        } else {
            None
        }
    }

    /// V1's mirrored frame, for the legacy pump: drive the scheduler
    /// binding's frame loop so any active frame registrations (caret blink,
    /// `AnimationController`, spinner, …) fire, then rebuild, lay out and
    /// render.
    ///
    /// `ViewContainer::rebuild` runs on every pump, as production
    /// `FrameStep` calls it on every frame it produces: it reconciles only
    /// when something is dirty (registry marks from an external
    /// `Observable::set`, a full-tree request), and on a clean frame it still
    /// does the per-frame work a window does (the theme-controller sync, the
    /// long-press deadline, the overlay sync, pending paint-only marks). So
    /// a request that marks nothing dirty (a theme controller's `set_mode`)
    /// is applied in the frame it asked for, as in a window.
    ///
    /// Mirrors production `FrameStep::run` (`kui::app::frame_step`):
    /// `set_animation_time` + `binding.fire(&info, &activity)` open the frame,
    /// and rebuild + layout + render run inside it. The harness pumps
    /// explicitly, so it needs no host re-arm after the frame.
    ///
    /// Rendering is included so tests observe the same retained-paint work
    /// and post-layout removal lifecycle as a production frame. Animation
    /// completion itself is push-driven by controller ticks.
    fn legacy_frame<R>(
        &mut self,
        inspect: impl FnOnce(RecordedPrimitives<'_>) -> R,
    ) -> (PumpTiming, R) {
        let Core::Legacy(core) = &mut self.core else {
            unreachable!("legacy_frame is the legacy pump's");
        };
        // Enter the tokio runtime so any spawn from an element lifecycle
        // callback (mount/unmount/animation tick) finds an ambient
        // context. Mirrors production, where the scheduler frame loop is
        // already inside the runtime.
        let _runtime_guard = self.runtime.runtime.enter();
        let now = core.fake_clock.now();
        core.container.set_animation_time(now);
        let scheduler = Arc::clone(core.container.scheduler());
        // The binding no longer holds a period (KUI v2 V1): the headless
        // harness keeps the 60 Hz slot it has always used.
        let period = HARNESS_FRAME_PERIOD;
        let info = FrameInfo {
            slot: SlotIndex(core.frame_slot),
            begin: now,
            now,
            target: now + period,
            deadline: now + period,
            period,
            native_period: period,
            kind: FrameKind::Animation,
        };
        core.frame_slot = core.frame_slot.wrapping_add(1);
        self.frames_rendered += 1;
        // The binding marks every fired target on the container's registry.
        let fired = scheduler.fire(&info, &self.activity);
        self.last_fired_lanes = fired.lanes;
        scheduler.recycle(fired);
        let rebuild_start = Instant::now();
        // Every frame, as production `FrameStep::rebuild_and_layout` does:
        // `rebuild` decides itself whether there is anything to reconcile.
        feed_observers(&self.dirty_observers, &core.container.dirty_registry());
        let tree_or_overlay_changed = core.container.rebuild();
        let rebuild = rebuild_start.elapsed();
        // Always run layout — `ViewContainer::layout` is the only path
        // that prunes completed exit transitions, and it short-circuits
        // internally when nothing actually needs a re-measure. Production
        // `FrameStep::run` already calls `layout()` every
        // frame for the same reason.
        let layout_start = Instant::now();
        core.container.layout();
        let layout = layout_start.elapsed();
        let _ = core
            .container
            .accessibility_update(tree_or_overlay_changed, kui::frame::WorkBudget::unbounded());
        // Render too so paint-only invalidations and retained primitive
        // updates are exercised before the frame is closed, matching the
        // production phase order.
        let render_start = Instant::now();
        let recorded = core.container.render_recorded();
        let render = render_start.elapsed();
        let inspected = inspect(recorded);
        (
            PumpTiming {
                rebuild,
                layout,
                render,
            },
            inspected,
        )
    }

    /// Run one native slot on the frame loop; whether it published a frame.
    /// The loop moves tokio's paused clock with its own, so a timer due by
    /// an instant has run before the loop iterates there.
    fn run_slot(&mut self) -> bool {
        let Core::Frame(frame_loop) = &mut self.core else {
            unreachable!("run_slot is the frame loop's");
        };
        let runtime = &self.runtime.runtime;
        let before = frame_loop.published();
        frame_loop.clear_produced();
        frame_loop.pump(|dt| advance_tokio(runtime, dt));
        self.last_fired_lanes = frame_loop.take_fired();
        frame_loop.published() > before
    }

    /// What `pump_until_idle` waits for.
    fn pending(&self) -> Pending {
        let container = self.container();
        Pending {
            needs_rebuild: container.needs_rebuild(),
            needs_layout: container.needs_layout(),
            registry_dirty: container.dirty_registry().has_dirty(),
            finite: container.scheduler().registration_stats().finite > 0,
            staged: match &self.core {
                Core::Legacy(_) => false,
                Core::Frame(frame_loop) => frame_loop.has_staged_work(),
            },
        }
    }

    /// Whether nothing is left for a frame to do: no rebuild, layout, dirty
    /// mark or finite registration pending and, on the frame loop, nothing
    /// staged on the frame step or requested on the binding. Endless,
    /// Ambient, waiting and paused registrations do not count.
    /// [`Self::pump_until_idle`] pumps until this holds.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        !self.pending().any()
    }

    /// The newest frame the frame loop captured.
    ///
    /// # Panics
    ///
    /// On the legacy pump, or before the first frame.
    fn captured(&self) -> &FrameSnapshot {
        match &self.core {
            Core::Frame(frame_loop) => frame_loop
                .frame()
                .expect("kui-test: no frame captured yet; pump the harness first"),
            Core::Legacy(_) => unreachable!("the legacy pump captures no frame"),
        }
    }

    /// Pump until nothing is left for a frame to do, or a guard trips.
    ///
    /// Stops when there is no rebuild, layout, dirty mark or finite
    /// registration (an animation, momentum) pending and, on the frame
    /// loop, nothing staged on the frame step or requested on the binding.
    /// Endless, Ambient, waiting and paused registrations never block it.
    ///
    /// While the harness reports an occluded window ([`Self::set_activity`])
    /// it returns at once: a window draws nothing then, and its pending work
    /// waits for it to show.
    ///
    /// # Panics
    ///
    /// After 256 iterations (a rebuild feedback loop in the view under
    /// test), and, on the frame loop, when work is pending but two slots in
    /// a row published nothing: nothing asked the window for a frame, so a
    /// window would never draw that work (STATE-13's class of bug).
    pub fn pump_until_idle(&mut self) {
        const MAX_ITERATIONS: u32 = 256;
        if matches!(self.core, Core::Legacy(_)) {
            self.legacy_pump_until_idle();
            return;
        }
        if self.activity.occluded {
            // An occluded window draws nothing: its pending work waits for
            // the window to show (`FrameScheduler::step` answers `Idle`).
            return;
        }
        let mut iterations = 0_u32;
        let mut silent = 0_u32;
        loop {
            let pending = self.pending();
            if !pending.any() {
                break;
            }
            silent = if self.run_slot() { 0 } else { silent + 1 };
            iterations += 1;
            assert!(
                silent < 2,
                "kui-test: pump_until_idle: pending work asked for no frame in two slots (a \
                 window would never draw it): {pending:?}. Ask for the frame \
                 (Harness::request_frame), or fix the code that left the work without one."
            );
            if iterations >= MAX_ITERATIONS {
                let stats = self.registration_stats();
                panic!(
                    "kui-test: pump_until_idle did not converge after {MAX_ITERATIONS} iterations; \
                     last predicates: {pending:?} registrations={stats:?}"
                );
            }
        }
    }

    /// V1's settle loop, for the legacy pump: 16 ms of fake time and one
    /// pump per iteration.
    ///
    /// Continues while rebuilds, layout, dirty marks or a finite
    /// registration (an animation, momentum) are pending. Endless,
    /// Ambient, waiting and paused registrations never block settling.
    ///
    /// Iteration is capped at 256 as a defensive guard against a real
    /// rebuild feedback loop in the view under test.
    fn legacy_pump_until_idle(&mut self) {
        const FRAME_TICK: Duration = Duration::from_millis(16);
        const MAX_ITERATIONS: u32 = 256;
        let mut iterations = 0_u32;
        loop {
            let registry_dirty = self.container().dirty_registry().has_dirty();
            let needs_rebuild = self.container().needs_rebuild();
            let needs_layout = self.container().needs_layout();
            let finite = self.container().scheduler().registration_stats().finite > 0;
            let needs_work = needs_rebuild || needs_layout || registry_dirty || finite;
            if !needs_work {
                break;
            }
            self.advance_time(FRAME_TICK);
            self.pump();
            iterations += 1;
            if iterations >= MAX_ITERATIONS {
                let stats = self.container().scheduler().registration_stats();
                panic!(
                    "kui-test: pump_until_idle did not converge after {MAX_ITERATIONS} iterations; \
                     last predicates: needs_rebuild={needs_rebuild} needs_layout={needs_layout} \
                     registry_dirty={registry_dirty} finite_registrations={finite} \
                     registrations={stats:?}"
                );
            }
        }
    }

    /// Pump exactly `n` frames, each one native slot on the frame loop
    /// (8.333 ms at 120 Hz, so `pump_n(6)` covers 50 ms), or 16 ms of fake
    /// time and one pump on the legacy pump. Does not check for
    /// quiescence — tests use this when [`Self::pump_until_idle`] is
    /// inappropriate because the view-under-test is genuinely
    /// non-quiescent (a live data feed that fires periodic ticks, a
    /// continuous animation deliberately kept running, an
    /// indeterminate spinner). After the call returns, the harness is
    /// ready for assertions on whatever state has accumulated through
    /// `n` frames.
    ///
    /// Pick `n` to comfortably exceed whatever async work the test
    /// needs to land. For a chart widget that needs to surface its
    /// first `Seed`, a single pump is typically enough; for a fade-in
    /// that should be visible mid-animation, ~12 slots at 120 Hz give
    /// 100 ms of animation progression.
    pub fn pump_n(&mut self, n: u32) {
        const FRAME_TICK: Duration = Duration::from_millis(16);
        for _ in 0..n {
            if matches!(self.core, Core::Legacy(_)) {
                self.advance_time(FRAME_TICK);
            }
            self.pump();
        }
    }

    /// The newest frame's primitive list: the captured frame on the frame
    /// loop (pump first; a clean slot keeps the last one), or a fresh
    /// recording of the container on the legacy pump.
    ///
    /// # Panics
    ///
    /// On the frame loop, before the first frame.
    pub fn render(&mut self) -> Vec<kui::render::Primitive> {
        if let Core::Legacy(core) = &mut self.core {
            self.frames_rendered += 1;
            return core.container.render().to_vec();
        }
        self.captured().primitives.clone()
    }

    /// Owned copies of the newest frame's primitive stream, its
    /// per-primitive `PrimitiveId`s, and its `BoundarySlice` annotations:
    /// the captured frame on the frame loop (pump first; a clean slot
    /// keeps the last one), or a fresh recording of the container on the
    /// legacy pump.
    ///
    /// Useful for tests that need to feed the recorded output into a
    /// `PrimitiveDamageTracker` (via
    /// `RecordedPrimitives::with_boundaries(&prims, &ids, &slices)`)
    /// to exercise the production `diff_segmented` code path — the
    /// borrowed `render_recorded()` API alone can't outlive the next
    /// `pump`/`render`, which makes A-then-B frame comparisons awkward.
    ///
    /// # Panics
    ///
    /// On the frame loop, before the first frame.
    pub fn render_owned_recording(
        &mut self,
    ) -> (
        Vec<kui::render::Primitive>,
        Vec<kui::render::PrimitiveId>,
        Vec<kui::render::BoundarySlice>,
    ) {
        if let Core::Legacy(core) = &mut self.core {
            self.frames_rendered += 1;
            let recorded = core.container.render_recorded();
            return (
                recorded.primitives().to_vec(),
                recorded.ids().to_vec(),
                recorded.boundary_slices().to_vec(),
            );
        }
        let frame = self.captured();
        (
            frame.primitives.clone(),
            frame.primitive_ids.clone(),
            frame.boundary_slices.clone(),
        )
    }

    /// The newest frame wrapped in a
    /// [`PrimitiveSnapshot`](crate::snapshot::PrimitiveSnapshot) for assertions
    /// on its primitive list: the captured frame on the frame loop (pump
    /// first; a clean slot keeps the last one), or a fresh recording of the
    /// container on the legacy pump.
    ///
    /// Equivalent to `PrimitiveSnapshot::new(self.render())` — provided
    /// because almost every test that calls `render` immediately wraps
    /// it, and the snapshot's flattening accessors are the usual
    /// vocabulary for primitive-list assertions.
    ///
    /// # Panics
    ///
    /// On the frame loop, before the first frame.
    pub fn snapshot(&mut self) -> crate::snapshot::PrimitiveSnapshot {
        crate::snapshot::PrimitiveSnapshot::new(self.render())
    }

    /// Hand the newest captured frame to `inspect` without pumping: the
    /// primitives, ids, boundary slices and layer tree the render thread
    /// would get.
    ///
    /// # Panics
    ///
    /// On the legacy pump (it captures nothing; use [`Self::pump_with`]),
    /// or before the first frame.
    pub fn inspect_frame<R>(&self, inspect: impl FnOnce(RecordedPrimitives<'_>) -> R) -> R {
        assert!(
            matches!(self.core, Core::Frame(_)),
            "kui-test: inspect_frame reads the frame loop's captured frame; this harness \
             was built with legacy_pump()"
        );
        inspect(recorded(self.captured()))
    }

    /// Register a user WGSL shader against the harness's pixel renderer.
    /// Returns the [`kui::render::ShaderId`] usable in `Primitive::Shader`.
    ///
    /// Must be called before the first `Self::render_to_image` (feature
    /// `pixels`) — the pixel renderer compiles a pipeline per registered
    /// shader on first use; later registrations are silently ignored.
    pub fn register_shader(
        &mut self,
        name: &'static str,
        source: kui::render::ShaderSource,
        schema: kui::render::ShaderSchema,
    ) -> kui::render::ShaderId {
        self.shader_registry.register(name, source, schema)
    }

    /// Render the current frame to an off-screen wgpu texture (using
    /// the software fallback adapter) and return the result as an
    /// [`image::RgbaImage`]. The current frame is the newest captured one
    /// on the frame loop (pump first), or a fresh recording of the
    /// container on the legacy pump.
    ///
    /// Lazily initializes a [`crate::pixels::PixelRenderer`] on first
    /// call. The pixel target is sized at
    /// `harness_size × scale_factor` physical pixels.
    ///
    /// Only available with the `pixels` feature.
    ///
    /// # Panics
    ///
    /// On the frame loop, before the first frame.
    #[cfg(feature = "pixels")]
    pub fn render_to_image(&mut self) -> image::RgbaImage {
        let (image, _) = self.render_to_image_with_timing();
        image
    }

    /// Variant of [`Self::render_to_image`] that also returns a
    /// [`crate::pixels::RenderTiming`] split between `gpu_submit`
    /// (CPU-side wgpu queue work) and `readback` (GPU wait + staging
    /// memcpy). Used by `kui-perf-harness` to separate production-
    /// relevant render cost from offscreen-harness readback overhead.
    ///
    /// Only available with the `pixels` feature.
    #[cfg(feature = "pixels")]
    pub fn render_to_image_with_timing(
        &mut self,
    ) -> (image::RgbaImage, crate::pixels::RenderTiming) {
        let scale = self.scale_factor;
        // Capture `RecordedPrimitives` so we can thread both the
        // primitive stream AND the boundary-slice annotations through
        // to the pixel renderer. Without slices, the renderer's
        // boundary cache + raster snapshot paths never engage (the
        // tessellation dispatch's `boundary_slices.is_empty()` fast
        // path always wins). Both ADR-002 (B5 raster cache GPU path)
        // and ADR-003 Phase 4 (translate-only snapshot reuse) depend
        // on these annotations.
        let (logical, primitives, boundary_slices) = match &mut self.core {
            Core::Legacy(core) => {
                self.frames_rendered += 1;
                let logical = core.container.size();
                let recorded = core.container.render_recorded();
                (
                    logical,
                    recorded.primitives().to_vec(),
                    recorded.boundary_slices().to_vec(),
                )
            }
            Core::Frame(frame_loop) => {
                let frame = frame_loop
                    .frame()
                    .expect("kui-test: no frame captured yet; pump the harness first");
                (
                    frame.viewport,
                    frame.primitives.clone(),
                    frame.boundary_slices.clone(),
                )
            }
        };
        let registry = &self.shader_registry;
        // Reuse the bundled deterministic `TextSystem` (from
        // `deterministic_font()`) so rasterized glyphs match the metrics
        // layout measured against, rather than the renderer's default
        // system fonts. `None` keeps the original system-font behaviour.
        let deterministic = self.deterministic_text_system.as_ref();
        let renderer = self
            .pixel_renderer
            .get_or_insert_with(|| match deterministic {
                Some(text_system) => {
                    crate::pixels::PixelRenderer::with_shader_registry_and_text_system(
                        registry,
                        Arc::clone(text_system),
                    )
                }
                None => crate::pixels::PixelRenderer::with_shader_registry(registry),
            });
        renderer.render_to_image_with_timing(&primitives, &boundary_slices, logical, scale)
    }

    /// Dispatch a fully-constructed input event. Most tests should prefer
    /// the higher-level helpers in `crate::input` (e.g., `click_at`,
    /// `type_text`). After dispatch the harness automatically pumps until
    /// idle so the next assertion observes the post-event state.
    ///
    /// On the frame loop each event takes the window task's `Input` path
    /// (`HeadlessLoop::input` and its peers): the scheduler sees
    /// `SchedulerEvent::Input`, and an outcome that needs a frame becomes
    /// consumed input on the frame step.
    pub fn dispatch(&mut self, event: InputEvent) -> EventOutcome {
        let outcome = self.dispatch_unpumped(event);
        self.pump_until_idle();
        outcome
    }

    /// Dispatch an input event and run no frame: the caller drives every
    /// frame itself (with [`Self::pump`] or [`Self::pump_with`]), so it sees
    /// each frame the event causes. The KUI v2 A5 oracle uses this to feed
    /// every rendered frame to its damage check.
    pub fn dispatch_unpumped(&mut self, event: InputEvent) -> EventOutcome {
        match &mut self.core {
            Core::Legacy(core) => {
                // Enter the tokio runtime around input dispatch in case the
                // synthetic event drives a rebuild → unmount path that
                // spawns cleanup tasks.
                let _runtime_guard = self.runtime.runtime.enter();
                core.container.handle_input_outcome(event)
            }
            Core::Frame(frame_loop) => frame_loop.input(event),
        }
    }

    /// Pointer-signal (wheel / precision-scroll) counterpart to
    /// [`Self::dispatch_unpumped`]: dispatch and run no frame.
    pub fn dispatch_pointer_signal_unpumped(&mut self, event: PointerSignalEvent) -> EventOutcome {
        match &mut self.core {
            Core::Legacy(core) => {
                let _runtime_guard = self.runtime.runtime.enter();
                core.container.handle_pointer_signal_input(event)
            }
            Core::Frame(frame_loop) => frame_loop.pointer_signal(event),
        }
    }

    /// Wheel-sequence counterpart to [`Self::dispatch_unpumped`]: dispatch one
    /// host-classified direct or momentum phase and run no frame.
    pub fn dispatch_wheel_sequence_unpumped(&mut self, event: WheelSequenceEvent) -> EventOutcome {
        match &mut self.core {
            Core::Legacy(core) => {
                let _runtime_guard = self.runtime.runtime.enter();
                core.container.handle_wheel_sequence_input(event)
            }
            Core::Frame(frame_loop) => frame_loop.wheel_sequence(event),
        }
    }

    /// Pointer-gesture counterpart to [`Self::dispatch_unpumped`].
    fn dispatch_pointer_gesture_unpumped(&mut self, event: PointerGestureEvent) -> EventOutcome {
        match &mut self.core {
            Core::Legacy(core) => {
                let _runtime_guard = self.runtime.runtime.enter();
                core.container.handle_pointer_gesture_input(event)
            }
            Core::Frame(frame_loop) => frame_loop.pointer_gesture(event),
        }
    }

    /// Frames published so far on the frame loop (a clean slot publishes
    /// none). On the legacy pump, frames rendered: one per pump, whichever
    /// method ran it ([`Self::pump`], [`Self::pump_with`], or the pumps
    /// inside [`Self::pump_until_idle`] and the dispatching helpers), plus
    /// one per render of the current frame outside a pump ([`Self::render`],
    /// [`Self::snapshot`], [`Self::render_owned_recording`] and the pixel
    /// renders), each of which records the frame again through the
    /// container. A test that drives every frame itself can compare it with
    /// its own count to prove no helper rendered a frame behind its back.
    #[must_use]
    pub fn frames_rendered(&self) -> u64 {
        match &self.core {
            Core::Legacy(_) => self.frames_rendered,
            Core::Frame(frame_loop) => frame_loop.published(),
        }
    }

    /// Dispatch an input event and run exactly ONE frame, instead of
    /// pumping until idle. Required for views fed by a perpetually-busy
    /// source (a live tick stream, an indeterminate spinner) where
    /// `pump_until_idle` would never converge. The caller drives
    /// subsequent frames explicitly via [`Self::pump`].
    pub fn dispatch_settle_once(&mut self, event: InputEvent) -> EventOutcome {
        let outcome = self.dispatch_unpumped(event);
        self.pump();
        outcome
    }

    /// Pointer-signal (wheel / precision-scroll) counterpart to
    /// [`Self::dispatch_settle_once`]: dispatch then run exactly one
    /// frame. For views backed by a perpetually-busy source.
    pub fn dispatch_pointer_signal_settle_once(
        &mut self,
        event: PointerSignalEvent,
    ) -> EventOutcome {
        let outcome = self.dispatch_pointer_signal_unpumped(event);
        self.pump();
        outcome
    }

    /// Pointer-gesture counterpart to [`Self::dispatch_settle_once`]:
    /// dispatch then run exactly one frame without pumping a stateful gesture
    /// or its momentum to completion.
    pub fn dispatch_pointer_gesture_settle_once(
        &mut self,
        event: PointerGestureEvent,
    ) -> EventOutcome {
        let outcome = self.dispatch_pointer_gesture_unpumped(event);
        self.pump();
        outcome
    }

    /// Wheel-sequence counterpart to [`Self::dispatch_settle_once`]:
    /// dispatch one host-classified direct or momentum phase, then run exactly
    /// one frame without pumping the sequence to completion.
    pub fn dispatch_wheel_sequence_settle_once(
        &mut self,
        event: WheelSequenceEvent,
    ) -> EventOutcome {
        let outcome = self.dispatch_wheel_sequence_unpumped(event);
        self.pump();
        outcome
    }

    /// Dispatch a fully-constructed pointer-signal event (wheel or
    /// precision-scroll sample).
    /// Most tests should prefer the higher-level helpers in `crate::input`
    /// (e.g., `scroll`). After dispatch the harness automatically pumps
    /// until idle so the next assertion observes the post-event state.
    pub fn dispatch_pointer_signal(&mut self, event: PointerSignalEvent) -> EventOutcome {
        let outcome = self.dispatch_pointer_signal_unpumped(event);
        self.pump_until_idle();
        outcome
    }

    /// Dispatch a fully-constructed pointer-gesture event (trackpad
    /// pan/zoom lifecycle). Most tests should prefer the higher-level
    /// helpers in `crate::input` (`pan_zoom_start`, `pan_zoom_update`,
    /// `pan_zoom_end`). After dispatch the harness automatically pumps
    /// until idle so the next assertion observes the post-event state.
    pub fn dispatch_pointer_gesture(&mut self, event: PointerGestureEvent) -> EventOutcome {
        let outcome = self.dispatch_pointer_gesture_unpumped(event);
        self.pump_until_idle();
        outcome
    }

    /// `ElementId` of the currently focused element, if any.
    pub fn focused(&self) -> Option<ElementId> {
        self.container().focused_element().map(|f| f.element_id)
    }

    /// Number of times the container's `rebuild_spatial_index`
    /// actually rebuilt the indices (cache misses only). Phase 1.2
    /// of the allocation-reduction plan introduced a cache keyed on
    /// `Reconciler::tree_version` + a layout-bounds dirtiness flag;
    /// quiet pump frames should leave this counter flat.
    ///
    /// Test-only: the underlying field on `ViewContainer` is
    /// `#[cfg]`-gated to `test`/`test-introspection` builds.
    #[must_use]
    pub fn spatial_index_rebuild_invocations(&self) -> u64 {
        self.container().spatial_index_rebuild_invocations()
    }

    /// Number of times the container's `rebuild_spatial_index` actually
    /// re-loaded the R-trees via `bulk_load` (a cache miss whose
    /// collected entries differed from the trees' current contents).
    /// A layout-every-frame view whose interactive element bounds are
    /// stationary should leave this flat even while
    /// [`Self::spatial_index_rebuild_invocations`] advances.
    ///
    /// Test-only: the underlying field on `ViewContainer` is
    /// `#[cfg]`-gated to `test`/`test-introspection` builds.
    #[must_use]
    pub fn spatial_index_bulk_rebuilds(&self) -> u64 {
        self.container().spatial_index_bulk_rebuilds()
    }

    /// Number of times the reconciler's dirty-path index actually
    /// re-collected its `ElementId -> child path` entries map (cache
    /// misses only). Phase 1.3 of the allocation-reduction plan
    /// introduced a cache keyed on `Reconciler::tree_version`; quiet
    /// pump frames where the tree topology has not changed should
    /// leave this counter flat.
    ///
    /// Test-only: the underlying field on `DirtyPathIndex` is
    /// `#[cfg]`-gated to `test`/`test-introspection` builds.
    #[must_use]
    pub fn dirty_path_rebuild_invocations(&self) -> u64 {
        self.container()
            .reconciler()
            .dirty_path_rebuild_invocations()
    }

    /// Total tree nodes visited by paint-only marking (audit I2): the
    /// dirty-path index navigation plus any missed-id fallback walks.
    /// One paint mark on a warmed tree must move this by O(depth), not
    /// O(tree).
    ///
    /// Test-only: the underlying counter is `#[cfg]`-gated like
    /// [`Self::dirty_path_rebuild_invocations`].
    #[must_use]
    pub fn paint_mark_visits(&self) -> u64 {
        self.container().reconciler().paint_mark_visits()
    }

    /// Total tree nodes visited by the post-render paint-flag clear
    /// (audit I2): pure paint ticks take the aggregate-gated scoped
    /// walk (small deltas); frames that dispatched events, recomposed,
    /// or ran layout pay the full walk (O(tree) deltas).
    ///
    /// Test-only: the underlying counter is `#[cfg]`-gated like
    /// [`Self::dirty_path_rebuild_invocations`].
    #[must_use]
    pub fn paint_clear_visits(&self) -> u64 {
        self.container().reconciler().paint_clear_visits()
    }

    /// Read the reconciler's current *topology* version. Advances on
    /// any structural mutation (initial mount, child insert/remove,
    /// type-mismatch replace, prune, clear); stays pinned across
    /// content-only rebuilds. See ADR-021.
    ///
    /// Used by `tree_version_strict_topology_only.rs` to assert that
    /// per-tick content rewrites leave the topology-keyed caches hot.
    #[must_use]
    pub fn structural_version(&self) -> u64 {
        self.container().reconciler().structural_version()
    }

    /// Read the reconciler's current *content* version. Advances on
    /// any non-`NoChange` rebuild outcome — strictly looser than
    /// [`Self::structural_version`]. See ADR-021.
    #[must_use]
    pub fn content_version(&self) -> u64 {
        self.container().reconciler().content_version()
    }

    /// Number of layout passes that discarded the incremental owner cache and
    /// re-measured the whole element tree. Content-only widget rebuilds should
    /// leave this counter pinned; structural mutations intentionally advance it.
    #[must_use]
    pub fn full_relayout_passes(&self) -> u64 {
        self.container().full_relayout_passes()
    }

    /// Paint-flag clears that took the whole-tree walk only because a
    /// handler marked its own paint flags since the last clear (see
    /// `ViewContainer::paint_clear_overrides`).
    #[must_use]
    pub fn paint_clear_overrides(&self) -> u64 {
        self.container().paint_clear_overrides()
    }

    /// Read-only access to the underlying dirty registry. Useful for
    /// building a [`crate::DirtyObserver`] over the same registry.
    pub fn dirty_registry(&self) -> Arc<DirtyRegistry> {
        self.container().dirty_registry()
    }

    /// Whether `id` is rebuild-dirty, without consuming the mark.
    #[must_use]
    pub fn is_rebuild_dirty(&self, id: ElementId) -> bool {
        self.container().dirty_registry().is_dirty(id)
    }

    /// Whether `id` is paint-only dirty, without consuming the mark.
    #[must_use]
    pub fn is_paint_dirty(&self, id: ElementId) -> bool {
        self.container().dirty_registry().is_paint_only(id)
    }

    /// Whether `id` has attributed layout work, without consuming it.
    #[must_use]
    pub fn is_layout_changed(&self, id: ElementId) -> bool {
        self.container().dirty_registry().is_layout_changed(id)
    }

    /// Whether `id` has semantic-only work, without consuming it.
    #[must_use]
    pub fn is_accessibility_dirty(&self, id: ElementId) -> bool {
        self.container()
            .dirty_registry()
            .is_accessibility_changed(id)
    }

    /// Whether the container or any dirty-registry lane has pending work.
    #[must_use]
    pub fn has_any_pending_dirty_work(&self) -> bool {
        let registry = self.container().dirty_registry();
        self.container().needs_rebuild()
            || self.container().needs_layout()
            || registry.has_dirty()
            || registry.has_layout_changed()
    }

    /// Open a new [`DirtyObserver`] that accumulates element ids marked
    /// dirty from this call onward, regardless of intervening
    /// drain-during-rebuild passes.
    ///
    /// Implementation note: the harness snapshots the dirty registry
    /// just before each `rebuild` and unions the snapshot into every
    /// live observer's buffer. Observers are kept by [`Weak`] reference,
    /// so they disappear from the dispatch list at the next pump after
    /// the test drops them — no explicit cleanup needed.
    pub fn observe_dirty(&mut self) -> DirtyObserver {
        let buf = Arc::new(Mutex::new(FxHashSet::default()));
        self.dirty_observers
            .lock()
            .expect("DirtyObserver list mutex poisoned")
            .push(Arc::downgrade(&buf));
        DirtyObserver { accumulated: buf }
    }

    /// Snapshot every per-element dispatch recorded by the harness's
    /// [`kui::view_host::DispatchObserver`] hook since the last call to
    /// [`Self::clear_dispatch_log`] (or since the harness was built).
    ///
    /// Each [`DispatchRecord`] reports which element received which
    /// event through which channel — `Event`, `PointerSignal`,
    /// `Capture`, `Bubble`, or `Gesture`. Tests assert routing
    /// invariants by reading this log directly or via
    /// [`Self::assert_received`].
    ///
    /// The snapshot is a clone of the current buffer; callers can keep
    /// it across subsequent dispatches without holding the recorder
    /// lock.
    #[must_use]
    pub fn dispatch_log(&self) -> Vec<DispatchRecord> {
        self.dispatch_recorder
            .lock()
            .expect("DispatchRecorder mutex poisoned")
            .records
            .clone()
    }

    /// The cursor style the container currently has resolved for the
    /// pointer position. Mirrors what the host would push to the OS via
    /// `window.set_cursor`. Useful for asserting that a stationary
    /// pointer's cursor stays stable across rebuild/animation frames
    /// (cursor-flicker regressions).
    #[must_use]
    pub fn current_cursor(&self) -> CursorStyle {
        self.container().interaction_state().current_cursor()
    }

    /// The element id the container currently considers hovered, if any.
    /// Mirrors `HoverTracker`'s active target. Pairs with
    /// [`Self::current_cursor`] for hover-stability assertions.
    #[must_use]
    pub fn hovered(&self) -> Option<ElementId> {
        self.container().interaction_state().hovered()
    }

    /// Drop every record accumulated by the dispatch-channel observer.
    ///
    /// Useful when a test sequence performs setup input (e.g.
    /// scrolling the view into place) and then wants to assert only on
    /// the routing of a subsequent dispatch.
    pub fn clear_dispatch_log(&mut self) {
        self.dispatch_recorder
            .lock()
            .expect("DispatchRecorder mutex poisoned")
            .records
            .clear();
    }

    /// Assert that `element_id` received at least one dispatch through
    /// `channel` since the last [`Self::clear_dispatch_log`].
    ///
    /// # Panics
    ///
    /// Panics with a diagnostic dump of the recorded dispatch log when
    /// the assertion fails. The dump includes the element id, channel,
    /// and event-kind discriminant for every recorded entry so failures
    /// pinpoint *which* channel the event actually reached the element
    /// through (or whether it reached the element at all).
    pub fn assert_received(&self, element_id: ElementId, channel: DispatchChannel) {
        let records = self.dispatch_log();
        let hit = records
            .iter()
            .any(|r| r.element_id == element_id && r.channel == channel);
        assert!(
            hit,
            "kui-test: expected element {element_id:?} to receive a dispatch on \
             {channel:?}, but no matching record exists.\nDispatch log:\n{records:#?}",
        );
    }

    /// Assert that `element_id` did NOT receive any dispatch through
    /// `channel` since the last [`Self::clear_dispatch_log`].
    ///
    /// Use to verify channel-leak invariants: a wheel signal must NOT
    /// reach a click handler's `on_event`, a key event must NOT reach
    /// an unfocused widget, etc.
    pub fn assert_not_received(&self, element_id: ElementId, channel: DispatchChannel) {
        let records = self.dispatch_log();
        let leaked: Vec<&DispatchRecord> = records
            .iter()
            .filter(|r| r.element_id == element_id && r.channel == channel)
            .collect();
        assert!(
            leaked.is_empty(),
            "kui-test: expected element {element_id:?} to receive NO dispatch on \
             {channel:?}, but {} leaked through:\n{leaked:#?}",
            leaked.len(),
        );
    }

    /// Read-only access to the container's environment (theme, registered
    /// services, viewport metrics, etc.).
    pub fn environment(&self) -> &Environment {
        self.container().environment()
    }

    /// Access to the container's scheduler binding. Tests read
    /// `registration_stats()` and `next_wake()` here.
    pub fn scheduler(&self) -> &std::sync::Arc<kui::scheduler::SchedulerBinding> {
        self.container().scheduler()
    }

    /// The window's frame registrations, grouped by what they do next.
    pub fn registration_stats(&self) -> RegistrationStats {
        self.container().scheduler().registration_stats()
    }

    /// The union of the lanes the most recent pump's frames fired; empty
    /// after a pump that fired nothing (a clean slot on the frame loop).
    pub fn last_fired_lanes(&self) -> FrameDemand {
        self.last_fired_lanes
    }

    /// Report `activity` to the frame policy from the next pump on. For
    /// example, `ActivityState { key: false, ..FOREGROUND }` pauses Ambient
    /// registrations, as a background window does.
    ///
    /// On the frame loop it is the window task's activity change: a change
    /// asks for one frame, and an occluded window produces none.
    pub fn set_activity(&mut self, activity: ActivityState) {
        self.activity = activity;
        if let Core::Frame(frame_loop) = &mut self.core {
            frame_loop.set_activity(activity);
        }
    }

    /// Advance the virtual animation clock by `dt` and propagate the new
    /// time into the container. Subsequent `pump` calls will see the new
    /// time. Equivalent to one or more frames of nominal time passing.
    ///
    /// Also advances tokio's paused clock by the same amount so any
    /// `tokio::time::sleep` futures spawned by production code (tooltip
    /// hover delay, scrollbar idle fade, caret-blink wake schedule) wake
    /// at the right virtual time. `tokio::time::advance` returns only
    /// after every newly-ready task has been polled to its next park
    /// point, so the side effects of those sleeps (atomic stores,
    /// `request_frame` wakes) are observable to the next `pump`.
    ///
    /// On the frame loop it moves the loop clock and runs no frame: the next
    /// pump runs the new instant first, with every link tick it passed
    /// delivered there, and that frame sets the container's animation time
    /// from `FrameInfo::now`.
    pub fn advance_time(&mut self, dt: Duration) {
        match &mut self.core {
            Core::Legacy(core) => {
                core.fake_clock.advance(dt);
                let now = core.fake_clock.now();
                core.container.set_animation_time(now);
            }
            Core::Frame(frame_loop) => frame_loop.advance(dt),
        }
        advance_tokio(&self.runtime.runtime, dt);
    }

    /// Bounds of an element in window coordinates after the most recent
    /// layout pass, if available. Returns `None` for elements not present
    /// in the current frame.
    pub fn bounds_of(&self, id: ElementId) -> Option<Rect> {
        self.container().element_bounds(id)
    }

    /// Return the single root grid's retained cells sorted by `(row, col)`.
    ///
    /// Panics with the exact discovered count unless the tree contains one
    /// [`kui::composites::VirtualGridElement`].
    pub fn realized_grid_cells(&self) -> Vec<RealizedGridCell> {
        self.container()
            .realized_virtual_grid_cells()
            .into_iter()
            .map(|cell| RealizedGridCell {
                row: cell.row,
                col: cell.col,
                element_id: cell.element_id,
            })
            .collect()
    }

    /// Index the single root grid's retained cells by testing-only identity
    /// label. Duplicate labels are rejected so assertions cannot alias cells.
    pub fn realized_grid_cells_by_identity(&self) -> FxHashMap<String, RealizedGridCell> {
        let mut cells = FxHashMap::default();
        for cell in self.container().realized_virtual_grid_cells() {
            let snapshot = RealizedGridCell {
                row: cell.row,
                col: cell.col,
                element_id: cell.element_id,
            };
            assert!(
                cells
                    .insert(cell.identity_label.clone(), snapshot)
                    .is_none(),
                "duplicate VirtualGrid identity debug label {:?}",
                cell.identity_label,
            );
        }
        cells
    }

    /// Read one side-effect-free atomic diagnostics snapshot from the single
    /// root grid.
    pub fn virtual_grid_diagnostics(&self) -> GridDiagnosticsSnapshot {
        self.container().virtual_grid_diagnostics()
    }

    /// Move the single root grid to an exact anchored logical position without
    /// dirtying the declarative root factory.
    pub fn set_grid_position(&mut self, position: GridPosition) {
        self.container_mut().set_root_grid_position(position);
    }

    /// Build an [`accesskit::TreeUpdate`] for the current frame. Used by the
    /// query helpers and available to tests that need to inspect the raw
    /// accessibility tree.
    pub fn accessibility_tree(&self) -> accesskit::TreeUpdate {
        self.container().accessibility_tree_update()
    }

    /// Resolve a [`crate::Query`] over the current accessibility tree. The
    /// fluent builder accumulates filters (label, role, text, value), then
    /// terminates with `.first()`, `.all()`, `.one()`, or `.count()`.
    ///
    /// For simple lookups prefer the direct helpers
    /// [`Self::find_by_label`] / [`Self::find_by_role`] /
    /// [`Self::find_by_text`].
    pub fn query(&self) -> crate::query::Query<'_> {
        crate::query::Query::new(self)
    }

    /// Find the single element whose accessibility label equals `s`.
    ///
    /// # Panics
    ///
    /// Panics if zero or more than one element matches. Use
    /// [`Self::query`] for a non-asserting variant.
    pub fn find_by_label(&self, s: &str) -> crate::query::ElementHandle {
        self.query().with_label(s).one()
    }

    /// Find the single element whose accessibility role is `r`.
    ///
    /// # Panics
    ///
    /// Panics if zero or more than one element matches.
    pub fn find_by_role(
        &self,
        r: kui::accessibility::AccessibilityRole,
    ) -> crate::query::ElementHandle {
        self.query().with_role(r).one()
    }

    /// Find the single text-role element whose visible text equals `s`.
    /// Equivalent to a label match restricted to text/label nodes — use
    /// this when the assertion is "the user sees this string", versus
    /// `find_by_label` for "this element is announced as X".
    ///
    /// # Panics
    ///
    /// Panics if zero or more than one element matches.
    pub fn find_by_text(&self, s: &str) -> crate::query::ElementHandle {
        self.query().with_text(s).one()
    }

    /// Find the single element in the current tree wrapped with
    /// [`InteractionModifiers::key`](kui::component::InteractionModifiers::key)
    /// matching `key`.
    ///
    /// Walks the framework element tree directly — does not go through
    /// the accessibility tree — so this works for any keyed view,
    /// regardless of accessibility metadata.
    ///
    /// # Panics
    ///
    /// Panics with a diagnostic when no element with that key is found.
    pub fn find_by_key(&self, key: impl Into<kui::component::Key>) -> crate::query::ElementHandle {
        let key = key.into();
        let hash = key.hash_to_u64();
        match self.container().find_element_by_key_hash(hash) {
            Some((id, bounds)) => crate::query::ElementHandle {
                id: Some(id),
                role: kui::accessibility::AccessibilityRole::Generic,
                label: None,
                value: None,
                bounds: Some(bounds),
            },
            None => panic!(
                "kui-test: no element matched key {key:?} \
                 (hash 0x{hash:016x}). \
                 Make sure the view is wrapped with `.key(...)` and that \
                 the harness has been pumped to idle.",
            ),
        }
    }

    /// Non-asserting variant of [`Self::find_by_key`]. Returns `None`
    /// when no element with that key is in the current tree.
    pub fn try_find_by_key(
        &self,
        key: impl Into<kui::component::Key>,
    ) -> Option<crate::query::ElementHandle> {
        let key = key.into();
        let (id, bounds) = self
            .container()
            .find_element_by_key_hash(key.hash_to_u64())?;
        Some(crate::query::ElementHandle {
            id: Some(id),
            role: kui::accessibility::AccessibilityRole::Generic,
            label: None,
            value: None,
            bounds: Some(bounds),
        })
    }

    /// The next synthetic timestamp, for an event a test builds by hand: the
    /// loop clock's reading on the frame loop (a window stamps input at
    /// receipt), 16 ms after the last one on the legacy pump. The tick
    /// counts events on both, so two events stamped at one instant keep
    /// their order.
    #[must_use]
    pub fn next_timestamp(&mut self) -> EventTimestamp {
        match &self.core {
            Core::Legacy(_) => self.timestamps.next(),
            Core::Frame(frame_loop) => self.timestamps.next_at(frame_loop.now()),
        }
    }

    /// The window's container: queries and test hooks.
    #[must_use]
    pub fn container(&self) -> &ViewContainer {
        match &self.core {
            Core::Legacy(core) => &core.container,
            Core::Frame(frame_loop) => frame_loop.container(),
        }
    }

    /// Mutable access to the underlying container, used by input helpers
    /// and by tests that drive devtools or set container state directly.
    ///
    /// On the frame loop, a change made here that needs a frame must also
    /// ask for one ([`Self::request_frame`]), as app code must: the loop
    /// sees only what a window would see.
    pub fn container_mut(&mut self) -> &mut ViewContainer {
        match &mut self.core {
            Core::Legacy(core) => &mut core.container,
            Core::Frame(frame_loop) => frame_loop.container_mut(),
        }
    }

    /// The harness clock's reading: the loop clock on the frame loop, the
    /// fake animation clock on the legacy pump.
    #[must_use]
    pub fn now(&self) -> Instant {
        match &self.core {
            Core::Legacy(core) => core.fake_clock.now(),
            Core::Frame(frame_loop) => frame_loop.now(),
        }
    }

    /// Ask for a frame that does `lane`'s work, as app code does
    /// (`SchedulerBinding::request_frame`): content demand, which waits for
    /// L(k) of the next free slot.
    pub fn request_frame(&self, lane: Lane) {
        self.scheduler().request_frame(lane);
    }
}

#[cfg(test)]
mod phase_a_tests {
    use super::*;
    use kui::component::DirtyKind;
    use kui::component::primitives::RectView;

    #[test]
    fn dirty_inspection_is_exact_and_non_draining() {
        let mut harness = Harness::new(|| Box::new(RectView::new()));
        harness.pump();

        harness.dirty_registry().clear();
        let rebuild = ElementId::new();
        let paint = ElementId::new();
        let layout = ElementId::new();
        let accessibility = ElementId::new();
        let registry = harness.dirty_registry();
        registry.mark_dirty(rebuild);
        registry.mark_dirty_with_kind(paint, DirtyKind::Paint);
        registry.record_layout_changed(layout);
        registry.record_accessibility_changed(accessibility);

        assert!(harness.is_rebuild_dirty(rebuild));
        assert!(harness.is_paint_dirty(paint));
        assert!(harness.is_layout_changed(layout));
        assert!(harness.is_accessibility_dirty(accessibility));
        assert!(harness.has_any_pending_dirty_work());
        assert!(registry.is_dirty(rebuild), "inspection must not drain");
        assert!(registry.is_paint_only(paint), "inspection must not drain");
        assert!(
            registry.is_layout_changed(layout),
            "inspection must not drain"
        );
        assert!(
            registry.is_accessibility_changed(accessibility),
            "inspection must not drain",
        );
        let _ = harness.spatial_index_bulk_rebuilds();
    }

    #[test]
    fn accessibility_only_pump_converges_without_factory_layout_or_spatial_work() {
        let mut harness = Harness::new(|| Box::new(RectView::new()));
        harness.pump_until_idle();
        let layout_before = harness.full_relayout_passes();
        let spatial_before = harness.spatial_index_bulk_rebuilds();
        harness
            .dirty_registry()
            .record_accessibility_changed(ElementId::new());

        harness.pump_until_idle();

        assert!(!harness.has_any_pending_dirty_work());
        assert_eq!(harness.full_relayout_passes(), layout_before);
        assert_eq!(harness.spatial_index_bulk_rebuilds(), spatial_before);
    }
}

/// Minimum number of `yield_now` cycles run during harness shutdown,
/// regardless of whether tracked cleanup futures are pending. Gives
/// untracked tasks (bare `tokio::spawn` and `RuntimeContext::spawn`
/// from `on_unmount`) deterministic poll opportunities before drop.
const SHUTDOWN_BASELINE_YIELDS: usize = 64;

/// The frame period `pump_timed` stamps on each `FrameInfo` (60 Hz).
const HARNESS_FRAME_PERIOD: Duration = Duration::from_micros(16_667);

/// Hard cap on the harness shutdown drain. If tracked cleanup
/// futures registered via [`kui::lifecycle::RuntimeContext::spawn_detached_on_drop`]
/// have not all completed within this window, the drain emits a
/// `tracing::warn!` and returns — Drop must not panic. Tune up if your
/// app's cleanup needs more time.
const SHUTDOWN_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(200);

impl Drop for Harness {
    fn drop(&mut self) {
        // Force the unmount walk to run while the runtime is still alive
        // and entered. Without this, the natural drop order still drops
        // `container` before `runtime`, but the spawn-on-unmount tasks
        // queued during that drop have no chance to execute before the
        // runtime is torn down — they would be aborted on first poll.
        // A cloned handle: the guard must not borrow `self` while the
        // container is borrowed mutably below.
        let handle = self.runtime.runtime.handle().clone();
        let _runtime_guard = handle.enter();
        self.container_mut().clear_root();
        let counter = self.container().runtime_context().clone();
        let mut pending_after_drain = 0usize;
        self.runtime.runtime.block_on(async {
            // Baseline yields cover bare/`runtime.spawn` cleanup that
            // doesn't increment the cleanup-in-flight counter. The
            // harness uses a paused tokio clock, so plain
            // `tokio::time::sleep` would never wake — yield_now is the
            // only thing that makes progress.
            for _ in 0..SHUTDOWN_BASELINE_YIELDS {
                tokio::task::yield_now().await;
            }
            // Then drain tracked cleanup futures (e.g., those spawned
            // via `RuntimeContext::spawn_detached_on_drop`) until
            // quiescent or timed out.
            let start = std::time::Instant::now();
            while start.elapsed() < SHUTDOWN_DRAIN_TIMEOUT {
                if counter.in_flight_cleanup_count() == 0 {
                    return;
                }
                tokio::task::yield_now().await;
            }
            pending_after_drain = counter.in_flight_cleanup_count();
        });
        if pending_after_drain > 0 {
            tracing::warn!(
                pending = pending_after_drain,
                timeout_ms = SHUTDOWN_DRAIN_TIMEOUT.as_millis(),
                "Harness::drop drain exceeded timeout; some on_unmount cleanup futures \
                 did not complete. Increase SHUTDOWN_DRAIN_TIMEOUT in kui-test::harness \
                 if this is expected.",
            );
        }
    }
}

/// Pick the largest geometric overhang edge for a one-line message.
fn dominant_overhang(e: &LayoutOverflowEvent) -> (&'static str, f32) {
    let candidates = [
        ("→", e.overflow_right()),
        ("←", e.overflow_left()),
        ("↓", e.overflow_bottom()),
        ("↑", e.overflow_top()),
    ];
    candidates
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or(("→", 0.0))
}

#[cfg(test)]
mod assert_overflow_tests {
    use crate::Harness;
    use kui::AnyView;
    use kui::component::LayoutModifiers;
    use kui::component::layout::{HStack, VStack};
    use kui::component::primitives::RectView;
    use kui::style::Color;

    // A clean layout: small children inside a generous frame. No overflow.
    #[test]
    fn assert_no_layout_overflows_passes_on_clean_layout() {
        let mut h = Harness::builder().size(400.0, 400.0).build(|| {
            Box::new(VStack::new(vec![Box::new(
                RectView::filled(Color::rgb(10, 10, 10))
                    .frame_width(50.0)
                    .frame_height(50.0),
            ) as Box<dyn AnyView>]))
        });
        h.pump_until_idle();
        h.assert_no_layout_overflows(); // must not panic
    }

    #[test]
    #[should_panic(expected = "layout overflow")]
    fn assert_no_layout_overflows_panics_on_overflow() {
        // Three 300px children in a 596-wide window: the HStack clamps to 596
        // (Invariant 1) and the children spill -> geometric overflow events.
        let mut h = Harness::builder().size(596.0, 100.0).build(|| {
            Box::new(HStack::new(vec![
                Box::new(
                    RectView::filled(Color::rgb(1, 1, 1))
                        .frame_width(300.0)
                        .frame_height(40.0),
                ) as Box<dyn AnyView>,
                Box::new(
                    RectView::filled(Color::rgb(1, 1, 1))
                        .frame_width(300.0)
                        .frame_height(40.0),
                ) as Box<dyn AnyView>,
                Box::new(
                    RectView::filled(Color::rgb(1, 1, 1))
                        .frame_width(300.0)
                        .frame_height(40.0),
                ) as Box<dyn AnyView>,
            ]))
        });
        h.pump_until_idle();
        h.assert_no_layout_overflows();
    }
}
