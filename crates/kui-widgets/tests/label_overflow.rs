//! A single-line label ellipsizes by default. One that fits costs what a
//! label that is never cut ([`TextOverflow::Visible`]) costs, frame for
//! frame: the same shapes and the same allocations, at every width it fits
//! and for every text. One that is wider than its box shapes its cut once
//! and reuses it while its width and text hold. Allocations are counted by
//! kui-counters' allocator on this thread.

use std::cell::Cell;
use std::sync::{Arc, OnceLock};

use kui_core::cells::Local;
use kui_core::layout::{EdgeInsets, Size, SizedBox, snap};
use kui_core::node::NodeId;
use kui_core::phase::{Config, Phases, StateId, TextConfig};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, SlotRef};
use kui_text::{DeclaredStyles, FontLibrary, NumericStatus, StyleId, TextOverflow, TextStyle};
use kui_widgets::feel::Layout;
use kui_widgets::{Button, Component, Finish, InlineText, Label, Part, Recipe, Theme, Toggle, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 32,
    runs: 64,
    edits: 32,
    ids: 64,
};

/// A quote that fits every width [`FITS`] gives it.
const QUOTE: &str = "AAPL 187.42";
/// Widths, in points, that [`QUOTE`] fits at 14 pt.
const FITS: [f32; 5] = [290.0, 250.0, 200.0, 160.0, 300.0];
/// A headline wider than every width [`CUTS`] gives it.
const HEADLINE: &str = "Apple shares close higher after the earnings call";
/// Widths, in points, that [`HEADLINE`] and [`MIDDLE`] do not fit at 14 pt.
const CUTS: [f32; 2] = [60.0, 72.0];
/// A text [`CUTS`] cut and [`WIDE`] holds whole.
const MIDDLE: &str = "Apple shares close";
/// A width, in points, that [`MIDDLE`] fits at 14 pt.
const WIDE: f32 = 300.0;

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// The label as an app writes it: one line, the default overflow.
fn label_style() -> TextStyle {
    TextStyle::default().font_size(14.0).max_lines(1)
}

kui_core::state! {
    struct Model {
        shown: Local<InlineText<64>>,
        width: Local<f32>,
    }
}

#[derive(PartialEq)]
struct Screen {
    st: StateId<Model>,
    style: StyleId,
}

thread_local! {
    /// The node of the label's box, as the last view on this thread made it.
    static BOX: Cell<Option<NodeId>> = const { Cell::new(None) };
}

impl Component for Screen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let width = *ui.read(&ui.state(self.st).width);
        let held = ui.build().sized(SizedBox::width(width)).show(|ui| {
            ui.add(Label::of(Model::shown(self.st), self.style));
        });
        BOX.set(held);
    }
}

/// One window holding one label in `style`, under a width its model sets.
struct Rig {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Model>,
    style: StyleId,
}

/// What one frame cost: shapes and allocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cost {
    shapes: u64,
    allocs: u64,
}

impl Cost {
    const NONE: Self = Self {
        shapes: 0,
        allocs: 0,
    };
}

impl Rig {
    fn new(style: &TextStyle, shown: &str, width: f32) -> Self {
        Self::at_scale(style, shown, width, 2.0)
    }

    fn at_scale(style: &TextStyle, shown: &str, width: f32, scale: f32) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(style);
        let config = Config {
            nodes: 32,
            rows: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        // 320 by 60 points: room for every width the tests give.
        unrooted.set_viewport((320.0 * scale) as u32, (60.0 * scale) as u32, scale);
        let (st, themes) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Model {
                shown: cx.local(InlineText::from_str_truncating(shown)),
                width: cx.local(width),
            });
            (st, themes)
        };
        let phases = unrooted.root(themes.root(Screen { st, style }));
        Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            st,
            style,
        }
    }

    /// The first frame, once the style's numeric table has landed, so the
    /// label draws from it from the start.
    fn land_numeric(&mut self) {
        let style = self.style;
        let engine = self.phases.text_mut().expect("a text engine");
        assert!(
            !matches!(
                engine.numeric_status(style),
                None | Some((_, NumericStatus::Unavailable))
            ),
            "anchor: the style has a numeric table to wait for"
        );
        kui_text::testing::wait_for_numeric_worker(
            &library(),
            || {
                engine.drain_numeric();
                engine.numeric(style).map(|_| ())
            },
            "the numeric table did not land",
        );
        self.step(true, |_| {});
    }

    fn shapes(&self) -> u64 {
        self.phases
            .text()
            .expect("a text engine")
            .shape_invocations()
    }

    /// One frame after `change`, and what it cost.
    fn step(&mut self, full: bool, change: impl FnOnce(&mut Self)) -> Cost {
        change(self);
        let shapes = self.shapes();
        let before = Snapshot::now();
        self.delta.reset();
        self.phases.frame(full, &mut self.delta);
        let allocs = Snapshot::now().since(before).allocs();
        Cost {
            shapes: self.shapes() - shapes,
            allocs,
        }
    }

    fn show(&mut self, shown: &str) -> Cost {
        let shown = InlineText::from_str_truncating(shown);
        self.step(false, |rig| {
            rig.phases
                .lease()
                .update(rig.st, |m, marks| m.shown.set(marks, shown));
        })
    }

    fn resize(&mut self, width: f32) -> Cost {
        // Made again by the view this frame, or the control below fails.
        BOX.set(None);
        let cost = self.step(false, |rig| {
            rig.phases
                .lease()
                .update(rig.st, |m, marks| m.width.set(marks, width));
        });
        // The control: the label's box took the width.
        assert_eq!(self.box_width(), width, "the box is {width} points wide");
        cost
    }

    /// The width of the label's box, in points.
    fn box_width(&self) -> f32 {
        let held = BOX.get().expect("the view made the label's box");
        self.phases.rect(held).expect("a live node")[2]
    }

    /// The glyphs the window draws now.
    fn glyphs(&self) -> Vec<GlyphRec> {
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        delta
            .segments()
            .iter()
            .flat_map(|segment| delta.runs_of(segment))
            .filter_map(|run| delta.run_records::<GlyphRec>(run))
            .flatten()
            .copied()
            .collect()
    }
}

/// Where each glyph is drawn. A glyph's slot is its rig's atlas place,
/// numbered in the order that rig first met each glyph, so two rigs that
/// showed different texts are compared by where they draw, and one rig by
/// its whole records.
fn origins(glyphs: &[GlyphRec]) -> Vec<[f32; 2]> {
    glyphs.iter().map(|glyph| glyph.origin).collect()
}

#[test]
fn a_label_is_one_line_that_ellipsizes_unless_asked_not_to() {
    let style = label_style();
    assert_eq!(style.shape.overflow, TextOverflow::Ellipsis);
    assert_eq!(style, label_style().single_line());
}

/// What a label that fits costs over a script of frames: the first (at
/// the last of [`FITS`]), then twice over (the first pass shapes the texts
/// and makes the rows, the second is warm) each width it fits, a new text
/// and a seen one. Every resize changes the width.
fn fitting_script(rig: &mut Rig) -> Vec<Cost> {
    let mut costs = vec![rig.step(true, |_| {})];
    for _ in 0..2 {
        for width in FITS {
            costs.push(rig.resize(width));
        }
        costs.push(rig.show("AAPL 187.43"));
        costs.push(rig.resize(FITS[2]));
        costs.push(rig.show(QUOTE));
        costs.push(rig.resize(FITS[4]));
    }
    costs
}

/// A label that fits: the default overflow and `Visible` cost the same
/// shapes and allocations on every frame (the first, a new text, a seen
/// one, each width it fits), whichever runs first, the warm frames nothing
/// at all, and both draw the whole text.
#[test]
fn a_label_that_fits_costs_what_a_label_that_is_never_cut_does() {
    let visible = label_style().overflow(TextOverflow::Visible);
    // The process's first text frame pays one-time setup (a few allocations
    // here) whichever label runs it: a throwaway frame pays it first, and
    // the two labels run in both orders, so a first-frame cost of either
    // style still shows.
    Rig::new(&visible, HEADLINE, FITS[4]).step(true, |_| {});
    for (default_first, styles) in [
        (true, [label_style(), visible]),
        (false, [visible, label_style()]),
    ] {
        let mut rigs = styles.map(|style| Rig::new(&style, QUOTE, FITS[4]));
        let mut costs = rigs.each_mut().map(fitting_script);
        if !default_first {
            rigs.reverse();
            costs.reverse();
        }
        assert_eq!(
            costs[0], costs[1],
            "the default label against a visible one (the default first: {default_first})"
        );
        check_fitting(&rigs, &costs[0]);
    }
}

/// `rigs` holds the default label, then the visible one, after their
/// scripts; `costs` is the default's. It draws what the visible one draws,
/// it shaped once on its first frame and once more for its new text, and
/// its warm pass cost nothing.
fn check_fitting(rigs: &[Rig; 2], costs: &[Cost]) {
    let [label, visible] = rigs;
    assert!(!label.glyphs().is_empty(), "anchor: the label draws");
    assert_eq!(label.glyphs(), visible.glyphs(), "both draw the whole text");
    let (first, passes) = costs.split_first().expect("a first frame");
    assert_eq!(first.shapes, 1, "the first frame shapes the label once");
    assert!(first.allocs > 0, "anchor: the counter sees the first frame");
    let (cold, warm) = passes.split_at(passes.len() / 2);
    // The first pass shapes the new text once, at the width it first
    // shows at; the widths it fits shape nothing.
    assert_eq!(cold.iter().map(|cost| cost.shapes).sum::<u64>(), 1);
    assert!(
        warm.iter().all(|cost| *cost == Cost::NONE),
        "a warm label that fits shapes and allocates nothing: {warm:?}"
    );
}

/// A label wider than its box is cut, with an ellipsis: one shape for the
/// cut at each new width or text, none when a width and text it had come
/// back, and nothing allocated then. The control: the same label that is
/// never cut draws more glyphs. A text cut at narrow widths and whole at a
/// wide one keeps each shape to its own widths.
#[test]
fn a_label_that_overflows_shapes_its_cut_once_and_reuses_it() {
    let visible = label_style().overflow(TextOverflow::Visible);
    let mut label = Rig::new(&label_style(), HEADLINE, CUTS[0]);
    let mut whole = Rig::new(&visible, HEADLINE, CUTS[0]);
    let first = label.step(true, |_| {});
    assert_eq!(first.shapes, 1, "measure and paint share the cut");
    whole.step(true, |_| {});
    let cut = label.glyphs();
    assert!(!cut.is_empty(), "anchor: the cut draws");
    assert!(
        cut.len() < whole.glyphs().len(),
        "the cut draws fewer glyphs ({}) than the whole headline ({})",
        cut.len(),
        whole.glyphs().len()
    );
    let other = "Microsoft shares slip before the open";
    // New widths and texts shape once each.
    assert_eq!(label.resize(CUTS[1]).shapes, 1, "a new width");
    assert_eq!(label.show(other).shapes, 1, "a new text");
    assert_eq!(
        label.resize(CUTS[0]).shapes,
        1,
        "the new text at the first width"
    );
    // Back to what it had: each cut is reused.
    for _ in 0..2 {
        for cost in [
            label.show(HEADLINE),
            label.resize(CUTS[1]),
            label.show(other),
            label.resize(CUTS[0]),
        ] {
            assert_eq!(cost, Cost::NONE, "a held cut is reused");
        }
    }
    label.show(HEADLINE);
    assert_eq!(label.glyphs(), cut, "the same cut as at first");
    assert_eq!(label.step(false, |_| {}), Cost::NONE, "an idle frame");

    // Across the fit: a text cut at the narrow widths and whole at a wide
    // one. Neither shape is served where the other is right.
    whole.show(MIDDLE);
    let middle = whole.glyphs();
    assert_eq!(label.show(MIDDLE).shapes, 1, "cut at the first width");
    let middle_cut = label.glyphs();
    assert!(
        middle_cut.len() < middle.len(),
        "cut: {} of {} glyphs",
        middle_cut.len(),
        middle.len()
    );
    assert_eq!(label.resize(WIDE).shapes, 1, "whole at the wide width");
    let middle_whole = label.glyphs();
    assert_eq!(
        origins(&middle_whole),
        origins(&middle),
        "the whole text where it fits"
    );
    assert_eq!(label.resize(CUTS[1]).shapes, 1, "a new narrow width cuts");
    assert!(
        label.glyphs().len() < middle.len(),
        "no whole text where it does not fit"
    );
    for _ in 0..2 {
        assert_eq!(label.resize(CUTS[0]), Cost::NONE, "the cut is held");
        assert_eq!(label.glyphs(), middle_cut, "the same cut");
        assert_eq!(label.resize(WIDE), Cost::NONE, "the whole shape is held");
        assert_eq!(label.glyphs(), middle_whole, "no cut where it fits");
    }
}

/// A numeric label is never cut: a figure wider than its box draws whole
/// from the numeric table, as it does where it fits, at a scale whose
/// digit pitch the table snaps (1) and one it does not (2), and a new
/// figure there shapes and allocates nothing. The controls: the table
/// landed, the box took the narrow width, and the figure is wider than
/// the box (asked to cut, with `.single_line()`, it draws fewer glyphs).
#[test]
fn a_numeric_label_draws_its_whole_figure() {
    // Its digits are the first figure's, so the second needs no new glyph.
    const FIGURES: [&str; 2] = ["1,234,567.89", "9,876,543.21"];
    let numeric = label_style().numeric();
    assert_eq!(numeric.shape.overflow, TextOverflow::Visible);
    for scale in [1.0, 2.0] {
        let mut narrow = Rig::at_scale(&numeric, FIGURES[0], WIDE, scale);
        let mut wide = Rig::at_scale(&numeric, FIGURES[0], WIDE, scale);
        let mut cut = Rig::at_scale(&numeric.single_line(), FIGURES[0], WIDE, scale);
        for rig in [&mut narrow, &mut wide, &mut cut] {
            rig.land_numeric();
        }
        narrow.resize(CUTS[0]);
        cut.resize(CUTS[0]);
        for (k, figure) in FIGURES.into_iter().enumerate() {
            if k > 0 {
                assert_eq!(
                    narrow.show(figure),
                    Cost::NONE,
                    "a new figure past a narrow box at {scale}: from the table"
                );
                assert_eq!(wide.show(figure), Cost::NONE, "control: the table landed");
                cut.show(figure);
            }
            let whole = wide.glyphs();
            assert!(!whole.is_empty(), "anchor at {scale}: the figure draws");
            assert_eq!(
                narrow.glyphs(),
                whole,
                "the whole {figure} past a narrow box at {scale}"
            );
            let short = cut.glyphs();
            assert!(
                short.len() < whole.len(),
                "asked to cut at {scale}, {figure} draws {} of {} glyphs",
                short.len(),
                whole.len()
            );
        }
    }
}

/// Insets off the device grid of every test scale, and insets whose two
/// sides come to a half pixel at 1.25 and 1.75 (10 points is 12.5 and 17.5
/// pixels), with no least size, so a button's width is its label's plus
/// the insets. At a half pixel, chrome rounded once with the label's width,
/// not side by side, lets a label a pixel too wide for its box draw into
/// the inset uncut.
static INSET_OFF: Layout = Layout {
    insets: EdgeInsets::all(6.3),
    min: Size::ZERO,
};
static INSET_HALF: Layout = Layout {
    insets: EdgeInsets::all(5.0),
    min: Size::ZERO,
};
static KEY_OFF: Recipe = Recipe {
    layout: &INSET_OFF,
    ..*kui_widgets::probe::FEEL.recipe(Part::Key, Finish::Neutral)
};
static KEY_HALF: Recipe = Recipe {
    layout: &INSET_HALF,
    ..*kui_widgets::probe::FEEL.recipe(Part::Key, Finish::Neutral)
};

/// The controls' label: a glyph a character, its spaces too.
const ORDER: &str = "Buy 100 AAPL";

/// Which control the guard holds.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Control {
    /// A button in this recipe.
    Button(&'static Recipe),
    /// A toggle in the theme's recipe (its insets and its pip and gap).
    Toggle,
}

kui_core::state! {
    struct Held {
        width: Local<f32>,
    }
}

thread_local! {
    /// The view's nodes, as the last view on this thread made them: the
    /// control at its own width, the one held at a width, a plain label, and
    /// the label in a `Padding` of the control's insets.
    static CONTROLS: Cell<[Option<NodeId>; 4]> = const { Cell::new([None; 4]) };
}

/// A control at its own width (a row's child with no flex factor), the
/// same control in a box of the width its model sets, the label alone, and
/// the label in a `Padding` of the control's insets at its own width, all at
/// the window's left edge.
#[derive(PartialEq)]
struct Controls {
    st: StateId<Held>,
    style: StyleId,
    control: Control,
}

impl Controls {
    fn add(&self, ui: &mut Ui<'_>) -> Option<NodeId> {
        match self.control {
            Control::Button(recipe) => {
                ui.add(Button::labeled(ORDER, self.style, ()).recipe(recipe))
            }
            Control::Toggle => ui.add(Toggle::labeled(true, ORDER, self.style, ())),
        }
    }

    /// The insets the control's chrome counts.
    fn insets(&self) -> EdgeInsets {
        match self.control {
            Control::Button(recipe) => recipe.layout.insets,
            Control::Toggle => {
                kui_widgets::probe::FEEL
                    .recipe(Part::Key, Finish::Neutral)
                    .layout
                    .insets
            }
        }
    }
}

impl Component for Controls {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let width = *ui.read(&ui.state(self.st).width);
        let mut nodes = [None; 4];
        ui.build().column().show(|ui| {
            ui.build().row().show(|ui| nodes[0] = self.add(ui));
            ui.build()
                .sized(SizedBox::width(width))
                .show(|ui| nodes[1] = self.add(ui));
            nodes[2] = ui.add(Label::text(ORDER, self.style));
            ui.build().row().show(|ui| {
                nodes[3] = ui.build().padding(self.insets()).show(|ui| {
                    ui.add(Label::text(ORDER, self.style));
                });
            });
        });
        CONTROLS.set(nodes);
    }
}

/// The glyphs `node`'s segment draws now.
fn glyphs_of(phases: &Phases, node: NodeId) -> Vec<GlyphRec> {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    let segment = delta
        .segments()
        .iter()
        .find(|segment| segment.id.index() == node.index())
        .expect("the control's segment");
    delta
        .runs_of(segment)
        .iter()
        .filter_map(|run| delta.run_records::<GlyphRec>(run))
        .flatten()
        .copied()
        .collect()
}

/// A glyph's origin in whole device pixels at `scale`.
fn px(glyph: &GlyphRec, scale: f32) -> [i32; 2] {
    glyph.origin.map(|at| (at * scale).round() as i32)
}

/// Each glyph and where it is drawn from the first, in device pixels: a
/// centred label a pixel narrower moves whole, so only a cut changes these.
/// (Origins are points, the pixels over the scale, and differences of two
/// such quotients can differ by an ulp after a whole-pixel move.)
fn relative(glyphs: &[GlyphRec], scale: f32) -> Vec<(SlotRef, [i32; 2])> {
    let first = glyphs.first().map_or([0; 2], |glyph| px(glyph, scale));
    glyphs
        .iter()
        .map(|glyph| {
            let at = px(glyph, scale);
            (glyph.slot, [at[0] - first[0], at[1] - first[1]])
        })
        .collect()
}

/// A control held at exactly its own width draws its whole label: buttons
/// whose insets are off the grid or come to a half pixel, and a toggle, at
/// six scales (at 1.2 the toggle's 12-point inset and pip are off the
/// grid). The width it committed loose is its label's in a `Padding` of its
/// insets (a toggle's pip and gap besides), so its chrome rounds as kui-core's
/// containers round, and leaves its label the room the label measured; a
/// toggle's label starts at its inset and pip in whole pixels. The controls: the loose control draws a glyph for each
/// character, the held one took each width, and a device pixel less cuts
/// the label (its glyphs change or move against each other).
#[test]
fn a_control_held_at_its_own_width_draws_its_whole_label() {
    for control in [
        Control::Button(&KEY_OFF),
        Control::Button(&KEY_HALF),
        Control::Toggle,
    ] {
        for scale in [1.0_f32, 1.2, 1.25, 1.5, 1.75, 2.0] {
            held_at_its_own_width(control, scale);
        }
    }
}

fn held_at_its_own_width(control: Control, scale: f32) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&label_style());
    let config = Config {
        nodes: 64,
        rows: 32,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(800, 240, scale);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Held {
            width: cx.local(300.0),
        });
        (st, themes)
    };
    let mut phases = unrooted.root(themes.root(Controls { st, style, control }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut frame = |phases: &mut Phases, width: Option<f32>| {
        // Made again by the view this frame, or the controls below fail.
        CONTROLS.set([None; 4]);
        if let Some(width) = width {
            phases
                .lease()
                .update(st, |held, marks| held.width.set(marks, width));
        }
        delta.reset();
        phases.frame(width.is_none(), &mut delta);
        let nodes = CONTROLS.get().map(|node| node.expect("a control"));
        if let Some(width) = width {
            assert_eq!(
                phases.rect(nodes[1]).expect("a live node")[2],
                snap(width, scale),
                "control: the held {control:?} took {width} points at {scale}"
            );
        }
        nodes
    };
    let [loose, _, plain, padded] = frame(&mut phases, None);
    let own = phases.rect(loose).expect("a live node")[2];
    // The control counts its chrome as kui-core's `Padding` rounds its
    // insets: its width is the padded label's, and a toggle's its pip and the
    // gap after it besides (6 points each), in whole pixels.
    let padded = phases.rect(padded).expect("a live node")[2];
    let pip = match control {
        Control::Toggle => (12.0 * scale).round(),
        Control::Button(_) => 0.0,
    };
    assert_eq!(
        (own * scale).round(),
        (padded * scale).round() + pip,
        "the {control:?} counts its chrome as Padding rounds its insets, at {scale}"
    );
    let whole = glyphs_of(&phases, loose);
    assert_eq!(
        whole.len(),
        ORDER.len(),
        "anchor: the loose {control:?}'s whole label at {scale}"
    );
    if matches!(control, Control::Toggle) {
        // The plain label starts at the window's edge, as the toggle does.
        let inset = kui_widgets::probe::FEEL
            .recipe(Part::Key, Finish::Neutral)
            .layout
            .insets
            .left;
        // The toggle's pip and the gap after it: 6 points each.
        let chrome = (inset * scale).round() + (12.0 * scale).round();
        assert_eq!(
            px(&whole[0], scale)[0] - px(&glyphs_of(&phases, plain)[0], scale)[0],
            chrome as i32,
            "the toggle's label starts at its inset and pip, in pixels, at {scale}"
        );
    }
    let [_, held, ..] = frame(&mut phases, Some(own));
    assert_eq!(
        origins(&glyphs_of(&phases, held)),
        origins(&whole),
        "held at its own width ({own} points), the {control:?}'s label is whole at {scale}"
    );
    let [_, held, ..] = frame(&mut phases, Some(own - 1.0 / scale));
    assert_ne!(
        relative(&glyphs_of(&phases, held), scale),
        relative(&whole, scale),
        "a device pixel less cuts the {control:?}'s label at {scale}"
    );
}
