//! The UI core of a kui-core window: [`CoreWindow`].

use std::sync::Arc;
use std::time::Instant;

use kui_core::cells::{CellId, Changes, Latest, Rows, Shared, Words};
use kui_core::node::NodeTable;
use kui_core::visits::Visits;
use kui_frame::{ControlFlow, SlotOutcome};
use kui_host::app::wake::{WakeReason, WakeSlot};
use kui_host::app::window_loop::{FrameContext, UiCore};
use kui_host::event::WindowEvent;
use kui_host::graphics::surface::SurfaceFrame;
use kui_records::{DeltaCapacity, FrameDelta};
use kui_render::{DeviceShared, RetainedTarget, WindowConfig, WindowRenderer};

/// Off-thread cells a window's change set holds at once.
pub const CELLS: usize = 1024;

/// Frames in a row a window asks for while its renderer asks for FULL.
///
/// Past them it asks for none until a frame applies with no request, so a
/// renderer that never settles costs no frame every refresh.
pub const RESYNC_ASKS: u32 = 3;

/// The node table's room before it allocates.
const NODES: usize = 4096;
const ROWS: usize = 4096;

/// The frame's records: a shell sized so a steady frame's reset and
/// refill allocate nothing.
const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 256,
    runs: 256,
    edits: 64,
    ids: 256,
};

/// A window's drawable size in device pixels, and its device pixels per
/// point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// Device pixels across.
    pub width: u32,
    /// Device pixels down.
    pub height: u32,
    /// Device pixels per point.
    pub scale: f32,
}

/// What a window shows: the stand-in for the state model's phase runner,
/// which takes its place. A frame calls it once, on the window's UI
/// thread.
pub trait Content: Send + 'static {
    /// Build one frame: read cells through `frame`, change the node table,
    /// count the work, and write the frame's records into its delta.
    /// Returns whether the frame shows anything new; `false` presents
    /// nothing.
    ///
    /// When [`Build::full`] is true the content must write a FULL delta
    /// (everything it shows) and return `true`: the renderer waits for it,
    /// and until a shown frame answers, the glass keeps its last picture.
    fn build(&mut self, frame: &mut Build<'_>) -> bool;
}

impl<F> Content for F
where
    F: FnMut(&mut Build<'_>) -> bool + Send + 'static,
{
    fn build(&mut self, frame: &mut Build<'_>) -> bool {
        self(frame)
    }
}

/// `build` as a window's content: it pins a closure's signature, so
/// `content(|frame| ..)` needs no annotation.
pub const fn content<F>(build: F) -> F
where
    F: FnMut(&mut Build<'_>) -> bool + Send + 'static,
{
    build
}

/// One frame's view of its window ([`Content::build`]).
pub struct Build<'a> {
    nodes: &'a mut NodeTable,
    rows: &'a Rows,
    changed: &'a [CellId],
    visits: &'a mut Visits,
    delta: &'a mut FrameDelta,
    viewport: Viewport,
    edited: bool,
    full: bool,
}

impl Build<'_> {
    /// `cell`'s value as of this frame's drain (on its first read, its
    /// value now): the same on every read in the frame, and in later
    /// frames until the cell is written.
    ///
    /// # Panics
    ///
    /// If `cell` was made against another window's change set.
    pub fn latest<T: Words>(&self, cell: &Latest<T>) -> T {
        self.rows.latest(cell)
    }

    /// `cell`'s publication as of this frame's drain (on its first read,
    /// the current one): the same on every read in the frame, and in later
    /// frames until the cell is written.
    ///
    /// # Panics
    ///
    /// If `cell` was made against another window's change set.
    pub fn shared<'s, T: Send + Sync + 'static>(&'s self, cell: &'s Shared<T>) -> &'s T {
        self.rows.shared(cell)
    }

    /// The cells written since the last frame, in id order.
    pub const fn changed(&self) -> &[CellId] {
        self.changed
    }

    /// The window's node table.
    pub const fn nodes(&self) -> &NodeTable {
        self.nodes
    }

    /// The window's node table, to change.
    pub const fn nodes_mut(&mut self) -> &mut NodeTable {
        self.nodes
    }

    /// The window's visit counts, to count this frame's work in.
    pub const fn visits(&mut self) -> &mut Visits {
        self.visits
    }

    /// The frame's records, empty at the frame's start.
    pub const fn delta(&mut self) -> &mut FrameDelta {
        self.delta
    }

    /// The window's size.
    pub const fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// Whether the window was edited outside a frame since the last one
    /// ([`CoreWindow::edit`]).
    pub const fn edited(&self) -> bool {
        self.edited
    }

    /// Whether this frame must write everything, as a FULL delta: the
    /// window's first shown frame, and the first after the renderer asked
    /// for one (an overflowed delta, lost slab contents).
    pub const fn full(&self) -> bool {
        self.full
    }
}

/// A drawable a frame's retained target is copied onto ([`UiCore::encode`]).
pub trait Blit {
    /// Copy `target` onto the drawable.
    fn blit(&mut self, target: &RetainedTarget);
}

impl Blit for SurfaceFrame {
    fn blit(&mut self, target: &RetainedTarget) {
        let (width, height) = target.size();
        self.encoder.copy_texture_to_texture(
            target.texture().as_image_copy(),
            self.texture.as_image_copy(),
            wgpu::Extent3d {
                width: width.min(self.texture.width()),
                height: height.min(self.texture.height()),
                depth_or_array_layers: 1,
            },
        );
    }
}

/// The headless surface's drawable: there is nothing to copy onto.
impl Blit for () {
    fn blit(&mut self, _target: &RetainedTarget) {}
}

/// A window's renderer and the retained target it draws into.
pub struct Drawing {
    shared: Arc<DeviceShared>,
    renderer: WindowRenderer,
    target: RetainedTarget,
}

impl Drawing {
    /// A renderer with `config`'s capacities and a target of `viewport`'s
    /// size, on `shared`'s device.
    pub fn new(shared: &Arc<DeviceShared>, config: WindowConfig, viewport: Viewport) -> Self {
        Self {
            shared: Arc::clone(shared),
            renderer: WindowRenderer::new(shared, config),
            target: RetainedTarget::new(shared, viewport.width, viewport.height),
        }
    }

    /// The retained target.
    pub const fn target(&self) -> &RetainedTarget {
        &self.target
    }

    /// The target's pixels (B, G, R, A: sRGB-encoded, rows packed) once
    /// every frame so far has drawn. Measurement only: it allocates and
    /// blocks.
    pub fn read_pixels(&self) -> Vec<u8> {
        self.target.read_pixels(&self.shared)
    }
}

impl std::fmt::Debug for Drawing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drawing")
            .field("target", &self.target.size())
            .finish()
    }
}

/// A kui-core window's UI core. See the crate doc.
pub struct CoreWindow<C> {
    nodes: NodeTable,
    changes: Changes,
    /// The window's one row table over `changes`.
    rows: Rows,
    /// The cells a frame's drain reported, kept for the next frame.
    changed: Vec<CellId>,
    visits: Visits,
    delta: FrameDelta,
    viewport: Viewport,
    content: C,
    drawing: Option<Drawing>,
    /// Edited outside a frame since the last one.
    edited: bool,
    /// The next frame writes everything: no shown frame yet, or the
    /// renderer asked for a FULL delta and no shown frame has answered.
    full: bool,
    /// The renderer asked for a FULL delta: the loop is asked for one
    /// frame ([`UiCore::next_wake`]).
    resync: bool,
    /// Frames in a row whose apply or render asked for a FULL delta.
    resync_run: u32,
    /// The loop asked for a frame the content knows nothing of (a redraw,
    /// a resize, an un-occlusion, a failed acquire's retry): the next
    /// build presents the retained target even when the content shows
    /// nothing new.
    repaint_owed: bool,
    builds: u64,
    clean: u64,
}

impl<C: Content> CoreWindow<C> {
    /// A window of `viewport`'s size showing `content`, whose cell writes
    /// wake `wake` (the window loop's slot), drawing with `drawing` when
    /// it has one. Its first frame writes everything.
    pub fn new(
        viewport: Viewport,
        wake: &Arc<WakeSlot>,
        content: C,
        drawing: Option<Drawing>,
    ) -> Self {
        let wake = Arc::clone(wake);
        // A cell write is new paint until the phase runner maps cells to
        // lanes.
        let changes = Changes::new(CELLS, move || wake.signal(WakeReason::PAINT));
        Self {
            nodes: NodeTable::with_capacity(NODES, ROWS),
            changed: Vec::with_capacity(changes.capacity()),
            rows: Rows::new(&changes),
            changes,
            visits: Visits::ZERO,
            delta: FrameDelta::with_capacity(DELTA),
            viewport,
            content,
            drawing,
            edited: false,
            full: true,
            resync: false,
            resync_run: 0,
            repaint_owed: false,
            builds: 0,
            clean: 0,
        }
    }

    /// The window's change set: its off-thread cells are made against it
    /// (`Latest::new(window.changes(), ..)`).
    pub const fn changes(&self) -> &Changes {
        &self.changes
    }

    /// The window's node table.
    pub const fn nodes(&self) -> &NodeTable {
        &self.nodes
    }

    /// The window's node table, to change outside a frame; see
    /// [`Self::edit`].
    pub const fn nodes_mut(&mut self) -> &mut NodeTable {
        &mut self.nodes
    }

    /// Mark the window edited outside a frame: the next frame's
    /// [`Build::edited`]. Whoever edits also asks the loop for that frame.
    pub const fn edit(&mut self) {
        self.edited = true;
    }

    /// The content.
    pub const fn content(&self) -> &C {
        &self.content
    }

    /// The content, to change outside a frame.
    pub const fn content_mut(&mut self) -> &mut C {
        &mut self.content
    }

    /// The window's visit counts since it was made.
    pub const fn visits(&self) -> Visits {
        self.visits
    }

    /// The window's size.
    pub const fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// The renderer and its target, when the window draws.
    pub const fn drawing(&self) -> Option<&Drawing> {
        self.drawing.as_ref()
    }

    /// Frames built so far.
    pub const fn builds(&self) -> u64 {
        self.builds
    }

    /// Frames built that showed nothing new.
    pub const fn clean(&self) -> u64 {
        self.clean
    }

    /// One frame on the UI thread: drain, run the content, apply and
    /// render. Returns whether the loop presents it: the content showed
    /// something new, or a repaint was owed.
    fn frame(&mut self) -> bool {
        let Self {
            nodes,
            rows,
            changed,
            visits,
            delta,
            ..
        } = self;
        rows.take(|id| {
            changed.push(id);
            visits.ingest();
        });
        let mut build = Build {
            nodes,
            rows,
            changed,
            visits,
            delta,
            viewport: self.viewport,
            edited: std::mem::take(&mut self.edited),
            full: self.full,
        };
        let shown = self.content.build(&mut build);
        let mut resync = false;
        if shown && let Some(drawing) = &mut self.drawing {
            let applied = drawing.renderer.apply(&self.delta);
            let drawn = drawing.renderer.render_full(&drawing.target);
            resync = applied.resync_requested || drawn.awaiting_resync;
        }
        // A shown frame answers the FULL duty, unless the renderer asked
        // for another; a clean one leaves it owed.
        if shown {
            self.full = resync;
        }
        self.resync_run = if resync { self.resync_run + 1 } else { 0 };
        self.resync = resync && self.resync_run <= RESYNC_ASKS;
        self.delta.reset();
        self.changed.clear();
        self.builds += 1;
        if !shown {
            self.clean += 1;
        }
        // An owed repaint presents the target as it is: nothing to apply.
        // A shown frame pays it too.
        let owed = std::mem::take(&mut self.repaint_owed);
        shown || owed
    }
}

impl<C, T> UiCore<T> for CoreWindow<C>
where
    C: Content,
    T: Blit,
{
    /// Window events change no content yet: the scheduler times input
    /// itself, and the window keeps its size and hit-tests nothing. The
    /// events the loop answers with a frame (a redraw, a resize, an
    /// un-occlusion) owe a repaint of the retained target. Every
    /// un-occlusion owes one, whatever the window knew of its cover: one
    /// the loop already knew of asks for no frame, and the next frame
    /// presents once more than it needed to.
    fn event(&mut self, event: &WindowEvent, _now: Instant) -> bool {
        match *event {
            WindowEvent::RedrawRequested
            | WindowEvent::Resized { .. }
            | WindowEvent::ScaleFactorChanged { .. }
            | WindowEvent::Occluded { occluded: false } => self.repaint_owed = true,
            _ => {}
        }
        false
    }

    /// One frame while the renderer waits for a FULL delta, for at most
    /// [`RESYNC_ASKS`] frames in a row.
    fn next_wake(&mut self, _now: Instant) -> ControlFlow {
        if self.resync {
            ControlFlow::Continue
        } else {
            ControlFlow::Break
        }
    }

    fn build(&mut self, _frame: &FrameContext) -> bool {
        self.frame()
    }

    /// The frame was drawn into the retained target but never reached the
    /// glass: the loop's retry frame must present it.
    fn skipped(&mut self, _frame_id: u64, _outcome: SlotOutcome) {
        self.repaint_owed = true;
    }

    fn encode(&mut self, target: &mut T) {
        if let Some(drawing) = &self.drawing {
            target.blit(&drawing.target);
        }
    }
}

impl<C> std::fmt::Debug for CoreWindow<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreWindow")
            .field("nodes", &self.nodes)
            .field("viewport", &self.viewport)
            .field("builds", &self.builds)
            .field("clean", &self.clean)
            .finish()
    }
}
