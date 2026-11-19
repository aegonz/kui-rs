//! The device every window of a process draws with: its features and
//! limits, the pipelines, and the upload route.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::kinds::Kinds;
use crate::upload::{UploadRoute, mapped};

/// How to pick the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceOptions {
    /// The adapter's power preference.
    pub power: wgpu::PowerPreference,
    /// Force an upload route; `None` takes the best the device offers.
    pub upload: Option<UploadRoute>,
    /// Act as if no adapter exists (the bench's loud-failure check).
    pub force_no_adapter: bool,
}

impl Default for DeviceOptions {
    fn default() -> Self {
        Self {
            power: wgpu::PowerPreference::HighPerformance,
            upload: None,
            force_no_adapter: false,
        }
    }
}

impl DeviceOptions {
    /// The defaults, with `KUI_RENDER_UPLOAD=queue` forcing the queue-write
    /// route and `KUI_RENDER_FORCE_NO_ADAPTER=1` refusing every adapter.
    pub fn from_env() -> Self {
        Self {
            upload: upload_from_env(std::env::var("KUI_RENDER_UPLOAD").ok().as_deref()),
            force_no_adapter: std::env::var("KUI_RENDER_FORCE_NO_ADAPTER").is_ok_and(|v| v == "1"),
            ..Self::default()
        }
    }
}

/// `KUI_RENDER_UPLOAD`'s value as a forced route: `queue` or `mapped`.
pub fn upload_from_env(value: Option<&str>) -> Option<UploadRoute> {
    match value? {
        "queue" | "queue_write" => Some(UploadRoute::QueueWrite),
        "mapped" => Some(UploadRoute::Mapped),
        _ => None,
    }
}

/// No device could be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoAdapter {
    /// `force_no_adapter` was set.
    Forced,
    /// No adapter was offered.
    NotFound(String),
    /// The adapter refused a device.
    Device(String),
}

impl std::fmt::Display for NoAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forced => f.write_str("NO GPU ADAPTER (forced by KUI_RENDER_FORCE_NO_ADAPTER)"),
            Self::NotFound(why) => write!(f, "NO GPU ADAPTER: {why}"),
            Self::Device(why) => write!(f, "NO GPU ADAPTER: the device was refused: {why}"),
        }
    }
}

impl std::error::Error for NoAdapter {}

/// The sleep between the zero-timeout polls of [`DeviceShared::wait`].
const WAIT_STEP: Duration = Duration::from_micros(50);

/// The device, its queue, the pipelines and the upload route, shared by
/// every window.
///
/// Every submit and poll on the device goes through [`Self::submit`],
/// [`Self::poll`] or [`Self::wait`], which hold one device-wide lock (the
/// maintain lock) across the wgpu call.
///
/// Why: in wgpu-core 30.0.2, `Device::maintain` (run by every poll and
/// every submit) reads the fence value before it takes the queue's
/// life-tracker lock. When another thread's maintain reads a newer fence
/// and triages in between, a zero-timeout wait on an index that thread just
/// retired finds the queue empty while its own fence value is older than
/// the index, and fails a defensive `assert!` (`device/resource.rs:948`):
/// a panic, not an error. Without the lock, two windows on two threads
/// panicked in 7 of 10 runs of `poll_zero_never_loses_device`; with it, 20
/// of 20 passed. This amends the renderer plan's ruling 5, which called the
/// zero-timeout poll free of races and of any lock of ours.
///
/// Cost: with one window the lock is never contended, so a submit or poll
/// pays one uncontended lock and unlock. With several windows on their own
/// threads, a window's poll or submit can wait out another window's submit
/// (the whole `queue.submit`, wgpu's own maintain included) or zero-timeout
/// poll; wgpu's `command_indices` lock already made a poll wait out another
/// window's submit. The lock is never held while blocked: [`Self::wait`]
/// polls with a zero timeout and sleeps between polls without it.
///
/// Callbacks handed to wgpu (`map_async`, the device-lost callback) run
/// inside a poll or a submit, so under this lock: they must not submit or
/// poll, since the lock is not re-entrant. A source gate keeps every
/// `submit` and `poll` call in this file.
pub struct DeviceShared {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    route: UploadRoute,
    timestamp_period: Option<f32>,
    lost: Arc<AtomicBool>,
    maintain: Mutex<()>,
    pub(crate) kinds: Kinds,
}

impl std::fmt::Debug for DeviceShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceShared")
            .field("adapter", &self.info.name)
            .field("backend", &self.info.backend)
            .field("route", &self.route)
            .finish_non_exhaustive()
    }
}

impl DeviceShared {
    /// The device of the system's high-performance adapter (Metal on
    /// macOS).
    pub fn new(options: &DeviceOptions) -> Result<Arc<Self>, NoAdapter> {
        if options.force_no_adapter {
            return Err(NoAdapter::Forced);
        }
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = if cfg!(target_os = "macos") {
            wgpu::Backends::METAL
        } else {
            wgpu::Backends::PRIMARY
        };
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: options.power,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|error| NoAdapter::NotFound(error.to_string()))?;
        Self::from_adapter(&adapter, options)
    }

    /// The device of `adapter`, with `MAPPABLE_PRIMARY_BUFFERS` and
    /// `TIMESTAMP_QUERY` when it offers them and its own limits.
    pub fn from_adapter(
        adapter: &wgpu::Adapter,
        options: &DeviceOptions,
    ) -> Result<Arc<Self>, NoAdapter> {
        if options.force_no_adapter {
            return Err(NoAdapter::Forced);
        }
        let wanted = wgpu::Features::MAPPABLE_PRIMARY_BUFFERS | wgpu::Features::TIMESTAMP_QUERY;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kui render"),
            required_features: adapter.features() & wanted,
            required_limits: adapter.limits(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::default(),
        }))
        .map_err(|error| NoAdapter::Device(error.to_string()))?;
        let lost = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::Release));
        let mappable = device
            .features()
            .contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS)
            && mapped::is_metal(&device);
        let route = match options.upload {
            Some(UploadRoute::QueueWrite) => UploadRoute::QueueWrite,
            _ if mappable => UploadRoute::Mapped,
            _ => UploadRoute::QueueWrite,
        };
        let timestamp_period = device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
            .then(|| queue.get_timestamp_period());
        let kinds = Kinds::new(&device);
        let shared = Self {
            device,
            queue,
            info: adapter.get_info(),
            route,
            timestamp_period,
            lost,
            maintain: Mutex::new(()),
            kinds,
        };
        // Any lazy set-up of the lock happens here, not on a frame.
        drop(shared.maintain());
        Ok(Arc::new(shared))
    }

    fn maintain(&self) -> MutexGuard<'_, ()> {
        self.maintain.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Submit `commands` to the queue, under the device's maintain lock.
    pub fn submit(&self, commands: wgpu::CommandBuffer) -> wgpu::SubmissionIndex {
        let _maintain = self.maintain();
        self.queue.submit(std::iter::once(commands))
    }

    /// `device.poll`, under the device's maintain lock. Keep any timeout
    /// zero: the lock is held for the poll's whole length. Block with
    /// [`Self::wait`].
    pub fn poll(&self, poll: wgpu::PollType) -> Result<wgpu::PollStatus, wgpu::PollError> {
        let _maintain = self.maintain();
        self.device.poll(poll)
    }

    /// Block until submission `index` is done, at most `bound`: zero-timeout
    /// polls with a short sleep between them, so other windows submit and
    /// poll meanwhile. `Err(Timeout)` past the bound.
    pub fn wait(
        &self,
        index: &wgpu::SubmissionIndex,
        bound: Duration,
    ) -> Result<(), wgpu::PollError> {
        let start = Instant::now();
        loop {
            let poll = wgpu::PollType::Wait {
                submission_index: Some(index.clone()),
                timeout: Some(Duration::ZERO),
            };
            match self.poll(poll) {
                Ok(_) => return Ok(()),
                Err(wgpu::PollError::Timeout) if start.elapsed() < bound => {
                    std::thread::sleep(WAIT_STEP)
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// The device. Poll it through [`Self::poll`] or [`Self::wait`].
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// The queue every window submits to. Submit through [`Self::submit`].
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// The adapter's description.
    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.info
    }

    /// The upload route new windows take.
    pub const fn route(&self) -> UploadRoute {
        self.route
    }

    /// Nanoseconds per timestamp tick, when pass timestamps are offered.
    pub const fn timestamp_period(&self) -> Option<f32> {
        self.timestamp_period
    }

    /// Whether the device was lost (or destroyed). Read once per frame.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }
}
