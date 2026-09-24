//! Ticker primitive: a per-frame callback gated by a binding.
//!
//! A `Ticker` is the only animation primitive in KUI. Higher-level
//! abstractions — `AnimationController`, implicit animations, momentum
//! solvers — are layered on top.
//!
//! Lifecycle:
//! 1. A consumer obtains a [`TickerProvider`] (typically from `MountContext`).
//! 2. `provider.new_ticker(on_tick)` returns a [`TickerBuilder`] preloaded
//!    with safe defaults (`schedules_layout = true`, `min_interval = ZERO`,
//!    `is_continuous = false`).
//! 3. Optional builder calls override individual axes:
//!    [`TickerBuilder::schedules_layout`], [`TickerBuilder::min_interval`],
//!    [`TickerBuilder::continuous`].
//! 4. [`TickerBuilder::start`] builds the ticker and starts it firing in
//!    one step; [`TickerBuilder::build`] returns an inactive ticker for
//!    callers that need to delay `start()`.
//!
//! `Ticker` is `!Clone`; its `Drop` impl unregisters from the binding so
//! callers don't need to worry about leaking frame callbacks if a widget
//! is unmounted mid-animation.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::binding::SchedulerBinding;

/// Internal identifier for a ticker. Opaque to consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TickerId(pub u64);

/// Boxed per-frame callback. Receives the `Duration` elapsed since the
/// ticker was started.
pub(crate) type TickerCallback = Box<dyn FnMut(Duration) + Send>;

/// Shared "should this ticker keep running?" predicate evaluated by the
/// binding after each fire. Returning `false` causes the binding to
/// unregister the ticker and clear the handle's shared id slot, so the
/// owning [`Ticker`] handle observes `is_active() == false` immediately
/// after the auto-stop fires.
pub(crate) type AutoStopPredicate = Arc<dyn Fn(Instant) -> bool + Send + Sync>;

/// Slot shared between a [`Ticker`] handle and the binding's
/// [`TickerEntry`]. The binding clears it to `None` when an auto-stop
/// predicate fires; the handle's `start()` / `stop()` / `is_active()`
/// methods read and write it through the same `Arc`.
pub(crate) type SharedTickerId = Arc<Mutex<Option<TickerId>>>;

/// A frame-paced callback registration handle.
///
/// Returned by [`TickerBuilder::build`]. Inactive until `start()` is
/// called; [`TickerBuilder::start`] returns an already-active ticker.
pub struct Ticker {
    binding: Arc<SchedulerBinding>,
    /// `Some(_)` while the ticker is registered with the binding; `None`
    /// after `stop()`, before `start()`, or after the binding observes
    /// the `auto_stop_when` predicate firing. Shared with the binding's
    /// `TickerEntry` so a self-stop is immediately visible through
    /// `is_active()` on the handle.
    id_slot: SharedTickerId,
    /// Callback factory used by `start()`. Wrapped in
    /// `Arc<Mutex<Option<_>>>` so the binding can `take()` the
    /// inner [`Box<dyn FnMut>`] when registering (callbacks aren't
    /// `Clone`) while leaving the slot itself reachable from the
    /// handle. A subsequent `start()` after a self-stop restocks the
    /// slot with a fresh factory-produced callback so `auto_stop_when`
    /// based animators can be restarted without re-creating the
    /// `Ticker`.
    factory: Option<Arc<dyn Fn() -> TickerCallback + Send + Sync>>,
    callback_slot: Arc<Mutex<Option<TickerCallback>>>,
    schedules_layout: bool,
    min_interval: Duration,
    is_continuous: bool,
    label: Option<&'static str>,
    auto_stop_when: Option<AutoStopPredicate>,
}

impl std::fmt::Debug for Ticker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticker")
            .field("id", &self.id_slot.lock().as_ref().map(|t| t.0))
            .field("schedules_layout", &self.schedules_layout)
            .field("min_interval", &self.min_interval)
            .field("is_continuous", &self.is_continuous)
            .field("active", &self.is_active())
            .finish()
    }
}

impl Ticker {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        binding: Arc<SchedulerBinding>,
        on_tick: TickerCallback,
        factory: Option<Arc<dyn Fn() -> TickerCallback + Send + Sync>>,
        schedules_layout: bool,
        min_interval: Duration,
        is_continuous: bool,
        label: Option<&'static str>,
        auto_stop_when: Option<AutoStopPredicate>,
    ) -> Self {
        Self {
            binding,
            id_slot: Arc::new(Mutex::new(None)),
            factory,
            callback_slot: Arc::new(Mutex::new(Some(on_tick))),
            schedules_layout,
            min_interval,
            is_continuous,
            label,
            auto_stop_when,
        }
    }

    /// Begin firing the callback once per frame. Idempotent — calling
    /// `start()` on an already-active ticker is a no-op. After a
    /// previous self-stop (via `auto_stop_when`), `start()` rebuilds the
    /// callback from the configured factory; without a factory it falls
    /// back to a no-op placeholder.
    pub fn start(&mut self) {
        let mut slot = self.id_slot.lock();
        if slot.is_some() {
            // Idempotent no-op: already registered.
            return;
        }
        let mut restarted = false;
        let cb = self.callback_slot.lock().take().unwrap_or_else(|| {
            // Slot empty → this is a restart after an `auto_stop_when`
            // self-stop; rebuild the callback from the factory.
            restarted = true;
            self.factory
                .as_ref()
                .map_or_else(|| Box::new(|_| {}) as TickerCallback, |f| f())
        });

        let id = self.binding.register_ticker(
            cb,
            self.schedules_layout,
            self.min_interval,
            self.is_continuous,
            self.label,
            Arc::clone(&self.id_slot),
            self.auto_stop_when.as_ref().map(Arc::clone),
        );
        *slot = Some(id);
    }

    /// Stop firing the callback. Idempotent.
    pub fn stop(&mut self) {
        let id = self.id_slot.lock().take();
        if let Some(id) = id {
            self.binding.unregister_ticker(id);
        }
    }

    /// Whether the ticker is currently registered with the binding.
    /// Reflects self-stops via `auto_stop_when` — once the binding
    /// observes the predicate flip false, this returns `false` even
    /// without an explicit `stop()` call.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.id_slot.lock().is_some()
    }

    /// Whether this ticker requests a layout pass when it fires.
    #[inline]
    pub fn schedules_layout(&self) -> bool {
        self.schedules_layout
    }

    /// Minimum gap between fires. `Duration::ZERO` for vsync-paced tickers.
    #[inline]
    pub fn min_interval(&self) -> Duration {
        self.min_interval
    }

    /// Whether this ticker represents a continuous animation source (e.g.
    /// caret blink, indeterminate spinner) versus a bounded transition.
    /// Test harnesses use this to distinguish "needs more time" from
    /// "will never settle."
    #[inline]
    pub fn is_continuous(&self) -> bool {
        self.is_continuous
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Factory for ticker registrations. Typically obtained from a
/// `MountContext` so the binding identity flows through view construction
/// without consumers needing to thread it explicitly.
///
/// Most callers should use [`TickerProvider::new_ticker`] and the
/// [`TickerBuilder`] setters; the low-level [`TickerProvider::create_ticker`]
/// exists for internal callers that need every axis explicitly.
pub trait TickerProvider: Send + Sync {
    /// Begin configuring a new ticker. Defaults: `schedules_layout = true`
    /// (safe for geometry-affecting animations), `min_interval = ZERO`
    /// (fires every frame), `is_continuous = false` (bounded transition;
    /// settles when the consumer stops the ticker). Apply
    /// [`TickerBuilder::schedules_layout`], [`TickerBuilder::min_interval`],
    /// and/or [`TickerBuilder::continuous`] to override.
    fn new_ticker(&self, on_tick: TickerCallback) -> TickerBuilder;

    /// Begin configuring a *passive* ticker — one whose per-frame
    /// callback is a no-op. Useful for keep-alive registrations where
    /// the real work happens elsewhere (e.g. a host element wants the
    /// binding to keep firing frames while some auxiliary state is
    /// counting down) and only needs the registration itself.
    ///
    /// Equivalent to `self.new_ticker(Box::new(|_| {}))`. Prefer this at
    /// passive call sites — the explicit `Box::new(|_| {})` is noise
    /// that obscures the absence of per-frame work.
    fn new_passive_ticker(&self) -> TickerBuilder {
        self.new_ticker(Box::new(|_| {}))
    }

    /// Low-level constructor with every axis specified positionally.
    ///
    /// * `on_tick` — fires once per frame with `elapsed = current_frame_time - start_time`.
    /// * `schedules_layout` — `true` for animations that change geometry
    ///   (size, position, transform); `false` for render-only animations
    ///   (opacity, colour). The binding skips layout passes on frames
    ///   where no layout-scheduling ticker fired.
    /// * `min_interval` — minimum gap between fires. `Duration::ZERO`
    ///   means "every frame"; non-zero is used for coarse-cadence sources
    ///   such as the text-field caret blink that don't need vsync rate.
    /// * `is_continuous` — `true` for sources that never settle on their
    ///   own (caret blink, indeterminate spinner); `false` for bounded
    ///   transitions. Test harnesses exclude continuous tickers from
    ///   `pump_until_idle` idle detection.
    ///
    /// Prefer [`Self::new_ticker`] at user-facing call sites — the three
    /// trailing parameters here are easy to mix up.
    fn create_ticker(
        &self,
        on_tick: TickerCallback,
        schedules_layout: bool,
        min_interval: Duration,
        is_continuous: bool,
    ) -> Ticker {
        self.new_ticker(on_tick)
            .schedules_layout(schedules_layout)
            .min_interval(min_interval)
            .is_continuous(is_continuous)
            .build()
    }
}

/// Configuration handle for an unbuilt [`Ticker`]. Returned by
/// [`TickerProvider::new_ticker`]. All setters consume `self` and return
/// the builder so they chain.
///
/// Two terminal methods:
/// * [`Self::build`] — returns an inactive [`Ticker`]. The caller must
///   later call [`Ticker::start`] to begin firing. Useful when the
///   ticker's lifetime begins before its first tick should occur (e.g.
///   constructed during `build()`, started during `on_mount`).
/// * [`Self::start`] — builds the ticker and starts it firing in one
///   step. The common case for `on_mount`-style registration.
#[must_use = "TickerBuilder does nothing until `.build()` or `.start()` is called"]
pub struct TickerBuilder {
    pub(super) binding: std::sync::Arc<super::binding::SchedulerBinding>,
    pub(super) on_tick: TickerCallback,
    pub(super) factory: Option<Arc<dyn Fn() -> TickerCallback + Send + Sync>>,
    pub(super) schedules_layout: bool,
    pub(super) min_interval: Duration,
    pub(super) is_continuous: bool,
    pub(super) label: Option<&'static str>,
    pub(super) auto_stop_when: Option<AutoStopPredicate>,
}

impl TickerBuilder {
    /// Whether the ticker should force a layout pass on the frames it
    /// fires. Default `true`.
    ///
    /// Pass `false` for render-only animations (opacity, colour) so the
    /// binding can skip layout on frames where no layout-scheduling
    /// ticker fired — a non-trivial CPU win when many widgets animate
    /// alpha simultaneously.
    #[inline]
    pub fn schedules_layout(mut self, schedules_layout: bool) -> Self {
        self.schedules_layout = schedules_layout;
        self
    }

    /// Set the minimum gap between fires. Default [`Duration::ZERO`]
    /// (fires every frame). Useful for coarse-cadence sources like the
    /// caret blink half-period.
    #[inline]
    pub fn min_interval(mut self, min_interval: Duration) -> Self {
        self.min_interval = min_interval;
        self
    }

    /// Whether this ticker represents a continuous source that never
    /// settles on its own. Default `false`.
    ///
    /// Mark indeterminate spinners, caret blinks, and ambient effects
    /// continuous so test harnesses don't treat them as blocking
    /// `pump_until_idle` settle detection.
    #[inline]
    pub fn is_continuous(mut self, is_continuous: bool) -> Self {
        self.is_continuous = is_continuous;
        self
    }

    /// Sugar for `.is_continuous(true)`.
    #[inline]
    pub fn continuous(self) -> Self {
        self.is_continuous(true)
    }

    /// Sugar for `.schedules_layout(false)`. Render-only animations
    /// (opacity, colour) that don't move geometry.
    #[inline]
    pub fn render_only(self) -> Self {
        self.schedules_layout(false)
    }

    /// Attach a static-string label used by scheduler diagnostics. The
    /// label flows into the binding's per-ticker entry and shows up in
    /// the `scheduler.post_frame.rearm` log when a runaway loop is
    /// suspected, so we can attribute spins to specific element types.
    #[inline]
    pub fn label(mut self, label: &'static str) -> Self {
        self.label = Some(label);
        self
    }

    /// Install an "is the work this ticker drives still happening?"
    /// predicate that the binding evaluates after every fire. When the
    /// predicate returns `false`, the binding unregisters the ticker
    /// and clears the handle's shared id slot — the next `start()`
    /// rebuilds the callback (via the configured factory, if any).
    ///
    /// This supports self-stopping ticker clients: the predicate inspects
    /// client-owned state after each callback and returns `false` once the
    /// work has settled, without requiring a layout pass to poll it.
    #[inline]
    pub fn auto_stop_when<F>(mut self, predicate: F) -> Self
    where
        F: Fn(Instant) -> bool + Send + Sync + 'static,
    {
        self.auto_stop_when = Some(Arc::new(predicate));
        self
    }

    /// Provide a factory that rebuilds the callback when the ticker is
    /// restarted after a self-stop. Without a factory, `start()` after
    /// an `auto_stop_when` fire installs a no-op placeholder.
    ///
    /// Clients that intend to restart after an automatic stop provide a
    /// fresh callback here; the auto-stop predicate continues to own the
    /// lifecycle decision after each re-registration.
    #[inline]
    pub fn callback_factory<F>(mut self, factory: F) -> Self
    where
        F: Fn() -> TickerCallback + Send + Sync + 'static,
    {
        self.factory = Some(Arc::new(factory));
        self
    }

    /// Build the ticker without starting it. Call [`Ticker::start`] to
    /// begin firing.
    pub fn build(self) -> Ticker {
        Ticker::new(
            self.binding,
            self.on_tick,
            self.factory,
            self.schedules_layout,
            self.min_interval,
            self.is_continuous,
            self.label,
            self.auto_stop_when,
        )
    }

    /// Build the ticker and immediately start it firing.
    pub fn start(self) -> Ticker {
        let mut ticker = self.build();
        ticker.start();
        ticker
    }
}
