//! A text field set into something that draws its own ground and ring (a
//! table cell's editor):
//! - `on_blur` fires once on each focus loss, whatever moved the focus,
//!   after the field settled its own text, and asks no focus; a window that
//!   only stops being the key window keeps the focus and fires nothing;
//! - a bare field draws no bay and no ring, has no minimum height, keeps its
//!   own insets, and reads no part of the feel to lay itself out;
//! - `align` places a text narrower than the field, and its caret, its
//!   selection, its clicks and (a password's) its answer with it; a text
//!   as wide as the field or wider starts at the left edge whatever the
//!   alignment.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    BlurCause, Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
};
use kui_core::layout::{Align, EdgeInsets, Size};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{Action, ActionCx, Body, Config, Lens, PAINT, Phases, StateId, TextConfig};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, QuadRec};
use kui_text::edit::Edit;
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::feel::{Layout, Recipe};
use kui_widgets::{
    Component, Feel, FeelId, FieldState, Finish, MIN_FIELD_HEIGHT, Part, TextField, TextFieldBody,
    Theme, Themes, Ui,
};

const THEME: Theme = kui_widgets::probe::THEME;

/// A bay twice as wide as the probe's, to tell a field that reads the feel
/// from one that does not.
static WIDE_BAY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 24.0,
        bottom: 6.0,
        left: 24.0,
    },
    min: Size::ZERO,
};

static WIDE_BAY: Recipe = Recipe {
    layout: &WIDE_BAY_LAYOUT,
    ..*kui_widgets::probe::FEEL.recipe(Part::SUNKEN, Finish::Neutral)
};

static WIDE_BAY_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("bare field wide bay")
    .part(Part::SUNKEN, &WIDE_BAY);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

/// Each field's width, and a bare field's insets: a table cell's.
const WIDTH: f32 = 120.0;
const PAD_X: f32 = 6.0;
const CELL: EdgeInsets = EdgeInsets {
    top: 0.0,
    right: PAD_X,
    bottom: 0.0,
    left: PAD_X,
};
/// The same, three points taller above and below.
const TALL: EdgeInsets = EdgeInsets {
    top: 3.0,
    right: PAD_X,
    bottom: 3.0,
    left: PAD_X,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

kui_core::state! {
    struct Sheet {
        /// Bare, right-aligned, tells its blurs.
        cell: FieldState,
        /// Bare, left-aligned.
        left: FieldState,
        /// Bare, centred.
        center: FieldState,
        /// Bare, taller insets.
        tall: FieldState,
        /// Themed, tells its blurs.
        plain: FieldState,
        /// Themed, entry mode, tells its blurs.
        entry: FieldState,
        /// Bare, right-aligned password.
        secret: FieldState,
        /// Themed, no `on_blur`.
        quiet: FieldState,
        /// Each blur told: the field and the text it held then.
        blurs: Local<Vec<(&'static str, String)>>,
        /// Bare, a cell editor's: its blur commits the edit it began.
        editor: FieldState,
        /// The edit the editor holds now (a table's edit generation), and
        /// whether it is open.
        began: Local<u32>,
        open: Local<Option<u32>>,
        /// Each edit the editor's blur committed.
        commits: Local<Vec<u32>>,
        /// Bare, right-aligned, empty, with a placeholder.
        hint: FieldState,
        /// Themed, tells its blurs, shown while `shown` holds.
        gone: FieldState,
        shown: Local<bool>,
    }
}

/// The fields, in tree order.
const CELL_AT: usize = 0;
const LEFT: usize = 1;
const CENTER: usize = 2;
const TALL_AT: usize = 3;
const PLAIN: usize = 4;
const ENTRY: usize = 5;
const SECRET: usize = 6;
const QUIET: usize = 7;
const EDITOR: usize = 8;
const HINT: usize = 9;
const GONE: usize = 10;
const FIELDS: usize = 11;

fn blurred(cx: &mut ActionCx<'_>, sheet: StateId<Sheet>, which: &'static str, (): ()) {
    let _ = cx.update(sheet, |state, marks| {
        let field = match which {
            "cell" => &mut state.cell,
            "plain" => &mut state.plain,
            _ => &mut state.entry,
        };
        let text = field.edit(marks, |value| value.text().to_owned());
        state.blurs.edit(marks, |blurs| blurs.push((which, text)));
    });
}

fn submitted(_: &mut ActionCx<'_>, _: StateId<Sheet>, (): (), (): ()) {}

/// A cell editor's blur guard: commit edit `began` only while it is the
/// open one; a blur of an edit closed or replaced since does nothing.
fn commit_open(cx: &mut ActionCx<'_>, sheet: StateId<Sheet>, began: u32, (): ()) {
    let _ = cx.update(sheet, |state, marks| {
        if *state.open.current() == Some(began) {
            state.commits.edit(marks, |commits| commits.push(began));
            state.open.set(marks, None);
        }
    });
}

#[derive(PartialEq)]
struct SheetScreen {
    sheet: StateId<Sheet>,
    style: StyleId,
}

impl Component for SheetScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let (sheet, style) = (self.sheet, self.style);
        let told = |which| Action::new(sheet, which, blurred);
        ui.column().gap(8.0).show(|ui| {
            ui.add(
                TextField::of(Sheet::cell(sheet), style)
                    .width(WIDTH)
                    .bare(CELL)
                    .align(Align::Max)
                    .on_blur(told("cell")),
            );
            ui.add(
                TextField::of(Sheet::left(sheet), style)
                    .width(WIDTH)
                    .bare(CELL),
            );
            ui.add(
                TextField::of(Sheet::center(sheet), style)
                    .width(WIDTH)
                    .bare(CELL)
                    .align(Align::Center),
            );
            ui.add(
                TextField::of(Sheet::tall(sheet), style)
                    .width(WIDTH)
                    .bare(TALL),
            );
            ui.add(
                TextField::of(Sheet::plain(sheet), style)
                    .width(WIDTH)
                    .on_blur(told("plain")),
            );
            ui.add(
                TextField::of(Sheet::entry(sheet), style)
                    .width(WIDTH)
                    .entry(true)
                    .on_submit(Action::new(sheet, (), submitted))
                    .on_blur(told("entry")),
            );
            ui.add(
                TextField::of(Sheet::secret(sheet), style)
                    .width(WIDTH)
                    .bare(CELL)
                    .align(Align::Max)
                    .secure(true),
            );
            ui.add(TextField::of(Sheet::quiet(sheet), style).width(WIDTH));
            let began = *ui.read(&ui.state(sheet).began);
            ui.add(
                TextField::of(Sheet::editor(sheet), style)
                    .width(WIDTH)
                    .bare(CELL)
                    .on_blur(Action::new(sheet, began, commit_open)),
            );
            ui.add(
                TextField::of(Sheet::hint(sheet), style)
                    .width(WIDTH)
                    .bare(CELL)
                    .align(Align::Max)
                    .placeholder("1234"),
            );
            if *ui.read(&ui.state(sheet).shown) {
                ui.add(
                    TextField::of(Sheet::gone(sheet), style)
                        .width(WIDTH)
                        .on_blur(told("gone")),
                );
            }
        });
    }
}

struct Rig {
    phases: Phases,
    themes: Themes,
    /// [`WIDE_BAY_FEEL`], added.
    wide: FeelId,
    delta: FrameDelta,
    pending: Pending,
    sheet: StateId<Sheet>,
    fields: Vec<NodeId>,
}

fn now() -> Stamp {
    Stamp::at(Instant::now())
}

impl Rig {
    fn new() -> Self {
        Self::with_scale(1.0)
    }

    /// The rig in a window at `scale`.
    fn with_scale(scale: f32) -> Self {
        let mut declared = DeclaredStyles::new();
        let line = TextStyle::default().font_size(13.0).max_lines(1);
        let style = declared.declare(&line.overflow(TextOverflow::Visible));
        let cfg = Config::default().with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(400, 600, scale);
        let (themes, wide, sheet) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let wide = themes.add_feel(&mut lease, &WIDE_BAY_FEEL);
            let sheet = lease.insert_state(|cx| Sheet {
                cell: FieldState::with_text(cx, "42"),
                left: FieldState::with_text(cx, "1234"),
                center: FieldState::with_text(cx, "1234"),
                tall: FieldState::with_text(cx, "1234"),
                plain: FieldState::with_text(cx, "1234"),
                entry: FieldState::with_text(cx, "kettle"),
                secret: FieldState::with_text(cx, "ab"),
                quiet: FieldState::new(cx),
                blurs: cx.local(Vec::new()),
                editor: FieldState::new(cx),
                began: cx.local(0),
                open: cx.local(None),
                commits: cx.local(Vec::new()),
                hint: FieldState::new(cx),
                gone: FieldState::new(cx),
                shown: cx.local(true),
            });
            (themes, wide, sheet)
        };
        let phases = unrooted.root(themes.root(SheetScreen { sheet, style }));
        let mut rig = Self {
            phases,
            themes,
            wide,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            sheet,
            fields: Vec::new(),
        };
        rig.frame();
        // Every field is enabled, so focusable: the sheet's only ones.
        let mut stack = vec![rig.phases.root()];
        while let Some(node) = stack.pop() {
            let nodes = rig.phases.nodes();
            let flags = nodes.node(node).expect("mounted").flags();
            let kids: Vec<_> = nodes.children(node).expect("mounted").iter().collect();
            if flags.contains(NodeFlags::FOCUSABLE) {
                rig.fields.push(node);
            }
            stack.extend(kids.into_iter().rev());
        }
        assert_eq!(rig.fields.len(), FIELDS);
        let plain = nodes_of::<TextFieldBody<Lens<Sheet, FieldState>>>(&rig.phases);
        assert_eq!(
            plain,
            [
                rig.fields[LEFT],
                rig.fields[CENTER],
                rig.fields[TALL_AT],
                rig.fields[SECRET],
                rig.fields[QUIET],
                rig.fields[HINT]
            ]
        );
        rig
    }

    fn frame(&mut self) {
        self.delta.reset();
        let _ = self.phases.frame(false, &mut self.delta);
        self.phases.rehover(Instant::now());
    }

    fn send(&mut self, inputs: &[Input]) {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame();
    }

    fn focus(&mut self, field: Option<usize>) {
        let to = field.map(|field| self.fields[field]);
        self.phases.lease().focus(to);
        self.send(&[]);
        assert_eq!(self.phases.focused(), to);
    }

    fn focused(&self) -> Option<usize> {
        let focused = self.phases.focused()?;
        self.fields.iter().position(|&node| node == focused)
    }

    fn key(&mut self, key: Key, text: &str) {
        let input = Input::Key {
            key,
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: self.pending.text(text),
            command: None,
            stamp: now(),
        };
        self.send(&[input]);
    }

    fn tap(&mut self, key: NamedKey) {
        self.key(Key::Named(key), "");
    }

    fn type_str(&mut self, text: &str) {
        for c in text.chars() {
            self.key(Key::Character(c), c.encode_utf8(&mut [0; 4]));
        }
    }

    fn click(&mut self, at: Point) {
        let (button, modifiers) = (Pointer::Primary, Modifiers::NONE);
        let stamp = now();
        self.send(&[
            Input::Down {
                button,
                at,
                modifiers,
                stamp,
            },
            Input::Up {
                button,
                at,
                modifiers,
                stamp: Stamp::at(stamp.os + Duration::from_millis(20)),
            },
        ]);
    }

    /// The holder closes any open edit and opens edit `began`, as a table
    /// opening a cell does; with `frame`, the editor is built for it.
    fn reopen(&mut self, began: u32, frame: bool) {
        let sheet = self.sheet;
        self.phases
            .lease()
            .update(sheet, |state, marks| {
                state.began.set(marks, began);
                state.open.set(marks, Some(began));
            })
            .expect("the sheet");
        if frame {
            self.frame();
        }
    }

    fn commits(&mut self) -> (Vec<u32>, Option<u32>) {
        let lease = self.phases.lease();
        let state = lease.state(self.sheet).expect("the sheet");
        (state.commits.get(&lease).clone(), *state.open.get(&lease))
    }

    fn blurs(&mut self) -> Vec<(&'static str, String)> {
        let lease = self.phases.lease();
        lease
            .state(self.sheet)
            .expect("the sheet")
            .blurs
            .get(&lease)
            .clone()
    }

    fn set(&mut self, field: usize, edit: impl FnOnce(&mut kui_widgets::FieldValue)) {
        let sheet = self.sheet;
        self.phases
            .lease()
            .update(sheet, |state, marks| {
                let field = match field {
                    CELL_AT => &mut state.cell,
                    LEFT => &mut state.left,
                    CENTER => &mut state.center,
                    SECRET => &mut state.secret,
                    _ => unreachable!("not edited by the tests"),
                };
                field.edit(marks, edit);
            })
            .expect("the sheet");
        self.frame();
    }

    fn text(&mut self, field: usize) -> String {
        let lease = self.phases.lease();
        let state = lease.state(self.sheet).expect("the sheet");
        let field = match field {
            CELL_AT => &state.cell,
            ENTRY => &state.entry,
            _ => unreachable!("not read by the tests"),
        };
        field.text(&lease).to_owned()
    }

    fn caret(&mut self, field: usize) -> std::ops::Range<usize> {
        let lease = self.phases.lease();
        let state = lease.state(self.sheet).expect("the sheet");
        let field = match field {
            CELL_AT => &state.cell,
            _ => unreachable!("not read by the tests"),
        };
        field.get(&lease).selection().range()
    }

    /// A field's box in the window: left, top, right, bottom.
    fn bounds(&self, field: usize) -> [f32; 4] {
        let node = self.fields[field];
        let nodes = self.phases.nodes();
        let [_, _, w, h] = self.phases.rect(node).expect("laid out");
        let (mut x, mut y) = (0.0, 0.0);
        let mut at = Some(node);
        while let Some(id) = at {
            let rect = self.phases.rect(id).expect("laid out");
            x += rect[0];
            y += rect[1];
            at = nodes.node(id).and_then(|n| n.parent());
        }
        [x, y, x + w, y + h]
    }

    /// The quads and glyphs `field`'s segment draws now, in its own
    /// coordinates.
    fn drawn(&self, field: usize) -> (Vec<QuadRec>, Vec<GlyphRec>) {
        let node = self.fields[field];
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        let Some(segment) = delta
            .segments()
            .iter()
            .find(|segment| segment.id.index() == node.index())
        else {
            return (Vec::new(), Vec::new());
        };
        let runs = delta.runs_of(segment);
        let quads = runs
            .iter()
            .filter_map(|run| delta.run_records::<QuadRec>(run))
            .flatten()
            .copied()
            .collect();
        let glyphs = runs
            .iter()
            .filter_map(|run| delta.run_records::<GlyphRec>(run))
            .flatten()
            .copied()
            .collect();
        (quads, glyphs)
    }

    /// The x of the first glyph `field` draws.
    fn first_glyph_x(&self, field: usize) -> f32 {
        let (_, glyphs) = self.drawn(field);
        glyphs.first().expect("the field draws its text").origin[0]
    }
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

fn blur(which: &'static str, text: &str) -> (&'static str, String) {
    (which, text.to_owned())
}

/// `on_blur` fires once for each focus loss, whatever moved the focus (the
/// program, a click on another field, Tab), reads the field's text then,
/// and asks no focus back: the focus is where it was moved. A move that
/// changes nothing, a window that stops being the key window, and a field
/// with no `on_blur` (positive control: it loses the focus too) tell
/// nothing.
#[test]
fn on_blur_fires_once_per_focus_loss_and_asks_no_focus() {
    let mut rig = Rig::new();
    rig.focus(Some(CELL_AT));
    rig.type_str("7");
    assert_eq!(rig.blurs(), []);

    // The program moves the focus.
    rig.focus(Some(PLAIN));
    assert_eq!(rig.blurs(), [blur("cell", "427")]);
    assert_eq!(rig.focused(), Some(PLAIN), "the blur asked no focus");
    rig.focus(Some(PLAIN));
    assert_eq!(rig.blurs().len(), 1, "no loss, no blur");

    // The program clears it.
    rig.focus(None);
    assert_eq!(rig.blurs(), [blur("cell", "427"), blur("plain", "1234")]);
    rig.focus(None);
    assert_eq!(rig.blurs().len(), 2);

    // A click on another field.
    rig.focus(Some(CELL_AT));
    let [x0, y0, x1, y1] = rig.bounds(QUIET);
    rig.click(Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1)));
    assert_eq!(rig.focused(), Some(QUIET));
    assert_eq!(rig.blurs()[2..], [blur("cell", "427")]);

    // A field with no `on_blur` loses the focus and tells nothing.
    rig.focus(Some(LEFT));
    assert_eq!(rig.blurs().len(), 3, "the quiet field tells nothing");

    // Tab out of the cell.
    rig.focus(Some(CELL_AT));
    rig.tap(NamedKey::Tab);
    assert_eq!(rig.focused(), Some(LEFT), "Tab moved on in tree order");
    assert_eq!(rig.blurs()[3..], [blur("cell", "427")]);

    // The window stops being the key window: the focus stays.
    rig.focus(Some(CELL_AT));
    rig.send(&[Input::Blur {
        stamp: now(),
        cause: BlurCause::Elsewhere,
    }]);
    assert_eq!(rig.focused(), Some(CELL_AT));
    assert_eq!(rig.blurs().len(), 4, "a window blur is no focus loss");
}

/// An entry field's blur comes after it settled: a focus loss with no
/// commit has put the text back when `on_blur` reads it, and an Enter has
/// kept the typed text, then cleared the focus, which fires it once.
#[test]
fn an_entry_fields_blur_reads_the_text_it_keeps() {
    let mut rig = Rig::new();
    rig.focus(Some(ENTRY));
    rig.type_str("pot");
    assert_eq!(rig.text(ENTRY), "pot", "typing replaced the select-all");
    rig.focus(None);
    assert_eq!(rig.blurs(), [blur("entry", "kettle")]);
    assert_eq!(rig.text(ENTRY), "kettle");

    rig.focus(Some(ENTRY));
    rig.type_str("pan");
    rig.tap(NamedKey::Enter);
    assert_eq!(rig.focused(), None, "the commit cleared the focus");
    assert_eq!(rig.blurs()[1..], [blur("entry", "pan")]);

    // Escape puts the text back, then lets the focus go: the blur reads
    // the text kept.
    rig.focus(Some(ENTRY));
    rig.type_str("pot");
    rig.tap(NamedKey::Escape);
    assert_eq!(rig.focused(), None, "Escape cleared the focus");
    assert_eq!(rig.blurs()[2..], [blur("entry", "pan")]);
}

/// A bare field draws its caret and its selection only: no bay, no ring.
/// A themed field focused the same way draws its bay and its ring too
/// (positive control).
#[test]
fn a_bare_field_draws_no_bay_and_no_ring() {
    let mut rig = Rig::new();
    rig.focus(Some(LEFT));
    let (quads, glyphs) = rig.drawn(LEFT);
    assert_eq!(quads.len(), 1, "the caret alone: {quads:?}");
    assert!(quads.iter().all(|quad| quad.border_width() == 0.0));
    assert_eq!(glyphs.len(), 4, "1234");
    rig.set(LEFT, |value| {
        let _ = value.apply(Edit::SelectAll);
    });
    let (quads, _) = rig.drawn(LEFT);
    assert_eq!(quads.len(), 2, "the selection and the caret: {quads:?}");

    rig.focus(Some(PLAIN));
    let (quads, _) = rig.drawn(PLAIN);
    assert!(
        quads.len() > 2,
        "the bay, the ring and the caret: {quads:?}"
    );
    assert!(
        quads.iter().any(|quad| quad.border_width() > 0.0),
        "the themed field's ring: {quads:?}"
    );
}

/// A bare field is as tall as its style's line plus its own insets, below
/// the themed minimum; its insets set where its text starts; and it reads
/// no part of the feel, so a feel with a wider bay moves the themed
/// field's text (positive control) and not the bare one's.
#[test]
fn a_bare_field_has_no_minimum_height_and_reads_no_part() {
    let mut rig = Rig::new();
    let height = |rig: &Rig, field| {
        let [_, y0, _, y1] = rig.bounds(field);
        y1 - y0
    };
    let bare = height(&rig, LEFT);
    assert!(
        bare > 0.0 && bare < MIN_FIELD_HEIGHT,
        "a bare field's height {bare}"
    );
    assert_eq!(height(&rig, TALL_AT), bare + 6.0, "its own insets");
    assert!(height(&rig, PLAIN) >= MIN_FIELD_HEIGHT);

    let left = rig.first_glyph_x(LEFT);
    assert!(
        (PAD_X..PAD_X + 2.0).contains(&left),
        "the text starts at the inset: {left}"
    );
    let plain = rig.first_glyph_x(PLAIN);

    assert!(rig.themes.set_feel(&mut rig.phases.lease(), rig.wide));
    rig.frame();
    assert_eq!(rig.first_glyph_x(LEFT).to_bits(), left.to_bits());
    assert_eq!(height(&rig, LEFT), bare);
    let moved = rig.first_glyph_x(PLAIN);
    assert!(
        moved > plain + 4.0,
        "the themed field's text follows the bay: {plain} -> {moved}"
    );
}

/// A text narrower than the field sits where its alignment puts it, on
/// whole pixels: centred halfway, right-aligned all the way, against the
/// left-aligned field's. Its caret at the end sits at the inner right edge,
/// a click halfway across the text lands inside it and a click left of it
/// at its start. A text wider than the field starts at the left edge
/// whatever the alignment, scrolled to its caret as a left-aligned one is.
#[test]
fn alignment_places_the_text_its_caret_and_its_clicks() {
    let mut rig = Rig::new();
    let left = rig.first_glyph_x(LEFT);
    let center = rig.first_glyph_x(CENTER);

    // The caret at the end of the left field shows the text's width.
    rig.focus(Some(LEFT));
    let (quads, _) = rig.drawn(LEFT);
    let text_w = quads[0].rect[0] - PAD_X;
    assert!(text_w > 10.0, "1234 is {text_w} wide");
    let room = WIDTH - 2.0 * PAD_X - text_w;
    assert!(
        (center - left - 0.5 * room).abs() <= 1.0,
        "centred: {left} -> {center}, room {room}"
    );
    assert_eq!(center.fract(), left.fract(), "whole pixels");

    // The right-aligned cell, with the same text.
    rig.set(CELL_AT, |value| {
        let _ = value.set_text("1234");
        let _ = value.apply(Edit::SetSelection { anchor: 4, head: 4 });
    });
    let right = rig.first_glyph_x(CELL_AT);
    assert!(
        (right - left - room).abs() <= 1.0,
        "right-aligned: {left} -> {right}, room {room}"
    );
    rig.focus(Some(CELL_AT));
    let (quads, _) = rig.drawn(CELL_AT);
    assert_eq!(quads.len(), 1);
    assert_eq!(
        quads[0].rect[2],
        WIDTH - PAD_X,
        "the caret at the right edge"
    );

    // A click halfway across the text lands inside it; a click left of it
    // at its start.
    let [x0, y0, _, y1] = rig.bounds(CELL_AT);
    let y = 0.5 * (y0 + y1);
    rig.click(Point::new(x0 + right + 0.5 * text_w, y));
    let at = rig.caret(CELL_AT);
    assert!(at.is_empty() && (1..4).contains(&at.start), "{at:?}");
    // Just short of halfway between two stops, then just past it: the
    // nearer stop each time, mapped through the shift and the insets the
    // field drew with.
    let (_, glyphs) = rig.drawn(CELL_AT);
    let half = 0.5 * (glyphs[1].origin[0] + glyphs[2].origin[0]);
    rig.click(Point::new(x0 + half - 1.0, y));
    assert_eq!(rig.caret(CELL_AT), 1..1);
    rig.click(Point::new(x0 + half + 1.0, y));
    assert_eq!(rig.caret(CELL_AT), 2..2);
    rig.click(Point::new(x0 + PAD_X + 2.0, y));
    assert_eq!(rig.caret(CELL_AT), 0..0);
    let (quads, _) = rig.drawn(CELL_AT);
    assert!(
        (quads[0].rect[0] - right).abs() <= 1.0,
        "the caret before the text: {:?} against {right}",
        quads[0].rect
    );
    // The selection goes with the text: it starts at the first glyph.
    rig.set(CELL_AT, |value| {
        let _ = value.apply(Edit::SelectAll);
    });
    let (quads, _) = rig.drawn(CELL_AT);
    assert_eq!(quads.len(), 2, "the selection and the caret");
    assert!(
        (quads[0].rect[0] - right).abs() <= 1.0,
        "the selection's start: {:?} against {right}",
        quads[0].rect
    );

    // An empty right-aligned field's placeholder ends at the inner right
    // edge, as the same text would.
    let hint = rig.first_glyph_x(HINT);
    assert!(
        (hint - right).abs() <= 1.0,
        "the placeholder at the right: {hint} against {right}"
    );

    // Wider than the field: from the left edge, scrolled to the caret, as
    // the left-aligned field.
    let long = "1234567890 1234567890 1234567890";
    for field in [CELL_AT, LEFT] {
        rig.set(field, |value| {
            let _ = value.set_text(long);
        });
    }
    assert_eq!(
        rig.first_glyph_x(CELL_AT).to_bits(),
        rig.first_glyph_x(LEFT).to_bits()
    );
    assert_eq!(rig.text(CELL_AT), long);
}

/// A right-aligned password field answers the host where it draws: its
/// selection's start, its caret and its first boundary sit together right
/// of the inner left edge, where the aligned text starts.
#[test]
fn an_aligned_password_answers_where_it_draws() {
    let mut rig = Rig::new();
    rig.focus(Some(SECRET));
    rig.set(SECRET, |value| {
        let _ = value.apply(Edit::SetSelection { anchor: 0, head: 0 });
    });
    rig.phases.owe_ime();
    let answer = rig.phases.take_ime().expect("owed").text.expect("answers");
    let caret = answer.caret.origin.x;
    let inner = answer.visible.origin.x;
    assert!(
        caret > inner + 20.0,
        "the caret sits right of the inner edge: {caret} against {inner}"
    );
    assert_eq!(answer.selection_start.origin.x, caret);
    assert_eq!(answer.advances()[0], caret);
}

/// The blur guard a cell editor builds on: `on_blur` fires the action the
/// field was last built with, so an editor built for one edit tells that
/// edit's number. Its blur commits the open edit it began (positive
/// control); a blur in the same input that closed it and opened the next,
/// before the editor was built again, names the closed one and commits
/// nothing; once built for the next edit, its blur commits that one.
#[test]
fn a_blur_names_the_edit_its_field_was_built_for() {
    let mut rig = Rig::new();
    rig.reopen(1, true);
    rig.focus(Some(EDITOR));
    rig.focus(Some(QUIET));
    assert_eq!(rig.commits(), (vec![1], None));

    rig.reopen(2, true);
    rig.focus(Some(EDITOR));
    rig.reopen(3, false);
    rig.focus(Some(QUIET));
    assert_eq!(
        rig.commits(),
        (vec![1], Some(3)),
        "a stale blur commits nothing"
    );

    rig.focus(Some(EDITOR));
    rig.focus(Some(QUIET));
    assert_eq!(rig.commits(), (vec![1, 3], None));
}

/// A bare field draws nothing a hover changes, so a pointer that enters it
/// runs no Paint; a themed field's bay shows the hover, so its Paint runs
/// (positive control). Paint visits, not segments: a repaint that draws
/// the same records writes no segment.
#[test]
fn a_hover_paints_nothing_in_a_bare_field() {
    let mut rig = Rig::new();
    // The pointer's move, then the frame after it: Paint visits over both.
    let mut painted = |field: usize| {
        let [x0, y0, x1, y1] = rig.bounds(field);
        let at = Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1));
        let before = rig.phases.visits();
        rig.send(&[Input::Move { at, stamp: now() }]);
        rig.frame();
        rig.phases.visits().since(before).lane(PAINT)
    };
    assert_eq!(painted(LEFT), 0, "the bare field");
    assert!(painted(PLAIN) > 0, "the themed field");
}

/// A bare field clips its text to its own insets, not the bay's: the
/// scroll row it writes holds its box less those insets.
#[test]
fn a_bare_field_clips_to_its_own_insets() {
    let mut rig = Rig::new();
    rig.delta.reset();
    let _ = rig.phases.frame(true, &mut rig.delta);
    for (field, insets) in [(CELL_AT, CELL), (TALL_AT, TALL)] {
        let [x0, y0, x1, y1] = rig.bounds(field);
        let row = rig
            .phases
            .nodes()
            .node(rig.fields[field])
            .expect("mounted")
            .rows()
            .get(0)
            .expect("the scroll row");
        let written = rig
            .delta
            .rows()
            .iter()
            .find(|write| write.id == row)
            .expect("written on a full pass")
            .row;
        let want = [
            insets.left,
            insets.top,
            x1 - x0 - insets.right,
            y1 - y0 - insets.bottom,
        ];
        for (got, want) in written.params.iter().zip(want) {
            assert!(
                (got - want).abs() <= 0.5,
                "field {field}: {:?} against {want:?}",
                written.params
            );
        }
    }
}

/// At 2x a text narrower than the field still lands on whole device
/// pixels, half and all the room along.
#[test]
fn alignment_lands_on_whole_device_pixels_at_2x() {
    let mut rig = Rig::with_scale(2.0);
    // The right-aligned cell with the left and centred fields' text.
    rig.set(CELL_AT, |value| {
        let _ = value.set_text("1234");
    });
    let left = rig.first_glyph_x(LEFT);
    let center = rig.first_glyph_x(CENTER);
    let right = rig.first_glyph_x(CELL_AT);
    assert!(
        center > left + 10.0 && right > center + 10.0,
        "{left} {center} {right}"
    );
    for x in [center, right] {
        let pixels = (x - left) * 2.0;
        assert_eq!(
            pixels.fract(),
            0.0,
            "{x} against {left}: whole pixels at 2x"
        );
    }
    assert!(
        (right - left - 2.0 * (center - left)).abs() <= 1.0,
        "centred halfway: {left} {center} {right}"
    );
}

/// A field that unmounts with the focus fires no blur: no focus event
/// reaches a gone node. Moved away while mounted, it does (positive
/// control).
#[test]
fn an_unmounted_field_fires_no_blur() {
    let mut rig = Rig::new();
    rig.focus(Some(GONE));
    rig.focus(Some(QUIET));
    assert_eq!(rig.blurs(), [blur("gone", "kettle")]);
    rig.focus(Some(GONE));
    let sheet = rig.sheet;
    let _ = rig
        .phases
        .lease()
        .update(sheet, |state, marks| state.shown.set(marks, false));
    rig.send(&[]);
    rig.send(&[]);
    assert_eq!(rig.blurs(), [blur("gone", "kettle")], "no second blur");
}

/// Bare insets are never negative: a negative side, or one that is not a
/// number, reads as 0.
#[test]
fn bare_insets_are_never_negative() {
    let rig = Rig::new();
    let style = DeclaredStyles::new().declare(&TextStyle::default());
    let insets = EdgeInsets {
        top: -3.0,
        right: f32::NAN,
        bottom: 2.0,
        left: -0.5,
    };
    let field = TextField::of(Sheet::cell(rig.sheet), style).bare(insets);
    let kept = EdgeInsets {
        top: 0.0,
        right: 0.0,
        bottom: 2.0,
        left: 0.0,
    };
    assert_eq!(field.bare, Some(kept));
}
