//! A themed window, headless, for the key button's and the feel's tests:
//! a column of keys and swatches read from a model, input in window
//! points, the stored records, a FULL replay to compare windows by, and
//! the replay's pixels rasterized by kui-oracle.

#![allow(dead_code, reason = "each test file uses its own share of the harness")]

use std::collections::BTreeMap;
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, CursorIcon, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text,
};
use kui_core::layout::{EdgeInsets, Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::Lease;
use kui_core::phase::{Action, ActionCx, Body, Config, PaintCx, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_oracle::{Item, OracleFrame, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, FrameDelta, KindId, PaletteEntry, QuadRec, RowLocal, RowResolved,
};
use kui_widgets::{
    Button, ButtonBody, Component, Finish, Interaction, Lay, Look, Part, PartDraw, Root, State,
    Theme, Themes, Ui, Widget, WidgetProps, paint_part,
};

/// The keys' action: a click appends the key's id.
pub type Act = Action<Model, u32>;

/// A key button of the harness.
pub type KeyButton = Button<Act>;

/// The space around the column and between its children, in points: more
/// than any shadow's reach, so a child's pixels are its own.
pub const PAD: f32 = 40.0;
/// A child's size, in points.
pub const W: f32 = 120.0;
pub const H: f32 = 40.0;
/// The window's width, in points.
pub const WIDTH: f32 = W + 2.0 * PAD;

/// A key of the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    pub id: u32,
    pub finish: Finish,
    pub enabled: bool,
}

impl Spec {
    pub const fn new(id: u32) -> Self {
        Self {
            id,
            finish: Finish::Neutral,
            enabled: true,
        }
    }

    pub const fn finish(mut self, finish: Finish) -> Self {
        self.finish = finish;
        self
    }

    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// A part drawn in a fixed state, through `paint_part`: the feel's tests
/// reach every state, selected and blocked included, which no key shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Swatch {
    pub part: Part,
    pub finish: Finish,
    pub state: State,
    pub ring: bool,
}

pub struct SwatchBody;

impl Body for SwatchBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let swatch = rd.widget::<Swatch>();
        let recipe = swatch.look.recipe(rd, swatch.part, swatch.finish);
        let ring = swatch
            .ring
            .then(|| swatch.look.recipe(rd, Part::FOCUS_RING, swatch.finish));
        let size = cx.size();
        let part = PartDraw::new(recipe, swatch.state, [0.0, 0.0, size.width, size.height]);
        let _ink = paint_part(cx, swatch.look, part.ring(ring));
    }
}

impl Widget for Swatch {
    type Body = SwatchBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE
                .records(KindId::Quad, Part::KEY.cap() + Part::FOCUS_RING.cap()),
            ..MountSpec::new(NodeKind::new(2)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> SwatchBody {
        SwatchBody
    }
}

kui_core::state! {
    pub struct Model {
        pub keys: Local<Vec<Spec>>,
        /// Keys named straight in the column: measured loose, by their
        /// layout.
        pub free: Local<Vec<Spec>>,
        pub swatches: Local<Vec<Swatch>>,
        /// Keys named in the column under another look, when there is
        /// one, before the loose keys, which take the column's look.
        pub scoped: Local<(Option<Look>, Vec<Spec>)>,
        /// The ids clicked, in order.
        pub clicks: Local<Vec<u32>>,
    }
}

fn clicked(cx: &mut ActionCx<'_>, st: StateId<Model>, id: u32, (): ()) {
    cx.update(st, |model, marks| {
        model.clicks.edit(marks, |clicks| clicks.push(id))
    });
}

/// The screen: the keys, then the swatches, in a padded column, each in a
/// fixed box.
#[derive(PartialEq)]
pub struct Screen(pub Option<StateId<Model>>);

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.0.expect("attached");
        let model = ui.state(st);
        let keys = ui.read(&model.keys);
        let swatches = ui.read(&model.swatches);
        let fixed = SizedBox::fixed(Size::new(W, H));
        ui.padding(EdgeInsets::all(PAD)).show(|ui| {
            ui.column().gap(PAD).show(|ui| {
                for key in keys {
                    ui.sized(fixed).key(u64::from(key.id)).show(|ui| {
                        let button = Button::new(Action::new(st, key.id, clicked))
                            .finish(key.finish)
                            .enabled(key.enabled);
                        ui.add(button);
                    });
                }
                for (i, &swatch) in swatches.iter().enumerate() {
                    ui.sized(fixed).key(i as u64).show(|ui| {
                        ui.add(swatch);
                    });
                }
                if let (Some(look), keys) = ui.read(&model.scoped) {
                    ui.look(*look, |ui| {
                        for key in keys {
                            ui.sized(fixed).key(u64::from(key.id)).show(|ui| {
                                let button = Button::new(Action::new(st, key.id, clicked))
                                    .finish(key.finish)
                                    .enabled(key.enabled);
                                ui.add(button);
                            });
                        }
                    });
                }
                for key in ui.read(&model.free) {
                    let button = Button::new(Action::new(st, key.id, clicked))
                        .finish(key.finish)
                        .enabled(key.enabled);
                    ui.add(button.key(u64::from(key.id)));
                }
            });
        });
    }
}

pub const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

/// A FULL replay's contents, to compare two windows by: each segment
/// (its id, order key, layer, row and bytes), the rows and the palette.
pub type Contents = (
    Vec<(u32, u64, u8, u32, Vec<u8>)>,
    Vec<(u32, RowLocal)>,
    Vec<(u32, Vec<PaletteEntry>)>,
);

pub struct Window {
    pub phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    pub st: StateId<Model>,
    pub theme: Theme,
    /// The installed themes (`None` for a bare window).
    pub themes: Option<Themes>,
    pub scale: f32,
    rows: usize,
    /// Mirror of node-owned property rows emitted by `Props` passes (`replay`
    /// only emits `origin_row`s).
    row_mirror: BTreeMap<u32, RowLocal>,
}

impl Window {
    /// A window of `keys` and `swatches` under `theme`, at `scale`, its
    /// first frame run. The dashboard catalog is registered with every
    /// installed theme, so a swatch of its parts draws its row.
    pub fn new(theme: &Theme, keys: &[Spec], swatches: &[Swatch], scale: f32) -> Self {
        Self::make(theme, true, keys, swatches, scale, |_, _, _| {})
    }

    /// A window of `keys` whose root keeps the bare look: no theme
    /// installed, its first frame run.
    pub fn bare(theme: &Theme, keys: &[Spec]) -> Self {
        Self::make(theme, false, keys, &[], 1.0, |_, _, _| {})
    }

    /// A window of `keys` under `theme`, with `setup` run on its lease,
    /// its themes and its model after the install and before its first
    /// frame (registrations, switches, scoped keys).
    pub fn with_setup(
        theme: &Theme,
        keys: &[Spec],
        setup: impl FnOnce(&mut Lease<'_>, Themes, StateId<Model>),
    ) -> Self {
        Self::make(theme, true, keys, &[], 1.0, setup)
    }

    fn make(
        theme: &Theme,
        install: bool,
        keys: &[Spec],
        swatches: &[Swatch],
        scale: f32,
        setup: impl FnOnce(&mut Lease<'_>, Themes, StateId<Model>),
    ) -> Self {
        let config = Config {
            nodes: 256,
            rows: 128,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        let rows = keys.len() + swatches.len();
        let height = PAD + rows as f32 * (H + PAD);
        unrooted.set_viewport(
            (WIDTH * scale).ceil() as u32,
            (height * scale).ceil() as u32,
            scale,
        );
        let (st, themes) = {
            let mut lease = unrooted.lease();
            let st = lease.insert_state(|cx| Model {
                keys: cx.local(keys.to_vec()),
                free: cx.local(Vec::new()),
                swatches: cx.local(swatches.to_vec()),
                scoped: cx.local((None, Vec::new())),
                // Room for every test's clicks: a click allocates nothing.
                clicks: cx.local(Vec::with_capacity(1024)),
            });
            let themes = install.then(|| {
                let themes = theme.install_with(&mut lease, &[&kui_widgets::dashboard::CATALOG]);
                setup(&mut lease, themes, st);
                themes
            });
            (st, themes)
        };
        let root = match themes {
            Some(themes) => themes.root(Screen(Some(st))),
            None => Root::new(Screen(Some(st))),
        };
        let phases = unrooted.root(root);
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            st,
            theme: *theme,
            themes,
            scale,
            rows,
            row_mirror: BTreeMap::new(),
        };
        window.frame();
        window
    }

    fn record_rows(&mut self) {
        if self.delta.flags.contains(kui_records::DeltaFlags::FULL) {
            self.row_mirror.clear();
        }
        for &id in self.delta.removed_rows() {
            self.row_mirror.remove(&id.index());
        }
        for write in self.delta.rows() {
            self.row_mirror.insert(write.id.index(), write.row);
        }
    }

    /// One frame, then the hover re-test after it; the visits it made.
    pub fn frame(&mut self) -> Visits {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.record_rows();
        self.delta.reset();
        self.phases.rehover(Instant::now());
        self.phases.visits().since(before)
    }

    /// Set the keys named loose, then a frame.
    pub fn set_free(&mut self, free: &[Spec]) -> Visits {
        let free = free.to_vec();
        self.phases
            .lease()
            .update(self.st, |model, marks| model.free.set(marks, free));
        self.frame()
    }

    /// One frame; its visits and the palette writes it published, each
    /// as its first slot and entries.
    pub fn frame_palette(&mut self) -> (Visits, Vec<(u32, Vec<PaletteEntry>)>) {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.record_rows();
        let writes = self
            .delta
            .palette_writes()
            .iter()
            .map(|write| (write.first, self.delta.palette_entries(write).to_vec()))
            .collect();
        self.delta.reset();
        self.phases.rehover(Instant::now());
        (self.phases.visits().since(before), writes)
    }

    /// The installed themes.
    pub fn themes(&self) -> Themes {
        self.themes.expect("a themed window")
    }

    /// Name `keys` under `look` (`None`: none), then a frame.
    pub fn set_scoped(&mut self, look: Option<Look>, keys: &[Spec]) -> Visits {
        let keys = keys.to_vec();
        self.phases.lease().update(self.st, |model, marks| {
            model.scoped.set(marks, (look, keys))
        });
        self.frame()
    }

    /// Set the keys, then a frame.
    pub fn set_keys(&mut self, keys: &[Spec]) -> Visits {
        self.stage_keys(keys.to_vec());
        self.frame()
    }

    /// Set the keys to `keys`, for the next frame.
    pub fn stage_keys(&mut self, keys: Vec<Spec>) {
        self.phases
            .lease()
            .update(self.st, |model, marks| model.keys.set(marks, keys));
    }

    /// Dispatch `inputs` in one batch, then a frame; the frame's visits.
    pub fn send(&mut self, inputs: &[Input]) -> Visits {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }

    /// The ids clicked so far.
    pub fn clicks(&mut self) -> Vec<u32> {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .expect("the model")
            .clicks
            .get(&lease)
            .clone()
    }

    /// The key buttons, in tree order.
    pub fn keys(&self) -> Vec<NodeId> {
        self.nodes_where(|w, node| w.phases.body::<ButtonBody<Act>>(node).is_some())
    }

    /// The swatches, in tree order.
    pub fn swatches(&self) -> Vec<NodeId> {
        self.nodes_where(|w, node| w.phases.body::<SwatchBody>(node).is_some())
    }

    fn nodes_where(&self, keep: impl Fn(&Self, NodeId) -> bool) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut out = Vec::new();
        let mut stack = vec![self.phases.root()];
        while let Some(node) = stack.pop() {
            if keep(self, node) {
                out.push(node);
            }
            let children: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
            stack.extend(children.into_iter().rev());
        }
        out
    }

    /// `node`'s interaction state.
    pub fn interaction(&self, node: NodeId) -> Interaction {
        self.phases
            .body::<ButtonBody<Act>>(node)
            .expect("a key")
            .interaction()
    }

    /// The state key `node` draws, as its props have it.
    pub fn state(&self, node: NodeId, enabled: bool) -> State {
        self.interaction(node).state(enabled)
    }

    /// `node`'s box in window points: x0, y0, x1, y1.
    pub fn bounds(&self, node: NodeId) -> [f32; 4] {
        let nodes = self.phases.nodes();
        // A rect is its offset from its parent and its size.
        let [_, _, w, h] = self.phases.rect(node).expect("laid out");
        let (mut x, mut y) = (0.0, 0.0);
        let mut at = Some(node);
        while let Some(node) = at {
            let rect = self.phases.rect(node).expect("laid out");
            x += rect[0];
            y += rect[1];
            at = nodes.node(node).and_then(|n| n.parent());
        }
        [x, y, x + w, y + h]
    }

    /// The point a fraction `fx`, `fy` across `node`'s box.
    pub fn at(&self, node: NodeId, fx: f32, fy: f32) -> Point {
        let [x0, y0, x1, y1] = self.bounds(node);
        Point::new(x0 + fx * (x1 - x0), y0 + fy * (y1 - y0))
    }

    /// A FULL replay: what a FULL frame would publish now, including mirrored
    /// node-owned chassis rows.
    pub fn replay(&self) -> FrameDelta {
        let mut delta = FrameDelta::with_capacity(DELTA);
        self.phases.replay(&mut delta);
        let mut replay_indices = std::collections::BTreeSet::new();
        for w in delta.rows() {
            replay_indices.insert(w.id.index());
        }
        for (&idx, &row) in &self.row_mirror {
            if !replay_indices.contains(&idx)
                && let Ok(id) = kui_records::PropId::new(idx, 1)
            {
                delta.write_row(id, row);
            }
        }
        delta
    }

    /// `node`'s quads, as the painter holds them.
    pub fn quads(&self, node: NodeId) -> Vec<QuadRec> {
        let delta = self.replay();
        let Some(write) = delta
            .segments()
            .iter()
            .find(|write| write.id.index() == node.index())
        else {
            return Vec::new();
        };
        delta
            .runs_of(write)
            .iter()
            .filter_map(|run| delta.run_records::<QuadRec>(run))
            .flatten()
            .copied()
            .collect()
    }

    /// Every record kind `node` drew, in order.
    pub fn kinds(&self, node: NodeId) -> Vec<KindId> {
        let segment = self.phases.stored_segment(node).expect("a segment");
        segment.records.iter().map(|(kind, _)| *kind).collect()
    }

    /// The replay's contents.
    pub fn contents(&self) -> Contents {
        let delta = self.replay();
        let segments = delta
            .segments()
            .iter()
            .map(|write| {
                let bytes = delta
                    .runs_of(write)
                    .iter()
                    .flat_map(|run| delta.run_bytes(run).to_vec())
                    .collect();
                (
                    write.id.index(),
                    write.order_key,
                    write.layer as u8,
                    write.root_row.get(),
                    bytes,
                )
            })
            .collect();
        let rows = delta
            .rows()
            .iter()
            .map(|write| (write.id.index(), write.row))
            .collect();
        let palette = delta
            .palette_writes()
            .iter()
            .map(|write| (write.first, delta.palette_entries(write).to_vec()))
            .collect();
        (segments, rows, palette)
    }

    /// The replay's pixels, rasterized by kui-oracle over the scheme's
    /// background.
    pub fn pixels(&self) -> OracleFrame {
        let delta = self.replay();
        let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10];
        for write in delta.palette_writes() {
            let entries = delta.palette_entries(write);
            let first = write.first as usize;
            palette[first..first + entries.len()].copy_from_slice(entries);
        }
        let rows = resolve(delta.rows());
        let mut segments: Vec<_> = delta.segments().iter().collect();
        segments.sort_by_key(|write| (write.layer as u8, write.order_key));
        let items: Vec<Item> = segments
            .into_iter()
            .flat_map(|write| delta.runs_of(write).iter())
            .filter_map(|run| delta.run_records::<QuadRec>(run))
            .flatten()
            .map(|&quad| quad.into())
            .collect();
        let height = PAD + self.rows as f32 * (H + PAD);
        kui_oracle::render(
            &Scene {
                width: (WIDTH * self.scale).ceil() as u32,
                height: (height * self.scale).ceil() as u32,
                clear: PaletteEntry::from_color(self.theme.layer_background()).rgba,
                palette: &palette,
                rows: &rows,
                dashes: &DashEntry::default_table(),
            },
            &items,
        )
    }

    /// The pixel under `at` (window points), sRGB.
    pub fn pixel(&self, frame: &OracleFrame, at: Point) -> [u8; 4] {
        let x = (at.x * self.scale).floor() as u32;
        let y = (at.y * self.scale).floor() as u32;
        frame.image().get_pixel(x, y).0
    }
}

/// The rows' resolved forms, by index: each one's affine composed down
/// from its parent's.
fn resolve(writes: &[kui_records::RowWrite]) -> Vec<RowResolved> {
    let len = writes
        .iter()
        .map(|write| write.id.index() as usize + 1)
        .max()
        .unwrap_or(0);
    let mut local = vec![None; len];
    for write in writes {
        local[write.id.index() as usize] = Some(write.row);
    }
    let mut out: Vec<Option<RowResolved>> = vec![None; len];
    fn get(i: usize, local: &[Option<RowLocal>], out: &mut [Option<RowResolved>]) -> RowResolved {
        if let Some(done) = out[i] {
            return done;
        }
        let row = local[i].expect("every row a record names is written");
        let (affine, opacity) = match row.parent() {
            None => (row.affine, row.opacity),
            Some(parent) => {
                let p = get(parent.get() as usize, local, out);
                (compose(p.affine, row.affine), p.opacity * row.opacity)
            }
        };
        let resolved = RowResolved::new(
            affine,
            opacity,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        );
        out[i] = Some(resolved);
        resolved
    }
    (0..len)
        .map(|i| {
            if local[i].is_some() {
                get(i, &local, &mut out)
            } else {
                RowResolved::new(
                    [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]],
                    1.0,
                    RowLocal::NO_CLIP,
                    RowResolved::UNCLIPPED_BOX,
                )
            }
        })
        .collect()
}

/// `outer` after `inner`, affines as three columns.
fn compose(outer: [[f32; 2]; 3], inner: [[f32; 2]; 3]) -> [[f32; 2]; 3] {
    let apply = |v: [f32; 2]| {
        [
            outer[0][0] * v[0] + outer[1][0] * v[1],
            outer[0][1] * v[0] + outer[1][1] * v[1],
        ]
    };
    let t = apply(inner[2]);
    [
        apply(inner[0]),
        apply(inner[1]),
        [t[0] + outer[2][0], t[1] + outer[2][1]],
    ]
}

/// A move to `at`.
pub fn move_to(at: Point) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(Instant::now()),
    }
}

/// A primary down at `at`.
pub fn down(at: Point) -> Input {
    down_with(at, Pointer::Primary)
}

/// A primary up at `at`.
pub fn up(at: Point) -> Input {
    up_with(at, Pointer::Primary)
}

/// A down of `button` at `at`.
pub fn down_with(at: Point, button: Pointer) -> Input {
    Input::Down {
        button,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

/// An up of `button` at `at`.
pub fn up_with(at: Point, button: Pointer) -> Input {
    Input::Up {
        button,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

/// A press and release at `at`.
pub fn click(at: Point) -> [Input; 2] {
    [down(at), up(at)]
}

/// Named key `key` going down (`pressed`) or up, a repeat or not.
pub fn key(key: NamedKey, pressed: bool, repeat: bool) -> Input {
    key_with(key, pressed, repeat, Modifiers::NONE)
}

/// Named key `key` going down (`pressed`) or up with `modifiers` held.
pub fn key_with(key: NamedKey, pressed: bool, repeat: bool, modifiers: Modifiers) -> Input {
    Input::Key {
        key: Key::Named(key),
        code: None,
        pressed,
        repeat,
        modifiers,
        text: Text::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

/// Tab, down and up.
pub fn tab() -> [Input; 2] {
    [
        key(NamedKey::Tab, true, false),
        key(NamedKey::Tab, false, false),
    ]
}

/// The pointer leaving the window.
pub fn leave() -> Input {
    Input::Leave {
        stamp: Stamp::at(Instant::now()),
    }
}

/// The cursor the window shows now, if it changed since the last take.
pub fn take_cursor(window: &mut Window) -> Option<CursorIcon> {
    window.phases.take_cursor()
}

/// Flags a key's node has.
pub fn flags(window: &Window, node: NodeId) -> NodeFlags {
    window.phases.nodes().node(node).expect("mounted").flags()
}
