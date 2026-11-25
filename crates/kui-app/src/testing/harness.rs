//! [`Harness`]: a kui-core window stepped one refresh at a time.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::{Latest, LatestTx, Shared, SharedTx, Words};
use kui_core::node::{LaneBits, NodeId};
use kui_core::phase::{Body, Config, Lease};
use kui_core::visits::Visits;
use kui_counters::alloc::Snapshot;
use kui_host::app::headless::HeadlessLoop;
use kui_host::app::wake::WakeReason;
use kui_host::event::WindowEvent;
use kui_host::input::{EventTimestamp, InputEvent, Modifiers, MouseButton};
use kui_records::FrameDelta;
use kui_text::FontLibrary;
use kui_types::Color;

use crate::drawing::clear_colour;
use crate::glyphs::{self, GlyphWorker};
use crate::window::Tap;
use crate::{CoreWindow, Drawing, Viewport};

/// Refreshes a new or busy harness may take to settle: its frame, two
/// idle slots to stop the link, and the reading's arrival.
const SETTLE: u32 = 16;

/// Frame records the harness's own timings hub keeps (`metrics`).
#[cfg(feature = "metrics")]
const TIMINGS_RING: usize = 256;

/// The window a harness runs: its size, its display's refresh, its screen's
/// maximum drawable size, and whether it draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Env {
    /// The window's size.
    pub viewport: Viewport,
    /// The display's refresh period.
    pub period: Duration,
    /// The screen's maximum drawable size in device pixels (R4 ask 2).
    pub max_drawable_px: Option<(u32, u32)>,
    /// Optional window background colour, converted to `WindowConfig::clear`
    /// through the same path as [`crate::WindowOptions::background`].
    pub background: Option<Color>,
    /// Whether the window draws with kui-render ([`Harness::pixels`]).
    pub pixels: bool,
}

impl Env {
    /// The owner's panel: 3024 × 1964 device pixels at scale 2, 120 Hz,
    /// drawing nothing.
    pub const PANEL: Self = Self {
        viewport: Viewport {
            width: 3024,
            height: 1964,
            scale: 2.0,
        },
        period: Duration::from_nanos(8_333_333),
        max_drawable_px: Some((3024, 1964)),
        background: None,
        pixels: false,
    };

    /// This window, drawing with kui-render on the process's device.
    #[must_use]
    pub const fn with_pixels(self) -> Self {
        Self {
            pixels: true,
            ..self
        }
    }

    /// This window at another size.
    #[must_use]
    pub const fn with_viewport(self, viewport: Viewport) -> Self {
        Self { viewport, ..self }
    }

    /// This window on a screen of `max_drawable_px` maximum drawable pixels.
    #[must_use]
    pub const fn with_max_drawable_px(self, max_drawable_px: Option<(u32, u32)>) -> Self {
        Self {
            max_drawable_px,
            ..self
        }
    }

    /// This window with `background` as its clear and composite edge colour.
    #[must_use]
    pub const fn with_background(self, background: Color) -> Self {
        Self {
            background: Some(background),
            ..self
        }
    }
}

/// What one or more refreshes did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Step {
    /// Frames presented. The fake surface acquires a drawable only to
    /// present it, so this is its acquires too.
    pub frames: u64,
    /// Frames the window built.
    pub builds: u64,
    /// Builds with no retained pass: nothing new was drawn. One presents
    /// only for an owed repaint ([`CoreWindow::clean`]).
    pub clean: u64,
    /// The work the builds counted.
    pub visits: Visits,
    /// Allocations on the stepping thread, the step's own driving
    /// included (counted when the test binary's global allocator is
    /// `kui_counters::alloc::Counting`; zeros otherwise).
    pub allocs: Snapshot,
}

impl Step {
    /// Add `other`'s counts to these.
    pub fn add(&mut self, other: Self) {
        self.frames += other.frames;
        self.builds += other.builds;
        self.clean += other.clean;
        self.visits = self.visits.plus(other.visits);
        self.allocs.add(other.allocs);
    }
}

/// A kui-core window stepped one refresh at a time. See the module doc.
pub struct Harness {
    driver: HeadlessLoop<CoreWindow>,
    env: Env,
    /// The device's raster worker, once started ([`Self::start_glyphs`]):
    /// stopped and joined after the window drops.
    glyphs: Option<GlyphWorker>,
    #[cfg(feature = "metrics")]
    timings: std::sync::Arc<kui_host::metrics::window_timings::WindowTimings>,
}

impl Harness {
    /// A window of `env` with the default [`Config`] whose root node shows
    /// `root`, settled: its first frame built and presented (it is FULL),
    /// its link stopped and nothing armed.
    ///
    /// # Panics
    ///
    /// When the window does not settle within 16 refreshes, or `env`
    /// draws and the machine has no adapter.
    pub fn new(env: Env, root: impl Body) -> Self {
        Self::with_config(env, Config::default(), root)
    }

    /// [`Self::new`] with `config`.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn with_config(env: Env, config: Config, root: impl Body) -> Self {
        Self::make(env, config, root, None)
    }

    /// [`Self::with_config`], with `tap` called with every frame's delta
    /// from the first ([`CoreWindow::tap`]).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn tapped(
        env: Env,
        config: Config,
        root: impl Body,
        tap: impl FnMut(&FrameDelta) + Send + 'static,
    ) -> Self {
        Self::make(env, config, root, Some(Box::new(tap)))
    }

    fn make(env: Env, config: Config, root: impl Body, tap: Option<Box<Tap>>) -> Self {
        let drawing = env.pixels.then(|| {
            let mut renderer = crate::renderer_config(&config, super::window_config());
            if let Some(bg) = env.background {
                renderer.clear = clear_colour(bg);
            }
            Drawing::with_max_size(
                &super::device(),
                renderer,
                env.viewport,
                env.max_drawable_px,
            )
        });
        let driver = HeadlessLoop::with_core(env.period, |wake| {
            let mut drawing = drawing;
            if let Some(drawing) = &mut drawing {
                glyphs::wire(drawing, wake);
                // Its glyph runs drawn off the scale's path, and stale
                // records, counted (`GlyphStats`).
                drawing.renderer.set_count_glyphs(true);
            }
            let mut core = CoreWindow::new(env.viewport, wake, config, root, drawing)
                .with_max_drawable_px(env.max_drawable_px);
            if let Some(tap) = tap {
                core.tap(tap);
            }
            core
        })
        .with_max_drawable_px(env.max_drawable_px);
        // The harness's own hub, never registered: no report reads it.
        #[cfg(feature = "metrics")]
        let timings = std::sync::Arc::new(kui_host::metrics::window_timings::WindowTimings::new(
            kui_host::window::WindowId::next(),
            env.period,
            TIMINGS_RING,
        ));
        #[cfg(feature = "metrics")]
        let driver = driver.with_timings(std::sync::Arc::clone(&timings));
        let mut harness = Self {
            driver,
            env,
            glyphs: None,
            #[cfg(feature = "metrics")]
            timings,
        };
        harness.settle();
        harness
    }

    /// Start the device's raster worker over `fonts` and queue the window
    /// engine's prewarm keys behind every first use, as a window with text
    /// does as it opens: glyph rasters its slots wait for land from then
    /// on, each wait past a frame with a Paint wake. Until then the window
    /// waits for no raster and its slots stay pending, so a test sees a
    /// frame before the landing and one after. False when another holds
    /// the device's worker (the device is the process's; a harness's
    /// worker is stopped and joined as the harness drops).
    pub fn start_glyphs(&mut self, fonts: &Arc<FontLibrary>) -> bool {
        if self.glyphs.is_none() {
            let device = super::device();
            self.glyphs = GlyphWorker::start(&device, fonts);
            if self.glyphs.is_some() {
                let scale = self.env.viewport.scale;
                glyphs::prewarm(&device, self.core_mut().phases_mut(), scale);
            }
        }
        self.glyphs.is_some()
    }

    /// The window it runs.
    pub const fn env(&self) -> Env {
        self.env
    }

    /// The window's core.
    pub const fn core(&self) -> &CoreWindow {
        self.driver.core()
    }

    /// The window's core, to change without asking for a frame (a test's
    /// setup); [`Self::edit`] asks for one.
    pub const fn core_mut(&mut self) -> &mut CoreWindow {
        self.driver.core_mut()
    }

    /// The root node.
    pub fn root(&self) -> NodeId {
        self.core().root()
    }

    /// `node`'s body, if it is a `B`.
    pub fn body<B: Body>(&self, node: NodeId) -> Option<&B> {
        self.core().body(node)
    }

    /// The clock's reading: the last refresh's vsync, or a deadline inside
    /// it.
    pub fn now(&self) -> Instant {
        self.driver.now()
    }

    /// Whether the loop keeps its link running.
    pub fn link_running(&self) -> bool {
        self.driver.link_running()
    }

    /// The deadline the loop armed on its link, if any.
    pub fn armed(&self) -> Option<Instant> {
        self.driver.armed()
    }

    /// The harness's own frame-timings hub (`metrics`). It is never
    /// registered, so no process-wide report reads it.
    #[cfg(feature = "metrics")]
    pub const fn timings(
        &self,
    ) -> &std::sync::Arc<kui_host::metrics::window_timings::WindowTimings> {
        &self.timings
    }

    /// A new `Latest` cell of the window holding `value`, and its writer.
    pub fn latest<T: Words>(&self, value: T) -> (Latest<T>, LatestTx<T>) {
        Latest::new(self.core().changes(), value)
    }

    /// A new `Shared` cell of the window holding `value`, and its writer.
    pub fn shared<T: Send + Sync>(&self, value: T) -> (Shared<T>, SharedTx<T>) {
        Shared::new(self.core().changes(), value)
    }

    /// Change the window outside a frame through a lease, then ask for a
    /// frame.
    pub fn edit<R>(&mut self, edit: impl FnOnce(&mut Lease<'_>) -> R) -> R {
        let result = edit(&mut self.driver.core_mut().lease());
        self.driver.wake().signal(WakeReason::REBUILD);
        result
    }

    /// Change `node`'s body outside a frame, mark `lanes` of it to run,
    /// and ask for a frame.
    ///
    /// # Panics
    ///
    /// When `node` is not mounted with a `B`.
    pub fn edit_body<B: Body, R>(
        &mut self,
        node: NodeId,
        lanes: LaneBits,
        edit: impl FnOnce(&mut B) -> R,
    ) -> R {
        self.edit(|lease| {
            let result = edit(
                lease
                    .body_mut::<B>(node)
                    .expect("a mounted body of that type"),
            );
            lease.dirty(node, lanes);
            result
        })
    }

    /// Send the window a pointer move to (`x`, `y`) points, stamped with
    /// the clock's reading; the next step delivers it.
    pub fn pointer_move(&self, x: f32, y: f32) {
        self.driver.pointer_move(x, y);
    }

    /// Send the window a press (`pressed`) or release of the primary
    /// button at (`x`, `y`) points, stamped with the clock's reading; the
    /// next step delivers it.
    pub fn pointer_button(&self, pressed: bool, x: f32, y: f32) {
        let now = self.now();
        self.send(WindowEvent::Input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            modifiers: Modifiers::default(),
            x,
            y,
            timestamp: EventTimestamp::new(now, now, 0),
        }));
    }

    /// Send the window `event`; the next step delivers it.
    pub fn send(&self, event: WindowEvent) {
        self.driver.send(event);
    }

    /// One refresh: move the clock to the next vsync, deliver the link's
    /// tick and every deadline the loop arms before the vsync after, and
    /// iterate the loop until it parks after each.
    ///
    /// # Panics
    ///
    /// When the loop ends, does not park, or arms deadlines without end.
    pub fn step(&mut self) -> Step {
        let before = self.counts();
        let allocs = Snapshot::now();
        self.driver.next_refresh();
        self.driver.refresh();
        let allocs = Snapshot::now().since(allocs);
        let after = self.counts();
        Step {
            frames: after.frames - before.frames,
            builds: after.builds - before.builds,
            clean: after.clean - before.clean,
            visits: after.visits.since(before.visits),
            allocs,
        }
    }

    /// The next wake of the window's parked thread by `at`, on a clock
    /// with no refresh ticks (a covered window: its link is stopped), and
    /// the loop's iterations until it parks: the reasons pending at it, or
    /// `None` with the clock at `at` ([`HeadlessLoop::wake_once`]).
    ///
    /// # Panics
    ///
    /// When the loop ends or does not park.
    pub fn wake_once(&mut self, at: Instant) -> Option<WakeReason> {
        self.driver.wake_once(at)
    }

    /// [`Self::wake_once`] until nothing wakes the thread by `at`. Returns
    /// the wakes.
    ///
    /// # Panics
    ///
    /// As [`Self::wake_once`], or after a million wakes.
    pub fn run_until(&mut self, at: Instant) -> u32 {
        self.driver.run_until(at)
    }

    /// Frames presented so far. The fake surface acquires a drawable only
    /// to present it, so this is its acquires too.
    pub const fn presents(&self) -> u64 {
        self.driver.presents()
    }

    /// `refreshes` steps, added up.
    pub fn steps(&mut self, refreshes: u32) -> Step {
        let mut sum = Step::default();
        for _ in 0..refreshes {
            sum.add(self.step());
        }
        sum
    }

    /// The window's pixels (B, G, R, A: sRGB-encoded, rows packed) once
    /// every frame so far has drawn. Measurement only: it allocates and
    /// blocks.
    ///
    /// # Panics
    ///
    /// When the window does not draw ([`Env::with_pixels`]).
    pub fn pixels(&self) -> Vec<u8> {
        self.core()
            .drawing()
            .expect("the harness draws only with `Env::with_pixels`")
            .read_pixels()
    }

    /// Step until the window is idle (built at least once, its link
    /// stopped and nothing armed), for at most 16 refreshes. Returns
    /// whether it is.
    pub(super) fn settled(&mut self) -> bool {
        for _ in 0..SETTLE {
            self.step();
            if self.core().builds() > 0 && !self.link_running() && self.armed().is_none() {
                return true;
            }
        }
        false
    }

    fn settle(&mut self) {
        assert!(
            self.settled(),
            "the window did not settle in {SETTLE} refreshes"
        );
    }

    /// The counts a step reads, so far.
    fn counts(&self) -> Step {
        let core = self.core();
        Step {
            frames: self.driver.presents(),
            builds: core.builds(),
            clean: core.clean(),
            visits: core.visits(),
            allocs: Snapshot::default(),
        }
    }
}

impl std::fmt::Debug for Harness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Harness")
            .field("env", &self.env)
            .field("core", self.core())
            .field("presents", &self.driver.presents())
            .finish()
    }
}
