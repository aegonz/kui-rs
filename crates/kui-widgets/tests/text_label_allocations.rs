//! Zero-allocation steady-frame & warm-switch tests for W1a-2b (`Text`,
//! `InlineText`, `Label::text`, `Label::of`, and `Label::memo`), counted by
//! `kui-counters`' global allocator on this thread.
//!
//! Positive controls: a planted `Box::new(7_u64)` is counted as 1 allocation,
//! and the cold first frame allocates `> 0`.

use std::sync::{Arc, OnceLock};

use kui_core::cells::{ByPtr, Local};
use kui_core::layout::{Align2, Size, SizedBox};
use kui_core::phase::{
    BUILD, Config, MEASURE, Memo, PAINT, PLACE, Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::feel::{Corners, PARTS, Recipe};
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Component, Feel, FeelId, Finish, InlineText, Label, Palette, PaletteId, Part, Scheme, SchemeId,
    Text, Theme, Themes, Token, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;

const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("label alloc slate")
    .with(Token::Text, Srgb::hex(0xee_f0_f5));

const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("label alloc teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static ALT_KEY: Recipe = Recipe {
    radius: kui_widgets::feel::Corners::all(2.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
static ALT_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("label alloc alt")
    .part(Part::KEY, &ALT_KEY);

/// Each catalog-0 part's probe recipe with other corners, in its layout.
static FULL_RECIPES: [Recipe; PARTS] = {
    let mut out = [ALT_KEY; PARTS];
    let mut p = 0;
    while p < PARTS {
        out[p] = Recipe {
            radius: Corners::all(3.0),
            ..*kui_widgets::probe::FEEL.recipe(Part::ALL[p], Finish::Neutral)
        };
        p += 1;
    }
    out
};
/// The probe with another recipe for every catalog-0 part it styles; the
/// parts it lends follow their fallbacks, so a switch to it changes every
/// catalog-0 cell.
static FULL_FEEL: Feel = {
    let mut feel = kui_widgets::probe::FEEL.derive("label alloc full");
    let mut p = 0;
    while p < PARTS {
        if kui_widgets::probe::FEEL.styles(Part::ALL[p]) {
            feel = feel.part(Part::ALL[p], &FULL_RECIPES[p]);
        }
        p += 1;
    }
    feel
};
const _: () = assert!(FULL_FEEL.fits());

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

kui_core::state! {
    struct Model {
        tick: Local<u64>,
        shared: Local<ByPtr<Arc<str>>>,
        single_text: Local<InlineText<32>>,
        cell_text: Local<InlineText<32>>,
        count: Local<u64>,
        price: Local<f64>,
        price_memo: Memo<InlineText<32>>,
    }
}

fn fmt_price(rd: &Rd<'_, lane::Memo>, st: StateId<Model>) -> InlineText<32> {
    let price = *rd.local(&rd.state(st).price);
    InlineText::format_truncating(format_args!("{price:.2}"))
}

#[derive(PartialEq)]
struct Screen {
    st: Option<StateId<Model>>,
    single: StyleId,
    numeric: StyleId,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = ui.state(st);
        let _ = *ui.read(&m.tick);
        let shared = ui.read(&m.shared).share();
        let price_memo = m.price_memo;
        ui.column().gap(4.0).show(|ui| {
            ui.add(Label::text("Static Label", self.single));
            ui.add(Label::text(shared, self.single).ink(Token::Accent));
            ui.add(Label::of(Model::single_text(st), self.single));
            ui.sized(SizedBox::fixed(Size::new(140.0, 24.0)))
                .show(|ui| {
                    ui.add(
                        Label::of(Model::cell_text(st), self.numeric).align(Align2::RIGHT_CENTER),
                    );
                });
            ui.add(Label::of(Model::count(st), self.numeric));
            ui.add(Label::memo(price_memo, self.numeric));
        });
    }
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn inline_text_format_and_text_share_allocate_nothing() {
    let shared = Text::from(ByPtr::new(Arc::<str>::from("TEMP")));
    let (allocs, (formatted, cloned)) = allocations(|| {
        let formatted: InlineText<32> =
            InlineText::format_truncating(format_args!("{:.2}", 100.123_456));
        let cloned = shared.share();
        (formatted, cloned)
    });
    assert_eq!(allocs, 0);
    assert_eq!(formatted.as_str(), "100.12");
    assert_eq!(cloned, shared);
}

struct Rig {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Model>,
    numeric: StyleId,
    themes: Themes,
    slate: SchemeId,
    teal: PaletteId,
    alt: FeelId,
    full: FeelId,
    tag_a: ByPtr<Arc<str>>,
    tag_b: ByPtr<Arc<str>>,
}

impl Rig {
    fn new() -> Self {
        let mut declared = DeclaredStyles::new();
        let base = TextStyle::default().font_size(14.0);
        let single = declared.declare(&base.single_line());
        let numeric = declared.declare(&base.numeric().single_line());
        let cfg = Config {
            nodes: 128,
            rows: 32,
            ..Config::default()
        }
        .with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(320, 240, 2.0);
        let tag_a = ByPtr::new(Arc::<str>::from("TEMP"));
        let tag_b = ByPtr::new(Arc::<str>::from("LOAD"));
        let (st, themes, slate, teal, alt, full) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let slate = themes.add_scheme(&mut lease, SLATE);
            let teal = themes.add_palette(&mut lease, TEAL);
            let alt = themes.add_feel(&mut lease, &ALT_FEEL);
            let full = themes.add_feel(&mut lease, &FULL_FEEL);
            let st = lease.insert_state(|cx| Model {
                tick: cx.local(0),
                shared: cx.local(tag_a.share()),
                single_text: cx.local(InlineText::from_str_truncating("WARM-0")),
                cell_text: cx.local(InlineText::from_str_truncating("100.12")),
                count: cx.local(10),
                price: cx.local(200.501),
                price_memo: cx.memo(fmt_price),
            });
            (st, themes, slate, teal, alt, full)
        };
        let phases = unrooted.root(themes.root(Screen {
            st: Some(st),
            single,
            numeric,
        }));
        Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            st,
            numeric,
            themes,
            slate,
            teal,
            alt,
            full,
            tag_a,
            tag_b,
        }
    }

    fn frame(&mut self, full: bool) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        self.phases.frame(full, &mut self.delta);
        self.phases.visits().since(before)
    }

    fn warm_up(&mut self) {
        // Wait for the background NumericFace table to land and pre-warm slots
        // for the numeric alphabet digits, on the bounded worker wait (F-419;
        // F-513: it spun with no bound).
        {
            let engine = self.phases.text_mut().expect("text engine");
            let numeric = self.numeric;
            kui_text::testing::wait_for_numeric_worker(
                &library(),
                || {
                    engine.drain_numeric();
                    engine.numeric(numeric).map(|_| ())
                },
                "numeric table did not land",
            );
        }
        // Warm both steady vocabularies into TextEngine's shape cache & LocalSlots.
        self.phases.lease().update(self.st, |m, marks| {
            m.shared.set(marks, self.tag_b.share());
            m.single_text
                .set(marks, InlineText::from_str_truncating("WARM-1"));
            m.cell_text
                .set(marks, InlineText::from_str_truncating("0123456789.,"));
            m.count.set(marks, 11);
            m.price.set(marks, 200.511);
        });
        self.frame(false);
        self.phases.lease().update(self.st, |m, marks| {
            m.shared.set(marks, self.tag_a.share());
            m.single_text
                .set(marks, InlineText::from_str_truncating("WARM-0"));
            m.cell_text
                .set(marks, InlineText::from_str_truncating("100.12"));
            m.count.set(marks, 10);
            m.price.set(marks, 200.501);
        });
        self.frame(false);
        self.themes.set_scheme(&mut self.phases.lease(), self.slate);
        self.frame(false);
        self.themes
            .set_scheme(&mut self.phases.lease(), SchemeId::INSTALLED);
        self.frame(false);
    }
}

fn assert_zero_steady_checks(rig: &mut Rig) {
    // 1. Warm parent Build with equal labels: 0 allocs, all labels skipped.
    let (allocs, v) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.st, |m, marks| m.tick.edit(marks, |t| *t += 1));
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm parent rebuild allocated");
    assert_eq!((v.lane(BUILD), v.lane(MEASURE), v.lane(PAINT)), (1, 0, 0));

    // 2. Warm Label::of InlineText tick: 0 Build, 1 Measure, 1 Paint, 0 allocs.
    let (allocs, v) = allocations(|| {
        rig.phases.lease().update(rig.st, |m, marks| {
            m.cell_text
                .set(marks, InlineText::from_str_truncating("100.13"));
        });
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm Label::of InlineText tick allocated");
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 1, 0, 1]
    );

    // 3. Warm Label::of u64 Display tick: 0 Build, 1 Measure, 1 Paint, 0 allocs.
    let (allocs, v) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.st, |m, marks| m.count.set(marks, 11));
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm Label::of u64 tick allocated");
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 1, 0, 1]
    );

    // 4. Warm Label::memo sub-precision backdated tick (brand-new float!):
    // 0 Build, 0 Measure, 0 Place, 0 Paint, 0 allocs!
    let (allocs, v) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.st, |m, marks| m.price.set(marks, 200.504_321));
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm Label::memo backdated tick allocated");
    assert_eq!(v.memo_runs(), 1);
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 0, 0, 0]
    );

    // 5. Warm Label::memo visible tick: 0 Build, 1 Measure, 1 Paint, 0 allocs.
    let (allocs, v) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.st, |m, marks| m.price.set(marks, 200.511));
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm Label::memo visible tick allocated");
    assert_eq!(v.memo_runs(), 1);
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 1, 0, 1]
    );

    // 6. Warm Label::text(Shared) prop switch between pre-allocated handles: 0 allocs.
    let (allocs, _) = allocations(|| {
        let next = rig.tag_b.share();
        rig.phases
            .lease()
            .update(rig.st, |m, marks| m.shared.set(marks, next));
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm Label::text(Shared) switch allocated");

    // 7. Brand-new UNSEEN numeric figure through NumericFace table: 0 shapes, 0 allocs!
    let shapes_before_num = rig.phases.text().unwrap().shape_invocations();
    let (allocs, v) = allocations(|| {
        rig.phases.lease().update(rig.st, |m, marks| {
            m.cell_text
                .set(marks, InlineText::from_str_truncating("456,789.01"));
        });
        rig.frame(false)
    });
    assert_eq!(
        allocs, 0,
        "unseen numeric figure via NumericFace table allocated"
    );
    assert_eq!(
        rig.phases.text().unwrap().shape_invocations(),
        shapes_before_num,
        "unseen numeric figure must not invoke general shaper"
    );
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 1, 0, 1]
    );

    // 8. Cold-tick positive control (W1a-2b R2): ticking a non-numeric label to
    // a never-shaped string misses the shape cache (+1 shape invocation, > 0 allocs).
    let shapes_before_cold = rig.phases.text().unwrap().shape_invocations();
    let (cold_allocs, v) = allocations(|| {
        rig.phases.lease().update(rig.st, |m, marks| {
            m.single_text
                .set(marks, InlineText::from_str_truncating("COLD-UNSEEN-999"));
        });
        rig.frame(false)
    });
    assert_eq!(
        rig.phases.text().unwrap().shape_invocations(),
        shapes_before_cold + 1,
        "positive control: unseen non-numeric tick must invoke shaper once"
    );
    assert!(
        cold_allocs > 0,
        "positive control: unseen non-numeric tick must allocate on shape miss"
    );
    assert_eq!(v.lane(BUILD), 0);
    assert!(
        v.lane(MEASURE) >= 1 && v.lane(PAINT) == 1,
        "cold non-numeric tick must measure and paint"
    );
}

#[test]
fn steady_frames_leaf_ticks_memo_backdate_and_theme_switches_allocate_nothing() {
    let mut rig = Rig::new();
    // Positive control: cold first frame allocates > 0.
    let (cold, _) = allocations(|| rig.frame(true));
    assert!(cold > 0, "positive control: cold first frame must allocate");

    rig.warm_up();
    assert_zero_steady_checks(&mut rig);

    // 7-9. Warm scheme, palette, and feel switches: 0 lanes, 0 allocs.
    let (allocs, v) = allocations(|| {
        rig.themes.set_scheme(&mut rig.phases.lease(), rig.slate);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm scheme switch allocated");
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 0, 0, 0]
    );

    let (allocs, v) = allocations(|| {
        rig.themes.set_palette(&mut rig.phases.lease(), rig.teal);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm palette switch allocated");
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 0, 0, 0]
    );

    let (allocs, v) = allocations(|| {
        rig.themes.set_feel(&mut rig.phases.lease(), rig.alt);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm feel switch allocated");
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 0, 0, 0]
    );

    // A first switch that changes every catalog-0 cell (about 180 marks,
    // past anything the frames before wrote): the window's marks room
    // holds it.
    let (allocs, _) = allocations(|| {
        rig.themes.set_feel(&mut rig.phases.lease(), rig.full);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "a first switch of every part allocated");

    let stats = rig.phases.paint_stats();
    assert_eq!(stats.over_reserve, 0);
    assert_eq!(stats.chunk_moves, 0);
}
