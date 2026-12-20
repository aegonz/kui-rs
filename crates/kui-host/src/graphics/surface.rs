//! A window's swapchain: [`WindowSurface`].
//!
//! The surface acquires the window's drawable, hands a core an encoder and
//! the drawable's texture to draw onto ([`SurfaceFrame`]), then finishes,
//! submits and presents the frame. It times each of those steps, which the
//! window loop writes into the frame's record. It does not draw: what a
//! frame shows is the core's.
//!
//! The surface presents vsync'd (Fifo) on every display, and has no other
//! mode: KUI never tears (owner decision 2026-11-19). It starts with two
//! drawables ([`FRAME_LATENCY`]); the window's pacer may ask for three
//! ([`WindowSurface::set_drawables`]). On macOS every configure reads the
//! layer's display sync back: at creation a layer that does not read it on
//! refuses the window ([`SurfaceError::NotVsynced`]), and after a later
//! configure (a resize, a lost or outdated surface, a new drawable count)
//! it refuses every present ([`SlotOutcome::NotVsynced`]) until a configure
//! reads it on again.
//!
//! A paced frame's present call is held to the pacer's instant after its
//! submit, by the frame thread's wait ([`PaceWait`]).
//!
//! On macOS the surface sits on the window's own Metal layer
//! (`super::metal_layer`), which reports each drawable's presented time
//! into a ring: [`WindowSurface::drain_presented`] reads it. After each
//! submit, the command buffers that end the frame on the GPU's queue
//! measure the GPU's time ([`GpuCompletion`], [`GpuEndSource`]): by default
//! ([`GpuEndSource::DEFAULT`], F-253) the frame's own, which KUI's wgpu-core
//! patch hands over with kui-host's `wgpu-frame-end` feature (on by
//! default), and an empty sentinel without it. A paced frame takes or
//! commits them before the present call's hold, which would otherwise count
//! as GPU time; any other frame after its present call, which the commit
//! then does not delay. Every frame reads the earlier frames' finished
//! buffers after its present call, off a paced frame's measured path
//! (F-249).

use std::sync::Arc;
use std::time::Instant;

use kui_frame::SlotOutcome;
use kui_types::Color;
use tracing::error;
use wgpu::{
    CompositeAlphaMode, PresentMode, Surface, SurfaceColorSpace, SurfaceConfiguration,
    TextureFormat,
};
use winit::window::Window;

use super::gpu_completion::{
    FrameGpuCost, GpuCompletion, GpuCostSample, GpuEndDropped, GpuEndSource, GpuLateStarts,
};
use crate::app::pace_wait::PaceWait;

/// What a frame draws onto: the acquired drawable's texture and the
/// frame's command encoder. The surface finishes and submits the encoder
/// after the core returns.
#[derive(Debug)]
pub struct SurfaceFrame {
    /// The drawable's texture, the surface's size and format.
    pub texture: wgpu::Texture,
    /// The frame's command encoder.
    pub encoder: wgpu::CommandEncoder,
}

/// The instants a presented frame reached, read by the surface right after
/// each step returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Presentation {
    /// `CommandEncoder::finish` returned (wgpu-core encodes inside it).
    pub encoded: Instant,
    /// The submit returned.
    pub submitted: Instant,
    /// The frame was ready for its present call: a paced frame's hold
    /// started here, after its submit and the GPU-end ring's take of the
    /// frame's buffers (or a sentinel's commit); any other frame's is
    /// `submitted`.
    pub ready: Instant,
    /// `Queue::present` returned.
    pub present_called: Instant,
    /// The drawable the frame was presented in, which its presented reading
    /// names (macOS); `None` elsewhere.
    pub drawable_id: Option<u64>,
    /// The GPU's time as the ring knew it after this present call.
    pub gpu_cost: GpuCostSample,
    /// The newest frame whose GPU end the present found, with its GPU
    /// time. Every frame the present found finished is
    /// [`WindowSurface::gpu_done`].
    pub gpu_newest: Option<FrameGpuCost>,
}

/// A presented-time reading for one drawable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawablePresented {
    /// The drawable's id, as [`Presentation::drawable_id`] gives it.
    pub drawable_id: u64,
    /// When it was presented; `None` for a drawable that was skipped or
    /// never shown.
    pub at: Option<Instant>,
    /// The surface dropped this drawable without presenting it.
    pub discarded: bool,
}

/// Submits a frame's command buffer and returns its [`wgpu::SubmissionIndex`].
///
/// Installed on [`DeviceAccess`] (F-89) so the window loop delivers
/// the index to [`UiCore::submitted`] before [`UiCore::presented_call`].
/// `None` is wgpu 31's answer for a submit it did not make: with no error
/// scope or uncaptured-error handler installed, a validation or
/// out-of-memory error panics inside wgpu, so in KUI it means the device
/// was lost. The frame then has no index, and the core is not told of one.
///
/// One command buffer a submit: [`WindowSurface::present`]'s skipped
/// present-time submit relies on no later command buffer of the same
/// submit drawing the drawable.
///
/// [`UiCore::submitted`]: crate::app::window_loop::UiCore::submitted
/// [`UiCore::presented_call`]: crate::app::window_loop::UiCore::presented_call
pub type Submit = Box<dyn Fn(wgpu::CommandBuffer) -> Option<wgpu::SubmissionIndex> + Send>;

/// Configures the swapchain ([`DeviceAccess`]).
///
/// It calls `surface.configure(device, config)`. A reconfigure first waits
/// for the work already submitted to the device; wgpu-core 31 waits with no
/// timeout and then holds the queue's submit lock across the swapchain's
/// remaking, so another thread's submit meanwhile waits rather than failing
/// the configure (wgpu-core 30 failed it with `GpuWaitTimeout`).
pub type Configure = Box<dyn Fn(&Surface<'_>, &SurfaceConfiguration) + Send>;

/// How the surface reaches the device: its frames' submits and its
/// configures.
///
/// A renderer whose device other threads submit to and poll
/// runs both under its device-wide lock (kui-render's `DeviceShared`, whose
/// lock makes a configure wait out another window's submit, and holds that
/// submit back until the configure's GPU drain is over). Its submit carries
/// all of a frame's work as long as the frame writes the drawable
/// ([`WindowSurface::present`]).
pub struct DeviceAccess {
    /// Submits a frame's command buffer.
    pub submit: Submit,
    /// Configures the swapchain: at the surface's making, on a resize, a
    /// lost or outdated surface and a new drawable count.
    pub configure: Configure,
}

impl DeviceAccess {
    /// Submit on `queue` and configure on `device`, with no lock: for a
    /// device no other thread submits to, polls or configures a surface
    /// on.
    pub fn direct(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let (device, queue) = (device.clone(), queue.clone());
        Self {
            submit: Box::new(move |commands| queue.submit(std::iter::once(commands))),
            configure: Box::new(move |surface, config| surface.configure(&device, config)),
        }
    }
}

impl std::fmt::Debug for DeviceAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceAccess").finish_non_exhaustive()
    }
}

/// The swapchain's frame latency when it is made: the layer holds two
/// drawables. The window's pacer may ask for three
/// ([`WindowSurface::set_drawables`]).
pub const FRAME_LATENCY: u32 = 1;

/// How the window's swapchain is set up. It always presents vsync'd
/// (Fifo), at [`FRAME_LATENCY`] when it is made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceOptions {
    /// The drawable's format: `None` takes the first sRGB format the
    /// surface offers. A format the surface does not offer is refused.
    pub format: Option<TextureFormat>,
    /// Usages beyond `RENDER_ATTACHMENT` (`COPY_DST` for a core that copies
    /// a retained target onto the drawable). One the surface does not
    /// offer is refused.
    pub extra_usages: wgpu::TextureUsages,
    /// The colour the layer shows where no drawable covers it: before the
    /// first frame, and beside the last frame during a live resize.
    pub background: Color,
}

/// Why a surface could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceError {
    /// The window has no surface: not an AppKit window, or wgpu refused it.
    NoSurface(String),
    /// The surface does not offer the format asked for.
    Format(TextureFormat),
    /// The surface does not offer the usages asked for.
    Usages(wgpu::TextureUsages),
    /// The window's layer does not read display sync on after a configure
    /// (`None`: it could not be read), so its presents could tear. KUI
    /// presents vsync'd only: at creation the surface is refused, and after
    /// a later configure every present is, until a configure reads it on.
    NotVsynced(Option<bool>),
}

impl std::fmt::Display for SurfaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSurface(why) => write!(f, "the window has no surface: {why}"),
            Self::Format(format) => write!(f, "the surface does not offer {format:?}"),
            Self::Usages(usages) => write!(f, "the surface does not offer the usages {usages:?}"),
            Self::NotVsynced(Some(_)) => write!(
                f,
                "the window's layer reads display sync off after the configure; KUI presents \
                 vsync'd only"
            ),
            Self::NotVsynced(None) => write!(
                f,
                "the window's layer display sync could not be read after the configure; KUI \
                 presents vsync'd only"
            ),
        }
    }
}

impl std::error::Error for SurfaceError {}

/// The window's swapchain surface.
pub struct WindowSurface {
    surface: Surface<'static>,
    /// The drawable acquired for the frame being built, held until it is
    /// presented or dropped.
    acquired: Option<wgpu::SurfaceTexture>,
    /// The layer's view must outlive the layer's acquires: the window is
    /// kept until the surface drops (macOS; `None` for a test's bare
    /// layer).
    #[cfg(target_os = "macos")]
    window: Option<Arc<Window>>,
    /// The window layer's presented-time tap (macOS).
    #[cfg(target_os = "macos")]
    drawable_tap: Arc<super::metal_layer::DrawableTap>,
    /// This surface's read cursor into the tap's ring (macOS).
    #[cfg(target_os = "macos")]
    presented_reader: kui_frame::PresentedReader,
    /// The drawable each present and each discard was acquired in (macOS).
    #[cfg(target_os = "macos")]
    drawable_book: super::metal_layer::DrawableBook,
    /// Converts the layer's presented times to `Instant`s (macOS).
    #[cfg(target_os = "macos")]
    host_clock: kui_frame::vsync::macos::host_time::HostClock,
    config: SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// The frames' submits and the configures.
    access: DeviceAccess,
    /// Submission index returned by the most recent [`Self::present`] call.
    last_submission: Option<wgpu::SubmissionIndex>,
    gpu_completion: GpuCompletion,
    /// Why presents are refused: the layer did not read display sync on
    /// after the last configure.
    refused: Option<SurfaceError>,
    /// The layer's `framebufferOnly` as the last configure left it.
    framebuffer_only: Option<bool>,
    /// The word every frame's last pass writes, which each GPU sentinel
    /// copies ([`Self::with_sync_word`]).
    sync_word: Option<wgpu::Buffer>,
    /// The frame thread's wait for a paced frame's present call.
    pace_wait: PaceWait,
}

impl std::fmt::Debug for WindowSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowSurface")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl WindowSurface {
    /// Make the window's surface, on its own Metal layer on macOS, and
    /// configure it: Fifo at [`FRAME_LATENCY`]. On macOS a layer that does
    /// not read display sync on afterwards is refused
    /// ([`SurfaceError::NotVsynced`]).
    ///
    /// Every submit and configure goes through `access`, the first
    /// configure here included; `access` must act on `device` and `queue`.
    /// The frame's encoder and its present use `device` and `queue`
    /// directly ([`Self::present`]).
    ///
    /// Call it on the main thread, which owns the window's view; the
    /// surface can then move to the window's frame thread.
    pub fn new(
        instance: &wgpu::Instance,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        window: Arc<Window>,
        options: SurfaceOptions,
        access: DeviceAccess,
    ) -> Result<Self, SurfaceError> {
        let size = window.inner_size();
        #[cfg(target_os = "macos")]
        let drawable_tap = super::metal_layer::DrawableTap::new();
        #[cfg(target_os = "macos")]
        let surface = super::metal_layer::create_window_surface(
            instance,
            &window,
            Some(Arc::clone(&drawable_tap)),
        )
        .ok_or_else(|| SurfaceError::NoSurface("not an AppKit window".to_owned()))?;
        #[cfg(not(target_os = "macos"))]
        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|error| SurfaceError::NoSurface(error.to_string()))?;
        Self::on_surface(
            surface,
            adapter,
            device,
            queue,
            options,
            (size.width, size.height),
            access,
            #[cfg(target_os = "macos")]
            (drawable_tap, Some(window)),
        )
    }

    /// Configure `surface` (a window's, or a test's bare layer's) and make
    /// the window surface around it. On macOS it takes the layer's drawable
    /// tap and the window it keeps alive (none for a bare layer).
    #[cfg_attr(
        target_os = "macos",
        expect(
            clippy::too_many_arguments,
            reason = "the layer's tap and window come only on macOS"
        )
    )]
    fn on_surface(
        surface: Surface<'static>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: SurfaceOptions,
        (width, height): (u32, u32),
        access: DeviceAccess,
        #[cfg(target_os = "macos")] (drawable_tap, window): (
            Arc<super::metal_layer::DrawableTap>,
            Option<Arc<Window>>,
        ),
    ) -> Result<Self, SurfaceError> {
        let caps = surface.get_capabilities(adapter);
        let format = match options.format {
            Some(format) if caps.formats.contains(&format) => format,
            Some(format) => return Err(SurfaceError::Format(format)),
            None => caps
                .formats
                .iter()
                .copied()
                .find(TextureFormat::has_srgb_suffix)
                .or_else(|| caps.formats.first().copied())
                .ok_or_else(|| SurfaceError::NoSurface("no format".to_owned()))?,
        };
        if !caps.usages.contains(options.extra_usages) {
            return Err(SurfaceError::Usages(options.extra_usages));
        }
        let alpha_mode = alpha_mode(&caps.alpha_modes)?;
        let config = SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | options.extra_usages,
            format,
            // `Auto` resolves to `Srgb` for non-fp16 formats and is supported
            // for every format in `caps.formats`. Since wgpu-hal 30.0.2
            // `Srgb` sets the Metal layer's colour space to sRGB, so Core
            // Animation colour-matches the frames to the display.
            color_space: SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            // Every surface offers Fifo (wgpu's guarantee).
            present_mode: PresentMode::Fifo,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: FRAME_LATENCY,
        };
        let mut this = Self {
            surface,
            acquired: None,
            #[cfg(target_os = "macos")]
            window,
            #[cfg(target_os = "macos")]
            drawable_tap,
            #[cfg(target_os = "macos")]
            presented_reader: kui_frame::PresentedReader::new(),
            #[cfg(target_os = "macos")]
            drawable_book: super::metal_layer::DrawableBook::new(),
            #[cfg(target_os = "macos")]
            host_clock: kui_frame::vsync::macos::host_time::HostClock::sample(),
            config,
            device: device.clone(),
            queue: queue.clone(),
            access,
            last_submission: None,
            gpu_completion: GpuCompletion::new(queue),
            refused: None,
            framebuffer_only: None,
            sync_word: None,
            pace_wait: PaceWait::new(),
        };
        this.configure()?;
        // The layer shows the background wherever no drawable covers it,
        // and its top-left gravity crops or reveals the last frame during a
        // live resize instead of stretching it. Match the native window's
        // background on the main thread too so the first show never flashes
        // AppKit's default grey/white before frame 1.
        #[cfg(target_os = "macos")]
        {
            if !super::metal_layer::configure_layer(&this.surface, options.background) {
                tracing::debug!(
                    "the window surface is not Metal; its layer keeps the default background and gravity"
                );
            }
            if let Some(window) = &this.window {
                let _ = super::metal_layer::set_window_background(window, options.background);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = options.background;
        Ok(this)
    }

    /// Configure the swapchain with the surface's configuration, then read
    /// the layer's display sync back (macOS; wgpu-hal sets it from the
    /// present mode, and the read is the window server's own word that
    /// presents wait for the vsync). A layer that does not read it on
    /// refuses every present until a configure that does. The layer's
    /// `framebufferOnly` is read back too ([`Self::framebuffer_only`]).
    /// Every configure goes through here, and through the surface's
    /// [`DeviceAccess::configure`]: creation, a resize, a lost or outdated
    /// surface, a new drawable count.
    fn configure(&mut self) -> Result<(), SurfaceError> {
        (self.access.configure)(&self.surface, &self.config);
        #[cfg(target_os = "macos")]
        let checked = {
            let flags = super::metal_layer::layer_flags(&self.surface);
            self.framebuffer_only = flags.map(|flags| flags.framebuffer_only);
            vsynced(flags.map(|flags| flags.display_sync))
        };
        #[cfg(not(target_os = "macos"))]
        let checked = Ok(());
        if let Err(refusal) = &checked
            && self.refused.is_none()
        {
            error!("{refusal}");
        }
        self.refused = checked.as_ref().err().cloned();
        checked
    }

    /// The refusal the last configure left, if any.
    fn vsync_state(&self) -> Result<(), SurfaceError> {
        self.refused.clone().map_or(Ok(()), Err)
    }

    /// Make the frame's sync word and copy it in every GPU sentinel from
    /// now on, so that a frame's measured GPU time ends at its last write
    /// (macOS): an empty sentinel shares nothing with the frame, and Metal
    /// may end it while the frame still runs. The word is
    /// [`Self::sync_word`], a 4-byte storage and copy-destination buffer.
    /// From the next frame on, every frame must write its own value,
    /// [`Self::sync_value`] of the frame id it presents with, to the word
    /// last: a frame that ends with a copy onto the drawable copies the
    /// value into it right after, in the same encoder
    /// (`copy_buffer_to_buffer` from a buffer holding it); one that ends
    /// with a pass draws a 1-pixel draw at the pass's end, in its own small
    /// pipeline whose fragment stage stores the value to the word. A frame
    /// that skips the write, or writes another value, gives no GPU sample
    /// ([`Self::gpu_end_dropped`]): its sentinel's copy is real GPU work
    /// that did not wait for the frame and may end before it. Only the
    /// sentinel sources copy it ([`Self::with_gpu_end`]): the default
    /// frame-end source commits no sentinel. Without a Metal device nothing
    /// changes and [`Self::sync_word`] is `None`.
    ///
    /// The copy costs the frame thread a blit encoder per frame: on a quiet
    /// machine the ring's part after the submit took 4.75 µs at the median
    /// and 22.2 µs at the 99th percentile, against 0.83 and 3.0 µs with an
    /// empty sentinel (headless, release build).
    #[must_use]
    pub fn with_sync_word(mut self) -> Self {
        self.sync_word = self.gpu_completion.sync_word(&self.device);
        self
    }

    /// The value frame `frame_id` writes to the sync word
    /// ([`Self::with_sync_word`]).
    #[inline]
    pub const fn sync_value(frame_id: u64) -> u32 {
        GpuCompletion::sync_value(frame_id)
    }

    /// Read each frame's GPU end from `source` ([`GpuEndSource`]; the
    /// default is [`GpuEndSource::DEFAULT`]: [`GpuEndSource::FrameEnd`] on
    /// macOS with kui-host's `wgpu-frame-end` feature, else
    /// [`GpuEndSource::Sentinel`]). [`GpuEndSource::FrameEnd`] needs a
    /// submit that runs on the frame thread, as the default and kui-app's
    /// do, and the feature; without either no frame gets a GPU sample
    /// ([`Self::gpu_end_dropped`]). A sync word
    /// ([`Self::with_sync_word`]) is copied only by the sentinel sources.
    #[must_use]
    pub fn with_gpu_end(mut self, source: GpuEndSource) -> Self {
        self.gpu_completion.set_source(source);
        self
    }

    /// Where each frame's GPU end is read ([`Self::with_gpu_end`]; off
    /// macOS, where nothing is measured, always [`GpuEndSource::DEFAULT`],
    /// the sentinel).
    pub const fn gpu_end(&self) -> GpuEndSource {
        self.gpu_completion.source()
    }

    /// Frames whose GPU end gave no GPU sample, by cause
    /// ([`GpuEndDropped`]): frame-end frames whose submit handed no command
    /// buffer over, sync-word sentinels that did not copy their frame's
    /// value, and entries that completed without an end time or errored.
    pub const fn gpu_end_dropped(&self) -> GpuEndDropped {
        self.gpu_completion.dropped()
    }

    /// Frames whose GPU late start was read, and those over
    /// [`LATE_START_OVER`](super::LATE_START_OVER) ([`GpuLateStarts`]):
    /// frame-end frames only, with kui-host's `metrics` feature; 0 without
    /// it, and off macOS.
    pub const fn gpu_late_starts(&self) -> GpuLateStarts {
        self.gpu_completion.late_starts()
    }

    /// The word every frame's last pass writes ([`Self::with_sync_word`]);
    /// `None` before that call or without a Metal device.
    pub const fn sync_word(&self) -> Option<&wgpu::Buffer> {
        self.sync_word.as_ref()
    }

    /// The layer's `framebufferOnly` as the last configure left it, read
    /// back after each one (macOS; `None` elsewhere, or when the layer
    /// could not be read). wgpu-hal turns it on exactly when the surface's
    /// usage is a render attachment alone, so any
    /// [`SurfaceOptions::extra_usages`] turn it off. While it is on, a
    /// drawable can only be a render pass's target, and Metal may optimise
    /// it for display.
    pub const fn framebuffer_only(&self) -> Option<bool> {
        self.framebuffer_only
    }

    /// Resize the swapchain to `width` by `height` device pixels. A zero
    /// size (a minimised window) is ignored. A held drawable is dropped.
    /// Returns the refusal the configure left, or the one standing.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), SurfaceError> {
        if width > 0 && height > 0 && (width, height) != self.size() {
            self.drop_acquired();
            self.config.width = width;
            self.config.height = height;
            return self.configure();
        }
        self.vsync_state()
    }

    /// Update the surface's runtime background colour (`F-219`).
    ///
    /// On macOS this updates the `CAMetalLayer`'s background colour inside a
    /// `CATransaction` with implicit actions disabled (safe from the frame
    /// thread under `wgpu-hal`'s layer lock). Native `NSWindow` and view
    /// root-layer updates run on the main thread via
    /// [`crate::app::host_calls::HostCall::Background`].
    pub fn set_background(&mut self, color: Color) -> bool {
        #[cfg(target_os = "macos")]
        {
            super::metal_layer::set_layer_background(&self.surface, color)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = color;
            false
        }
    }

    /// Configure the swapchain again with `drawables` drawables, two or
    /// three (other counts are clamped to them), as the window's pacer
    /// decides on its display ([`kui_frame::PaceDisplay::drawables`]); the
    /// loop calls it when the window gets a display and on every display
    /// move or rate change, on a display that wants three also after a
    /// rest and after the burst's eighth present call, and on entering or
    /// leaving full screen ([`crate::app::rest_drawables`]: three in full
    /// screen on every display). Every call configures, even
    /// at the same count,
    /// so a display move reads display sync back too; a held drawable is
    /// dropped. Returns the refusal the configure left.
    pub fn set_drawables(&mut self, drawables: u32) -> Result<(), SurfaceError> {
        self.drop_acquired();
        self.config.desired_maximum_frame_latency = drawables.clamp(2, 3) - 1;
        self.configure()
    }

    /// The drawables the layer holds: the frame latency plus one.
    pub const fn drawables(&self) -> u32 {
        self.config.desired_maximum_frame_latency + 1
    }

    /// The drawable's format.
    pub const fn format(&self) -> TextureFormat {
        self.config.format
    }

    /// The swapchain's size, device pixels.
    pub const fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// The configured present mode.
    pub const fn present_mode(&self) -> PresentMode {
        self.config.present_mode
    }

    /// The configured `desired_maximum_frame_latency`.
    pub const fn frame_latency(&self) -> u32 {
        self.config.desired_maximum_frame_latency
    }

    /// The wgpu surface, for reads of the layer behind it.
    pub const fn surface(&self) -> &Surface<'static> {
        &self.surface
    }

    /// Take the [`wgpu::SubmissionIndex`] produced by the most recent
    /// [`Self::present`] call (`DeviceAccess::submit`, F-89).
    #[inline]
    pub fn take_submission(&mut self) -> Option<wgpu::SubmissionIndex> {
        self.last_submission.take()
    }

    /// Acquire the drawable for the next frame and hold it. Under Fifo this
    /// blocks until the swapchain frees one. Lost and Outdated reconfigure
    /// the surface; Timeout and Validation log; Occluded is silent. Each
    /// failure returns the slot's outcome, which says whether a retry can
    /// succeed ([`SlotOutcome::is_transient`]). A surface whose last
    /// configure did not read display sync on refuses
    /// ([`SlotOutcome::NotVsynced`]). A held drawable makes this a no-op.
    pub fn acquire(&mut self) -> Result<(), SlotOutcome> {
        if self.acquired.is_some() {
            return Ok(());
        }
        if self.refused.is_some() {
            return Err(SlotOutcome::NotVsynced);
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Lost => {
                return Err(self.reconfigure(SlotOutcome::SurfaceLost));
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                return Err(self.reconfigure(SlotOutcome::SurfaceOutdated));
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                error!("Surface timeout");
                return Err(SlotOutcome::AcquireTimeout);
            }
            wgpu::CurrentSurfaceTexture::Occluded => return Err(SlotOutcome::Occluded),
            // Retried as a lost surface: the next acquire may succeed.
            wgpu::CurrentSurfaceTexture::Validation => {
                error!("Surface validation error");
                return Err(SlotOutcome::SurfaceLost);
            }
        };
        #[cfg(target_os = "macos")]
        self.drawable_book
            .acquired(self.drawable_tap.last_acquired());
        self.acquired = Some(frame);
        Ok(())
    }

    /// A lost or outdated surface: configure it again (which reads display
    /// sync back) and return the failure's outcome; a retry finds
    /// the refusal, if the configure left one.
    fn reconfigure(&mut self, outcome: SlotOutcome) -> SlotOutcome {
        // A refusal stays on the surface: the next acquire returns it.
        let _refused = self.configure();
        outcome
    }

    /// Draw the held drawable through `encode`, then finish and submit it,
    /// hold the present call until `call_at` (a paced frame's instant, by
    /// the frame thread's wait), and present it. `frame_id` tags the
    /// frame's GPU end: a paced frame commits it after the submit, before
    /// the hold, so the hold is not counted as GPU time; any other frame
    /// after the present call, as before pacing. Every frame reads the
    /// earlier frames' finished ends after its present call. Without a held
    /// drawable it acquires one first; a failed acquire returns its outcome
    /// and draws nothing.
    ///
    /// `encode` must write the drawable. wgpu's present then submits
    /// nothing: the frame's own submit already moved the drawable to the
    /// present state, and KUI's wgpu-core patch skips the present's own
    /// submit (`vendor/wgpu-core/KUI-PATCH.md`, change 3). That holds
    /// because the frame is one command buffer, submitted alone: wgpu-core
    /// 31 moves a submit's drawables to the present state after its first
    /// command buffer, so a later one in the same submit that drew the
    /// drawable would leave it out of that state. For a drawable the frame
    /// did not write, the present still submits a clear and that move
    /// itself, past [`DeviceAccess::submit`], and so outside a renderer's
    /// device lock. It does the same for a drawable a `Queue::write_texture`
    /// wrote after the frame's submit, which this path never makes: a write
    /// made in `encode` goes with the frame's submit.
    pub fn present(
        &mut self,
        frame_id: Option<u64>,
        call_at: Option<Instant>,
        encode: impl FnOnce(&mut SurfaceFrame),
    ) -> Result<Presentation, SlotOutcome> {
        self.last_submission = None;
        self.acquire()?;
        let frame = self.acquired.take().expect("a drawable was just acquired");
        let encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kui-frame"),
            });
        let mut target = SurfaceFrame {
            texture: frame.texture.clone(),
            encoder,
        };
        encode(&mut target);
        let commands = target.encoder.finish();
        let encoded_at = Instant::now();
        self.gpu_completion.before_submit();
        // `None`: the device is lost and wgpu submitted nothing ([`Submit`]).
        self.last_submission = (self.access.submit)(commands);
        let submitted_at = Instant::now();
        let submitted_ns = GpuCompletion::submit_returned();
        let (ready, present_called_at) = match call_at {
            Some(at) => {
                self.gpu_completion
                    .commit_after_submit(frame_id, submitted_ns);
                let waited = self.pace_wait.until(at);
                self.queue.present(frame);
                let called = Instant::now();
                // Recorded after the present call, which it would delay.
                #[cfg(feature = "metrics")]
                self.pace_wait.count(&waited);
                (waited.from, called)
            }
            None => {
                self.queue.present(frame);
                let called = Instant::now();
                self.gpu_completion
                    .commit_after_submit(frame_id, submitted_ns);
                (submitted_at, called)
            }
        };
        let gpu_cost = self.gpu_completion.after_present_call();
        #[cfg(target_os = "macos")]
        let drawable_id = self.drawable_book.presented();
        #[cfg(not(target_os = "macos"))]
        let drawable_id = None;
        Ok(Presentation {
            encoded: encoded_at,
            submitted: submitted_at,
            ready,
            present_called: present_called_at,
            drawable_id,
            gpu_cost,
            gpu_newest: self.gpu_completion.newest_tagged(),
        })
    }

    /// Every frame whose GPU end the last present found finished, oldest
    /// first, with its GPU time (the newest is the presentation's
    /// `gpu_newest`). Read by reference: the loop takes it when paced and,
    /// under `metrics` with a timings hub attached, to amend earlier frame
    /// records under the commit lock.
    #[inline]
    pub fn gpu_done(&self) -> &[FrameGpuCost] {
        self.gpu_completion.done().costs()
    }

    /// Drop a held drawable without presenting it. wgpu discards it back to
    /// the swapchain; the book remembers it, since Metal reports it too,
    /// with no time (macOS).
    pub fn drop_acquired(&mut self) {
        if self.acquired.take().is_some() {
            #[cfg(target_os = "macos")]
            self.drawable_book.discard();
        }
    }

    /// Hand each presented reading that arrived since the last call to
    /// `each`, in arrival order. Reads no clock, except to resample the
    /// host clock once a second; never allocates. Nothing arrives off
    /// macOS.
    pub fn drain_presented(&mut self, mut each: impl FnMut(DrawablePresented)) {
        #[cfg(target_os = "macos")]
        {
            use kui_frame::vsync::macos::host_time::{HostClock, secs_to_host_ns};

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
        }
        #[cfg(not(target_os = "macos"))]
        let _ = &mut each;
    }
}

/// Accept a layer whose display sync reads on after the configure; refuse
/// one that reads off or could not be read.
#[cfg(any(target_os = "macos", test))]
const fn vsynced(display_sync: Option<bool>) -> Result<(), SurfaceError> {
    match display_sync {
        Some(true) => Ok(()),
        other => Err(SurfaceError::NotVsynced(other)),
    }
}

/// The surface's alpha mode: `Opaque` whenever the surface offers it, so
/// the layer is opaque (wgpu-hal's Metal configure sets the layer opaque
/// for it) whatever order the backend lists its modes in; otherwise the
/// first mode offered.
fn alpha_mode(offered: &[CompositeAlphaMode]) -> Result<CompositeAlphaMode, SurfaceError> {
    if offered.contains(&CompositeAlphaMode::Opaque) {
        return Ok(CompositeAlphaMode::Opaque);
    }
    offered
        .first()
        .copied()
        .ok_or_else(|| SurfaceError::NoSurface("no alpha mode".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Every test here that opens a Metal device holds it (F-255).
    #[cfg(target_os = "macos")]
    use crate::graphics::METAL_DEVICE;

    #[test]
    fn the_alpha_mode_is_opaque_whenever_the_surface_offers_it() {
        use CompositeAlphaMode::{Inherit, Opaque, PostMultiplied, PreMultiplied};

        assert_eq!(alpha_mode(&[Opaque, PostMultiplied]), Ok(Opaque));
        assert_eq!(
            alpha_mode(&[PostMultiplied, PreMultiplied, Opaque]),
            Ok(Opaque),
            "not the first mode listed"
        );
        assert_eq!(alpha_mode(&[PostMultiplied, Inherit]), Ok(PostMultiplied));
        assert_eq!(
            alpha_mode(&[]),
            Err(SurfaceError::NoSurface("no alpha mode".to_owned()))
        );
    }

    #[test]
    fn a_layer_that_does_not_read_display_sync_on_is_refused() {
        assert_eq!(vsynced(Some(true)), Ok(()));
        assert_eq!(
            vsynced(Some(false)),
            Err(SurfaceError::NotVsynced(Some(false)))
        );
        assert_eq!(vsynced(None), Err(SurfaceError::NotVsynced(None)));
    }

    /// Every configure reads display sync back, not only the first.
    /// A resize, a new drawable count and a lost or outdated surface's
    /// configure each refuse every present while the layer reads it off,
    /// and a configure that reads it on lifts the refusal. Only Immediate
    /// configures display sync off, so the test sets it on the surface's
    /// configuration as the stand-in for a configure that does not vsync
    /// (the surface itself never configures it). Needs a Metal device, not
    /// a window: without one it fails, unless `KUI_SKIP_METAL_TESTS=1`
    /// asks it to skip, which it says.
    #[cfg(target_os = "macos")]
    #[test]
    fn every_configure_reads_display_sync_back_and_a_refusal_stops_presents() {
        use objc2_quartz_core_03::CALayer;

        use super::super::metal_layer::{DrawableTap, WindowLayer, test_surface_on};

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _gpu = super::super::gpu_wait::gpu_section();
        let root = CALayer::new();
        let tap = DrawableTap::new();
        let layer = WindowLayer::new(&root, Some(Arc::clone(&tap)));
        let (instance, surface) = test_surface_on(&layer);
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            }))
        else {
            assert!(
                std::env::var_os("KUI_SKIP_METAL_TESTS").is_some_and(|skip| skip == "1"),
                "no Metal adapter: set KUI_SKIP_METAL_TESTS=1 to skip this test"
            );
            println!("SKIPPED every_configure_reads_display_sync_back: no Metal adapter");
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("a device on the Metal adapter");
        let options = SurfaceOptions {
            format: None,
            extra_usages: wgpu::TextureUsages::empty(),
            background: Color::rgb(0, 0, 0),
        };
        // Every configure goes through the access's configure.
        let configures = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let mut access = DeviceAccess::direct(&device, &queue);
        let direct = access.configure;
        let counted = Arc::clone(&configures);
        access.configure = Box::new(move |surface, config| {
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            direct(surface, config);
        });
        let count = || configures.load(std::sync::atomic::Ordering::Relaxed);
        let mut window = WindowSurface::on_surface(
            surface,
            &adapter,
            &device,
            &queue,
            options,
            (64, 64),
            access,
            (tap, None),
        )
        .expect("a vsync'd surface");
        assert_eq!(count(), 1, "the making configures through the access");
        assert_eq!(window.config.alpha_mode, CompositeAlphaMode::Opaque);
        assert!(layer.isOpaque(), "an Opaque surface makes the layer opaque");
        assert_eq!(window.drawables(), 2);
        assert_eq!(window.acquire(), Ok(()));
        // The pacer's three drawables, on a configure that reads sync on.
        assert_eq!(window.set_drawables(3), Ok(()));
        assert_eq!((window.drawables(), layer.maximumDrawableCount()), (3, 3));
        assert_eq!(count(), 2, "a new drawable count too");
        assert_eq!(window.acquire(), Ok(()));

        // A resize whose configure leaves display sync off.
        window.config.present_mode = PresentMode::Immediate;
        assert_eq!(
            window.resize(96, 48),
            Err(SurfaceError::NotVsynced(Some(false)))
        );
        assert_eq!(count(), 3, "a resize too");
        assert_eq!(window.acquire(), Err(SlotOutcome::NotVsynced));
        assert!(matches!(
            window.present(Some(1), None, |_| {}),
            Err(SlotOutcome::NotVsynced)
        ));
        assert_eq!(
            window.resize(96, 48),
            Err(SurfaceError::NotVsynced(Some(false))),
            "the refusal stands"
        );
        assert_eq!(
            window.resize(80, 40),
            Err(SurfaceError::NotVsynced(Some(false))),
            "a configure that still reads it off keeps it"
        );
        assert_eq!(window.acquire(), Err(SlotOutcome::NotVsynced));
        // A configure that reads it on again lifts it.
        window.config.present_mode = PresentMode::Fifo;
        assert_eq!(window.resize(64, 64), Ok(()));
        assert_eq!(window.acquire(), Ok(()));

        // A display move's configure is read back too, at a new drawable
        // count or at the same one.
        window.config.present_mode = PresentMode::Immediate;
        assert_eq!(
            window.set_drawables(2),
            Err(SurfaceError::NotVsynced(Some(false)))
        );
        assert_eq!(window.acquire(), Err(SlotOutcome::NotVsynced));
        window.config.present_mode = PresentMode::Fifo;
        assert_eq!(window.set_drawables(2), Ok(()));
        assert_eq!(window.acquire(), Ok(()));
        window.config.present_mode = PresentMode::Immediate;
        assert_eq!(
            window.set_drawables(2),
            Err(SurfaceError::NotVsynced(Some(false))),
            "the same count, configured again"
        );
        assert_eq!(window.acquire(), Err(SlotOutcome::NotVsynced));
        // And a lost or outdated surface's.
        window.config.present_mode = PresentMode::Fifo;
        let before = count();
        assert_eq!(
            window.reconfigure(SlotOutcome::SurfaceLost),
            SlotOutcome::SurfaceLost
        );
        assert_eq!(count(), before + 1, "a lost surface too");
        assert_eq!(window.acquire(), Ok(()));
        window.drop_acquired();
        window.config.present_mode = PresentMode::Immediate;
        assert_eq!(
            window.reconfigure(SlotOutcome::SurfaceOutdated),
            SlotOutcome::SurfaceOutdated
        );
        assert_eq!(window.acquire(), Err(SlotOutcome::NotVsynced));
        drop(window);
    }

    /// A window surface on a bare layer (no window) and its device. The
    /// fields drop in order: the surface before its layer.
    #[cfg(target_os = "macos")]
    struct BareSurface {
        window: WindowSurface,
        device: wgpu::Device,
        queue: wgpu::Queue,
        layer: objc2_06::rc::Retained<super::super::metal_layer::WindowLayer>,
        _root: objc2_06::rc::Retained<objc2_quartz_core_03::CALayer>,
        /// The machine's GPU section, for the surface's life (F-1029).
        _gpu: kui_test_support::gpu_lock::GpuSection,
    }

    /// A [`BareSurface`] made with `extra_usages`. Without a Metal adapter
    /// it fails, unless `KUI_SKIP_METAL_TESTS=1` asks it to skip, which it
    /// says for `test` and returns `None`. Its caller holds
    /// [`METAL_DEVICE`] from before this call until the surface drops; the
    /// surface holds the machine's GPU section.
    #[cfg(target_os = "macos")]
    fn bare_surface(extra_usages: wgpu::TextureUsages, test: &str) -> Option<BareSurface> {
        use objc2_quartz_core_03::CALayer;

        use super::super::metal_layer::{DrawableTap, WindowLayer, test_surface_on};

        let gpu = super::super::gpu_wait::gpu_section();

        let root = CALayer::new();
        let tap = DrawableTap::new();
        let layer = WindowLayer::new(&root, Some(Arc::clone(&tap)));
        let (instance, surface) = test_surface_on(&layer);
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            }))
        else {
            assert!(
                std::env::var_os("KUI_SKIP_METAL_TESTS").is_some_and(|skip| skip == "1"),
                "no Metal adapter: set KUI_SKIP_METAL_TESTS=1 to skip this test"
            );
            println!("SKIPPED {test}: no Metal adapter");
            return None;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("a device on the Metal adapter");
        let options = SurfaceOptions {
            format: None,
            extra_usages,
            background: Color::rgb(0, 0, 0),
        };
        let window = WindowSurface::on_surface(
            surface,
            &adapter,
            &device,
            &queue,
            options,
            (64, 64),
            DeviceAccess::direct(&device, &queue),
            (tap, None),
        )
        .expect("a vsync'd surface");
        Some(BareSurface {
            window,
            device,
            queue,
            layer,
            _root: root,
            _gpu: gpu,
        })
    }

    /// Every configure reads the layer's `framebufferOnly` back, as it
    /// reads display sync: on for a surface whose usage is a render
    /// attachment alone, off with an extra usage, at creation and after a
    /// resize, a new drawable count and a lost surface's configure. The
    /// test changes the configured usage between configures as the
    /// stand-in for a surface made with other options (the surface itself
    /// never changes it), so a flag read once at creation fails. Needs a
    /// Metal device, not a window (see [`bare_surface`]).
    #[cfg(target_os = "macos")]
    #[test]
    fn every_configure_reads_framebuffer_only_back() {
        const TEST: &str = "every_configure_reads_framebuffer_only_back";
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(mut bare) = bare_surface(wgpu::TextureUsages::empty(), TEST) else {
            return;
        };
        let window = &mut bare.window;
        assert_eq!(
            window.framebuffer_only(),
            Some(true),
            "a render attachment alone"
        );
        assert!(bare.layer.framebufferOnly(), "the layer's own flag");

        window.config.usage |= wgpu::TextureUsages::COPY_DST;
        assert_eq!(window.resize(96, 48), Ok(()));
        assert_eq!(
            window.framebuffer_only(),
            Some(false),
            "a resize, with a copy usage"
        );
        assert!(!bare.layer.framebufferOnly());

        window.config.usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        assert_eq!(window.set_drawables(3), Ok(()));
        assert_eq!(
            window.framebuffer_only(),
            Some(true),
            "a new drawable count"
        );

        window.config.usage |= wgpu::TextureUsages::COPY_SRC;
        assert_eq!(
            window.reconfigure(SlotOutcome::SurfaceLost),
            SlotOutcome::SurfaceLost
        );
        assert_eq!(
            window.framebuffer_only(),
            Some(false),
            "a lost surface's configure"
        );
        drop(bare);

        // Made with an extra usage, it reads off from the first configure.
        let Some(bare) = bare_surface(wgpu::TextureUsages::COPY_SRC, TEST) else {
            return;
        };
        assert_eq!(
            bare.window.framebuffer_only(),
            Some(false),
            "made with COPY_SRC"
        );
    }

    /// The sync word test's draw: [`SYNC_HEAVY_PASSES`] clear passes on a
    /// 16 MiB target, the copy of its corner onto the drawable (so the last
    /// pass waits for the heavy ones, as a frame's scene and its drawable
    /// copy do), then a 1-pixel draw on the drawable whose fragment stores
    /// the frame's value (a uniform) to the sync word.
    #[cfg(target_os = "macos")]
    struct SyncWordDraw {
        heavy: wgpu::Texture,
        heavy_view: wgpu::TextureView,
        value: wgpu::Buffer,
        pipeline: wgpu::RenderPipeline,
        bind_group: wgpu::BindGroup,
    }

    /// Clear passes before the sync draw: over a millisecond of GPU time on
    /// an M4 Pro, so a copy that does not wait for the draw runs while the
    /// frame does.
    #[cfg(target_os = "macos")]
    const SYNC_HEAVY_PASSES: usize = 32;

    #[cfg(target_os = "macos")]
    impl SyncWordDraw {
        const WGSL: &str = "
            @group(0) @binding(0) var<storage, read_write> word: u32;
            @group(0) @binding(1) var<uniform> frame: vec4<u32>;

            @vertex fn vs(@builtin(vertex_index) id: u32) -> @builtin(position) vec4<f32> {
                let p = vec2<f32>(f32((id << 1u) & 2u), f32(id & 2u));
                return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
            }

            @fragment fn fs() -> @location(0) vec4<f32> {
                word = frame.x;
                return vec4<f32>(0.0, 0.0, 0.0, 1.0);
            }
        ";

        fn new(device: &wgpu::Device, format: TextureFormat, word: &wgpu::Buffer) -> Self {
            let heavy = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("sync_word_heavy"),
                size: wgpu::Extent3d {
                    width: 2048,
                    height: 2048,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let heavy_view = heavy.create_view(&wgpu::TextureViewDescriptor::default());
            let value = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sync_word_value"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("sync_word_draw"),
                source: wgpu::ShaderSource::Wgsl(Self::WGSL.into()),
            });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("sync_word_draw"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(format.into())],
                }),
                multiview_mask: None,
                cache: None,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sync_word_draw"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: word.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: value.as_entire_binding(),
                    },
                ],
            });
            Self {
                heavy,
                heavy_view,
                value,
                pipeline,
                bind_group,
            }
        }

        /// One pass on `view`, cleared and stored.
        fn pass<'a>(
            encoder: &'a mut wgpu::CommandEncoder,
            view: &wgpu::TextureView,
            label: &str,
        ) -> wgpu::RenderPass<'a> {
            encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            })
        }

        /// Encode the frame onto `target`.
        fn encode(&self, target: &mut SurfaceFrame) {
            for _ in 0..SYNC_HEAVY_PASSES {
                drop(Self::pass(
                    &mut target.encoder,
                    &self.heavy_view,
                    "sync_word_heavy",
                ));
            }
            target.encoder.copy_texture_to_texture(
                self.heavy.as_image_copy(),
                target.texture.as_image_copy(),
                wgpu::Extent3d {
                    width: target.texture.width(),
                    height: target.texture.height(),
                    depth_or_array_layers: 1,
                },
            );
            let drawable = target
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = Self::pass(&mut target.encoder, &drawable, "sync_word_last");
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.set_scissor_rect(0, 0, 1, 1);
            pass.draw(0..3, 0..1);
        }
    }

    /// The sync word's route, through the surface's own present: a surface
    /// made `with_sync_word` hands out a 4-byte storage
    /// word; each frame runs [`SYNC_HEAVY_PASSES`] clear passes and copies
    /// their target's corner onto the drawable, then writes its own value
    /// to the word in a final 1-pixel draw on the drawable, and the
    /// sentinel the present commits copies that value, every frame, every
    /// other one paced (its sentinel committed before the present call).
    /// The sentinel is committed while the frame still runs, so a copy
    /// that did not wait for the draw (one committed before the submit, or
    /// on a queue of its own) would carry the last frame's
    /// value, and a sentinel without the copy, or a copy of a buffer the
    /// frame does not write, the zero the test leaves between frames. A
    /// surface made without it has no word. Needs a Metal device, not a
    /// window (see [`bare_surface`]).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sync_word_sentinel_copies_what_the_frame_last_wrote() {
        const TEST: &str = "a_sync_word_sentinel_copies_what_the_frame_last_wrote";
        const FRAMES: u32 = 8;

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(bare) = bare_surface(wgpu::TextureUsages::COPY_DST, TEST) else {
            return;
        };
        assert!(bare.window.sync_word().is_none(), "no word until asked for");
        let BareSurface {
            window,
            device,
            queue,
            layer,
            _root,
            _gpu,
        } = bare;
        let mut window = window.with_sync_word().with_gpu_end(GpuEndSource::Sentinel);
        let word = window.sync_word().expect("a Metal device makes a word");
        assert_eq!(word.size(), super::super::gpu_completion::SYNC_WORD_SIZE);
        assert!(word.usage().contains(wgpu::BufferUsages::STORAGE));
        let draw = SyncWordDraw::new(&device, window.format(), word);

        let mut copied = Vec::with_capacity(FRAMES as usize);
        for frame in 1..=FRAMES {
            let value = WindowSurface::sync_value(u64::from(frame));
            queue.write_buffer(
                &draw.value,
                0,
                &[value, 0, 0, 0].map(u32::to_le_bytes).concat(),
            );
            let call_at = (frame % 2 == 0).then(std::time::Instant::now);
            window
                .present(Some(u64::from(frame)), call_at, |target| {
                    draw.encode(target);
                })
                .expect("a present on the bare layer");
            crate::graphics::gpu_wait::device_idle(&device, "the frame completes");
            crate::graphics::gpu_wait::until("the sentinel completes", || {
                window.gpu_completion.settled()
            });
            copied.push(window.gpu_completion.copied_word());
            window.gpu_completion.clear_copied_word();
        }
        let expected: Vec<Option<u32>> = (1..=FRAMES)
            .map(|frame| Some(WindowSurface::sync_value(u64::from(frame))))
            .collect();
        assert_eq!(
            copied, expected,
            "each sentinel copies its own frame's word"
        );
        assert_eq!(
            window.gpu_end_dropped(),
            GpuEndDropped::default(),
            "no sample dropped"
        );
        assert_eq!(
            window.gpu_late_starts(),
            GpuLateStarts::default(),
            "a sentinel says nothing of its frame's start"
        );
        drop(window);
        drop(layer);
    }

    /// A frame that ends as kui-app's does, with a copy onto the drawable
    /// (F-249): [`SYNC_HEAVY_PASSES`] clear passes on a 16 MiB target, the
    /// copy of its corner onto the drawable, and, with a word, the frame's
    /// value (a 4-byte buffer) copied into it right after, in the same
    /// encoder.
    #[cfg(target_os = "macos")]
    struct CopyFrame {
        heavy: wgpu::Texture,
        heavy_view: wgpu::TextureView,
        value: wgpu::Buffer,
    }

    #[cfg(target_os = "macos")]
    impl CopyFrame {
        fn new(device: &wgpu::Device, format: TextureFormat) -> Self {
            let heavy = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("copy_frame_heavy"),
                size: wgpu::Extent3d {
                    width: 2048,
                    height: 2048,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let heavy_view = heavy.create_view(&wgpu::TextureViewDescriptor::default());
            let value = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("copy_frame_value"),
                size: 4,
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            Self {
                heavy,
                heavy_view,
                value,
            }
        }

        fn encode(&self, target: &mut SurfaceFrame, word: Option<&wgpu::Buffer>) {
            for _ in 0..SYNC_HEAVY_PASSES {
                drop(SyncWordDraw::pass(
                    &mut target.encoder,
                    &self.heavy_view,
                    "copy_frame_heavy",
                ));
            }
            target.encoder.copy_texture_to_texture(
                self.heavy.as_image_copy(),
                target.texture.as_image_copy(),
                wgpu::Extent3d {
                    width: target.texture.width(),
                    height: target.texture.height(),
                    depth_or_array_layers: 1,
                },
            );
            if let Some(word) = word {
                target
                    .encoder
                    .copy_buffer_to_buffer(&self.value, 0, word, 0, 4);
            }
        }
    }

    /// `source`'s sentinels through the surface's own present, for frames
    /// that end with a drawable copy and write their sync value right after
    /// it (F-249), every other frame paced (its commit before the present
    /// call, as a paced frame's is): each sentinel copies its own frame's
    /// value, also after the surface takes three drawables (frame 4) and
    /// after the ring makes a second word (frame 6), which a held sentinel
    /// encoded with the first word would miss; every frame after the first
    /// reports a fresh cost and none is dropped for a wrong word. With the
    /// wgpu-core patch, the frame's own buffers are collected alongside
    /// (armed in the frame's encode), and each sentinel ends no earlier
    /// than the latest of them: the word's write in the drawable copy's
    /// encoder orders the sentinel after the copy. Its caller holds
    /// [`METAL_DEVICE`].
    #[cfg(target_os = "macos")]
    fn the_word_after_the_drawable_copy(source: GpuEndSource, test: &str) {
        const FRAMES: u32 = 8;

        let Some(bare) = bare_surface(wgpu::TextureUsages::COPY_DST, test) else {
            return;
        };
        let BareSurface {
            window,
            device,
            queue,
            layer,
            _root,
            _gpu,
        } = bare;
        assert_eq!(window.gpu_end(), GpuEndSource::DEFAULT, "the default");
        let mut window = window.with_sync_word().with_gpu_end(source);
        assert_eq!(window.gpu_end(), source, "the source the surface took");
        let mut word = window
            .sync_word()
            .expect("a Metal device makes a word")
            .clone();
        let frame = CopyFrame::new(&device, window.format());
        let mut copied = Vec::with_capacity(FRAMES as usize);
        let mut costs = Vec::with_capacity(FRAMES as usize);
        #[cfg(feature = "wgpu-frame-end")]
        let mut margins = Vec::with_capacity(FRAMES as usize);
        for index in 1..=FRAMES {
            if index == 4 {
                window.set_drawables(3).expect("three drawables");
            }
            if index == 6 {
                word = window
                    .gpu_completion
                    .sync_word(&device)
                    .expect("a second word");
            }
            queue.write_buffer(
                &frame.value,
                0,
                &WindowSurface::sync_value(u64::from(index)).to_le_bytes(),
            );
            let call_at = (index % 2 == 0).then(Instant::now);
            let presentation = window
                .present(Some(u64::from(index)), call_at, |target| {
                    #[cfg(feature = "wgpu-frame-end")]
                    wgpu::wgc::kui::arm_frame_end();
                    frame.encode(target, Some(&word));
                })
                .expect("a present on the bare layer");
            costs.push(presentation.gpu_cost);
            #[cfg(feature = "wgpu-frame-end")]
            let mut frame_buffers = Vec::new();
            #[cfg(feature = "wgpu-frame-end")]
            wgpu::wgc::kui::take_frame_ends(&mut frame_buffers);
            crate::graphics::gpu_wait::device_idle(&device, "the frame completes");
            crate::graphics::gpu_wait::until("the sentinel completes", || {
                window.gpu_completion.settled()
            });
            copied.push(window.gpu_completion.copied_word());
            #[cfg(feature = "wgpu-frame-end")]
            {
                use objc2_metal_03::MTLCommandBuffer as _;

                let (frame_end, latest) = frame_buffers
                    .iter()
                    .map(|buffer| {
                        (
                            kui_frame::vsync::macos::host_time::secs_to_host_ns(
                                buffer.GPUEndTime(),
                            ),
                            buffer
                                .label()
                                .and_then(|label| crate::ns_string::utf8_of(&label, str::to_owned)),
                        )
                    })
                    .max()
                    .expect("the frame recorded a buffer");
                let (_, sentinel_end) = window
                    .gpu_completion
                    .times_in_flight()
                    .last()
                    .copied()
                    .flatten()
                    .expect("the frame's sentinel completed");
                margins.push((sentinel_end as i64 - frame_end as i64, latest));
            }
            window.gpu_completion.clear_copied_word();
        }
        let expected: Vec<Option<u32>> = (1..=FRAMES)
            .map(|index| Some(WindowSurface::sync_value(u64::from(index))))
            .collect();
        assert_eq!(
            copied, expected,
            "{source:?}: each sentinel copies its own frame's word"
        );
        assert!(
            costs[1..]
                .iter()
                .all(|cost| matches!(cost, GpuCostSample::Fresh(_))),
            "{source:?}: each later frame reports a fresh cost: {costs:?}"
        );
        assert_eq!(
            window.gpu_end_dropped().wrong_words,
            0,
            "{source:?}: no sentinel copied a wrong word"
        );
        #[cfg(feature = "wgpu-frame-end")]
        assert!(
            margins.iter().all(|(margin, _)| *margin >= 0),
            "{source:?}: sentinel end − the frame's latest buffer end ns, and that buffer's \
             label: {margins:?}"
        );
        drop(window);
        drop(layer);
    }

    /// See [`the_word_after_the_drawable_copy`]: a sentinel encoded and
    /// committed after each submit. Needs a Metal device, not a window.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sentinel_copies_the_word_written_after_the_drawable_copy() {
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        the_word_after_the_drawable_copy(
            GpuEndSource::Sentinel,
            "a_sentinel_copies_the_word_written_after_the_drawable_copy",
        );
    }

    /// See [`the_word_after_the_drawable_copy`]: a sentinel encoded after
    /// each present call and committed after the next submit. Needs a Metal
    /// device, not a window.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_pre_encoded_sentinel_copies_the_word_written_after_the_drawable_copy() {
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        the_word_after_the_drawable_copy(
            GpuEndSource::PreEncodedSentinel,
            "a_pre_encoded_sentinel_copies_the_word_written_after_the_drawable_copy",
        );
    }

    /// Through the surface's own present and a real drawable (F-249), on
    /// the surface's default source with the patch (F-253), every other
    /// frame paced and a reconfigure at frame 4: the frame end KUI's
    /// wgpu-core patch hands over is every buffer the frame recorded (its
    /// [`SYNC_HEAVY_PASSES`] passes' and the drawable copy's, labelled with
    /// the frame encoder's "kui-frame"), and none wgpu-core adds: not a
    /// pass's "Pre Pass" buffer, nor at the submit the transit buffer or
    /// the "(wgpu internal) Finalize" buffer, which comes last, so
    /// wgpu-hal relabels it "(wgpu internal) Signal", and which Metal
    /// stamps tens of µs after the frame. Every frame
    /// after the first reports a fresh cost, and none misses. Needs a Metal
    /// device, not a window.
    #[cfg(all(target_os = "macos", feature = "wgpu-frame-end"))]
    #[test]
    fn a_frame_end_through_a_drawable_is_the_frames_own_buffer() {
        const TEST: &str = "a_frame_end_through_a_drawable_is_the_frames_own_buffer";
        const FRAMES: u32 = 8;

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(bare) = bare_surface(wgpu::TextureUsages::COPY_DST, TEST) else {
            return;
        };
        let BareSurface {
            mut window,
            device,
            queue: _queue,
            layer,
            _root,
            _gpu,
        } = bare;
        assert_eq!(
            window.gpu_end(),
            GpuEndSource::FrameEnd,
            "the default with the patch"
        );
        let frame = CopyFrame::new(&device, window.format());
        let mut labels = Vec::with_capacity(FRAMES as usize);
        let mut costs = Vec::with_capacity(FRAMES as usize);
        for index in 1..=FRAMES {
            if index == 4 {
                window.set_drawables(3).expect("three drawables");
            }
            let call_at = (index % 2 == 0).then(Instant::now);
            let presentation = window
                .present(Some(u64::from(index)), call_at, |target| {
                    frame.encode(target, None);
                })
                .expect("a present on the bare layer");
            labels.push(
                window
                    .gpu_completion
                    .newest_buffers()
                    .into_iter()
                    .map(|buffer| buffer.label.unwrap_or_default())
                    .collect::<Vec<_>>(),
            );
            costs.push(presentation.gpu_cost);
            crate::graphics::gpu_wait::device_idle(&device, "the frame completes");
            crate::graphics::gpu_wait::until("the frame completes", || {
                window.gpu_completion.settled()
            });
        }
        for (index, labels) in labels.iter().enumerate() {
            let count = |name: &str| labels.iter().filter(|label| *label == name).count();
            assert_eq!(
                (
                    labels.len(),
                    count("kui-frame"),
                    count("copy_frame_heavy"),
                    count("(wgpu internal) Pre Pass"),
                ),
                (SYNC_HEAVY_PASSES + 1, 1, SYNC_HEAVY_PASSES, 0),
                "frame {}: every buffer the frame recorded and no other: {labels:?}",
                index + 1
            );
        }
        assert!(
            costs[1..]
                .iter()
                .all(|cost| matches!(cost, GpuCostSample::Fresh(_))),
            "each later frame reports a fresh cost: {costs:?}"
        );
        assert_eq!(
            window.gpu_end_dropped(),
            GpuEndDropped::default(),
            "no frame missed"
        );
        drop(window);
        drop(layer);
    }

    /// The submission a `wgpu::SubmissionIndex` names, read from its debug
    /// form: wgpu gives the number no accessor.
    #[cfg(target_os = "macos")]
    fn submission_number(index: &wgpu::SubmissionIndex) -> u64 {
        let text = format!("{index:?}");
        text.chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap_or_else(|_| panic!("a submission number in {text}"))
    }

    /// `texture`'s pixels, read on `queue`'s own Metal queue by a blit into
    /// a shared buffer. It reads what the queue committed before it, and
    /// never submits wgpu's pending writes.
    #[cfg(target_os = "macos")]
    fn read_drawable(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &objc2_06::runtime::ProtocolObject<dyn objc2_metal_03::MTLTexture>,
    ) -> Vec<u8> {
        use objc2_metal_03::{
            MTLBlitCommandEncoder as _, MTLBuffer as _, MTLCommandBuffer as _,
            MTLCommandEncoder as _, MTLCommandQueue as _, MTLDevice as _, MTLOrigin,
            MTLResourceOptions, MTLSize, MTLTexture as _,
        };

        let (width, height) = (texture.width(), texture.height());
        let row = width * 4;
        // SAFETY: the raw device and queue are only used to make a buffer
        // and to encode and commit one blit; neither is destroyed.
        let raw_device = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
            .map(|hal| hal.raw_device().clone())
            .expect("a Metal device");
        // SAFETY: as above.
        let raw_queue = unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }
            .map(|hal| objc2_06::Message::retain(hal.as_raw()))
            .expect("a Metal queue");
        let buffer = raw_device
            .newBufferWithLength_options(row * height, MTLResourceOptions::StorageModeShared)
            .expect("a readback buffer");
        let commands = raw_queue.commandBuffer().expect("a command buffer");
        let blit = commands.blitCommandEncoder().expect("a blit encoder");
        // SAFETY: the copy is the texture's whole first slice and level, into
        // a buffer of exactly that size; both outlive the wait below.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                texture,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
                MTLSize {
                    width,
                    height,
                    depth: 1,
                },
                &buffer,
                0,
                row,
                row * height,
            );
        }
        blit.endEncoding();
        commands.commit();
        commands.waitUntilCompleted();
        // SAFETY: the blit that wrote the shared buffer has completed, and
        // nothing else uses it.
        unsafe { std::slice::from_raw_parts(buffer.contents().cast::<u8>().as_ptr(), row * height) }
            .to_vec()
    }

    /// F-448 (KUI's wgpu-core patch, change 3): wgpu's present submits
    /// nothing for a drawable the frame's own submit moved to the present
    /// state, but still submits for one only `Queue::write_texture` wrote.
    ///
    /// - Three rendered frames: each frame's submission is the next number
    ///   after the frame before's, so no present between them submitted or
    ///   claimed a number.
    /// - Then a drawable written only by `write_texture`, presented with no
    ///   submit between: read back after the device goes idle, it holds
    ///   the written texels, not the earlier frames' clear, and the present
    ///   made exactly one submission. A poll never submits pending writes,
    ///   so a present that left the copy there (PR 11101 before `ca23c2a`)
    ///   fails on the texels.
    /// - Then a drawable nothing wrote: its present still clears it (#6748),
    ///   so it reads back all zero, not an earlier frame's texels, and makes
    ///   exactly one submission.
    ///
    /// The drawable's move to the present state goes in that same
    /// submission and is a no-op on Metal: checking it needs a backend
    /// whose barrier changes the texture (Vulkan's layout transition, under
    /// its validation layer). Needs a Metal device, not a window (see
    /// [`bare_surface`]).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_drawable_written_only_by_write_texture_still_presents_its_copy() {
        const TEST: &str = "a_drawable_written_only_by_write_texture_still_presents_its_copy";
        const RENDERED: u64 = 3;

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(bare) = bare_surface(wgpu::TextureUsages::COPY_DST, TEST) else {
            return;
        };
        let BareSurface {
            mut window,
            device,
            queue,
            layer,
            _root,
            _gpu,
        } = bare;
        assert_eq!(
            window.format().block_copy_size(None),
            Some(4),
            "a 4-byte texel"
        );

        let mut rendered = Vec::new();
        for frame in 1..=RENDERED {
            window
                .present(Some(frame), None, |target| {
                    let view = target
                        .texture
                        .create_view(&wgpu::TextureViewDescriptor::default());
                    drop(SyncWordDraw::pass(&mut target.encoder, &view, "cleared"));
                })
                .expect("a present on the bare layer");
            rendered.push(submission_number(
                &window.take_submission().expect("the frame's submission"),
            ));
            crate::graphics::gpu_wait::device_idle(&device, "the frame completes");
        }
        assert!(
            rendered.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "a rendered frame's present submits nothing: {rendered:?}"
        );

        window.acquire().expect("an acquire on the bare layer");
        let frame = window.acquired.take().expect("a held drawable");
        // SAFETY: the raw texture is only retained, and read by one blit.
        let raw = unsafe { frame.texture.as_hal::<wgpu::hal::api::Metal>() }
            .map(|hal| objc2_06::Message::retain(hal.raw_handle()))
            .expect("a Metal texture");
        let (width, height) = (frame.texture.width(), frame.texture.height());
        let texels: Vec<u8> = (0..width * height)
            .flat_map(|texel| [0x5a, (texel % 251) as u8, 0xc3, 0xff])
            .collect();
        queue.write_texture(
            frame.texture.as_image_copy(),
            &texels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            frame.texture.size(),
        );
        window.queue.present(frame);
        let _ = window.drawable_book.presented();
        crate::graphics::gpu_wait::device_idle(&device, "the present completes");
        let read = read_drawable(&device, &queue, &raw);
        assert!(
            read == texels,
            "the present submitted the write_texture copy: texel 0 reads {:?}, wrote {:?}",
            &read[..4],
            &texels[..4]
        );
        let next = submission_number(
            &queue
                .submit(std::iter::empty::<wgpu::CommandBuffer>())
                .expect("a live device submits"),
        );
        assert_eq!(
            next,
            rendered[rendered.len() - 1] + 2,
            "the write_texture-only present made exactly one submission"
        );

        // A drawable nothing wrote: its present still clears it
        // (gfx-rs/wgpu#6748) and makes exactly one submission. Every drawable
        // of the layer holds an earlier frame's texels by now (black at alpha
        // 0xff, or the copy above), so a present that skipped the clear reads
        // non-zero.
        assert!(
            u64::from(window.drawables()) <= RENDERED + 1,
            "every drawable was written before the undrawn present"
        );
        window.acquire().expect("an acquire on the bare layer");
        let frame = window.acquired.take().expect("a held drawable");
        // SAFETY: the raw texture is only retained, and read by one blit.
        let raw = unsafe { frame.texture.as_hal::<wgpu::hal::api::Metal>() }
            .map(|hal| objc2_06::Message::retain(hal.raw_handle()))
            .expect("a Metal texture");
        window.queue.present(frame);
        let _ = window.drawable_book.presented();
        crate::graphics::gpu_wait::device_idle(&device, "the undrawn present completes");
        let read = read_drawable(&device, &queue, &raw);
        assert!(
            read.iter().all(|&byte| byte == 0),
            "the undrawn present cleared the drawable: texel 0 reads {:?}",
            &read[..4]
        );
        let last = submission_number(
            &queue
                .submit(std::iter::empty::<wgpu::CommandBuffer>())
                .expect("a live device submits"),
        );
        assert_eq!(
            last,
            next + 2,
            "the undrawn present made exactly one submission"
        );
        drop(window);
        drop(layer);
    }

    /// Ask 3 (`F-89`): `WindowSurface::present` returns each submitted frame's
    /// real `wgpu::SubmissionIndex` from `take_submission`, clears it once
    /// taken, advances across frames, and clears on failed presents.
    /// Needs a Metal device, not a window.
    #[cfg(target_os = "macos")]
    #[test]
    fn present_returns_submission_index_and_clears_on_take() {
        const TEST: &str = "present_returns_submission_index_and_clears_on_take";

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(bare) = bare_surface(wgpu::TextureUsages::COPY_DST, TEST) else {
            return;
        };
        let BareSurface {
            mut window,
            device,
            queue: _queue,
            layer,
            _root,
            _gpu,
        } = bare;
        let frame = CopyFrame::new(&device, window.format());

        assert!(
            window.take_submission().is_none(),
            "no submission index before the first present"
        );

        // Each present yields a fresh SubmissionIndex that clears on take.
        window
            .present(Some(1), None, |target| frame.encode(target, None))
            .expect("first present succeeds");
        let first = window
            .take_submission()
            .expect("first present returns a SubmissionIndex");
        assert!(
            window.take_submission().is_none(),
            "take_submission clears the stored index"
        );

        window
            .present(Some(2), None, |target| frame.encode(target, None))
            .expect("second present succeeds");
        let second = window
            .take_submission()
            .expect("second present returns a SubmissionIndex");
        assert!(window.take_submission().is_none());
        assert_ne!(
            format!("{first:?}"),
            format!("{second:?}"),
            "consecutive submissions yield distinct indices"
        );
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(second),
                timeout: Some(std::time::Duration::from_secs(5)),
            })
            .expect("device waits cleanly on returned submission index");

        // A refused present must leave take_submission empty.
        window.refused = Some(SurfaceError::NotVsynced(Some(false)));
        assert!(matches!(
            window.present(Some(4), None, |target| frame.encode(target, None)),
            Err(SlotOutcome::NotVsynced)
        ));
        assert!(window.take_submission().is_none());

        drop(window);
        drop(layer);
    }

    /// A paced present records its wait's lateness and spin into the
    /// surface's pace-wait cells after the present call returns; an unpaced
    /// present records nothing. Needs a Metal device, not a window.
    #[cfg(all(target_os = "macos", feature = "metrics"))]
    #[test]
    fn paced_present_counts_its_wait_and_unpaced_counts_nothing() {
        use kui_frame::pace_counters::PaceWaitCells;

        const TEST: &str = "paced_present_counts_its_wait_and_unpaced_counts_nothing";
        static CELLS: PaceWaitCells = PaceWaitCells::new();

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(bare) = bare_surface(wgpu::TextureUsages::COPY_DST, TEST) else {
            return;
        };
        let BareSurface {
            mut window,
            device,
            queue: _queue,
            layer,
            _root,
            _gpu,
        } = bare;
        window.pace_wait.set_cells(&CELLS);
        let frame = CopyFrame::new(&device, window.format());

        // Unpaced present: no wait, no count.
        window
            .present(Some(1), None, |target| frame.encode(target, None))
            .expect("unpaced present succeeds");
        assert_eq!(CELLS.late.read().count, 0, "unpaced present counts no late");
        assert_eq!(CELLS.spun.read().count, 0, "unpaced present counts no spin");

        // Paced present with a future deadline (long enough to survive encode
        // and submit): must spin before presenting and record both lateness
        // and a non-zero spin duration through `self.pace_wait.count`.
        let mut paced = 0u64;
        for attempt in 0..20u64 {
            let lead = std::time::Duration::from_millis(2 + attempt);
            let deadline = Instant::now() + lead;
            window
                .present(Some(2 + attempt), Some(deadline), |target| {
                    frame.encode(target, None);
                })
                .expect("paced present succeeds");
            paced += 1;
            let late = CELLS.late.read();
            let spun = CELLS.spun.read();
            assert_eq!(late.count, paced, "every paced present records lateness");
            assert_eq!(spun.count, paced, "every paced present records spin");
            if spun.total_ns > 0 {
                break;
            }
        }
        assert!(
            CELLS.spun.read().total_ns > 0,
            "at least one paced present spun before presenting"
        );

        let submission = window.take_submission();
        device
            .poll(wgpu::PollType::Wait {
                submission_index: submission,
                timeout: Some(std::time::Duration::from_secs(5)),
            })
            .expect("device waits cleanly after paced present");

        drop(window);
        drop(layer);
    }

    /// `F-219`: `WindowSurface::set_background` updates the bare Metal layer's
    /// `backgroundColor` to the exact new sRGB colour at runtime without
    /// opening a native window.
    #[cfg(target_os = "macos")]
    #[test]
    fn set_background_updates_layer_color_at_runtime() {
        use objc2_core_graphics_03::CGColor;

        const TEST: &str = "set_background_updates_layer_color_at_runtime";

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(bare) = bare_surface(wgpu::TextureUsages::empty(), TEST) else {
            return;
        };
        let BareSurface {
            mut window,
            layer,
            _root,
            ..
        } = bare;

        let updated = Color::rgba(255, 102, 51, 255);
        assert!(
            window.set_background(updated),
            "set_background must update the Metal layer"
        );
        let color = layer
            .backgroundColor()
            .expect("Metal layer has a background colour");
        let count = CGColor::number_of_components(Some(&color));
        assert_eq!(count, 4);
        // SAFETY: `components` points at `count` CGFloats owned by `color`.
        let components =
            unsafe { std::slice::from_raw_parts(CGColor::components(Some(&color)), count) };
        assert_eq!(components, [1.0, 0.4, 0.2, 1.0]);

        drop(window);
        drop(layer);
    }
}
