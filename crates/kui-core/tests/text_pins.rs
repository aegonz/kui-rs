//! Pinned texts (`MeasureCx::pin_set`, F-779): a node pins the shapes it
//! draws ahead, once a shape, skips pinning while its set is current,
//! releases its previous set after pinning a new one (at once, when a pin
//! of the new one is refused), pins nothing in a dry run, and releases its
//! pins when unmounted; refused pins and unfinished sets make the next
//! Measure pin again; pin calls leave the node's inline handles alone, in
//! a dry run too; a pinned word measures as `text_within` does; a numeric
//! table's landing pins again, and its figures pin nothing.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use kui_core::cells::Local;
use kui_core::layout::{Constraints, Size};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Body, Config, MEASURE, MeasureCx, PAINT, PaintCx, Phases, PlaceCx, Rd, StateId, TextConfig,
    TextSize, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, Paint};
use kui_text::{
    DeclaredStyles, FontLibrary, FontSpec, StyleId, SystemFonts, TextEngine, TextOverflow,
    TextShaping, TextStyle,
};
use kui_types::Align2;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const PLEX: &[u8] = include_bytes!("../../kui-text/fonts/IBMPlexSans-Regular.ttf");

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| {
        Arc::new(
            FontLibrary::builder()
                .system_fonts(SystemFonts::None)
                .font_data(PLEX)
                .default_family("IBM Plex Sans")
                .build(),
        )
    }))
}

/// A window at scale 1 with one single-line style declared.
fn window() -> (Phases, StyleId) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(
        &TextStyle::default()
            .font_family("IBM Plex Sans")
            .font_size(13.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible),
    );
    let cfg = Config {
        nodes: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    let mut phases = Phases::new(cfg, || {}, ());
    phases.set_viewport(400, 300, 1.0);
    (phases, style)
}

/// A node that pins `words` at each of `widths` under `sig`, measuring
/// `before` and `after` with `MeasureCx::text` around the set.
struct Pinner {
    words: Vec<String>,
    widths: Vec<f32>,
    sig: u64,
    style: StyleId,
    before: Option<&'static str>,
    after: Option<&'static str>,
    /// Drop the set unfinished after its first word.
    drop_early: bool,
}

impl Pinner {
    fn new(words: &[&str], widths: &[f32], sig: u64, style: StyleId) -> Self {
        Self {
            words: words.iter().map(|word| (*word).to_owned()).collect(),
            widths: widths.to_vec(),
            sig,
            style,
            before: None,
            after: None,
            drop_early: false,
        }
    }
}

impl Body for Pinner {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(text) = self.before {
            cx.text(text, self.style);
        }
        if let Some(mut set) = cx.pin_set(self.sig) {
            for &width in &self.widths {
                for word in &self.words {
                    set.text_within(word, self.style, width);
                    if self.drop_early {
                        return Size::new(100.0, 20.0);
                    }
                }
            }
            let _ = set.finish();
        }
        if let Some(text) = self.after {
            cx.text(text, self.style);
        }
        Size::new(100.0, 20.0)
    }
}

fn mount(phases: &mut Phases, body: impl Body) -> NodeId {
    let root = phases.root();
    phases
        .lease()
        .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), body)
        .expect("a mount")
}

fn frame(phases: &mut Phases) {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
}

fn remeasure(phases: &mut Phases, node: NodeId, edit: impl FnOnce(&mut Pinner)) {
    let mut lease = phases.lease();
    edit(lease.body_mut::<Pinner>(node).expect("a pinner"));
    lease.dirty(node, LaneBits::from_bits(1 << MEASURE));
}

fn pinned(phases: &Phases) -> (usize, u64) {
    let engine = phases.text().expect("an engine");
    (engine.pinned(), engine.pins_refused())
}

fn probes(phases: &Phases) -> u64 {
    phases.text().expect("an engine").table_probes()
}

/// Three words at four widths are three shapes (a word that fits is held
/// once, under no width): three pins. Measured again under the same
/// signature, the set is current: no lookup at all.
#[test]
fn a_pin_set_pins_each_shape_once_and_skips_when_current() {
    let (mut phases, style) = window();
    let node = mount(
        &mut phases,
        Pinner::new(
            &["alpha", "beta", "—"],
            &[80.0, 90.0, 120.0, 200.0],
            1,
            style,
        ),
    );
    frame(&mut phases);
    assert_eq!(phases.node_pins(node), 3);
    assert_eq!(pinned(&phases), (3, 0));
    let before = probes(&phases);
    remeasure(&mut phases, node, |_| ());
    frame(&mut phases);
    assert_eq!(probes(&phases), before, "current: nothing looked up");
    assert_eq!(phases.node_pins(node), 3);
}

/// A scale change makes the set stale (its shapes are keyed by scale):
/// the next Measure pins the words at the new scale and releases the old
/// shapes.
#[test]
fn a_scale_change_pins_again() {
    let (mut phases, style) = window();
    let node = mount(
        &mut phases,
        Pinner::new(&["one", "two"], &[200.0], 1, style),
    );
    frame(&mut phases);
    let shapes = phases.text().expect("an engine").shape_invocations();
    phases.set_viewport(400, 300, 2.0);
    remeasure(&mut phases, node, |_| ());
    frame(&mut phases);
    assert!(
        phases.text().expect("an engine").shape_invocations() >= shapes + 2,
        "the words shaped at scale 2"
    );
    assert_eq!(phases.node_pins(node), 2);
    assert_eq!(pinned(&phases), (2, 0), "the scale-1 shapes released");
}

/// A new signature pins the new set, then releases the old one: words in
/// both stay pinned, a dropped word is released.
#[test]
fn a_new_signature_pins_the_new_set_then_releases_the_old() {
    let (mut phases, style) = window();
    let node = mount(
        &mut phases,
        Pinner::new(&["one", "two"], &[200.0], 1, style),
    );
    frame(&mut phases);
    assert_eq!(pinned(&phases), (2, 0));
    remeasure(&mut phases, node, |pinner| {
        pinner.words = vec!["two".to_owned(), "three".to_owned(), "four".to_owned()];
        pinner.sig = 2;
    });
    frame(&mut phases);
    assert_eq!(phases.node_pins(node), 3);
    assert_eq!(
        pinned(&phases),
        (3, 0),
        "\"one\" released, \"two\" kept once"
    );
}

/// Two nodes pinning one word hold one slot; one unmounting leaves it
/// pinned; the other unmounting releases it.
#[test]
fn unmount_releases_a_node_s_pins() {
    let (mut phases, style) = window();
    let a = mount(
        &mut phases,
        Pinner::new(&["shared", "mine"], &[200.0], 1, style),
    );
    let b = mount(&mut phases, Pinner::new(&["shared"], &[200.0], 1, style));
    frame(&mut phases);
    assert_eq!((phases.node_pins(a), phases.node_pins(b)), (2, 1));
    assert_eq!(pinned(&phases), (2, 0));
    phases.lease().unmount(a).expect("an unmount");
    frame(&mut phases);
    assert_eq!(pinned(&phases), (1, 0), "\"shared\" still held by b");
    phases.lease().unmount(b).expect("an unmount");
    frame(&mut phases);
    assert_eq!(pinned(&phases), (0, 0));
}

/// Pin calls take no text-call ordinal: the node's two inline handles go
/// to its two `MeasureCx::text` calls around the set, as they go in a
/// node that pins nothing.
#[test]
fn pins_leave_the_node_s_inline_handles_alone() {
    let (mut phases, style) = window();
    let around = |words: &[&str]| {
        let mut pinner = Pinner::new(words, &[200.0], 1, style);
        pinner.before = Some("first");
        pinner.after = Some("second");
        pinner
    };
    let node = mount(&mut phases, around(&["w1", "w2", "w3"]));
    let plain = mount(&mut phases, around(&[]));
    frame(&mut phases);
    let handles = phases.node_shape_handles(node);
    assert!(handles.iter().all(Option::is_some), "{handles:?}");
    assert_eq!(
        handles,
        phases.node_shape_handles(plain),
        "`first` and `second`, the same shapes"
    );
    assert_eq!(phases.node_pins(node), 3);
}

/// Empty text draws no shape: it pins nothing and counts as held, so the
/// set is stored and the next Measure skips.
#[test]
fn empty_text_pins_nothing_and_holds() {
    let (mut phases, style) = window();
    let node = mount(&mut phases, Pinner::new(&["", "x"], &[200.0], 1, style));
    frame(&mut phases);
    assert_eq!(phases.node_pins(node), 1);
    let before = probes(&phases);
    remeasure(&mut phases, node, |_| ());
    frame(&mut phases);
    assert_eq!(probes(&phases), before, "current");
}

/// Past the cap (a sixteenth of the engine's 10,000 slots) a pin is
/// refused and not recorded; the set is not stored, so the next Measure
/// pins again, and the held count does not grow.
#[test]
fn a_refused_pin_is_not_recorded_and_the_next_measure_pins_again() {
    let (mut phases, style) = window();
    let words: Vec<String> = (0..700).map(|at| format!("w{at}")).collect();
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    let node = mount(&mut phases, Pinner::new(&refs, &[200.0], 1, style));
    frame(&mut phases);
    assert_eq!(pinned(&phases), (625, 75));
    assert_eq!(phases.node_pins(node), 625);
    let before = probes(&phases);
    remeasure(&mut phases, node, |_| ());
    frame(&mut phases);
    assert!(probes(&phases) > before, "not current: pinned again");
    assert_eq!(phases.node_pins(node), 625);
    assert_eq!(pinned(&phases).0, 625);
}

kui_core::state! {
    struct AskState {
        narrow: Local<bool>,
    }
}

/// A parent that dry-queries its child narrow before committing it wide.
struct Asker {
    st: StateId<AskState>,
}

impl Body for Asker {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let child = cx.first_child().expect("a child");
        if *rd.local(&rd.state(self.st).narrow) {
            let _ = cx.size_of(child, Constraints::loose(Size::new(60.0, 40.0)));
        }
        cx.measure(child, Constraints::loose(Size::new(300.0, 40.0)))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 0.0, 0.0);
        }
    }
}

/// A child whose signature is its maximum width: a dry query at another
/// width measures its words but pins, releases and stores nothing, so the
/// commit run after it finds its set current.
struct WidthPinner {
    style: StyleId,
}

/// The sets [`WidthPinner`] opened at a width under 100 (the dry query's).
static NARROW_SETS: AtomicU32 = AtomicU32::new(0);

impl Body for WidthPinner {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let width = cx.constraints().max.width;
        if let Some(mut set) = cx.pin_set(u64::from(width.to_bits())) {
            if width < 100.0 {
                NARROW_SETS.fetch_add(1, Ordering::Relaxed);
            }
            set.text_within("a long word", self.style, width);
            set.text_within("short", self.style, width);
            assert!(set.finish(), "two pins always hold");
        }
        Size::new(width.min(100.0), 20.0)
    }
}

#[test]
fn a_dry_run_pins_nothing_and_keeps_the_held_set() {
    let (mut phases, style) = window();
    let (st, child) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let st = lease.insert_state(|cx| AskState {
            narrow: cx.local(false),
        });
        let parent = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(1)),
                Asker { st },
            )
            .expect("a mount");
        let child = lease
            .mount(
                Some(parent),
                At::End,
                MountSpec::new(NodeKind::new(2)),
                WidthPinner { style },
            )
            .expect("a mount");
        (st, child)
    };
    frame(&mut phases);
    assert_eq!(phases.node_pins(child), 2);
    let held = pinned(&phases);
    let narrow = NARROW_SETS.load(Ordering::Relaxed);
    phases.lease().update(st, |s, m| s.narrow.set(m, true));
    frame(&mut phases);
    assert!(
        NARROW_SETS.load(Ordering::Relaxed) > narrow,
        "anchor: the narrow dry query opened a set"
    );
    assert_eq!(phases.node_pins(child), 2, "the dry run pinned nothing");
    assert_eq!(pinned(&phases), held, "and released nothing");
    let before = probes(&phases);
    phases
        .lease()
        .dirty(child, LaneBits::from_bits(1 << MEASURE));
    phases.lease().update(st, |s, m| s.narrow.set(m, false));
    frame(&mut phases);
    assert_eq!(probes(&phases), before, "the wide set is still current");
}

/// A node that draws `words` side by side.
struct Drawer {
    words: Vec<String>,
    style: StyleId,
}

impl Body for Drawer {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(300.0, 20.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for (at, word) in self.words.iter().enumerate() {
            cx.text_str(
                [at as f32 * 60.0, 0.0],
                word,
                self.style,
                Align2::LEFT_TOP,
                Paint::slot(1),
            );
        }
    }
}

/// A node whose Measure shapes `count` texts new each `round`.
struct Churn {
    round: u32,
    count: u32,
    style: StyleId,
}

impl Body for Churn {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        for at in 0..self.count {
            cx.text(&format!("c{}-{at}", self.round), self.style);
        }
        Size::new(10.0, 10.0)
    }
}

/// Words pinned in Measure and drawn by another node in its Paint, then
/// off screen while 24,000 other texts go through the 10,000-shape cache:
/// the frame that draws them again shapes nothing and allocates nothing.
/// The same window with the words unpinned shapes them again (control).
#[test]
fn pinned_words_drawn_after_the_cache_churned_shape_nothing() {
    let words = ["Name", "Size", "Date", "—"];
    for pin in [true, false] {
        let (mut phases, style) = window();
        let mut pinner = Pinner::new(&words, &[200.0], 1, style);
        if !pin {
            pinner.words.clear();
        }
        let _pinner = mount(&mut phases, pinner);
        let drawer = {
            let root = phases.root();
            let spec = MountSpec::new(NodeKind::new(3)).segment(SegmentSpec {
                overlay: false,
                root: false,
            });
            let body = Drawer {
                words: words.iter().map(|word| (*word).to_owned()).collect(),
                style,
            };
            phases
                .lease()
                .mount(Some(root), At::End, spec, body)
                .expect("a mount")
        };
        let churn = mount(
            &mut phases,
            Churn {
                round: 0,
                count: 600,
                style,
            },
        );
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame(true, &mut delta);
        for round in 1..=40 {
            {
                let mut lease = phases.lease();
                lease.body_mut::<Churn>(churn).expect("churn").round = round;
                lease.dirty(churn, LaneBits::from_bits(1 << MEASURE));
            }
            delta.reset();
            phases.frame(false, &mut delta);
        }
        let engine = phases.text().expect("an engine");
        assert!(engine.evictions() > 10_000, "anchor: the cache churned");
        let shaped_before = engine.shape_invocations();
        phases
            .lease()
            .dirty(drawer, LaneBits::from_bits(1 << PAINT));
        delta.reset();
        let before = Snapshot::now();
        phases.frame(false, &mut delta);
        let allocs = Snapshot::now().since(before).allocs();
        let shaped = phases.text().expect("an engine").shape_invocations() - shaped_before;
        if pin {
            assert_eq!(
                (shaped, allocs),
                (0, 0),
                "pinned: nothing shaped or allocated"
            );
        } else {
            assert_eq!(
                shaped,
                words.len() as u64,
                "control: every word shaped again"
            );
            assert!(allocs > 0, "control: allocated");
        }
    }
}

/// A set that replaces a large one under a new scale (every shape keyed
/// anew, no slot shared) fits as long as one set does: at its first
/// refused pin the old set is released and the pin tried again.
#[test]
fn a_scale_change_of_a_large_set_pins_every_shape() {
    let (mut phases, style) = window();
    let words: Vec<String> = (0..400).map(|at| format!("w{at}")).collect();
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    let node = mount(&mut phases, Pinner::new(&refs, &[200.0], 1, style));
    frame(&mut phases);
    assert_eq!((phases.node_pins(node), pinned(&phases)), (400, (400, 0)));
    phases.set_viewport(400, 300, 2.0);
    remeasure(&mut phases, node, |_| ());
    frame(&mut phases);
    let (held, refused) = pinned(&phases);
    assert!(refused >= 1, "anchor: the new set met the cap");
    assert_eq!(
        (phases.node_pins(node), held),
        (400, 400),
        "every shape of the new set pinned, none of the old"
    );
    let before = probes(&phases);
    remeasure(&mut phases, node, |_| ());
    frame(&mut phases);
    assert_eq!(probes(&phases), before, "stored: current");
}

/// A set dropped unfinished keeps what it pinned but stores no
/// signature: the next Measure under it pins again.
#[test]
fn an_unfinished_set_is_pinned_again() {
    let (mut phases, style) = window();
    let node = mount(
        &mut phases,
        Pinner::new(&["one", "two"], &[200.0], 1, style),
    );
    frame(&mut phases);
    assert_eq!(phases.node_pins(node), 2);
    remeasure(&mut phases, node, |pinner| {
        pinner.drop_early = true;
        pinner.sig = 7;
    });
    frame(&mut phases);
    assert_eq!(phases.node_pins(node), 1, "the word pinned before the drop");
    remeasure(&mut phases, node, |pinner| pinner.drop_early = false);
    frame(&mut phases);
    assert_eq!(phases.node_pins(node), 2, "not current: pinned again");
}

/// A pinned word measures as `text_within` does: a word that fits, one
/// cut by its width, a space alone (no glyph), and figures.
struct Compare {
    style: StyleId,
    widths: Vec<f32>,
    words: Vec<&'static str>,
    sizes: std::sync::Mutex<Vec<(TextSize, TextSize)>>,
}

impl Body for Compare {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut plain = Vec::new();
        for &width in &self.widths {
            for word in &self.words {
                plain.push(cx.text_within(word, self.style, width));
            }
        }
        let mut set = cx.pin_set(1).expect("a new set");
        let mut sizes = self.sizes.lock().unwrap();
        sizes.clear();
        let mut at = 0;
        for &width in &self.widths {
            for word in &self.words {
                sizes.push((plain[at], set.text_within(word, self.style, width)));
                at += 1;
            }
        }
        assert!(set.finish());
        Size::new(100.0, 20.0)
    }
}

#[test]
fn a_pinned_word_measures_as_text_within_does() {
    let (mut phases, _) = window();
    // Ellipsis: a word past its width is cut.
    let style = phases.text_mut().expect("an engine").style(
        &TextStyle::default()
            .font_family("IBM Plex Sans")
            .font_size(13.0)
            .max_lines(1),
    );
    let node = mount(
        &mut phases,
        Compare {
            style,
            widths: vec![300.0, 40.0, 8.0],
            words: vec!["fits", "a much longer phrase", " ", "1,234.56"],
            sizes: std::sync::Mutex::new(Vec::new()),
        },
    );
    frame(&mut phases);
    let compare = phases.body::<Compare>(node).expect("the body");
    let sizes = compare.sizes.lock().unwrap();
    assert_eq!(sizes.len(), 12);
    for (plain, pinned) in sizes.iter() {
        assert_eq!(plain, pinned);
    }
    assert!(
        sizes[5].0.size.width < sizes[1].0.size.width,
        "anchor: the long phrase is narrower at 40 than at 300: {:?}",
        (sizes[5].0.size, sizes[1].0.size)
    );
}

/// Wait until the library's numeric proof of `style` has landed, on a
/// probe engine (the window under test drains it at its next frame).
fn wait_until_proved(library: &Arc<FontLibrary>, style: &TextStyle) {
    let mut probe = TextEngine::new(library);
    let id = probe.style(style);
    probe.prewarm(&[FontSpec::of(style)]);
    kui_text::testing::wait_for_numeric_worker(
        library,
        || {
            probe.drain_numeric();
            probe.numeric(id).map(|_| ())
        },
        "numeric proof did not finish",
    );
}

/// Figures shaped before their numeric table lands are pinned; the
/// landing changes the set's signature, so the next Measure pins again,
/// and figures drawn from the table pin nothing.
#[test]
fn a_numeric_landing_pins_again_and_its_figures_pin_nothing() {
    let library = Arc::new(kui_text::testing::plex_sans());
    let numeric = TextStyle::default()
        .font_size(13.0)
        .max_lines(1)
        .shaping(TextShaping::Numeric);
    let mut phases = Phases::new(
        Config {
            nodes: 64,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&library), DeclaredStyles::new())),
        || {},
        (),
    );
    phases.set_viewport(400, 300, 1.0);
    let style = phases.text_mut().expect("an engine").style(&numeric);
    let node = mount(
        &mut phases,
        Pinner::new(&["1,234.56", "789"], &[200.0], 1, style),
    );
    frame(&mut phases);
    assert!(
        phases.text().unwrap().numeric(style).is_none(),
        "anchor: not landed"
    );
    assert_eq!(phases.node_pins(node), 2, "shaped, pinned");
    phases
        .text_mut()
        .unwrap()
        .prewarm(&[FontSpec::of(&numeric)]);
    wait_until_proved(&library, &numeric);
    remeasure(&mut phases, node, |_| ());
    frame(&mut phases);
    assert!(
        phases.text().unwrap().numeric(style).is_some(),
        "anchor: landed"
    );
    assert_eq!(
        (phases.node_pins(node), pinned(&phases).0),
        (0, 0),
        "drawn from the table: nothing pinned, the shaped set released"
    );
}

/// A child that pins two words at its width (when `pins`), then measures
/// a label of its own.
struct LabelPinner {
    style: StyleId,
    pins: bool,
}

impl Body for LabelPinner {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let width = cx.constraints().max.width;
        if self.pins
            && let Some(mut set) = cx.pin_set(u64::from(width.to_bits()))
        {
            set.text_within("a long word", self.style, width);
            set.text_within("short", self.style, width);
            assert!(set.finish());
        }
        cx.text("label", self.style);
        Size::new(width.min(100.0), 20.0)
    }
}

/// A child under a parent that dry-queries it narrow, then commits it.
fn asked_child(phases: &mut Phases, pins: bool, style: StyleId) -> NodeId {
    let mut lease = phases.lease();
    let root = lease.root();
    let st = lease.insert_state(|cx| AskState {
        narrow: cx.local(true),
    });
    let parent = lease
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            Asker { st },
        )
        .expect("a mount");
    lease
        .mount(
            Some(parent),
            At::End,
            MountSpec::new(NodeKind::new(2)),
            LabelPinner { style, pins },
        )
        .expect("a mount")
}

/// A dry query of a pinning node (a new signature at the query's width)
/// takes no text-call ordinal and seeds no inline handle: its handles end
/// as a plain node's.
#[test]
fn a_dry_run_leaves_the_node_s_inline_handles_alone() {
    let (mut phases, style) = window();
    let pinning = asked_child(&mut phases, true, style);
    let plain = asked_child(&mut phases, false, style);
    frame(&mut phases);
    assert_eq!(phases.node_pins(pinning), 2, "anchor: pinned at commit");
    assert_eq!(
        phases.node_shape_handles(pinning),
        phases.node_shape_handles(plain)
    );
}
