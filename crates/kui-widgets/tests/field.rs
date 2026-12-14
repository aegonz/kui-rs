//! Behavioral, layout/size-boundary, pixel-clipping (`kui-oracle` at 1x & 2x),
//! F-398 scale invariance (`2x -> 1x -> 2x`), incremental == fresh (`recheck`),
//! and zero-literal-colour (`LIT0`/`LIT1`/`QUAD_AUX_LITERAL`) tests for `W3a`
//! (`TextField`).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Command, CommandId, CursorIcon, Event, Handled, Input, Key, Modifiers,
    NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui_core::layout::{Cross, EdgeInsets, Size, SizedBox};
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, Lens, MEASURE, PAINT, PLACE, PROPS, PaintCx, Phases, Rd,
    StateId, TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_oracle::{GlyphSlot, Glyphs, Item, OracleFrame, OracleTolerance, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, LineRec, Paint,
    Paint32, PaletteEntry, QuadRec, RowKind, RowLocal, RowResolved, SlotRef, flags,
};
use kui_text::edit::{Edit, Selection};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterFaces, RasterImage, StyleId,
    TextOverflow, TextStyle,
};
use kui_types::{Color, Utf16Range};
use kui_widgets::feel::{Layout, Recipe};
use kui_widgets::theme::{CHROME_TOKENS, Srgb};
use kui_widgets::{
    Button, Component, DEFAULT_FIELD_MAX_BYTES, Feel, FeelId, FieldState, Finish, Label, Lay,
    Palette, PaletteId, Part, Root, Scheme, SchemeId, TextField, TextFieldBody, Theme, Themes,
    Token, Ui, Widget, WidgetProps,
};

const THEME: Theme = kui_widgets::probe::THEME;

const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("field slate")
    .with(Token::TextStrong, Srgb::hex(0xf4_f7_fb))
    .with(Token::Bay, Srgb::hex(0x14_18_1e));

const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("field teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static WIDE_BAY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 16.0,
        bottom: 6.0,
        left: 16.0,
    },
    min: Size::ZERO,
};

static WIDE_BAY: Recipe = Recipe {
    layout: &WIDE_BAY_LAYOUT,
    ..*kui_widgets::probe::FEEL.recipe(Part::SUNKEN, Finish::Neutral)
};

static WIDE_BAY_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("field wide bay")
    .part(Part::SUNKEN, &WIDE_BAY);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn text_config() -> (Config, StyleId) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible),
    );
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    (cfg, style)
}

fn install_theme<C: Component>(phases: &mut Phases) -> Themes {
    let mut lease = phases.lease();
    let themes = THEME.install(&mut lease);
    assert!(Root::<C>::set_look(&mut lease, themes.look()));
    themes
}

fn step_frame(phases: &mut Phases, delta: &mut FrameDelta, full: bool) -> (Visits, bool) {
    delta.reset();
    let before = phases.visits();
    let frame = phases.frame(full, delta);
    assert_eq!(
        frame.deferred, 0,
        "TextField cross-lane cell writes must never defer lane marks"
    );
    phases.rehover(Instant::now());
    (phases.visits().since(before), frame.shown)
}

fn send_inputs(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    inputs: &[Input],
) -> (Visits, bool) {
    for &inp in inputs {
        pending.push(inp);
    }
    phases.dispatch(pending, Instant::now());
    step_frame(phases, delta, false)
}

fn move_to(at: Point) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(Instant::now()),
    }
}

fn down_mod(at: Point, modifiers: Modifiers) -> Input {
    Input::Down {
        button: Pointer::Primary,
        at,
        modifiers,
        stamp: Stamp::at(Instant::now()),
    }
}

fn down(at: Point) -> Input {
    down_mod(at, Modifiers::NONE)
}

fn up(at: Point) -> Input {
    Input::Up {
        button: Pointer::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

/// A menu's `command`, as the host sends one from a click.
fn command(command: Command) -> Input {
    Input::Command {
        command,
        text: InputText::EMPTY,
        seen: 0,
        repeat: false,
        stamp: Stamp::at(Instant::now()),
    }
}

/// `command` from a held chord's key repeat.
fn repeated(command: Command) -> Input {
    Input::Command {
        command,
        text: InputText::EMPTY,
        seen: 0,
        repeat: true,
        stamp: Stamp::at(Instant::now()),
    }
}

/// A Paste of `text`, as the host sends one after it read the pasteboard,
/// having taken every clipboard write `phases` made so far.
fn paste(phases: &Phases, pending: &mut Pending, text: &str) -> Input {
    paste_with(pending, text, phases.clipboard_writes(), false)
}

/// A Paste of `text` read when the host had taken the window's clipboard
/// writes up to `seen`, from a held chord's repeat when `repeat`.
fn paste_with(pending: &mut Pending, text: &str, seen: u32, repeat: bool) -> Input {
    Input::Command {
        command: Command::Paste,
        text: pending.text(text),
        seen,
        repeat,
        stamp: Stamp::at(Instant::now()),
    }
}

fn click(at: Point) -> [Input; 2] {
    [down(at), up(at)]
}

fn named_key(named: NamedKey, modifiers: Modifiers, pressed: bool, repeat: bool) -> Input {
    Input::Key {
        key: Key::Named(named),
        code: None,
        pressed,
        repeat,
        modifiers,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

fn key_tap(named: NamedKey, modifiers: Modifiers) -> [Input; 2] {
    [
        named_key(named, modifiers, true, false),
        named_key(named, modifiers, false, false),
    ]
}

fn char_key(pending: &mut Pending, ch: char, modifiers: Modifiers, text: &str) -> Input {
    let arena = if text.is_empty() {
        InputText::EMPTY
    } else {
        pending.text(text)
    };
    Input::Key {
        key: Key::Character(ch),
        code: None,
        pressed: true,
        repeat: false,
        modifiers,
        text: arena,
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

fn type_str(phases: &mut Phases, pending: &mut Pending, delta: &mut FrameDelta, s: &str) -> Visits {
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        let slice = ch.encode_utf8(&mut buf);
        let text = pending.text(slice);
        let key = if ch == ' ' {
            Key::Named(NamedKey::Space)
        } else {
            Key::Character(ch)
        };
        pending.push(Input::Key {
            key,
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text,
            command: None,
            stamp: Stamp::at(Instant::now()),
        });
        pending.push(Input::Key {
            key,
            code: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(Instant::now()),
        });
    }
    phases.dispatch(pending, Instant::now());
    step_frame(phases, delta, false).0
}

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, w, h] = phases.rect(node).expect("laid out");
    let (mut x, mut y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("laid out");
        x += rect[0];
        y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [x, y, x + w, y + h]
}

fn center_of(phases: &Phases, node: NodeId) -> Point {
    let [x0, y0, x1, y1] = bounds_of(phases, node);
    Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1))
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            out.push(node);
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

fn srgb_of(token: Token) -> Srgb {
    let scheme = THEME.scheme();
    scheme
        .value(token)
        .unwrap_or_else(|| THEME.palette().block(&scheme)[token as usize - CHROME_TOKENS])
}

fn near(a: [u8; 4], b: [u8; 3], tol: u8) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= tol)
}

fn assert_no_literal_records(delta: &FrameDelta) -> (usize, usize) {
    let mut quads_checked = 0;
    let mut glyphs_checked = 0;
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if let Some(qs) = delta.run_records::<QuadRec>(run) {
                for q in qs {
                    assert_eq!(
                        q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
                        0,
                        "literal colour in QuadRec: {q:?}"
                    );
                    quads_checked += 1;
                }
            }
            if let Some(ls) = delta.run_records::<LineRec>(run) {
                for l in ls {
                    assert_eq!(
                        l.flags() & (flags::LIT0 | flags::LIT1),
                        0,
                        "literal colour in LineRec: {l:?}"
                    );
                }
            }
            if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                for g in gs {
                    assert_eq!(
                        g.flags() & (flags::LIT0 | flags::LIT1),
                        0,
                        "literal colour in GlyphRec: {g:?}"
                    );
                    glyphs_checked += 1;
                }
            }
        }
    }
    (quads_checked, glyphs_checked)
}

struct OwnedRaster {
    generation: u8,
    size: [u16; 2],
    bearing: [i16; 2],
    /// The raster's format, as kui-text drew it (RGBA for a colour glyph).
    format: kui_records::SlotFormat,
    coverage: Vec<u8>,
}

struct MirrorSeg {
    id: kui_records::SegmentId,
    layer: kui_records::Layer,
    order_key: u64,
    items: Vec<Item>,
}

/// Full headless oracle mirror matching `kui-render`'s `Rows::resolve` (exact
/// `RowKind::Scroll` whole-pixel rounding and `clip_box` intersection) and
/// `GlyphRasterizer` for `kui_oracle::render_with_glyphs`.
struct OracleMirror {
    faces: RasterFaces,
    rasterizer: GlyphRasterizer,
    image: RasterImage,
    slots: Vec<OwnedRaster>,
    slot_keys: BTreeMap<u32, (u8, GlyphKeyBits)>,
    palette: Vec<PaletteEntry>,
    segments: BTreeMap<u32, MirrorSeg>,
    rows: BTreeMap<u32, RowLocal>,
    row_gens: BTreeMap<u32, u32>,
}

impl OracleMirror {
    fn new(lib: &FontLibrary) -> Self {
        Self {
            faces: lib.raster_faces(),
            rasterizer: GlyphRasterizer::new(),
            image: RasterImage::new(),
            slots: Vec::new(),
            slot_keys: BTreeMap::new(),
            palette: vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10],
            segments: BTreeMap::new(),
            rows: BTreeMap::new(),
            row_gens: BTreeMap::new(),
        }
    }

    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) {
            self.segments.clear();
            self.rows.clear();
            self.row_gens.clear();
            self.slots.clear();
            self.slot_keys.clear();
        } else if delta.flags.resets_slots() {
            self.slots.clear();
            self.slot_keys.clear();
        }
        for w in delta.palette_writes() {
            let entries = delta.palette_entries(w);
            let first = w.first as usize;
            self.palette[first..first + entries.len()].copy_from_slice(entries);
        }
        for assign in delta.slot_assignments() {
            let idx = assign.slot.index() as usize;
            if self.slots.len() <= idx {
                self.slots.resize_with(idx + 1, || OwnedRaster {
                    generation: 0,
                    size: [0, 0],
                    bearing: [0, 0],
                    format: kui_records::SlotFormat::Coverage,
                    coverage: Vec::new(),
                });
            }
            self.slot_keys
                .insert(assign.slot.index(), (assign.slot.generation(), assign.key));
            let key = GlyphKey::from_bits(assign.key.words()).expect("valid glyph key");
            let drawn = self
                .faces
                .rasterize(key, &mut self.rasterizer, &mut self.image)
                .expect("bundled font face");
            if drawn {
                let [w, h] = self.image.size();
                let [bx, by] = self.image.offset();
                self.slots[idx] = OwnedRaster {
                    generation: assign.slot.generation(),
                    size: [u16::try_from(w).unwrap(), u16::try_from(h).unwrap()],
                    bearing: [i16::try_from(bx).unwrap(), i16::try_from(by).unwrap()],
                    format: if self.image.is_color() {
                        kui_records::SlotFormat::Rgba8
                    } else {
                        kui_records::SlotFormat::Coverage
                    },
                    coverage: self.image.pixels().to_vec(),
                };
            } else {
                self.slots[idx] = OwnedRaster {
                    generation: assign.slot.generation(),
                    size: [0, 0],
                    bearing: [0, 0],
                    format: kui_records::SlotFormat::Coverage,
                    coverage: Vec::new(),
                };
            }
        }
        for &id in delta.removed() {
            if self
                .segments
                .get(&id.index())
                .is_some_and(|s| s.id.generation() <= id.generation())
            {
                self.segments.remove(&id.index());
            }
        }
        for edit in delta.order_edits().iter().chain(delta.rekeys()) {
            if let Some(seg) = self.segments.get_mut(&edit.id.index())
                && seg.id == edit.id
            {
                seg.order_key = edit.key;
            }
        }
        for write in delta.segments() {
            let mut items = Vec::new();
            for run in delta.runs_of(write) {
                if let Some(quads) = delta.run_records::<QuadRec>(run) {
                    items.extend(quads.iter().copied().map(Item::Quad));
                } else if let Some(glyphs) = delta.run_records::<GlyphRec>(run) {
                    items.extend(glyphs.iter().copied().map(Item::Glyph));
                }
            }
            self.segments.insert(
                write.id.index(),
                MirrorSeg {
                    id: write.id,
                    layer: write.layer,
                    order_key: write.order_key,
                    items,
                },
            );
        }
        for &id in delta.removed_rows() {
            if self
                .row_gens
                .get(&id.index())
                .is_some_and(|&g| g <= id.generation())
            {
                self.rows.remove(&id.index());
                self.row_gens.remove(&id.index());
            }
        }
        for write in delta.rows() {
            let idx = write.id.index();
            if self
                .row_gens
                .get(&idx)
                .is_none_or(|&g| write.id.generation() >= g)
            {
                self.rows.insert(idx, write.row);
                self.row_gens.insert(idx, write.id.generation());
            }
        }
    }

    fn resolve_rows(&self, apply_clip: bool) -> Vec<RowResolved> {
        let len = self
            .rows
            .keys()
            .next_back()
            .map_or(0, |&max| max as usize + 1);
        let mut out: Vec<Option<RowResolved>> = vec![None; len];
        fn resolve_one(
            idx: usize,
            rows: &BTreeMap<u32, RowLocal>,
            out: &mut [Option<RowResolved>],
            apply_clip: bool,
        ) -> RowResolved {
            if let Some(cached) = out[idx] {
                return cached;
            }
            let Some(row) = rows.get(&(idx as u32)) else {
                out[idx] = Some(RowResolved::IDENTITY);
                return RowResolved::IDENTITY;
            };
            let parent = match row.parent() {
                Some(p) if (p.get() as usize) < out.len() => {
                    resolve_one(p.get() as usize, rows, out, apply_clip)
                }
                _ => RowResolved::IDENTITY,
            };
            let [axis_x, axis_y, offset] = parent.affine;
            let map =
                |[x, y]: [f32; 2]| [axis_x[0] * x + axis_y[0] * y, axis_x[1] * x + axis_y[1] * y];
            let place = |pt: [f32; 2]| {
                let [x, y] = map(pt);
                [x + offset[0], y + offset[1]]
            };
            let [col_x, col_y, origin] = row.affine;
            let mut affine = [map(col_x), map(col_y), place(origin)];
            let scale = axis_x[0];
            let near_tol = 1.02 * 1.0e-5 * scale.max(axis_y[1]);
            let is_scale = scale > 0.0
                && axis_y[1] > 0.0
                && axis_x[1].abs() <= near_tol
                && axis_y[0].abs() <= near_tol
                && (axis_y[1] - scale).abs() <= 2.0 * near_tol;
            if row.row_kind() == Some(RowKind::Scroll) && is_scale {
                let [x, y] = map(origin);
                affine[2] = [offset[0] + x.round(), offset[1] + y.round()];
            }
            let mut clip_box = parent.clip_box;
            let [x0, y0, x1, y1] = row.params;
            if apply_clip
                && matches!(row.row_kind(), Some(RowKind::Scroll | RowKind::Clip))
                && x0 < x1
                && y0 < y1
            {
                let corners = [[x0, y0], [x1, y0], [x0, y1], [x1, y1]].map(place);
                let (xs, ys) = (corners.map(|p| p[0]), corners.map(|p| p[1]));
                let low = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
                let high = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
                clip_box = [
                    clip_box[0].max(low(xs)),
                    clip_box[1].max(low(ys)),
                    clip_box[2].min(high(xs)),
                    clip_box[3].min(high(ys)),
                ];
            }
            let res = RowResolved::new(
                affine,
                parent.opacity * row.opacity,
                RowLocal::NO_CLIP,
                clip_box,
            );
            out[idx] = Some(res);
            res
        }
        for idx in 0..len {
            let _ = resolve_one(idx, &self.rows, &mut out, apply_clip);
        }
        out.into_iter()
            .map(|r| r.unwrap_or(RowResolved::IDENTITY))
            .collect()
    }

    fn render(&self, width: u32, height: u32, scale: f32, apply_clip: bool) -> OracleFrame {
        let rows = self.resolve_rows(apply_clip);
        let mut ordered: Vec<&MirrorSeg> = self.segments.values().collect();
        ordered.sort_by_key(|s| (s.layer as u8, s.order_key));
        let mut items = Vec::new();
        for seg in ordered {
            items.extend_from_slice(&seg.items);
        }
        let slots: Vec<GlyphSlot<'_>> = self
            .slots
            .iter()
            .map(|s| GlyphSlot {
                generation: s.generation,
                size: s.size,
                bearing: s.bearing,
                format: s.format,
                pixels: &s.coverage,
            })
            .collect();
        kui_oracle::render_with_glyphs(
            &Scene {
                width,
                height,
                clear: PaletteEntry::from_color(THEME.layer_background()).rgba,
                palette: &self.palette,
                rows: &rows,
                dashes: &DashEntry::default_table(),
            },
            &Glyphs {
                scale,
                slots: &slots,
            },
            &items,
        )
    }

    fn resolve_key(&self, slot: SlotRef) -> Option<GlyphKey> {
        let &(generation, bits) = self.slot_keys.get(&slot.index())?;
        (generation == slot.generation() && generation != 0)
            .then(|| GlyphKey::from_bits(bits.words()).expect("valid glyph key"))
    }
}

kui_core::state! {
    struct FormState {
        primary: FieldState,
        secondary: FieldState,
        enabled_a: Local<bool>,
        changes_a: Local<u32>,
        submits_a: Local<u32>,
        bubbled_keys: Local<u32>,
        field_width: Local<f32>,
        /// The primary field's paste bound ([`TextField::max_bytes`]).
        max_a: Local<usize>,
    }
}

fn on_change_a(cx: &mut ActionCx<'_>, st: StateId<FormState>, (): (), (): ()) {
    cx.update(st, |m, marks| m.changes_a.edit(marks, |n| *n += 1));
}

fn on_submit_a(cx: &mut ActionCx<'_>, st: StateId<FormState>, (): (), (): ()) {
    cx.update(st, |m, marks| m.submits_a.edit(marks, |n| *n += 1));
}

#[derive(PartialEq)]
struct FormScreen {
    st: Option<StateId<FormState>>,
    style: StyleId,
}

impl Component for FormScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = ui.state(st);
        let enabled_a = *ui.read(&m.enabled_a);
        let field_w = *ui.read(&m.field_width);
        let max_a = *ui.read(&m.max_a);
        // Also read `primary.value` in Build to verify `Place`'s private
        // `placement` cell write never triggers `strict_phase_writes` when Build
        // depends on `value`!
        let _has_text = !m.primary.read_ui(ui).is_empty();
        ui.padding(EdgeInsets::all(16.0)).show(|ui| {
            ui.column().gap(12.0).show(|ui| {
                ui.row().cross(Cross::Baseline).gap(8.0).show(|ui| {
                    ui.add(Label::text("Name", self.style));
                    ui.add(
                        TextField::of(FormState::primary(st), self.style)
                            .placeholder("Enter a name")
                            .width(field_w)
                            .enabled(enabled_a)
                            .max_bytes(max_a)
                            .on_change(Action::new(st, (), on_change_a))
                            .on_submit(Action::new(st, (), on_submit_a)),
                    );
                });
                ui.add(
                    TextField::of(FormState::secondary(st), self.style)
                        .placeholder("Notes")
                        .width(field_w),
                );
                ui.add(Button::labeled("Submit", self.style, ()));
            });
        });
    }
}

type PrimaryFieldBody = TextFieldBody<
    Lens<FormState, FieldState>,
    Action<FormState, (), ()>,
    Action<FormState, (), ()>,
>;
type SecondaryFieldBody = TextFieldBody<Lens<FormState, FieldState>, (), ()>;

fn setup_form(scale: f32) -> (Phases, StateId<FormState>, Themes, StyleId, NodeId, NodeId) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport((480.0 * scale) as u32, (260.0 * scale) as u32, scale);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| FormState {
            primary: FieldState::new(cx),
            secondary: FieldState::new(cx),
            enabled_a: cx.local(true),
            changes_a: cx.local(0),
            submits_a: cx.local(0),
            bubbled_keys: cx.local(0),
            field_width: cx.local(180.0),
            max_a: cx.local(DEFAULT_FIELD_MAX_BYTES),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(FormScreen {
        st: Some(st),
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    let f1 = nodes_of::<PrimaryFieldBody>(&phases)[0];
    let f2 = nodes_of::<SecondaryFieldBody>(&phases)[0];
    (phases, st, themes, style, f1, f2)
}

fn primary_text(phases: &mut Phases, st: StateId<FormState>) -> String {
    let lease = phases.lease();
    lease.state(st).unwrap().primary.text(&lease).to_owned()
}

fn primary_selected(phases: &mut Phases, st: StateId<FormState>) -> String {
    let lease = phases.lease();
    lease
        .state(st)
        .unwrap()
        .primary
        .get(&lease)
        .selected_text()
        .to_owned()
}

fn primary_sel(phases: &mut Phases, st: StateId<FormState>) -> Selection {
    let lease = phases.lease();
    lease.state(st).unwrap().primary.get(&lease).selection()
}

fn secondary_text(phases: &mut Phases, st: StateId<FormState>) -> String {
    let lease = phases.lease();
    lease.state(st).unwrap().secondary.text(&lease).to_owned()
}

#[test]
fn typing_latin_editing_commands_selection_actions_and_tab_focus() {
    let (mut phases, st, _themes, _style, f1, f2) = setup_form(2.0);
    let mut pending = Pending::new();
    let mut delta = FrameDelta::with_capacity(CAP);

    // Tab focuses f1; focus ring & caret show.
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    assert_eq!(phases.focused(), Some(f1));
    assert!(phases.body::<PrimaryFieldBody>(f1).unwrap().is_focused());

    // Type ASCII + multi-byte Latin (`é`, `ü`, `ß`).
    type_str(&mut phases, &mut pending, &mut delta, "café über ß");
    {
        let lease = phases.lease();
        let m = lease.state(st).unwrap();
        assert_eq!(m.primary.text(&lease), "café über ß");
        assert_eq!(*m.changes_a.get(&lease), 11);
        assert_eq!(m.primary.get(&lease).selection(), Selection::caret(14));
    }

    // Backspace deletes `'ß'` (2 bytes); Fn-Delete after Left deletes `' '`.
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Backspace, Modifiers::NONE),
    );
    assert_eq!(primary_text(&mut phases, st), "café über ");
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowLeft, Modifiers::NONE),
    );
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Delete, Modifiers::NONE),
    );
    assert_eq!(primary_text(&mut phases, st), "café über");

    // Option-Backspace deletes word "über".
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Backspace, Modifiers::ALT),
    );
    assert_eq!(primary_text(&mut phases, st), "café ");

    // Type more, then Home + Shift-Option-Right selects "café" without firing on_change.
    type_str(&mut phases, &mut pending, &mut delta, "straße");
    let changes_before_nav = {
        let lease = phases.lease();
        *lease.state(st).unwrap().changes_a.get(&lease)
    };
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Home, Modifiers::NONE),
    );
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowRight, Modifiers::ALT | Modifiers::SHIFT),
    );
    {
        let lease = phases.lease();
        let m = lease.state(st).unwrap();
        assert_eq!(m.primary.get(&lease).selected_text(), "café");
        assert_eq!(
            *m.changes_a.get(&lease),
            changes_before_nav,
            "selection move must not fire on_change"
        );
    }

    // Shift-End extends selection to end of line.
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::End, Modifiers::SHIFT),
    );
    assert_eq!(primary_selected(&mut phases, st), "café straße");

    // Cmd-Left -> caret at 0; Cmd-Right -> caret at end; Cmd-A -> SelectAll.
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowLeft, Modifiers::SUPER),
    );
    assert_eq!(primary_sel(&mut phases, st), Selection::caret(0));
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowRight, Modifiers::SUPER),
    );
    let full_len = primary_text(&mut phases, st).len();
    assert_eq!(primary_sel(&mut phases, st), Selection::caret(full_len));

    let cmd_a = char_key(&mut pending, 'a', Modifiers::SUPER, "");
    send_inputs(&mut phases, &mut pending, &mut delta, &[cmd_a]);
    let all = Selection {
        anchor: 0,
        head: full_len,
    };
    assert_eq!(primary_sel(&mut phases, st), all);
    assert_menu_select_all(&mut phases, &mut pending, &mut delta, st, all);

    // Cmd-Backspace deletes to start of line (or deletes selection).
    type_str(&mut phases, &mut pending, &mut delta, "alpha beta");
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Backspace, Modifiers::SUPER),
    );
    assert_eq!(primary_text(&mut phases, st), "");

    assert_submit_and_tab_to_second(&mut phases, st, &mut pending, &mut delta, f1, f2);
}

fn assert_submit_and_tab_to_second(
    phases: &mut Phases,
    st: StateId<FormState>,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    f1: NodeId,
    f2: NodeId,
) {
    // Bare Enter fires on_submit once (ignoring repeats); modified Enter bubbles.
    send_inputs(
        phases,
        pending,
        delta,
        &[
            named_key(NamedKey::Enter, Modifiers::NONE, true, false),
            named_key(NamedKey::Enter, Modifiers::NONE, true, true),
            named_key(NamedKey::Enter, Modifiers::NONE, false, false),
        ],
    );
    {
        let lease = phases.lease();
        assert_eq!(*lease.state(st).unwrap().submits_a.get(&lease), 1);
    }

    // Tab moves focus from f1 to f2; typing goes to f2 only; f1 loses focus!
    send_inputs(
        phases,
        pending,
        delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    assert_eq!(phases.focused(), Some(f2));
    assert!(!phases.body::<PrimaryFieldBody>(f1).unwrap().is_focused());
    assert!(phases.body::<SecondaryFieldBody>(f2).unwrap().is_focused());
    type_str(phases, pending, delta, "second");
    {
        let lease = phases.lease();
        let m = lease.state(st).unwrap();
        assert_eq!(m.primary.text(&lease), "");
        assert_eq!(m.secondary.text(&lease), "second");
    }

    // Escape, ArrowUp, ArrowDown, Ctrl-K, Cmd-B do not insert text into f2.
    let ctrl_k = char_key(pending, 'k', Modifiers::CONTROL, "k");
    let cmd_b = char_key(pending, 'b', Modifiers::SUPER, "b");
    send_inputs(
        phases,
        pending,
        delta,
        &[
            named_key(NamedKey::Escape, Modifiers::NONE, true, false),
            named_key(NamedKey::ArrowUp, Modifiers::NONE, true, false),
            named_key(NamedKey::ArrowDown, Modifiers::NONE, true, false),
            ctrl_k,
            cmd_b,
        ],
    );
    assert_eq!(secondary_text(phases, st), "second");
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn enter_without_on_submit_and_non_editing_keys_bubble_to_ancestor() {
    #[derive(PartialEq)]
    struct BubbleScreen {
        st: Option<StateId<FormState>>,
        style: StyleId,
    }
    impl Component for BubbleScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            let st = self.st.unwrap();
            ui.add(TextField::of(FormState::secondary(st), self.style));
        }
    }
    struct BubblingRoot {
        inner: Root<BubbleScreen>,
        st: Option<StateId<FormState>>,
    }
    impl Body for BubblingRoot {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut kui_core::phase::BuildCx<'_>) {
            self.inner.build(rd, cx);
        }
        fn measure(
            &self,
            rd: &Rd<'_, lane::Measure>,
            cx: &mut kui_core::phase::MeasureCx<'_>,
        ) -> Size {
            self.inner.measure(rd, cx)
        }
        fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut kui_core::phase::PlaceCx<'_>) {
            self.inner.place(rd, cx);
        }
        fn event(&mut self, cx: &mut kui_core::phase::EventCx<'_>, event: &Event<'_>) -> Handled {
            if let Event::Key { pressed: true, .. } | Event::Command { .. } = *event
                && let Some(st) = self.st
            {
                cx.update(st, |m, marks| m.bubbled_keys.edit(marks, |n| *n += 1));
                return Handled::Yes;
            }
            Handled::No
        }
    }

    let (cfg, style) = text_config();
    let mut phases = Phases::new(
        cfg,
        || {},
        BubblingRoot {
            inner: Root::new(BubbleScreen { st: None, style }),
            st: None,
        },
    );
    phases.set_viewport(320, 120, 1.0);
    let st = {
        let mut lease = phases.lease();
        let themes = THEME.install(&mut lease);
        let root = lease.root();
        let st = lease.insert_state(|cx| FormState {
            primary: FieldState::new(cx),
            secondary: FieldState::with_text(cx, "hello"),
            enabled_a: cx.local(true),
            changes_a: cx.local(0),
            submits_a: cx.local(0),
            bubbled_keys: cx.local(0),
            field_width: cx.local(180.0),
            max_a: cx.local(DEFAULT_FIELD_MAX_BYTES),
        });
        let r = lease.body_mut::<BubblingRoot>(root).unwrap();
        r.inner = Root::with_look(
            BubbleScreen {
                st: Some(st),
                style,
            },
            themes.look(),
        );
        r.st = Some(st);
        lease.set_flags(root, NodeFlags::KEYS).unwrap();
        st
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);
    let f = nodes_of::<SecondaryFieldBody>(&phases)[0];
    let center = center_of(&phases, f);
    send_inputs(&mut phases, &mut pending, &mut delta, &click(center));
    assert_eq!(phases.focused(), Some(f));

    // Bare Enter (no on_submit), Escape, ArrowUp, ArrowDown, Ctrl-K, Cmd-B all bubble!
    let ctrl_k = char_key(&mut pending, 'k', Modifiers::CONTROL, "k");
    let cmd_b = char_key(&mut pending, 'b', Modifiers::SUPER, "b");
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            named_key(NamedKey::Enter, Modifiers::NONE, true, false),
            named_key(NamedKey::Escape, Modifiers::NONE, true, false),
            named_key(NamedKey::ArrowUp, Modifiers::NONE, true, false),
            named_key(NamedKey::ArrowDown, Modifiers::NONE, true, false),
            ctrl_k,
            cmd_b,
        ],
    );
    {
        let lease = phases.lease();
        assert_eq!(*lease.state(st).unwrap().bubbled_keys.get(&lease), 6);
        assert_eq!(lease.state(st).unwrap().secondary.text(&lease), "hello");
    }
    assert_menu_commands_at_the_field(&mut phases, &mut pending, &mut delta, st);
    assert_eq!(phases.recheck_paint(), []);
}

/// Edit's Select All, a menu's command, selects as Command-A does (`all`),
/// from a caret at the end.
fn assert_menu_select_all(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    st: StateId<FormState>,
    all: Selection,
) {
    let right = key_tap(NamedKey::ArrowRight, Modifiers::SUPER);
    send_inputs(phases, pending, delta, &right);
    assert_eq!(primary_sel(phases, st), Selection::caret(all.head));
    send_inputs(phases, pending, delta, &[command(Command::SelectAll)]);
    assert_eq!(primary_sel(phases, st), all, "as its Command-A key");
}

/// A menu's Undo and Redo go on to the root from a field nothing was typed
/// in. Cut, Copy and Paste stop at the focused field, which answers them on
/// the pasteboard even when it can do nothing: with no selection Cut and
/// Copy beep and copy nothing, and so does a Paste with no text, and the
/// root hears none of them. An app's command goes on to the root; with a
/// root that takes no keys, nothing answers it: one beep. (What a field
/// does with Undo and Redo once typed in: `tests/field_undo.rs`.)
fn assert_menu_commands_at_the_field(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    st: StateId<FormState>,
) {
    let bubbled = |phases: &mut Phases| {
        let lease = phases.lease();
        *lease.state(st).unwrap().bubbled_keys.get(&lease)
    };
    let undo_redo = [command(Command::Undo), command(Command::Redo)];
    send_inputs(phases, pending, delta, &undo_redo);
    assert_eq!(bubbled(phases), 8, "nothing typed: the root answered them");
    let empty = paste(phases, pending, "");
    let clipboard = [command(Command::Cut), command(Command::Copy), empty];
    send_inputs(phases, pending, delta, &clipboard);
    assert_eq!(bubbled(phases), 8, "the field answered them");
    assert!(phases.take_beep(), "nothing selected, nothing to paste");
    assert_eq!(phases.take_clipboard(), None, "nothing copied");
    assert_eq!(secondary_text(phases, st), "hello");
    send_inputs(
        phases,
        pending,
        delta,
        &[command(Command::App(CommandId(7)))],
    );
    assert_eq!(bubbled(phases), 9, "the control: an app's command bubbles");
    assert!(!phases.take_beep(), "the root answered it");
    {
        let mut lease = phases.lease();
        let root = lease.root();
        lease.set_flags(root, NodeFlags::NONE).unwrap();
    }
    send_inputs(
        phases,
        pending,
        delta,
        &[command(Command::App(CommandId(7)))],
    );
    assert!(phases.take_beep(), "nothing answered it");
}

/// The focused, enabled field answers Cut, Copy and Paste on the
/// pasteboard: Copy puts the selection there; Cut puts it there and deletes
/// it; Paste puts the host's text in place of the selection, its line
/// breaks as spaces. Cut and Paste change the text (`on_change`), Copy does
/// not. Cut and Copy with nothing selected, and a Paste with no text,
/// beep and change nothing. A Paste and a Cut commit a composition first,
/// so the composed text stays and the paste goes after it; a Paste with no
/// text leaves the composition alone. A disabled field passes them on, and
/// here nothing answers them.
#[test]
fn the_field_cuts_copies_and_pastes() {
    let (mut phases, st, _themes, _style, f1, _f2) = setup_form(1.0);
    let mut pending = Pending::new();
    let mut delta = FrameDelta::with_capacity(CAP);
    let (p, d) = (&mut pending, &mut delta);
    let center = center_of(&phases, f1);
    send_inputs(&mut phases, p, d, &click(center));
    assert_eq!(phases.focused(), Some(f1));
    type_str(&mut phases, p, d, "abc");
    let changes = |phases: &mut Phases| {
        let lease = phases.lease();
        *lease.state(st).unwrap().changes_a.get(&lease)
    };
    let typed = changes(&mut phases);
    let (copy, cut, all) = (
        command(Command::Copy),
        command(Command::Cut),
        command(Command::SelectAll),
    );
    send_inputs(&mut phases, p, d, &[copy]);
    assert!(phases.take_beep(), "a caret: nothing to copy");
    assert_eq!(phases.take_clipboard(), None);
    send_inputs(&mut phases, p, d, &[all, copy]);
    assert_eq!(phases.take_clipboard(), Some((1, Arc::from("abc"))));
    assert!(!phases.take_beep());
    assert_eq!(
        (primary_text(&mut phases, st), changes(&mut phases)),
        ("abc".to_owned(), typed),
        "a copy changes nothing"
    );
    send_inputs(&mut phases, p, d, &[cut]);
    assert_eq!(phases.take_clipboard(), Some((2, Arc::from("abc"))));
    assert_eq!(
        (primary_text(&mut phases, st), changes(&mut phases)),
        (String::new(), typed + 1),
        "a cut deletes it"
    );
    let lines = paste(&phases, p, "x\ny\r\nz");
    send_inputs(&mut phases, p, d, &[lines]);
    assert_eq!(
        primary_text(&mut phases, st),
        "x y z",
        "line breaks as spaces"
    );
    assert_eq!(primary_sel(&mut phases, st), Selection::caret(5));
    assert_eq!(changes(&mut phases), typed + 2);
    let empty = paste(&phases, p, "");
    send_inputs(&mut phases, p, d, &[empty]);
    assert!(phases.take_beep(), "nothing to paste");
    assert_eq!(
        (primary_text(&mut phases, st), changes(&mut phases)),
        ("x y z".to_owned(), typed + 2)
    );
    let over = paste(&phases, p, "q");
    send_inputs(&mut phases, p, d, &[all, over]);
    assert_eq!(
        primary_text(&mut phases, st),
        "q",
        "in place of the selection"
    );
    assert!(!phases.take_beep() && phases.take_clipboard().is_none());
    // An input method's composition, as a field with text input holds one.
    phases.lease().update(st, |m, marks| {
        m.primary.edit(marks, |v| {
            v.apply(Edit::SetMarked {
                text: "ka",
                selected: Utf16Range::empty(2),
                clauses: &[],
                replace: None,
            })
        })
    });
    let after = paste(&phases, p, "X");
    send_inputs(&mut phases, p, d, &[after]);
    assert_eq!(
        primary_text(&mut phases, st),
        "qkaX",
        "the composition stays, as typed"
    );
    let marked = |phases: &mut Phases| {
        let lease = phases.lease();
        let value = lease.state(st).unwrap().primary.get(&lease);
        value.buffer().marked().is_some()
    };
    assert!(!marked(&mut phases), "committed");
    let mark = |phases: &mut Phases| {
        phases.lease().update(st, |m, marks| {
            m.primary.edit(marks, |v| {
                v.apply(Edit::SetMarked {
                    text: "mo",
                    selected: Utf16Range::empty(2),
                    clauses: &[],
                    replace: None,
                })
            })
        });
    };
    // A Paste with nothing in it leaves the composition alone, as the
    // host's refusal does.
    mark(&mut phases);
    let empty = paste(&phases, p, "");
    send_inputs(&mut phases, p, d, &[empty]);
    assert!(phases.take_beep(), "nothing to paste");
    assert!(marked(&mut phases), "left alone");
    // A Cut commits the composition too; with only a caret after it,
    // there is nothing to cut.
    send_inputs(&mut phases, p, d, &[cut]);
    assert!(!marked(&mut phases), "committed");
    assert!(phases.take_beep(), "nothing to cut");
    assert_eq!(phases.take_clipboard(), None);
    assert_eq!(primary_text(&mut phases, st), "qkaXmo", "as typed");
    phases
        .lease()
        .update(st, |m, marks| m.enabled_a.set(marks, false));
    step_frame(&mut phases, d, false);
    let late = paste(&phases, p, "Z");
    send_inputs(&mut phases, p, d, &[all, cut, late]);
    assert_eq!(
        primary_text(&mut phases, st),
        "qkaXmo",
        "disabled: unchanged"
    );
    assert_eq!(phases.take_clipboard(), None, "nothing copied");
    assert!(phases.take_beep(), "passed on, and nothing answered");
}

/// The form under a root that takes keys and counts the menu commands
/// that reach it (`bubbled_keys`): a command the field answers never does.
struct CountingRoot {
    inner: Root<FormScreen>,
    st: StateId<FormState>,
}

impl Body for CountingRoot {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut kui_core::phase::BuildCx<'_>) {
        self.inner.build(rd, cx);
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut kui_core::phase::MeasureCx<'_>) -> Size {
        self.inner.measure(rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut kui_core::phase::PlaceCx<'_>) {
        self.inner.place(rd, cx);
    }

    fn event(&mut self, cx: &mut kui_core::phase::EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Command { .. } = *event {
            cx.update(self.st, |m, marks| m.bubbled_keys.edit(marks, |n| *n += 1));
            return Handled::Yes;
        }
        Handled::No
    }
}

/// The form under a [`CountingRoot`], its primary field bounded at `max`
/// bytes and focused.
fn bounded_form(max: usize) -> (Phases, StateId<FormState>, Pending, FrameDelta) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(480, 260, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| FormState {
            primary: FieldState::new(cx),
            secondary: FieldState::new(cx),
            enabled_a: cx.local(true),
            changes_a: cx.local(0),
            submits_a: cx.local(0),
            bubbled_keys: cx.local(0),
            field_width: cx.local(180.0),
            max_a: cx.local(max),
        });
        (themes, st)
    };
    let screen = FormScreen {
        st: Some(st),
        style,
    };
    let mut phases = unrooted.root(CountingRoot {
        inner: Root::with_look(screen, themes.look()),
        st,
    });
    {
        let mut lease = phases.lease();
        let root = lease.root();
        lease.set_flags(root, NodeFlags::KEYS).unwrap();
    }
    let (mut pending, mut delta) = (Pending::new(), FrameDelta::with_capacity(CAP));
    step_frame(&mut phases, &mut delta, true);
    let field = nodes_of::<PrimaryFieldBody>(&phases)[0];
    let center = center_of(&phases, field);
    send_inputs(&mut phases, &mut pending, &mut delta, &click(center));
    assert_eq!(phases.focused(), Some(field));
    (phases, st, pending, delta)
}

/// Put `text` in the primary field, as the program does.
fn set_primary(phases: &mut Phases, st: StateId<FormState>, text: &str) {
    phases.lease().update(st, |m, marks| {
        let _ = m.primary.set_text(marks, text);
    });
}

/// Apply `edit` to the primary field's value, as the program does.
fn edit_primary(phases: &mut Phases, st: StateId<FormState>, edit: Edit<'_>) {
    phases.lease().update(st, |m, marks| {
        let _ = m.primary.edit(marks, |v| v.apply(edit));
    });
}

/// The primary field's changes (`on_change`) so far.
fn changes_a(phases: &mut Phases, st: StateId<FormState>) -> u32 {
    let lease = phases.lease();
    *lease.state(st).unwrap().changes_a.get(&lease)
}

/// The commands that reached the [`CountingRoot`].
fn bubbled(phases: &mut Phases, st: StateId<FormState>) -> u32 {
    let lease = phases.lease();
    *lease.state(st).unwrap().bubbled_keys.get(&lease)
}

/// Whether the primary field holds a marked composition.
fn primary_marked(phases: &mut Phases, st: StateId<FormState>) -> bool {
    let lease = phases.lease();
    let value = lease.state(st).unwrap().primary.get(&lease);
    value.buffer().marked().is_some()
}

/// An Undo and a Redo stop at a field the user typed in, with a beep for
/// each press, so an ancestor that undoes something of its own (a
/// dashboard's layout) does not while the user types; they go on to it
/// from a field nothing was typed in.
#[test]
fn a_typed_in_field_keeps_undo_and_redo_from_its_ancestors() {
    let (mut phases, st, mut pending, mut delta) = bounded_form(DEFAULT_FIELD_MAX_BYTES);
    let (p, d) = (&mut pending, &mut delta);
    let both = [command(Command::Undo), command(Command::Redo)];
    send_inputs(&mut phases, p, d, &both);
    assert_eq!(bubbled(&mut phases, st), 2, "nothing typed");
    assert!(!phases.take_beep(), "the root answered");
    type_str(&mut phases, p, d, "a");
    for command in both {
        send_inputs(&mut phases, p, d, &[command]);
        assert!(phases.take_beep(), "{command:?}");
    }
    let held = [repeated(Command::Undo), repeated(Command::Redo)];
    send_inputs(&mut phases, p, d, &held);
    assert!(!phases.take_beep(), "a held chord's repeats are silent");
    assert_eq!(bubbled(&mut phases, st), 2, "kept");
    assert_eq!(primary_text(&mut phases, st), "a");
}

/// A Cut, then a Paste whose host read the pasteboard before the cut
/// reached it, all in one step: the window pastes its own cut, so the
/// field's text comes back as it began, and the host is still handed the
/// cut, with its write's number. A Paste after the step pastes its read.
#[test]
fn a_cut_then_a_paste_read_before_it_puts_the_cut_back() {
    let (mut phases, st, mut pending, mut delta) = bounded_form(DEFAULT_FIELD_MAX_BYTES);
    let (p, d) = (&mut pending, &mut delta);
    set_primary(&mut phases, st, "Entry-0123");
    let before = changes_a(&mut phases, st);
    let stale = paste_with(p, "stale", phases.clipboard_writes(), false);
    let (all, cut) = (command(Command::SelectAll), command(Command::Cut));
    send_inputs(&mut phases, p, d, &[all, cut, stale]);
    assert_eq!(primary_text(&mut phases, st), "Entry-0123", "put back");
    assert_eq!(changes_a(&mut phases, st) - before, 2, "the cut, the paste");
    assert_eq!(phases.take_clipboard(), Some((1, Arc::from("Entry-0123"))));
    let other = paste(&phases, p, "other");
    send_inputs(&mut phases, p, d, &[all, other]);
    assert_eq!(
        primary_text(&mut phases, st),
        "other",
        "the control: its read"
    );
}

/// A paste that would leave more than the field's bound (16 bytes here) is
/// refused before anything else: the text, the selection and a marked
/// composition stay, no change fires, it beeps and stops at the field.
/// One that leaves exactly the bound lands. The bound counts the bytes as
/// pasted: one whose line breaks would fold to fit is refused.
#[test]
fn a_paste_past_the_fields_bound_beeps_and_changes_nothing() {
    let (mut phases, st, mut pending, mut delta) = bounded_form(16);
    let (p, d) = (&mut pending, &mut delta);
    set_primary(&mut phases, st, "ab");
    edit_primary(&mut phases, st, Edit::SetSelection { anchor: 2, head: 2 });
    edit_primary(
        &mut phases,
        st,
        Edit::SetMarked {
            text: "c",
            selected: Utf16Range::empty(1),
            clauses: &[],
            replace: None,
        },
    );
    let at = primary_sel(&mut phases, st);
    assert_eq!(
        (primary_text(&mut phases, st), at),
        ("abc".to_owned(), Selection::caret(3))
    );
    assert!(primary_marked(&mut phases, st));
    let before = changes_a(&mut phases, st);
    let over = paste(&phases, p, "0123456789abcd");
    send_inputs(&mut phases, p, d, &[over]);
    assert_eq!(primary_text(&mut phases, st), "abc", "14 bytes: refused");
    assert_eq!(primary_sel(&mut phases, st), at);
    assert!(primary_marked(&mut phases, st), "the composition stays");
    assert_eq!(changes_a(&mut phases, st), before, "no change fired");
    assert!(phases.take_beep(), "it beeps");
    assert_eq!(bubbled(&mut phases, st), 0, "and stops at the field");
    let fits = paste(&phases, p, "0123456789abc");
    send_inputs(&mut phases, p, d, &[fits]);
    assert_eq!(primary_text(&mut phases, st), "abc0123456789abc");
    assert_eq!(
        changes_a(&mut phases, st),
        before + 1,
        "13 bytes: one change"
    );
    assert!(!phases.take_beep());
    let raw = paste(&phases, p, "abcdefg\r\nhijk\r\nlm");
    send_inputs(&mut phases, p, d, &[command(Command::SelectAll), raw]);
    assert_eq!(
        primary_text(&mut phases, st),
        "abc0123456789abc",
        "17 bytes as pasted, 15 folded: refused"
    );
    assert_eq!(changes_a(&mut phases, st), before + 1);
    assert!(phases.take_beep());
    assert_eq!(bubbled(&mut phases, st), 0);
}

/// A Paste or a Cut during a composition whose input method selected part
/// of it (a clause it was converting) commits it as typed, with the caret
/// at its end: the paste lands after the composition and replaces
/// nothing, and the cut finds nothing selected. So the bound counts no
/// selection then: a paste that would fit only in place of the clause is
/// refused, and the composition stays.
#[test]
fn a_paste_during_a_composition_lands_after_it() {
    let (mut phases, st, mut pending, mut delta) = bounded_form(16);
    let (p, d) = (&mut pending, &mut delta);
    let compose = |phases: &mut Phases| {
        set_primary(phases, st, "ab");
        edit_primary(phases, st, Edit::SetSelection { anchor: 2, head: 2 });
        edit_primary(
            phases,
            st,
            Edit::SetMarked {
                text: "kana",
                selected: Utf16Range::new(0, 2),
                clauses: &[],
                replace: None,
            },
        );
        let clause = Selection { anchor: 2, head: 4 };
        assert_eq!(primary_sel(phases, st), clause, "the clause is selected");
    };
    compose(&mut phases);
    let x = paste(&phases, p, "X");
    send_inputs(&mut phases, p, d, &[x]);
    assert_eq!(
        primary_text(&mut phases, st),
        "abkanaX",
        "after it, as typed"
    );
    assert_eq!(primary_sel(&mut phases, st), Selection::caret(7));
    assert!(!primary_marked(&mut phases, st), "committed");
    assert!(!phases.take_beep());
    // 6 bytes and 11 pasted: 17, refused; in place of the clause 15 would
    // have fit.
    compose(&mut phases);
    let eleven = paste(&phases, p, "0123456789a");
    send_inputs(&mut phases, p, d, &[eleven]);
    assert_eq!(primary_text(&mut phases, st), "abkana", "17 bytes: refused");
    assert!(phases.take_beep());
    assert!(primary_marked(&mut phases, st), "the composition stays");
    let ten = paste(&phases, p, "0123456789");
    send_inputs(&mut phases, p, d, &[ten]);
    assert_eq!(
        primary_text(&mut phases, st),
        "abkana0123456789",
        "the control: 16 bytes land"
    );
    compose(&mut phases);
    send_inputs(&mut phases, p, d, &[command(Command::Cut)]);
    assert_eq!(primary_text(&mut phases, st), "abkana", "as typed");
    assert!(!primary_marked(&mut phases, st), "committed");
    assert!(phases.take_beep(), "nothing selected to cut");
    assert_eq!(phases.take_clipboard(), None);
}

/// The bound counts what a paste leaves: the field's text less the
/// selection the paste replaces, plus the paste. At the bound with 10
/// bytes selected, an 11-byte paste is refused and a 10-byte one lands. A
/// held Cmd-V's pile-up stops at the bound: after a paste of the default
/// bound into an empty field, a second at the caret is refused.
#[test]
fn a_paste_counts_the_selection_it_replaces() {
    let (mut phases, st, mut pending, mut delta) = bounded_form(16);
    let (p, d) = (&mut pending, &mut delta);
    set_primary(&mut phases, st, "0123456789abcdef");
    let ten = Selection {
        anchor: 3,
        head: 13,
    };
    edit_primary(
        &mut phases,
        st,
        Edit::SetSelection {
            anchor: ten.anchor,
            head: ten.head,
        },
    );
    let eleven = paste(&phases, p, "ABCDEFGHIJK");
    send_inputs(&mut phases, p, d, &[eleven]);
    assert_eq!(primary_text(&mut phases, st), "0123456789abcdef");
    assert_eq!(primary_sel(&mut phases, st), ten, "11 bytes: refused");
    assert!(phases.take_beep());
    let fits = paste(&phases, p, "ABCDEFGHIJ");
    send_inputs(&mut phases, p, d, &[fits]);
    assert_eq!(primary_text(&mut phases, st), "012ABCDEFGHIJdef", "10 land");
    assert!(!phases.take_beep());
    phases
        .lease()
        .update(st, |m, marks| m.max_a.set(marks, DEFAULT_FIELD_MAX_BYTES));
    set_primary(&mut phases, st, "");
    step_frame(&mut phases, d, false);
    let block = "x".repeat(DEFAULT_FIELD_MAX_BYTES);
    let first = paste(&phases, p, &block);
    send_inputs(&mut phases, p, d, &[first]);
    let len = |phases: &mut Phases| primary_text(phases, st).len();
    assert_eq!(len(&mut phases), DEFAULT_FIELD_MAX_BYTES, "the first lands");
    assert!(!phases.take_beep());
    let second = paste(&phases, p, &block);
    send_inputs(&mut phases, p, d, &[second]);
    assert_eq!(
        len(&mut phases),
        DEFAULT_FIELD_MAX_BYTES,
        "the second: refused"
    );
    assert!(phases.take_beep());
}

/// The program's own text is not bounded, so a field can hold more than
/// its bound: it refuses a paste at its caret without panicking, and takes
/// one that replaces enough of it.
#[test]
fn a_field_over_its_bound_refuses_a_paste_without_panicking() {
    let (mut phases, st, mut pending, mut delta) = bounded_form(16);
    let (p, d) = (&mut pending, &mut delta);
    let held = "y".repeat(21);
    set_primary(&mut phases, st, &held);
    assert_eq!(
        primary_text(&mut phases, st),
        held,
        "set text is not bounded"
    );
    let one = paste(&phases, p, "z");
    send_inputs(&mut phases, p, d, &[one]);
    assert_eq!(primary_text(&mut phases, st), held, "refused");
    assert!(phases.take_beep());
    let three = paste(&phases, p, "abc");
    send_inputs(&mut phases, p, d, &[command(Command::SelectAll), three]);
    assert_eq!(primary_text(&mut phases, st), "abc", "replacing all of it");
    assert!(!phases.take_beep());
}

/// A held Cmd-V past the bound beeps once, for its press: its repeats are
/// refused in silence. So are an empty paste's repeats, and a held Cmd-C's
/// with nothing selected.
#[test]
fn a_held_paste_past_the_bound_beeps_once() {
    let (mut phases, st, mut pending, mut delta) = bounded_form(16);
    let (p, d) = (&mut pending, &mut delta);
    set_primary(&mut phases, st, "abc");
    let seen = phases.clipboard_writes();
    for text in ["0123456789abcd", ""] {
        let press = paste_with(p, text, seen, false);
        send_inputs(&mut phases, p, d, &[press]);
        assert!(phases.take_beep(), "{text:?}: the press beeps");
        for _ in 0..2 {
            let held = paste_with(p, text, seen, true);
            send_inputs(&mut phases, p, d, &[held]);
            assert!(!phases.take_beep(), "{text:?}: a repeat does not");
        }
    }
    send_inputs(&mut phases, p, d, &[command(Command::Copy)]);
    assert!(phases.take_beep(), "nothing selected: the press beeps");
    for _ in 0..2 {
        send_inputs(&mut phases, p, d, &[repeated(Command::Copy)]);
        assert!(!phases.take_beep(), "a repeat does not");
    }
    assert_eq!(primary_text(&mut phases, st), "abc");
    assert_eq!(phases.take_clipboard(), None);
    assert_eq!(bubbled(&mut phases, st), 0);
}

/// A field made with [`TextField::new`], bounded at `max` when given, in a
/// window of its own and focused.
#[derive(PartialEq)]
struct PlainScreen {
    st: StateId<FieldState>,
    style: StyleId,
    max: Option<usize>,
}

impl Component for PlainScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let field = TextField::new(self.st, self.style).width(180.0);
        ui.add(match self.max {
            Some(max) => field.max_bytes(max),
            None => field,
        });
    }
}

fn plain_field(max: Option<usize>) -> (Phases, StateId<FieldState>, Pending, FrameDelta) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 120, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        (themes, lease.insert_state(FieldState::new))
    };
    let mut phases = unrooted.root(themes.root(PlainScreen { st, style, max }));
    let (mut pending, mut delta) = (Pending::new(), FrameDelta::with_capacity(CAP));
    step_frame(&mut phases, &mut delta, true);
    let field = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases)[0];
    let center = center_of(&phases, field);
    send_inputs(&mut phases, &mut pending, &mut delta, &click(center));
    assert_eq!(phases.focused(), Some(field));
    (phases, st, pending, delta)
}

/// A plain field takes the default bound: that many bytes land in an empty
/// field and one more is refused. `usize::MAX` lifts it, and a field's own
/// bound rules, not the default.
#[test]
fn a_plain_field_takes_the_default_bound() {
    let len = |phases: &mut Phases, st: StateId<FieldState>| {
        let lease = phases.lease();
        lease.state(st).unwrap().text(&lease).len()
    };
    let rows = [
        (None, DEFAULT_FIELD_MAX_BYTES, DEFAULT_FIELD_MAX_BYTES + 1),
        (Some(usize::MAX), 4 * DEFAULT_FIELD_MAX_BYTES, usize::MAX),
        (Some(16), 16, 17),
    ];
    for (max, takes, refuses) in rows {
        let (mut phases, st, mut pending, mut delta) = plain_field(max);
        let (p, d) = (&mut pending, &mut delta);
        let fits = paste(&phases, p, &"d".repeat(takes));
        send_inputs(&mut phases, p, d, &[fits]);
        assert_eq!(len(&mut phases, st), takes, "{max:?}: {takes} land");
        assert!(!phases.take_beep(), "{max:?}");
        if refuses == usize::MAX {
            continue;
        }
        let over = paste(&phases, p, &"e".repeat(refuses));
        send_inputs(&mut phases, p, d, &[command(Command::SelectAll), over]);
        assert_eq!(len(&mut phases, st), takes, "{max:?}: {refuses} refused");
        assert!(phases.take_beep(), "{max:?}");
    }
}

fn assert_pointer_clicks_and_drag_at_scale(scale: f32) {
    let (mut phases, st, _themes, style, f1, _f2) = setup_form(scale);
    let mut pending = Pending::new();
    let mut delta = FrameDelta::with_capacity(CAP);

    let sample = "café alpha beta gamma delta epsilon zeta eta theta iota kappa";
    phases.lease().update(st, |m, marks| {
        let _ = m.primary.set_text(marks, sample);
    });
    step_frame(&mut phases, &mut delta, false);

    let rect = bounds_of(&phases, f1);
    let insets = kui_widgets::probe::FEEL
        .recipe(Part::SUNKEN, Finish::Neutral)
        .layout
        .insets;
    let clip_x0 = rect[0] + insets.left;
    let inner_w = (rect[2] - rect[0]) - insets.left - insets.right;
    let mid_y = 0.5 * (rect[1] + rect[3]);

    // Compute exact caret stops and UTF-8 byte offsets at `scale`.
    let mut stops = Vec::new();
    let mut stop_bytes = Vec::new();
    {
        let engine = phases.text_mut().unwrap();
        let shaped = engine.shape(sample, style, None, scale).unwrap();
        shaped.caret_stops(sample, &mut stops, &mut stop_bytes);
    }
    let x_after_cafe = stops[4] / scale; // 4th grapheme boundary = byte 5 ("café")
    let click_cafe = Point::new(clip_x0 + x_after_cafe, mid_y);

    // Click focuses field (focus ring shows on pointer focus too!) and places caret at byte 5.
    send_inputs(&mut phases, &mut pending, &mut delta, &click(click_cafe));
    assert_eq!(phases.focused(), Some(f1));
    assert!(phases.body::<PrimaryFieldBody>(f1).unwrap().is_focused());
    {
        let lease = phases.lease();
        assert_eq!(
            lease.state(st).unwrap().primary.get(&lease).selection(),
            Selection::caret(5),
            "scale={scale}: unscrolled click after café"
        );
    }

    // Shift-click at start of field extends selection backward to byte 0 ("café").
    let click_start = Point::new(clip_x0, mid_y);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[down_mod(click_start, Modifiers::SHIFT), up(click_start)],
    );
    {
        let lease = phases.lease();
        let sel = lease.state(st).unwrap().primary.get(&lease).selection();
        assert_eq!(sel, Selection { anchor: 5, head: 0 });
        assert_eq!(
            lease.state(st).unwrap().primary.get(&lease).selected_text(),
            "café"
        );
    }

    // Drag from near left edge past the right edge of the field: selection extends
    // AND scroll_x auto-scrolls > 0!
    let drag_start = Point::new(clip_x0 + 10.0, mid_y);
    let drag_past_right = Point::new(rect[2] + 90.0, mid_y);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            down(drag_start),
            move_to(drag_past_right),
            move_to(Point::new(rect[2] + 160.0, mid_y)),
            up(Point::new(rect[2] + 160.0, mid_y)),
        ],
    );
    {
        let lease = phases.lease();
        let val = lease.state(st).unwrap().primary.get(&lease);
        assert!(
            !val.selection().is_caret(),
            "drag created non-empty selection"
        );
        assert!(
            val.scroll_x() > 0.0,
            "drag past right edge scrolled: {}",
            val.scroll_x()
        );
    }

    assert_scrolled_click_and_control(
        &mut phases,
        st,
        &mut pending,
        &mut delta,
        scale,
        clip_x0,
        inner_w,
        mid_y,
        &stops,
        &stop_bytes,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "test helper receives harness handles and precomputed caret stops directly"
)]
fn assert_scrolled_click_and_control(
    phases: &mut Phases,
    st: StateId<FormState>,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    scale: f32,
    clip_x0: f32,
    inner_w: f32,
    mid_y: f32,
    stops: &[f32],
    stop_bytes: &[u32],
) {
    // End scrolls all the way to the right; click a visible grapheme while
    // horizontally scrolled (`scroll_x > 0`) and assert exact byte match!
    send_inputs(
        phases,
        pending,
        delta,
        &key_tap(NamedKey::End, Modifiers::NONE),
    );
    let scroll_at_end = {
        let lease = phases.lease();
        lease.state(st).unwrap().primary.shown_scroll(&lease)
    };
    assert!(
        scroll_at_end > 80.0,
        "scale={scale}: End scrolled right: {scroll_at_end}"
    );

    let (target_k, screen_dx) = stops
        .iter()
        .enumerate()
        .find_map(|(k, &sx)| {
            let dx = sx / scale - scroll_at_end;
            (dx > 20.0 && dx < inner_w - 20.0).then_some((k, dx))
        })
        .expect("visible grapheme stop inside scrolled viewport");
    let expected_scrolled_byte = stop_bytes[target_k] as usize;
    let scrolled_click = Point::new(clip_x0 + screen_dx, mid_y);
    send_inputs(phases, pending, delta, &click(scrolled_click));
    assert_eq!(
        primary_sel(phases, st),
        Selection::caret(expected_scrolled_byte),
        "scale={scale}: scrolled click at dx={screen_dx} (scroll={scroll_at_end}) must hit exact byte {expected_scrolled_byte}"
    );

    // Positive control: at `scroll_x == 0`, clicking the exact same screen point
    // lands on a strictly earlier byte (proving `+ eff_scroll` is exercised).
    send_inputs(
        phases,
        pending,
        delta,
        &key_tap(NamedKey::Home, Modifiers::NONE),
    );
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().primary.shown_scroll(&lease), 0.0);
    }
    send_inputs(phases, pending, delta, &click(scrolled_click));
    let unscrolled_byte = primary_sel(phases, st).head;
    assert!(
        unscrolled_byte < expected_scrolled_byte,
        "scale={scale}: control failed (unscrolled={unscrolled_byte} vs scrolled={expected_scrolled_byte})"
    );

    // Programmatic SetText to short string clamps both selection and shown_scroll to 0!
    phases.lease().update(st, |m, marks| {
        let _ = m.primary.set_text(marks, "ok");
    });
    step_frame(phases, delta, false);
    {
        let lease = phases.lease();
        let field = &lease.state(st).unwrap().primary;
        let val = field.get(&lease);
        assert_eq!(val.text(), "ok");
        assert_eq!(val.selection(), Selection::caret(2));
        assert_eq!(field.shown_scroll(&lease), 0.0);
    }
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn pointer_click_to_caret_shift_click_drag_select_and_auto_scroll() {
    assert_pointer_clicks_and_drag_at_scale(1.0);
    assert_pointer_clicks_and_drag_at_scale(2.0);
}

#[test]
fn size_boundary_typing_200_chars_triggers_zero_measure_and_place_and_disabled_interlock() {
    let (mut phases, st, themes, _style, f1, f2) = setup_form(2.0);
    let mut pending = Pending::new();
    let mut delta = FrameDelta::with_capacity(CAP);

    let before_rect = phases.rect(f1).unwrap();
    let at = center_of(&phases, f1);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(at), down(at), up(at)],
    );
    assert_eq!(phases.take_cursor(), Some(CursorIcon::Text));

    // Type 200 characters one keystroke + frame at a time into f1 inside Flex:
    // MUST trigger 0 Measure and 0 Place across the ENTIRE tree across all 200
    // typed frames, keep outer Size identical, and stay within reserve!
    let long_200: String = "0123456789".repeat(20);
    let mut total_measure = 0u64;
    let mut total_place = 0u64;
    let mut total_paint = 0u64;
    for ch in long_200.chars() {
        let mut buf = [0u8; 4];
        let slice = ch.encode_utf8(&mut buf);
        let down_ev = char_key(&mut pending, ch, Modifiers::NONE, slice);
        let up_ev = Input::Key {
            key: Key::Character(ch),
            code: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(Instant::now()),
        };
        let (v, shown) = send_inputs(&mut phases, &mut pending, &mut delta, &[down_ev, up_ev]);
        assert!(shown, "each typed char repaints");
        total_measure += v.lane(MEASURE);
        total_place += v.lane(PLACE);
        total_paint += v.lane(PAINT);
    }
    assert_eq!(
        total_measure, 0,
        "typing 200 chars across 200 frames must trigger 0 Measure visits"
    );
    assert_eq!(
        total_place, 0,
        "typing 200 chars across 200 frames must trigger 0 Place visits"
    );
    assert_eq!(total_paint, 200, "each typed char painted the field once");
    assert_eq!(
        phases.rect(f1).unwrap(),
        before_rect,
        "outer size unchanged"
    );
    {
        let lease = phases.lease();
        assert!(
            lease.state(st).unwrap().primary.shown_scroll(&lease) > 500.0,
            "scrolled far right for 200 chars"
        );
    }
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);

    // In-test positive control + prop-driven resize: changing `field_width`
    // from 180 -> 110 DOES run Measure (`>= 1`) and Place (`>= 1`), and Place's
    // tracked `placement` cell updates `inner_row` in the SAME frame (`deferred == 0`)!
    phases.lease().update(st, |m, marks| {
        m.field_width.set(marks, 110.0);
    });
    let (v_resize, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert!(
        v_resize.lane(MEASURE) >= 1,
        "in-test control: width prop change must run Measure"
    );
    assert!(
        v_resize.lane(PLACE) >= 1,
        "in-test control: width prop change must run Place"
    );
    assert_eq!(phases.rect(f1).unwrap()[2], 110.0);
    assert!(
        v_resize.lane(PROPS) >= 1,
        "resize updated Props in same frame"
    );
    let inner_row_id = phases.nodes().node(f1).unwrap().rows().get(0).unwrap();
    let row_write = delta
        .rows()
        .iter()
        .find(|w| w.id == inner_row_id)
        .expect("resize emitted updated inner_row");
    assert_eq!(
        row_write.row.params[2],
        110.0 - 8.0,
        "inner_row clip right edge matches resized width"
    );

    // Viewport-driven resize with UNCHANGED TextField props (`0` Build visits):
    // `f2` is inside `padding(16)` -> max width shrinks `110 -> 88`; only `Place`'s
    // tracked `placement` cell dirties `Props` so `f2`'s `inner_row` updates in the same frame!
    phases.set_viewport((120.0 * 2.0) as u32, (260.0 * 2.0) as u32, 2.0);
    let (v_vp, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(v_vp.lane(BUILD), 0, "viewport resize must not run Build");
    assert_eq!(phases.rect(f2).unwrap()[2], 88.0);
    let inner_row_2 = phases.nodes().node(f2).unwrap().rows().get(0).unwrap();
    let row_write_2 = delta
        .rows()
        .iter()
        .find(|w| w.id == inner_row_2)
        .expect("viewport resize emitted updated inner_row for f2 via Place placement cell");
    assert_eq!(
        row_write_2.row.params[2],
        88.0 - 8.0,
        "f2 inner_row clip right edge matches viewport-constrained width"
    );
    phases.set_viewport((480.0 * 2.0) as u32, (260.0 * 2.0) as u32, 2.0);
    step_frame(&mut phases, &mut delta, false);

    // Feel switch changing Part::SUNKEN insets also updates inner_row in same frame.
    let wide_id = themes.add_feel(&mut phases.lease(), &WIDE_BAY_FEEL);
    themes.set_feel(&mut phases.lease(), wide_id);
    let (_, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    let row_after_feel = delta
        .rows()
        .iter()
        .find(|w| w.id == inner_row_id)
        .expect("feel switch emitted updated inner_row");
    assert_eq!(row_after_feel.row.params[0], 16.0);
    assert_eq!(row_after_feel.row.params[2], 110.0 - 16.0);
    themes.set_feel(&mut phases.lease(), FeelId::INSTALLED);
    step_frame(&mut phases, &mut delta, false);

    assert_disabled_interlock(&mut phases, st, &mut pending, &mut delta, f1, f2);
}

fn assert_disabled_interlock(
    phases: &mut Phases,
    st: StateId<FormState>,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    f1: NodeId,
    f2: NodeId,
) {
    // Disable f1: drops FOCUSABLE, cursor returns None, clicks & keys ignored,
    // text drawn in Token::MutedDim, no caret or focus ring!
    phases.lease().update(st, |m, marks| {
        m.enabled_a.set(marks, false);
    });
    step_frame(phases, delta, false);
    assert!(
        !phases
            .nodes()
            .node(f1)
            .unwrap()
            .flags()
            .contains(NodeFlags::FOCUSABLE)
    );
    // Typing into an already-focused field after it becomes disabled is ignored.
    let text_before_disabled = primary_text(phases, st);
    type_str(phases, pending, delta, "IGNORED");
    assert_eq!(primary_text(phases, st), text_before_disabled);
    // So is a menu's Select All: it selects nothing, and nothing answers it.
    let selection = primary_sel(phases, st);
    assert!(!phases.take_beep(), "none owed before it");
    send_inputs(phases, pending, delta, &[command(Command::SelectAll)]);
    assert_eq!(primary_sel(phases, st), selection);
    assert!(phases.take_beep(), "the disabled field passed it on");

    // Move focus away to f2 via Tab (f1 is out of Tab order!), then click disabled f1:
    // clicking disabled f1 cannot re-focus it, resets OS cursor from Text -> Default, and edits nothing.
    send_inputs(
        phases,
        pending,
        delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    assert_eq!(phases.focused(), Some(f2));
    let at_dis = center_of(phases, f1);
    send_inputs(
        phases,
        pending,
        delta,
        &[move_to(at_dis), down(at_dis), up(at_dis)],
    );
    assert_eq!(
        phases.take_cursor(),
        Some(CursorIcon::Default),
        "disabled field returns None from cursor(), resetting OS cursor from Text to Default"
    );
    assert_ne!(
        phases.focused(),
        Some(f1),
        "disabled field cannot take focus on click"
    );
    assert_eq!(primary_text(phases, st), text_before_disabled);
    assert_eq!(phases.recheck_paint(), []);
}

#[derive(PartialEq)]
struct PixelFieldScreen {
    st: Option<StateId<FieldState>>,
    style: StyleId,
}

impl Component for PixelFieldScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st.unwrap();
        ui.padding(EdgeInsets::all(24.0)).show(|ui| {
            ui.sized(SizedBox::fixed(Size::new(140.0, 34.0)))
                .show(|ui| {
                    ui.add(TextField::new(st, self.style).placeholder("Placeholder"));
                });
        });
    }
}

fn make_focused_pixel_field(
    width_px: u32,
    height_px: u32,
    scale: f32,
) -> (
    Phases,
    StateId<FieldState>,
    NodeId,
    OracleMirror,
    FrameDelta,
    Pending,
) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(width_px, height_px, scale);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(FieldState::new);
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(PixelFieldScreen {
        st: Some(st),
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut mirror = OracleMirror::new(&library());
    step_frame(&mut phases, &mut delta, true);
    mirror.apply(&delta);
    let node = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases)[0];
    let mut pending = Pending::new();
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    mirror.apply(&delta);
    (phases, st, node, mirror, delta, pending)
}

fn assert_clipped_pixels_at_scale(scale: f32) {
    let width_px = (220.0_f32 * scale) as u32;
    let height_px = (90.0_f32 * scale) as u32;

    let (phases_a, _st_a, node_a, mirror_a, _, _) =
        make_focused_pixel_field(width_px, height_px, scale);
    let img_empty = mirror_a.render(width_px, height_px, scale, true);

    let (mut phases_b, st_b, node_b, mut mirror_b, mut delta_b, mut pend_b) =
        make_focused_pixel_field(width_px, height_px, scale);
    let long_text = "MMMMMM-MMMMMM-café-MMMMMM-MMMMMM-über-MMMMMM-MMMMMM";
    type_str(&mut phases_b, &mut pend_b, &mut delta_b, long_text);
    mirror_b.apply(&delta_b);

    // Move back 14 chars and extend selection left by 28 chars so text + selection
    // extend well beyond BOTH edges of the 124 pt inner clip box.
    for _ in 0..14 {
        send_inputs(
            &mut phases_b,
            &mut pend_b,
            &mut delta_b,
            &key_tap(NamedKey::ArrowLeft, Modifiers::NONE),
        );
        mirror_b.apply(&delta_b);
    }
    for _ in 0..28 {
        send_inputs(
            &mut phases_b,
            &mut pend_b,
            &mut delta_b,
            &key_tap(NamedKey::ArrowLeft, Modifiers::SHIFT),
        );
        mirror_b.apply(&delta_b);
    }
    {
        let lease = phases_b.lease();
        assert!(
            lease.state(st_b).unwrap().shown_scroll(&lease) > 10.0,
            "scale={scale}: scrolled mid-string"
        );
    }

    let img_clipped = mirror_b.render(width_px, height_px, scale, true);
    let img_unclipped = mirror_b.render(width_px, height_px, scale, false);

    let b = bounds_of(&phases_b, node_b);
    assert_eq!(b, bounds_of(&phases_a, node_a));
    let insets = kui_widgets::probe::FEEL
        .recipe(Part::SUNKEN, Finish::Neutral)
        .layout
        .insets;
    let left = ((b[0] + insets.left) * scale).round() as u32;
    let top = ((b[1] + insets.top) * scale).round() as u32;
    let right = ((b[2] - insets.right) * scale).round() as u32;
    let bottom = ((b[3] - insets.bottom) * scale).round() as u32;

    let mut outside_diffs = 0u32;
    let mut unclipped_bleed = 0u32;
    for y in 0..height_px {
        for x in 0..width_px {
            let inside_clip = x >= left && x < right && y >= top && y < bottom;
            if !inside_clip {
                let pe = img_empty.image().get_pixel(x, y).0;
                if pe != img_clipped.image().get_pixel(x, y).0 {
                    outside_diffs += 1;
                }
                if pe != img_unclipped.image().get_pixel(x, y).0 {
                    unclipped_bleed += 1;
                }
            }
        }
    }
    assert_eq!(outside_diffs, 0, "scale={scale}: 0 bleed outside clip");
    assert!(
        unclipped_bleed > 50,
        "scale={scale}: positive control: unclipped bleeds ({unclipped_bleed} px)"
    );

    // Focus ring (`Token::Accent`) visible 1..3 pt outside the field box.
    let rx = ((b[0] - 2.0) * scale).floor() as u32;
    let ry = ((0.5 * (b[1] + b[3])) * scale).floor() as u32;
    let ring_color = img_clipped.image().get_pixel(rx, ry).0;
    assert!(
        near(ring_color, srgb_of(Token::Accent).rgb, 4),
        "scale={scale}: focus ring pixel at ({rx},{ry}) = {ring_color:?}"
    );

    let accent_rgb = srgb_of(Token::Accent).rgb;
    let bay_rgb = srgb_of(Token::Bay).rgb;
    let mut caret_pixels = 0u32;
    let mut changed_inside = 0u32;
    for y in top..bottom {
        for x in left..right {
            let p = img_clipped.image().get_pixel(x, y).0;
            if near(p, accent_rgb, 6) {
                caret_pixels += 1;
            }
            if !near(p, bay_rgb, 3) {
                changed_inside += 1;
            }
        }
    }
    assert!(caret_pixels >= (10.0 * scale) as u32);
    assert!(changed_inside > 100);

    // End of long text: caret at far right edge stays visible inside clip!
    send_inputs(
        &mut phases_b,
        &mut pend_b,
        &mut delta_b,
        &key_tap(NamedKey::End, Modifiers::NONE),
    );
    mirror_b.apply(&delta_b);
    let img_end = mirror_b.render(width_px, height_px, scale, true);
    let mut right_edge_caret_px = 0u32;
    for y in top..bottom {
        for x in (right - (4.0 * scale) as u32)..right {
            if near(img_end.image().get_pixel(x, y).0, accent_rgb, 6) {
                right_edge_caret_px += 1;
            }
        }
    }
    assert!(
        right_edge_caret_px >= (10.0 * scale) as u32,
        "scale={scale}: caret at end inside right clip ({right_edge_caret_px} px)"
    );

    // FULL / RESYNC reproduces exact clipped scrolled pixels bit-for-bit!
    let mut full_delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases_b, &mut full_delta, true);
    let mut fresh_mirror = OracleMirror::new(&library());
    fresh_mirror.apply(&full_delta);
    let img_resync = fresh_mirror.render(width_px, height_px, scale, true);
    let report = img_end.compare(img_resync.image(), OracleTolerance::EXACT);
    assert!(report.passed, "scale={scale}: RESYNC mismatch: {report}");
    assert_eq!(phases_b.recheck_paint(), []);
}

#[test]
fn pixel_oracle_clipping_focus_ring_selection_caret_and_resync_at_1x_and_2x() {
    for scale in [1.0_f32, 2.0_f32] {
        assert_clipped_pixels_at_scale(scale);
    }
}

#[derive(Debug, PartialEq)]
struct FieldSnap {
    rect: [f32; 4],
    quads: Vec<QuadRec>,
    glyphs: Vec<([f32; 2], GlyphKey, Paint32, u32)>,
    inner_row: RowLocal,
}

fn build_scale_field(scale: f32) -> (Phases, NodeId, OracleMirror, FrameDelta) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport((220.0 * scale) as u32, (90.0 * scale) as u32, scale);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st =
            lease.insert_state(|cx| FieldState::with_text(cx, "Entry-1234567890-café-long-string"));
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(PixelFieldScreen {
        st: Some(st),
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut mirror = OracleMirror::new(&library());
    step_frame(&mut phases, &mut delta, true);
    mirror.apply(&delta);
    let node = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases)[0];
    let mut pending = Pending::new();
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    mirror.apply(&delta);
    // Capture a full snapshot delta so segment + inner_row are both present.
    step_frame(&mut phases, &mut delta, true);
    mirror.apply(&delta);
    (phases, node, mirror, delta)
}

fn snap_field(
    phases: &Phases,
    delta: &FrameDelta,
    mirror: &OracleMirror,
    node: NodeId,
) -> FieldSnap {
    let seg = delta
        .segments()
        .iter()
        .find(|s| s.id.index() == node.index())
        .expect("field segment");
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    for run in delta.runs_of(seg) {
        if let Some(qs) = delta.run_records::<QuadRec>(run) {
            quads.extend_from_slice(qs);
        }
        if let Some(gs) = delta.run_records::<GlyphRec>(run) {
            for g in gs {
                glyphs.push((
                    g.origin,
                    mirror.resolve_key(g.slot).expect("slot"),
                    g.color(),
                    g.flags(),
                ));
            }
        }
    }
    let inner_id = phases.nodes().node(node).unwrap().rows().get(0).unwrap();
    let inner_row = *mirror.rows.get(&inner_id.index()).expect("inner row");
    FieldSnap {
        rect: phases.rect(node).unwrap(),
        quads,
        glyphs,
        inner_row,
    }
}

#[test]
fn f398_scale_invariance_two_to_one_to_two_is_bit_exact() {
    let (mut phases, node, mut mirror, delta_2a) = build_scale_field(2.0);
    let snap_2a = snap_field(&phases, &delta_2a, &mirror, node);
    assert!(
        snap_2a
            .glyphs
            .iter()
            .all(|(_, k, _, _)| k.font_size() == 28.0)
    );

    let mut delta = FrameDelta::with_capacity(CAP);
    phases.set_viewport(220, 90, 1.0);
    let (_, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    mirror.apply(&delta);
    let snap_1_inc = snap_field(&phases, &delta, &mirror, node);

    let (fresh_1, fresh_node, fresh_mirror, fresh_delta) = build_scale_field(1.0);
    assert_eq!(
        snap_1_inc,
        snap_field(&fresh_1, &fresh_delta, &fresh_mirror, fresh_node),
        "2x -> 1x matches fresh 1x bit-exact"
    );

    phases.set_viewport(440, 180, 2.0);
    let (_, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    mirror.apply(&delta);
    assert_eq!(
        snap_field(&phases, &delta, &mirror, node),
        snap_2a,
        "2x -> 1x -> 2x returns bit-exact"
    );
    assert_eq!(phases.recheck_paint(), []);
}

#[derive(PartialEq)]
struct ZeroLiteralFieldScreen {
    s_empty: StateId<FieldState>,
    s_text: StateId<FieldState>,
    s_dis: StateId<FieldState>,
    style: StyleId,
}

impl Component for ZeroLiteralFieldScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(8.0).show(|ui| {
            ui.add(TextField::new(self.s_empty, self.style).placeholder("Hint"));
            ui.add(TextField::new(self.s_text, self.style));
            ui.add(TextField::new(self.s_dis, self.style).enabled(false));
        });
    }
}

#[derive(PartialEq)]
struct PlantedLiteralField(StyleId);

struct PlantedLiteralFieldBody;

impl Body for PlantedLiteralFieldBody {
    fn measure(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        _cx: &mut kui_core::phase::MeasureCx<'_>,
    ) -> Size {
        Size::new(100.0, 30.0)
    }
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let style = rd.widget::<PlantedLiteralField>().0;
        cx.fill_rect([0.0, 0.0, 2.0, 16.0], Paint::Literal(Color::RED));
        cx.text_str(
            [4.0, 4.0],
            "Lit",
            style,
            kui_core::layout::Align2::LEFT_TOP,
            Paint::Literal(Color::WHITE),
        );
    }
}

impl Widget for PlantedLiteralField {
    type Body = PlantedLiteralFieldBody;
    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::of(CatalogId::TEST, 9)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }
    fn make() -> Self::Body {
        PlantedLiteralFieldBody
    }
}

#[derive(PartialEq)]
struct PlantedScreen(StyleId);

impl Component for PlantedScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(PlantedLiteralField(self.0));
    }
}

#[test]
fn zero_literal_colours_across_all_field_states_plus_planted_control() {
    let (cfg, style) = text_config();
    // Placeholder root first, attach states after creation.
    #[derive(PartialEq)]
    struct Holder(Option<ZeroLiteralFieldScreen>);
    impl Component for Holder {
        fn view(&self, ui: &mut Ui<'_>) {
            if let Some(ref s) = self.0 {
                s.view(ui);
            }
        }
    }
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 240, 2.0);
    let (themes, s_empty, s_text, s_dis) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let a = lease.insert_state(FieldState::new);
        let b = lease.insert_state(|cx| FieldState::with_text(cx, "Selected Text"));
        let c = lease.insert_state(|cx| FieldState::with_text(cx, "Disabled Text"));
        (themes, a, b, c)
    };
    let mut phases = unrooted.root(themes.root(Holder(Some(ZeroLiteralFieldScreen {
        s_empty,
        s_text,
        s_dis,
        style,
    }))));
    let _ = (s_empty, s_text, s_dis);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);
    let fields = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases);
    assert_eq!(fields.len(), 3);
    // Hover field 0, focus field 1 & Cmd-A select all so focus ring + selection + caret + text + placeholder + disabled are all live!
    let at0 = center_of(&phases, fields[0]);
    let at1 = center_of(&phases, fields[1]);
    send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(at0)]);
    send_inputs(&mut phases, &mut pending, &mut delta, &click(at1));
    let cmd_a = char_key(&mut pending, 'a', Modifiers::SUPER, "");
    send_inputs(&mut phases, &mut pending, &mut delta, &[cmd_a]);

    let mut full = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut full, true);
    let (quads, glyphs) = assert_no_literal_records(&full);
    assert!(
        quads >= 6 && glyphs >= 25,
        "audited {quads} quads and {glyphs} glyphs"
    );

    // Positive control: planted literal quad+glyph fails the exact same gate.
    let (cfg2, style2) = text_config();
    let mut bad = Phases::new(cfg2, || {}, Root::new(PlantedScreen(style2)));
    bad.set_viewport(200, 100, 1.0);
    install_theme::<PlantedScreen>(&mut bad);
    step_frame(&mut bad, &mut full, true);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_no_literal_records(&full);
    }));
    assert!(caught.is_err(), "planted literal control must fail gate");
}

#[derive(Clone)]
struct IncSnap {
    text: String,
    sel: Selection,
    scroll_x: f32,
    enabled: bool,
    focused: bool,
    width: f32,
    slate: bool,
    teal: bool,
    scale: f32,
}

#[derive(PartialEq)]
struct IncScreen {
    st: Option<StateId<IncState>>,
    style: StyleId,
}

kui_core::state! {
    struct IncState {
        field: FieldState,
        enabled: Local<bool>,
        width: Local<f32>,
    }
}

impl Component for IncScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st.unwrap();
        let m = ui.state(st);
        let enabled = *ui.read(&m.enabled);
        let width = *ui.read(&m.width);
        ui.padding(EdgeInsets::all(12.0)).show(|ui| {
            ui.add(
                TextField::of(IncState::field(st), self.style)
                    .placeholder("Hint")
                    .width(width)
                    .enabled(enabled),
            );
        });
    }
}

fn build_inc_fresh(
    snap: &IncSnap,
) -> (
    Phases,
    StateId<IncState>,
    Themes,
    SchemeId,
    PaletteId,
    NodeId,
    OracleMirror,
    FrameDelta,
) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(
        (300.0 * snap.scale) as u32,
        (100.0 * snap.scale) as u32,
        snap.scale,
    );
    let (st, themes, slate, teal) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        if snap.slate {
            themes.set_scheme(&mut lease, slate);
        }
        if snap.teal {
            themes.set_palette(&mut lease, teal);
        }
        let st = lease.insert_state(|cx| IncState {
            field: FieldState::new(cx),
            enabled: cx.local(snap.enabled),
            width: cx.local(snap.width),
        });
        lease.update(st, |m, marks| {
            m.field.edit(marks, |v| {
                let _ = v.set_text(&snap.text);
                let _ = v.apply(kui_text::edit::Edit::SetSelection {
                    anchor: snap.sel.anchor,
                    head: snap.sel.head,
                });
                v.set_scroll_x(snap.scroll_x);
            });
        });
        (st, themes, slate, teal)
    };
    let mut phases = unrooted.root(themes.root(IncScreen {
        st: Some(st),
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut mirror = OracleMirror::new(&library());
    step_frame(&mut phases, &mut delta, true);
    mirror.apply(&delta);
    let node = nodes_of::<TextFieldBody<Lens<IncState, FieldState>>>(&phases)[0];
    if snap.focused && snap.enabled {
        let mut pending = Pending::new();
        send_inputs(
            &mut phases,
            &mut pending,
            &mut delta,
            &key_tap(NamedKey::Tab, Modifiers::NONE),
        );
        mirror.apply(&delta);
    }
    step_frame(&mut phases, &mut delta, true);
    mirror.apply(&delta);
    (phases, st, themes, slate, teal, node, mirror, delta)
}

#[test]
fn incremental_equals_fresh_across_typing_selection_scroll_focus_disable_clear_and_theme() {
    let mut snap = IncSnap {
        text: String::new(),
        sel: Selection::caret(0),
        scroll_x: 0.0,
        enabled: true,
        focused: false,
        width: 140.0,
        slate: false,
        teal: false,
        scale: 2.0,
    };
    let (mut inc, st, themes, slate, teal, node, mut mirror, _d0) = build_inc_fresh(&snap);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();

    let verify = |label: &str, inc: &mut Phases, mirror: &mut OracleMirror, snap: &mut IncSnap| {
        assert_eq!(inc.recheck_paint(), [], "{label}: recheck_paint");
        {
            let lease = inc.lease();
            let val = lease.state(st).unwrap().field.get(&lease);
            snap.text = val.text().to_owned();
            snap.sel = val.selection();
            snap.scroll_x = val.scroll_x();
            snap.focused = inc.focused() == Some(node);
        }
        let mut full_inc = FrameDelta::with_capacity(CAP);
        step_frame(inc, &mut full_inc, true);
        mirror.apply(&full_inc);
        let inc_snap = snap_field(inc, &full_inc, mirror, node);

        let (fresh, _, _, _, _, f_node, f_mirror, f_delta) = build_inc_fresh(snap);
        let fresh_snap = snap_field(&fresh, &f_delta, &f_mirror, f_node);
        assert_eq!(inc_snap, fresh_snap, "{label}: incremental != fresh");
    };

    verify("initial placeholder", &mut inc, &mut mirror, &mut snap);

    // 1. Focus via Tab
    send_inputs(
        &mut inc,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    mirror.apply(&delta);
    verify("focused empty", &mut inc, &mut mirror, &mut snap);

    // 2. Type long text (scrolls horizontally)
    type_str(
        &mut inc,
        &mut pending,
        &mut delta,
        "Entry-café-0123456789-ABCDEFGHIJKLMN",
    );
    mirror.apply(&delta);
    verify("typed scrolled", &mut inc, &mut mirror, &mut snap);

    // 3. Shift-Option-Left selection
    send_inputs(
        &mut inc,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowLeft, Modifiers::ALT | Modifiers::SHIFT),
    );
    mirror.apply(&delta);
    verify("selected", &mut inc, &mut mirror, &mut snap);

    // 4. Resize width narrower
    snap.width = 100.0;
    inc.lease().update(st, |m, marks| {
        m.width.set(marks, 100.0);
    });
    step_frame(&mut inc, &mut delta, false);
    mirror.apply(&delta);
    verify("resized narrow", &mut inc, &mut mirror, &mut snap);

    // 5. Scheme + palette switch
    snap.slate = true;
    snap.teal = true;
    themes.set_scheme(&mut inc.lease(), slate);
    themes.set_palette(&mut inc.lease(), teal);
    step_frame(&mut inc, &mut delta, false);
    mirror.apply(&delta);
    verify("theme switched", &mut inc, &mut mirror, &mut snap);

    // 6. Disable
    snap.enabled = false;
    inc.lease().update(st, |m, marks| {
        m.enabled.set(marks, false);
    });
    step_frame(&mut inc, &mut delta, false);
    mirror.apply(&delta);
    verify("disabled", &mut inc, &mut mirror, &mut snap);

    // 7. Re-enable & Clear
    snap.enabled = true;
    inc.lease().update(st, |m, marks| {
        m.enabled.set(marks, true);
        let _ = m.field.clear(marks);
    });
    step_frame(&mut inc, &mut delta, false);
    mirror.apply(&delta);
    verify("re-enabled and cleared", &mut inc, &mut mirror, &mut snap);
}

fn assert_shape_arc(
    phases: &mut Phases,
    text: &str,
    style: StyleId,
    scale: f32,
    expected: usize,
) -> *const kui_text::ShapedText {
    let engine = phases.text_mut().unwrap();
    let shaped = engine.shape(text, style, None, scale).unwrap();
    assert_eq!(
        Arc::strong_count(shaped),
        expected,
        "expected Arc::strong_count == {expected} for {text:?} at scale {scale}"
    );
    Arc::as_ptr(shaped)
}

#[test]
fn stop_cache_reuses_across_paint_and_non_edit_interactions_and_maps_utf8_in_one_pass() {
    let (mut phases, st, _themes, style, f1, _f2) = setup_form(2.0);
    let mut pending = Pending::new();
    let mut delta = FrameDelta::with_capacity(CAP);

    // Seed with non-ASCII + combining mark text and focus via Tab.
    let initial = "café über ß e\u{301}x";
    phases.lease().update(st, |m, marks| {
        let _ = m.primary.set_text(marks, initial);
    });
    step_frame(&mut phases, &mut delta, false);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    let ptr0 = assert_shape_arc(&mut phases, initial, style, 2.0, 2);

    // Typing one char releases the old cached Arc and pins the newly shaped Arc
    // once in event, and Paint reuses it with 0 extra shapes.
    type_str(&mut phases, &mut pending, &mut delta, "!");
    let cur = primary_text(&mut phases, st);
    let _ = assert_shape_arc(&mut phases, initial, style, 2.0, 1);
    let ptr1 = assert_shape_arc(&mut phases, &cur, style, 2.0, 2);
    assert_ne!(ptr1, ptr0);

    // Arrow moves, Home/End, Shift-select, Cmd-A, hover, blur/refocus, and drag
    // moves must perform 0 new shapes and keep the exact same Arc pinned.
    let shapes_before = phases.text().unwrap().shape_invocations();
    let rect = bounds_of(&phases, f1);
    let mid_y = 0.5 * (rect[1] + rect[3]);
    let inside_a = Point::new(rect[0] + 20.0, mid_y);
    let inside_b = Point::new(rect[0] + 70.0, mid_y);
    let away = Point::new(rect[2] + 40.0, mid_y);
    for inputs in [
        key_tap(NamedKey::ArrowLeft, Modifiers::NONE).to_vec(),
        key_tap(NamedKey::ArrowLeft, Modifiers::SHIFT).to_vec(),
        key_tap(NamedKey::Home, Modifiers::NONE).to_vec(),
        key_tap(NamedKey::End, Modifiers::NONE).to_vec(),
        vec![char_key(&mut pending, 'a', Modifiers::SUPER, "")],
        vec![move_to(inside_a), move_to(away), move_to(inside_a)],
        key_tap(NamedKey::Tab, Modifiers::NONE).to_vec(),
        key_tap(NamedKey::Tab, Modifiers::SHIFT).to_vec(),
        vec![
            down(inside_a),
            move_to(Point::new(rect[0] + 40.0, mid_y)),
            move_to(inside_b),
            up(inside_b),
        ],
    ] {
        send_inputs(&mut phases, &mut pending, &mut delta, &inputs);
    }
    assert_eq!(phases.text().unwrap().shape_invocations(), shapes_before);
    assert_eq!(assert_shape_arc(&mut phases, &cur, style, 2.0, 2), ptr1);

    // Click right after combining cluster `e\u{301}` (just before `'x'`):
    let mut stops = Vec::new();
    let mut stop_bytes = Vec::new();
    {
        let engine = phases.text_mut().unwrap();
        let shaped = engine.shape(&cur, style, None, 2.0).unwrap();
        shaped.caret_stops(&cur, &mut stops, &mut stop_bytes);
    }
    let combining_end_byte = cur.find('x').unwrap();
    let k = stop_bytes
        .iter()
        .position(|&b| b as usize == combining_end_byte)
        .expect("combining cluster boundary in stop_bytes");
    let insets = kui_widgets::probe::FEEL
        .recipe(Part::SUNKEN, Finish::Neutral)
        .layout
        .insets;
    let click_pt = Point::new(rect[0] + insets.left + stops[k] / 2.0, mid_y);
    send_inputs(&mut phases, &mut pending, &mut delta, &click(click_pt));
    assert_eq!(
        primary_sel(&mut phases, st),
        Selection::caret(combining_end_byte)
    );
    assert_eq!(phases.text().unwrap().shape_invocations(), shapes_before);
    assert_eq!(assert_shape_arc(&mut phases, &cur, style, 2.0, 2), ptr1);

    // Scale change releases the 2x cached Arc and pins the 1x cached Arc.
    phases.set_viewport(480, 260, 1.0);
    step_frame(&mut phases, &mut delta, false);
    let _ = assert_shape_arc(&mut phases, &cur, style, 2.0, 1);
    let _ = assert_shape_arc(&mut phases, &cur, style, 1.0, 2);
}

#[test]
fn noop_set_text_clear_and_boundary_edits_mark_zero_lanes() {
    let (mut phases, st, _themes, _style, f1, _f2) = setup_form(2.0);
    let mut pending = Pending::new();
    let mut delta = FrameDelta::with_capacity(CAP);

    // Equal `clear` on an already-empty field marks 0 lanes.
    phases.lease().update(st, |m, marks| {
        let applied = m.primary.clear(marks);
        assert!(!applied.text && !applied.selection && !applied.marked);
    });
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(v, Visits::default(), "clear on empty field marks 0 lanes");
    assert!(!shown);

    // Populate text, then repeat equal `set_text`: must mark 0 lanes.
    phases.lease().update(st, |m, marks| {
        let _ = m.primary.set_text(marks, "steady");
    });
    let (_, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    phases.lease().update(st, |m, marks| {
        let applied = m.primary.set_text(marks, "steady");
        assert!(!applied.text && !applied.selection && !applied.marked);
    });
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(v, Visits::default(), "equal set_text must mark 0 lanes");
    assert!(!shown);

    // Focus f1 (caret is at end = 6) and send boundary no-ops (ArrowRight, Delete,
    // Home -> ArrowLeft, Backspace): Local::edit_if marks 0 Paint/Props!
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    assert_eq!(phases.focused(), Some(f1));
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::End, Modifiers::NONE),
    );
    for key_ev in [
        key_tap(NamedKey::ArrowRight, Modifiers::NONE),
        key_tap(NamedKey::Delete, Modifiers::NONE),
    ] {
        let (v, shown) = send_inputs(&mut phases, &mut pending, &mut delta, &key_ev);
        assert_eq!(v.lane(PAINT), 0, "end-boundary no-op must not repaint");
        assert_eq!(v.lane(PROPS), 0, "end-boundary no-op must not run Props");
        assert!(!shown);
    }
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Home, Modifiers::NONE),
    );
    for key_ev in [
        key_tap(NamedKey::ArrowLeft, Modifiers::NONE),
        key_tap(NamedKey::Backspace, Modifiers::NONE),
    ] {
        let (v, shown) = send_inputs(&mut phases, &mut pending, &mut delta, &key_ev);
        assert_eq!(v.lane(PAINT), 0, "start-boundary no-op must not repaint");
        assert_eq!(v.lane(PROPS), 0, "start-boundary no-op must not run Props");
        assert!(!shown);
    }
}

fn mount_field_with_style(style_spec: &TextStyle) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(style_spec);
    let cfg = Config {
        nodes: 64,
        rows: 16,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(240, 80, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(FieldState::new);
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(PixelFieldScreen {
        st: Some(st),
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
}

#[test]
#[should_panic(expected = "single-line StyleId that is never cut")]
fn rejects_ellipsized_single_line_style_in_debug_and_release() {
    mount_field_with_style(&TextStyle::default().font_size(14.0).single_line());
}

/// A one-line style left at the default overflow ellipsizes, so a field
/// refuses it: it must say `Visible`.
#[test]
#[should_panic(expected = "single-line StyleId that is never cut")]
fn rejects_a_one_line_style_left_at_the_default_overflow() {
    mount_field_with_style(&TextStyle::default().font_size(14.0).max_lines(1));
}

#[test]
#[should_panic(expected = "single-line StyleId that is never cut")]
fn rejects_wrapping_style_in_debug_and_release() {
    mount_field_with_style(&TextStyle::default().font_size(14.0));
}

#[test]
fn degenerate_zero_inner_box_emits_no_inner_records_and_recovers_to_fresh() {
    let mut snap = IncSnap {
        text: String::new(),
        sel: Selection::caret(0),
        scroll_x: 0.0,
        enabled: true,
        focused: false,
        width: 140.0,
        slate: false,
        teal: false,
        scale: 2.0,
    };
    let (mut inc, st, _themes, _slate, _teal, node, mut mirror, _d0) = build_inc_fresh(&snap);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();

    // Focus and type long text so horizontal scroll is strictly positive before collapse.
    send_inputs(
        &mut inc,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    type_str(
        &mut inc,
        &mut pending,
        &mut delta,
        "Entry-0123456789-ABCDEFGHIJKLMNOPQRSTUV",
    );
    let scrolled_before = {
        let lease = inc.lease();
        lease.state(st).unwrap().field.shown_scroll(&lease)
    };
    assert!(
        scrolled_before > 0.0,
        "precondition: long scrolled text must have shown_scroll > 0 (got {scrolled_before})"
    );

    // Collapse field width to insets.left + insets.right so inner_w <= 0.
    let bay_insets = kui_widgets::probe::FEEL
        .recipe(Part::SUNKEN, Finish::Neutral)
        .layout
        .insets;
    let collapsed_w = bay_insets.left + bay_insets.right;
    inc.lease().update(st, |m, marks| {
        m.width.set(marks, collapsed_w);
    });
    step_frame(&mut inc, &mut delta, false);
    mirror.apply(&delta);
    assert_eq!(inc.recheck_paint(), []);

    let shown_collapsed = {
        let lease = inc.lease();
        lease.state(st).unwrap().field.shown_scroll(&lease)
    };
    assert_eq!(
        shown_collapsed, 0.0,
        "collapsed zero-inner-width field must clamp shown_scroll to 0.0"
    );

    let inner_row = inc.nodes().node(node).unwrap().rows().get(0).unwrap();
    let mut replay = FrameDelta::with_capacity(CAP);
    inc.replay(&mut replay);
    let inner_runs = replay
        .segments()
        .iter()
        .filter(|seg| seg.id.index() == node.index())
        .flat_map(|seg| replay.runs_of(seg))
        .filter(|run| run.row == inner_row.index())
        .count();
    assert_eq!(
        inner_runs, 0,
        "collapsed field must emit zero runs on its inner scroll row"
    );

    // Widen back to 140pt and verify incremental matches a fresh build bit-for-bit.
    snap.width = 140.0;
    inc.lease().update(st, |m, marks| {
        m.width.set(marks, snap.width);
    });
    step_frame(&mut inc, &mut delta, false);
    mirror.apply(&delta);
    assert_eq!(inc.recheck_paint(), []);
    {
        let lease = inc.lease();
        let st_ref = lease.state(st).unwrap();
        let val = st_ref.field.get(&lease);
        assert!(
            st_ref.field.shown_scroll(&lease) > 0.0,
            "widening back restores non-zero horizontal scroll"
        );
        snap.text = val.text().to_owned();
        snap.sel = val.selection();
        snap.scroll_x = val.scroll_x();
        snap.focused = inc.focused() == Some(node);
    }
    let mut full_inc = FrameDelta::with_capacity(CAP);
    step_frame(&mut inc, &mut full_inc, true);
    mirror.apply(&full_inc);
    let inc_snap = snap_field(&inc, &full_inc, &mirror, node);

    let (fresh, _, _, _, _, f_node, f_mirror, f_delta) = build_inc_fresh(&snap);
    let fresh_snap = snap_field(&fresh, &f_delta, &f_mirror, f_node);
    assert_eq!(
        inc_snap, fresh_snap,
        "widening from zero inner width must match a fresh build"
    );
}

#[test]
fn planted_stale_body_field_control_fails_incremental_equals_fresh() {
    // Positive control for the W3a R5 / DESIGN.md test-6 invariant: a body that
    // carries `Place -> Props` layout size in a body field rather than a tracked
    // cell leaves its scroll row clip stale after a width change, diverging from
    // a fresh build at the same width.
    struct PlantedStaleRow {
        placed_w: f32,
    }
    impl Body for PlantedStaleRow {
        fn measure(
            &self,
            _rd: &Rd<'_, lane::Measure>,
            cx: &mut kui_core::phase::MeasureCx<'_>,
        ) -> Size {
            cx.constraints().constrain(Size::new(240.0, 28.0))
        }
        fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut kui_core::phase::PlaceCx<'_>) {
            // Planted bug: writes body field instead of a tracked cell, so Props
            // is never marked when size changes without a Props dependency firing.
            self.placed_w = cx.size().width;
        }
        fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut kui_core::phase::PropsCx<'_>) {
            if let Some(row_id) = cx.row(0) {
                let mut row = RowLocal::new(None, RowKind::Scroll);
                row.params = [0.0, 0.0, self.placed_w, 28.0];
                cx.delta().write_row(row_id, row);
            }
        }
    }
    #[derive(PartialEq)]
    struct PlantedWidget;
    impl Widget for PlantedWidget {
        type Body = PlantedStaleRow;
        fn spec(&self) -> MountSpec {
            MountSpec {
                rows: 1,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 201)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
            }
        }
        fn make() -> Self::Body {
            PlantedStaleRow { placed_w: 0.0 }
        }
    }
    kui_core::state! {
        struct WidthState {
            w: Local<f32>,
        }
    }
    #[derive(PartialEq)]
    struct PlantedHost(Option<StateId<WidthState>>);
    impl Component for PlantedHost {
        fn view(&self, ui: &mut Ui<'_>) {
            let w = *ui.read(&ui.state(self.0.unwrap()).w);
            ui.sized(SizedBox::width(w)).show(|ui| {
                ui.add(PlantedWidget);
            });
        }
    }

    let build_at = |width: f32| {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(300, 80, 1.0);
        let st = unrooted
            .lease()
            .insert_state(|cx| WidthState { w: cx.local(width) });
        let mut phases = unrooted.root(Root::new(PlantedHost(Some(st))));
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame(true, &mut delta);
        (phases, st, delta)
    };

    let (mut inc, st, mut delta) = build_at(140.0);
    let node = nodes_of::<PlantedStaleRow>(&inc)[0];
    let inner_row = inc.nodes().node(node).unwrap().rows().get(0).unwrap();
    let mut live_row = delta
        .rows()
        .iter()
        .find(|w| w.id == inner_row)
        .expect("initial row")
        .row;
    assert_eq!(live_row.params[2], 140.0);

    // Resize incrementally to 200pt: Place runs, Props does NOT, so the
    // renderer's retained row receives no RowWrite and stays stale at 140pt!
    inc.lease().update(st, |m, marks| m.w.set(marks, 200.0));
    delta.reset();
    let before = inc.visits();
    inc.frame(false, &mut delta);
    let v = inc.visits().since(before);
    assert!(v.lane(PLACE) >= 1 && v.lane(PROPS) == 0);
    if let Some(w) = delta.rows().iter().find(|w| w.id == inner_row) {
        live_row = w.row;
    }

    let (fresh, _, fresh_delta) = build_at(200.0);
    let f_node = nodes_of::<PlantedStaleRow>(&fresh)[0];
    let f_row_id = fresh.nodes().node(f_node).unwrap().rows().get(0).unwrap();
    let fresh_row = fresh_delta
        .rows()
        .iter()
        .find(|w| w.id == f_row_id)
        .expect("fresh row")
        .row;
    assert_eq!(live_row.params[2], 140.0);
    assert_eq!(fresh_row.params[2], 200.0);
    assert_ne!(
        live_row.params, fresh_row.params,
        "planted stale-body control must diverge from fresh build (140 vs 200)"
    );
}

kui_core::state! {
    struct HeightFieldState {
        field: FieldState,
        height: Local<f32>,
    }
}

#[derive(PartialEq)]
struct HeightFieldScreen {
    st: StateId<HeightFieldState>,
    style: StyleId,
}

impl Component for HeightFieldScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let m = ui.state(self.st);
        let h = *ui.read(&m.height);
        ui.sized(SizedBox::fixed(Size::new(140.0, h))).show(|ui| {
            ui.add(
                TextField::of(HeightFieldState::field(self.st), self.style)
                    .placeholder("Height test")
                    .width(140.0),
            );
        });
    }
}

fn build_height_field(
    text: &str,
    sel: Selection,
    scroll_x: f32,
    height: f32,
    focused: bool,
) -> (
    Phases,
    StateId<HeightFieldState>,
    NodeId,
    OracleMirror,
    FrameDelta,
) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(480, 200, 2.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| HeightFieldState {
            field: FieldState::new(cx),
            height: cx.local(height),
        });
        lease.update(st, |m, marks| {
            m.field.edit(marks, |v| {
                let _ = v.set_text(text);
                let _ = v.apply(kui_text::edit::Edit::SetSelection {
                    anchor: sel.anchor,
                    head: sel.head,
                });
                v.set_scroll_x(scroll_x);
            });
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(HeightFieldScreen { st, style }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut mirror = OracleMirror::new(&library());
    step_frame(&mut phases, &mut delta, true);
    mirror.apply(&delta);
    let node = nodes_of::<TextFieldBody<Lens<HeightFieldState, FieldState>>>(&phases)[0];
    if focused {
        let mut pending = Pending::new();
        send_inputs(
            &mut phases,
            &mut pending,
            &mut delta,
            &key_tap(NamedKey::Tab, Modifiers::NONE),
        );
        mirror.apply(&delta);
    }
    step_frame(&mut phases, &mut delta, true);
    mirror.apply(&delta);
    (phases, st, node, mirror, delta)
}

#[test]
fn degenerate_zero_inner_height_emits_no_inner_records_and_recovers_to_fresh() {
    let (mut inc, st, node, mut mirror, _d0) =
        build_height_field("", Selection::caret(0), 0.0, 36.0, false);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();

    send_inputs(
        &mut inc,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab, Modifiers::NONE),
    );
    type_str(
        &mut inc,
        &mut pending,
        &mut delta,
        "Entry-0123456789-ABCDEFGHIJKLMNOPQRSTUV",
    );
    let scrolled_before = {
        let lease = inc.lease();
        lease.state(st).unwrap().field.shown_scroll(&lease)
    };
    assert!(
        scrolled_before > 0.0,
        "precondition: long scrolled text must have shown_scroll > 0 (got {scrolled_before})"
    );

    // Collapse height to insets.top + insets.bottom while keeping width > insets.left + insets.right.
    let bay_insets = kui_widgets::probe::FEEL
        .recipe(Part::SUNKEN, Finish::Neutral)
        .layout
        .insets;
    let collapsed_h = bay_insets.top + bay_insets.bottom;
    inc.lease().update(st, |m, marks| {
        m.height.set(marks, collapsed_h);
    });
    step_frame(&mut inc, &mut delta, false);
    mirror.apply(&delta);
    assert_eq!(inc.recheck_paint(), []);

    let rect_collapsed = inc.rect(node).unwrap();
    assert!(
        rect_collapsed[2] > bay_insets.left + bay_insets.right,
        "width stays non-degenerate ({}) while height collapses ({})",
        rect_collapsed[2],
        rect_collapsed[3]
    );
    let shown_collapsed = {
        let lease = inc.lease();
        lease.state(st).unwrap().field.shown_scroll(&lease)
    };
    assert_eq!(
        shown_collapsed, 0.0,
        "collapsed zero-inner-height field must clamp shown_scroll to 0.0"
    );

    let inner_row = inc.nodes().node(node).unwrap().rows().get(0).unwrap();
    let mut replay = FrameDelta::with_capacity(CAP);
    inc.replay(&mut replay);
    let inner_runs = replay
        .segments()
        .iter()
        .filter(|seg| seg.id.index() == node.index())
        .flat_map(|seg| replay.runs_of(seg))
        .filter(|run| run.row == inner_row.index())
        .count();
    assert_eq!(
        inner_runs, 0,
        "collapsed zero-inner-height field must emit zero runs on its inner scroll row"
    );

    // Restore height to 36pt and verify incremental matches a fresh build bit-for-bit.
    inc.lease().update(st, |m, marks| {
        m.height.set(marks, 36.0);
    });
    step_frame(&mut inc, &mut delta, false);
    mirror.apply(&delta);
    assert_eq!(inc.recheck_paint(), []);
    let (cur_text, cur_sel, cur_scroll, cur_focused) = {
        let lease = inc.lease();
        let st_ref = lease.state(st).unwrap();
        let val = st_ref.field.get(&lease);
        assert!(
            st_ref.field.shown_scroll(&lease) > 0.0,
            "restoring height restores non-zero horizontal scroll"
        );
        (
            val.text().to_owned(),
            val.selection(),
            val.scroll_x(),
            inc.focused() == Some(node),
        )
    };
    let mut full_inc = FrameDelta::with_capacity(CAP);
    step_frame(&mut inc, &mut full_inc, true);
    mirror.apply(&full_inc);
    let inc_snap = snap_field(&inc, &full_inc, &mirror, node);

    let (fresh, _, f_node, f_mirror, f_delta) =
        build_height_field(&cur_text, cur_sel, cur_scroll, 36.0, cur_focused);
    let fresh_snap = snap_field(&fresh, &f_delta, &f_mirror, f_node);
    assert_eq!(
        inc_snap, fresh_snap,
        "restoring height from zero inner height must match a fresh build"
    );
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "two live TextFields mounted against the same FieldState")]
fn double_mounted_field_state_panics_in_debug() {
    #[derive(PartialEq)]
    struct DoubleStateScreen {
        st: StateId<FieldState>,
        style: StyleId,
    }
    impl Component for DoubleStateScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.column().gap(8.0).show(|ui| {
                ui.add(TextField::new(self.st, self.style).width(140.0));
                ui.add(TextField::new(self.st, self.style).width(220.0));
            });
        }
    }

    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 160, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(FieldState::new);
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(DoubleStateScreen { st, style }));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "two live TextFields mounted against the same FieldState")]
fn double_mounted_field_lens_panics_in_debug() {
    kui_core::state! {
        struct SharedForm {
            only: FieldState,
        }
    }
    #[derive(PartialEq)]
    struct DoubleLensScreen {
        st: StateId<SharedForm>,
        style: StyleId,
    }
    impl Component for DoubleLensScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.column().gap(8.0).show(|ui| {
                ui.add(TextField::of(SharedForm::only(self.st), self.style));
                ui.add(TextField::of(SharedForm::only(self.st), self.style));
            });
        }
    }

    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 160, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| SharedForm {
            only: FieldState::new(cx),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(DoubleLensScreen { st, style }));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
}

#[test]
fn unmounted_field_state_remounts_cleanly_on_new_node_and_rebind_releases_old_state() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        SlotA,
        SlotB,
        NoneMounted,
        ReboundOnly,
        ReboundAndSecond,
    }
    kui_core::state! {
        struct SwapState {
            mode: Local<Mode>,
        }
    }
    #[derive(PartialEq)]
    struct SwapScreen {
        mode: StateId<SwapState>,
        field_a: StateId<FieldState>,
        field_b: StateId<FieldState>,
        style: StyleId,
    }
    impl Component for SwapScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            let mode = *ui.read(&ui.state(self.mode).mode);
            ui.column().gap(8.0).show(|ui| match mode {
                Mode::SlotA => {
                    ui.add(TextField::new(self.field_a, self.style).width(140.0).key(1));
                }
                Mode::NoneMounted => {}
                Mode::SlotB | Mode::ReboundOnly | Mode::ReboundAndSecond => {
                    // One call site + key(2) so SlotB -> ReboundOnly rebinds the
                    // exact same mounted node in place from field_a to field_b.
                    let primary = if mode == Mode::SlotB {
                        self.field_a
                    } else {
                        self.field_b
                    };
                    ui.add(TextField::new(primary, self.style).width(180.0).key(2));
                    if mode == Mode::ReboundAndSecond {
                        // Mount a second live node on field_a while key(2) stays
                        // live on field_b — succeeds only because rebind released field_a.
                        ui.add(TextField::new(self.field_a, self.style).width(140.0).key(3));
                    }
                }
            });
        }
    }

    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 180, 2.0);
    let (themes, mode_st, field_a, field_b) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let mode_st = lease.insert_state(|cx| SwapState {
            mode: cx.local(Mode::SlotA),
        });
        let field_a = lease.insert_state(|cx| FieldState::with_text(cx, "kept"));
        let field_b = lease.insert_state(|cx| FieldState::with_text(cx, "other"));
        (themes, mode_st, field_a, field_b)
    };
    let mut phases = unrooted.root(themes.root(SwapScreen {
        mode: mode_st,
        field_a,
        field_b,
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);

    // 1. Mount under key(1).
    step_frame(&mut phases, &mut delta, true);
    let initial_nodes = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases);
    assert_eq!(initial_nodes.len(), 1);
    let first_node = initial_nodes[0];

    // 2. Same-frame unmount(key 1) + mount(key 2) reusing field_a must pass.
    phases
        .lease()
        .update(mode_st, |m, marks| m.mode.set(marks, Mode::SlotB));
    step_frame(&mut phases, &mut delta, false);
    assert_eq!(phases.recheck_paint(), []);
    let swapped_nodes = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases);
    assert_eq!(swapped_nodes.len(), 1);
    assert_ne!(
        swapped_nodes[0], first_node,
        "keyed swap must mount a distinct node after unmounting key(1)"
    );
    {
        let lease = phases.lease();
        assert_eq!(lease.state(field_a).unwrap().text(&lease), "kept");
    }

    // 3. Unmount completely, then remount on key(2) in a later frame.
    phases
        .lease()
        .update(mode_st, |m, marks| m.mode.set(marks, Mode::NoneMounted));
    step_frame(&mut phases, &mut delta, false);
    assert!(nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases).is_empty());

    phases
        .lease()
        .update(mode_st, |m, marks| m.mode.set(marks, Mode::SlotB));
    step_frame(&mut phases, &mut delta, false);
    let node_b2 = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases)[0];

    // 4. Rebind key(2) in place from field_a to field_b, then mount key(3) on
    //    field_a while key(2) remains live — succeeds only because rebind
    //    released field_a's guard.
    phases
        .lease()
        .update(mode_st, |m, marks| m.mode.set(marks, Mode::ReboundOnly));
    step_frame(&mut phases, &mut delta, false);
    assert_eq!(phases.recheck_paint(), []);
    assert_eq!(
        nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases),
        vec![node_b2],
        "rebind keeps the same mounted node"
    );

    phases.lease().update(mode_st, |m, marks| {
        m.mode.set(marks, Mode::ReboundAndSecond);
    });
    step_frame(&mut phases, &mut delta, false);
    assert_eq!(phases.recheck_paint(), []);
    assert_eq!(
        nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases).len(),
        2
    );
}

#[test]
fn keyed_replace_of_field_in_one_frame_does_not_false_panic_and_place_records_zero_reads() {
    kui_core::state! {
        struct KeyedForm {
            generation: Local<u64>,
            field: FieldState,
        }
    }
    #[derive(PartialEq)]
    struct KeyedReplaceScreen {
        form: StateId<KeyedForm>,
        standalone: StateId<FieldState>,
        style: StyleId,
    }
    impl Component for KeyedReplaceScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            let epoch = *ui.read(&ui.state(self.form).generation);
            ui.column().gap(8.0).show(|ui| {
                // Changing key forces unmount of the old TextField and mount of
                // a brand-new TextField against the same FieldState in one frame.
                ui.add(
                    TextField::new(self.standalone, self.style)
                        .width(160.0)
                        .key(epoch),
                );
                ui.add(
                    TextField::of(KeyedForm::field(self.form), self.style)
                        .width(180.0)
                        .key(100 + epoch),
                );
            });
        }
    }

    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 180, 2.0);
    let (themes, form, standalone) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let form = lease.insert_state(|cx| KeyedForm {
            generation: cx.local(1),
            field: FieldState::with_text(cx, "lens-text"),
        });
        let standalone = lease.insert_state(|cx| FieldState::with_text(cx, "state-text"));
        (themes, form, standalone)
    };
    let mut phases = unrooted.root(themes.root(KeyedReplaceScreen {
        form,
        standalone,
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    let first_standalone = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases)[0];
    let first_lens = nodes_of::<TextFieldBody<Lens<KeyedForm, FieldState>>>(&phases)[0];
    assert_eq!(
        phases.reads(first_standalone, PLACE).count(),
        0,
        "Place must record 0 tracked dependencies in both debug and release"
    );
    assert_eq!(
        phases.reads(first_lens, PLACE).count(),
        0,
        "Lens Place must record 0 tracked dependencies in both debug and release"
    );

    // Replace both keyed TextFields in a single frame without false-panicking.
    phases
        .lease()
        .update(form, |m, marks| m.generation.set(marks, 2));
    step_frame(&mut phases, &mut delta, false);
    assert_eq!(phases.recheck_paint(), []);

    let second_standalone = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases)[0];
    let second_lens = nodes_of::<TextFieldBody<Lens<KeyedForm, FieldState>>>(&phases)[0];
    assert_ne!(second_standalone, first_standalone);
    assert_ne!(second_lens, first_lens);
    assert_eq!(phases.reads(second_standalone, PLACE).count(), 0);
    assert_eq!(phases.reads(second_lens, PLACE).count(), 0);
    {
        let lease = phases.lease();
        assert_eq!(lease.state(standalone).unwrap().text(&lease), "state-text");
        assert_eq!(lease.state(form).unwrap().field.text(&lease), "lens-text");
    }
}

#[test]
fn field_focus_ring_follows_part_field_ring_across_feel_switch() {
    use kui_widgets::feel::{Feel, Layer, Part, Recipe};
    use kui_widgets::theme::Token;

    static WIDE_FIELD_RING: Recipe = Recipe::ring(&[Layer::Ring {
        grow: 6.0,
        width: 3.0,
        token: Token::Danger,
    }]);
    static WIDE_RING_FEEL: Feel = kui_widgets::probe::FEEL
        .derive("WideFieldRing")
        .part(Part::FIELD_RING, &WIDE_FIELD_RING);

    #[derive(PartialEq)]
    struct TwoFieldsScreen {
        focused: StateId<FieldState>,
        unfocused: StateId<FieldState>,
        style: StyleId,
    }
    impl Component for TwoFieldsScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.column().gap(12.0).show(|ui| {
                ui.add(TextField::new(self.focused, self.style).width(180.0));
                ui.add(TextField::new(self.unfocused, self.style).width(180.0));
            });
        }
    }

    let build = |feel: &'static Feel| {
        let (cfg, style) = text_config();
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(320, 200, 1.0);
        let (themes, wide_id, focused, unfocused) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::Theme::new(
                kui_widgets::probe::SCHEME,
                kui_widgets::probe::PALETTE,
                feel,
            )
            .install(&mut lease);
            let wide_id = themes.add_feel(&mut lease, &WIDE_RING_FEEL);
            let focused = lease.insert_state(|cx| FieldState::with_text(cx, "hello"));
            let unfocused = lease.insert_state(|cx| FieldState::with_text(cx, "idle"));
            (themes, wide_id, focused, unfocused)
        };
        let mut phases = unrooted.root(themes.root(TwoFieldsScreen {
            focused,
            unfocused,
            style,
        }));
        let mut delta = FrameDelta::with_capacity(CAP);
        step_frame(&mut phases, &mut delta, true);
        let nodes = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases);
        assert_eq!(nodes.len(), 2);
        phases.lease().focus(Some(nodes[0]));
        let mut pending = kui_core::input::Pending::new();
        phases.dispatch(&mut pending, std::time::Instant::now());
        step_frame(&mut phases, &mut delta, false);
        (phases, themes, wide_id, delta)
    };

    let (mut phases, themes, wide_id, mut delta) = build(&kui_widgets::probe::FEEL);

    let find_ring = |d: &FrameDelta| -> Option<QuadRec> {
        d.segments()
            .iter()
            .flat_map(|s| d.runs_of(s).iter())
            .filter_map(|r| d.run_records::<QuadRec>(r))
            .flatten()
            .copied()
            .find(|q| q.fill_paint() == Some(kui_records::Paint::CLEAR) && q.border_width() > 0.0)
    };
    let initial_ring = find_ring(&delta).expect("initial field focus ring quad");
    assert_eq!(initial_ring.border_width(), 2.0);
    assert_eq!(
        initial_ring.border_paint(),
        Some(themes.look().paint(Token::Accent))
    );

    // Switching only `Part::FIELD_RING` repaints ONLY the focused field (Paint == 1,
    // 0 Paint on the unfocused field, 0 Build/Measure/Place).
    let before = phases.visits();
    assert!(themes.set_feel(&mut phases.lease(), wide_id));
    step_frame(&mut phases, &mut delta, false);
    let step = phases.visits().since(before);
    assert_eq!(step.lane(BUILD), 0);
    assert_eq!(step.lane(MEASURE), 0);
    assert_eq!(step.lane(PLACE), 0);
    assert_eq!(
        step.lane(PAINT),
        1,
        "only the focused TextField reads Part::FIELD_RING; unfocused field must not repaint"
    );

    let switched_ring = find_ring(&delta).expect("switched field focus ring quad");
    assert_eq!(switched_ring.border_width(), 3.0);
    assert_eq!(
        switched_ring.border_paint(),
        Some(themes.look().paint(Token::Danger))
    );
    assert_ne!(initial_ring.rect, switched_ring.rect);

    // Incremental segment bytes after feel switch match a fresh build on WIDE_RING_FEEL.
    let seg_bytes = |p: &mut Phases| -> Vec<(u32, Vec<u8>)> {
        let mut full = FrameDelta::with_capacity(CAP);
        step_frame(p, &mut full, true);
        full.segments()
            .iter()
            .map(|s| {
                let b = full
                    .runs_of(s)
                    .iter()
                    .flat_map(|r| full.run_bytes(r).to_vec())
                    .collect();
                (s.id.index(), b)
            })
            .collect()
    };
    let (mut fresh, _, _, _) = build(&WIDE_RING_FEEL);
    assert_eq!(
        seg_bytes(&mut phases),
        seg_bytes(&mut fresh),
        "incremental FIELD_RING feel switch must match fresh build byte-for-byte"
    );
}

kui_core::state! {
    struct FocusPolicyForm {
        field: FieldState,
        clicks: Local<u64>,
        checked: Local<bool>,
    }
}

fn focus_policy_bump(
    cx: &mut kui_core::phase::ActionCx<'_>,
    st: StateId<FocusPolicyForm>,
    (): (),
    (): (),
) {
    cx.update(st, |m, marks| m.clicks.edit(marks, |n| *n += 1));
}

fn focus_policy_flip(
    cx: &mut kui_core::phase::ActionCx<'_>,
    st: StateId<FocusPolicyForm>,
    (): (),
    (): (),
) {
    cx.update(st, |m, marks| m.checked.edit(marks, |b| *b = !*b));
}

#[derive(PartialEq)]
struct FocusPolicyScreen {
    st: StateId<FocusPolicyForm>,
    style: StyleId,
}

impl Component for FocusPolicyScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let checked = *ui.read(&ui.state(self.st).checked);
        ui.column().gap(10.0).show(|ui| {
            ui.add(TextField::of(FocusPolicyForm::field(self.st), self.style).width(180.0));
            ui.add(kui_widgets::Button::labeled(
                "Send",
                self.style,
                Action::new(self.st, (), focus_policy_bump),
            ));
            ui.add(kui_widgets::Toggle::labeled(
                checked,
                "Armed",
                self.style,
                Action::new(self.st, (), focus_policy_flip),
            ));
        });
    }
}

fn node_center(phases: &Phases, id: NodeId) -> Point {
    let [x, y, w, h] = phases.rect(id).unwrap();
    let (mut ox, mut oy) = (x, y);
    for anc in phases.nodes().ancestors(id).skip(1) {
        let [ax, ay, ..] = phases.rect(anc).unwrap();
        ox += ax;
        oy += ay;
    }
    Point::new(ox + w * 0.5, oy + h * 0.5)
}

fn click_point(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    at: Point,
    now: Instant,
) {
    let stamp = Stamp::at(now);
    pending.push(Input::Move { at, stamp });
    pending.push(Input::Down {
        button: kui_core::input::Button::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp,
    });
    pending.push(Input::Up {
        button: kui_core::input::Button::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp,
    });
    phases.dispatch(pending, now);
    step_frame(phases, delta, false);
}

/// MT-D2 §6.4a: clicking a `TextField` (`CLICK_FOCUS`) focuses it, clicking a `Button`
/// or `Toggle` fires it while leaving focus on the `TextField`, and Tab still
/// reaches every control (`TextField`, `Button`, `Toggle`).
#[test]
fn click_on_button_or_toggle_leaves_focus_on_text_field_while_tab_reaches_all() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 300, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| FocusPolicyForm {
            field: FieldState::new(cx),
            clicks: cx.local(0),
            checked: cx.local(false),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(FocusPolicyScreen { st, style }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    let now = Instant::now();
    step_frame(&mut phases, &mut delta, true);

    let nodes: Vec<NodeId> = phases
        .nodes()
        .preorder(phases.root())
        .unwrap()
        .filter(|&id| {
            phases
                .nodes()
                .node(id)
                .unwrap()
                .flags()
                .contains(NodeFlags::FOCUSABLE)
        })
        .collect();
    assert_eq!(nodes.len(), 3, "TextField, Button, Toggle");
    let (field_node, btn_node, tog_node) = (nodes[0], nodes[1], nodes[2]);
    let has_click_focus = |id| {
        phases
            .nodes()
            .node(id)
            .unwrap()
            .flags()
            .contains(NodeFlags::CLICK_FOCUS)
    };
    assert!(has_click_focus(field_node));
    assert!(!has_click_focus(btn_node));
    assert!(!has_click_focus(tog_node));
    let has_text_entry = |id| {
        phases
            .nodes()
            .node(id)
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_ENTRY)
    };
    assert!(has_text_entry(field_node));
    assert!(!has_text_entry(btn_node));
    assert!(!has_text_entry(tog_node));

    // Click TextField -> focuses it; Button/Toggle fire without stealing focus.
    let field_pt = node_center(&phases, field_node);
    let btn_pt = node_center(&phases, btn_node);
    let tog_pt = node_center(&phases, tog_node);
    click_point(&mut phases, &mut pending, &mut delta, field_pt, now);
    assert_eq!(phases.focused(), Some(field_node));
    click_point(&mut phases, &mut pending, &mut delta, btn_pt, now);
    assert_eq!(phases.focused(), Some(field_node));
    {
        let lease = phases.lease();
        assert_eq!(*lease.state(st).unwrap().clicks.get(&lease), 1);
    }
    click_point(&mut phases, &mut pending, &mut delta, tog_pt, now);
    assert_eq!(phases.focused(), Some(field_node));
    {
        let lease = phases.lease();
        assert!(*lease.state(st).unwrap().checked.get(&lease));
    }

    // Tab still reaches Button and Toggle in order.
    for expected in [btn_node, tog_node] {
        let stamp = Stamp::at(now);
        for pressed in [true, false] {
            pending.push(Input::Key {
                key: Key::Named(NamedKey::Tab),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: kui_core::input::Text::EMPTY,
                command: None,
                stamp,
            });
        }
        phases.dispatch(&mut pending, now);
        step_frame(&mut phases, &mut delta, false);
        assert_eq!(phases.focused(), Some(expected));
    }
}
