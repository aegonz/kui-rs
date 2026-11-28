//! A single-line label ellipsizes by default. One that fits costs what a
//! label that is never cut ([`TextOverflow::Visible`]) costs, frame for
//! frame: the same shapes and the same allocations, at every width it fits
//! and for every text. One that is wider than its box shapes its cut once
//! and reuses it while its width and text hold. Allocations are counted by
//! kui-counters' allocator on this thread.

use std::sync::{Arc, OnceLock};

use kui_core::cells::Local;
use kui_core::layout::SizedBox;
use kui_core::phase::{Config, Phases, Rd, StateId, TextConfig, lane};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::{Component, InlineText, Label, Theme, Ui};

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
/// Widths, in points, that [`HEADLINE`] does not fit at 14 pt.
const CUTS: [f32; 2] = [60.0, 72.0];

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

impl Component for Screen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let width = *rd.local(&rd.state(self.st).width);
        ui.sized(SizedBox::width(width), |ui| {
            ui.add(Label::of(Model::shown(self.st), self.style));
        });
    }
}

/// One window holding one label in `style`, under a width its model sets.
struct Rig {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Model>,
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
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(style);
        let config = Config {
            nodes: 32,
            rows: 16,
            ..Config::default()
        }
        .with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(320, 120, 2.0);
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
        }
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
        self.step(false, |rig| {
            rig.phases
                .lease()
                .update(rig.st, |m, marks| m.width.set(marks, width));
        })
    }

    /// The glyphs the window draws now.
    fn glyphs(&self) -> usize {
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        delta
            .segments()
            .iter()
            .flat_map(|segment| delta.runs_of(segment))
            .filter_map(|run| delta.run_records::<GlyphRec>(run))
            .map(<[GlyphRec]>::len)
            .sum()
    }
}

#[test]
fn a_label_is_one_line_that_ellipsizes_unless_asked_not_to() {
    let style = label_style();
    assert_eq!(style.shape.overflow, TextOverflow::Ellipsis);
    assert_eq!(style, label_style().single_line());
}

/// A label that fits: the default overflow and `Visible` cost the same
/// shapes and allocations on every frame (the first, a new text, a seen
/// one, each width it fits), the warm frames nothing at all, and both
/// draw the whole text.
#[test]
fn a_label_that_fits_costs_what_a_label_that_is_never_cut_does() {
    let visible = label_style().overflow(TextOverflow::Visible);
    // The process's first text frame pays one-time setup (a few allocations
    // here) whichever label runs it: a throwaway frame pays it first.
    Rig::new(&visible, HEADLINE, FITS[0]).step(true, |_| {});
    let mut rigs = [label_style(), visible].map(|style| Rig::new(&style, QUOTE, FITS[0]));
    let costs = rigs.each_mut().map(|rig| {
        let mut costs = vec![rig.step(true, |_| {})];
        // Twice over: the first pass shapes the texts and makes the rows,
        // the second is warm.
        for _ in 0..2 {
            for width in FITS {
                costs.push(rig.resize(width));
            }
            costs.push(rig.show("AAPL 187.43"));
            costs.push(rig.resize(FITS[2]));
            costs.push(rig.show(QUOTE));
            costs.push(rig.resize(FITS[0]));
        }
        costs
    });
    assert_eq!(
        costs[0], costs[1],
        "the default label against a visible one"
    );
    let [label, visible] = &rigs;
    assert!(label.glyphs() > 0, "anchor: the label draws");
    assert_eq!(label.glyphs(), visible.glyphs(), "both draw the whole text");
    let (first, passes) = costs[0].split_first().expect("a first frame");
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
/// never cut draws more glyphs.
#[test]
fn a_label_that_overflows_shapes_its_cut_once_and_reuses_it() {
    let visible = label_style().overflow(TextOverflow::Visible);
    let mut label = Rig::new(&label_style(), HEADLINE, CUTS[0]);
    let mut whole = Rig::new(&visible, HEADLINE, CUTS[0]);
    let first = label.step(true, |_| {});
    assert_eq!(first.shapes, 1, "measure and paint share the cut");
    whole.step(true, |_| {});
    let cut = label.glyphs();
    assert!(cut > 0, "anchor: the cut draws");
    assert!(
        cut < whole.glyphs(),
        "the cut draws fewer glyphs ({cut}) than the whole headline ({})",
        whole.glyphs()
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
}
