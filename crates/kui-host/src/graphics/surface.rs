//! A window's swapchain: [`WindowSurface`].
//!
//! The surface acquires the window's drawable, hands a core an encoder and
//! the drawable's texture to draw onto ([`SurfaceFrame`]), then finishes,
//! submits and presents the frame. It times each of those steps, which the
//! window loop writes into the frame's record. It does not draw: what a
//! frame shows is the core's.
//!
//! The surface presents vsync'd (Fifo) with two drawables
//! ([`FRAME_LATENCY`]) on every display, and has no other mode: KUI never
//! tears (owner decision 2026-11-19). On macOS it refuses a window whose
//! layer does not read display sync on after the configure
//! ([`SurfaceError::NotVsynced`]).
//!
//! On macOS the surface sits on the window's own Metal layer
//! ([`super::metal_layer`]), which reports each drawable's presented time
//! into a ring: [`WindowSurface::drain_presented`] reads it. After each
//! present, an empty sentinel command buffer on the GPU's queue measures
//! the GPU's time ([`GpuCompletion`]).

use std::sync::Arc;
use std::time::Instant;

use kui_frame::SlotOutcome;
use kui_types::Color;
use tracing::error;
use wgpu::{PresentMode, Surface, SurfaceColorSpace, SurfaceConfiguration, TextureFormat};
use winit::window::Window;

use super::gpu_completion::{FrameGpuCost, GpuCompletion, GpuCostSample};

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
    /// `Queue::present` returned.
    pub present_called: Instant,
    /// The drawable the frame was presented in, which its presented reading
    /// names (macOS); `None` elsewhere.
    pub drawable_id: Option<u64>,
    /// The GPU's time as the sentinels knew it after this present.
    pub gpu_cost: GpuCostSample,
    /// The newest frame whose GPU sentinel finished, with its GPU time.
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

/// Submits a frame's command buffer. The default submits on the surface's
/// queue; a renderer that serializes its submits with its own device work
/// passes its own ([`WindowSurface::with_submit`]).
pub type Submit = Box<dyn Fn(wgpu::CommandBuffer) + Send>;

/// The swapchain's frame latency: the layer holds two drawables.
pub const FRAME_LATENCY: u32 = 1;

/// How the window's swapchain is set up. It always presents vsync'd
/// (Fifo) at [`FRAME_LATENCY`].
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
    /// The window's layer does not read display sync on after the
    /// configure (`None`: it could not be read), so its presents could
    /// tear. KUI presents vsync'd only, so the surface is refused.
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
    /// kept until the surface drops (macOS).
    #[cfg(target_os = "macos")]
    _window: Arc<Window>,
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
    submit: Submit,
    gpu_completion: GpuCompletion,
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
    /// Call it on the main thread, which owns the window's view; the
    /// surface can then move to the window's frame thread.
    pub fn new(
        instance: &wgpu::Instance,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        window: Arc<Window>,
        options: SurfaceOptions,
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

        let caps = surface.get_capabilities(adapter);
        let format = match options.format {
            Some(format) if caps.formats.contains(&format) => format,
            Some(format) => return Err(SurfaceError::Format(format)),
            None => caps
                .formats
                .iter()
                .copied()
                .find(TextureFormat::is_srgb)
                .or_else(|| caps.formats.first().copied())
                .ok_or_else(|| SurfaceError::NoSurface("no format".to_owned()))?,
        };
        if !caps.usages.contains(options.extra_usages) {
            return Err(SurfaceError::Usages(options.extra_usages));
        }
        let config = SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | options.extra_usages,
            format,
            // `Auto` resolves to `Srgb` for non-fp16 formats and is supported
            // for every format in `caps.formats`. Since wgpu-hal 30.0.2
            // `Srgb` sets the Metal layer's colour space to sRGB, so Core
            // Animation colour-matches the frames to the display.
            color_space: SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            // Every surface offers Fifo (wgpu's guarantee).
            present_mode: PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: FRAME_LATENCY,
        };
        surface.configure(device, &config);
        // The layer shows the background wherever no drawable covers it,
        // and its top-left gravity crops or reveals the last frame during a
        // live resize instead of stretching it.
        #[cfg(target_os = "macos")]
        if !super::metal_layer::configure_layer(&surface, options.background) {
            tracing::debug!(
                "the window surface is not Metal; its layer keeps the default background and gravity"
            );
        }
        #[cfg(not(target_os = "macos"))]
        let _ = options.background;
        // wgpu-hal sets the layer's display sync from the present mode; the
        // read is the window server's own word that presents wait for the
        // vsync.
        #[cfg(target_os = "macos")]
        vsynced(super::metal_layer::display_sync(&surface))?;

        let submit_queue = queue.clone();
        Ok(Self {
            surface,
            acquired: None,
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
            device: device.clone(),
            queue: queue.clone(),
            submit: Box::new(move |commands| {
                submit_queue.submit(std::iter::once(commands));
            }),
            gpu_completion: GpuCompletion::new(queue),
        })
    }

    /// Submit through `submit` instead of the queue directly.
    #[must_use]
    pub fn with_submit(mut self, submit: Submit) -> Self {
        self.submit = submit;
        self
    }

    /// Resize the swapchain to `width` by `height` device pixels. A zero
    /// size (a minimised window) is ignored. A held drawable is dropped.
    pub fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 && (width, height) != self.size() {
            self.drop_acquired();
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
        }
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

    /// Acquire the drawable for the next frame and hold it. Under Fifo this
    /// blocks until the swapchain frees one. Lost and Outdated reconfigure
    /// the surface; Timeout and Validation log; Occluded is silent. Each
    /// failure returns the slot's outcome, which says whether a retry can
    /// succeed ([`SlotOutcome::is_transient`]). A held drawable makes this a
    /// no-op.
    pub fn acquire(&mut self) -> Result<(), SlotOutcome> {
        if self.acquired.is_some() {
            return Ok(());
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return Err(SlotOutcome::SurfaceLost);
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return Err(SlotOutcome::SurfaceOutdated);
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

    /// Draw the held drawable through `encode`, then finish, submit and
    /// present it. `frame_id` tags the frame's GPU sentinel. Without a held
    /// drawable it acquires one first; a failed acquire returns its outcome
    /// and draws nothing.
    pub fn present(
        &mut self,
        frame_id: Option<u64>,
        encode: impl FnOnce(&mut SurfaceFrame),
    ) -> Result<Presentation, SlotOutcome> {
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
        (self.submit)(commands);
        let submitted_at = Instant::now();
        let submitted_ns = GpuCompletion::submit_returned();
        self.queue.present(frame);
        let present_called_at = Instant::now();
        let gpu_cost = self.gpu_completion.after_present(frame_id, submitted_ns);
        #[cfg(target_os = "macos")]
        let drawable_id = self.drawable_book.presented();
        #[cfg(not(target_os = "macos"))]
        let drawable_id = None;
        Ok(Presentation {
            encoded: encoded_at,
            submitted: submitted_at,
            present_called: present_called_at,
            drawable_id,
            gpu_cost,
            gpu_newest: self.gpu_completion.newest_tagged(),
        })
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
    /// `each`, in arrival order, and return how many the ring dropped
    /// unread meanwhile. Reads no clock, except to resample the host clock
    /// once a second; never allocates. Nothing arrives off macOS.
    pub fn drain_presented(&mut self, mut each: impl FnMut(DrawablePresented)) -> u64 {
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

    /// Presented readings the ring dropped unread, in all.
    pub fn presented_dropped(&self) -> u64 {
        #[cfg(target_os = "macos")]
        return self.presented_reader.dropped();
        #[cfg(not(target_os = "macos"))]
        0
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layer_that_does_not_read_display_sync_on_is_refused() {
        assert_eq!(vsynced(Some(true)), Ok(()));
        assert_eq!(
            vsynced(Some(false)),
            Err(SurfaceError::NotVsynced(Some(false)))
        );
        assert_eq!(vsynced(None), Err(SurfaceError::NotVsynced(None)));
    }
}
