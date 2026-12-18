//! Where numeric tables are proved and how they reach the engines.
//!
//! A [`FontLibrary`](crate::FontLibrary) holds one [`NumericStore`], which
//! every engine built from it shares. An engine declares a numeric style
//! when it prewarms it ([`NumericTables::declare`]); the store hands the
//! face to its worker, a thread of its own ([`NUMERIC_THREAD`], started on
//! the first declaration, at utility QoS: the proof is work done ahead of
//! need, and no frame waits on it). The worker proves each face once, for
//! every engine of the library, and publishes the table on the store's
//! board: it puts the table under the board's lock, then raises the
//! board's count of publications.
//!
//! A mark ([`NUMERIC_MARKS`](super::NUMERIC_MARKS)) is proved for a face
//! when an engine first asks for it ([`NumericTables::request_mark`]), on
//! the same worker, after the face's own proof (the jobs run in order).
//! Its table then replaces the face's table on the board: a publication
//! like a new table's, which marks the mark decided, accepted or not, so
//! no engine waits on a rejected mark.
//!
//! Once that count moves, an engine may be measuring a frame that must not
//! allocate, and the worker, at utility QoS, may be held off the CPU for
//! as long as the machine is busy. So once a table shows, the worker
//! allocates nothing of its own: it copies the engines' wake callbacks
//! before it raises the count (the callbacks it then calls are the
//! engines' own code: a window's only wakes the window), and between faces
//! it parks, woken by the next request or by the store's drop. A blocking
//! `recv` on its queue would allocate at its first wait (std's wait context
//! and the channel's list of waiters), after the first table already
//! showed.
//!
//! An engine checks that count at frame start ([`NumericTables::pending`]):
//! one atomic load and a compare when nothing landed, and none once every
//! declared table and every mark it asked for is in. Only when the count
//! moved does it try the lock, never waiting on it, and copy the tables
//! newer than its own ([`NumericTables::drain`]). Until a face's table
//! lands, its numerics take the normal shaper. Reading a table is a scan
//! of the engine's own few tables: no lock, no atomic and no allocation.
//!
//! The engine's files may hold no lock, atomic or clock
//! (`engine_api_gate`), so all three live here.

use std::sync::Arc;
#[cfg(any(test, feature = "counters"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

use cosmic_text::{CacheKeyFlags, FontSystem as CosmicFontSystem};

use super::walk::{WalkFeatures, walk};
use super::{ALPHABET_LEN, CODES_LEN, MarkStatus, NumericFace, ProofCost, ProofDigest, probe};
use crate::color_glyph::ColorClass;
use crate::face_table::FaceTable;
use crate::glyph_key::NO_FACE;
use crate::prewarm::FontSpec;
use crate::qos;
use crate::raster::FaceKey;
use crate::style::{FontStyle, TextShaping, TextStyle};

/// The name of the thread numeric tables are proved on.
pub const NUMERIC_THREAD: &str = "kui-numeric";

/// A numeric table as an engine reads it: a face and its glyphs' flags.
///
/// The flags are the glyph cache-key flags: synthesized italic, for an
/// italic style drawn in an upright face. The proof depends on the face
/// alone; the flags only change how its glyphs are rasterized.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NumericKey {
    /// The face, as glyph cache keys name it.
    pub(crate) face: FaceKey,
    /// The glyph cache-key flags.
    pub(crate) flags: CacheKeyFlags,
}

impl NumericKey {
    /// The key of a style in `style` drawn in `face`: cosmic-text's
    /// `override_fake_italic` (`cosmic-text-0.19.0/src/shape.rs`) sets
    /// synthesized italic for an italic style in a face that is neither
    /// italic nor oblique.
    pub(crate) fn of(fonts: &CosmicFontSystem, face: FaceKey, style: FontStyle) -> Self {
        let upright = fonts
            .db()
            .face(face.id)
            .is_some_and(|info| info.style == fontdb::Style::Normal);
        let flags = if style == FontStyle::Italic && upright {
            CacheKeyFlags::FAKE_ITALIC
        } else {
            CacheKeyFlags::empty()
        };
        Self { face, flags }
    }
}

/// One proof to run: a face, and the declared spec that resolved to it,
/// to shape the probe in; and the code index of the mark to prove, for a
/// mark's proof (stage 2).
#[derive(Clone, Copy, Debug)]
struct Job {
    face: FaceKey,
    spec: FontSpec,
    mark: Option<u8>,
}

/// A table on the board: its face, the table, and the publication that put
/// it there.
type Published = (FaceKey, Arc<NumericFace>, usize);

/// One engine's registered numeric-landing wake callback.
type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// A test's planted failure: the marks' probe strings it returns `true`
/// for fail.
#[cfg(test)]
type Plant = fn(&[u8]) -> bool;

/// The tables proved for one library, shared by the worker and every
/// engine built from the library.
#[derive(Default)]
struct Board {
    /// The count of publications, raised after each under the lock: an
    /// engine whose count is behind takes the lock.
    published: AtomicUsize,
    /// Every face's latest table, in the order the faces landed; never
    /// shrinks. A mark's proof replaces its face's entry.
    tables: parking_lot::Mutex<Vec<Published>>,
    /// The faces handed to the worker, each with the marks asked for it,
    /// so each face and each mark is proved once.
    requested: parking_lot::Mutex<Vec<(FaceKey, u32)>>,
    /// Per-engine wakers notified (outside all locks) whenever a table lands
    /// so an idle window wakes to drain it. Removed on [`NumericTables::drop`].
    wakers: parking_lot::Mutex<Vec<(u64, WakeCallback)>>,
    /// Monotonic id generator for [`Self::wakers`].
    next_waker_id: AtomicU64,
    /// Tests hold the worker here before it publishes.
    #[cfg(any(test, feature = "testing"))]
    hold: parking_lot::Mutex<Option<Arc<std::sync::Barrier>>>,
    /// Tests fail the marks' probe strings this returns `true` for.
    #[cfg(test)]
    plant: parking_lot::Mutex<Option<Plant>>,
    /// Whether the worker has begun proving at least one job (F-419: lets
    /// worker-path tests count their deadline from proof start rather than
    /// `QOS_CLASS_UTILITY` queue wait).
    #[cfg(any(test, feature = "counters"))]
    prove_started: AtomicBool,
    /// Whether the spawned worker thread is alive (F-419: lets worker-path
    /// tests fail immediately if the worker exited unexpectedly).
    #[cfg(any(test, feature = "counters"))]
    worker_alive: AtomicBool,
    /// One more than the worker's own allocations (the lib test binary
    /// counts them by thread) when its last table showed, or when it last
    /// counted since; 0 before its first table.
    #[cfg(test)]
    shown_at: AtomicU64,
    /// The allocations the worker made after a table showed, counted when
    /// it takes the next face, goes to wait, or stops.
    #[cfg(test)]
    after_shown: AtomicU64,
    /// How many tables had shown when the worker last went to wait.
    #[cfg(test)]
    waited_after: AtomicUsize,
}

impl std::fmt::Debug for Board {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Board")
            .field("published", &self.published.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Board {
    /// Publish `face`'s table, then wake every engine through `wakers`, the
    /// worker's own list (empty on entry and on return).
    ///
    /// The wakers are copied, and the list grown if it must be, under their
    /// lock, which is held until the count moved: once the table shows,
    /// nothing here allocates or acquires a lock (the two locks are only
    /// released). An engine registers either before
    /// (it is in the list) or after the count moved (its own check at frame
    /// start finds the table).
    fn publish(&self, face: FaceKey, table: Arc<NumericFace>, wakers: &mut Vec<WakeCallback>) {
        #[cfg(any(test, feature = "testing"))]
        {
            let hold = self.hold.lock().clone();
            if let Some(barrier) = hold {
                barrier.wait();
            }
        }
        {
            // Wakers, then tables: nothing takes the two the other way.
            let registered = self.wakers.lock();
            wakers.extend(registered.iter().map(|(_, wake)| Arc::clone(wake)));
            let mut tables = self.tables.lock();
            let publication = self.published.load(Ordering::Relaxed) + 1;
            match tables.iter_mut().find(|(known, ..)| *known == face) {
                Some(entry) => *entry = (face, table, publication),
                None => tables.push((face, table, publication)),
            }
            self.published.store(publication, Ordering::Release);
        }
        #[cfg(test)]
        self.shown_at.store(
            crate::glyph_bounds::tests::allocations() + 1,
            Ordering::Release,
        );
        // Called outside the lock, so a waker can never deadlock against the
        // board.
        for wake in wakers.drain(..) {
            wake();
        }
    }

    /// Add the worker's allocations since its last table showed (or since
    /// the last call) to `after_shown`.
    #[cfg(test)]
    fn count_after_shown(&self) {
        let now = crate::glyph_bounds::tests::allocations() + 1;
        let shown = self.shown_at.load(Ordering::Acquire);
        if shown != 0 {
            self.after_shown.fetch_add(now - shown, Ordering::AcqRel);
            self.shown_at.store(now, Ordering::Release);
        }
    }

    fn register_waker(&self, existing: Option<u64>, wake: WakeCallback) -> u64 {
        let mut wakers = self.wakers.lock();
        if let Some(id) = existing
            && let Some(slot) = wakers.iter_mut().find(|(k, _)| *k == id)
        {
            slot.1 = wake;
            return id;
        }
        let id = self.next_waker_id.fetch_add(1, Ordering::Relaxed);
        wakers.push((id, wake));
        id
    }

    fn unregister_waker(&self, id: u64) {
        self.wakers.lock().retain(|(k, _)| *k != id);
    }
}

/// A library's numeric tables and the worker that proves them.
pub(crate) struct NumericStore {
    board: Arc<Board>,
    /// The worker's queue and thread, made on the first declaration (`None`
    /// if spawning the worker thread failed). The worker stops once the
    /// store (the library and every engine built from it) is gone.
    worker: std::sync::OnceLock<Option<Worker>>,
}

/// The worker's queue, and its thread, which a request unparks.
struct Worker {
    send: std::sync::mpsc::Sender<Job>,
    thread: std::thread::Thread,
}

impl Drop for NumericStore {
    /// Close the worker's queue, then unpark it: it waits parked, so a
    /// closed queue alone would not wake it, and it stops once it finds the
    /// queue closed and empty.
    fn drop(&mut self) {
        if let Some(Some(worker)) = self.worker.take() {
            drop(worker.send);
            worker.thread.unpark();
        }
    }
}

impl std::fmt::Debug for NumericStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NumericStore")
            .field("published", &self.board.published.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl NumericStore {
    /// A store with no table and no worker.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            board: Arc::default(),
            worker: std::sync::OnceLock::new(),
        })
    }

    /// Hand `face` to the worker unless it already has it. Returns `false` if
    /// the worker thread could not start or stopped receiving jobs.
    fn request(&self, fonts: &CosmicFontSystem, face: FaceKey, spec: FontSpec) -> bool {
        let Some(worker) = self
            .worker
            .get_or_init(|| spawn_worker(&self.board, fonts.db().clone(), fonts.locale()))
            .as_ref()
        else {
            return false;
        };
        // Sent under the lock (the channel never blocks): a mark's job for
        // this face, which another engine may send once the face is on the
        // list, reaches the worker after the face's own.
        let mut requested = self.board.requested.lock();
        if requested.iter().any(|(known, _)| *known == face) {
            return true;
        }
        let job = Job {
            face,
            spec,
            mark: None,
        };
        if worker.send.send(job).is_err() {
            return false;
        }
        worker.thread.unpark();
        requested.push((face, 0));
        true
    }

    /// Hand the mark at code index `mark` of `face`, which [`Self::request`]
    /// handed on before, to the worker unless it already has it. Returns
    /// `false` if the worker is gone.
    fn request_mark(&self, face: FaceKey, spec: FontSpec, mark: usize) -> bool {
        let Some(Some(worker)) = self.worker.get() else {
            return false;
        };
        // Under the lock, as the face's job: a mark is marked asked only
        // once its job is on its way.
        let mut requested = self.board.requested.lock();
        let Some((_, marks)) = requested.iter_mut().find(|(known, _)| *known == face) else {
            return false;
        };
        if *marks & (1 << mark) != 0 {
            return true;
        }
        #[allow(clippy::cast_possible_truncation)]
        let job = Job {
            face,
            spec,
            mark: Some(mark as u8),
        };
        if worker.send.send(job).is_err() {
            return false;
        }
        worker.thread.unpark();
        *marks |= 1 << mark;
        true
    }

    /// Fail the marks' probe strings `plant` returns `true` for, on the
    /// worker (`None`: fail none).
    #[cfg(test)]
    pub(crate) fn plant(&self, plant: Option<fn(&[u8]) -> bool>) {
        *self.board.plant.lock() = plant;
    }

    /// Hold the worker before its next publication until `barrier` is
    /// waited on once more.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn hold(&self, barrier: Option<Arc<std::sync::Barrier>>) {
        *self.board.hold.lock() = barrier;
    }

    /// The tables published: one per face proved.
    #[cfg(test)]
    pub(crate) fn proofs(&self) -> usize {
        self.board.tables.lock().len()
    }

    /// Whether the background worker has begun proving at least one job.
    #[cfg(any(test, feature = "counters"))]
    pub(crate) fn prove_started(&self) -> bool {
        self.board.prove_started.load(Ordering::Acquire)
    }

    /// Whether the background worker thread is currently alive.
    #[cfg(any(test, feature = "counters"))]
    pub(crate) fn worker_alive(&self) -> bool {
        self.board.worker_alive.load(Ordering::Acquire)
    }
}

/// Poll `ready` until it yields `Some(T)` on a worker-path test (F-419;
/// shared with other crates' tests through
/// `testing::wait_for_numeric_worker`, batch 35).
///
/// Counts active 2 ms sleep ticks (immune to `SIGSTOP` quiet fences) and only
/// starts the proof-execution budget once the worker has actually begun
/// proving (`NumericStore::prove_started`), so macOS `QOS_CLASS_UTILITY`
/// queue starvation under heavy compile load never trips a false timeout.
#[cfg(any(test, feature = "counters"))]
pub(crate) fn wait_for_worker<T>(
    library: &crate::FontLibrary,
    mut ready: impl FnMut() -> Option<T>,
    what: &str,
) -> T {
    const PROOF_TICKS: u32 = 60_000; // ~2 min of active un-SIGSTOPped ticks after proof start
    const QUEUE_TICKS: u32 = 300_000; // ~10 min active backstop if a worker never starts
    let store = library.numeric_store();
    let mut queued_ticks = 0_u32;
    let mut proof_ticks = 0_u32;
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(
            store.worker_alive() || store.prove_started(),
            "{what}: numeric worker thread exited before publishing"
        );
        if store.prove_started() {
            proof_ticks += 1;
            assert!(proof_ticks < PROOF_TICKS, "{what}");
        } else {
            queued_ticks += 1;
            assert!(queued_ticks < QUEUE_TICKS, "{what} (worker never started)");
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Clears [`Board::worker_alive`] if the test worker exits or panics. The
/// worker's first local, it drops after the rest (its queue is dropped by
/// hand before them), so the lib tests count the worker's allocations up to
/// here first, its teardown included.
#[cfg(any(test, feature = "counters"))]
struct WorkerAliveGuard(Arc<Board>);

#[cfg(any(test, feature = "counters"))]
impl Drop for WorkerAliveGuard {
    fn drop(&mut self) {
        #[cfg(test)]
        self.0.count_after_shown();
        self.0.worker_alive.store(false, Ordering::Release);
    }
}

/// Start the worker on its own font system over `db`.
fn spawn_worker(board: &Arc<Board>, db: fontdb::Database, locale: &str) -> Option<Worker> {
    let (send, receive) = std::sync::mpsc::channel::<Job>();
    let worker_board = Arc::clone(board);
    let locale = locale.to_owned();
    #[cfg(any(test, feature = "counters"))]
    board.worker_alive.store(true, Ordering::Release);
    let spawned = std::thread::Builder::new()
        .name(NUMERIC_THREAD.to_owned())
        .spawn(move || {
            #[cfg(any(test, feature = "counters"))]
            let _alive = WorkerAliveGuard(Arc::clone(&worker_board));
            let utility_qos = qos::set_current_thread_utility();
            let mut fonts = CosmicFontSystem::new_with_locale_and_db(locale, db);
            // The wake list each publication fills and empties, kept from one
            // to the next.
            let mut wakers = Vec::new();
            // Each face proved, its latest table and the walk's glyphs:
            // a mark's proof starts from them.
            let mut proved: Vec<(FaceKey, NumericFace, [u16; CODES_LEN])> = Vec::new();
            loop {
                match receive.try_recv() {
                    Ok(job) => {
                        #[cfg(test)]
                        worker_board.count_after_shown();
                        #[cfg(any(test, feature = "counters"))]
                        worker_board.prove_started.store(true, Ordering::Release);
                        let table = match job.mark {
                            None => {
                                let (table, glyphs) = prove(&mut fonts, job, utility_qos);
                                proved.push((job.face, table, glyphs));
                                table
                            }
                            Some(mark) => {
                                let Some((_, table, glyphs)) =
                                    proved.iter_mut().find(|(face, ..)| *face == job.face)
                                else {
                                    continue;
                                };
                                if table.mark(super::NUMERIC_CODES[usize::from(mark)])
                                    != MarkStatus::Pending
                                {
                                    continue;
                                }
                                #[cfg(test)]
                                let plant = (*worker_board.plant.lock()).unwrap_or(|_| false);
                                #[cfg(not(test))]
                                let plant = |_: &[u8]| false;
                                *table = prove_mark(
                                    &mut fonts,
                                    (job.face, job.spec),
                                    table,
                                    usize::from(mark),
                                    glyphs[usize::from(mark)],
                                    &plant,
                                );
                                *table
                            }
                        };
                        worker_board.publish(job.face, Arc::new(table), &mut wakers);
                    }
                    // Nothing queued: park until a request or the store's drop
                    // unparks it (a wake that comes first makes the park
                    // return at once). Parking allocates nothing; a blocking
                    // `recv` allocates at its first wait.
                    Err(TryRecvError::Empty) => {
                        #[cfg(test)]
                        {
                            worker_board.count_after_shown();
                            let shown = worker_board.published.load(Ordering::Acquire);
                            worker_board.waited_after.store(shown, Ordering::Release);
                        }
                        std::thread::park();
                    }
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            // Before the guard, which counts the worker's teardown in the
            // lib tests: a captured queue would drop after it.
            drop(receive);
        });
    match spawned {
        Ok(handle) => Some(Worker {
            send,
            thread: handle.thread().clone(),
        }),
        Err(error) => {
            #[cfg(any(test, feature = "counters"))]
            board.worker_alive.store(false, Ordering::Release);
            tracing::warn!(%error, "no numeric worker: numerics keep the normal shaper");
            None
        }
    }
}

/// Prove `job`'s face: the static walk, then the probe, then the accepted
/// set ([`probe::accept`]); with the walk's glyphs, which its marks' proofs
/// check.
fn prove(
    fonts: &mut CosmicFontSystem,
    job: Job,
    utility_qos: bool,
) -> (NumericFace, [u16; CODES_LEN]) {
    prove_walked(fonts, job.face, job.spec, utility_qos, &|_| false)
}

/// The style a face's probe shapes in: `spec`'s, numeric, single-line, at
/// the face's units per em.
fn probe_style(spec: FontSpec, units_per_em: u16) -> TextStyle {
    let mut style: TextStyle = spec.text_style();
    style.shape.shaping = TextShaping::Numeric;
    // The styles a table serves are single-line (`key_for`).
    style.shape.max_lines = 1;
    style.font_size = f32::from(units_per_em);
    style
}

/// Prove the mark at code index `mark` of `face`, as `spec` draws it, for
/// `table`, the face's latest table, whose walk gave the mark the glyph
/// `predicted` ([`probe::accept_mark`]). `plant` fails the strings it
/// returns `true` for.
pub(crate) fn prove_mark(
    fonts: &mut CosmicFontSystem,
    (face, spec): (FaceKey, FontSpec),
    table: &NumericFace,
    mark: usize,
    predicted: u16,
    plant: &dyn Fn(&[u8]) -> bool,
) -> NumericFace {
    debug_assert!((ALPHABET_LEN..CODES_LEN).contains(&mark));
    let key = NumericKey {
        face,
        flags: CacheKeyFlags::empty(),
    };
    let started = Instant::now();
    let font = fonts.get_font(face.id, fontdb::Weight(spec.weight.to_numeric()));
    let Some(font) = font else {
        let proof = table.proof();
        return table.with_mark(mark, None, proof);
    };
    let style = probe_style(spec, font.metrics().units_per_em);
    let proved = probe::accept_mark(fonts, key, &style, table, mark, predicted, plant);
    let mut cost = proved.cost();
    cost.marks += started.elapsed();
    proved.with_cost(cost)
}

/// [`prove`], with `plant` failing the probe strings it returns `true`
/// for (the planted-failure test).
#[cfg(test)]
pub(crate) fn prove_with(
    fonts: &mut CosmicFontSystem,
    face: FaceKey,
    spec: FontSpec,
    utility_qos: bool,
    plant: &dyn Fn(&[u8]) -> bool,
) -> NumericFace {
    prove_walked(fonts, face, spec, utility_qos, plant).0
}

/// [`prove`], with `plant` failing the probe strings it returns `true`
/// for (the planted-failure tests), and the walk's glyphs.
pub(crate) fn prove_walked(
    fonts: &mut CosmicFontSystem,
    face: FaceKey,
    spec: FontSpec,
    utility_qos: bool,
    plant: &dyn Fn(&[u8]) -> bool,
) -> (NumericFace, [u16; CODES_LEN]) {
    let key = NumericKey {
        face,
        flags: CacheKeyFlags::empty(),
    };
    let started = Instant::now();
    // At the asked weight, as the probe's shapes open it: a static face's
    // key carries its own weight (F-712), and opening the face at that
    // weight too would build its font twice.
    let font = fonts.get_font(face.id, fontdb::Weight(spec.weight.to_numeric()));
    let index = fonts.db().face(face.id).map(|info| info.index);
    let no_glyphs = [0; CODES_LEN];
    let (Some(font), Some(index)) = (font, index) else {
        let proof = ProofDigest {
            fail_closed: Some(super::FailClosed::NoFace),
            ..ProofDigest::default()
        };
        return (NumericFace::rejecting(key, proof), no_glyphs);
    };
    if ColorClass::of(&font.as_swash()) != ColorClass::None {
        let proof = ProofDigest {
            fail_closed: Some(super::FailClosed::ColorFace),
            ..ProofDigest::default()
        };
        return (NumericFace::rejecting(key, proof), no_glyphs);
    }
    let loaded = Instant::now();
    let report = walk(
        font.data(),
        index,
        font.shaper().coords(),
        &WalkFeatures::numeric(),
    );
    let walked = Instant::now();
    let style = probe_style(spec, font.metrics().units_per_em);
    let table = probe::accept(fonts, key, &style, &report, plant);
    let cost = ProofCost {
        face: loaded - started,
        walk: walked - loaded,
        probe: walked.elapsed(),
        marks: std::time::Duration::ZERO,
        utility_qos,
    };
    (
        table.with_walk_marks(report.marks).with_cost(cost),
        report.glyphs,
    )
}

/// One engine's view of its library's numeric tables.
#[derive(Debug)]
pub(crate) struct NumericTables {
    store: Arc<NumericStore>,
    /// The store's board, held directly so the frame-start check is one
    /// pointer load ahead of the atomic, not two.
    board: Arc<Board>,
    /// The board's count when this engine last drained it.
    seen: usize,
    /// The engine's copies, one per declared key whose face has landed,
    /// each with whether its characters' outlines were scaled for an
    /// underlined style ([`Self::take_unscaled`]) and the publication it
    /// came from.
    tables: Vec<(NumericKey, NumericFace, bool, usize)>,
    /// The marks this engine asked for ([`Self::request_mark`]), by key.
    asked: Vec<(NumericKey, u32)>,
    /// Whether a mark asked for is not decided in this engine's copy: the
    /// frame-start check stays on until it is.
    outstanding: bool,
    /// The numeric specs this engine prewarmed, with their keys.
    declared: Vec<(FontSpec, NumericKey)>,
    /// Distinct [`NumericKey`] count across [`Self::declared`]: once
    /// `tables.len() == unique_keys`, [`Self::pending`] short-circuits with
    /// zero atomic loads even when multiple specs share one key.
    unique_keys: usize,
    /// Optional waker registration id in [`Board::wakers`], removed on drop.
    waker_id: Option<u64>,
    /// The library's face table and its tag, which a copy's glyph keys
    /// name its face by.
    faces: Arc<FaceTable>,
    tag: u32,
}

impl Drop for NumericTables {
    fn drop(&mut self) {
        if let Some(id) = self.waker_id.take() {
            self.board.unregister_waker(id);
        }
    }
}

impl NumericTables {
    /// An engine's view of `store`, with nothing declared, for the library
    /// whose face table is `faces`, tagged `tag`.
    pub(crate) fn new(store: &Arc<NumericStore>, faces: &Arc<FaceTable>, tag: u32) -> Self {
        Self {
            store: Arc::clone(store),
            board: Arc::clone(&store.board),
            seen: 0,
            tables: Vec::new(),
            asked: Vec::new(),
            outstanding: false,
            declared: Vec::new(),
            unique_keys: 0,
            waker_id: None,
            faces: Arc::clone(faces),
            tag,
        }
    }

    /// Register (or replace) the wake callback invoked when the library's
    /// numeric worker publishes a new table. Unregistered on drop.
    pub(crate) fn set_waker(&mut self, wake: WakeCallback) {
        let id = self.board.register_waker(self.waker_id, wake);
        self.waker_id = Some(id);
    }

    /// Declare the numeric `spec`, which resolved to `face` in `fonts`,
    /// and have its face proved. Returns `true` when the declaration is live
    /// against an active worker (and `false` if the worker could not start).
    pub(crate) fn declare(
        &mut self,
        fonts: &CosmicFontSystem,
        spec: FontSpec,
        face: FaceKey,
    ) -> bool {
        if !self.store.request(fonts, face, spec) {
            return false;
        }
        // A spec declared before changes nothing: say so, so the engine's
        // declared generation (and the window's late-prewarm re-measure)
        // moves only for a new spec.
        if self.declared.iter().any(|(known, _)| *known == spec) {
            return false;
        }
        let key = NumericKey::of(fonts, face, spec.style);
        let key_known = self.declared.iter().any(|(_, known)| *known == key);
        self.declared.push((spec, key));
        if !key_known {
            self.unique_keys += 1;
            // Room for every declared key's table, so the frame a table
            // lands on allocates nothing for the list (the rasterizer's
            // outline buffers may grow there, as the engine's drain says).
            self.tables
                .reserve(self.unique_keys.saturating_sub(self.tables.len()));
        }
        // A face another engine had proved landed before this declaration:
        // the next drain reads the whole board again.
        self.seen = usize::MAX;
        true
    }

    /// The key of `style`'s table: a single-line numeric style with no
    /// letter spacing whose spec this engine declared.
    pub(crate) fn key_for(&self, style: &TextStyle) -> Option<NumericKey> {
        // A table lays a string out on one line with the glyph chain's edge
        // as its width, which only a single-line shape is bit for bit.
        if style.shape.shaping != TextShaping::Numeric
            || style.shape.letter_spacing != 0.0
            || style.shape.max_lines != 1
        {
            return None;
        }
        let spec = FontSpec::of(style);
        self.declared
            .iter()
            .find(|(known, _)| *known == spec)
            .map(|(_, key)| *key)
    }

    /// Whether a table landed since the last drain: zero atomic loads once
    /// every declared unique key has landed and every mark asked for is
    /// decided (or when none was declared), and one acquire load while an
    /// unlanded declared table or an undecided mark is pending.
    #[inline]
    pub(crate) fn pending(&self) -> bool {
        (self.tables.len() < self.unique_keys || self.outstanding)
            && self.board.published.load(Ordering::Acquire) != self.seen
    }

    /// Copy the landed tables of the declared keys newer than the copies
    /// held: a new face's, or one a mark's proof replaced. Returns whether
    /// any was new.
    #[cold]
    #[inline(never)]
    pub(crate) fn drain(&mut self) -> bool {
        // The worker holds the lock only to put one table. A frame that
        // finds it held does not wait: `seen` stays behind, so the next
        // frame drains.
        let Some(tables) = self.board.tables.try_lock() else {
            return false;
        };
        let mut landed = false;
        for (face, table, publication) in tables.iter() {
            for (_, key) in &self.declared {
                if key.face != *face {
                    continue;
                }
                let held = self.tables.iter_mut().find(|(known, ..)| known == key);
                if held.as_ref().is_some_and(|held| held.3 >= *publication) {
                    continue;
                }
                let index = self.faces.index_of(face.id).unwrap_or(NO_FACE);
                let copy = table.with_flags(key.flags).placed(self.tag, index);
                // A replaced table scales its outlines again: a mark's are
                // new.
                let entry = (*key, copy, false, *publication);
                match held {
                    Some(held) => *held = entry,
                    None => self.tables.push(entry),
                }
                landed = true;
            }
        }
        // Published under the lock held: the count of what was copied.
        self.seen = self.board.published.load(Ordering::Acquire);
        drop(tables);
        self.outstanding = self.undecided();
        landed
    }

    /// Whether a mark this engine asked for is not decided in its copy.
    fn undecided(&self) -> bool {
        self.asked.iter().any(|&(key, marks)| {
            self.get(key)
                .is_none_or(|table| !table.marks_decided(marks))
        })
    }

    /// What `key`'s table knows of the mark at code index `mark`, asking
    /// the worker to prove it when it is pending and this engine did not
    /// ask yet (the store hands each mark of a face to the worker once). A
    /// mark the worker cannot take is rejected. Cold: a figure the table
    /// refused asks.
    #[cold]
    #[inline(never)]
    pub(crate) fn request_mark(&mut self, key: NumericKey, mark: usize) -> MarkStatus {
        let code = super::NUMERIC_CODES[mark];
        if let Some(status) = self.get(key).map(|table| table.mark(code))
            && status != MarkStatus::Pending
        {
            return status;
        }
        let bit = 1_u32 << mark;
        if self
            .asked
            .iter()
            .any(|&(known, marks)| known == key && marks & bit != 0)
        {
            return MarkStatus::Pending;
        }
        let Some(spec) = self
            .declared
            .iter()
            .find(|(_, known)| *known == key)
            .map(|(spec, _)| *spec)
        else {
            return MarkStatus::Rejected;
        };
        if !self.store.request_mark(key.face, spec, mark) {
            return MarkStatus::Rejected;
        }
        match self.asked.iter_mut().find(|(known, _)| *known == key) {
            Some((_, marks)) => *marks |= bit,
            None => self.asked.push((key, bit)),
        }
        self.outstanding = true;
        MarkStatus::Pending
    }

    /// The table under `key`, once it landed.
    #[inline]
    pub(crate) fn get(&self, key: NumericKey) -> Option<&NumericFace> {
        self.tables
            .iter()
            .find(|(known, ..)| *known == key)
            .map(|(_, table, ..)| table)
    }

    /// The table under `key` when it landed and its characters' outlines
    /// were not scaled yet, which this marks done: the engine scales them
    /// once per table, whatever number of underlined styles draw from it.
    pub(crate) fn take_unscaled(&mut self, key: NumericKey) -> Option<&NumericFace> {
        let (_, table, scaled, _) = self.tables.iter_mut().find(|(known, ..)| *known == key)?;
        (!std::mem::replace(scaled, true)).then_some(&*table)
    }

    /// Whether `key`'s table landed and its characters' outlines were
    /// scaled ([`Self::take_unscaled`]; tests).
    #[cfg(test)]
    pub(crate) fn scaled(&self, key: NumericKey) -> bool {
        self.tables
            .iter()
            .any(|&(known, _, scaled, _)| known == key && scaled)
    }

    /// Forget that `key`'s table's outlines were scaled (tests: what the
    /// scale costs).
    #[cfg(test)]
    pub(crate) fn unmark(&mut self, key: NumericKey) {
        for (known, _, scaled, _) in &mut self.tables {
            if *known == key {
                *scaled = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::wait_for_worker;
    use crate::library::tests::bundled;
    use crate::numeric::tests::otf::Face;
    use crate::prewarm::FontSpec;
    use crate::{TextEngine, TextStyle};

    /// A single-line numeric style in `face`, the kind a table serves.
    fn numeric_in(face: Face) -> TextStyle {
        TextStyle::default()
            .font_family(face.family())
            .font_size(13.0)
            .numeric()
            .max_lines(1)
    }

    /// Once a table shows, the worker that proved it allocates nothing more
    /// for it: not for the engines' wake list, not while it waits for the
    /// next face, not when it takes that face, and not as it stops, its
    /// teardown included. Right after the count moves an engine may be
    /// measuring a frame that must not allocate, while a busy machine holds
    /// the utility-QoS worker off the CPU. The worker waits parked: a face asked while it waits still
    /// reaches it, and the store's drop still stops it.
    #[test]
    fn a_shown_table_is_the_workers_last_allocation() {
        let library = bundled()
            .font_data(Face::A.data())
            .font_data(Face::B.data())
            .default_family(Face::A.family())
            .build();
        let board = Arc::clone(&library.numeric_store().board);
        let mut engine = TextEngine::new(&library);
        // A window's engine registers a waker, which each publication calls.
        let woken = Arc::new(AtomicUsize::new(0));
        {
            let woken = Arc::clone(&woken);
            engine.set_numeric_waker(move || {
                woken.fetch_add(1, Ordering::AcqRel);
            });
        }
        let waited_after =
            |tables: usize| (board.waited_after.load(Ordering::Acquire) >= tables).then_some(());

        let _ = engine.style(&numeric_in(Face::A));
        let _ = engine.prewarm(&[FontSpec::of(&numeric_in(Face::A))]);
        wait_for_worker(
            &library,
            || waited_after(1),
            "no wait after the first table",
        );
        assert_eq!(
            woken.load(Ordering::Acquire),
            1,
            "the publication woke the engine"
        );
        // Control: the worker's proof allocated on its own thread before
        // the table showed, so the count sees that thread.
        assert!(
            board.shown_at.load(Ordering::Acquire) > 1,
            "the worker's proof allocated"
        );

        // A second face, asked while the worker waits parked. Its wait counts
        // as queued (the long budget) until the worker starts the proof, as
        // the first face's did: a utility-QoS thread may wait long to run.
        board.prove_started.store(false, Ordering::Release);
        let _ = engine.style(&numeric_in(Face::B));
        let _ = engine.prewarm(&[FontSpec::of(&numeric_in(Face::B))]);
        wait_for_worker(
            &library,
            || waited_after(2),
            "the waiting worker never took the second face",
        );
        assert_eq!(board.published.load(Ordering::Acquire), 2, "two tables");
        assert_eq!(
            woken.load(Ordering::Acquire),
            2,
            "each publication woke the engine once"
        );

        // The store's drop stops the parked worker. Counted in 2 ms sleeps,
        // which a stopped process does not spend; as long as the queued
        // budget, since the worker runs at utility QoS.
        drop(engine);
        drop(library);
        let mut ticks = 0_u32;
        while board.worker_alive.load(Ordering::Acquire) {
            ticks += 1;
            assert!(
                ticks < 300_000,
                "the worker did not stop when its store dropped"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            board.after_shown.load(Ordering::Acquire),
            0,
            "allocations on the worker after a table showed"
        );
    }
}
