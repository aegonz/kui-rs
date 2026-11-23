//! Where numeric tables are proved and how they reach the engines.
//!
//! A [`FontLibrary`](crate::FontLibrary) holds one [`NumericStore`], which
//! every engine built from it shares. An engine declares a numeric style
//! when it prewarms it ([`NumericTables::declare`]); the store hands the
//! face to its worker, a thread of its own ([`NUMERIC_THREAD`], started on
//! the first declaration, at utility QoS: the proof is work done ahead of
//! need, and no frame waits on it). The worker proves each face once, for
//! every engine of the library, and publishes the table on the store's
//! board: it appends the table under the board's lock, then raises the
//! board's count of published tables.
//!
//! An engine checks that count at frame start ([`NumericTables::pending`]):
//! one atomic load and a compare when nothing landed. Only when the count
//! moved does it try the lock, never waiting on it, and copy the new
//! tables ([`NumericTables::drain`]). Until a face's table lands, its numerics
//! take the normal shaper. Reading a table is a scan of the engine's own
//! few tables: no lock, no atomic and no allocation.
//!
//! The engine's files may hold no lock, atomic or clock
//! (`engine_api_gate`), so all three live here.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use cosmic_text::{CacheKeyFlags, FontSystem as CosmicFontSystem};

use super::walk::{WalkFeatures, walk};
use super::{NumericFace, ProofCost, ProofDigest, probe};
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
/// to shape the probe in.
#[derive(Clone, Copy, Debug)]
struct Job {
    face: FaceKey,
    spec: FontSpec,
}

/// The tables proved for one library, shared by the worker and every
/// engine built from the library.
#[derive(Debug, Default)]
struct Board {
    /// The length of `tables`, raised after each push: an engine whose
    /// count is behind takes the lock.
    published: AtomicUsize,
    /// Every table proved, in the order they landed; never shrinks.
    tables: parking_lot::Mutex<Vec<(FaceKey, Arc<NumericFace>)>>,
    /// The faces handed to the worker, so each is proved once.
    requested: parking_lot::Mutex<Vec<FaceKey>>,
    /// Tests hold the worker here before it publishes.
    #[cfg(test)]
    hold: parking_lot::Mutex<Option<Arc<std::sync::Barrier>>>,
}

impl Board {
    fn publish(&self, face: FaceKey, table: Arc<NumericFace>) {
        #[cfg(test)]
        {
            let hold = self.hold.lock().clone();
            if let Some(barrier) = hold {
                barrier.wait();
            }
        }
        let mut tables = self.tables.lock();
        tables.push((face, table));
        self.published.store(tables.len(), Ordering::Release);
    }
}

/// A library's numeric tables and the worker that proves them.
pub(crate) struct NumericStore {
    board: Arc<Board>,
    /// The worker's queue, made on the first declaration. The worker stops
    /// once the store (the library and every engine built from it) is gone.
    worker: std::sync::OnceLock<std::sync::mpsc::Sender<Job>>,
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

    /// Hand `face` to the worker unless it already has it. The first call
    /// starts the worker on a clone of `fonts`'s database, whose face ids
    /// are the library's.
    fn request(&self, fonts: &CosmicFontSystem, face: FaceKey, spec: FontSpec) {
        {
            let mut requested = self.board.requested.lock();
            if requested.contains(&face) {
                return;
            }
            requested.push(face);
        }
        let worker = self
            .worker
            .get_or_init(|| spawn_worker(&self.board, fonts.db().clone(), fonts.locale()));
        // A worker that could not start drops its queue: the send fails,
        // and the face keeps the normal shaper.
        let _ = worker.send(Job { face, spec });
    }

    /// Hold the worker before its next publication until `barrier` is
    /// waited on once more.
    #[cfg(test)]
    pub(crate) fn hold(&self, barrier: Option<Arc<std::sync::Barrier>>) {
        *self.board.hold.lock() = barrier;
    }

    /// The tables published: one per face proved.
    #[cfg(test)]
    pub(crate) fn proofs(&self) -> usize {
        self.board.tables.lock().len()
    }
}

/// Start the worker on its own font system over `db`.
fn spawn_worker(
    board: &Arc<Board>,
    db: fontdb::Database,
    locale: &str,
) -> std::sync::mpsc::Sender<Job> {
    let (send, receive) = std::sync::mpsc::channel::<Job>();
    let board = Arc::clone(board);
    let locale = locale.to_owned();
    let spawned = std::thread::Builder::new()
        .name(NUMERIC_THREAD.to_owned())
        .spawn(move || {
            let utility_qos = qos::set_current_thread_utility();
            let mut fonts = CosmicFontSystem::new_with_locale_and_db(locale, db);
            while let Ok(job) = receive.recv() {
                let table = prove(&mut fonts, job, utility_qos);
                board.publish(job.face, Arc::new(table));
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "no numeric worker: numerics keep the normal shaper");
    }
    send
}

/// Prove `job`'s face: the static walk, then the probe, then the accepted
/// set ([`probe::accept`]).
fn prove(fonts: &mut CosmicFontSystem, job: Job, utility_qos: bool) -> NumericFace {
    prove_with(fonts, job.face, job.spec, utility_qos, &|_| false)
}

/// [`prove`], with `plant` failing the probe strings it returns `true`
/// for (the planted-failure test).
pub(crate) fn prove_with(
    fonts: &mut CosmicFontSystem,
    face: FaceKey,
    spec: FontSpec,
    utility_qos: bool,
    plant: &dyn Fn(&[u8]) -> bool,
) -> NumericFace {
    let key = NumericKey {
        face,
        flags: CacheKeyFlags::empty(),
    };
    let started = Instant::now();
    let font = fonts.get_font(face.id, face.weight);
    let index = fonts.db().face(face.id).map(|info| info.index);
    let (Some(font), Some(index)) = (font, index) else {
        return NumericFace::rejecting(
            key,
            ProofDigest {
                fail_closed: Some(super::FailClosed::NoFace),
                ..ProofDigest::default()
            },
        );
    };
    let loaded = Instant::now();
    let report = walk(
        font.data(),
        index,
        font.shaper().coords(),
        &WalkFeatures::numeric(),
    );
    let walked = Instant::now();
    let mut style: TextStyle = spec.text_style();
    style.shape.shaping = TextShaping::Numeric;
    // The styles a table serves are single-line (`key_for`).
    style.shape.max_lines = 1;
    style.font_size = f32::from(font.metrics().units_per_em);
    let table = probe::accept(fonts, key, &style, &report, plant);
    let cost = ProofCost {
        face: loaded - started,
        walk: walked - loaded,
        probe: walked.elapsed(),
        utility_qos,
    };
    table.with_cost(cost)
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
    /// The engine's copies, one per declared key whose face has landed.
    tables: Vec<(NumericKey, NumericFace)>,
    /// The numeric specs this engine prewarmed, with their keys.
    declared: Vec<(FontSpec, NumericKey)>,
    /// The library's face table and its tag, which a copy's glyph keys
    /// name its face by.
    faces: Arc<FaceTable>,
    tag: u32,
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
            declared: Vec::new(),
            faces: Arc::clone(faces),
            tag,
        }
    }

    /// Declare the numeric `spec`, which resolved to `face` in `fonts`,
    /// and have its face proved.
    pub(crate) fn declare(&mut self, fonts: &CosmicFontSystem, spec: FontSpec, face: FaceKey) {
        let key = NumericKey::of(fonts, face, spec.style);
        if !self.declared.iter().any(|(known, _)| *known == spec) {
            self.declared.push((spec, key));
            // Room for every declared key's table, so the frame a table
            // lands on allocates nothing.
            self.tables
                .reserve(self.declared.len().saturating_sub(self.tables.len()));
        }
        self.store.request(fonts, face, spec);
        // A face another engine had proved landed before this declaration:
        // the next drain reads the whole board again.
        self.seen = usize::MAX;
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

    /// Whether a table landed since the last drain: one atomic load.
    #[inline]
    pub(crate) fn pending(&self) -> bool {
        self.board.published.load(Ordering::Acquire) != self.seen
    }

    /// Copy the landed tables of the declared keys. Returns whether any
    /// was new.
    #[cold]
    #[inline(never)]
    pub(crate) fn drain(&mut self) -> bool {
        // The worker holds the lock only to push one table. A frame that
        // finds it held does not wait: `seen` stays behind, so the next
        // frame drains.
        let Some(tables) = self.board.tables.try_lock() else {
            return false;
        };
        let mut landed = false;
        for (face, table) in tables.iter() {
            for (_, key) in &self.declared {
                if key.face == *face && !self.tables.iter().any(|(known, _)| known == key) {
                    let index = self.faces.index_of(face.id).unwrap_or(NO_FACE);
                    let copy = table.with_flags(key.flags).placed(self.tag, index);
                    self.tables.push((*key, copy));
                    landed = true;
                }
            }
        }
        self.seen = tables.len();
        landed
    }

    /// The table under `key`, once it landed.
    #[inline]
    pub(crate) fn get(&self, key: NumericKey) -> Option<&NumericFace> {
        self.tables
            .iter()
            .find(|(known, _)| *known == key)
            .map(|(_, table)| table)
    }
}
