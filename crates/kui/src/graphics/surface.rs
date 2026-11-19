//! Per-window rendering surface management.
//!
//! This module provides [`WindowSurface`] which manages the GPU surface
//! and swap chain for rendering to a specific window.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_frame::SlotOutcome;
use tracing::{error, warn};
use wgpu::{
    Device, PresentMode, Queue, Surface, SurfaceColorSpace, SurfaceConfiguration, Texture,
    TextureFormat, TextureUsages,
};
use winit::window::Window;

use super::GraphicsContext;
#[cfg(feature = "metrics")]
use super::gpu_completion::GpuCompletions;
use super::gpu_completion::{FrameGpuCost, GpuCompletion, GpuCostSample};
use crate::damage::DamageRegion;
use crate::layout::{Rect, Size};
use crate::render::{
    BoundarySlice, DisplayList, DisplayListReplay, DisplayListReplayScratch,
    PrependedPrimitiveSource, Primitive, PrimitiveSource, UnifiedRenderer,
};
use crate::style::Color;
use crate::window::LatencyProfile;

/// A window's background when its options name none
/// (`WindowOptions::background`): Catppuccin Mocha "Base", `#1e1e2e`, a dark
/// purple-gray for data-dense interfaces.
pub(crate) const CLEAR_STYLE_COLOR: Color = Color::rgb(30, 30, 46);

/// The clear colour of a window whose background is `background`, in the
/// linear light a render pass clears in (the GPU encodes it to sRGB when it
/// writes an sRGB surface). Alpha is not premultiplied.
fn linear_clear_color(background: Color) -> wgpu::Color {
    let [r, g, b, a] = background.to_f32();
    let linear = |channel: f32| f64::from(crate::style::srgb_to_linear(channel));
    wgpu::Color {
        r: linear(r),
        g: linear(g),
        b: linear(b),
        a: f64::from(a),
    }
}

/// Result of attempting to render and submit one surface frame for present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceFrameStatus {
    /// [`wgpu::Queue::present`] returned after scheduling the swapchain texture.
    ///
    /// This is not compositor acceptance or display completion. WGPU 30 has no
    /// portable callback for either boundary.
    Submitted,
    /// No present submission was made. The outcome says why: a surface or
    /// acquire failure (`SlotOutcome::is_transient`), occlusion, or an
    /// identical composite.
    Skipped(SlotOutcome),
}

/// Render-thread stage instants captured during one surface-frame attempt.
///
/// With the `metrics` feature, each field holds the instant a stage finished
/// (KUI v2 V0 FrameTimings). Without it, the struct is zero-sized and every
/// `mark_*` and `set_*` call compiles to nothing, so the stamps read no
/// clocks in shipping builds.
///
/// The struct is `#[non_exhaustive]`: its fields exist only with `metrics`,
/// so code outside KUI builds it with [`RenderStageStamps::new`] or
/// [`Default`], never with a struct literal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RenderStageStamps {
    /// The damage diff finished (compositor).
    #[cfg(feature = "metrics")]
    pub damage_diffed: Option<Instant>,
    /// `Surface::get_current_texture` returned a drawable.
    #[cfg(feature = "metrics")]
    pub acquired: Option<Instant>,
    /// `CommandEncoder::finish` returned for the frame's commands (prep,
    /// encode and the retained-frame copy). wgpu-core validates, tracks and
    /// encodes the recorded commands inside `finish`, so this stamp closes
    /// the whole encode and encoded→submitted is `Queue::submit` alone.
    #[cfg(feature = "metrics")]
    pub encoded: Option<Instant>,
    /// `Queue::submit` returned.
    #[cfg(feature = "metrics")]
    pub submitted: Option<Instant>,
    /// `Queue::present` returned.
    #[cfg(feature = "metrics")]
    pub present_called: Option<Instant>,
}

impl RenderStageStamps {
    /// No stage reached yet.
    #[inline]
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "metrics")]
            damage_diffed: None,
            #[cfg(feature = "metrics")]
            acquired: None,
            #[cfg(feature = "metrics")]
            encoded: None,
            #[cfg(feature = "metrics")]
            submitted: None,
            #[cfg(feature = "metrics")]
            present_called: None,
        }
    }

    #[inline]
    pub(crate) fn mark_damage_diffed(&mut self) {
        #[cfg(feature = "metrics")]
        {
            self.damage_diffed = Some(Instant::now());
        }
    }

    #[inline]
    pub(crate) fn mark_acquired(&mut self) {
        #[cfg(feature = "metrics")]
        {
            self.acquired = Some(Instant::now());
        }
    }

    #[inline]
    pub(crate) fn mark_encoded(&mut self) {
        #[cfg(feature = "metrics")]
        {
            self.encoded = Some(Instant::now());
        }
    }

    #[inline]
    pub(crate) fn mark_submitted(&mut self) {
        #[cfg(feature = "metrics")]
        {
            self.submitted = Some(Instant::now());
        }
    }

    #[inline]
    pub(crate) fn set_present_called(&mut self, at: Instant) {
        #[cfg(feature = "metrics")]
        {
            self.present_called = Some(at);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = at;
    }
}

/// Outcome of one surface-frame attempt.
///
/// With the `metrics` feature, the outcome carries the render-stage instants
/// reached, including the exact instant captured immediately after
/// [`wgpu::Queue::present`] returns. Keeping that boundary in the outcome
/// prevents later renderer finalization or compositor bookkeeping from
/// inflating present-submission latency. Skipped outcomes carry only the
/// stages reached before the skip. The `Queue::present` return instant exists
/// in every build: it is the FrameScheduler's presented feedback (V1-D12).
/// Each submitted present also carries what its sentinel ring knew of the
/// GPU's time (G-time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceFrameOutcome {
    status: SurfaceFrameStatus,
    stamps: RenderStageStamps,
    present_returned_at: Option<Instant>,
    /// What this present's sentinel ring knew of the GPU's time (G-time).
    gpu_cost: GpuCostSample,
    /// The newest earlier frame's GPU cost this present's poll read,
    /// tagged with its frame. With `metrics` it is the newest of
    /// `gpu_completions`.
    #[cfg(not(feature = "metrics"))]
    gpu_newest: Option<FrameGpuCost>,
    /// The earlier frames whose GPU costs this present's poll read, each
    /// tagged with its frame (`metrics`: the frame records' reader).
    #[cfg(feature = "metrics")]
    gpu_completions: GpuCompletions,
    /// The id of the drawable this frame was presented in, when the window's
    /// layer reports presented times (macOS).
    drawable_id: Option<u64>,
    /// The present call: the submit's return to `Queue::present`'s return,
    /// on the host clock the sentinel ring measures the GPU on. Zero for a
    /// skip, off macOS and for a scripted outcome.
    present_call: Duration,
}

/// A drawable's presented reading, as the render thread drains it: the
/// instant it reached the glass, or `None` when it reported no time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DrawablePresented {
    /// The drawable's id, as [`SurfaceFrameOutcome::drawable_id`] gives it.
    pub(crate) drawable_id: u64,
    /// When it was presented; `None` for a drawable that was skipped or
    /// never shown.
    pub(crate) at: Option<Instant>,
    /// The surface dropped this drawable without presenting it.
    pub(crate) discarded: bool,
}

impl SurfaceFrameOutcome {
    /// A returned `Queue::present`. Reads the clock once, now, for both the
    /// present-call stage and the presented feedback.
    ///
    /// Call this immediately after `Queue::present` returns, before any
    /// other work (renderer finalisation, bookkeeping). The instant is
    /// `present_submission_at` (`metrics`), which feeds the
    /// `render_thread_present_submission` span and its gated perfcheck row,
    /// so any work in between inflates that row.
    #[inline]
    fn submitted(mut stamps: RenderStageStamps) -> Self {
        let present_returned_at = Instant::now();
        stamps.set_present_called(present_returned_at);
        Self {
            status: SurfaceFrameStatus::Submitted,
            stamps,
            present_returned_at: Some(present_returned_at),
            gpu_cost: GpuCostSample::Unmeasured,
            #[cfg(not(feature = "metrics"))]
            gpu_newest: None,
            #[cfg(feature = "metrics")]
            gpu_completions: GpuCompletions::EMPTY,
            present_call: Duration::ZERO,
            drawable_id: None,
        }
    }

    #[inline]
    pub(crate) const fn skipped(outcome: SlotOutcome) -> Self {
        Self::skipped_with(outcome, RenderStageStamps::new())
    }

    /// A skip that keeps the stages reached before it.
    #[inline]
    pub(crate) const fn skipped_with(outcome: SlotOutcome, stamps: RenderStageStamps) -> Self {
        Self {
            status: SurfaceFrameStatus::Skipped(outcome),
            stamps,
            present_returned_at: None,
            gpu_cost: GpuCostSample::Unmeasured,
            #[cfg(not(feature = "metrics"))]
            gpu_newest: None,
            #[cfg(feature = "metrics")]
            gpu_completions: GpuCompletions::EMPTY,
            present_call: Duration::ZERO,
            drawable_id: None,
        }
    }

    /// This outcome with the GPU cost sample its present reported.
    #[inline]
    pub(crate) const fn with_gpu_cost(mut self, gpu_cost: GpuCostSample) -> Self {
        self.gpu_cost = gpu_cost;
        self
    }

    /// This outcome with the newest frame-tagged GPU cost its present's
    /// poll read.
    #[cfg(not(feature = "metrics"))]
    #[inline]
    pub(crate) const fn with_gpu_newest(mut self, newest: Option<FrameGpuCost>) -> Self {
        self.gpu_newest = newest;
        self
    }

    /// This outcome with the frames its present's poll found completed.
    #[cfg(feature = "metrics")]
    #[inline]
    pub(crate) const fn with_gpu_completions(mut self, completed: GpuCompletions) -> Self {
        self.gpu_completions = completed;
        self
    }

    /// Return the surface status used by submission recovery and damage
    /// lifecycle policy.
    #[inline]
    pub const fn status(self) -> SurfaceFrameStatus {
        self.status
    }

    /// Render-stage instants reached during this attempt. The struct is
    /// zero-sized without `metrics`.
    #[inline]
    pub const fn stamps(self) -> RenderStageStamps {
        self.stamps
    }

    /// When `Queue::present` returned, for a submitted frame. It is a lower
    /// bound on presentation (`PresentedSource::PresentCallLowerBound`); the
    /// drawable's own reading arrives later, by [`Self::drawable_id`]
    /// (`metrics`).
    #[inline]
    pub const fn present_returned_at(self) -> Option<Instant> {
        self.present_returned_at
    }

    /// What the sentinel ring knew of the GPU's time when this frame was
    /// presented (G-time): an earlier frame's measured cost while fresh,
    /// `Stale` when four polls have read no sample while a sentinel waits,
    /// else `Unmeasured` (before the first sample, off Metal, and for a
    /// skip).
    #[inline]
    pub const fn gpu_cost(self) -> GpuCostSample {
        self.gpu_cost
    }

    /// The earlier frames whose GPU costs this present's poll read, oldest
    /// first, each tagged with its own frame id: a frame's cost arrives
    /// with a later frame's present, one to four frames on. Empty for a
    /// skip, off Metal, and when no sentinel had completed.
    #[cfg(feature = "metrics")]
    #[inline]
    pub(crate) const fn gpu_completions(self) -> GpuCompletions {
        self.gpu_completions
    }

    /// The newest earlier frame's GPU cost this present's poll read, with
    /// its frame id; the render thread stores it on the wake slot.
    #[cfg(not(feature = "metrics"))]
    #[inline]
    pub(crate) const fn gpu_newest(self) -> Option<FrameGpuCost> {
        self.gpu_newest
    }

    /// The newest earlier frame's GPU cost this present's poll read, with
    /// its frame id: the newest of [`Self::gpu_completions`].
    #[cfg(feature = "metrics")]
    #[inline]
    pub(crate) fn gpu_newest(self) -> Option<FrameGpuCost> {
        self.gpu_completions.as_slice().last().copied()
    }

    /// This outcome with its present call's length.
    #[inline]
    pub(crate) const fn with_present_call(mut self, present_call: Duration) -> Self {
        self.present_call = present_call;
        self
    }

    /// The present call: the submit's return to `Queue::present`'s return,
    /// on the clock the GPU cost is measured on. The GPU cost starts at the
    /// submit's return, so it overlaps the render cost by this span, which
    /// the late latch subtracts. Zero for a skip and off macOS.
    #[inline]
    pub const fn present_call(self) -> Duration {
        self.present_call
    }

    /// This outcome with the drawable its frame was presented in.
    #[inline]
    pub(crate) const fn with_drawable(mut self, drawable_id: Option<u64>) -> Self {
        self.drawable_id = drawable_id;
        self
    }

    /// The id of the drawable a submitted frame was presented in, when the
    /// window's layer reports presented times: the key its reading comes
    /// back under (macOS; `None` elsewhere and for a skip).
    #[inline]
    pub(crate) const fn drawable_id(self) -> Option<u64> {
        self.drawable_id
    }

    /// Return the exact `Queue::present` return instant, when one exists.
    #[cfg(feature = "metrics")]
    #[inline]
    pub(crate) const fn present_submission_at(self) -> Option<Instant> {
        self.stamps.present_called
    }

    /// A scripted outcome with no stamps and no present-return instant, so
    /// it reports no presented feedback.
    #[cfg(test)]
    #[inline]
    pub(crate) const fn for_test(status: SurfaceFrameStatus) -> Self {
        Self {
            status,
            stamps: RenderStageStamps::new(),
            present_returned_at: None,
            gpu_cost: GpuCostSample::Unmeasured,
            #[cfg(not(feature = "metrics"))]
            gpu_newest: None,
            #[cfg(feature = "metrics")]
            gpu_completions: GpuCompletions::EMPTY,
            present_call: Duration::ZERO,
            drawable_id: None,
        }
    }

    #[cfg(all(test, feature = "metrics"))]
    #[inline]
    pub(crate) const fn from_parts_for_test(
        status: SurfaceFrameStatus,
        stamps: RenderStageStamps,
    ) -> Self {
        let present_returned_at = match status {
            SurfaceFrameStatus::Submitted => stamps.present_called,
            SurfaceFrameStatus::Skipped(_) => None,
        };
        Self {
            status,
            stamps,
            present_returned_at,
            gpu_cost: GpuCostSample::Unmeasured,
            #[cfg(not(feature = "metrics"))]
            gpu_newest: None,
            #[cfg(feature = "metrics")]
            gpu_completions: GpuCompletions::EMPTY,
            present_call: Duration::ZERO,
            drawable_id: None,
        }
    }

    /// A scripted returned present whose `Queue::present` returned at
    /// `present_returned_at`. It reports presented feedback, as a real
    /// present does; the `testing` loop harness uses it for that.
    #[cfg(any(test, feature = "testing"))]
    #[inline]
    pub(crate) const fn submitted_at(present_returned_at: Instant) -> Self {
        #[cfg_attr(not(feature = "metrics"), allow(unused_mut))]
        let mut stamps = RenderStageStamps::new();
        #[cfg(feature = "metrics")]
        {
            stamps.present_called = Some(present_returned_at);
        }
        Self {
            status: SurfaceFrameStatus::Submitted,
            stamps,
            present_returned_at: Some(present_returned_at),
            gpu_cost: GpuCostSample::Unmeasured,
            #[cfg(not(feature = "metrics"))]
            gpu_newest: None,
            #[cfg(feature = "metrics")]
            gpu_completions: GpuCompletions::EMPTY,
            present_call: Duration::ZERO,
            drawable_id: None,
        }
    }
}

impl SurfaceFrameStatus {
    /// Return true when WGPU's present-scheduling call returned.
    #[inline]
    pub const fn is_submitted(self) -> bool {
        matches!(self, Self::Submitted)
    }
}

/// Selects the appropriate present mode based on low-latency preference and
/// display capabilities.
///
/// # Present Modes Considered
///
/// - **Mailbox**: Triple-buffered, tear-free, no vsync wait. Available on
///   Vulkan / DX12 / GL backends. **Not exposed by the Metal backend** —
///   see `wgpu-hal/src/metal/adapter.rs`.
/// - **Immediate**: No vsync wait, may tear on backends that surface raw
///   scanout. On macOS this just toggles `CAMetalLayer.displaySyncEnabled
///   = NO`; the Core Animation compositor still paces presentation against
///   the display. Whether it tears on a fixed-refresh display is not yet
///   checked by eye.
/// - **AutoVsync**: Driver's preferred vsync-on mode. Tear-free, blocks on
///   the next display refresh.
/// - **Fifo**: Plain double-buffered vsync. Guaranteed available on all
///   backends and used as the ultimate fallback.
///
/// # Low-Latency Ladder
///
/// When `low_latency = true` (driven by
/// [`crate::window::LatencyProfile::LowLatency`]), the ladder is:
///
/// 1. **Mailbox** if available (Vulkan / DX12 / GL) — best of all worlds;
///    tear-free triple buffer, no vsync wait.
/// 2. **Immediate** if available — the macOS / Metal path, on every
///    display: variable-refresh or fixed, built in or external, windowed or
///    full screen.
/// 3. Fall through to the default vsync ladder.
///
/// Immediate on every display is ADR-046 decision 30 as amended on
/// 2026-11-18 (sitting 2). Until then Immediate was taken only
/// where the window presents at a variable rate, and fixed-refresh
/// displays got Fifo. Measured with Immediate forced on two fixed-rate
/// externals (crosshair_120, input to glass p50 / p99): a 165 Hz display
/// 9.45 / 15.51 ms against Fifo's 15.29 / 23.14, with Fifo missing 28 to
/// 2,633 refreshes a minute; a 75 Hz display 12.74 / 20.81 ms against
/// 24.51 / 40.73. Immediate never presented more than once per refresh on either.
///
/// # Arguments
///
/// * `available` - The slice of present modes the surface advertises
///   (`SurfaceCapabilities::present_modes`).
/// * `low_latency` - If true, prefer Mailbox / Immediate over vsync.
///
/// # Returns
///
/// The selected `PresentMode`.
fn select_present_mode(available: &[PresentMode], low_latency: bool) -> PresentMode {
    if low_latency {
        // Mailbox: tear-free triple buffer, no vsync. Vulkan/DX12/GL.
        if available.contains(&PresentMode::Mailbox) {
            return PresentMode::Mailbox;
        }
        // Immediate: no vsync wait, on every display (ADR-046 decision 30, amended 2026-11-18).
        if available.contains(&PresentMode::Immediate) {
            return PresentMode::Immediate;
        }
        warn!(
            "Low-latency requested but neither Mailbox nor Immediate available; \
             falling back to VSync"
        );
    }

    // Default: vsync-on. AutoVsync lets the backend pick the smartest vsync
    // variant; Fifo is the universal fallback (guaranteed by every backend).
    if available.contains(&PresentMode::AutoVsync) {
        PresentMode::AutoVsync
    } else {
        PresentMode::Fifo
    }
}

/// How a surface turns a requested present mode into its configured mode
/// and frame latency (V1-D13, V1-D15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PresentPolicy {
    latency_profile: LatencyProfile,
    /// The devtools present-mode override. It wins over every request.
    #[cfg(feature = "devtools")]
    forced: Option<crate::devtools::PresentModeOverride>,
}

impl PresentPolicy {
    /// The present mode and `desired_maximum_frame_latency` to configure
    /// for `requested`.
    fn resolve(self, requested: PresentMode) -> (PresentMode, u32) {
        #[cfg(feature = "devtools")]
        if let Some(forced) = self.forced {
            return forced.present_config();
        }
        (requested, self.latency_profile.frame_latency(requested))
    }
}

/// A GPU rendering surface attached to a specific window.
///
/// `WindowSurface` manages the swap chain and rendering operations for a
/// single window. Each window in the application has its own surface,
/// allowing independent rendering and presentation.
///
/// # Window Isolation
///
/// Each surface is **bound to exactly one OS window** at creation time.
/// This binding cannot change - the surface will always render to that
/// specific window. This means:
///
/// - Window A's surface can ONLY render to Window A
/// - Window B's surface can ONLY render to Window B
/// - There is no way for Window A to accidentally draw on Window B
///
/// Even though all surfaces share the same GPU device and command queue
/// (for efficiency), the destination is determined by which surface's
/// swap chain texture you're drawing to.
///
/// ```text
/// Window A (800x600)          Window B (1920x1080)
/// ┌─────────────────┐         ┌─────────────────────────┐
/// │                 │         │                         │
/// │  Surface A      │         │  Surface B              │
/// │  (own textures) │         │  (own textures)         │
/// │                 │         │                         │
/// └─────────────────┘         └─────────────────────────┘
///         ▲                            ▲
///         │                            │
///    render() only             render() only
///    affects this              affects this
/// ```
///
/// # Responsibilities
///
/// - Managing the wgpu surface and swap chain configuration
/// - Handling window resize events (swap chain must match window size)
/// - Acquiring frames for rendering
/// - Presenting rendered frames to the window
///
/// # Swap Chain & Resizing
///
/// The "swap chain" is a set of textures that the GPU renders to. When the
/// window is resized, these textures must be recreated to match the new size:
///
/// 1. OS sends `WindowEvent::Resized` to our event loop
/// 2. Event loop calls `surface.resize(new_width, new_height)`
/// 3. Surface reconfigures its swap chain with new dimensions
/// 4. Next `render()` call uses correctly-sized textures
///
/// The swap chain uses:
/// - **VSync**: `AutoVsync` mode for smooth presentation
/// - **Format**: sRGB preferred for correct color reproduction
/// - **Frame latency**: [`LatencyProfile::frame_latency`] of the configured mode
///
/// # Example
///
/// ```ignore
/// // Create a surface for a window
/// let surface = WindowSurface::new(
///     &graphics_context,
///     window.clone(),
///     LatencyProfile::default(),
///     background,
/// );
///
/// // Handle resize (called from WindowEvent::Resized handler)
/// surface.resize(new_width, new_height);
///
/// // Render a frame
/// surface.render();
/// ```
pub struct WindowSurface {
    /// The drawable `acquire_frame` took ahead of its snapshot, or why that
    /// acquire failed (V1-D12). The next render call consumes it. A resize,
    /// a reconfigure or an empty-damage skip drops it unpresented, which
    /// discards it back to the swapchain. Declared first so that it drops
    /// before `surface`.
    acquired: Option<Result<wgpu::SurfaceTexture, SlotOutcome>>,

    /// The wgpu surface representing the window's drawable area.
    ///
    /// The surface is the connection between wgpu and the windowing system,
    /// allowing rendered content to be displayed in the window.
    ///
    /// # Isolation Guarantee
    ///
    /// This surface is permanently bound to one specific OS window (set at
    /// creation time: on macOS on the window's own Metal layer, elsewhere
    /// via `instance.create_surface(window)`). The binding is immutable -
    /// you cannot redirect this surface to render to a different window.
    /// This guarantees that rendering operations on this surface will only
    /// ever affect the window it was created for.
    surface: Surface<'static>,

    /// The window, kept at least as long as `surface` (declared after it):
    /// a surface on the window's own layer does not hold it, and wgpu's
    /// acquire reads the layer's view.
    #[cfg(target_os = "macos")]
    _window: Arc<Window>,

    /// What the window's layer shares with this thread: its drawables'
    /// presented times, and the id of the drawable each acquire returned.
    #[cfg(target_os = "macos")]
    drawable_tap: Arc<super::metal_layer::DrawableTap>,

    /// Where this thread's reads of the tap's ring stand.
    #[cfg(target_os = "macos")]
    presented_reader: kui_frame::PresentedReader,

    /// The drawable this thread holds, and the ones it dropped unpresented.
    #[cfg(target_os = "macos")]
    drawable_book: super::metal_layer::DrawableBook,

    /// Converts the presented readings' host time to instants; resampled
    /// once a second, when a reading finds it stale.
    #[cfg(target_os = "macos")]
    host_clock: kui_frame::vsync::macos::host_time::HostClock,

    /// Current configuration for the swap chain.
    ///
    /// Contains the surface size, format, and presentation settings.
    /// Updated when the window is resized.
    config: SurfaceConfiguration,

    /// Reference to the shared GPU device.
    ///
    /// Used for reconfiguring the surface on resize and creating
    /// command encoders for rendering.
    device: Arc<Device>,

    /// Reference to the shared command queue.
    ///
    /// Used for submitting render commands to the GPU.
    queue: Arc<Queue>,

    /// GPU renderer for primitives.
    renderer: UnifiedRenderer,

    /// Retained framebuffer used for correct partial-damage presentation.
    retained_frame: Option<RetainedFrame>,

    /// Whether the surface supports copying the retained frame to the swapchain.
    retained_presentation: bool,

    /// `true` when the wgpu-queried capability list includes
    /// `PresentMode::Immediate`. Captured at construction time and used by
    /// adaptive present-mode logic to short-circuit a reconfigure when
    /// Immediate is not even an option on this backend.
    supports_immediate: bool,

    /// Present modes advertised by this surface. Captured at construction
    /// and exposed via `available_present_modes()` for diagnostics.
    available_present_modes: Vec<PresentMode>,

    /// Turns a requested present mode into the configured mode and frame
    /// latency (V1-D13, V1-D15).
    present_policy: PresentPolicy,

    /// Reusable storage for sparse retained DisplayList replay.
    display_list_replay_scratch: DisplayListReplayScratch,

    /// Reusable storage for retained-frame sparse damage preparation.
    retained_render_scratch: RetainedRenderScratch,

    /// The GPU-completion sentinels of this surface's frames (G-time).
    gpu_completion: GpuCompletion,

    /// The window's background (`WindowOptions::background`): the colour
    /// of the Metal layer, and of every clear and damage clear.
    background: Color,

    /// `background` in linear light, for the render passes that clear.
    clear_color: wgpu::Color,
}

/// Primitive stream for one frame in either ownership mode (audit
/// C-017).
///
/// `Slice` and `Replay` serve the public borrowed entries unchanged.
/// `Owned` is the render-thread present-submission path: the frame's own buffer is
/// handed in mutably so the sparse-damage-with-slices branch of
/// [`WindowSurface::render_retained_frame`] can splice the damage
/// clears into it in place instead of re-cloning the full stream into
/// scratch — the third of the per-frame stream copies the audit
/// flagged. Implements [`PrimitiveSource`] itself so every non-splicing
/// branch renders it like any other source.
enum FrameStream<'a> {
    /// Borrowed contiguous stream (public slice entries).
    Slice(&'a [Primitive]),
    /// Sparse retained display-list replay (never carries slices).
    Replay(&'a DisplayListReplay<'a>),
    /// Frame-owned buffer from the render-thread present-submission path.
    Owned(&'a mut Vec<Primitive>),
}

impl PrimitiveSource for FrameStream<'_> {
    #[inline]
    fn as_slice(&self) -> Option<&[Primitive]> {
        match self {
            Self::Slice(primitives) => Some(primitives),
            Self::Replay(replay) => replay.as_slice(),
            Self::Owned(primitives) => Some(primitives),
        }
    }

    #[inline]
    fn visit_primitives(&self, visitor: &mut dyn FnMut(&Primitive)) {
        match self {
            Self::Slice(primitives) => primitives.visit_primitives(visitor),
            Self::Replay(replay) => replay.visit_primitives(visitor),
            Self::Owned(primitives) => primitives.as_slice().visit_primitives(visitor),
        }
    }
}

struct RetainedFrame {
    texture: Texture,
    width: u32,
    height: u32,
}

impl RetainedFrame {
    fn new(device: &Device, format: TextureFormat, width: u32, height: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kui_retained_frame"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Self {
            texture,
            width,
            height,
        }
    }

    #[inline]
    const fn matches_size(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }
}

/// Reusable CPU-side storage for retained-frame partial damage rendering.
///
/// Sparse retained presentation needs physical damage scissors, damage-clear
/// primitives, and sometimes shifted boundary slices / scoped primitive streams.
/// Keeping those buffers on the surface avoids per-frame allocation churn before
/// the renderer even starts tessellation.
#[derive(Debug, Default)]
pub struct RetainedRenderScratch {
    physical_damage: Vec<Rect>,
    clear_primitives: Vec<Primitive>,
    scoped_primitives: Vec<Primitive>,
    shifted_slices: Vec<BoundarySlice>,
}

impl RetainedRenderScratch {
    /// Create empty retained-render scratch storage.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            physical_damage: Vec::new(),
            clear_primitives: Vec::new(),
            scoped_primitives: Vec::new(),
            shifted_slices: Vec::new(),
        }
    }

    /// Prepare sparse damage buffers while retaining existing capacity. The
    /// damage clears paint the window's `background`.
    pub fn prepare_sparse_damage(
        &mut self,
        damage: &DamageRegion,
        scale_factor: f32,
        background: Color,
    ) {
        self.physical_damage.clear();
        self.clear_primitives.clear();
        self.scoped_primitives.clear();
        self.shifted_slices.clear();

        self.physical_damage.extend(
            damage
                .rects()
                .iter()
                .map(|rect| logical_to_physical_damage(*rect, scale_factor)),
        );
        self.clear_primitives.extend(
            damage
                .rects()
                .iter()
                .map(|rect| clear_damage_primitive(*rect, background)),
        );
    }

    /// Physical damage rects prepared by the last sparse damage pass.
    #[inline]
    #[must_use]
    pub fn physical_damage(&self) -> &[Rect] {
        &self.physical_damage
    }

    /// Damage-clear primitives prepared by the last sparse damage pass.
    #[inline]
    #[must_use]
    pub fn clear_primitives(&self) -> &[Primitive] {
        &self.clear_primitives
    }

    fn set_scoped_primitives(&mut self, primitives: &[Primitive]) {
        self.scoped_primitives.clear();
        self.scoped_primitives
            .reserve(self.clear_primitives.len() + primitives.len());
        self.scoped_primitives
            .extend_from_slice(&self.clear_primitives);
        self.scoped_primitives.extend_from_slice(primitives);
    }

    /// Prepend the prepared damage clears into the frame's OWN primitive
    /// buffer (audit C-017). Owned-stream counterpart of
    /// [`Self::set_scoped_primitives`], which builds the same combined
    /// stream (clears ++ recorded primitives) by re-cloning the full
    /// stream into scratch — recursive for `Primitive::Group` children,
    /// i.e. every clipped subtree, every sparse boundary frame. The
    /// splice shifts the existing elements in place instead: no
    /// per-primitive clone (the clears themselves are heap-free solid
    /// rects), no allocation once the buffer has headroom, and the
    /// headroom persists because the buffer circulates through the
    /// mailbox shell pool.
    fn splice_damage_clears_into(&self, primitives: &mut Vec<Primitive>) {
        primitives.splice(0..0, self.clear_primitives.iter().cloned());
    }

    fn scoped_primitives(&self) -> &[Primitive] {
        &self.scoped_primitives
    }

    fn set_shifted_slices(&mut self, boundary_slices: &[BoundarySlice]) {
        self.shifted_slices.clear();
        self.shifted_slices.reserve(boundary_slices.len());
        let shift = self.clear_primitives.len();
        for slice in boundary_slices {
            // Only the range moves. The slice stays the same boundary,
            // the same capture and the same annotation.
            self.shifted_slices.push(BoundarySlice {
                start: slice.start + shift,
                end: slice.end + shift,
                ..*slice
            });
        }
    }

    fn shifted_slices(&self) -> &[BoundarySlice] {
        &self.shifted_slices
    }

    #[cfg(test)]
    fn capacities(&self) -> (usize, usize) {
        (
            self.physical_damage.capacity(),
            self.clear_primitives.capacity(),
        )
    }
}

impl WindowSurface {
    /// Creates a new rendering surface for the given window.
    ///
    /// This initializes the wgpu surface, queries its capabilities,
    /// selects an appropriate format, and configures the swap chain.
    ///
    /// # Arguments
    ///
    /// * `context` - The shared graphics context
    /// * `window` - The window to create a surface for (wrapped in `Arc`)
    /// * `latency_profile` - Picks low-latency present modes and the frame latency
    ///
    /// # Surface Format Selection
    ///
    /// The surface format is selected with preference for sRGB formats
    /// to ensure correct color reproduction. If no sRGB format is available,
    /// the first supported format is used as a fallback.
    ///
    /// # Panics
    ///
    /// Panics if surface creation fails (e.g., incompatible window handle).
    ///
    /// # Example
    ///
    /// ```ignore
    /// let window = Arc::new(event_loop.create_window(attrs)?);
    /// let surface = WindowSurface::new(
    ///     &context,
    ///     window,
    ///     LatencyProfile::default(),
    ///     background,
    /// );
    /// ```
    pub fn new(
        context: &GraphicsContext,
        window: Arc<Window>,
        latency_profile: LatencyProfile,
        background: Color,
    ) -> Self {
        let low_latency = latency_profile.low_latency_present_mode();
        let size = window.inner_size();

        // On macOS the surface goes on the window's own Metal layer, which
        // reports its drawables' presented times, in every build.
        #[cfg(target_os = "macos")]
        let drawable_tap = super::metal_layer::DrawableTap::new();
        #[cfg(target_os = "macos")]
        let tap = Some(Arc::clone(&drawable_tap));
        #[cfg(target_os = "macos")]
        let surface = super::metal_layer::create_window_surface(&context.instance, &window, tap)
            .expect("Failed to create surface");
        #[cfg(not(target_os = "macos"))]
        let surface = context
            .instance
            .create_surface(window)
            .expect("Failed to create surface");

        // Query surface capabilities for this adapter
        let caps = surface.get_capabilities(&context.adapter);

        // Prefer sRGB format for correct color reproduction
        let format = caps
            .formats
            .iter()
            .find(|f| f.is_srgb())
            .copied()
            .unwrap_or(caps.formats[0]);
        // The device's pipeline set has built (or is building) the guessed
        // format since the device was created; a different one is recorded
        // with a warning and queued now.
        context.pipelines.note_surface_format(format);

        // Determine whether Immediate is available (captured for later adaptive logic).
        let supports_immediate = caps.present_modes.contains(&PresentMode::Immediate);
        let available_present_modes = caps.present_modes.clone();

        // Select the present mode from the low-latency preference and the
        // surface's modes, then take its frame latency from the latency
        // profile (V1-D13). A devtools present-mode override wins over both
        // (V1-D15).
        let present_policy = PresentPolicy {
            latency_profile,
            #[cfg(feature = "devtools")]
            forced: crate::devtools::PresentModeOverride::from_env().filter(|forced| {
                let supported = caps.present_modes.contains(&forced.present_config().0);
                if supported {
                    warn!(?forced, "devtools present-mode override active");
                } else {
                    warn!(
                        ?forced,
                        "devtools present-mode override names a mode this surface does not advertise; ignoring it"
                    );
                }
                supported
            }),
        };
        let (present_mode, frame_latency) =
            present_policy.resolve(select_present_mode(&caps.present_modes, low_latency));

        let (surface_usage, retained_presentation) = surface_usage_for_caps(caps.usages);
        if !retained_presentation {
            warn!(
                ?caps.usages,
                "Surface does not support COPY_DST; falling back to full direct presentation"
            );
        }

        // Configure the swap chain
        let config = SurfaceConfiguration {
            // Keep usage within adapter/surface capabilities. COPY_DST enables
            // retained-frame presentation; when unavailable we fall back to
            // full direct rendering.
            usage: surface_usage,
            // Selected texture format
            format,
            // `Auto` resolves to `Srgb` for non-fp16 formats and is
            // supported for every format in `caps.formats`. Since
            // wgpu-hal 30.0.2 `Srgb` sets the Metal layer's colour space
            // to sRGB, so Core Animation colour-matches the frames to the
            // display (docs/MIGRATION-v2.md, "dependencies (DEP-1)").
            color_space: SurfaceColorSpace::Auto,
            // Initial size (clamped to at least 1x1)
            width: size.width.max(1),
            height: size.height.max(1),
            // Present mode based on low-latency setting
            present_mode,
            // Use the first supported alpha mode
            alpha_mode: caps.alpha_modes[0],
            // No additional view formats needed
            view_formats: vec![],
            // Frame latency from the latency profile (V1-D13): 1 under
            // every mode since sitting 2, 2026-11-18.
            desired_maximum_frame_latency: frame_latency,
        };

        surface.configure(&context.device, &config);

        // The layer shows the window's background wherever no drawable
        // covers it: before the first frame, and beside the last frame during
        // a live resize, which the top-left gravity crops or reveals instead
        // of stretching.
        #[cfg(target_os = "macos")]
        if !super::metal_layer::configure_layer(&surface, background) {
            tracing::debug!(
                "the window surface is not Metal; its layer keeps the default background and gravity"
            );
        }

        // The renderer clones its pipelines out of the device's set: it
        // compiles nothing once the set has built this format.
        let renderer = UnifiedRenderer::with_pipelines(
            &context.pipelines,
            context.queue.clone(),
            format,
            context.text_system.clone(),
            context.gpu_errors.clone(),
        );

        Self {
            acquired: None,
            surface,
            #[cfg(target_os = "macos")]
            _window: window,
            #[cfg(target_os = "macos")]
            drawable_tap,
            #[cfg(target_os = "macos")]
            presented_reader: kui_frame::PresentedReader::new(),
            #[cfg(target_os = "macos")]
            drawable_book: super::metal_layer::DrawableBook::new(),
            #[cfg(target_os = "macos")]
            host_clock: kui_frame::vsync::macos::host_time::HostClock::sample(),
            config,
            device: context.device.clone(),
            queue: context.queue.clone(),
            renderer,
            retained_frame: None,
            retained_presentation,
            supports_immediate,
            available_present_modes,
            present_policy,
            display_list_replay_scratch: DisplayListReplayScratch::new(),
            retained_render_scratch: RetainedRenderScratch::new(),
            gpu_completion: GpuCompletion::new(&context.queue),
            background,
            clear_color: linear_clear_color(background),
        }
    }

    /// Resizes the surface to match a new window size.
    ///
    /// This should be called whenever the window is resized to update
    /// the swap chain dimensions. The surface is reconfigured with the
    /// new size while preserving other settings.
    ///
    /// # What Happens During Resize
    ///
    /// When you resize a window, the swap chain textures become invalid
    /// because they're the wrong size. This method:
    ///
    /// 1. Updates the internal configuration with new dimensions
    /// 2. Calls `surface.configure()` which:
    ///    - Releases the old swap chain textures
    ///    - Allocates new textures matching the new size
    ///    - Configures the GPU to render at the new resolution
    ///
    /// ```text
    /// Before resize:              After resize:
    /// ┌──────────┐                ┌────────────────────┐
    /// │ 800x600  │   ────────►    │     1200x900       │
    /// │ textures │                │     textures       │
    /// └──────────┘                └────────────────────┘
    /// ```
    ///
    /// # Arguments
    ///
    /// * `width` - New width in physical pixels
    /// * `height` - New height in physical pixels
    ///
    /// # Note
    ///
    /// Zero-sized dimensions are ignored to prevent invalid surface
    /// configurations. This can happen during window minimization.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // In window resize handler (event_loop.rs)
    /// WindowEvent::Resized(size) => {
    ///     surface.resize(size.width, size.height);
    /// }
    /// ```
    pub fn resize(&mut self, width: u32, height: u32) {
        // Ignore zero-sized resize (happens when window is minimized)
        if width > 0 && height > 0 {
            self.drop_acquired();
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
            self.retained_frame = None;
        }
    }

    /// Returns the texture format used by this surface.
    ///
    /// This is needed when creating render pipelines or textures that
    /// will be rendered to this surface.
    ///
    /// # Returns
    ///
    /// The `TextureFormat` of the surface's swap chain textures.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let format = surface.format();
    /// let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
    ///     fragment: Some(FragmentState {
    ///         targets: &[Some(ColorTargetState {
    ///             format,
    ///             ..Default::default()
    ///         })],
    ///         ..
    ///     }),
    ///     ..
    /// });
    /// ```
    pub fn format(&self) -> TextureFormat {
        self.config.format
    }

    /// Apply a requested present mode, at the frame latency its
    /// [`LatencyProfile`] gives it (V1-D13).
    ///
    /// Returns whether the surface was reconfigured. A change of mode or
    /// latency reconfigures the swapchain and drops the retained frame; an
    /// unchanged configuration is a no-op. In devtools builds a
    /// `KUI_PRESENT_MODE_OVERRIDE` wins over the request.
    pub fn reconfigure_present_mode(&mut self, requested: PresentMode) -> bool {
        let (present_mode, frame_latency) = self.present_policy.resolve(requested);
        if self.config.present_mode == present_mode
            && self.config.desired_maximum_frame_latency == frame_latency
        {
            return false;
        }
        self.drop_acquired();
        self.config.present_mode = present_mode;
        self.config.desired_maximum_frame_latency = frame_latency;
        self.surface.configure(&self.device, &self.config);
        self.retained_frame = None;
        true
    }

    /// Current configured present mode. Exposed for diagnostics and the
    /// render thread's readings.
    #[inline]
    #[must_use]
    pub const fn present_mode(&self) -> PresentMode {
        self.config.present_mode
    }

    /// Current configured `desired_maximum_frame_latency`: with the
    /// display, what the learned latch reserve (L5) is kept for.
    #[inline]
    #[must_use]
    pub const fn frame_latency(&self) -> u32 {
        self.config.desired_maximum_frame_latency
    }

    /// `true` when the surface's capabilities advertise `PresentMode::Immediate`.
    ///
    /// Captured at construction from the wgpu-queried capability list. Used
    /// by adaptive present-mode logic to know if Immediate is even an option
    /// on this backend before deciding to switch to it.
    #[inline]
    #[must_use]
    pub const fn supports_immediate(&self) -> bool {
        self.supports_immediate
    }

    /// The list of present modes available at surface-creation time.
    ///
    /// For diagnostics.
    ///
    /// The returned slice reflects caps at construction; the set does not
    /// change across the lifetime of a surface on the same adapter.
    #[inline]
    #[must_use]
    pub fn available_present_modes(&self) -> &[PresentMode] {
        &self.available_present_modes
    }

    /// Renders a frame to the surface.
    ///
    /// This method performs a complete render cycle:
    /// 1. Acquires the next swap chain texture
    /// 2. Creates a command encoder
    /// 3. Begins a render pass that clears to the window's background
    /// 4. Submits commands to the GPU
    /// 5. Presents the frame to the window
    ///
    /// # Error Handling
    ///
    /// Surface errors are handled gracefully:
    /// - **Lost/Outdated**: Surface is reconfigured automatically
    /// - **OutOfMemory/Other**: Error is logged, frame is skipped
    /// - **Timeout**: Error is logged, frame is skipped
    ///
    /// # Performance
    ///
    /// This method may block waiting for a swap chain texture if all
    /// textures are in use (frame latency exceeded). The `AutoVsync`
    /// present mode also synchronizes with the display refresh rate.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Called on RedrawRequested event
    /// if let Some(entry) = windows.get(id) {
    ///     entry.surface.render();
    /// }
    /// ```
    pub fn render(&mut self) -> SurfaceFrameOutcome {
        self.retained_frame = None;
        self.drop_acquired();

        // Acquire the next frame from the swap chain
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                self.note_acquired();
                frame
            }
            // Surface needs reconfiguration (e.g., after resize race)
            wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return SurfaceFrameOutcome::skipped(SlotOutcome::SurfaceLost);
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return SurfaceFrameOutcome::skipped(SlotOutcome::SurfaceOutdated);
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                error!("Surface timeout");
                return SurfaceFrameOutcome::skipped(SlotOutcome::AcquireTimeout);
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                return SurfaceFrameOutcome::skipped(SlotOutcome::Occluded);
            }
            // Retried as a lost surface: the next acquire may succeed.
            wgpu::CurrentSurfaceTexture::Validation => {
                error!("Surface validation error");
                return SurfaceFrameOutcome::skipped(SlotOutcome::SurfaceLost);
            }
        };

        // Create a view into the swap chain texture
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        // Create command encoder for this frame
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render_encoder"),
            });

        // Begin render pass that clears to the background color
        {
            let _render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clear_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(self.clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // Render pass ends when _render_pass is dropped
        }

        // Submit commands and present
        self.queue.submit(std::iter::once(encoder.finish()));
        self.queue.present(frame);
        SurfaceFrameOutcome::submitted(RenderStageStamps::new())
            .with_drawable(self.presented_drawable())
    }

    /// Renders primitives to the surface.
    ///
    /// This method performs a complete render cycle with primitives:
    /// 1. Acquires the next swap chain texture
    /// 2. Renders changed pixels into the retained framebuffer
    /// 3. Copies the retained framebuffer to the swap chain texture
    /// 4. Presents the frame to the window
    ///
    /// # Arguments
    ///
    /// * `primitives` - The list of primitives to render
    /// * `scale_factor` - The window scale factor for HiDPI rendering
    ///
    /// # Error Handling
    ///
    /// Surface errors are handled gracefully (same as `render()`).
    ///
    /// # Example
    ///
    /// ```ignore
    /// let primitives = ctx.into_primitives();
    /// surface.render_primitives(&primitives, 2.0);
    /// ```
    pub fn render_primitives(
        &mut self,
        primitives: &[Primitive],
        scale_factor: f32,
    ) -> SurfaceFrameOutcome {
        self.render_primitives_with_damage(primitives, scale_factor, None, &[])
    }

    /// Renders a retained display list through the existing primitive renderer.
    ///
    /// This is the initial DisplayList bridge: the surface accepts retained
    /// display-list input while the renderer backend still consumes primitive
    /// streams.
    pub fn render_display_list(
        &mut self,
        display_list: &DisplayList,
        scale_factor: f32,
    ) -> SurfaceFrameOutcome {
        self.render_primitives(display_list.primitives(), scale_factor)
    }

    /// Renders only display-list ops intersecting sparse damage rectangles.
    ///
    /// Boundary slices are intentionally not forwarded here. Sparse
    /// DisplayList replay has already filtered paint ops by damage, while
    /// boundary slices are indexed against the full primitive stream.
    pub fn render_display_list_with_damage(
        &mut self,
        display_list: &DisplayList,
        scale_factor: f32,
        damage: Option<&DamageRegion>,
    ) -> SurfaceFrameOutcome {
        if let Some(damage) = damage {
            let retained_width = self.config.width.max(1);
            let retained_height = self.config.height.max(1);
            let retained_recreated = self
                .retained_frame
                .as_ref()
                .is_none_or(|frame| !frame.matches_size(retained_width, retained_height));
            let logical_viewport =
                logical_viewport_for_physical(self.config.width, self.config.height, scale_factor);
            if !should_replay_sparse_display_list(
                self.retained_presentation,
                retained_recreated,
                damage,
                logical_viewport,
            ) {
                return self.render_primitives_with_damage(
                    display_list.primitives(),
                    scale_factor,
                    Some(damage),
                    &[],
                );
            }

            let mut scratch = std::mem::take(&mut self.display_list_replay_scratch);
            let outcome = {
                let replay =
                    display_list.replay_intersecting_refs_into(damage.rects(), &mut scratch);
                self.render_display_list_replay_with_damage(&replay, scale_factor, Some(damage))
            };
            self.display_list_replay_scratch = scratch;
            outcome
        } else {
            self.render_display_list(display_list, scale_factor)
        }
    }

    /// Render primitives constrained to an optional logical damage rectangle.
    ///
    /// `boundary_slices` carries per-`RepaintBoundary` annotations from the
    /// framework's primitive recording (see
    /// [`RecordedPrimitives::boundary_slices`][crate::render::RecordedPrimitives::boundary_slices]).
    /// The unified renderer uses them to short-circuit tessellation for
    /// cached-and-unchanged boundary slices. Pass `&[]` for non-boundary
    /// scenes.
    pub fn render_primitives_with_damage(
        &mut self,
        primitives: &[Primitive],
        scale_factor: f32,
        damage: Option<&DamageRegion>,
        boundary_slices: &[BoundarySlice],
    ) -> SurfaceFrameOutcome {
        self.render_frame_stream_with_damage(
            FrameStream::Slice(primitives),
            scale_factor,
            damage,
            boundary_slices,
            RenderStageStamps::new(),
            None,
        )
    }

    /// Owned-stream variant of [`Self::render_primitives_with_damage`]
    /// (audit C-017): the caller hands the frame's own primitive buffer,
    /// so the sparse-damage-with-slices path can splice the damage
    /// clears into it in place instead of re-cloning the full stream
    /// into scratch. The buffer may come back with the clears prepended
    /// — the frame is spent after present and the shell recycler clears
    /// it before reuse. This is the render-thread present-submission path; the
    /// borrowed entry remains for callers that only hold a slice.
    pub fn render_frame_primitives_with_damage(
        &mut self,
        primitives: &mut Vec<Primitive>,
        scale_factor: f32,
        damage: Option<&DamageRegion>,
        boundary_slices: &[BoundarySlice],
    ) -> SurfaceFrameOutcome {
        self.render_frame_primitives_with_damage_stamped(
            primitives,
            scale_factor,
            damage,
            boundary_slices,
            RenderStageStamps::new(),
            None,
        )
    }

    /// [`Self::render_frame_primitives_with_damage`], carrying the stage
    /// stamps the caller already took (the compositor's damage-diff stamp),
    /// so that the outcome reports every render-thread stage, and the id of
    /// the frame, which its GPU sentinel carries back with its cost. A
    /// present with no frame id (`None`) measures the GPU's time and names
    /// no frame.
    pub(crate) fn render_frame_primitives_with_damage_stamped(
        &mut self,
        primitives: &mut Vec<Primitive>,
        scale_factor: f32,
        damage: Option<&DamageRegion>,
        boundary_slices: &[BoundarySlice],
        stamps: RenderStageStamps,
        frame_id: Option<u64>,
    ) -> SurfaceFrameOutcome {
        self.render_frame_stream_with_damage(
            FrameStream::Owned(primitives),
            scale_factor,
            damage,
            boundary_slices,
            stamps,
            frame_id,
        )
    }

    fn render_display_list_replay_with_damage(
        &mut self,
        replay: &DisplayListReplay<'_>,
        scale_factor: f32,
        damage: Option<&DamageRegion>,
    ) -> SurfaceFrameOutcome {
        self.render_frame_stream_with_damage(
            FrameStream::Replay(replay),
            scale_factor,
            damage,
            &[],
            RenderStageStamps::new(),
            None,
        )
    }

    fn render_frame_stream_with_damage(
        &mut self,
        stream: FrameStream<'_>,
        scale_factor: f32,
        damage: Option<&DamageRegion>,
        boundary_slices: &[BoundarySlice],
        mut stamps: RenderStageStamps,
        frame_id: Option<u64>,
    ) -> SurfaceFrameOutcome {
        // Use the drawable `acquire_frame` held for this frame (V1-D12), or
        // acquire now, once: a rider still on the snapshot after the loop's
        // late-rider rounds reconfigured the surface and dropped it.
        let frame = match self.acquired.take() {
            Some(Ok(frame)) => frame,
            Some(Err(reason)) => return SurfaceFrameOutcome::skipped_with(reason, stamps),
            None => match self.acquire_next_frame() {
                Ok(frame) => {
                    stamps.mark_acquired();
                    frame
                }
                Err(reason) => return SurfaceFrameOutcome::skipped_with(reason, stamps),
            },
        };

        let encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render_encoder"),
            });

        if !self.retained_presentation {
            return self.render_non_retained_frame(
                frame,
                &stream,
                scale_factor,
                boundary_slices,
                encoder,
                stamps,
                frame_id,
            );
        }

        self.render_retained_frame(
            frame,
            stream,
            scale_factor,
            damage,
            boundary_slices,
            encoder,
            stamps,
            frame_id,
        )
    }

    /// Acquire the next swap-chain frame. Lost and Outdated reconfigure the
    /// surface; Timeout and Validation log; Occluded is silent. Each failure
    /// returns the slot's outcome, which says whether a retry can succeed
    /// ([`SlotOutcome::is_transient`]).
    fn acquire_next_frame(&mut self) -> Result<wgpu::SurfaceTexture, SlotOutcome> {
        // `get_current_texture` is the swap-chain back-buffer acquire. In a
        // vsync present mode (Fifo / AutoVsync) this is where the GPU paces
        // the producer: it blocks until a buffer is free.

        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                self.note_acquired();
                Ok(frame)
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                Err(SlotOutcome::SurfaceLost)
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                Err(SlotOutcome::SurfaceOutdated)
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                error!("Surface timeout");
                Err(SlotOutcome::AcquireTimeout)
            }
            wgpu::CurrentSurfaceTexture::Occluded => Err(SlotOutcome::Occluded),
            // Retried as a lost surface: the next acquire may succeed.
            wgpu::CurrentSurfaceTexture::Validation => {
                error!("Surface validation error");
                Err(SlotOutcome::SurfaceLost)
            }
        }
    }

    /// Acquire the drawable for the next frame ahead of its snapshot
    /// (V1-D12). Under Fifo this blocks until the swapchain frees a
    /// drawable. The drawable, or the reason the acquire failed, is held for
    /// the next render call. A held one makes this a no-op. `stamps` gets
    /// the acquire stage.
    pub(crate) fn acquire_frame(&mut self, stamps: &mut RenderStageStamps) {
        if self.acquired.is_some() {
            return;
        }
        // A rig's planted drawable wait, after the take and the check.
        #[cfg(feature = "testing")]
        crate::window::injector::spin_planted_drawable_wait();
        let acquired = self.acquire_next_frame();
        if acquired.is_ok() {
            stamps.mark_acquired();
            // A rig's planted drawing work, after the acquire stamp.
            #[cfg(feature = "testing")]
            crate::window::injector::spin_planted_drawing_work();
        }
        self.acquired = Some(acquired);
    }

    /// Take the outcome of a held acquire that failed, if it did.
    pub(crate) fn take_acquire_failure(&mut self) -> Option<SlotOutcome> {
        let Some(Err(reason)) = self.acquired.as_ref() else {
            return None;
        };
        let reason = *reason;
        self.acquired = None;
        Some(reason)
    }

    /// Drop a held drawable without presenting it. wgpu discards it back to
    /// the swapchain.
    pub(crate) fn discard_acquired(&mut self) {
        self.drop_acquired();
    }

    /// Drop the held drawable, or the held acquire failure, without a
    /// present. The book remembers a dropped drawable: Metal reports it
    /// too, with no time (macOS).
    fn drop_acquired(&mut self) {
        self.acquired = None;
        #[cfg(target_os = "macos")]
        self.drawable_book.discard();
    }

    /// Book the drawable an acquire just returned: the layer's last
    /// acquire (macOS).
    #[inline]
    fn note_acquired(&mut self) {
        #[cfg(target_os = "macos")]
        self.drawable_book
            .acquired(self.drawable_tap.last_acquired());
    }

    /// Tell the renderer about a frame that was consumed but not rendered (a
    /// failed acquire, or empty damage), so that it drops the retained
    /// geometry of every boundary that frame re-captured.
    pub(crate) fn note_skipped_frame(&mut self, boundary_slices: &[BoundarySlice]) {
        self.renderer.note_skipped_frame(boundary_slices);
    }

    /// Take the renderer's skipped-primitive flag.
    pub(crate) fn take_skipped_primitive(&mut self) -> bool {
        self.renderer.take_skipped_primitive()
    }

    /// Install the window's Paint-frame request on the renderer.
    pub(crate) fn set_background(&mut self, background: Color) {
        self.background = background;
        self.clear_color = linear_clear_color(background);
    }

    pub(crate) fn set_repaint(&mut self, repaint: crate::render::Repaint) {
        self.renderer.set_repaint(repaint);
    }

    /// Submit a frame's commands, present it, and build its outcome; both
    /// frame paths end here. The submit-return instant is read for G-time
    /// before the present and the sentinel is committed after it, so the
    /// present call waits for neither, and the outcome's present-return
    /// instant is still read immediately after `Queue::present` returns.
    /// The host clock is read once more right after that instant, so the
    /// present call is measured on the clock the GPU cost is.
    fn submit_present(
        &mut self,
        frame: wgpu::SurfaceTexture,
        command_buffer: wgpu::CommandBuffer,
        mut stamps: RenderStageStamps,
        frame_id: Option<u64>,
    ) -> SurfaceFrameOutcome {
        self.queue.submit(std::iter::once(command_buffer));
        stamps.mark_submitted();
        let submitted_ns = GpuCompletion::submit_returned();
        self.queue.present(frame);
        let outcome = SurfaceFrameOutcome::submitted(stamps);
        let present_call =
            Duration::from_nanos(GpuCompletion::submit_returned().saturating_sub(submitted_ns));
        let outcome = outcome.with_present_call(present_call);
        let gpu_cost = self.gpu_completion.after_present(frame_id, submitted_ns);
        self.renderer.finalize_frame();
        let outcome = outcome.with_drawable(self.presented_drawable());
        #[cfg(not(feature = "metrics"))]
        let outcome = outcome.with_gpu_newest(self.gpu_completion.newest_tagged());
        #[cfg(feature = "metrics")]
        let outcome = outcome.with_gpu_completions(self.gpu_completion.completed());
        outcome.with_gpu_cost(gpu_cost)
    }

    /// Fast path: no retained scratch texture. Clears the swap-chain
    /// view, renders directly into it, and presents.
    #[allow(clippy::too_many_arguments)]
    fn render_non_retained_frame(
        &mut self,
        frame: wgpu::SurfaceTexture,
        source: &(impl PrimitiveSource + ?Sized),
        scale_factor: f32,
        boundary_slices: &[BoundarySlice],
        mut encoder: wgpu::CommandEncoder,
        mut stamps: RenderStageStamps,
        frame_id: Option<u64>,
    ) -> SurfaceFrameOutcome {
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        clear_retained_frame(&mut encoder, &view, self.clear_color);
        let viewport = Size::new(self.config.width as f32, self.config.height as f32);
        self.renderer.render_source(
            &mut encoder,
            &view,
            &frame.texture,
            source,
            viewport,
            scale_factor,
            None,
            boundary_slices,
        );
        let command_buffer = encoder.finish();
        stamps.mark_encoded();
        self.submit_present(frame, command_buffer, stamps, frame_id)
    }

    /// Retained path: keep a persistent off-screen texture so partial
    /// repaints accumulate frame-to-frame. Either prepends
    /// `clear_damage_primitive`s to scope rendering to the damage
    /// rects (and shifts boundary slice indices to match) or clears
    /// the retained view wholesale for a full repaint.
    ///
    /// The sparse-damage-with-slices branch needs the combined stream
    /// (clears ++ primitives) contiguous because slice ranges index it:
    /// an [`FrameStream::Owned`] frame splices the clears into its own
    /// buffer in place (audit C-017); a borrowed one still pays the
    /// legacy full-stream clone into scratch.
    #[allow(clippy::too_many_arguments)]
    fn render_retained_frame(
        &mut self,
        frame: wgpu::SurfaceTexture,
        mut stream: FrameStream<'_>,
        scale_factor: f32,
        damage: Option<&DamageRegion>,
        boundary_slices: &[BoundarySlice],
        mut encoder: wgpu::CommandEncoder,
        mut stamps: RenderStageStamps,
        frame_id: Option<u64>,
    ) -> SurfaceFrameOutcome {
        let retained_recreated = self.ensure_retained_frame();
        let retained = self
            .retained_frame
            .as_ref()
            .expect("retained frame should exist before primitive rendering");
        let retained_view = retained
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let physical_viewport = Size::new(self.config.width as f32, self.config.height as f32);
        let logical_viewport =
            logical_viewport_for_physical(self.config.width, self.config.height, scale_factor);
        let force_full_render =
            should_render_full_retained_frame(retained_recreated, damage, logical_viewport);
        let mut scratch = std::mem::take(&mut self.retained_render_scratch);
        if let Some(damage) = damage
            && !force_full_render
        {
            scratch.prepare_sparse_damage(damage, scale_factor, self.background);

            if boundary_slices.is_empty() {
                let scoped_source =
                    PrependedPrimitiveSource::new(scratch.clear_primitives(), &stream);
                self.renderer.render_source(
                    &mut encoder,
                    &retained_view,
                    &retained.texture,
                    &scoped_source,
                    physical_viewport,
                    scale_factor,
                    Some(scratch.physical_damage()),
                    &[],
                );
            } else {
                scratch.set_shifted_slices(boundary_slices);
                let combined: &[Primitive] = match &mut stream {
                    // audit C-017: the frame owns its buffer — shift the
                    // clears in, no full-stream clone.
                    FrameStream::Owned(primitives) => {
                        scratch.splice_damage_clears_into(primitives);
                        primitives.as_slice()
                    }
                    borrowed => {
                        let primitives = borrowed
                            .as_slice()
                            .expect("boundary slices require a contiguous primitive slice");
                        scratch.set_scoped_primitives(primitives);
                        scratch.scoped_primitives()
                    }
                };

                self.renderer.render_source(
                    &mut encoder,
                    &retained_view,
                    &retained.texture,
                    combined,
                    physical_viewport,
                    scale_factor,
                    Some(scratch.physical_damage()),
                    scratch.shifted_slices(),
                );
            }
        } else {
            clear_retained_frame(&mut encoder, &retained_view, self.clear_color);
            self.renderer.render_source(
                &mut encoder,
                &retained_view,
                &retained.texture,
                &stream,
                physical_viewport,
                scale_factor,
                None,
                boundary_slices,
            );
        }
        self.retained_render_scratch = scratch;

        copy_retained_frame_to_surface(&mut encoder, retained, &frame.texture);
        let command_buffer = encoder.finish();
        stamps.mark_encoded();
        self.submit_present(frame, command_buffer, stamps, frame_id)
    }

    /// Returns the current surface size.
    #[inline]
    pub fn size(&self) -> Size {
        Size::new(self.config.width as f32, self.config.height as f32)
    }

    /// Get a TextMeasurer for use in layout.
    ///
    /// The TextMeasurer shares the underlying TextSystem with the renderer,
    /// allowing accurate text measurement during layout.
    pub fn text_measurer(&self) -> crate::text::TextMeasurer {
        self.renderer.text_measurer()
    }

    /// Begin the render stage of the frame about to be rendered (V1-D18):
    /// boundary population in it is bounded by `budget`, the render-stage
    /// budget r(T) of its refresh period, counted from `started`, the
    /// frame's render stage start (PF-15): the end of the render thread's
    /// selection less the check's own time
    /// (`FrameSnapshot::render_started_at`).
    pub(crate) fn begin_render_stage(
        &mut self,
        budget: std::time::Duration,
        started: Option<std::time::Instant>,
    ) {
        self.renderer.begin_render_stage(budget, started);
    }

    /// The render work the renderer deferred in the frame just rendered,
    /// once.
    pub(crate) fn take_render_deferrals(&mut self) -> crate::render::RenderDeferrals {
        self.renderer.take_render_deferrals()
    }

    /// Tag this frame's timed passes with `frame_id` (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    pub(crate) fn begin_gpu_timing_frame(&mut self, frame_id: u64) {
        self.renderer.begin_gpu_timing_frame(frame_id);
    }

    /// Drop the GPU-timing tag of a frame skipped at acquire (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    pub(crate) fn cancel_gpu_timing_frame(&mut self) {
        self.renderer.cancel_gpu_timing_frame();
    }

    /// The drawable the frame just presented was acquired in: the one the
    /// book holds. `None` off macOS.
    #[inline]
    fn presented_drawable(&mut self) -> Option<u64> {
        #[cfg(target_os = "macos")]
        return self.drawable_book.presented();
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// The frames whose GPU sentinels finished since the last present, and
    /// the costs lost meanwhile ([`GpuCompletion::collect`]): the drawing
    /// thread reads them on its timed wake after a burst (`metrics`).
    #[cfg(feature = "metrics")]
    pub(crate) fn collect_gpu_completions(&mut self) -> GpuCompletions {
        self.gpu_completion.collect()
    }

    /// Hand each presented reading that arrived since the last call to
    /// `each`, in arrival order, and return how many the ring dropped
    /// unread meanwhile. Reads no clock, except to resample the host clock
    /// once a second; never allocates. Nothing arrives off macOS.
    pub(crate) fn drain_presented(&mut self, mut each: impl FnMut(DrawablePresented)) -> u64 {
        #[cfg(target_os = "macos")]
        {
            use kui_frame::vsync::macos::host_time::{HostClock, secs_to_host_ns};

            let dropped_before = self.presented_reader.dropped();
            let clock = &mut self.host_clock;
            let book = &mut self.drawable_book;
            self.drawable_tap
                .ring()
                .drain(&mut self.presented_reader, |entry| {
                    let at = entry.reading_host_s().map(|seconds| {
                        let host_ns = secs_to_host_ns(seconds);
                        if clock.is_stale_at_host_ns(host_ns) {
                            *clock = HostClock::sample();
                        }
                        clock.to_instant(host_ns)
                    });
                    each(DrawablePresented {
                        drawable_id: entry.drawable_id,
                        at,
                        discarded: book.take_discarded(entry.drawable_id),
                    });
                });
            self.presented_reader.dropped() - dropped_before
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &mut each;
            0
        }
    }

    /// Move finished main-pass GPU timings into `out` (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    pub(crate) fn drain_gpu_frame_timings(
        &mut self,
        out: &mut Vec<kui_frame::timings::GpuFrameTiming>,
    ) {
        self.renderer.drain_gpu_frame_timings(out);
    }

    /// Whether main-pass GPU timing is active (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    pub(crate) fn gpu_timing_status(&self) -> crate::metrics::GpuTimingStatus {
        self.renderer.gpu_timing_status()
    }

    fn ensure_retained_frame(&mut self) -> bool {
        let width = self.config.width.max(1);
        let height = self.config.height.max(1);
        if self
            .retained_frame
            .as_ref()
            .is_some_and(|frame| frame.matches_size(width, height))
        {
            return false;
        }

        self.retained_frame = Some(RetainedFrame::new(
            &self.device,
            self.config.format,
            width,
            height,
        ));
        true
    }
}

fn clear_retained_frame(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    clear_color: wgpu::Color,
) {
    let _render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("retained_frame_clear_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear_color),
                store: wgpu::StoreOp::Store,
            },
            depth_slice: None,
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
}

fn clear_damage_primitive(rect: Rect, background: Color) -> Primitive {
    Primitive::filled_rect(rect, background)
}

fn copy_retained_frame_to_surface(
    encoder: &mut wgpu::CommandEncoder,
    retained: &RetainedFrame,
    surface_texture: &Texture,
) {
    encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &retained.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyTextureInfo {
            texture: surface_texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width: retained.width,
            height: retained.height,
            depth_or_array_layers: 1,
        },
    );
}

fn surface_usage_for_caps(caps_usage: TextureUsages) -> (TextureUsages, bool) {
    let optional_copy_usage = TextureUsages::COPY_SRC | TextureUsages::COPY_DST;
    let usage = TextureUsages::RENDER_ATTACHMENT | (caps_usage & optional_copy_usage);
    (usage, usage.contains(TextureUsages::COPY_DST))
}

fn logical_viewport_for_physical(width: u32, height: u32, scale_factor: f32) -> Size {
    let scale_factor = scale_factor.max(f32::EPSILON);
    Size::new(width as f32 / scale_factor, height as f32 / scale_factor)
}

fn should_render_full_retained_frame(
    retained_recreated: bool,
    damage: Option<&DamageRegion>,
    logical_viewport: Size,
) -> bool {
    retained_recreated
        || damage.is_none()
        || damage.is_some_and(|damage| {
            damage.is_full_damage()
                || damage
                    .rects()
                    .iter()
                    .any(|rect| damage_covers_viewport(*rect, logical_viewport))
        })
}

fn should_replay_sparse_display_list(
    retained_presentation: bool,
    retained_recreated: bool,
    damage: &DamageRegion,
    logical_viewport: Size,
) -> bool {
    retained_presentation
        && !should_render_full_retained_frame(retained_recreated, Some(damage), logical_viewport)
}

fn damage_covers_viewport(rect: Rect, viewport: Size) -> bool {
    rect.left() <= 0.0
        && rect.top() <= 0.0
        && rect.right() >= viewport.width
        && rect.bottom() >= viewport.height
}

fn logical_to_physical_damage(rect: Rect, scale_factor: f32) -> Rect {
    Rect::from_xywh(
        rect.origin.x * scale_factor,
        rect.origin.y * scale_factor,
        rect.size.width * scale_factor,
        rect.size.height * scale_factor,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window's background is sRGB bytes; a render pass clears in linear
    /// light. Each channel is decoded with the sRGB transfer function, and
    /// alpha is kept as it is.
    #[test]
    fn the_clear_colour_is_the_background_in_linear_light() {
        let clear = linear_clear_color(Color::rgba(255, 0, 128, 51));
        let expected = [1.0, 0.0, 0.215_860_5, 0.2];
        for (channel, (got, want)) in [clear.r, clear.g, clear.b, clear.a]
            .into_iter()
            .zip(expected)
            .enumerate()
        {
            assert!(
                (got - want).abs() < 1e-5,
                "channel {channel}: {got} != {want}"
            );
        }
        // The default background clears to the colour its damage clears
        // paint, sRGB (30, 30, 46).
        let default = linear_clear_color(CLEAR_STYLE_COLOR);
        assert!((default.r - 0.012_983_031).abs() < 1e-5, "{default:?}");
        assert!((default.b - 0.027_320_892).abs() < 1e-5, "{default:?}");
    }

    /// ADR-046 decision 30, amended 2026-11-18: the low-latency profile
    /// takes Immediate wherever the surface offers it (no display input);
    /// Balanced stays on vsync. Rows: the advertised modes, then the mode
    /// for `LowLatency` and for `Balanced`.
    #[test]
    fn select_present_mode_table_by_profile() {
        use PresentMode::{AutoVsync, Fifo, Immediate, Mailbox};
        let table: [(&[PresentMode], PresentMode, PresentMode); 4] = [
            // Metal advertises exactly these two.
            (&[Fifo, Immediate], Immediate, Fifo),
            (&[Fifo, Mailbox, Immediate], Mailbox, Fifo),
            (&[AutoVsync, Fifo], AutoVsync, AutoVsync),
            (&[Fifo], Fifo, Fifo),
        ];
        for (modes, low_latency, balanced) in table {
            assert_eq!(select_present_mode(modes, true), low_latency, "{modes:?}");
            assert_eq!(select_present_mode(modes, false), balanced, "{modes:?}");
        }
    }

    #[test]
    fn select_present_mode_default_prefers_autovsync() {
        let modes = [PresentMode::AutoVsync, PresentMode::Fifo];
        assert_eq!(select_present_mode(&modes, false), PresentMode::AutoVsync);
    }

    #[test]
    fn select_present_mode_default_falls_back_to_fifo() {
        // Metal advertises only Fifo + Immediate.
        let modes = [PresentMode::Fifo, PresentMode::Immediate];
        assert_eq!(select_present_mode(&modes, false), PresentMode::Fifo);
    }

    #[test]
    fn select_present_mode_low_latency_prefers_mailbox_when_available() {
        // Vulkan / DX12 / GL surface advertises Mailbox.
        let modes = [
            PresentMode::Fifo,
            PresentMode::Mailbox,
            PresentMode::Immediate,
        ];
        assert_eq!(select_present_mode(&modes, true), PresentMode::Mailbox);
    }

    #[test]
    fn select_present_mode_low_latency_falls_through_when_no_low_modes() {
        // Pathological backend: no Mailbox, no Immediate. Honour vsync.
        let modes = [PresentMode::AutoVsync, PresentMode::Fifo];
        assert_eq!(select_present_mode(&modes, true), PresentMode::AutoVsync);
    }

    #[test]
    fn select_present_mode_low_latency_ultimate_fallback_is_fifo() {
        // Most restrictive surface: Fifo only (the universal guarantee).
        let modes = [PresentMode::Fifo];
        assert_eq!(select_present_mode(&modes, true), PresentMode::Fifo);
    }

    #[test]
    fn select_present_mode_low_latency_picks_immediate_on_metal() {
        // wgpu-hal/metal advertises exactly Fifo + Immediate. The
        // low-latency pick is Immediate on every display.
        let modes = [PresentMode::Fifo, PresentMode::Immediate];
        assert_eq!(select_present_mode(&modes, true), PresentMode::Immediate);
    }

    #[test]
    fn logical_viewport_accounts_for_scale_factor() {
        assert_eq!(
            logical_viewport_for_physical(1280, 960, 2.0),
            Size::new(640.0, 480.0)
        );
    }

    #[test]
    fn retained_frame_recreation_forces_full_render() {
        let damage = damage_region_with_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0));
        assert!(should_render_full_retained_frame(
            true,
            Some(&damage),
            Size::new(640.0, 480.0)
        ));
    }

    #[test]
    fn missing_damage_means_full_render() {
        assert!(should_render_full_retained_frame(
            false,
            None,
            Size::new(640.0, 480.0)
        ));
    }

    #[test]
    fn viewport_sized_damage_means_full_render() {
        let damage = damage_region_with_rect(Rect::from_xywh(0.0, 0.0, 640.0, 480.0));
        assert!(should_render_full_retained_frame(
            false,
            Some(&damage),
            Size::new(640.0, 480.0)
        ));
    }

    #[test]
    fn sparse_damage_can_render_partially() {
        let damage = damage_region_with_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0));
        assert!(!should_render_full_retained_frame(
            false,
            Some(&damage),
            Size::new(640.0, 480.0)
        ));
    }

    #[test]
    fn sparse_display_list_replay_requires_retained_presentation() {
        let damage = damage_region_with_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0));
        assert!(!should_replay_sparse_display_list(
            false,
            false,
            &damage,
            Size::new(640.0, 480.0)
        ));
    }

    #[test]
    fn sparse_display_list_replay_requires_existing_retained_frame() {
        let damage = damage_region_with_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0));
        assert!(!should_replay_sparse_display_list(
            true,
            true,
            &damage,
            Size::new(640.0, 480.0)
        ));
    }

    #[test]
    fn sparse_display_list_replay_rejects_viewport_sized_damage() {
        let damage = damage_region_with_rect(Rect::from_xywh(0.0, 0.0, 640.0, 480.0));
        assert!(!should_replay_sparse_display_list(
            true,
            false,
            &damage,
            Size::new(640.0, 480.0)
        ));
    }

    #[test]
    fn sparse_display_list_replay_accepts_retained_sparse_damage() {
        let damage = damage_region_with_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0));
        assert!(should_replay_sparse_display_list(
            true,
            false,
            &damage,
            Size::new(640.0, 480.0)
        ));
    }

    fn damage_region_with_rect(rect: Rect) -> DamageRegion {
        let mut damage = DamageRegion::new();
        damage.mark_rect(rect);
        damage
    }

    #[test]
    fn logical_damage_converts_to_physical_scissor() {
        assert_eq!(
            logical_to_physical_damage(Rect::from_xywh(4.0, 8.0, 16.0, 20.0), 2.0),
            Rect::from_xywh(8.0, 16.0, 32.0, 40.0)
        );
    }

    #[test]
    fn surface_usage_enables_retained_presentation_when_copy_dst_is_supported() {
        let (usage, retained) = surface_usage_for_caps(
            TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
        );

        assert!(retained);
        assert!(usage.contains(TextureUsages::RENDER_ATTACHMENT));
        assert!(usage.contains(TextureUsages::COPY_DST));
    }

    #[test]
    fn surface_usage_falls_back_without_copy_dst() {
        let (usage, retained) =
            surface_usage_for_caps(TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC);

        assert!(!retained);
        assert!(usage.contains(TextureUsages::RENDER_ATTACHMENT));
        assert!(!usage.contains(TextureUsages::COPY_DST));
    }

    #[test]
    fn damage_clear_primitive_paints_the_window_background() {
        let background = Color::rgb(250, 240, 230);
        let Primitive::Rect(rect) =
            clear_damage_primitive(Rect::from_xywh(1.0, 2.0, 3.0, 4.0), background)
        else {
            panic!("clear primitive should be a rectangle");
        };
        assert_eq!(rect.bounds, Rect::from_xywh(1.0, 2.0, 3.0, 4.0));
        assert_eq!(rect.fill, Some(crate::style::Paint::Solid(background)));
    }

    /// Audit C-017: the sparse-damage-with-slices path must not re-clone
    /// the full primitive stream. `splice_damage_clears_into` prepends
    /// the damage clears into the frame's OWN buffer — an in-place shift
    /// with no per-primitive clone (nested `Group` children keep their
    /// buffer identity) and zero allocations once the buffer has
    /// headroom for the clears.
    #[test]
    fn c017_splice_damage_clears_prepends_in_place_without_cloning() {
        use crate::alloc_counter::AllocSnapshot;
        use crate::style::Color;

        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(4.0, 8.0, 16.0, 20.0));
        damage.mark_rect(Rect::from_xywh(32.0, 48.0, 8.0, 12.0));
        let mut scratch = RetainedRenderScratch::new();
        scratch.prepare_sparse_damage(&damage, 2.0, CLEAR_STYLE_COLOR);
        let clear_count = scratch.clear_primitives().len();
        let expected_clears = scratch.clear_primitives().to_vec();

        let children = vec![Primitive::filled_rect(
            Rect::from_xywh(1.0, 1.0, 2.0, 2.0),
            Color::RED,
        )];
        let mut primitives = vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::BLUE),
            Primitive::clipped_group(children, Rect::from_xywh(0.0, 0.0, 50.0, 50.0)),
        ];
        let original = primitives.clone();
        let group_children_ptr = match &primitives[1] {
            Primitive::Group(group) => group.primitives.as_ptr(),
            other => panic!("expected Primitive::Group, got {other:?}"),
        };
        // Steady state: the frame buffer has headroom for the clears
        // (shell capacities persist through the mailbox pool).
        primitives.reserve(clear_count);
        let buffer_ptr = primitives.as_ptr();

        let before = AllocSnapshot::current_thread();
        scratch.splice_damage_clears_into(&mut primitives);
        let delta = AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(
            delta.allocs, 0,
            "prepending the damage clears must not allocate (audit C-017)"
        );
        assert_eq!(
            primitives.as_ptr(),
            buffer_ptr,
            "the frame's own buffer must be reused in place"
        );
        assert_eq!(
            &primitives[..clear_count],
            &expected_clears[..],
            "the clears must land first, in damage-rect order"
        );
        assert_eq!(
            &primitives[clear_count..],
            &original[..],
            "the recorded stream must follow, verbatim"
        );
        let shifted_children_ptr = match &primitives[clear_count + 1] {
            Primitive::Group(group) => group.primitives.as_ptr(),
            other => panic!("expected Primitive::Group, got {other:?}"),
        };
        assert_eq!(
            shifted_children_ptr, group_children_ptr,
            "Group children must move with the shift, not be cloned (audit C-017)"
        );
    }

    /// Audit C-017 behavior pin: the owned in-place splice and the
    /// legacy borrowed scratch copy must feed the renderer the exact
    /// same combined stream (clears ++ recorded primitives) with the
    /// same shifted slice ranges — the GPU input is byte-identical, so
    /// pixel output cannot change.
    #[test]
    fn c017_owned_and_borrowed_sparse_slice_streams_are_identical() {
        use crate::interaction::ElementId;
        use crate::style::Color;

        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(4.0, 8.0, 16.0, 20.0));
        damage.mark_rect(Rect::from_xywh(32.0, 48.0, 8.0, 12.0));
        let mut scratch = RetainedRenderScratch::new();
        scratch.prepare_sparse_damage(&damage, 2.0, CLEAR_STYLE_COLOR);

        let primitives = vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::BLUE),
            Primitive::filled_rect(Rect::from_xywh(10.0, 0.0, 10.0, 10.0), Color::RED),
            Primitive::filled_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN),
        ];
        let slices = vec![BoundarySlice {
            boundary_id: ElementId::from_raw(7),
            capture_id: crate::render::BoundaryCaptureId::next(),
            start: 1,
            end: 3,
            cache_hit: true,
            replay_delta: None,
        }];

        // Borrowed path: clone into scratch, shift slices.
        scratch.set_scoped_primitives(&primitives);
        scratch.set_shifted_slices(&slices);
        let borrowed_stream = scratch.scoped_primitives().to_vec();
        let borrowed_slices = scratch.shifted_slices().to_vec();

        // Owned path: splice into the frame's own buffer, shift slices.
        let mut owned_stream = primitives;
        scratch.splice_damage_clears_into(&mut owned_stream);
        scratch.set_shifted_slices(&slices);

        assert_eq!(owned_stream, borrowed_stream);
        assert_eq!(scratch.shifted_slices(), &borrowed_slices[..]);
    }

    /// PF-1: shifting a slice past the damage clears moves its range and
    /// nothing else. In particular it stays the same capture: the renderer
    /// validates its retained geometry against the slice's capture id.
    #[test]
    fn shifted_slices_keep_everything_but_their_range() {
        use crate::interaction::ElementId;
        use crate::layout::Transform2D;
        use crate::render::BoundaryCaptureId;

        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(4.0, 8.0, 16.0, 20.0));
        damage.mark_rect(Rect::from_xywh(32.0, 48.0, 8.0, 12.0));
        let mut scratch = RetainedRenderScratch::new();
        scratch.prepare_sparse_damage(&damage, 2.0, CLEAR_STYLE_COLOR);
        let shift = scratch.clear_primitives().len();
        assert_eq!(shift, 2);

        let slices = [
            BoundarySlice {
                boundary_id: ElementId::from_raw(7),
                capture_id: BoundaryCaptureId::next(),
                start: 0,
                end: 2,
                cache_hit: true,
                replay_delta: Some(Transform2D::translate(5.0, 6.0)),
            },
            BoundarySlice {
                boundary_id: ElementId::from_raw(8),
                capture_id: BoundaryCaptureId::next(),
                start: 2,
                end: 3,
                cache_hit: false,
                replay_delta: None,
            },
        ];
        scratch.set_shifted_slices(&slices);

        let expected: Vec<BoundarySlice> = slices
            .iter()
            .map(|slice| BoundarySlice {
                start: slice.start + shift,
                end: slice.end + shift,
                ..*slice
            })
            .collect();
        assert_eq!(scratch.shifted_slices(), expected.as_slice());
    }

    #[test]
    fn retained_render_scratch_reuses_sparse_damage_buffers() {
        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(4.0, 8.0, 16.0, 20.0));
        damage.mark_rect(Rect::from_xywh(32.0, 48.0, 8.0, 12.0));
        let mut scratch = RetainedRenderScratch::new();

        scratch.prepare_sparse_damage(&damage, 2.0, CLEAR_STYLE_COLOR);
        assert_eq!(
            scratch.physical_damage(),
            &[
                Rect::from_xywh(8.0, 16.0, 32.0, 40.0),
                Rect::from_xywh(64.0, 96.0, 16.0, 24.0),
            ]
        );
        assert_eq!(scratch.clear_primitives().len(), 2);
        let capacities_after_first_prepare = scratch.capacities();
        assert!(capacities_after_first_prepare.0 >= 2);
        assert!(capacities_after_first_prepare.1 >= 2);

        let mut smaller_damage = DamageRegion::new();
        smaller_damage.mark_rect(Rect::from_xywh(1.0, 2.0, 3.0, 4.0));
        scratch.prepare_sparse_damage(&smaller_damage, 3.0, CLEAR_STYLE_COLOR);

        assert_eq!(
            scratch.physical_damage(),
            &[Rect::from_xywh(3.0, 6.0, 9.0, 12.0)]
        );
        assert_eq!(scratch.clear_primitives().len(), 1);
        assert_eq!(scratch.capacities(), capacities_after_first_prepare);
    }

    #[test]
    fn skipped_outcomes_carry_the_stamps_reached_before_the_skip() {
        let mut stamps = RenderStageStamps::new();
        stamps.mark_damage_diffed();
        let outcome = SurfaceFrameOutcome::skipped_with(SlotOutcome::SurfaceLost, stamps);
        assert_eq!(
            outcome.status(),
            SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost)
        );
        assert_eq!(outcome.stamps(), stamps);
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn a_submitted_outcome_marks_present_call_after_every_earlier_stage() {
        let mut stamps = RenderStageStamps::new();
        stamps.mark_damage_diffed();
        stamps.mark_acquired();
        stamps.mark_encoded();
        stamps.mark_submitted();
        let outcome = SurfaceFrameOutcome::submitted(stamps);
        let reached = outcome.stamps();
        let ordered = [
            reached.damage_diffed,
            reached.acquired,
            reached.encoded,
            reached.submitted,
            reached.present_called,
        ];
        assert!(ordered.iter().all(Option::is_some));
        assert!(ordered.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(outcome.present_submission_at(), reached.present_called);
    }

    #[cfg(not(feature = "metrics"))]
    #[test]
    fn render_stage_stamps_are_zero_sized_without_metrics() {
        assert_eq!(std::mem::size_of::<RenderStageStamps>(), 0);
        // The tuple has the alignment padding between the two fields, which
        // a plain sum of their sizes leaves out.
        assert!(
            std::mem::size_of::<SurfaceFrameOutcome>()
                <= std::mem::size_of::<(
                    SurfaceFrameStatus,
                    Option<Instant>,
                    GpuCostSample,
                    Option<FrameGpuCost>,
                    Option<u64>,
                    Duration,
                )>(),
            "without metrics an outcome carries only its status, the present-return instant, \
             the GPU cost sample, the newest frame-tagged GPU cost, the drawable it was \
             presented in and its present call"
        );
    }

    #[test]
    fn present_policy_takes_frame_latency_from_the_latency_profile() {
        let policy = PresentPolicy {
            latency_profile: LatencyProfile::LowLatency,
            #[cfg(feature = "devtools")]
            forced: None,
        };
        assert_eq!(policy.resolve(PresentMode::Fifo), (PresentMode::Fifo, 1));
        assert_eq!(
            policy.resolve(PresentMode::Immediate),
            (PresentMode::Immediate, 1)
        );
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn a_devtools_override_wins_over_the_requested_mode() {
        use crate::devtools::PresentModeOverride;

        let forced = |forced| PresentPolicy {
            latency_profile: LatencyProfile::LowLatency,
            forced: Some(forced),
        };
        assert_eq!(
            forced(PresentModeOverride::FifoLatency1).resolve(PresentMode::Immediate),
            (PresentMode::Fifo, 1)
        );
        assert_eq!(
            forced(PresentModeOverride::Immediate).resolve(PresentMode::Fifo),
            (PresentMode::Immediate, 1)
        );
    }

    #[test]
    fn a_submitted_outcome_carries_its_present_return_instant_and_skips_do_not() {
        let outcome = SurfaceFrameOutcome::submitted(RenderStageStamps::new());
        let at = outcome
            .present_returned_at()
            .expect("a returned present has an instant");
        #[cfg(feature = "metrics")]
        assert_eq!(
            outcome.stamps().present_called,
            Some(at),
            "the Presented feedback and the PresentCalled stamp share one clock read"
        );
        #[cfg(not(feature = "metrics"))]
        let _ = at;
        assert_eq!(
            SurfaceFrameOutcome::skipped(SlotOutcome::SurfaceLost).present_returned_at(),
            None
        );
    }

    #[test]
    fn an_outcome_carries_the_gpu_cost_its_present_reported() {
        for sample in [
            GpuCostSample::Fresh(std::time::Duration::from_micros(850)),
            GpuCostSample::Stale,
        ] {
            let outcome = SurfaceFrameOutcome::submitted_at(Instant::now()).with_gpu_cost(sample);
            assert_eq!(outcome.gpu_cost(), sample);
            assert_eq!(outcome.status(), SurfaceFrameStatus::Submitted);
        }
        assert_eq!(
            SurfaceFrameOutcome::skipped(SlotOutcome::SurfaceLost).gpu_cost(),
            GpuCostSample::Unmeasured
        );
        assert_eq!(
            SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted).gpu_cost(),
            GpuCostSample::Unmeasured
        );
    }

    /// Both frame paths end in `submit_present`, the one frame submit, and
    /// its outcome carries the sentinel ring's sample. The submit-return
    /// instant is read before the present, the outcome's present-return
    /// instant right after it, then the host clock again: the present
    /// call's length, which the late latch subtracts from the GPU cost, so
    /// a frame without it would count the present call twice. The sentinel
    /// work comes after that. A `WindowSurface` needs a window, so this
    /// reads the production source.
    #[test]
    fn both_frame_paths_present_through_submit_present_with_the_gpu_cost() {
        let source = include_str!("surface.rs");
        let production = &source[..source
            .find("\n#[cfg(test)]\nmod tests {")
            .expect("surface.rs has a test module")];
        assert_eq!(
            production.matches("self.queue.submit(").count(),
            2,
            "the only submits are `submit_present` and the clear-only `render`"
        );
        assert_eq!(
            production.matches("self.submit_present(").count(),
            2,
            "one call from each frame path"
        );
        for path in ["fn render_non_retained_frame(", "fn render_retained_frame("] {
            assert!(
                method_body(production, path)
                    .trim_end()
                    .ends_with("self.submit_present(frame, command_buffer, stamps, frame_id)"),
                "`{path}` ends in `submit_present`"
            );
        }
        let body = method_body(production, "fn submit_present(");
        let steps = [
            "self.queue.submit(",
            "stamps.mark_submitted();",
            "GpuCompletion::submit_returned()",
            "self.queue.present(frame);",
            "SurfaceFrameOutcome::submitted(stamps)",
            "GpuCompletion::submit_returned().saturating_sub(submitted_ns)",
            "outcome.with_present_call(present_call);",
            ".after_present(frame_id, submitted_ns)",
        ];
        assert_eq!(
            body.matches("GpuCompletion::submit_returned()").count(),
            2,
            "the host clock is read at the submit's return and once after the present"
        );
        let at: Vec<usize> = steps
            .iter()
            .map(|step| {
                body.find(step)
                    .unwrap_or_else(|| panic!("`submit_present` has `{step}`"))
            })
            .collect();
        assert!(
            at.windows(2).all(|pair| pair[0] < pair[1]),
            "`submit_present` runs {steps:?} in this order"
        );
        assert!(
            body.trim_end().ends_with("outcome.with_gpu_cost(gpu_cost)"),
            "the outcome carries the ring's sample"
        );
    }

    /// The compositor hands each frame's id to the surface as an argument,
    /// and every step down to the sentinel forwards it: no surface state
    /// holds an id, so a present outside the frame path tags nothing. A
    /// `WindowSurface` needs a window, so this reads the production source.
    #[test]
    fn the_frame_id_reaches_the_sentinel_as_an_argument() {
        let compositor = include_str!("compositor.rs");
        let call = compositor
            .find("self.surface.render_frame_primitives_with_damage_stamped(")
            .expect("the compositor renders through the stamped entry");
        let args = &compositor[call..call + compositor[call..].find(");").expect("call ends")];
        assert!(
            args.trim_end()
                .trim_end_matches(',')
                .ends_with("Some(snapshot.frame_id)"),
            "the compositor passes the snapshot's id: {args}"
        );
        let source = include_str!("surface.rs");
        let production = &source[..source
            .find("\n#[cfg(test)]\nmod tests {")
            .expect("surface.rs has a test module")];
        for (method, forward) in [
            (
                "pub(crate) fn render_frame_primitives_with_damage_stamped(",
                "self.render_frame_stream_with_damage(",
            ),
            (
                "fn render_frame_stream_with_damage(",
                "self.render_retained_frame(",
            ),
            (
                "fn render_frame_stream_with_damage(",
                "return self.render_non_retained_frame(",
            ),
        ] {
            let body = method_body(production, method);
            let at = body
                .find(forward)
                .unwrap_or_else(|| panic!("`{method}` calls `{forward}`"));
            // The call's closing parenthesis sits on its own line, at the
            // call's indentation.
            let indent = at - body[..at].rfind('\n').map_or(0, |line| line + 1);
            let close = format!("\n{})", " ".repeat(indent));
            let call = &body[at..at + body[at..].find(&close).expect("call ends")];
            assert!(
                call.trim_end().trim_end_matches(',').ends_with("frame_id"),
                "`{method}` forwards the id to `{forward}`: {call}"
            );
        }
        assert!(!production.contains("self.frame_id"), "no stored id");
    }

    /// On macOS a window's surface is made on KUI's own Metal layer, never
    /// by wgpu from the window, so every drawable passes through that layer.
    /// A `WindowSurface` needs a window, so this reads the production source.
    #[test]
    fn a_macos_window_surface_is_made_on_the_window_layer() {
        let source = include_str!("surface.rs");
        let production = &source[..source
            .find("\n#[cfg(test)]\nmod tests {")
            .expect("surface.rs has a test module")];
        let body = method_body(
            production,
            "pub fn new(\n        context: &GraphicsContext,",
        );
        assert!(
            body.contains(
                "#[cfg(target_os = \"macos\")]\n        let surface = super::metal_layer::create_window_surface("
            ),
            "macOS makes the surface on the window layer"
        );
        assert!(
            body.contains(
                "#[cfg(not(target_os = \"macos\"))]\n        let surface = context\n            .instance\n            .create_surface(window)"
            ),
            "only other platforms let wgpu make it from the window"
        );
        assert_eq!(
            production.matches("\n            .create_surface(").count(),
            1,
            "and nothing else makes a surface from a window"
        );
    }

    /// The text of the `WindowSurface` method that `signature` starts, up to
    /// its closing brace at the impl's indentation.
    fn method_body<'a>(source: &'a str, signature: &str) -> &'a str {
        let start = source
            .find(signature)
            .unwrap_or_else(|| panic!("surface.rs has `{signature}`"));
        let len = source[start..]
            .find("\n    }\n")
            .unwrap_or_else(|| panic!("`{signature}` ends"));
        &source[start..start + len]
    }
}
