//! The UI core of a kui-core window: [`CoreWindow`].

use std::sync::Arc;
use std::time::Instant;

use kui_core::cells::{CellId, Changes, Latest, Pins, Shared, Words};
use kui_core::node::NodeTable;
use kui_core::visits::Visits;
use kui_host::app::wake::{WakeReason, WakeSlot};
use kui_host::app::window_loop::{FrameContext, UiCore};
use kui_host::event::WindowEvent;
use kui_host::graphics::surface::SurfaceFrame;
use kui_records::{DeltaCapacity, FrameDelta};
use kui_render::{DeviceShared, RetainedTarget, WindowConfig, WindowRenderer};

/// Off-thread cells a window's change set holds at once.
pub const CELLS: usize = 1024;

/// Distinct cells one frame may read.
pub const PINS: usize = 256;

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

/// What a window shows: the stand-in for the state model's phase runner
/// (S4), which takes its place. A frame calls it once, on the window's UI
/// thread.
pub trait Content: Send + 'static {
    /// Build one frame: read cells through `frame`, change the node table,
    /// count the work, and write the frame's records into its delta (a
    /// FULL delta when [`Build::full`]). Returns whether the frame shows
    /// anything new; `false` presents nothing.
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
    pins: &'a Pins,
    changed: &'a [CellId],
    visits: &'a mut Visits,
    delta: &'a mut FrameDelta,
    viewport: Viewport,
    edited: bool,
    full: bool,
}

impl Build<'_> {
    /// `cell`'s value for this frame: the same copy on every read in it.
    ///
    /// # Panics
    ///
    /// Past [`PINS`] distinct cells in one frame.
    pub fn latest<T: Words>(&self, cell: &Latest<T>) -> T {
        self.pins.latest(cell)
    }

    /// `cell`'s publication for this frame: the same one on every read in
    /// it.
    ///
    /// # Panics
    ///
    /// Past [`PINS`] distinct cells in one frame.
    pub fn shared<T: Send + Sync + 'static>(&self, cell: &Shared<T>) -> &T {
        self.pins.shared(cell)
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
    /// window's first.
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
    pins: Pins,
    /// The cells a frame's drain reported, kept for the next frame.
    changed: Vec<CellId>,
    visits: Visits,
    delta: FrameDelta,
    viewport: Viewport,
    content: C,
    drawing: Option<Drawing>,
    /// Edited outside a frame since the last one.
    edited: bool,
    /// The next frame writes everything.
    full: bool,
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
        // A cell write is new paint until S4 maps cells to lanes.
        let changes = Changes::new(CELLS, move || wake.signal(WakeReason::PAINT));
        Self {
            nodes: NodeTable::with_capacity(NODES, ROWS),
            changed: Vec::with_capacity(changes.capacity()),
            changes,
            pins: Pins::new(PINS),
            visits: Visits::ZERO,
            delta: FrameDelta::with_capacity(DELTA),
            viewport,
            content,
            drawing,
            edited: false,
            full: true,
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
    /// render. Returns whether it shows anything new.
    fn frame(&mut self) -> bool {
        let Self {
            nodes,
            changes,
            pins,
            changed,
            visits,
            delta,
            ..
        } = self;
        changes.take(|id| {
            changed.push(id);
            visits.ingest();
        });
        let mut build = Build {
            nodes,
            pins,
            changed,
            visits,
            delta,
            viewport: self.viewport,
            edited: std::mem::take(&mut self.edited),
            full: std::mem::take(&mut self.full),
        };
        let shown = self.content.build(&mut build);
        if shown && let Some(drawing) = &mut self.drawing {
            drawing.renderer.apply(&self.delta);
            drawing.renderer.render_full(&drawing.target);
        }
        self.delta.reset();
        self.pins.clear();
        self.changed.clear();
        self.builds += 1;
        if !shown {
            self.clean += 1;
        }
        shown
    }
}

impl<C, T> UiCore<T> for CoreWindow<C>
where
    C: Content,
    T: Blit,
{
    /// Window events change nothing yet: the scheduler times input itself,
    /// a resize is S6's and hit testing S9's.
    fn event(&mut self, _event: &WindowEvent, _now: Instant) -> bool {
        false
    }

    fn build(&mut self, _frame: &FrameContext) -> bool {
        self.frame()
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
