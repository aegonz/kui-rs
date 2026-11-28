//! Behavioral, layout, reactivity, narrow-numeric, F-398 scale-invariance,
//! theme-isolation, LIT0 record-gate, and incremental==fresh oracle tests for
//! W1a-2b (`Text`, `InlineText`, and `Label`).

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use kui_core::cells::{ByPtr, Latest, LatestTx, Local, Shared, SharedTx};
use kui_core::layout::{Align2, Cross, Flex, Size, SizedBox};
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    BUILD, Body, Config, Lease, Lens, MEASURE, Memo, PAINT, PLACE, PaintCx, Phases, Rd, StateId,
    TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, LineRec, Paint, Paint32,
    PaletteEntry, QuadRec, RowLocal, SlotRef, flags,
};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterImage, StyleId, TextStyle,
};
use kui_types::Color;
use kui_widgets::feel::Recipe;
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Button, Component, Feel, FeelId, Finish, InlineText, InlineTextFull, Label, LabelBody, Look,
    Palette, PaletteId, Part, Root, Scheme, SchemeId, Text, Theme, Themes, Token, Ui, Widget,
    WidgetProps,
};

const THEME: Theme = kui_widgets::probe::THEME;

const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("label slate")
    .with(Token::Text, Srgb::hex(0xee_f0_f5))
    .with(Token::Bg, Srgb::hex(0x18_1c_22));

const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("label teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static ALT_KEY: Recipe = Recipe {
    radius: kui_widgets::feel::Corners::all(2.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::Key, Finish::Neutral)
};
static ALT_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("label alt")
    .part(Part::Key, &ALT_KEY);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Styles {
    body: StyleId,
    large: StyleId,
    single: StyleId,
    numeric: StyleId,
}

fn declared_styles() -> (DeclaredStyles, Styles) {
    let mut declared = DeclaredStyles::new();
    let base = TextStyle::default().font_size(14.0);
    let styles = Styles {
        body: declared.declare(&base),
        large: declared.declare(&TextStyle::default().font_size(24.0)),
        single: declared.declare(&base.single_line()),
        numeric: declared.declare(&base.numeric().single_line()),
    };
    (declared, styles)
}

fn text_config(recheck_memos: bool) -> (Config, Styles) {
    let (declared, styles) = declared_styles();
    let cfg = Config {
        nodes: 256,
        rows: 64,
        recheck_memos,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    (cfg, styles)
}

#[derive(Default)]
struct SlotTracker {
    slots: BTreeMap<u32, (u8, GlyphKeyBits)>,
}

impl SlotTracker {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.resets_slots() {
            self.slots.clear();
        }
        for assign in delta.slot_assignments() {
            self.slots
                .insert(assign.slot.index(), (assign.slot.generation(), assign.key));
        }
    }

    fn resolve(&self, slot: SlotRef) -> Option<GlyphKey> {
        let &(generation, bits) = self.slots.get(&slot.index())?;
        (generation == slot.generation() && generation != 0)
            .then(|| GlyphKey::from_bits(bits.words()).expect("valid glyph key"))
    }
}

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

fn segment_glyphs(
    delta: &FrameDelta,
    node: NodeId,
) -> Option<(Vec<kui_records::Run>, Vec<GlyphRec>)> {
    let write = delta
        .segments()
        .iter()
        .find(|seg| seg.id.index() == node.index())?;
    let runs = delta.runs_of(write).to_vec();
    let mut glyphs = Vec::new();
    for run in &runs {
        if let Some(slice) = delta.run_records::<GlyphRec>(run) {
            glyphs.extend_from_slice(slice);
        }
    }
    Some((runs, glyphs))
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
    (phases.visits().since(before), frame.shown)
}

fn lane_counts(v: Visits) -> [u64; 4] {
    [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)]
}

fn replay_delta(phases: &Phases) -> FrameDelta {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    delta
}

/// Assert zero literal-colour flags across every quad, line, and glyph record
/// in `delta`; returns the count of checked glyph records.
fn assert_no_literal_records(delta: &FrameDelta) -> usize {
    let mut glyphs_checked = 0;
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if let Some(quads) = delta.run_records::<QuadRec>(run) {
                for q in quads {
                    assert_eq!(
                        q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
                        0,
                        "literal colour in QuadRec: {q:?}"
                    );
                }
            }
            if let Some(lines) = delta.run_records::<LineRec>(run) {
                for l in lines {
                    assert_eq!(
                        l.flags() & (flags::LIT0 | flags::LIT1),
                        0,
                        "literal colour in LineRec: {l:?}"
                    );
                }
            }
            if let Some(glyphs) = delta.run_records::<GlyphRec>(run) {
                for g in glyphs {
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
    glyphs_checked
}

#[test]
fn text_static_and_shared_equality_share_and_hash() {
    assert_eq!(Text::EMPTY, Text::default());
    assert!(Text::EMPTY.is_empty());
    assert_eq!(Text::EMPTY.len(), 0);

    let a = Text::from("Order Book");
    let b = Text::Static("Order Book");
    let c = Text::from("Blotter");
    assert_eq!(a, b);
    assert_eq!(hash_of(&a), hash_of(&b));
    assert_ne!(a, c);
    assert_eq!(a.as_str(), "Order Book");
    assert_eq!(&*a, "Order Book");
    assert_eq!(format!("{a}"), "Order Book");
    assert_eq!(a.share(), a);
    assert_eq!(a.clone(), a);

    let ptr = ByPtr::new(Arc::<str>::from("AAPL"));
    let s1 = Text::from(ptr.share());
    let s2 = s1.share();
    let s3 = s1.clone();
    let twin = Text::shared(Arc::from("AAPL"));
    assert_eq!(s1, s2);
    assert_eq!(s1, s3);
    assert_eq!(hash_of(&s1), hash_of(&s2));
    assert_eq!(s1.as_str(), twin.as_str());
    assert_ne!(s1, twin, "distinct Arc allocations compare unequal by ptr");
    assert_ne!(
        s1,
        Text::from("AAPL"),
        "Static and Shared never compare equal (Eq transitivity)"
    );
    assert_eq!(s1.len(), 4);
}

#[test]
fn inline_text_formatting_utf8_truncation_copy_and_equality() {
    let a: InlineText<16> = InlineText::format_truncating(format_args!("{:.2}", 100.121));
    let b: InlineText<16> = InlineText::format_truncating(format_args!("{:.2}", 100.124));
    let c: InlineText<16> = InlineText::format_truncating(format_args!("{:.2}", 100.131));
    assert_eq!(a, b);
    assert_eq!(hash_of(&a), hash_of(&b));
    assert_ne!(a, c);
    assert_eq!(a.as_str(), "100.12");
    assert_eq!(a.len(), 6);
    assert_eq!(a.capacity(), 16);
    assert_eq!(a.remaining(), 10);
    assert!(a < c);

    // Copy + stale tail bytes after clear() must not affect equality or hash.
    let mut dirty: InlineText<16> = InlineText::try_from_str("0123456789abcdef").unwrap();
    dirty.clear();
    assert!(dirty.is_empty());
    write!(&mut dirty, "100.12").unwrap();
    let copied = dirty;
    assert_eq!(copied, a);
    assert_eq!(hash_of(&copied), hash_of(&a));

    // Exact fit succeeds; overflow fails atomically without partial mutation.
    let mut small: InlineText<4> = InlineText::try_from_str("ab").unwrap();
    assert_eq!(small.try_push_str("cde"), Err(InlineTextFull));
    assert_eq!(small.as_str(), "ab");
    assert_eq!(
        InlineText::<4>::try_format(format_args!("12345")),
        Err(InlineTextFull)
    );
    assert_eq!(
        InlineText::<4>::try_format(format_args!("1234"))
            .unwrap()
            .as_str(),
        "1234"
    );

    // Multi-byte UTF-8 truncation stays on char boundary and stops later chunks.
    let euro: InlineText<4> = InlineText::from_str_truncating("ab€cd");
    assert_eq!(euro.as_str(), "ab");
    let head = std::hint::black_box("ab€");
    let tail = std::hint::black_box("!");
    let multi: InlineText<4> = InlineText::format_truncating(format_args!("{head}{tail}"));
    assert_eq!(
        multi.as_str(),
        "ab",
        "trailing chunk must not appear after dropped multi-byte char"
    );
    let exact_euro: InlineText<5> = InlineText::from_str_truncating("ab€cd");
    assert_eq!(exact_euro.as_str(), "ab€");
}

kui_core::state! {
    struct PropScreenState {
        text: Local<Text>,
        shared: Local<ByPtr<Arc<str>>>,
        ink: Local<Token>,
    }
}

#[derive(PartialEq)]
struct PropScreen {
    st: Option<StateId<PropScreenState>>,
    style: StyleId,
}

impl Component for PropScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let m = rd.state(self.st.expect("attached"));
        let text = rd.local(&m.text).share();
        let shared = rd.local(&m.shared).share();
        let ink = *rd.local(&m.ink);
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.add(Label::text(text, self.style));
            ui.add(Label::text(shared, self.style).ink(ink));
            ui.add(Label::text("Ghost", self.style).ink(Token::Clear));
            ui.add(Label::text("Ghost", self.style));
        });
    }
}

#[test]
fn label_text_renders_glyphs_tokens_clear_and_rebind_reserve() {
    let (cfg, styles) = text_config(false);
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 200, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| PropScreenState {
            text: cx.local(Text::from("Hi")),
            shared: cx.local(ByPtr::new(Arc::<str>::from("AAPL"))),
            ink: cx.local(Token::Accent),
        });
        (themes, st)
    };
    let look = themes.look();
    let mut phases = unrooted.root(themes.root(PropScreen {
        st: Some(st),
        style: styles.body,
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    let labels = nodes_of::<LabelBody<Text>>(&phases);
    assert_eq!(labels.len(), 4);

    let (_, g_hi) = segment_glyphs(&delta, labels[0]).expect("Hi glyphs");
    assert_eq!(g_hi.len(), 2);
    assert!(g_hi.iter().all(|g| {
        g.color() == look.paint(Token::Text).word() && (g.flags() & flags::SNAP) != 0
    }));

    let (_, g_aapl) = segment_glyphs(&delta, labels[1]).expect("AAPL glyphs");
    assert_eq!(g_aapl.len(), 4);
    assert!(
        g_aapl
            .iter()
            .all(|g| g.color() == look.paint(Token::Accent).word())
    );

    // Token::Clear draws 0 glyph records while preserving identical layout size.
    assert!(
        segment_glyphs(&delta, labels[2]).is_none(),
        "Token::Clear draws 0 glyph records"
    );
    let rect_clear = phases.rect(labels[2]).unwrap();
    let rect_visible = phases.rect(labels[3]).unwrap();
    assert_eq!(
        (rect_clear[2], rect_clear[3]),
        (rect_visible[2], rect_visible[3]),
        "Token::Clear preserves layout size"
    );
    assert!(rect_clear[2] > 0.0 && rect_clear[3] > 0.0);

    // Unequal rebind from 2 chars to 32 chars updates reserve via set_reserve:
    // over_reserve == 0 and chunk_moves == 0.
    phases.lease().update(st, |m, marks| {
        m.text
            .set(marks, Text::from("A much longer label string here!"));
    });
    step_frame(&mut phases, &mut delta, false);
    let (_, g_long) = segment_glyphs(&delta, labels[0]).expect("long glyphs");
    assert_eq!(g_long.len(), 32, "all 32 characters emitted as glyphs");
    let stats = phases.paint_stats();
    assert_eq!(stats.over_reserve, 0, "set_reserve prevented over_reserve");
    assert_eq!(stats.chunk_moves, 0, "set_reserve prevented chunk_moves");
    assert_eq!(phases.recheck_paint(), []);
}

#[derive(PartialEq)]
struct AlignScreen {
    style: StyleId,
}

const ALL_ALIGNS: [Align2; 9] = [
    Align2::LEFT_TOP,
    Align2::CENTER_TOP,
    Align2::RIGHT_TOP,
    Align2::LEFT_CENTER,
    Align2::CENTER_CENTER,
    Align2::RIGHT_CENTER,
    Align2::LEFT_BOTTOM,
    Align2::CENTER_BOTTOM,
    Align2::RIGHT_BOTTOM,
];

impl Component for AlignScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(120.0, 48.0));
        ui.column(Flex::column(), |ui| {
            for (i, &align) in ALL_ALIGNS.iter().enumerate() {
                ui.key(i as u64).sized(fixed, |ui| {
                    ui.add(Label::text("Bid", self.style).align(align));
                });
            }
        });
    }
}

#[test]
fn label_align_positions_glyphs_inside_box_for_all_nine_anchors() {
    for scale in [1.0_f32, 2.0_f32] {
        let (cfg, styles) = text_config(false);
        let mut phases = Phases::new(
            cfg,
            || {},
            Root::new(AlignScreen {
                style: styles.single,
            }),
        );
        phases.set_viewport((200.0 * scale) as u32, (600.0 * scale) as u32, scale);
        install_theme::<AlignScreen>(&mut phases);
        let mut delta = FrameDelta::with_capacity(CAP);
        step_frame(&mut phases, &mut delta, true);

        let labels = nodes_of::<LabelBody<Text>>(&phases);
        assert_eq!(labels.len(), 9);
        let shaped = phases
            .text_mut()
            .unwrap()
            .shape("Bid", styles.single, Some((120.0 * scale) as u32), scale)
            .unwrap()
            .clone();
        let tw = shaped.size().width;
        let th = shaped.size().height;
        let (_, [gx0, gy0]) = shaped.displayed_runs()[0].located().next().unwrap();

        let mut origins = Vec::new();
        for (i, (&align, &node)) in ALL_ALIGNS.iter().zip(&labels).enumerate() {
            let (runs, glyphs) = segment_glyphs(&delta, node).expect("aligned glyphs");
            let base_y = i as f32 * 48.0;
            let at_x = align.horizontal.to_factor() * 120.0 * scale;
            let at_y = align.vertical.to_factor() * 48.0 * scale;
            let want_x = ((at_x - align.horizontal.to_factor() * tw + 0.5).floor() as i32 + gx0)
                as f32
                / scale;
            let want_y = ((base_y * scale).round() as i32
                + (at_y - align.vertical.to_factor() * th + 0.5).floor() as i32
                + gy0) as f32
                / scale;
            assert_eq!(
                glyphs[0].origin,
                [want_x, want_y],
                "scale={scale} align={align:?}"
            );
            // Bounds stay within the 120x48 box (allowing 1px AA/ink overhang).
            assert!(
                runs[0].bounds[0] >= -1.0 && runs[0].bounds[2] <= 121.0,
                "x bounds inside box: {:?} align={align:?}",
                runs[0].bounds
            );
            assert!(
                runs[0].bounds[1] >= base_y - 1.0 && runs[0].bounds[3] <= base_y + 49.0,
                "y bounds inside box: {:?} align={align:?}",
                runs[0].bounds
            );
            origins.push((glyphs[0].origin[0], glyphs[0].origin[1] - base_y));
        }
        // Horizontal monotonicity: LEFT < CENTER < RIGHT.
        assert!(origins[0].0 < origins[1].0 && origins[1].0 < origins[2].0);
        // Vertical monotonicity: TOP < CENTER < BOTTOM.
        assert!(origins[0].1 < origins[3].1 && origins[3].1 < origins[6].1);
        assert_eq!(phases.recheck_paint(), []);
    }
}

#[derive(PartialEq)]
struct BaselineScreen {
    large: StyleId,
    body: StyleId,
}

/// Parent body that builds three vertically-aligned labels and records each
/// child's declared `MeasureCx::baseline` under `child_box` constraints.
struct BaselineProbe {
    style: StyleId,
    look: Look,
    child_box: kui_core::layout::Constraints,
    recorded: Arc<std::sync::Mutex<Vec<Option<f32>>>>,
}

impl Body for BaselineProbe {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut kui_core::phase::BuildCx<'_>) {
        let mut ui = Ui::new(cx.kids(), self.look);
        ui.add(Label::text("Mid", self.style).align(Align2::LEFT_TOP));
        ui.add(Label::text("Mid", self.style).align(Align2::LEFT_CENTER));
        ui.add(Label::text("Mid", self.style).align(Align2::LEFT_BOTTOM));
    }

    fn measure(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        cx: &mut kui_core::phase::MeasureCx<'_>,
    ) -> Size {
        let mut out = Vec::new();
        let mut child = cx.first_child();
        while let Some(id) = child {
            let _ = cx.measure(id, self.child_box);
            out.push(cx.baseline(id));
            child = cx.next_sibling(id);
        }
        *self.recorded.lock().unwrap() = out;
        cx.constraints().max
    }
}

fn assert_aligned_baselines() {
    let (cfg, styles) = text_config(false);
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let probe = BaselineProbe {
        style: styles.body,
        look: Look::BARE,
        child_box: kui_core::layout::Constraints::tight(Size::new(100.0, 48.0)),
        recorded: Arc::clone(&recorded),
    };
    let mut phases = Phases::new(cfg, || {}, probe);
    phases.set_viewport(200, 100, 1.0);
    {
        let mut lease = phases.lease();
        let look = THEME.install(&mut lease).look();
        let root = lease.root();
        lease.body_mut::<BaselineProbe>(root).unwrap().look = look;
    }
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    let baselines = recorded.lock().unwrap().clone();
    let [Some(b_top), Some(b_mid), Some(b_bot)] = baselines.as_slice() else {
        panic!("every aligned label must declare a baseline: {baselines:?}");
    };
    assert!(
        *b_top < *b_mid && *b_mid < *b_bot,
        "vertical alignment shifts declared baseline: top={b_top} mid={b_mid} bot={b_bot}"
    );
}

impl Component for BaselineScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.row(Flex::row().cross(Cross::Baseline).gap(8.0), |ui| {
            ui.add(Label::text("Big", self.large));
            ui.add(Label::text("Small", self.body));
            ui.add(Label::text("", self.body));
            // Positive control: a Spacer of 14pt height declares NO baseline,
            // so Flex aligns its bottom edge with the row's baseline, placing
            // it strictly higher than the 14pt labels whose baselines sit above
            // their bottom edges.
            ui.add(kui_widgets::Spacer::fixed(Size::new(10.0, 20.0)));
        });
    }
}

#[test]
fn label_declares_first_baseline_including_empty_string_in_flex_baseline_row() {
    let (cfg, styles) = text_config(false);
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(BaselineScreen {
            large: styles.large,
            body: styles.body,
        }),
    );
    phases.set_viewport(400, 200, 1.0);
    install_theme::<BaselineScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    let labels = nodes_of::<LabelBody<Text>>(&phases);
    assert_eq!(labels.len(), 3);
    let r_big = phases.rect(labels[0]).unwrap();
    let r_small = phases.rect(labels[1]).unwrap();
    let r_empty = phases.rect(labels[2]).unwrap();
    let spacers = nodes_of::<kui_widgets::SpacerBody>(&phases);
    let r_spacer = phases.rect(spacers[0]).unwrap();

    // Expected first baselines from the text engine directly.
    let base_big = phases
        .text_mut()
        .unwrap()
        .shape("Big", styles.large, None, 1.0)
        .unwrap()
        .first_baseline()
        .unwrap()
        .trunc();
    let base_small = phases
        .text_mut()
        .unwrap()
        .shape("Small", styles.body, None, 1.0)
        .unwrap()
        .first_baseline()
        .unwrap()
        .trunc();
    assert!(r_big[3] > r_small[3], "24pt line taller than 14pt line");
    assert_eq!(
        r_small[1],
        (base_big - base_small).round(),
        "14pt label y must match exact baseline delta (not bottom alignment)"
    );
    assert!(
        r_small[1] + r_small[3] < r_big[1] + r_big[3],
        "baseline alignment sits strictly above bottom alignment"
    );
    assert_ne!(
        r_small[1], r_spacer[1],
        "baseline-declaring label differs from non-baseline spacer of same height"
    );
    assert_eq!(
        r_empty[1], r_small[1],
        "empty label keeps exact 14pt baseline offset"
    );
    assert_eq!(
        r_empty[3], r_small[3],
        "empty label keeps exact line height"
    );
    assert_eq!(r_empty[2], 0.0, "empty label has zero width");
    assert!(segment_glyphs(&delta, labels[2]).is_none());

    assert_aligned_baselines();
    assert_eq!(phases.recheck_paint(), []);
}

#[derive(PartialEq)]
struct BareScreen(StyleId);

impl Component for BareScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(Label::text("Bare", self.0));
    }
}

#[test]
#[should_panic(expected = "Theme::install")]
fn label_bare_look_panics_with_install_hint() {
    let (cfg, styles) = text_config(false);
    let mut phases = Phases::new(cfg, || {}, Root::new(BareScreen(styles.body)));
    phases.set_viewport(200, 100, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
}

kui_core::state! {
    struct LeafState {
        title: Local<String>,
        alt_title: Local<String>,
        inline_px: Local<InlineText<32>>,
        count: Local<u64>,
        latest_px: Latest<u64>,
        shared_sym: Shared<InlineText<16>>,
        use_alt: Local<bool>,
    }
}

#[derive(PartialEq)]
struct LeafScreen {
    st: Option<StateId<LeafState>>,
    styles: Styles,
    builds: ByPtr<Arc<AtomicU64>>,
}

impl Component for LeafScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        self.builds.fetch_add(1, Ordering::Relaxed);
        let st = self.st.expect("attached");
        let use_alt = *rd.local(&rd.state(st).use_alt);
        let sel = if use_alt {
            LeafState::alt_title(st)
        } else {
            LeafState::title(st)
        };
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.add(Label::of(sel, self.styles.single));
            ui.add(Label::of(LeafState::inline_px(st), self.styles.numeric));
            ui.add(Label::of(LeafState::count(st), self.styles.numeric));
            ui.add(Label::of(LeafState::latest_px(st), self.styles.numeric));
            ui.add(Label::of(LeafState::shared_sym(st), self.styles.single));
        });
    }
}

kui_core::state! {
    struct PropTickState {
        text: Local<ByPtr<Arc<str>>>,
    }
}

#[derive(PartialEq)]
struct PropTickScreen {
    st: Option<StateId<PropTickState>>,
    style: StyleId,
    builds: ByPtr<Arc<AtomicU64>>,
}

impl Component for PropTickScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        self.builds.fetch_add(1, Ordering::Relaxed);
        let st = self.st.expect("attached");
        let txt = rd.local(&rd.state(st).text).share();
        ui.add(Label::text(txt, self.style));
    }
}

fn make_leaf_window() -> (
    Phases,
    StateId<LeafState>,
    LatestTx<u64>,
    SharedTx<InlineText<16>>,
    Arc<AtomicU64>,
) {
    let (cfg, styles) = text_config(false);
    let builds = Arc::new(AtomicU64::new(0));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 300, 1.0);
    let (themes, st, latest_tx, shared_tx) = {
        let mut lease = unrooted.lease();
        let (latest_price, latest_tx) = Latest::new(lease.changes(), 42_u64);
        let (shared_sym, shared_tx) = Shared::new(
            lease.changes(),
            InlineText::<16>::from_str_truncating("AAPL"),
        );
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| LeafState {
            title: cx.local("Alpha".to_owned()),
            alt_title: cx.local("Omega".to_owned()),
            inline_px: cx.local(InlineText::from_str_truncating("100.12")),
            count: cx.local(7),
            latest_px: latest_price,
            shared_sym,
            use_alt: cx.local(false),
        });
        (themes, st, latest_tx, shared_tx)
    };
    let phases = unrooted.root(themes.root(LeafScreen {
        st: Some(st),
        styles,
        builds: ByPtr::new(Arc::clone(&builds)),
    }));
    (phases, st, latest_tx, shared_tx, builds)
}

#[test]
fn label_of_reads_leaf_cells_with_zero_enclosing_build_and_fn_addr_eq() {
    let (mut phases, st, mut latest_tx, mut shared_tx, builds) = make_leaf_window();
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    assert_eq!(builds.load(Ordering::Relaxed), 1);

    // 1. Tick Local<String>: 0 Build, 1 Paint (width changes so parent Measure climbs).
    phases
        .lease()
        .update(st, |m, marks| m.title.set(marks, "Beta!".to_owned()));
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(builds.load(Ordering::Relaxed), 1, "0 enclosing Builds");
    assert_eq!((v.lane(BUILD), v.lane(PAINT)), (0, 1));
    assert!(v.lane(MEASURE) >= 1);

    // 2. Tick Local<InlineText<32>> (tabular width equal => 0 Place too!).
    phases.lease().update(st, |m, marks| {
        m.inline_px
            .set(marks, InlineText::from_str_truncating("100.13"));
    });
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!(lane_counts(v), [0, 1, 0, 1]);

    // 3. Tick Local<u64> (Display-formatted into scratch, 0 Build).
    phases.lease().update(st, |m, marks| m.count.set(marks, 8));
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!(lane_counts(v), [0, 1, 0, 1]);

    // 4. Tick Latest<u64> (off-thread atomic cell, 0 Build).
    latest_tx.store(99);
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!(lane_counts(v), [0, 1, 0, 1]);

    // 5. Tick Shared<InlineText<16>> (off-thread shared cell, 0 Build, 1 Paint).
    shared_tx.publish(InlineText::from_str_truncating("MSFT"));
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!((v.lane(BUILD), v.lane(PAINT)), (0, 1));
    assert!(v.lane(MEASURE) >= 1);

    // 6. Switch the lens (title -> alt_title): the lenses differ by fn
    // address, so the label rebinds to alt_title ("Omega"), while the 4
    // unchanged Label::of siblings stay skipped.
    phases
        .lease()
        .update(st, |m, marks| m.use_alt.set(marks, true));
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(builds.load(Ordering::Relaxed), 2);
    assert_eq!((v.lane(BUILD), v.lane(PAINT)), (1, 1));
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert_eq!(phases.recheck_paint(), []);

    // Positive control: prop-bound Label::text DOES re-run enclosing Build.
    let (cfg, styles) = text_config(false);
    let prop_builds = Arc::new(AtomicU64::new(0));
    let mut prop_unrooted = Phases::unrooted(cfg, || {}, |_| {});
    prop_unrooted.set_viewport(300, 100, 1.0);
    let (themes, pst) = {
        let mut lease = prop_unrooted.lease();
        let themes = THEME.install(&mut lease);
        let pst = lease.insert_state(|cx| PropTickState {
            text: cx.local(ByPtr::new(Arc::<str>::from("100.12"))),
        });
        (themes, pst)
    };
    let mut prop_phases = prop_unrooted.root(themes.root(PropTickScreen {
        st: Some(pst),
        style: styles.single,
        builds: ByPtr::new(Arc::clone(&prop_builds)),
    }));
    step_frame(&mut prop_phases, &mut delta, true);
    assert_eq!(prop_builds.load(Ordering::Relaxed), 1);
    prop_phases.lease().update(pst, |m, marks| {
        m.text.set(marks, ByPtr::new(Arc::<str>::from("100.13")));
    });
    let (pv, _) = step_frame(&mut prop_phases, &mut delta, false);
    assert_eq!(
        prop_builds.load(Ordering::Relaxed),
        2,
        "positive control: prop-bound Label::text re-runs enclosing Build"
    );
    assert_eq!(pv.lane(BUILD), 1);
}

kui_core::state! {
    struct MemoPriceState {
        price: Local<f64>,
        shown: Memo<InlineText<32>>,
    }
}

fn format_price(rd: &Rd<'_, lane::Memo>, st: StateId<MemoPriceState>) -> InlineText<32> {
    let price = *rd.local(&rd.state(st).price);
    InlineText::format_truncating(format_args!("{price:.2}"))
}

#[derive(PartialEq)]
struct MemoPriceScreen {
    st: Option<StateId<MemoPriceState>>,
    style: StyleId,
    builds: ByPtr<Arc<AtomicU64>>,
}

impl Component for MemoPriceScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        self.builds.fetch_add(1, Ordering::Relaxed);
        // Copy the Memo handle via rd.state without reading its value in Build!
        let shown = rd.state(self.st.expect("attached")).shown;
        ui.add(Label::memo(shown, self.style));
    }
}

#[test]
fn label_memo_backdates_subprecision_ticks_for_zero_build_measure_paint() {
    let (cfg, styles) = text_config(true);
    let builds = Arc::new(AtomicU64::new(0));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(300, 100, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| MemoPriceState {
            price: cx.local(100.121),
            shown: cx.memo(format_price),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(MemoPriceScreen {
        st: Some(st),
        style: styles.numeric,
        builds: ByPtr::new(Arc::clone(&builds)),
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    let label = nodes_of::<LabelBody<Memo<InlineText<32>>>>(&phases)[0];
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    let (_, g_initial) = segment_glyphs(&delta, label).expect("100.12 glyphs");
    assert_eq!(g_initial.len(), 6);

    // Tick under shown precision (100.121 -> 100.124): Memo recomputes and
    // backdates => 0 Build, 0 Measure, 0 Place, 0 Paint!
    phases
        .lease()
        .update(st, |m, marks| m.price.set(marks, 100.124));
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(!shown, "backdated tick publishes nothing");
    assert!(delta.is_empty());
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!(v.memo_runs(), 1, "anchor: memo ran and backdated");
    assert_eq!(lane_counts(v), [0, 0, 0, 0]);

    // Tick crossing visible precision (100.124 -> 100.131): 0 Build, 1 Measure,
    // 0 Place (tabular numeric width unchanged), 1 Paint!
    phases
        .lease()
        .update(st, |m, marks| m.price.set(marks, 100.131));
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(builds.load(Ordering::Relaxed), 1, "still 0 Builds");
    assert_eq!(v.memo_runs(), 1);
    assert_eq!(lane_counts(v), [0, 1, 0, 1]);
    let (_, g_updated) = segment_glyphs(&delta, label).expect("100.13 glyphs");
    assert_eq!(g_updated.len(), 6);
    assert_ne!(g_updated[5].slot, g_initial[5].slot, "'2' changed to '3'");
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert_eq!(phases.recheck_paint(), []);
}

kui_core::state! {
    struct NumericNarrowState {
        figure: Local<InlineText<32>>,
    }
}

#[derive(PartialEq)]
struct NumericNarrowScreen {
    st: Option<StateId<NumericNarrowState>>,
    numeric: StyleId,
    narrow_w: f32,
}

impl Component for NumericNarrowScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        ui.column(Flex::column().gap(4.0), |ui| {
            // Full-width control (loose width > figure width).
            ui.add(Label::of(NumericNarrowState::figure(st), self.numeric));
            // Narrow single-line numeric ellipsis label (w-design.md:116, Fable F7).
            ui.sized(SizedBox::width(self.narrow_w), |ui| {
                ui.add(Label::of(NumericNarrowState::figure(st), self.numeric));
            });
        });
    }
}

fn check_ink_inside_width(
    delta: &FrameDelta,
    tracker: &SlotTracker,
    node: NodeId,
    max_width: f32,
) -> (usize, Vec<GlyphKey>) {
    let (runs, glyphs) = segment_glyphs(delta, node).expect("numeric glyphs");
    assert_eq!(runs.len(), 1);
    let mut raster = GlyphRasterizer::new();
    let mut img = RasterImage::new();
    let mut faces = library().raster_faces();
    let mut keys = Vec::with_capacity(glyphs.len());
    for g in &glyphs {
        let key = tracker.resolve(g.slot).expect("resolved slot");
        keys.push(key);
        if !faces.rasterize(key, &mut raster, &mut img).expect("face") {
            continue;
        }
        let ([bx, _], [w, h]) = (img.offset(), img.size().map(|v| v as i32));
        if w == 0 || h == 0 {
            continue;
        }
        let right = g.origin[0] + (bx + w) as f32;
        assert!(
            right <= max_width + 1.0,
            "glyph right {right} overflowed narrow box width {max_width}"
        );
    }
    (glyphs.len(), keys)
}

/// Drain `phases`, built on [`library`], until `style`'s table lands, on
/// the bounded worker wait (F-419; F-513: it spun with no bound).
fn wait_for_numeric(phases: &mut Phases, style: StyleId) {
    let engine = phases.text_mut().expect("text engine");
    kui_text::testing::wait_for_numeric_worker(
        &library(),
        || {
            engine.drain_numeric();
            engine.numeric(style).map(|_| ())
        },
        "numeric table did not land",
    );
}

fn assert_full_numeric_table_zero_shapes(numeric: StyleId) -> f32 {
    #[derive(PartialEq)]
    struct FullOnlyNumeric {
        st: Option<StateId<NumericNarrowState>>,
        numeric: StyleId,
    }
    impl Component for FullOnlyNumeric {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            let st = self.st.expect("attached");
            ui.add(Label::of(NumericNarrowState::figure(st), self.numeric));
        }
    }
    let mut unrooted = Phases::unrooted(text_config(false).0, || {}, |_| {});
    unrooted.set_viewport(320, 200, 1.0);
    let (themes, full_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let full_st = lease.insert_state(|cx| NumericNarrowState {
            figure: cx.local(InlineText::from_str_truncating("123,456.78")),
        });
        (themes, full_st)
    };
    let mut full_only = unrooted.root(themes.root(FullOnlyNumeric {
        st: Some(full_st),
        numeric,
    }));
    wait_for_numeric(&mut full_only, numeric);

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut tracker = SlotTracker::default();
    let shapes_before_first = full_only.text().unwrap().shape_invocations();
    step_frame(&mut full_only, &mut delta, true);
    tracker.apply(&delta);
    assert_eq!(
        full_only.text().unwrap().shape_invocations(),
        shapes_before_first,
        "full-width numeric Label must take NumericFace table, not engine.shape"
    );
    let full_node =
        nodes_of::<LabelBody<Lens<NumericNarrowState, Local<InlineText<32>>>>>(&full_only)[0];
    let full_width = full_only.rect(full_node).unwrap()[2];
    let (count_before, _) = check_ink_inside_width(&delta, &tracker, full_node, 320.0);
    assert_eq!(count_before, 10);

    // Tick to a brand-new unseen figure: still 0 general-shaper invocations and
    // identical tabular figure width.
    full_only.lease().update(full_st, |m, marks| {
        m.figure
            .set(marks, InlineText::from_str_truncating("987,654.32"));
    });
    let shapes_before_tick = full_only.text().unwrap().shape_invocations();
    let (v, shown) = step_frame(&mut full_only, &mut delta, false);
    tracker.apply(&delta);
    assert!(shown);
    assert_eq!(
        full_only.text().unwrap().shape_invocations(),
        shapes_before_tick,
        "unseen numeric tick must stay on NumericFace table (0 shapes)"
    );
    assert_eq!(full_only.rect(full_node).unwrap()[2], full_width);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(full_only.recheck_paint(), []);
    full_width
}

#[test]
fn numeric_label_takes_numeric_table_not_general_shaper() {
    let (cfg, styles) = text_config(false);
    let mut probe = Phases::new(cfg, || {}, ());
    wait_for_numeric(&mut probe, styles.numeric);
    let full_w = probe
        .text_mut()
        .unwrap()
        .shape("123,456.78", styles.numeric, None, 1.0)
        .unwrap()
        .size()
        .width;
    let dot_glyph_id = probe
        .text_mut()
        .unwrap()
        .shape(".", styles.numeric, None, 1.0)
        .unwrap()
        .displayed_runs()[0]
        .located()
        .next()
        .unwrap()
        .0
        .glyph_id();
    let narrow_w = (full_w * 0.55).floor();
    assert!(narrow_w > 16.0 && narrow_w < full_w - 10.0);

    // 1. Full-width `.numeric().single_line()` Label alone: after the numeric
    // table lands, ticking to a brand-new unseen figure invokes `engine.shape`
    // 0 times (fails immediately if core bypasses `NumericFace`).
    let full_numeric_w = assert_full_numeric_table_zero_shapes(styles.numeric);

    // 2. Narrow `.numeric().single_line()` Label (w-design.md:116, Fable F7)
    // alongside full-width control: narrow box (< figure width) falls back to
    // general shaper, ellipsizes with "..." and keeps zero ink overflow.
    let mut unrooted = Phases::unrooted(text_config(false).0, || {}, |_| {});
    unrooted.set_viewport(320, 200, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| NumericNarrowState {
            figure: cx.local(InlineText::from_str_truncating("123,456.78")),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(NumericNarrowScreen {
        st: Some(st),
        numeric: styles.numeric,
        narrow_w,
    }));
    wait_for_numeric(&mut phases, styles.numeric);

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut tracker = SlotTracker::default();
    let shapes_before_narrow = phases.text().unwrap().shape_invocations();
    step_frame(&mut phases, &mut delta, true);
    tracker.apply(&delta);
    assert!(
        phases.text().unwrap().shape_invocations() > shapes_before_narrow,
        "narrow numeric label must fall back to general shaper for ellipsis"
    );

    let labels = nodes_of::<LabelBody<Lens<NumericNarrowState, Local<InlineText<32>>>>>(&phases);
    assert_eq!(labels.len(), 2);

    let r_full = phases.rect(labels[0]).unwrap();
    let (count_full, keys_full) = check_ink_inside_width(&delta, &tracker, labels[0], 320.0);
    assert_eq!(count_full, 10, "full-width control renders all 10 glyphs");
    assert!(
        !keys_full[keys_full.len() - 3..]
            .iter()
            .all(|k| k.glyph_id() == dot_glyph_id),
        "full-width control is not ellipsized"
    );
    assert_eq!(
        r_full[2], full_numeric_w,
        "full-width numeric control matches NumericFace width"
    );
    assert!(r_full[2] > narrow_w + 10.0);

    let r_ellip = phases.rect(labels[1]).unwrap();
    let (count_ellip, keys_ellip) = check_ink_inside_width(&delta, &tracker, labels[1], narrow_w);
    assert!(
        r_ellip[2] <= narrow_w,
        "narrow ellipsis width {} exceeded {narrow_w}",
        r_ellip[2]
    );
    assert!(
        count_ellip >= 3 && count_ellip < count_full,
        "narrow ellipsis truncated: {count_ellip} < {count_full}"
    );
    assert!(
        keys_ellip[count_ellip - 3..]
            .iter()
            .all(|k| k.glyph_id() == dot_glyph_id),
        "narrow numeric single_line ends with '...' ellipsis"
    );
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn wrapping_body_label_grows_height_keeps_first_baseline_and_aligns() {
    let (cfg, styles) = text_config(false);
    let text = "Execution routing venue depth";
    let mut probe = Phases::new(cfg, || {}, ());
    let one_line = probe
        .text_mut()
        .unwrap()
        .shape(text, styles.body, None, 1.0)
        .unwrap();
    let one_w = one_line.size().width;
    let one_h = one_line.size().height;
    let one_base = one_line.first_baseline().unwrap().trunc();
    let half_w = (one_w * 0.52).floor();
    let two_line = probe
        .text_mut()
        .unwrap()
        .shape(text, styles.body, Some(half_w as u32), 1.0)
        .unwrap();
    let two_h = two_line.size().height;
    assert!(two_h > one_h + 4.0, "expected wrapping to >= 2 lines");

    #[derive(PartialEq)]
    struct WrapScreen {
        body: StyleId,
        half_w: f32,
        two_h: f32,
        text: &'static str,
    }
    impl Component for WrapScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.column(Flex::column().gap(8.0), |ui| {
                ui.sized(SizedBox::width(self.half_w), |ui| {
                    ui.add(Label::text(self.text, self.body));
                });
                ui.sized(
                    SizedBox::fixed(Size::new(self.half_w + 40.0, self.two_h + 20.0)),
                    |ui| {
                        ui.add(Label::text(self.text, self.body).align(Align2::RIGHT_BOTTOM));
                    },
                );
            });
        }
    }

    let mut phases = Phases::new(
        text_config(false).0,
        || {},
        Root::new(WrapScreen {
            body: styles.body,
            half_w,
            two_h,
            text,
        }),
    );
    phases.set_viewport(400, 300, 1.0);
    install_theme::<WrapScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    let labels = nodes_of::<LabelBody<Text>>(&phases);
    assert_eq!(labels.len(), 2);
    let r_wrap = phases.rect(labels[0]).unwrap();
    assert!(
        (r_wrap[3] - two_h).abs() <= 1.0,
        "wrapped height matches 2-line shape"
    );
    let (_, g_top) = segment_glyphs(&delta, labels[0]).expect("wrapped glyphs");
    let (_, g_bot) = segment_glyphs(&delta, labels[1]).expect("aligned wrapped glyphs");
    assert!(
        g_bot[0].origin[1] > g_top[0].origin[1] + 15.0,
        "Align2::RIGHT_BOTTOM anchors the whole wrapped block lower"
    );
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.recheck_paint(), []);

    // Verify wrapped label declares its first line's baseline via a direct parent probe.
    assert_wrapped_first_baseline(styles.body, text, half_w, one_base);
}

fn assert_wrapped_first_baseline(style: StyleId, text: &'static str, half_w: f32, want: f32) {
    struct WrapBaselineProbe {
        style: StyleId,
        look: Look,
        text: &'static str,
        half_w: f32,
        seen: Arc<std::sync::Mutex<Option<f32>>>,
    }
    impl Body for WrapBaselineProbe {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut kui_core::phase::BuildCx<'_>) {
            let mut ui = Ui::new(cx.kids(), self.look);
            ui.add(Label::text(self.text, self.style));
        }
        fn measure(
            &self,
            _rd: &Rd<'_, lane::Measure>,
            cx: &mut kui_core::phase::MeasureCx<'_>,
        ) -> Size {
            let child = cx.first_child().expect("label child");
            let sz = cx.measure(
                child,
                kui_core::layout::Constraints::loose(Size::new(self.half_w, 300.0)),
            );
            *self.seen.lock().unwrap() = cx.baseline(child);
            sz
        }
    }
    let seen = Arc::new(std::sync::Mutex::new(None));
    let mut bp = Phases::new(
        text_config(false).0,
        || {},
        WrapBaselineProbe {
            style,
            look: Look::BARE,
            text,
            half_w,
            seen: Arc::clone(&seen),
        },
    );
    bp.set_viewport(400, 300, 1.0);
    {
        let mut lease = bp.lease();
        let look = THEME.install(&mut lease).look();
        let root = lease.root();
        lease.body_mut::<WrapBaselineProbe>(root).unwrap().look = look;
    }
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut bp, &mut delta, true);
    assert_eq!(
        *seen.lock().unwrap(),
        Some(want),
        "wrapped label declares its first line's baseline"
    );
}

#[test]
fn shared_text_rebind_with_equal_bytes_reruns_lanes_with_zero_shapes_and_empty_delta() {
    kui_core::state! {
        struct SharedSwap {
            sym: Local<ByPtr<Arc<str>>>,
        }
    }
    #[derive(PartialEq)]
    struct SwapScreen {
        st: Option<StateId<SharedSwap>>,
        style: StyleId,
    }
    impl Component for SwapScreen {
        fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            let sym = rd.local(&rd.state(self.st.expect("attached")).sym).share();
            ui.add(Label::text(sym, self.style));
        }
    }
    let (cfg, styles) = text_config(false);
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(300, 100, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| SharedSwap {
            sym: cx.local(ByPtr::new(Arc::<str>::from("AAPL"))),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(SwapScreen {
        st: Some(st),
        style: styles.single,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    let lbl = nodes_of::<LabelBody<Text>>(&phases)[0];
    let shapes_before = phases.text().unwrap().shape_invocations();

    // Swap to a distinct Arc allocation with identical bytes ("AAPL"):
    // pointer equality triggers parent Build + Label Measure + Label Paint,
    // with 0 new shapes (cache keyed by content) and an empty delta for that
    // segment (paint cut-off compares records equal).
    phases.lease().update(st, |m, marks| {
        m.sym.set(marks, ByPtr::new(Arc::<str>::from("AAPL")));
    });
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [1, 1, 0, 1],
        "distinct Arc re-runs Build/Measure/Paint"
    );
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before,
        "shape cache must hit by content (0 new shapes)"
    );
    assert!(
        segment_glyphs(&delta, lbl).is_none(),
        "paint cut-off must suppress unchanged segment records"
    );
    assert!(!shown);
}

kui_core::state! {
    struct ScaleState {
        num: Local<InlineText<32>>,
        raw: Local<f64>,
        memo_long: Memo<InlineText<64>>,
    }
}

fn fmt_scale_memo(rd: &Rd<'_, lane::Memo>, st: StateId<ScaleState>) -> InlineText<64> {
    let v = *rd.local(&rd.state(st).raw);
    InlineText::format_truncating(format_args!(
        "ExtremelyLongInstrumentTitle-{v:.2}-TruncatesCleanly"
    ))
}

#[derive(PartialEq)]
struct ScaleScreen {
    st: Option<StateId<ScaleState>>,
    styles: Styles,
}

impl Component for ScaleScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let memo_long = rd.state(st).memo_long;
        ui.sized(SizedBox::width(150.0), |ui| {
            ui.column(Flex::column().gap(4.0), |ui| {
                ui.add(Label::text(
                    "Fills arrive in bursts at the open and the spread widens across levels",
                    self.styles.body,
                ));
                ui.add(Label::of(ScaleState::num(st), self.styles.numeric));
                ui.add(Label::memo(memo_long, self.styles.single));
                ui.sized(SizedBox::fixed(Size::new(150.0, 28.0)), |ui| {
                    ui.add(
                        Label::text("Right", self.styles.single)
                            .align(Align2::RIGHT_CENTER)
                            .ink(Token::Accent),
                    );
                });
            });
        });
    }
}

#[derive(Debug, PartialEq)]
struct LabelSnap {
    rect: [f32; 4],
    bounds: [f32; 4],
    glyphs: Vec<([f32; 2], GlyphKey, Paint32)>,
}

fn build_scale_window(scale: f32) -> (Phases, Vec<NodeId>) {
    let (cfg, styles) = text_config(false);
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport((320.0 * scale) as u32, (260.0 * scale) as u32, scale);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ScaleState {
            num: cx.local(InlineText::from_str_truncating("AAPL 184.25")),
            raw: cx.local(184.25),
            memo_long: cx.memo(fmt_scale_memo),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(ScaleScreen {
        st: Some(st),
        styles,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let mut nodes = Vec::new();
    nodes.extend(nodes_of::<LabelBody<Text>>(&phases));
    nodes.extend(nodes_of::<LabelBody<Lens<ScaleState, Local<InlineText<32>>>>>(&phases));
    nodes.extend(nodes_of::<LabelBody<Memo<InlineText<64>>>>(&phases));
    assert_eq!(nodes.len(), 4);
    (phases, nodes)
}

fn snap_nodes(
    phases: &Phases,
    delta: &FrameDelta,
    tracker: &SlotTracker,
    nodes: &[NodeId],
) -> Vec<LabelSnap> {
    nodes
        .iter()
        .map(|&node| {
            let (runs, glyphs) = segment_glyphs(delta, node).expect("label written");
            assert_eq!(runs.len(), 1);
            let resolved = glyphs
                .iter()
                .map(|g| {
                    (
                        g.origin,
                        tracker.resolve(g.slot).expect("slot resolves"),
                        g.color(),
                    )
                })
                .collect();
            LabelSnap {
                rect: phases.rect(node).unwrap(),
                bounds: runs[0].bounds,
                glyphs: resolved,
            }
        })
        .collect()
}

#[test]
fn f398_scale_invariance_two_to_one_to_two_returns_bit_exact() {
    let (mut phases, nodes) = build_scale_window(2.0);
    let mut tracker = SlotTracker::default();
    let replay_2 = replay_delta(&phases);
    tracker.apply(&replay_2);
    let initial_2x = snap_nodes(&phases, &replay_2, &tracker, &nodes);
    assert!(
        initial_2x
            .iter()
            .flat_map(|s| &s.glyphs)
            .all(|(_, key, _)| key.font_size() == 28.0)
    );
    assert_eq!(phases.recheck_paint(), []);

    // Scale 2.0 -> 1.0: same-frame SLOTS_RESET, zero stale-scale glyphs.
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.set_viewport(320, 260, 1.0);
    let (_, shown) = step_frame(&mut phases, &mut delta, false);
    tracker.apply(&delta);
    assert!(shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(phases.slot_stats().unwrap().resets, 1);
    assert!(delta.slot_assignments().iter().all(|a| {
        a.slot.generation() == 2 && GlyphKey::from_bits(a.key.words()).unwrap().font_size() == 14.0
    }));
    let scaled_1x = snap_nodes(&phases, &delta, &tracker, &nodes);
    assert_eq!(phases.recheck_paint(), []);

    // Compare against fresh 1.0x window bit-for-bit.
    let (fresh_1, fresh_nodes) = build_scale_window(1.0);
    let fresh_replay = replay_delta(&fresh_1);
    let mut fresh_tracker = SlotTracker::default();
    fresh_tracker.apply(&fresh_replay);
    let fresh_1x = snap_nodes(&fresh_1, &fresh_replay, &fresh_tracker, &fresh_nodes);
    assert_eq!(scaled_1x, fresh_1x, "transitioned 1x matches fresh 1x");

    for (a2, a1) in initial_2x.iter().zip(&scaled_1x) {
        assert_eq!(a2.glyphs.len(), a1.glyphs.len(), "identical glyph count");
        let ids2: Vec<u16> = a2.glyphs.iter().map(|(_, k, _)| k.glyph_id()).collect();
        let ids1: Vec<u16> = a1.glyphs.iter().map(|(_, k, _)| k.glyph_id()).collect();
        assert_eq!(ids2, ids1, "identical glyph IDs across 2x and 1x");
        assert!((a2.rect[2] - a1.rect[2]).abs() <= 0.5);
        assert!((a2.rect[3] - a1.rect[3]).abs() <= 1.0);
    }

    // Scale 1.0 -> 2.0: returns bit-for-bit to initial 2.0x snapshot.
    phases.set_viewport(640, 520, 2.0);
    let (_, shown) = step_frame(&mut phases, &mut delta, false);
    tracker.apply(&delta);
    assert!(shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(phases.slot_stats().unwrap().resets, 2);
    assert!(delta.slot_assignments().iter().all(|a| {
        a.slot.generation() == 3 && GlyphKey::from_bits(a.key.words()).unwrap().font_size() == 28.0
    }));
    let returned_2x = snap_nodes(&phases, &delta, &tracker, &nodes);
    assert_eq!(returned_2x, initial_2x, "2x -> 1x -> 2x bit-exact return");
    assert_eq!(phases.recheck_paint(), []);
}

kui_core::state! {
    struct ThemeLabelState {
        cell: Local<InlineText<32>>,
        memo: Memo<InlineText<32>>,
        scoped: Local<Look>,
    }
}

fn fmt_theme_memo(rd: &Rd<'_, lane::Memo>, st: StateId<ThemeLabelState>) -> InlineText<32> {
    *rd.local(&rd.state(st).cell)
}

#[derive(PartialEq)]
struct ThemeLabelScreen {
    st: Option<StateId<ThemeLabelState>>,
    style: StyleId,
}

impl Component for ThemeLabelScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let scoped = *rd.local(&rd.state(st).scoped);
        let memo = rd.state(st).memo;
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.add(Label::text("Ambient", self.style));
            ui.add(Label::of(ThemeLabelState::cell(st), self.style).ink(Token::Accent));
            ui.add(Label::memo(memo, self.style).ink(Token::Muted));
            ui.look(scoped, |ui| {
                ui.add(Label::text("Fixed", self.style));
            });
        });
    }
}

#[derive(PartialEq)]
struct ButtonFeelControl;

impl Component for ButtonFeelControl {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(Button::new(()));
    }
}

#[test]
fn theme_switches_and_scoped_looks_run_zero_lanes_on_labels() {
    let (cfg, styles) = text_config(false);
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(300, 200, 1.0);
    let (themes, slate, teal, alt, fixed_look, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        let fixed_chrome = themes
            .fixed_chrome(&mut lease, SchemeId::INSTALLED)
            .unwrap();
        let fixed_look = themes.look().with_chrome(fixed_chrome);
        let st = lease.insert_state(|cx| ThemeLabelState {
            cell: cx.local(InlineText::from_str_truncating("Cell")),
            memo: cx.memo(fmt_theme_memo),
            scoped: cx.local(fixed_look),
        });
        (themes, slate, teal, alt, fixed_look, st)
    };
    let mut phases = unrooted.root(themes.root(ThemeLabelScreen {
        st: Some(st),
        style: styles.single,
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    let text_nodes = nodes_of::<LabelBody<Text>>(&phases);
    let (_, g_amb) = segment_glyphs(&delta, text_nodes[0]).unwrap();
    let (_, g_fix) = segment_glyphs(&delta, text_nodes[1]).unwrap();
    assert_eq!(g_amb[0].color(), themes.look().paint(Token::Text).word());
    assert_eq!(g_fix[0].color(), fixed_look.paint(Token::Text).word());
    assert_ne!(
        g_amb[0].color(),
        g_fix[0].color(),
        "scoped fixed chrome resolves to distinct palette slot"
    );

    // Scheme switch: 0 lanes, palette written.
    themes.set_scheme(&mut phases.lease(), slate);
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(lane_counts(v), [0, 0, 0, 0]);
    assert!(!delta.palette_writes().is_empty());
    assert!(delta.segments().is_empty());

    // Palette switch: 0 lanes, palette written.
    themes.set_palette(&mut phases.lease(), teal);
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(lane_counts(v), [0, 0, 0, 0]);
    assert!(!delta.palette_writes().is_empty());
    assert!(delta.segments().is_empty());

    // Feel switch: 0 lanes on every Label (no feel-cell subscription!).
    themes.set_feel(&mut phases.lease(), alt);
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(!shown);
    assert_eq!(lane_counts(v), [0, 0, 0, 0]);

    // Positive control: the exact same feel switch DOES repaint a Button!
    let mut btn_phases = Phases::new(Config::default(), || {}, Root::new(ButtonFeelControl));
    btn_phases.set_viewport(200, 100, 1.0);
    let (btn_themes, btn_alt) = {
        let mut lease = btn_phases.lease();
        let t = THEME.install(&mut lease);
        assert!(Root::<ButtonFeelControl>::set_look(&mut lease, t.look()));
        let a = t.add_feel(&mut lease, &ALT_FEEL);
        (t, a)
    };
    step_frame(&mut btn_phases, &mut delta, true);
    btn_themes.set_feel(&mut btn_phases.lease(), btn_alt);
    let (bv, bshown) = step_frame(&mut btn_phases, &mut delta, false);
    assert!(bshown && bv.lane(PAINT) >= 1, "positive control repaints");
}

#[derive(PartialEq)]
struct AllTokensScreen(StyleId);

const INK_TOKENS: [Token; 10] = [
    Token::Text,
    Token::TextStrong,
    Token::Muted,
    Token::MutedDim,
    Token::Accent,
    Token::AccentInk,
    Token::Danger,
    Token::Warning,
    Token::Success,
    Token::Clear,
];

impl Component for AllTokensScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.column(Flex::column(), |ui| {
            for (i, &tok) in INK_TOKENS.iter().enumerate() {
                ui.key(i as u64).add(Label::text("Token", self.0).ink(tok));
            }
        });
    }
}

#[derive(PartialEq)]
struct PlantedLiteralGlyph(StyleId);

struct PlantedLiteralGlyphBody;

impl Body for PlantedLiteralGlyphBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut kui_core::phase::MeasureCx<'_>) -> Size {
        let style = rd.widget::<PlantedLiteralGlyph>().0;
        cx.text("Bad", style).size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let style = rd.widget::<PlantedLiteralGlyph>().0;
        cx.text_str(
            [0.0, 0.0],
            "Bad",
            style,
            Align2::LEFT_TOP,
            Paint::Literal(Color::RED),
        );
    }
}

impl Widget for PlantedLiteralGlyph {
    type Body = PlantedLiteralGlyphBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(9)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> PlantedLiteralGlyphBody {
        PlantedLiteralGlyphBody
    }
}

#[derive(PartialEq)]
struct PlantedScreen(StyleId);

impl Component for PlantedScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(PlantedLiteralGlyph(self.0));
    }
}

#[test]
fn no_literal_colours_in_label_glyph_records_plus_planted_control() {
    let (cfg, styles) = text_config(false);
    let mut phases = Phases::new(cfg, || {}, Root::new(AllTokensScreen(styles.single)));
    phases.set_viewport(300, 400, 1.0);
    install_theme::<AllTokensScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    let replay = replay_delta(&phases);
    let checked = assert_no_literal_records(&replay);
    assert_eq!(
        checked,
        9 * 5,
        "9 visible tokens x 5 glyphs each (Token::Clear = 0)"
    );

    // Positive control: a planted literal GlyphRec MUST fail the same gate.
    let (cfg2, styles2) = text_config(false);
    let mut bad = Phases::new(cfg2, || {}, Root::new(PlantedScreen(styles2.single)));
    bad.set_viewport(200, 100, 1.0);
    install_theme::<PlantedScreen>(&mut bad);
    step_frame(&mut bad, &mut delta, true);
    let bad_replay = replay_delta(&bad);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_no_literal_records(&bad_replay);
    }));
    assert!(caught.is_err(), "planted literal GlyphRec must be caught");
}

kui_core::state! {
    struct OracleState {
        prop_text: Local<Text>,
        shared_text: Local<ByPtr<Arc<str>>>,
        prop_ink: Local<Token>,
        clear_ink: Local<Token>,
        align: Local<Align2>,
        cell_text: Local<InlineText<32>>,
        price: Local<f64>,
        price_memo: Memo<InlineText<32>>,
    }
}

fn fmt_oracle_price(rd: &Rd<'_, lane::Memo>, st: StateId<OracleState>) -> InlineText<32> {
    let p = *rd.local(&rd.state(st).price);
    InlineText::format_truncating(format_args!("{p:.2}"))
}

#[derive(PartialEq)]
struct OracleScreen {
    st: Option<StateId<OracleState>>,
    styles: Styles,
}

impl Component for OracleScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = rd.state(st);
        let prop_text = rd.local(&m.prop_text).share();
        let shared = rd.local(&m.shared_text).share();
        let prop_ink = *rd.local(&m.prop_ink);
        let clear_ink = *rd.local(&m.clear_ink);
        let align = *rd.local(&m.align);
        let price_memo = m.price_memo;
        ui.column(Flex::column().gap(6.0), |ui| {
            ui.sized(SizedBox::fixed(Size::new(220.0, 36.0)), |ui| {
                ui.add(
                    Label::text(prop_text, self.styles.body)
                        .ink(prop_ink)
                        .align(align),
                );
            });
            ui.add(Label::text(shared, self.styles.single).ink(clear_ink));
            ui.add(Label::of(OracleState::cell_text(st), self.styles.numeric));
            ui.add(Label::memo(price_memo, self.styles.numeric));
        });
    }
}

struct OracleSnap {
    prop_text: Text,
    shared_text: ByPtr<Arc<str>>,
    prop_ink: Token,
    clear_ink: Token,
    align: Align2,
    cell_text: InlineText<32>,
    price: f64,
    scheme_slate: bool,
    palette_teal: bool,
    feel_alt: bool,
    scale: f32,
}

impl OracleSnap {
    fn apply_theme(
        &self,
        lease: &mut Lease<'_>,
        themes: Themes,
        slate: SchemeId,
        teal: PaletteId,
        alt: FeelId,
    ) {
        themes.set_scheme(
            lease,
            if self.scheme_slate {
                slate
            } else {
                SchemeId::INSTALLED
            },
        );
        themes.set_palette(
            lease,
            if self.palette_teal {
                teal
            } else {
                PaletteId::INSTALLED
            },
        );
        themes.set_feel(
            lease,
            if self.feel_alt {
                alt
            } else {
                FeelId::INSTALLED
            },
        );
    }
}

type SemanticGlyph = ([f32; 2], GlyphKey, Paint32, u32);
type SemanticReplay = (
    Vec<(u64, u8, u32, Vec<([f32; 4], Vec<SemanticGlyph>)>)>,
    Vec<(u32, RowLocal)>,
    Vec<(u32, Vec<PaletteEntry>)>,
);

fn semantic_replay(phases: &Phases) -> SemanticReplay {
    let delta = replay_delta(phases);
    let mut tracker = SlotTracker::default();
    tracker.apply(&delta);
    let mut segs: Vec<_> = delta.segments().iter().collect();
    segs.sort_by_key(|s| (s.layer as u8, s.order_key));
    let segments = segs
        .into_iter()
        .map(|s| {
            let runs = delta
                .runs_of(s)
                .iter()
                .map(|r| {
                    let gs = delta
                        .run_records::<GlyphRec>(r)
                        .unwrap_or(&[])
                        .iter()
                        .map(|g| {
                            (
                                g.origin,
                                tracker.resolve(g.slot).expect("slot resolves"),
                                g.color(),
                                g.flags(),
                            )
                        })
                        .collect();
                    (r.bounds, gs)
                })
                .collect();
            (s.order_key, s.layer as u8, s.root_row.get(), runs)
        })
        .collect();
    let rows = delta.rows().iter().map(|w| (w.id.index(), w.row)).collect();
    let palette = delta
        .palette_writes()
        .iter()
        .map(|w| (w.first, delta.palette_entries(w).to_vec()))
        .collect();
    (segments, rows, palette)
}

fn build_oracle_window(
    snap: &OracleSnap,
) -> (
    Phases,
    StateId<OracleState>,
    Themes,
    SchemeId,
    PaletteId,
    FeelId,
) {
    let (cfg, styles) = text_config(true);
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(
        (320.0 * snap.scale) as u32,
        (240.0 * snap.scale) as u32,
        snap.scale,
    );
    let (st, themes, slate, teal, alt) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        snap.apply_theme(&mut lease, themes, slate, teal, alt);
        let st = lease.insert_state(|cx| OracleState {
            prop_text: cx.local(snap.prop_text.share()),
            shared_text: cx.local(snap.shared_text.share()),
            prop_ink: cx.local(snap.prop_ink),
            clear_ink: cx.local(snap.clear_ink),
            align: cx.local(snap.align),
            cell_text: cx.local(snap.cell_text),
            price: cx.local(snap.price),
            price_memo: cx.memo(fmt_oracle_price),
        });
        (st, themes, slate, teal, alt)
    };
    let mut phases = unrooted.root(themes.root(OracleScreen {
        st: Some(st),
        styles,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    (phases, st, themes, slate, teal, alt)
}

#[test]
fn incremental_equals_fresh_oracle_across_label_edits_and_switches() {
    let mut snap = OracleSnap {
        prop_text: Text::from("Hi"),
        shared_text: ByPtr::new(Arc::<str>::from("AAPL")),
        prop_ink: Token::Text,
        clear_ink: Token::Clear,
        align: Align2::LEFT_TOP,
        cell_text: InlineText::from_str_truncating("100.12"),
        price: 50.251,
        scheme_slate: false,
        palette_teal: false,
        feel_alt: false,
        scale: 2.0,
    };
    let (mut inc, st, themes, slate, teal, alt) = build_oracle_window(&snap);
    let mut delta = FrameDelta::with_capacity(CAP);

    type OracleEdit = (&'static str, Box<dyn Fn(&mut OracleSnap)>);
    let edits: Vec<OracleEdit> = vec![
        (
            "cell tick",
            Box::new(|s| s.cell_text = InlineText::from_str_truncating("100.13")),
        ),
        ("memo sub-precision", Box::new(|s| s.price = 50.254)),
        ("memo visible", Box::new(|s| s.price = 50.261)),
        (
            "rebind longer text",
            Box::new(|s| s.prop_text = Text::from("Longer label text after rebind")),
        ),
        ("ink Text->Accent", Box::new(|s| s.prop_ink = Token::Accent)),
        ("ink Clear->Muted", Box::new(|s| s.clear_ink = Token::Muted)),
        (
            "align LEFT_TOP->CENTER_CENTER",
            Box::new(|s| s.align = Align2::CENTER_CENTER),
        ),
        ("scheme switch", Box::new(|s| s.scheme_slate = true)),
        ("palette switch", Box::new(|s| s.palette_teal = true)),
        ("feel switch", Box::new(|s| s.feel_alt = true)),
        ("scale 2->1", Box::new(|s| s.scale = 1.0)),
        ("scale 1->2", Box::new(|s| s.scale = 2.0)),
    ];

    for (label, mutate) in edits {
        mutate(&mut snap);
        inc.set_viewport(
            (320.0 * snap.scale) as u32,
            (240.0 * snap.scale) as u32,
            snap.scale,
        );
        {
            let mut lease = inc.lease();
            snap.apply_theme(&mut lease, themes, slate, teal, alt);
            lease.update(st, |m, marks| {
                m.prop_text.set(marks, snap.prop_text.share());
                m.shared_text.set(marks, snap.shared_text.share());
                m.prop_ink.set(marks, snap.prop_ink);
                m.clear_ink.set(marks, snap.clear_ink);
                m.align.set(marks, snap.align);
                m.cell_text.set(marks, snap.cell_text);
                m.price.set(marks, snap.price);
            });
        }
        step_frame(&mut inc, &mut delta, false);
        assert_eq!(inc.recheck_paint(), [], "recheck at {label}");
        let stats = inc.paint_stats();
        assert_eq!(stats.over_reserve, 0, "over_reserve at {label}");
        assert_eq!(stats.chunk_moves, 0, "chunk_moves at {label}");

        let (fresh, ..) = build_oracle_window(&snap);
        assert_eq!(
            semantic_replay(&inc),
            semantic_replay(&fresh),
            "incremental != fresh at step '{label}'"
        );
    }
}

/// `N1` widget regression (`FIX-REVIEW.md:59-62`): a static `Label::text` in a
/// single-line numeric style measured at `1x` before its `NumericFace` lands
/// must re-measure and repaint once the table lands (even when only a Paint
/// mark triggers the next frame) so its rect, baseline, and glyph replay match
/// a fresh post-landing window bit-for-bit.
#[test]
fn static_numeric_label_at_1x_matches_fresh_after_table_lands() {
    let lib = Arc::new(kui_text::testing::plex_sans());
    let numeric_ts = TextStyle::default().font_size(13.0).numeric().single_line();
    let cfg = Config {
        nodes: 64,
        rows: 32,
        ..Config::default()
    }
    .with_text(TextConfig::new(Arc::clone(&lib), DeclaredStyles::new()));

    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 120, 1.0);
    let (themes, num_style) = {
        let mut lease = unrooted.lease();
        let num_style = lease.text_mut().unwrap().style(&numeric_ts);
        let themes = THEME.install(&mut lease);
        (themes, num_style)
    };
    #[derive(PartialEq)]
    struct StaticNumericScreen(StyleId);
    impl Component for StaticNumericScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Label::text("1,234,567.89", self.0));
        }
    }
    let mut inc = unrooted.root(themes.root(StaticNumericScreen(num_style)));
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut inc, &mut delta, true);
    let inc_label = nodes_of::<LabelBody<Text>>(&inc)[0];
    let rect_before = inc.rect(inc_label).expect("measured before landing");
    assert!(inc.text().unwrap().numeric(num_style).is_none());

    // Prove the numeric face on the shared library without draining `inc` yet.
    inc.text_mut()
        .unwrap()
        .prewarm(&[kui_text::FontSpec::of(&numeric_ts)]);
    {
        let mut probe = kui_text::TextEngine::new(&lib);
        let id = probe.style(&numeric_ts);
        probe.prewarm(&[kui_text::FontSpec::of(&numeric_ts)]);
        kui_text::testing::wait_for_numeric_worker(
            &lib,
            || {
                probe.drain_numeric();
                probe.numeric(id).map(|_| ())
            },
            "numeric proof did not finish",
        );
    }
    assert!(inc.text().unwrap().numeric(num_style).is_none());

    // Paint-only mark after landing: `WindowText::begin_frame` drains the
    // table and wakes Measure + Paint on the waiting label.
    inc.lease()
        .dirty(inc_label, kui_core::node::LaneBits::from_bits(1 << PAINT));
    let (v, shown) = step_frame(&mut inc, &mut delta, false);
    assert!(shown);
    assert!(
        v.lane(MEASURE) >= 1,
        "waiting label must re-measure on landing"
    );
    let rect_after = inc.rect(inc_label).expect("measured after landing");
    assert_ne!(
        rect_after[2], rect_before[2],
        "1x numeric label width must update from shaper ({}) to snapped NumericFace ({})",
        rect_before[2], rect_after[2]
    );
    assert_eq!(inc.recheck_paint(), []);

    // Fresh window with the table already landed must match bit-for-bit.
    let mut fresh_styles = DeclaredStyles::new();
    let fresh_num = fresh_styles.declare(&numeric_ts);
    let fresh_cfg = Config {
        nodes: 64,
        rows: 32,
        ..Config::default()
    }
    .with_text(TextConfig::new(lib, fresh_styles));
    let mut fresh_unrooted = Phases::unrooted(fresh_cfg, || {}, |_| {});
    fresh_unrooted.set_viewport(400, 120, 1.0);
    let fresh_themes = {
        let mut lease = fresh_unrooted.lease();
        THEME.install(&mut lease)
    };
    let mut fresh = fresh_unrooted.root(fresh_themes.root(StaticNumericScreen(fresh_num)));
    step_frame(&mut fresh, &mut delta, true);
    let fresh_label = nodes_of::<LabelBody<Text>>(&fresh)[0];

    assert_eq!(inc.rect(inc_label), fresh.rect(fresh_label));
    assert_eq!(semantic_replay(&inc), semantic_replay(&fresh));
}

/// `N3` widget regression: `Button` and `Toggle` with a `.numeric().single_line()`
/// style automatically take core's zero-shape `NumericFace` fast path when the
/// label fits (emitting real glyphs, not vacuous empty runs), and fall back to
/// ellipsis shaping (`+1` shape each) when constrained narrow.
#[test]
fn button_and_toggle_with_numeric_style_take_zero_shape_numeric_path() {
    use kui_widgets::{ButtonBody, Toggle, ToggleBody};

    let (cfg, styles) = text_config(false);
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 200, 2.0);
    let themes = {
        let mut lease = unrooted.lease();
        THEME.install(&mut lease)
    };
    #[derive(PartialEq)]
    struct NumericControlsScreen(StyleId);
    impl Component for NumericControlsScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.column(Flex::column().gap(6.0), |ui| {
                ui.add(Button::labeled("123,456.78", self.0, ()));
                ui.add(Toggle::labeled(true, "987,654.32", self.0, ()));
            });
        }
    }
    let mut phases = unrooted.root(themes.root(NumericControlsScreen(styles.numeric)));
    wait_for_numeric(&mut phases, styles.numeric);

    let shapes_before = phases.text().unwrap().shape_invocations();
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    assert_eq!(
        phases.text().unwrap().shape_invocations(),
        shapes_before,
        "Button and Toggle with fitting numeric labels must invoke 0 shapes"
    );
    let btn_node = nodes_of::<ButtonBody<()>>(&phases)[0];
    let tog_node = nodes_of::<ToggleBody<()>>(&phases)[0];
    let (_, btn_glyphs) = segment_glyphs(&delta, btn_node).expect("button drew glyphs");
    let (_, tog_glyphs) = segment_glyphs(&delta, tog_node).expect("toggle drew glyphs");
    assert_eq!(
        btn_glyphs.len(),
        10,
        "wide numeric Button drew all 10 glyphs"
    );
    assert_eq!(
        tog_glyphs.len(),
        10,
        "wide numeric Toggle drew all 10 glyphs"
    );
    assert_eq!(phases.recheck_paint(), []);

    // Narrow boxes force ellipsis fallback through the general shaper (+1 shape
    // each: Measure and Paint share one cached shape via text_within/text_str_within).
    let (narrow_cfg, narrow_styles) = text_config(false);
    let mut narrow_unrooted = Phases::unrooted(narrow_cfg, || {}, |_| {});
    narrow_unrooted.set_viewport(200, 200, 2.0);
    let narrow_themes = {
        let mut lease = narrow_unrooted.lease();
        THEME.install(&mut lease)
    };
    #[derive(PartialEq)]
    struct NarrowNumericControlsScreen(StyleId);
    impl Component for NarrowNumericControlsScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            let narrow = SizedBox::fixed(Size::new(56.0, 32.0));
            ui.column(Flex::column().gap(6.0), |ui| {
                ui.sized(narrow, |ui| {
                    ui.add(Button::labeled("123,456.78", self.0, ()));
                });
                ui.sized(narrow, |ui| {
                    ui.add(Toggle::labeled(true, "987,654.32", self.0, ()));
                });
            });
        }
    }
    let mut narrow = narrow_unrooted
        .root(narrow_themes.root(NarrowNumericControlsScreen(narrow_styles.numeric)));
    wait_for_numeric(&mut narrow, narrow_styles.numeric);
    let narrow_before = narrow.text().unwrap().shape_invocations();
    step_frame(&mut narrow, &mut delta, true);
    assert_eq!(
        narrow.text().unwrap().shape_invocations(),
        narrow_before + 2,
        "narrow numeric Button and Toggle must fall back to 1 shared shape each"
    );
    let narrow_btn = nodes_of::<ButtonBody<()>>(&narrow)[0];
    let narrow_tog = nodes_of::<ToggleBody<()>>(&narrow)[0];
    let (_, narrow_btn_glyphs) = segment_glyphs(&delta, narrow_btn).expect("narrow button glyphs");
    let (_, narrow_toggle_glyphs) =
        segment_glyphs(&delta, narrow_tog).expect("narrow toggle glyphs");
    assert!(
        !narrow_btn_glyphs.is_empty() && narrow_btn_glyphs.len() < 10,
        "button ellipsized: {}",
        narrow_btn_glyphs.len()
    );
    assert!(
        !narrow_toggle_glyphs.is_empty() && narrow_toggle_glyphs.len() < 10,
        "toggle ellipsized: {}",
        narrow_toggle_glyphs.len()
    );
    assert_eq!(narrow.recheck_paint(), []);
}

/// `W-R6` widget landing parity: `Button` and `Toggle` with a declared numeric
/// style at `1x` wake when the background proof lands, re-measure to 1x snapped
/// digit pitch, and match a fresh post-landing window bit-for-bit.
#[test]
fn button_and_toggle_numeric_at_1x_match_fresh_after_table_lands() {
    use kui_widgets::{ButtonBody, Toggle, ToggleBody};
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;

    let lib = Arc::new(kui_text::testing::plex_sans());
    let barrier = Arc::new(Barrier::new(2));
    kui_text::testing::hold_numeric_proof(&lib, Some(Arc::clone(&barrier)));

    let numeric_ts = TextStyle::default().font_size(13.0).numeric().single_line();
    let mut declared = DeclaredStyles::new();
    let num_style = declared.declare(&numeric_ts);
    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_cb = {
        let wakes = Arc::clone(&wakes);
        move || {
            wakes.fetch_add(1, Ordering::Release);
        }
    };
    let cfg = Config {
        nodes: 64,
        rows: 32,
        ..Config::default()
    }
    .with_text(TextConfig::new(Arc::clone(&lib), declared.clone()));
    let mut unrooted = Phases::unrooted(cfg, wake_cb, |_| {});
    unrooted.set_viewport(400, 200, 1.0);
    let themes = {
        let mut lease = unrooted.lease();
        THEME.install(&mut lease)
    };
    #[derive(PartialEq)]
    struct LandingControlsScreen(StyleId);
    impl Component for LandingControlsScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.column(Flex::column().gap(6.0), |ui| {
                ui.add(Button::labeled("1,234,567.89", self.0, ()));
                ui.add(Toggle::labeled(true, "9,876,543.21", self.0, ()));
            });
        }
    }
    let mut inc = unrooted.root(themes.root(LandingControlsScreen(num_style)));
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut inc, &mut delta, true);
    let btn = nodes_of::<ButtonBody<()>>(&inc)[0];
    let tog = nodes_of::<ToggleBody<()>>(&inc)[0];
    let btn_before = inc.rect(btn).unwrap();
    let tog_before = inc.rect(tog).unwrap();
    assert_eq!(inc.numeric_waiter_count(), 2);
    assert!(!inc.wants_frame());

    // Release worker; window wake fires and wants_frame() flips without manual drain.
    wakes.store(0, Ordering::SeqCst);
    barrier.wait();
    kui_text::testing::hold_numeric_proof(&lib, None);
    kui_text::testing::wait_for_numeric_worker(
        &lib,
        || (wakes.load(Ordering::Acquire) > 0).then_some(()),
        "window wake did not fire after numeric table publish",
    );
    assert!(
        inc.wants_frame(),
        "landed proof must wake idle Button/Toggle window"
    );

    let (v, shown) = step_frame(&mut inc, &mut delta, false);
    assert!(shown);
    assert!(v.lane(MEASURE) >= 2);
    assert_ne!(inc.rect(btn).unwrap()[2], btn_before[2]);
    assert_ne!(inc.rect(tog).unwrap()[2], tog_before[2]);
    assert_eq!(inc.numeric_waiter_count(), 0);
    assert!(!inc.wants_frame());
    assert_eq!(inc.recheck_paint(), []);

    let fresh_cfg = Config {
        nodes: 64,
        rows: 32,
        ..Config::default()
    }
    .with_text(TextConfig::new(lib, declared));
    let mut fresh_unrooted = Phases::unrooted(fresh_cfg, || {}, |_| {});
    fresh_unrooted.set_viewport(400, 200, 1.0);
    let fresh_themes = {
        let mut lease = fresh_unrooted.lease();
        THEME.install(&mut lease)
    };
    let mut fresh = fresh_unrooted.root(fresh_themes.root(LandingControlsScreen(num_style)));
    step_frame(&mut fresh, &mut delta, true);
    assert_eq!(semantic_replay(&inc), semantic_replay(&fresh));
}

/// `Label::of`'s props hold the cell's lens, whose write `fn` a label does
/// not use: 8 bytes more than the handle and one read `fn` they held before
/// lenses, in debug and release alike.
#[test]
fn a_cell_label_is_one_fn_larger_than_before_lenses() {
    type Cell = Local<InlineText<32>>;
    type Before = Label<(
        StateId<NumericNarrowState>,
        fn(&NumericNarrowState) -> &Cell,
    )>;
    assert_eq!(
        size_of::<Label<Lens<NumericNarrowState, Cell>>>(),
        size_of::<Before>() + 8
    );
}
