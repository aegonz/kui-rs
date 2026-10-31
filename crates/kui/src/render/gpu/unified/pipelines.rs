//! The per-device pipeline set.
//!
//! A [`PipelineSet`] owns every render pipeline on one device: one per
//! [`PipelineDesc`] (kind, variant, target format), each built once, from
//! shader modules built once per device, against layouts built once per
//! device. Renderers clone what they draw with out of the set (a wgpu handle
//! clone is an `Arc` clone), so their draw path is unchanged. ADR-047 rule 5
//! asks for no compile on a frame path; the set is where builds happen
//! instead, off it.
//!
//! [`PipelineKind`] is open (`#[non_exhaustive]`): a new kind, such as a
//! per-kind instance pipeline (`docs/v2/core-v2/design.md` §4), joins the
//! set without a change to its API.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

use rustc_hash::FxHashMap;
use wgpu::{Device, RenderPipeline, ShaderModule, TextureFormat};

use super::init::{self, layouts::SharedLayouts};
use super::pipeline_variant::PipelineVariant;
use crate::render::{ShaderFlavor, ShaderId, ShaderRegistry};

/// What a render pipeline draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PipelineKind {
    /// Tessellated geometry, glyphs and images (the unified pipeline).
    Unified,
    /// Analytic rounded rectangles.
    RoundedRect,
    /// Anti-aliased lines.
    LineAA,
    /// Anti-aliased paths.
    PathAA,
    /// Static graphics and promoted-boundary snapshots, as textured quads.
    StaticGraphic,
    /// The Gaussian blur pass into a scratch texture.
    Blur,
    /// The blurred scratch composited back over the frame.
    BlurComposite,
    /// A registered user shader.
    User(ShaderId),
}

/// One render pipeline: what it draws, its blend and depth variant, and the
/// format it renders to. Equal descriptors are one pipeline in a set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PipelineDesc {
    kind: PipelineKind,
    variant: PipelineVariant,
    format: TextureFormat,
}

/// The engine's pipelines per format, variant-major so the translucent ones,
/// which every frame draws, are queued first: five geometry kinds in three
/// variants, the blur pass in one and its composite in two (18, computed).
const ENGINE: [(PipelineKind, PipelineVariant); 18] = [
    (PipelineKind::Unified, PipelineVariant::Translucent),
    (PipelineKind::RoundedRect, PipelineVariant::Translucent),
    (PipelineKind::LineAA, PipelineVariant::Translucent),
    (PipelineKind::PathAA, PipelineVariant::Translucent),
    (PipelineKind::StaticGraphic, PipelineVariant::Translucent),
    (PipelineKind::Blur, PipelineVariant::Translucent),
    (PipelineKind::BlurComposite, PipelineVariant::Translucent),
    (PipelineKind::Unified, PipelineVariant::Opaque),
    (PipelineKind::RoundedRect, PipelineVariant::Opaque),
    (PipelineKind::LineAA, PipelineVariant::Opaque),
    (PipelineKind::PathAA, PipelineVariant::Opaque),
    (PipelineKind::StaticGraphic, PipelineVariant::Opaque),
    (PipelineKind::Unified, PipelineVariant::DepthNoop),
    (PipelineKind::RoundedRect, PipelineVariant::DepthNoop),
    (PipelineKind::LineAA, PipelineVariant::DepthNoop),
    (PipelineKind::PathAA, PipelineVariant::DepthNoop),
    (PipelineKind::StaticGraphic, PipelineVariant::DepthNoop),
    (PipelineKind::BlurComposite, PipelineVariant::DepthNoop),
];

impl PipelineDesc {
    /// The pipeline of `kind` in `variant` for `format`, or `None` when the
    /// engine has no such pipeline: the blur pass has only `Translucent`
    /// (it declares no depth state), and the blur composite and user shaders
    /// have no `Opaque` variant.
    #[must_use]
    pub fn new(
        kind: PipelineKind,
        variant: PipelineVariant,
        format: TextureFormat,
    ) -> Option<Self> {
        let exists = match kind {
            PipelineKind::Blur => variant == PipelineVariant::Translucent,
            PipelineKind::BlurComposite | PipelineKind::User(_) => {
                variant != PipelineVariant::Opaque
            }
            PipelineKind::Unified
            | PipelineKind::RoundedRect
            | PipelineKind::LineAA
            | PipelineKind::PathAA
            | PipelineKind::StaticGraphic => true,
        };
        exists.then_some(Self {
            kind,
            variant,
            format,
        })
    }

    /// A user shader's pipeline for `format`. A paint shader depth-tests
    /// like translucent geometry; an effect composite carries a placeholder
    /// depth and does not (audit E3).
    #[must_use]
    pub const fn user(shader: ShaderId, flavor: ShaderFlavor, format: TextureFormat) -> Self {
        Self {
            kind: PipelineKind::User(shader),
            variant: init::depth_variant_for_flavor(flavor),
            format,
        }
    }

    /// The engine's 18 pipelines for `format` (computed), translucent first.
    pub fn engine(format: TextureFormat) -> impl Iterator<Item = Self> {
        ENGINE.into_iter().map(move |(kind, variant)| Self {
            kind,
            variant,
            format,
        })
    }

    /// What the pipeline draws.
    #[must_use]
    pub const fn kind(self) -> PipelineKind {
        self.kind
    }

    /// Its blend and depth variant.
    #[must_use]
    pub const fn variant(self) -> PipelineVariant {
        self.variant
    }

    /// The texture format it renders to.
    #[must_use]
    pub const fn format(self) -> TextureFormat {
        self.format
    }
}

/// The six engine shader modules. The blur pass and its composite share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EngineModule {
    Unified,
    RoundedRect,
    LineAA,
    PathAA,
    StaticGraphic,
    Blur,
}

impl EngineModule {
    pub(super) const COUNT: usize = 6;

    /// The engine module `kind` is built from; `None` for a user shader.
    pub(super) const fn of(kind: PipelineKind) -> Option<Self> {
        match kind {
            PipelineKind::Unified => Some(Self::Unified),
            PipelineKind::RoundedRect => Some(Self::RoundedRect),
            PipelineKind::LineAA => Some(Self::LineAA),
            PipelineKind::PathAA => Some(Self::PathAA),
            PipelineKind::StaticGraphic => Some(Self::StaticGraphic),
            PipelineKind::Blur | PipelineKind::BlurComposite => Some(Self::Blur),
            PipelineKind::User(_) => None,
        }
    }
}

/// A pipeline the set has built, or word that it has not yet.
#[derive(Clone, Debug)]
pub enum PipelineReady {
    /// Built.
    Ready(RenderPipeline),
    /// Queued for the worker, or being built.
    Pending,
}

/// Asks one window for a Paint-lane frame. A renderer that skipped a
/// primitive because its pipeline was not built registers its handle on that
/// descriptor's slot; the set calls it, on the thread that built the
/// pipeline, when the build lands. Clones share the request.
#[derive(Clone)]
pub(crate) struct Repaint(Arc<dyn Fn() + Send + Sync>);

impl Repaint {
    /// A handle that runs `request` each time a frame is asked for.
    pub(crate) fn new(request: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(request))
    }

    /// Ask for the frame.
    pub(crate) fn request(&self) {
        (self.0)();
    }

    /// Whether both handles are clones of one.
    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Repaint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Repaint")
    }
}

/// The most threads one batch builds on (an estimate).
const MAX_BUILD_THREADS: usize = 7;

/// One fewer than the machine's cores, from 1 to [`MAX_BUILD_THREADS`].
fn default_build_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |cores| cores.get().saturating_sub(1))
        .clamp(1, MAX_BUILD_THREADS)
}

/// Work run after the descriptors queued before it are built.
type Then = Box<dyn FnOnce() + Send>;

/// One queued item for the worker.
enum Job {
    Build(PipelineDesc),
    Then(Then),
}

/// The worker's queue.
#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    /// Set by `hold_worker` (tests only): the worker takes no job meanwhile.
    held: bool,
}

/// Every render pipeline on one device, each built once per
/// [`PipelineDesc`].
///
/// [`Self::wait`] returns a descriptor's pipeline: it builds it on the
/// calling thread if no thread has started it, and otherwise blocks until
/// the thread that did has finished, so a second caller never builds it
/// again. Never call it on a frame path.
///
/// A worker thread, one QoS class below the frame threads, builds what
/// [`Self::prewarm`] and [`Self::get`] queue, fanning each batch out over a
/// few threads. [`Self::get`] never builds, so a frame path may ask with it.
/// Dropping the set ends the worker after the build in hand, without
/// waiting for it.
pub struct PipelineSet {
    shared: Arc<Shared>,
}

/// What the set, its worker and its callers share.
struct Shared {
    device: Arc<Device>,
    registry: Arc<ShaderRegistry>,
    layouts: SharedLayouts,
    engine_modules: [OnceLock<ShaderModule>; EngineModule::COUNT],
    /// One per registered shader, indexed by `ShaderId::raw()`.
    user_modules: Box<[OnceLock<ShaderModule>]>,
    /// One slot per descriptor asked for. The lock is held only to find or
    /// insert a slot, never across a build.
    slots: Mutex<FxHashMap<PipelineDesc, Arc<Slot>>>,
    /// A worker is running. Cleared if its thread could not start or a
    /// build panicked on it.
    has_worker: AtomicBool,
    queue: Mutex<Queue>,
    /// Signalled when jobs are queued, a hold ends or the set is dropped.
    ready: Condvar,
    /// The set was dropped: the worker stops after the build in hand.
    closed: AtomicBool,
    /// The formats the set was asked to build, so a surface format nobody
    /// prewarmed is warned about once.
    formats: Mutex<Vec<TextureFormat>>,
}

/// One descriptor's pipeline, built at most once, and the windows to wake
/// when it lands.
#[derive(Default)]
struct Slot {
    pipeline: OnceLock<RenderPipeline>,
    /// Checked and pushed under this lock, and drained under it after the
    /// pipeline is set, so a waiter is never missed.
    waiters: Mutex<Vec<Repaint>>,
    /// Queued for the worker once; never reset. Set under the queue lock,
    /// in the hold that pushes the descriptor.
    queued: AtomicBool,
}

impl Slot {
    fn notify_ready(&self) {
        let waiters =
            std::mem::take(&mut *self.waiters.lock().unwrap_or_else(PoisonError::into_inner));
        for repaint in waiters {
            repaint.request();
        }
    }
}

impl PipelineSet {
    /// A surface format guess for the time before any window exists: the
    /// first sRGB format a `CAMetalLayer` reports on macOS.
    pub const GUESSED_SURFACE_FORMAT: TextureFormat = TextureFormat::Bgra8UnormSrgb;

    /// A set for `device` whose user shaders are `registry`'s, with a worker
    /// that builds on up to one fewer threads than the machine has cores
    /// (at most 7).
    #[must_use]
    pub fn new(device: Arc<Device>, registry: Arc<ShaderRegistry>) -> Arc<Self> {
        Self::with_build_threads(device, registry, default_build_threads())
    }

    /// A set whose worker builds each queued batch on up to `threads`
    /// threads. With 0 there is no worker: [`Self::prewarm`] queues nothing,
    /// [`Self::get`] stays [`PipelineReady::Pending`], and a pipeline is
    /// built only when a caller waits for it, on that caller's thread.
    ///
    /// The layouts are built now; they compile nothing.
    #[must_use]
    pub fn with_build_threads(
        device: Arc<Device>,
        registry: Arc<ShaderRegistry>,
        threads: usize,
    ) -> Arc<Self> {
        let layouts = SharedLayouts::new(&device);
        let user_modules = registry.ids().map(|_| OnceLock::new()).collect();
        let shared = Arc::new(Shared {
            device,
            registry,
            layouts,
            engine_modules: std::array::from_fn(|_| OnceLock::new()),
            user_modules,
            slots: Mutex::default(),
            has_worker: AtomicBool::new(false),
            queue: Mutex::default(),
            ready: Condvar::new(),
            closed: AtomicBool::new(false),
            formats: Mutex::default(),
        });
        if threads > 0 {
            let worker = Arc::clone(&shared);
            match std::thread::Builder::new()
                .name("kui-pipelines".into())
                .spawn(move || worker.run_worker(threads))
            {
                Ok(_detached) => shared.has_worker.store(true, Ordering::Relaxed),
                Err(error) => tracing::warn!(
                    %error,
                    "no pipeline worker; pipelines build where they are waited for"
                ),
            }
        }
        Arc::new(Self { shared })
    }

    /// The device the set builds on.
    #[must_use]
    pub fn device(&self) -> &Arc<Device> {
        &self.shared.device
    }

    /// The user shaders the set builds.
    #[must_use]
    pub fn registry(&self) -> &Arc<ShaderRegistry> {
        &self.shared.registry
    }

    /// The device's shared layouts.
    pub(crate) fn layouts(&self) -> &SharedLayouts {
        &self.shared.layouts
    }

    /// The pipeline `desc` names: built on this thread if no thread has
    /// started it, otherwise this thread blocks until it is built. Never
    /// call it on a frame path.
    ///
    /// # Panics
    ///
    /// If `desc` names a user shader this set's registry did not issue.
    pub fn wait(&self, desc: PipelineDesc) -> RenderPipeline {
        self.shared.check(desc);
        self.shared.build(desc)
    }

    /// The pipeline `desc` names if it is built. Otherwise queue it for the
    /// worker, unless it is queued, and answer [`PipelineReady::Pending`].
    /// Never builds, so a frame path may call it. Asking for a built or
    /// queued descriptor takes one short lock, to find it; the first ask for
    /// an unbuilt one also takes the worker's queue lock, to queue it.
    ///
    /// A set with no worker (none started, or a build panicked on it) builds
    /// nothing asked for here: the answer stays `Pending` until a caller
    /// [waits](Self::wait) for the pipeline, off the frame path.
    ///
    /// # Panics
    ///
    /// If `desc` names a user shader this set's registry did not issue.
    pub fn get(&self, desc: PipelineDesc) -> PipelineReady {
        self.shared.check(desc);
        let slot = self.shared.slot(desc);
        if let Some(pipeline) = slot.pipeline.get() {
            return PipelineReady::Ready(pipeline.clone());
        }
        self.shared.enqueue_unless_queued(desc, &slot);
        PipelineReady::Pending
    }

    /// [`Self::get`], and if the pipeline is pending, have `repaint` called
    /// once when it lands. The readiness check and the registration happen
    /// under the slot's waiter lock, which the builder takes after setting
    /// the pipeline, so the wake cannot be lost. One handle registers once
    /// however often it asks. On a set with no worker, `repaint` is called
    /// only once a caller waits for the pipeline.
    pub(crate) fn get_or_notify(&self, desc: PipelineDesc, repaint: &Repaint) -> PipelineReady {
        self.shared.check(desc);
        let slot = self.shared.slot(desc);
        {
            let mut waiters = slot.waiters.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pipeline) = slot.pipeline.get() {
                return PipelineReady::Ready(pipeline.clone());
            }
            if !waiters.iter().any(|waiter| waiter.is(repaint)) {
                waiters.push(repaint.clone());
            }
        }
        self.shared.enqueue_unless_queued(desc, &slot);
        PipelineReady::Pending
    }

    /// Queue every pipeline `format` needs (the engine's 18 and one per
    /// registered user shader, computed) for the worker, and return at once.
    /// Built and queued ones are skipped. A set without a worker queues
    /// nothing.
    pub fn prewarm(&self, format: TextureFormat) {
        self.prewarm_inner(format, None);
    }

    /// [`Self::prewarm`], then run `then` on the worker once every one of
    /// those pipelines is built. A set without a worker builds nothing ahead,
    /// so `then` is dropped unrun, as it is when the set is dropped first.
    pub(crate) fn prewarm_then(&self, format: TextureFormat, then: impl FnOnce() + Send + 'static) {
        self.prewarm_inner(format, Some(Box::new(then)));
    }

    /// Record a window surface's format. A format the set was not asked to
    /// prewarm is a missed guess: warn once (`info!` compiles out of release
    /// builds) and queue its pipelines now.
    pub(crate) fn note_surface_format(&self, format: TextureFormat) {
        if self.note_format(format) {
            tracing::warn!(
                ?format,
                guessed = ?Self::GUESSED_SURFACE_FORMAT,
                "surface format was not prewarmed; its pipelines build now"
            );
            self.prewarm(format);
        }
    }

    /// Hold the worker: it starts no job until the guard drops (tests).
    #[cfg(test)]
    pub(crate) fn hold_worker(&self) -> WorkerHold<'_> {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .held = true;
        WorkerHold {
            shared: &self.shared,
        }
    }

    /// Whether `desc` is built. Unlike [`Self::get`] it queues nothing, so a
    /// test that polls with it asks for no build (tests).
    #[cfg(test)]
    pub(crate) fn is_built(&self, desc: PipelineDesc) -> bool {
        self.shared
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&desc)
            .is_some_and(|slot| slot.pipeline.get().is_some())
    }

    fn prewarm_inner(&self, format: TextureFormat, then: Option<Then>) {
        self.note_format(format);
        let registry = &self.shared.registry;
        let users = registry
            .ids()
            .map(|shader| PipelineDesc::user(shader, registry.lookup(shader).flavor, format));
        self.shared
            .enqueue(PipelineDesc::engine(format).chain(users), then);
    }

    /// Record `format`; true if it is new.
    fn note_format(&self, format: TextureFormat) -> bool {
        let mut formats = self
            .shared
            .formats
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if formats.contains(&format) {
            false
        } else {
            formats.push(format);
            true
        }
    }
}

impl fmt::Debug for PipelineSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PipelineSet")
            .field("user_shaders", &self.shared.registry.len())
            .field(
                "has_worker",
                &self.shared.has_worker.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl Drop for PipelineSet {
    fn drop(&mut self) {
        {
            // Under the queue lock, so the worker cannot miss the wake
            // between its check and its wait.
            let _queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.shared.closed.store(true, Ordering::Release);
        }
        self.shared.ready.notify_all();
    }
}

/// Holds a set's worker (tests).
#[cfg(test)]
pub(crate) struct WorkerHold<'a> {
    shared: &'a Shared,
}

#[cfg(test)]
impl Drop for WorkerHold<'_> {
    fn drop(&mut self) {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .held = false;
        self.shared.ready.notify_all();
    }
}

impl Shared {
    fn check(&self, desc: PipelineDesc) {
        if let PipelineKind::User(shader) = desc.kind {
            assert!(
                (shader.raw() as usize) < self.registry.len(),
                "{shader:?} was not issued by this pipeline set's shader registry"
            );
        }
    }

    fn slot(&self, desc: PipelineDesc) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(slots.entry(desc).or_default())
    }

    fn module(&self, kind: PipelineKind) -> &ShaderModule {
        match (EngineModule::of(kind), kind) {
            (Some(engine), _) => self.engine_modules[engine as usize]
                .get_or_init(|| init::build_engine_module(&self.device, engine)),
            (None, PipelineKind::User(shader)) => self.user_modules[shader.raw() as usize]
                .get_or_init(|| {
                    init::build_user_module(&self.device, self.registry.lookup(shader))
                }),
            (None, _) => unreachable!("every kind but a user shader has an engine module"),
        }
    }

    /// Build `desc` unless it is built or being built, wake its waiters,
    /// and return it.
    fn build(&self, desc: PipelineDesc) -> RenderPipeline {
        let slot = self.slot(desc);
        let pipeline = slot
            .pipeline
            .get_or_init(|| {
                init::build_pipeline(
                    &self.device,
                    &self.layouts,
                    &self.registry,
                    self.module(desc.kind),
                    desc,
                )
            })
            .clone();
        slot.notify_ready();
        pipeline
    }

    /// Queue the descriptors not built or queued yet, then `then`. Without a
    /// worker nothing is queued, and `then` is dropped unrun: nothing was
    /// built ahead for it to report.
    ///
    /// A descriptor is marked queued and pushed in one hold of the queue
    /// lock, so a descriptor another thread skips as queued is already in
    /// the queue, ahead of that thread's `then`. The lock order is queue,
    /// then slots; nothing takes them the other way round.
    fn enqueue(&self, descs: impl IntoIterator<Item = PipelineDesc>, then: Option<Then>) {
        if !self.has_worker.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            let queued = queue.jobs.len();
            queue.jobs.extend(
                descs
                    .into_iter()
                    .filter(|&desc| {
                        let slot = self.slot(desc);
                        slot.pipeline.get().is_none() && !slot.queued.swap(true, Ordering::AcqRel)
                    })
                    .map(Job::Build),
            );
            if queue.jobs.len() == queued && then.is_none() {
                return;
            }
            queue.jobs.extend(then.map(Job::Then));
        }
        self.ready.notify_all();
    }

    /// Queue `desc`, whose slot is `slot`, unless it is queued. A queued
    /// slot is read without a lock; a stale `false` costs only `enqueue`'s
    /// own check.
    fn enqueue_unless_queued(&self, desc: PipelineDesc, slot: &Slot) {
        if !slot.queued.load(Ordering::Relaxed) {
            self.enqueue([desc], None);
        }
    }

    /// The worker thread's body.
    fn run_worker(&self, threads: usize) {
        // One QoS class below the frame threads, so the scheduler runs a
        // frame thread ahead of a build.
        if let Err(error) = kui_frame::qos::set_current_thread_user_initiated() {
            tracing::debug!(%error, "pipeline worker keeps its default QoS class");
        }
        let mut jobs = Vec::new();
        while self.next_jobs(&mut jobs) {
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.run_jobs(&mut jobs, threads);
            }));
            if ran.is_err() {
                tracing::error!(
                    "a pipeline build panicked on the worker; pipelines now build where they are waited for"
                );
                self.has_worker.store(false, Ordering::Relaxed);
                return;
            }
        }
    }

    /// Wait for jobs and move them into `jobs`; false once the set is dropped.
    fn next_jobs(&self, jobs: &mut Vec<Job>) -> bool {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if self.closed.load(Ordering::Acquire) {
                return false;
            }
            if !queue.held && !queue.jobs.is_empty() {
                jobs.extend(queue.jobs.drain(..));
                return true;
            }
            queue = self
                .ready
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Build each run of descriptors, then run the `Then` that follows it.
    fn run_jobs(&self, jobs: &mut Vec<Job>, threads: usize) {
        let mut batch = Vec::new();
        for job in jobs.drain(..) {
            match job {
                Job::Build(desc) => batch.push(desc),
                Job::Then(then) => {
                    self.build_batch(&batch, threads);
                    batch.clear();
                    // After a drop the batch may be unbuilt: `then` is
                    // dropped unrun rather than report a finished prewarm.
                    if !self.closed.load(Ordering::Acquire) {
                        then();
                    }
                }
            }
        }
        self.build_batch(&batch, threads);
    }

    /// Build `batch` on this thread and up to `threads - 1` scoped helpers,
    /// each taking the next unbuilt descriptor. A descriptor another thread
    /// is building blocks its taker until it lands (`OnceLock`).
    fn build_batch(&self, batch: &[PipelineDesc], threads: usize) {
        if batch.is_empty() {
            return;
        }
        let next = AtomicUsize::new(0);
        let work = || {
            while !self.closed.load(Ordering::Acquire) {
                let Some(&desc) = batch.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    return;
                };
                self.build(desc);
            }
        };
        let helpers = threads.min(batch.len()).saturating_sub(1);
        std::thread::scope(|scope| {
            for _ in 0..helpers {
                let helper = std::thread::Builder::new()
                    .name("kui-pipelines-build".into())
                    .spawn_scoped(scope, || {
                        if let Err(error) = kui_frame::qos::set_current_thread_user_initiated() {
                            tracing::debug!(%error, "pipeline builder keeps its default QoS class");
                        }
                        work();
                    });
                if helper.is_err() {
                    break;
                }
            }
            work();
        });
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use wgpu::TextureFormat;

    use super::*;
    use crate::metrics::counters::PipelineCompiles;
    use crate::render::gpu::unified::test_gpu_fixture::TestGpuFixture;
    use crate::render::{ShaderSchema, ShaderSource, UniformField, UniformKind};

    const PAINT_SHADER: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_paint(in: VertexOutput) -> @location(0) vec4<f32> {
    return user.color;
}
";

    /// A registry with one paint shader that reads a `color` uniform.
    fn registry_with_one_paint_shader() -> (ShaderRegistry, ShaderId) {
        let mut registry = ShaderRegistry::new();
        let id = registry.register(
            "pw2_solid_color",
            ShaderSource::Wgsl(PAINT_SHADER),
            ShaderSchema::paint().with(UniformField::new("color", UniformKind::Vec4)),
        );
        (registry, id)
    }

    #[test]
    fn the_engine_has_eighteen_distinct_descriptors_per_format() {
        let descriptors: Vec<PipelineDesc> =
            PipelineDesc::engine(TextureFormat::Bgra8UnormSrgb).collect();
        // Computed: five geometry kinds in three variants, the blur pass in
        // one, the blur composite in two.
        assert_eq!(descriptors.len(), 18);
        assert_eq!(descriptors.iter().collect::<HashSet<_>>().len(), 18);
        for desc in &descriptors {
            assert_eq!(desc.format(), TextureFormat::Bgra8UnormSrgb);
            assert_eq!(
                PipelineDesc::new(desc.kind(), desc.variant(), desc.format()),
                Some(*desc),
                "{desc:?} is a descriptor the engine builds"
            );
        }
        // Variant-major: the seven translucent pipelines come first.
        assert!(
            descriptors[..7]
                .iter()
                .all(|desc| desc.variant() == PipelineVariant::Translucent)
        );
    }

    #[test]
    fn descriptors_the_engine_does_not_build_are_rejected() {
        let format = TextureFormat::Rgba8UnormSrgb;
        let (_, shader) = registry_with_one_paint_shader();
        for (kind, variant) in [
            (PipelineKind::Blur, PipelineVariant::Opaque),
            (PipelineKind::Blur, PipelineVariant::DepthNoop),
            (PipelineKind::BlurComposite, PipelineVariant::Opaque),
            (PipelineKind::User(shader), PipelineVariant::Opaque),
        ] {
            assert_eq!(
                PipelineDesc::new(kind, variant, format),
                None,
                "{kind:?} {variant:?}"
            );
        }
    }

    /// Audit E3: paint shaders depth-test like translucent geometry; effect
    /// composites carry a placeholder depth and must not.
    #[test]
    fn a_user_descriptor_takes_its_flavors_variant() {
        let (_, shader) = registry_with_one_paint_shader();
        let format = TextureFormat::Rgba8UnormSrgb;
        assert_eq!(
            PipelineDesc::user(shader, ShaderFlavor::Paint, format).variant(),
            PipelineVariant::Translucent
        );
        assert_eq!(
            PipelineDesc::user(shader, ShaderFlavor::Effect, format).variant(),
            PipelineVariant::DepthNoop
        );
    }

    #[test]
    fn the_engine_kinds_share_six_modules() {
        let modules: HashSet<_> = PipelineDesc::engine(TextureFormat::Rgba8UnormSrgb)
            .map(|desc| EngineModule::of(desc.kind()).map(|module| module as usize))
            .collect();
        assert_eq!(modules.len(), EngineModule::COUNT);
        assert!(modules.iter().all(Option::is_some));
    }

    /// A descriptor is built once per set: a module and a pipeline the first
    /// time, nothing after.
    #[test]
    fn waiting_twice_builds_a_pipeline_once() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::new(Arc::clone(&fixture.device), Arc::new(ShaderRegistry::new()));
        let desc = PipelineDesc::new(
            PipelineKind::RoundedRect,
            PipelineVariant::Translucent,
            TextureFormat::Rgba8UnormSrgb,
        )
        .expect("an engine descriptor");
        let before = PipelineCompiles::this_thread();
        let first = set.wait(desc);
        let after_first = PipelineCompiles::this_thread();
        let second = set.wait(desc);
        let after_second = PipelineCompiles::this_thread();
        assert_eq!(after_first.since(before).total(), 2);
        assert_eq!(after_second.since(after_first).total(), 0);
        assert_eq!(first, second, "the set hands out the one pipeline it built");
    }

    /// Modules are per device; a second format compiles only its 18
    /// pipelines (computed).
    #[test]
    fn a_second_format_reuses_the_engine_modules() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::new(Arc::clone(&fixture.device), Arc::new(ShaderRegistry::new()));
        let before = PipelineCompiles::this_thread();
        for desc in PipelineDesc::engine(TextureFormat::Rgba8UnormSrgb) {
            set.wait(desc);
        }
        let first_format = PipelineCompiles::this_thread();
        for desc in PipelineDesc::engine(TextureFormat::Bgra8UnormSrgb) {
            set.wait(desc);
        }
        let second_format = PipelineCompiles::this_thread();
        assert_eq!(first_format.since(before).worker, 24);
        assert_eq!(second_format.since(first_format).worker, 18);
    }

    #[test]
    fn a_user_shader_builds_against_the_registry_it_came_from() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let (registry, shader) = registry_with_one_paint_shader();
        let set = PipelineSet::new(Arc::clone(&fixture.device), Arc::new(registry));
        let before = PipelineCompiles::this_thread();
        set.wait(PipelineDesc::user(
            shader,
            ShaderFlavor::Paint,
            TextureFormat::Rgba8UnormSrgb,
        ));
        assert_eq!(PipelineCompiles::this_thread().since(before).total(), 2);
    }

    /// Long enough for a cold build of one format on a loaded machine
    /// (estimate; MR-17 measured 302-433 ms for cold pipelines).
    const BUILD_TIMEOUT: Duration = Duration::from_mins(2);

    fn rounded_rect(format: TextureFormat) -> PipelineDesc {
        PipelineDesc::new(
            PipelineKind::RoundedRect,
            PipelineVariant::Translucent,
            format,
        )
        .expect("an engine descriptor")
    }

    #[test]
    fn a_set_without_a_worker_queues_nothing_and_get_never_builds() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::with_build_threads(
            Arc::clone(&fixture.device),
            Arc::new(ShaderRegistry::new()),
            0,
        );
        let desc = rounded_rect(TextureFormat::Rgba8UnormSrgb);
        set.prewarm(TextureFormat::Rgba8UnormSrgb);
        assert!(matches!(set.get(desc), PipelineReady::Pending));
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            matches!(set.get(desc), PipelineReady::Pending),
            "nothing built it"
        );
        // Other tests compile in parallel, so only this thread's count is
        // exact: the module and the pipeline (2, computed).
        let before = PipelineCompiles::this_thread();
        set.wait(desc);
        assert_eq!(PipelineCompiles::this_thread().since(before).total(), 2);
        assert!(matches!(set.get(desc), PipelineReady::Ready(_)));
    }

    #[test]
    fn prewarm_then_runs_once_every_pipeline_of_the_format_is_built() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let (registry, shader) = registry_with_one_paint_shader();
        let set =
            PipelineSet::with_build_threads(Arc::clone(&fixture.device), Arc::new(registry), 2);
        let format = TextureFormat::Rgba8UnormSrgb;
        let (tx, rx) = mpsc::channel();
        set.prewarm_then(format, move || {
            tx.send(()).expect("the test is waiting");
        });
        rx.recv_timeout(BUILD_TIMEOUT)
            .expect("the prewarm finished");
        for desc in PipelineDesc::engine(format).chain(std::iter::once(PipelineDesc::user(
            shader,
            ShaderFlavor::Paint,
            format,
        ))) {
            assert!(matches!(set.get(desc), PipelineReady::Ready(_)), "{desc:?}");
        }
        let before = PipelineCompiles::this_thread();
        set.wait(rounded_rect(format));
        assert_eq!(PipelineCompiles::this_thread().since(before).total(), 0);
    }

    /// A set without a worker builds nothing ahead, so `then`, which reports
    /// a finished prewarm, is dropped unrun.
    #[test]
    fn a_set_without_a_worker_drops_then_unrun() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::with_build_threads(
            Arc::clone(&fixture.device),
            Arc::new(ShaderRegistry::new()),
            0,
        );
        let (tx, rx) = mpsc::channel();
        set.prewarm_then(TextureFormat::Rgba8UnormSrgb, move || {
            let _ = tx.send(());
        });
        // The closure, and the sender in it, is gone with nothing sent.
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    /// A descriptor one thread has marked queued is in the queue before any
    /// other thread can skip it, so a `then` queued meanwhile by a prewarm
    /// of its format still runs after it is built.
    #[test]
    fn prewarm_then_waits_for_a_descriptor_another_thread_is_still_queueing() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::with_build_threads(
            Arc::clone(&fixture.device),
            Arc::new(ShaderRegistry::new()),
            2,
        );
        let format = TextureFormat::Rgba8UnormSrgb;
        let desc = rounded_rect(format);
        let slot = set.shared.slot(desc);
        // This thread queues `desc`, then stalls inside the queueing, on
        // the iterator's second call, until released.
        let (marked_tx, marked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let queueing = std::thread::spawn({
            let set = Arc::clone(&set);
            move || {
                let mut descs = std::iter::once(desc);
                let stalling = std::iter::from_fn(move || {
                    descs.next().or_else(|| {
                        // `desc` has been through the queued check.
                        let _ = marked_tx.send(());
                        let _ = release_rx.recv();
                        None
                    })
                });
                set.shared.enqueue(stalling, None);
            }
        });
        marked_rx
            .recv_timeout(BUILD_TIMEOUT)
            .expect("the descriptor was marked queued");
        let (built_tx, built_rx) = mpsc::channel();
        let (returned_tx, returned_rx) = mpsc::channel();
        let prewarming = std::thread::spawn({
            let set = Arc::clone(&set);
            move || {
                set.prewarm_then(format, move || {
                    let _ = built_tx.send(slot.pipeline.get().is_some());
                });
                let _ = returned_tx.send(());
            }
        });
        // An unblocked prewarm queues in microseconds; one held back by the
        // stalled queueing does not return until it is released (estimate).
        let _ = returned_rx.recv_timeout(Duration::from_millis(250));
        release_tx.send(()).expect("the queueing thread is stalled");
        assert_eq!(
            built_rx.recv_timeout(BUILD_TIMEOUT),
            Ok(true),
            "`then` ran before the descriptor another thread queued was built"
        );
        queueing.join().expect("the queueing thread finished");
        prewarming.join().expect("the prewarming thread finished");
    }

    /// Asking again for a queued descriptor takes no queue lock, so a frame
    /// that polls a pending pipeline never waits on the worker's queue.
    #[test]
    fn polling_a_queued_pipeline_takes_no_queue_lock() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::with_build_threads(
            Arc::clone(&fixture.device),
            Arc::new(ShaderRegistry::new()),
            1,
        );
        let desc = rounded_rect(TextureFormat::Rgba8UnormSrgb);
        let _hold = set.hold_worker();
        assert!(matches!(set.get(desc), PipelineReady::Pending), "queued");
        let queue = set
            .shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (tx, rx) = mpsc::channel();
        let polling = std::thread::spawn({
            let set = Arc::clone(&set);
            move || {
                let repaint = Repaint::new(|| {});
                let _ = tx.send((
                    matches!(set.get(desc), PipelineReady::Pending),
                    matches!(set.get_or_notify(desc, &repaint), PipelineReady::Pending),
                ));
            }
        });
        // Estimate: far above two uncontended polls on a loaded machine.
        let answer = rx.recv_timeout(Duration::from_secs(10));
        drop(queue);
        polling.join().expect("the polling thread finished");
        assert_eq!(answer, Ok((true, true)), "a poll waited on the queue lock");
    }

    /// A renderer that skipped a primitive registers its repaint on the
    /// descriptor's slot and is woken once, when the build lands.
    #[test]
    fn a_waiter_registered_while_pending_is_woken_once() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::with_build_threads(
            Arc::clone(&fixture.device),
            Arc::new(ShaderRegistry::new()),
            1,
        );
        let desc = rounded_rect(TextureFormat::Rgba8UnormSrgb);
        let wakes = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let repaint = {
            let wakes = Arc::clone(&wakes);
            Repaint::new(move || {
                wakes.fetch_add(1, Ordering::SeqCst);
                let _ = tx.send(());
            })
        };
        {
            let _hold = set.hold_worker();
            assert!(matches!(
                set.get_or_notify(desc, &repaint),
                PipelineReady::Pending
            ));
            assert!(matches!(
                set.get_or_notify(desc, &repaint),
                PipelineReady::Pending
            ));
        }
        rx.recv_timeout(BUILD_TIMEOUT)
            .expect("woken when the pipeline landed");
        assert!(matches!(
            set.get_or_notify(desc, &repaint),
            PipelineReady::Ready(_)
        ));
        set.wait(desc);
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "one registration, one wake"
        );
    }

    /// The worker runs one QoS class below the frame threads.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_worker_runs_at_user_initiated_qos() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::with_build_threads(
            Arc::clone(&fixture.device),
            Arc::new(ShaderRegistry::new()),
            1,
        );
        let (tx, rx) = mpsc::channel();
        set.prewarm_then(TextureFormat::Rgba8UnormSrgb, move || {
            let _ = tx.send(kui_frame::qos::current_thread_is_user_initiated());
        });
        assert_eq!(rx.recv_timeout(BUILD_TIMEOUT), Ok(true));
    }

    #[test]
    fn dropping_the_set_ends_its_worker() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::with_build_threads(
            Arc::clone(&fixture.device),
            Arc::new(ShaderRegistry::new()),
            1,
        );
        let shared = Arc::downgrade(&set.shared);
        drop(set);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while shared.upgrade().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the worker still holds the set"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A surface format the set was not asked to prewarm is recorded, so its
    /// warning is printed once.
    #[test]
    fn a_surface_format_is_recorded_once() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::with_build_threads(
            Arc::clone(&fixture.device),
            Arc::new(ShaderRegistry::new()),
            0,
        );
        set.prewarm(PipelineSet::GUESSED_SURFACE_FORMAT);
        assert!(
            !set.note_format(PipelineSet::GUESSED_SURFACE_FORMAT),
            "prewarmed"
        );
        set.note_surface_format(TextureFormat::Rgba8Unorm);
        assert!(
            !set.note_format(TextureFormat::Rgba8Unorm),
            "recorded by the first note"
        );
    }

    /// Wall time of one format's prewarm on a fresh set (6 modules and 18
    /// pipelines, computed) with 1 builder thread and with the default
    /// count, alternating, 9 runs each. The fan-out is kept only if its
    /// median is at least 20% lower (an estimate); the reading and the
    /// decision are in `docs/perf/v2-v2-prewarm.md`.
    #[test]
    #[ignore = "a measurement, run by hand; its reading is in docs/perf/v2-v2-prewarm.md"]
    fn measure_builder_threads() {
        const RUNS: usize = 9;
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let format = TextureFormat::Bgra8UnormSrgb;
        let default = default_build_threads();
        let time = |threads: usize| {
            let set = PipelineSet::with_build_threads(
                Arc::clone(&fixture.device),
                Arc::new(ShaderRegistry::new()),
                threads,
            );
            let (tx, rx) = mpsc::channel();
            let start = std::time::Instant::now();
            set.prewarm_then(format, move || {
                let _ = tx.send(());
            });
            rx.recv_timeout(BUILD_TIMEOUT)
                .expect("the prewarm finished");
            start.elapsed()
        };
        let (mut one, mut many) = (Vec::new(), Vec::new());
        for run in 0..RUNS {
            // Alternate the order so neither count always runs second.
            let (single, fanned) = if run % 2 == 0 {
                let single = time(1);
                (single, time(default))
            } else {
                let fanned = time(default);
                (time(1), fanned)
            };
            println!("run {run}: 1 thread {single:?}, {default} threads {fanned:?}");
            one.push(single);
            many.push(fanned);
        }
        one.sort_unstable();
        many.sort_unstable();
        println!(
            "median: 1 thread {:?}, {default} threads {:?}",
            one[RUNS / 2],
            many[RUNS / 2]
        );
    }
}
