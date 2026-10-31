//! Shared GPU context and device management.
//!
//! This module provides the [`GraphicsContext`] which initializes and manages
//! the core wgpu resources shared across all windows in the application.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tracing::warn;
use wgpu::{Adapter, Device, Features, Instance, Queue};

use crate::metrics::startup::{StartupStage, StartupTimeline};
use crate::render::{PipelineSet, ShaderRegistry};
use crate::text::TextSystem;

/// The count of uncaptured wgpu errors on one device, kept by the handler
/// [`install_gpu_error_handlers`] puts on it.
///
/// The unified renderer reads the count of the device it draws with when a
/// frame begins, and a count that moved since its last frame makes it drop
/// what it retained for its boundaries: that frame's encoder may have been
/// rejected, and with it the copies that fill the retained geometry and the
/// passes that draw the raster snapshots. An error on another device leaves
/// it alone. The handler must therefore stay installed on every device a
/// renderer draws with; on a device whose handler was replaced the count
/// does not move, and a rejected frame's geometry is replayed as if it had
/// been filled.
///
/// Clones share one count. A default count is moved by no handler: it is
/// for a renderer on a device that keeps wgpu's own handler, which panics on
/// the first uncaptured error, so no frame follows one.
#[derive(Clone, Debug, Default)]
pub struct GpuErrorCount(Arc<AtomicU64>);

impl GpuErrorCount {
    /// How many uncaptured errors the device has reported since the handler
    /// that keeps this count was installed.
    #[must_use]
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    /// Count one uncaptured error.
    fn record(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Replace wgpu's default uncaptured-error and device-lost handlers
/// (audit C-068), and return the count of `device`'s uncaptured errors.
///
/// wgpu 30's default uncaptured-error handler is `panic!`, and this
/// workspace ships `panic = "abort"` in release — without this hook any
/// transient GPU validation error (e.g. a driver hiccup or an
/// out-of-range copy) kills the whole process. kui's GPU layer already
/// degrades gracefully at the call sites that can fail (atlas
/// exhaustion skips glyphs, zero-sized resizes are ignored), so the
/// right global posture is log-and-continue: the frame that triggered
/// the error may render degraded, but the app survives and keeps
/// producing frames. Device loss cannot be recovered here (recreation
/// requires rebuilding every surface and cache above this layer); it is
/// logged loudly so the failure is diagnosable rather than a silent
/// abort.
///
/// A device has one uncaptured-error handler, so a second call replaces
/// the first, and the count the first call returned stops moving. Every
/// renderer on the device must be given the count of the last call:
/// [`GraphicsContext::new`] calls this once and keeps the count in
/// [`GraphicsContext::gpu_errors`].
#[must_use = "every renderer on this device needs the count"]
pub fn install_gpu_error_handlers(device: &Device) -> GpuErrorCount {
    let count = GpuErrorCount::default();
    let sink = count.clone();
    device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
        sink.record();
        tracing::error!(
            target: "kui::gpu",
            %error,
            "uncaptured wgpu error — frame output may be degraded"
        );
    }));
    device.set_device_lost_callback(Box::new(|reason, message| {
        tracing::error!(
            target: "kui::gpu",
            ?reason,
            %message,
            "wgpu device lost — rendering cannot continue on this device"
        );
    }));
    count
}

/// Shared graphics context providing GPU access for all windows.
///
/// `GraphicsContext` encapsulates the wgpu instance, adapter, device, and queue
/// that are shared across all windows in the application. While each window has
/// its own rendering surface, they all share the same underlying GPU device
/// and command queue for efficient resource utilization.
///
/// # Architecture
///
/// ```text
/// ┌─────────────────────────────────────────────────────────────┐
/// │                 GraphicsContext (SHARED)                    │
/// │  ┌──────────┐  ┌─────────┐  ┌────────┐  ┌───────┐          │
/// │  │ Instance │  │ Adapter │  │ Device │  │ Queue │          │
/// │  └──────────┘  └─────────┘  └────────┘  └───────┘          │
/// └─────────────────────────────────────────────────────────────┘
///                              │
///              ┌───────────────┼───────────────┐
///              ▼               ▼               ▼
///        ┌──────────┐   ┌──────────┐   ┌──────────┐
///        │ Surface  │   │ Surface  │   │ Surface  │  ← ISOLATED
///        │ Window 1 │   │ Window 2 │   │ Window 3 │
///        └──────────┘   └──────────┘   └──────────┘
/// ```
///
/// # Window Isolation
///
/// Each window has its own [`WindowSurface`](super::WindowSurface) which is
/// completely isolated from other windows. Windows cannot accidentally render
/// to each other because:
///
/// - Each `Surface` is created from a specific OS window handle
/// - Each `Surface` has its own swap chain textures (the actual pixels)
/// - Rendering commands target a specific surface's textures
///
/// The shared `Device` and `Queue` are just the "factory" and "command router" -
/// they don't determine WHERE rendering happens. Think of it like multiple
/// browser tabs sharing the same GPU driver: they share the hardware connection,
/// but each tab has its own isolated framebuffer.
///
/// # GPU Features
///
/// The context requests modern GPU features for optimal UI rendering:
///
/// | Feature | Purpose |
/// |---------|---------|
/// | `IMMEDIATES` | Push constants for efficient per-draw data |
/// | `SHADER_F16` | Half-precision floats for performance |
/// | `POLYGON_MODE_LINE` | Wireframe rendering for debugging |
/// | `CLEAR_TEXTURE` | Efficient texture clearing |
/// | `SUBGROUP` | Parallel compute operations |
/// | `PIPELINE_CACHE` | Faster shader compilation (Vulkan) |
/// | `DUAL_SOURCE_BLENDING` | Advanced UI blending effects |
///
/// Features are requested but gracefully degraded if unavailable.
///
/// # Backend Selection
///
/// Only Vulkan and Metal backends are enabled, as these are the primary
/// targets for desktop applications. DX12 and OpenGL are excluded to
/// reduce complexity and improve performance.
pub struct GraphicsContext {
    /// The wgpu instance - the entry point to the graphics system.
    ///
    /// # What is an Instance?
    ///
    /// The Instance is like a "driver manager" that initializes the
    /// graphics subsystem and discovers available GPUs. Think of it
    /// as similar to initializing a database driver before you can
    /// connect to any database.
    ///
    /// ```text
    /// Backend analogy:              GPU equivalent:
    /// ─────────────────             ───────────────
    /// Database Driver         →     Graphics Instance
    /// (e.g., pg driver)             (Vulkan/Metal loader)
    ///
    /// List available DBs      →     Enumerate adapters (GPUs)
    /// Connect to DB           →     Create device from adapter
    /// ```
    ///
    /// # What does it do?
    ///
    /// - **Loads the graphics API**: On Linux, this loads the Vulkan driver.
    ///   On macOS, it initializes Metal.
    ///
    /// - **Enumerates GPUs**: Discovers all available graphics adapters
    ///   (your discrete GPU, integrated GPU, software renderer, etc.)
    ///
    /// - **Creates surfaces**: When we need to render to a window, the
    ///   instance creates a "surface" - a connection between the GPU
    ///   and that specific window.
    ///
    /// # Lifetime
    ///
    /// The instance must live as long as any resources created from it.
    /// We keep it here to ensure surfaces remain valid.
    pub instance: Instance,

    /// The GPU adapter - represents a physical graphics card.
    ///
    /// # What is an Adapter?
    ///
    /// An Adapter represents a physical GPU in your system. If you have
    /// multiple GPUs (common in laptops with integrated + discrete graphics,
    /// or workstations with multiple cards), each one is a separate adapter.
    ///
    /// ```text
    /// Backend analogy:              GPU equivalent:
    /// ─────────────────             ───────────────
    /// Database Server         →     Physical GPU
    /// Server Hostname         →     Adapter
    /// Server Capabilities     →     Supported Features
    /// ```
    ///
    /// # Common adapter types
    ///
    /// - **Discrete GPU**: Dedicated graphics card (NVIDIA RTX, AMD Radeon)
    ///   - Best performance, has its own dedicated memory (VRAM)
    ///   - We prefer this when available (PowerPreference::HighPerformance)
    ///
    /// - **Integrated GPU**: Built into the CPU (Intel UHD, AMD APU, Apple M1)
    ///   - Shares system RAM, lower power consumption
    ///   - Good enough for basic UI rendering
    ///
    /// - **Software Renderer**: CPU-based fallback (llvmpipe, SwiftShader)
    ///   - Very slow, used when no GPU is available
    ///   - We disable this (force_fallback_adapter: false)
    ///
    /// # What can we learn from it?
    ///
    /// The adapter tells us:
    /// - GPU name and vendor (e.g., "NVIDIA GeForce RTX 3080 Ti")
    /// - Supported features (what the GPU can do)
    /// - Limits (max texture size, max buffers, etc.)
    /// - Backend (Vulkan, Metal, DX12)
    pub adapter: Adapter,

    /// The logical GPU device - your application's handle to the GPU.
    ///
    /// # What is a Device?
    ///
    /// Think of the GPU like a remote server that your application talks to.
    /// Just like you'd use an HTTP client to talk to a backend API, you use
    /// the `Device` to talk to the GPU.
    ///
    /// The relationship looks like this:
    ///
    /// ```text
    /// Backend analogy:          GPU equivalent:
    /// ─────────────────         ───────────────
    /// HTTP Client         →     Device
    /// API Endpoint        →     GPU Hardware
    /// Request/Response    →     Commands/Results
    /// JSON Payload        →     Buffers/Textures
    /// ```
    ///
    /// # What does it do?
    ///
    /// The Device is a "factory" for creating GPU resources:
    ///
    /// - **Buffers**: Chunks of GPU memory (like allocating RAM, but on the GPU).
    ///   Used to store vertex data, uniform data, etc.
    ///
    /// - **Textures**: 2D/3D images stored on the GPU (like image files loaded
    ///   into GPU memory). Used for sprites, UI elements, fonts, etc.
    ///
    /// - **Pipelines**: Compiled shader programs that tell the GPU how to
    ///   transform vertices and color pixels. Think of these like compiled
    ///   SQL queries - you define them once, then execute them many times.
    ///
    /// - **Bind Groups**: Collections of resources (buffers, textures) that
    ///   shaders can access. Like dependency injection for GPU programs.
    ///
    /// # Why Arc?
    ///
    /// Wrapped in `Arc` (atomic reference counting) because multiple windows
    /// need to share this same device. Each window's surface needs to create
    /// resources, but they all use the same underlying GPU connection. It's
    /// like having multiple HTTP clients sharing a connection pool.
    ///
    /// # Physical vs Logical Device
    ///
    /// - **Adapter** (above): The physical GPU hardware (like a server's IP address)
    /// - **Device**: A logical connection to that GPU (like an authenticated session)
    ///
    /// You can have multiple logical devices per physical GPU, each with
    /// different feature sets or resource limits (though we only use one).
    pub device: Arc<Device>,

    /// The command queue - the GPU's "inbox" for work requests.
    ///
    /// # What is a Queue?
    ///
    /// The GPU doesn't execute commands immediately. Instead, you batch up
    /// commands and submit them to a queue. The GPU processes this queue
    /// asynchronously, similar to how a message queue (RabbitMQ, Kafka)
    /// processes messages.
    ///
    /// ```text
    /// Backend analogy:              GPU equivalent:
    /// ─────────────────             ───────────────
    /// Message Queue           →     Command Queue
    /// Publish Message         →     Submit Commands
    /// Consumer Processing     →     GPU Execution
    /// Async Processing        →     Parallel Execution
    /// ```
    ///
    /// # How it works
    ///
    /// 1. **Record Commands**: You create a `CommandEncoder` (like building
    ///    a batch of operations) and record what you want the GPU to do:
    ///    "clear the screen", "draw these triangles", "copy this texture"
    ///
    /// 2. **Submit to Queue**: Call `queue.submit(commands)` to send the
    ///    batch to the GPU. This returns immediately - it doesn't wait
    ///    for the GPU to finish.
    ///
    /// 3. **GPU Executes**: The GPU processes commands in order, potentially
    ///    parallelizing operations that don't depend on each other.
    ///
    /// 4. **Present**: For rendering, the final "present" command displays
    ///    the result on screen (like committing a database transaction).
    ///
    /// # Why is this fast?
    ///
    /// This asynchronous model is why GPUs are so fast for graphics:
    ///
    /// - **CPU doesn't wait**: Your app keeps running while GPU works
    /// - **Batching**: Many operations are combined into fewer GPU calls
    /// - **Parallelism**: GPU can overlap execution of independent commands
    /// - **Pipelining**: While GPU renders frame N, CPU prepares frame N+1
    ///
    /// # Why Arc?
    ///
    /// Like the device, the queue is shared across all windows. Each window
    /// submits its rendering commands to this same queue. The GPU handles
    /// scheduling and ensures commands execute in the correct order.
    pub queue: Arc<Queue>,

    /// The device's pipeline set: every render pipeline, built once per
    /// target format, off the frame path. [`Self::new`] starts it on
    /// [`PipelineSet::GUESSED_SURFACE_FORMAT`]; each window's renderer clones
    /// its pipelines out of it.
    pub pipelines: Arc<PipelineSet>,

    /// Shared text system for font loading and text shaping.
    ///
    /// The text system is shared across all windows to avoid redundant
    /// font loading. Fonts loaded via `App::font()` are available to
    /// all windows in the application.
    ///
    /// Wrapped in `Arc<Mutex<>>` because:
    /// - `Arc`: Multiple windows need shared access
    /// - `Mutex`: Text shaping requires mutable access to internal buffers
    pub text_system: Arc<Mutex<TextSystem>>,

    /// Default font family for all text in the application.
    ///
    /// If set, this is used when text doesn't specify an explicit font family.
    pub default_font_family: Option<String>,

    /// The count of uncaptured errors on [`Self::device`], kept by the
    /// handler [`install_gpu_error_handlers`] put on it.
    ///
    /// Every renderer that draws with the device is given a clone: the
    /// windows' renderers and their devtools screenshotter. A count that
    /// moved since a renderer's last frame makes it drop what it retained
    /// for its boundaries.
    pub gpu_errors: GpuErrorCount,
}

impl GraphicsContext {
    /// Returns the set of GPU features desired for optimal UI rendering.
    ///
    /// These features enhance performance and capabilities for UI rendering
    /// on modern GPUs. All features are optional - the context will work
    /// with whatever subset the hardware supports.
    ///
    /// # Feature Descriptions
    ///
    /// - **IMMEDIATES**: Push constants for small, frequently-updated data
    /// - **SHADER_F16**: 16-bit floats for reduced bandwidth
    /// - **POLYGON_MODE_LINE**: Wireframe mode for debugging layouts
    /// - **CLEAR_TEXTURE**: Efficient texture initialization
    /// - **TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES**: Extended format support
    /// - **SUBGROUP**: SIMD operations in shaders
    /// - **PIPELINE_CACHE**: Persistent shader cache (Vulkan)
    /// - **FLOAT32_FILTERABLE**: Linear filtering for float textures
    /// - **DUAL_SOURCE_BLENDING**: Two-output fragment shaders
    /// - **DEPTH_CLIP_CONTROL**: Control over depth clipping
    /// - **TIMESTAMP_QUERY** (only with the gpu-timing feature): pass-level GPU timing
    fn desired_features() -> Features {
        Features::IMMEDIATES
            | Features::SHADER_F16
            | Features::POLYGON_MODE_LINE
            | Features::CLEAR_TEXTURE
            | Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
            | Features::SUBGROUP
            | Features::PIPELINE_CACHE
            | Features::FLOAT32_FILTERABLE
            | Features::DUAL_SOURCE_BLENDING
            | Features::DEPTH_CLIP_CONTROL
            | Self::timing_features()
    }

    /// GPU timing features requested by the opt-in `gpu-timing` feature.
    ///
    /// Only pass-level `TIMESTAMP_QUERY` is requested.
    /// `TIMESTAMP_QUERY_INSIDE_ENCODERS` stays off: encoder-level timestamp
    /// writes blanked the swap chain on macOS Metal (removed in a972c519).
    #[cfg(feature = "gpu-timing")]
    const fn timing_features() -> Features {
        Features::TIMESTAMP_QUERY
    }

    /// No timing features without `gpu-timing`.
    #[cfg(not(feature = "gpu-timing"))]
    const fn timing_features() -> Features {
        Features::empty()
    }

    /// Creates a new graphics context, initializing the GPU and text system.
    ///
    /// This async function performs initialization:
    /// 1. Creates a wgpu instance for Vulkan/Metal
    /// 2. Selects the best available GPU adapter
    /// 3. Requests a logical device with desired features
    /// 4. Creates the shared text system and loads custom fonts
    /// 5. Logs the selected GPU and enabled features
    ///
    /// # Arguments
    ///
    /// * `fonts` - Custom font data to load (TTF/OTF format)
    /// * `default_font_family` - Default font family for all text
    /// * `shader_registry` - The app's sealed shader registry; the device's
    ///   pipeline set builds one pipeline per registered shader and format
    ///
    /// # Panics
    ///
    /// Panics if:
    /// - No suitable GPU adapter is found
    /// - Device creation fails
    ///
    /// # Performance
    ///
    /// GPU initialization can take 100-500ms depending on the driver.
    /// This should be called once at application startup.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let context = GraphicsContext::new(vec![], None, Arc::new(ShaderRegistry::new())).await;
    /// println!("Using GPU: {}", context.adapter.get_info().name);
    /// ```
    pub async fn new(
        fonts: Vec<Vec<u8>>,
        default_font_family: Option<String>,
        shader_registry: Arc<ShaderRegistry>,
    ) -> Self {
        // Create instance with only Vulkan and Metal backends
        // DX12 and GL are excluded for simplicity and performance
        let mut instance_descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        instance_descriptor.backends = wgpu::Backends::VULKAN | wgpu::Backends::METAL;
        let instance = Instance::new(instance_descriptor);

        // Request a high-performance adapter (discrete GPU preferred)
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                // Native app with no untrusted content: keep the adapter's
                // real limits instead of the anti-fingerprinting buckets.
                apply_limit_buckets: false,
            })
            .await
            .expect("Failed to find a suitable GPU adapter");

        // Request only features that the adapter actually supports
        // This prevents errors on hardware that lacks certain features
        let supported = adapter.features();
        let desired = Self::desired_features();
        let features = supported & desired;

        // Warn about any desired features that aren't available
        let missing = desired - features;
        if !missing.is_empty() {
            warn!(features = %missing, "GPU features unavailable");
        }

        // Create the logical device and command queue
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("kui_device"),
                required_features: features,
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::default(),
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::default(),
            })
            .await
            .expect("Failed to create device");

        let gpu_errors = install_gpu_error_handlers(&device);

        // The pipeline set starts building the guessed surface format now,
        // on its worker, so the builds overlap the font loads below, the
        // event loop's build and the first window's creation.
        let device = Arc::new(device);
        let pipelines = PipelineSet::new(Arc::clone(&device), shader_registry);
        pipelines.prewarm_then(PipelineSet::GUESSED_SURFACE_FORMAT, || {
            StartupTimeline::global().stamp(StartupStage::PipelinesPrewarmed);
        });
        // The devtools screenshotter renders `Rgba8UnormSrgb`.
        #[cfg(feature = "devtools")]
        pipelines.prewarm(wgpu::TextureFormat::Rgba8UnormSrgb);

        // Create shared text system and load custom fonts
        let mut text_system = TextSystem::new();
        for font_data in fonts {
            let count = text_system.load_font(&font_data);
            if count > 0 {}
        }

        crate::metrics::startup::StartupTimeline::global()
            .stamp(crate::metrics::startup::StartupStage::GraphicsReady);
        Self {
            instance,
            adapter,
            device,
            queue: Arc::new(queue),
            pipelines,
            text_system: Arc::new(Mutex::new(text_system)),
            default_font_family,
            gpu_errors,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Make `device` report an uncaptured validation error: a buffer larger
    /// than its `max_buffer_size` limit.
    fn provoke_a_validation_error(device: &wgpu::Device) {
        let _oversized = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui_test_oversized_buffer"),
            size: device.limits().max_buffer_size + 1,
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        });
        let _ = device.poll(wgpu::PollType::Poll);
    }

    /// Audit C-068 pin: wgpu 30's default uncaptured-error handler
    /// panics — under `panic = "abort"` any transient GPU validation
    /// error would kill the process. The installed handler must route
    /// the error into the device's count + log instead.
    #[test]
    fn uncaptured_gpu_errors_are_counted_not_fatal() {
        let Some(fixture) = crate::render::TestGpuFixture::try_new() else {
            return; // no adapter available (CI) — skip
        };
        let errors = install_gpu_error_handlers(&fixture.device);

        provoke_a_validation_error(&fixture.device);

        assert!(
            errors.get() > 0,
            "the installed handler must observe the validation error (and \
             reaching this assert at all proves the default panicking \
             handler was replaced)"
        );
    }

    /// K4b-m: an error on one device moves that device's count and no
    /// other. A renderer drops what it retained only for its own device's
    /// errors.
    #[test]
    fn each_device_counts_its_own_uncaptured_errors() {
        let (Some(first), Some(second)) = (
            crate::render::TestGpuFixture::try_new(),
            crate::render::TestGpuFixture::try_new(),
        ) else {
            return; // no adapter available (CI) — skip
        };
        let first_errors = install_gpu_error_handlers(&first.device);
        let second_errors = install_gpu_error_handlers(&second.device);

        provoke_a_validation_error(&first.device);

        assert!(first_errors.get() > 0, "the first device counts its error");
        assert_eq!(
            second_errors.get(),
            0,
            "an error on the first device is not the second device's"
        );
    }

    /// A context that returned is the startup timeline's `GraphicsReady`
    /// when it is the process's first.
    #[test]
    fn a_new_context_stamps_graphics_ready_on_the_startup_timeline() {
        use crate::metrics::startup::{StartupStage, StartupTimeline};

        if crate::render::TestGpuFixture::try_new().is_none() {
            return; // no adapter available (CI) — skip
        }
        let _context = pollster::block_on(GraphicsContext::new(
            Vec::new(),
            None,
            Arc::new(crate::render::ShaderRegistry::new()),
        ));
        assert!(
            StartupTimeline::global()
                .elapsed(StartupStage::GraphicsReady)
                .is_some()
        );
    }

    /// The context's set builds the guessed surface format (and the
    /// screenshotter's format under `devtools`) without being asked, on its
    /// worker, and stamps `PipelinesPrewarmed`. The test polls with
    /// `is_built`, which queues nothing, so every build it sees was queued
    /// by the context.
    #[test]
    fn the_context_prewarms_the_guessed_surface_format() {
        use std::time::{Duration, Instant};

        use crate::metrics::startup::{StartupStage, StartupTimeline};
        use crate::render::{PipelineDesc, PipelineSet, ShaderRegistry};

        if crate::render::TestGpuFixture::try_new().is_none() {
            return; // no adapter available (CI): skip
        }
        let context = pollster::block_on(GraphicsContext::new(
            Vec::new(),
            None,
            Arc::new(ShaderRegistry::new()),
        ));
        assert!(Arc::ptr_eq(&context.device, context.pipelines.device()));
        let mut formats = vec![PipelineSet::GUESSED_SURFACE_FORMAT];
        if cfg!(feature = "devtools") {
            formats.push(wgpu::TextureFormat::Rgba8UnormSrgb);
        }
        // Estimate: two cold formats on a loaded machine.
        let deadline = Instant::now() + Duration::from_mins(2);
        loop {
            let built = formats.iter().all(|&format| {
                PipelineDesc::engine(format).all(|desc| context.pipelines.is_built(desc))
            });
            if built
                && StartupTimeline::global()
                    .elapsed(StartupStage::PipelinesPrewarmed)
                    .is_some()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the context's prewarm did not finish"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn timestamp_query_is_requested_only_with_gpu_timing() {
        let desired = GraphicsContext::desired_features();
        assert_eq!(
            desired.contains(Features::TIMESTAMP_QUERY),
            cfg!(feature = "gpu-timing")
        );
        assert!(
            !desired.contains(Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
            "encoder-level timestamps blanked the swap chain on Metal (a972c519); pass-level only"
        );
    }
}
