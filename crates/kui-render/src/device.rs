//! The device every window of a process draws with: its features and
//! limits, the pipelines, and the upload route.
//!
//! **The split.** [`DeviceShared`] holds what every window shares: the
//! device and its queue, the adapter's description, the upload route, the
//! bind group layout and the pipelines, the device-lost flag, the maintain
//! lock, and the glyph atlas (the one heap of glyph rasters and its key
//! map, behind its own lock: `atlas`). It is `Send + Sync`, shared by
//! `Arc`. Each [`crate::WindowRenderer`] owns everything it writes: its
//! slabs and their mapped pointers, its store, rows, staging ring,
//! completion check and bind group, and its counters, the lock waits it
//! met included. A window is `Send`, so it can live on its own render
//! thread; it is not `Sync` and is never shared.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use crate::atlas::{self, AtlasStats, GlyphAtlas};
use crate::composite;
use crate::kinds::{self, Kinds};
use crate::upload::{UploadRoute, mapped};

const _: fn() = || {
    fn shared<T: Send + Sync>() {}
    fn owned<T: Send>() {}
    shared::<DeviceShared>();
    owned::<crate::WindowRenderer>();
};

// F-214: fail at compile time if a build silently linked unpatched registry
// `wgpu-core` or a stale `vendor/wgpu-core` revision. Cargo reads
// `[patch.crates-io]` only from the root workspace manifest, so a workspace
// outside KUI's repo must carry `[patch.crates-io]` entries for both
// `vendor/wgpu-core` and `vendor/cosmic-text` pinned to the same KUI revision
// until upstream releases ship F-249's accessors / PR 11101 and cosmic-text#556 (see
// `docs/v2/outside-workspace.md`). Checked here so non-Metal targets and
// builds with `kui-host/wgpu-frame-end` disabled are guarded unconditionally.
const _: () = assert!(wgpu::wgc::KUI_WGPU_CORE_PATCH == 5);

/// How long one window waited for a lock the device's windows share: the
/// maintain lock, or the glyph atlas's ([`crate::GlyphStats::lock`]).
///
/// A submit, poll or surface configure takes the maintain lock with
/// `try_lock` (every take of the atlas's is so): when it is free that is
/// the lock's own one atomic operation and nothing is timed. Only a call
/// that finds the lock held reads the clock, twice, around its wait. So
/// with one window the accounting costs nothing, and the maintain lock's
/// numbers are what the renderer plan calls `poll_blocked_us`: each
/// window's waits for another window's submit, poll or configure.
///
/// A window's first-use waits ([`crate::GlyphStats::wait_times`], `metrics`
/// only) have the same shape, and are timed whether or not they block.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LockWaits {
    /// Times the lock was taken: the maintain lock once per submit, per
    /// poll and per configure (a bounded wait polls, and so takes it, once
    /// per step); the atlas's as [`crate::GlyphStats::lock`] counts it.
    pub taken: u64,
    /// Of those, the ones that found it held and waited.
    pub waited: u64,
    /// Nanoseconds waited, in all.
    pub wait_ns: u64,
    /// The longest wait, in nanoseconds.
    pub max_ns: u64,
    /// The waits by length: bucket 0 holds those under 1 µs, bucket `b`
    /// those from 2^(b-1) to 2^b µs, and the last one everything longer.
    pub buckets: [u64; LockWaits::BUCKETS],
}

/// Take `lock`, counting the take in `waits`: a free lock costs its one
/// `try_lock`; only a held one reads the clock, around the wait. A
/// poisoned lock is taken as it is (no lock holder here panics while its
/// data is half written).
pub(crate) fn lock_counted<'a, T>(lock: &'a Mutex<T>, waits: &mut LockWaits) -> MutexGuard<'a, T> {
    waits.taken += 1;
    match lock.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let start = Instant::now();
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            waits.record(start.elapsed());
            guard
        }
    }
}

impl LockWaits {
    /// How many length buckets there are.
    pub const BUCKETS: usize = 16;

    pub(crate) fn record(&mut self, wait: Duration) {
        let ns = u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX);
        self.waited += 1;
        self.wait_ns = self.wait_ns.saturating_add(ns);
        self.max_ns = self.max_ns.max(ns);
        let us = ns / 1000;
        let bucket = if us == 0 {
            0
        } else {
            (64 - us.leading_zeros() as usize).min(Self::BUCKETS - 1)
        };
        self.buckets[bucket] += 1;
    }

    /// The counts since `earlier`, a reading of the same window. `max_ns`
    /// stays the longest wait of the window's whole life.
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Self {
        let mut buckets = [0; Self::BUCKETS];
        for (out, (now, then)) in buckets
            .iter_mut()
            .zip(self.buckets.iter().zip(&earlier.buckets))
        {
            *out = now - then;
        }
        Self {
            taken: self.taken - earlier.taken,
            waited: self.waited - earlier.waited,
            wait_ns: self.wait_ns - earlier.wait_ns,
            max_ns: self.max_ns,
            buckets,
        }
    }

    /// An upper bound on the 99th percentile wait over every take of the
    /// lock, those that did not wait counting as 0, in microseconds: the
    /// top of the bucket it falls in (`u64::MAX` for the last bucket).
    pub fn p99_upper_us(&self) -> u64 {
        let target = self.taken.saturating_mul(99).div_ceil(100);
        let mut seen = self.taken - self.waited;
        if target <= seen {
            return 0;
        }
        for (bucket, count) in self.buckets.iter().enumerate() {
            seen += count;
            if seen >= target {
                return if bucket == Self::BUCKETS - 1 {
                    u64::MAX
                } else {
                    1 << bucket
                };
            }
        }
        u64::MAX
    }
}

/// How to pick the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceOptions {
    /// The adapter's power preference.
    pub power: wgpu::PowerPreference,
    /// Force an upload route; `None` takes the best the device offers.
    pub upload: Option<UploadRoute>,
    /// Act as if no adapter exists (the bench's loud-failure check).
    pub force_no_adapter: bool,
    /// The glyph heap's bytes, made whole with the device
    /// ([`crate::DEFAULT_GLYPH_HEAP_BYTES`] by default): rounded down to
    /// 16-byte units, at most the device's largest storage binding.
    pub glyph_heap_bytes: u64,
    /// The RGBA budget: the heap bytes RGBA rasters (colour glyphs) hold
    /// before evictions take them ahead of coverage rasters; `None` is a
    /// quarter of the heap. It orders evictions only: an RGBA raster takes
    /// free heap space whatever the budget says.
    pub rgba_budget_bytes: Option<u64>,
    /// Test builds only (`testing`): the full quad pipelines add a fixed
    /// 0.25 of red at each pixel they run a fragment for, in place of the
    /// quad's colour, so a frame counts each pixel's fragments: tests read
    /// which pixels a quad's strip reaches (the inset strip's hole).
    #[cfg(feature = "testing")]
    pub quad_cover: bool,
    /// kui-render's own tests only (`series-cover`): the series pipelines
    /// add the same 0.25 of red at each pixel they run a fragment for, in
    /// place of the ink, so a frame counts the pixels a series' strip
    /// reaches (how tightly it hugs the ink).
    #[cfg(feature = "series-cover")]
    pub series_cover: bool,
}

impl Default for DeviceOptions {
    fn default() -> Self {
        Self {
            power: wgpu::PowerPreference::HighPerformance,
            upload: None,
            force_no_adapter: false,
            glyph_heap_bytes: atlas::DEFAULT_HEAP_BYTES,
            rgba_budget_bytes: None,
            #[cfg(feature = "testing")]
            quad_cover: false,
            #[cfg(feature = "series-cover")]
            series_cover: false,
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
    /// The adapter lacks what the renderer cannot do without: storage
    /// buffers in vertex shaders, or enough of them in one stage.
    Unsupported {
        /// The adapter's name.
        adapter: String,
        /// What it lacks.
        why: String,
    },
}

impl std::fmt::Display for NoAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forced => f.write_str("NO GPU ADAPTER (forced by KUI_RENDER_FORCE_NO_ADAPTER)"),
            Self::NotFound(why) => write!(f, "NO GPU ADAPTER: {why}"),
            Self::Device(why) => write!(f, "NO GPU ADAPTER: the device was refused: {why}"),
            Self::Unsupported { adapter, why } => {
                write!(
                    f,
                    "NO GPU ADAPTER: {adapter} cannot run the renderer: {why}"
                )
            }
        }
    }
}

impl std::error::Error for NoAdapter {}

/// The sleep between the zero-timeout polls of [`DeviceShared::wait`].
const WAIT_STEP: Duration = Duration::from_micros(50);

/// What the maintain lock guards: the device's newest submissions (`Recent`),
/// used both for device-wide glyph-atlas retirement fencing and (with
/// `readback-diagnostics`) for diagnosing stalled readbacks.
type Maintained = Recent;

/// How many of its newest submissions the device keeps ([`Recent`]).
pub(crate) const RECENT: usize = 64;

/// Lock-free view of the device's monotonic submission and completion epochs,
/// shared between [`DeviceShared`] (writer, strictly under its maintain lock)
/// and [`GlyphAtlas`] (reader, under the atlas lock).
///
/// Submissions are numbered starting at `1` in [`DeviceShared::submit_counted`]
/// order; `0` means no submission has been issued/completed yet.
#[derive(Debug, Default)]
pub(crate) struct SubmissionEpochs {
    submitted: AtomicU64,
    completed: AtomicU64,
}

impl SubmissionEpochs {
    #[inline]
    pub(crate) fn submitted(&self) -> u64 {
        self.submitted.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn completed(&self) -> u64 {
        self.completed.load(Ordering::Acquire)
    }

    #[inline]
    fn note_submitted(&self, epoch: u64) {
        self.submitted.store(epoch, Ordering::Release);
    }

    #[inline]
    fn note_completed(&self, epoch: u64) {
        self.completed.store(epoch, Ordering::Release);
    }
}

/// The device's newest submissions, kept under the maintain lock so that
/// glyph-atlas eviction never overwrites blocks still read by an in-flight GPU
/// submission (`F-415`) and (with `readback-diagnostics`) a readback past its
/// bound can tell whether the GPU still finishes work
/// ([`DeviceShared::finished`], F-503). Submission `n` (counted from 1, in
/// the order of [`DeviceShared::submit`]'s calls) sits in slot
/// `(n - 1) % RECENT`.
struct Recent {
    submitted: u64,
    completed: u64,
    ring: [Option<wgpu::SubmissionIndex>; RECENT],
}

impl Default for Recent {
    fn default() -> Self {
        Self {
            submitted: 0,
            completed: 0,
            ring: [const { None }; RECENT],
        }
    }
}

impl Recent {
    /// Keep `index`, the next submission's, and return its monotonic epoch
    /// (counted from 1).
    fn note(&mut self, index: &wgpu::SubmissionIndex) -> u64 {
        self.ring[(self.submitted % RECENT as u64) as usize] = Some(index.clone());
        self.submitted += 1;
        self.submitted
    }
}

/// The device's submissions at one moment ([`DeviceShared::finished`]).
#[cfg(any(test, feature = "readback-diagnostics"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Finished {
    /// Submissions through [`DeviceShared::submit`] so far.
    pub submitted: u64,
    /// The number of the newest of them the GPU had finished, among the
    /// last [`RECENT`]; `None` when it had finished none of those.
    pub newest: Option<u64>,
}

/// The number of the newest submission `ring` holds that `done` says the
/// GPU has finished, of `submitted` so far (slots as in [`Recent`]); `None`
/// when it finished none of those `ring` holds. A wgpu submission is done
/// once the device's fence value reaches it, so submissions finish in
/// order, and the scan from the newest stops at the first that is done.
#[cfg(any(test, feature = "readback-diagnostics"))]
fn newest_finished<T>(
    submitted: u64,
    ring: &[Option<T>],
    mut done: impl FnMut(&T) -> bool,
) -> Option<u64> {
    let slots = ring.len() as u64;
    let held = submitted.min(slots);
    (submitted - held + 1..=submitted).rev().find(|&n| {
        ring[((n - 1) % slots) as usize]
            .as_ref()
            .is_some_and(&mut done)
    })
}

/// The device, its queue, the pipelines and the upload route, shared by
/// every window.
///
/// Every submit and poll on the device goes through [`Self::submit`],
/// [`Self::poll`] or [`Self::wait`], which hold one device-wide lock (the
/// maintain lock) across the wgpu call. So does every surface configure
/// ([`Self::configure`]): a configure waits for the device to go idle, a
/// poll of its own.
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
/// zero-timeout poll free of races and of any lock of ours. wgpu-core 31
/// carries upstream's fix (gfx-rs/wgpu PR 9958), so the race is gone there;
/// the lock stays because it also keeps this ring and the epochs in step
/// with the queue, and taking it out is a separate, measured change.
///
/// Cost: with one window the lock is never contended, so a submit or poll
/// pays one uncontended `try_lock` and unlock. With several windows on their own
/// threads, a window's poll or submit can wait out another window's submit
/// (the whole `queue.submit`, wgpu's own maintain included) or zero-timeout
/// poll; wgpu's `command_indices` lock already made a poll wait out another
/// window's submit. Each window counts its own waits ([`LockWaits`]). A
/// submit or poll never holds the lock while blocked: [`Self::wait`] polls
/// with a zero timeout and sleeps between polls without it.
///
/// The lock also keeps the device's newest submissions (`Recent`): a submit
/// stores its index in a fixed ring slot and publishes its monotonic epoch
/// while it holds the lock (no extra lock or allocation), and a poll that sees
/// [`wgpu::PollStatus::QueueEmpty`] advances the completed epoch. Off the
/// frame path, the glyph atlas reads those epochs (and polls non-blockingly
/// only when its heap needs space) so eviction never overwrites a glyph block
/// still read by an in-flight GPU submission (`F-415`); with
/// `readback-diagnostics`, a readback past its bound also reads the ring
/// (`Self::finished`).
///
/// A configure holds the lock until the GPU has drained: with several
/// windows, another window's submit or poll waits that long, and counts the
/// wait in its own [`LockWaits`]. Configures are rare (a window's opening,
/// a resize, a display move, a rest's drop and rise, full screen).
///
/// A present submits nothing as long as the frame's own submitted commands
/// wrote the drawable; one that did not makes wgpu-core submit the
/// drawable's move to the present state itself, outside this lock (kui-host's
/// `WindowSurface::present` says so).
///
/// Callbacks handed to wgpu (`map_async`, the device-lost callback) run
/// inside a poll, a submit or a configure, so under this lock: they must
/// not submit, poll or configure, since the lock is not re-entrant. A
/// source gate keeps every `submit`, `poll` and `configure` call of this
/// crate in this file; another keeps kui-host's surface and the windows of
/// kui-app and first light on the lock (kui-render-bench's
/// `tests/configure_race.rs`).
pub struct DeviceShared {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    route: UploadRoute,
    timestamp_period: Option<f32>,
    max_texture_dimension_2d: u32,
    pub(crate) lost: Arc<AtomicBool>,
    epochs: Arc<SubmissionEpochs>,
    maintain: Mutex<Maintained>,
    pub(crate) kinds: Kinds,
    pub(crate) composite: composite::Pipelines,
    pub(crate) atlas: GlyphAtlas,
}

impl std::fmt::Debug for DeviceShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceShared")
            .field("adapter", &self.info.name)
            .field("backend", &self.info.backend)
            .field("device_type", &self.info.device_type)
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
    ///
    /// An adapter without storage buffers in vertex shaders, or with fewer
    /// per stage than the window's bind groups bind, is refused with
    /// [`NoAdapter::Unsupported`] before a device is asked for: the
    /// renderer has no path without them.
    pub fn from_adapter(
        adapter: &wgpu::Adapter,
        options: &DeviceOptions,
    ) -> Result<Arc<Self>, NoAdapter> {
        if options.force_no_adapter {
            return Err(NoAdapter::Forced);
        }
        if let Some(why) = kinds::unmet_requirement(
            adapter.get_downlevel_capabilities().flags,
            &adapter.limits(),
        ) {
            return Err(NoAdapter::Unsupported {
                adapter: adapter.get_info().name,
                why,
            });
        }
        let wanted = wgpu::Features::MAPPABLE_PRIMARY_BUFFERS | wgpu::Features::TIMESTAMP_QUERY;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kui render"),
            required_features: adapter.features() & wanted,
            required_limits: adapter.limits(),
            // wgpu 31: the queue's own descriptor; unlabelled, as in 30.
            default_queue: wgpu::QueueDescriptor::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::default(),
        }))
        .map_err(|error| NoAdapter::Device(error.to_string()))?;
        let lost = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::Release));
        // The rule is to route by memory model, not by backend name: mapped
        // slabs suit unified memory. Keying on Metal gives the same answer on
        // Apple silicon, but a discrete Metal GPU takes the mapped route too
        // and reads its slabs from shared memory over the bus. That changes
        // only once a discrete GPU can be measured; the adapter's device
        // type is logged beside the route at start-up so one can be seen.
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
        let max_texture_dimension_2d = device.limits().max_texture_dimension_2d.max(1);
        // Every render pipeline is made here, at device setup (the crate
        // docs' rule): wgpu-hal 31 compiles each Metal one twice.
        #[cfg(all(feature = "testing", not(feature = "series-cover")))]
        let kinds = Kinds::new(&device, options.quad_cover);
        #[cfg(feature = "series-cover")]
        let kinds = Kinds::new(&device, options.quad_cover, options.series_cover);
        #[cfg(not(feature = "testing"))]
        let kinds = Kinds::new(&device, false);
        let composite = composite::Pipelines::new(&device);
        let epochs = Arc::new(SubmissionEpochs::default());
        let atlas = GlyphAtlas::new(
            &device,
            route,
            options.glyph_heap_bytes,
            options.rgba_budget_bytes,
            Arc::clone(&epochs),
        );
        let shared = Self {
            device,
            queue,
            info: adapter.get_info(),
            route,
            timestamp_period,
            max_texture_dimension_2d,
            lost,
            epochs,
            maintain: Mutex::new(Recent::default()),
            kinds,
            composite,
            atlas,
        };
        // Any lazy set-up of the lock happens here, not on a frame.
        drop(shared.maintain(&mut LockWaits::default()));
        Ok(Arc::new(shared))
    }

    fn maintain(&self, waits: &mut LockWaits) -> MutexGuard<'_, Maintained> {
        lock_counted(&self.maintain, waits)
    }

    /// Submit `commands` to the queue, under the device's maintain lock.
    /// One command buffer a submit: the present's skipped submit in KUI's
    /// wgpu-core patch (`vendor/wgpu-core/KUI-PATCH.md`, change 3) relies on
    /// no later command buffer of a submit drawing its drawable.
    ///
    /// `None` when nothing was submitted: wgpu 31's `Queue::submit` returns
    /// no index when the submission failed before it reached the GPU. KUI
    /// installs no uncaptured-error handler and no error scope around a
    /// submit, so a validation or out-of-memory error panics inside wgpu
    /// (its default handler) and never returns here; what does return
    /// `None` is a lost or destroyed device. wgpu reports that only through
    /// the device-lost callback, which a destroyed device runs only at a
    /// later poll, so a `None` sets [`Self::is_lost`]'s flag here too, and
    /// every reader agrees from this submit on. Nothing will complete for
    /// it, so there is nothing to wait for.
    pub fn submit(&self, commands: wgpu::CommandBuffer) -> Option<wgpu::SubmissionIndex> {
        self.submit_counted(commands, &mut LockWaits::default())
    }

    /// As [`Self::submit`], counting a wait for the lock in `waits`, keeping
    /// the submission in the device's ring (`Recent`), and advancing the
    /// device-wide submitted submission epoch. A submit that returns `None`
    /// is not kept and advances no epoch: the GPU reads nothing for it, so
    /// the glyph atlas's in-flight tags stay at the last real submission.
    pub fn submit_counted(
        &self,
        commands: wgpu::CommandBuffer,
        waits: &mut LockWaits,
    ) -> Option<wgpu::SubmissionIndex> {
        let mut recent = self.maintain(waits);
        let Some(index) = self.queue.submit(std::iter::once(commands)) else {
            // The device is lost or destroyed ([`Self::submit`]).
            self.lost.store(true, Ordering::Release);
            return None;
        };
        let epoch = recent.note(&index);
        self.epochs.note_submitted(epoch);
        Some(index)
    }

    /// `device.poll`, under the device's maintain lock. Keep any timeout
    /// zero: the lock is held for the poll's whole length. Block with
    /// [`Self::wait`].
    pub fn poll(&self, poll: wgpu::PollType) -> Result<wgpu::PollStatus, wgpu::PollError> {
        self.poll_counted(poll, &mut LockWaits::default())
    }

    /// As [`Self::poll`], counting a wait for the lock in `waits`.
    pub fn poll_counted(
        &self,
        poll: wgpu::PollType,
        waits: &mut LockWaits,
    ) -> Result<wgpu::PollStatus, wgpu::PollError> {
        let mut recent = self.maintain(waits);
        let status = self.device.poll(poll);
        if matches!(status, Ok(wgpu::PollStatus::QueueEmpty)) && recent.submitted > recent.completed
        {
            recent.completed = recent.submitted;
            self.epochs.note_completed(recent.completed);
        }
        status
    }

    /// Advance the device-wide completed submission epoch via zero-timeout
    /// polls under the maintain lock and return the new completed epoch.
    ///
    /// Called off the frame path (on the raster worker or `fill_glyph`) only
    /// when the glyph heap needs to reclaim in-flight blocks.
    pub(crate) fn poll_completed_epoch(&self) -> u64 {
        let mut recent = self.maintain(&mut LockWaits::default());
        let submitted = recent.submitted;
        if recent.completed >= submitted {
            return recent.completed;
        }
        // Fast check: try the newest submission first. When the queue has
        // drained (the common case), one zero-timeout poll retires every
        // epoch through `submitted`.
        let newest_slot = ((submitted - 1) % RECENT as u64) as usize;
        if let Some(index) = recent.ring[newest_slot].clone() {
            match self.device.poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: Some(Duration::ZERO),
            }) {
                Ok(_) => {
                    recent.completed = submitted;
                    self.epochs.note_completed(submitted);
                    return submitted;
                }
                Err(wgpu::PollError::Timeout) => {}
                Err(_) => return recent.completed,
            }
        }
        // The newest submission is still in flight; binary-search the older
        // slots held in `ring` above `recent.completed` so earlier retired
        // frames can still be reclaimed without head-of-line delay.
        let oldest_held = submitted.saturating_sub(RECENT as u64) + 1;
        let mut lo = (recent.completed + 1).max(oldest_held);
        let mut hi = submitted.saturating_sub(1);
        let mut best = recent.completed;
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let slot = ((mid - 1) % RECENT as u64) as usize;
            let done = recent.ring[slot].clone().is_some_and(|index| {
                self.device
                    .poll(wgpu::PollType::Wait {
                        submission_index: Some(index),
                        timeout: Some(Duration::ZERO),
                    })
                    .is_ok()
            });
            if done {
                best = mid;
                lo = mid + 1;
            } else if mid == 0 {
                break;
            } else {
                hi = mid - 1;
            }
        }
        if best > recent.completed {
            recent.completed = best;
            self.epochs.note_completed(best);
        }
        recent.completed
    }

    /// Configure `surface` with `config` on the device, under the device's
    /// maintain lock, so no window submits or polls until it returns. A
    /// reconfigure waits for the work already submitted; wgpu-core 30.0.2
    /// failed it (`GpuWaitTimeout`, a wgpu error, which panics unless the
    /// device has an error handler) when another thread submitted while it
    /// waited. wgpu-core 31 waits with no timeout and holds the queue's
    /// submit lock across the swapchain's remaking (`Surface::configure`),
    /// so that failure is gone; the lock keeps the configure in step with
    /// this device's ring.
    pub fn configure(&self, surface: &wgpu::Surface<'_>, config: &wgpu::SurfaceConfiguration) {
        self.configure_counted(surface, config, &mut LockWaits::default());
    }

    /// As [`Self::configure`], counting a wait for the lock in `waits`.
    pub fn configure_counted(
        &self,
        surface: &wgpu::Surface<'_>,
        config: &wgpu::SurfaceConfiguration,
        waits: &mut LockWaits,
    ) {
        let _maintain = self.maintain(waits);
        surface.configure(&self.device, config);
    }

    /// Block until submission `index` is done, at most `bound`: zero-timeout
    /// polls with a short sleep between them, so other windows submit and
    /// poll meanwhile. `Err(Timeout)` past the bound.
    pub fn wait(
        &self,
        index: &wgpu::SubmissionIndex,
        bound: Duration,
    ) -> Result<(), wgpu::PollError> {
        self.wait_counted(index, bound, &mut LockWaits::default())
    }

    /// As [`Self::wait`], counting waits for the lock in `waits`.
    pub fn wait_counted(
        &self,
        index: &wgpu::SubmissionIndex,
        bound: Duration,
        waits: &mut LockWaits,
    ) -> Result<(), wgpu::PollError> {
        let start = Instant::now();
        loop {
            let poll = wgpu::PollType::Wait {
                submission_index: Some(index.clone()),
                timeout: Some(Duration::ZERO),
            };
            match self.poll_counted(poll, waits) {
                Ok(_) => return Ok(()),
                Err(wgpu::PollError::Timeout) if start.elapsed() < bound => {
                    std::thread::sleep(WAIT_STEP)
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// The device's submissions so far ([`Finished`]): how many went
    /// through [`Self::submit`], and the newest of the last [`RECENT`] the
    /// GPU has finished. Each check is a zero-timeout poll, under the
    /// maintain lock: for a readback past its bound, never a frame.
    #[cfg(any(test, feature = "readback-diagnostics"))]
    pub(crate) fn finished(&self) -> Finished {
        let (submitted, ring) = {
            let recent = self.maintain(&mut LockWaits::default());
            (recent.submitted, recent.ring.clone())
        };
        let newest = newest_finished(submitted, &ring, |index| {
            self.poll(wgpu::PollType::Wait {
                submission_index: Some(index.clone()),
                timeout: Some(Duration::ZERO),
            })
            .is_ok()
        });
        Finished { submitted, newest }
    }

    /// The device. Poll it through [`Self::poll`] or [`Self::wait`], and
    /// configure a surface on it through [`Self::configure`].
    ///
    /// Not supported: an uncaptured-error handler
    /// (`wgpu::Device::on_uncaptured_error`) or an error scope around KUI's
    /// submits. KUI reads a submit that returns no index as a lost device
    /// ([`Self::submit`]); with a handler, a validation error on a healthy
    /// device returns none too, and every window on the device would then
    /// draw nothing and report the device lost.
    ///
    /// A host that writes through the device's queue (`queue.write_buffer`
    /// or `queue.write_texture`) adds work to the next submit: on wgpu 31 a
    /// submit that follows a queue write commits one more Metal command
    /// buffer, which holds the writes' barriers.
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

    /// Maximum 2D texture dimension supported by the device (at least `1`),
    /// cached once at device creation so per-frame extent checks avoid
    /// `wgpu::Device::limits()`'s registry read lock and `Arc` clone (`F-409`).
    #[inline]
    pub const fn max_texture_dimension_2d(&self) -> u32 {
        self.max_texture_dimension_2d
    }

    /// Whether the device was lost (or destroyed). Read once per frame.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// The glyph atlas's counters and gauges: what its heap holds, and the
    /// rasters it could not place. Takes the atlas lock: read it off the
    /// frame path.
    pub fn glyph_atlas_stats(&self) -> AtlasStats {
        self.atlas.stats()
    }

    /// Put `raster`, the texels of the glyph `key` names (coverage or
    /// RGBA, as its format says), in the glyph heap, from any thread: a
    /// test's and the bench's stand-in for the raster worker, written as
    /// the worker writes (with no texel border added). A key that is
    /// resident or unplaced already is not written again (`Ok`, or the
    /// entry's error); a queued key (a window's first use, or prewarm) is
    /// the one written; a second thread filling the same key waits for the
    /// first. On a lost device nothing is written
    /// ([`atlas::GlyphUnplaced::Lost`]). When this returns `Ok` the raster
    /// is resident: a slot assigned to `key` from then on shows it, and a
    /// slot that waited for it lands at its window's next apply (the
    /// window's waker is called first, when it registered).
    #[cfg(feature = "testing")]
    pub fn fill_glyph(
        &self,
        key: kui_records::GlyphKeyBits,
        raster: &atlas::GlyphRaster<'_>,
    ) -> Result<(), atlas::GlyphUnplaced> {
        let placed = self.atlas.fill(self, key, raster);
        self.atlas.wake_owed(&mut Vec::new());
        placed
    }

    /// How many of the device's windows are inside their first-use wait
    /// for the raster worker, now. Takes the atlas lock: for tests.
    #[cfg(feature = "testing")]
    pub fn glyph_windows_waiting(&self) -> usize {
        self.atlas.windows_waiting()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_finished_submission_is_found_from_the_newest() {
        // Submissions 1 to 6 in a ring of four: its slots hold 5, 6, 3, 4.
        let ring = [Some(5), Some(6), Some(3), Some(4)];
        assert_eq!(newest_finished(6, &ring, |&n| n <= 4), Some(4));
        assert_eq!(newest_finished(6, &ring, |&n| n <= 6), Some(6));
        assert_eq!(
            newest_finished(6, &ring, |_| false),
            None,
            "none of the four it holds"
        );
        // Two submissions so far: the ring's last two slots are empty.
        assert_eq!(
            newest_finished(2, &[Some(1), Some(2), None, None], |_| true),
            Some(2)
        );
        assert_eq!(newest_finished(0, &[None::<u64>; 4], |_| true), None);
    }

    #[test]
    fn the_device_numbers_its_submissions_and_sees_them_finish() {
        let shared =
            DeviceShared::new(&DeviceOptions::default()).expect("test requires a Metal adapter");
        let before = shared.finished().submitted;
        // More than the ring holds, so its slots wrap.
        let count = RECENT as u64 + 6;
        let mut last = None;
        for _ in 0..count {
            let encoder = shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            last = shared.submit(encoder.finish());
            assert!(last.is_some(), "a live device submits");
        }
        shared
            .wait(&last.expect("a submission"), Duration::from_secs(10))
            .expect("the submissions finish");
        assert_eq!(
            shared.finished(),
            Finished {
                submitted: before + count,
                newest: Some(before + count),
            }
        );
    }
}
