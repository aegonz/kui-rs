//! The builder's keys are a function of the source alone (w-design
//! ruling 1's gate): each is its call site's file name, line and column
//! mixed into its scope's seed, whatever inlines, monomorphizes or splits
//! the code into codegen units.
//!
//! Run in every profile:
//! - `cargo test -p kui-widgets --test keys` (dev: opt-level 1, many
//!   codegen units);
//! - `--release` (the shipped profile: fat LTO, one codegen unit,
//!   opt-level 3);
//! - `--profile bench` (thin LTO, sixteen codegen units).
//!
//! Each case names a node from one source site in two ways that an
//! address-based key could tell apart (a helper inlined into two callers,
//! one called out of line from two, two monomorphizations, a closure
//! inlined into two parents' closures) and checks the two keys are equal
//! and equal to [`kui_widgets::key_at`] of the site's text, explicit keys
//! (`Ui::key`, `Ui::keyed`) included; and each window re-run keeps every
//! node.

use std::panic::Location;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use kui_core::cells::{ByPtr, Local};
use kui_core::layout::{Flex, Size};
use kui_core::node::{LaneBits, NodeId};
use kui_core::phase::{
    BUILD, Body, BuildCx, Config, MeasureCx, Phases, Rd, StateId, TextConfig, lane,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::{Button, Component, Label, Lay, Look, Toggle, Ui, Widget, key_at};

/// A leaf, 10 points square.
#[derive(PartialEq)]
struct Leaf(u64);

struct LeafBody;

impl Body for LeafBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(10.0, 10.0))
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn make() -> LeafBody {
        LeafBody
    }
}

/// What one named node's key was made from.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Named {
    key: u64,
    seed: u64,
    site: &'static Location<'static>,
    /// The line the probe's call was written on.
    line: u32,
    /// The explicit key the call gave, if any.
    explicit: Option<u64>,
    node: NodeId,
}

fn named(ui: &Ui<'_>, node: Option<NodeId>, line: u32, explicit: Option<u64>) -> Named {
    Named {
        key: ui.last_key(),
        seed: ui.seed(),
        site: ui.last_site().expect("a node was named"),
        line,
        explicit,
        node: node.expect("a mount"),
    }
}

#[expect(
    clippy::inline_always,
    reason = "the probe of a site inlined into its callers"
)]
#[inline(always)]
fn inlined(ui: &mut Ui<'_>) -> Named {
    let node = ui.add(Leaf(1));
    named(ui, node, line!() - 1, None)
}

#[inline(never)]
fn outlined(ui: &mut Ui<'_>) -> Named {
    let node = ui.add(Leaf(2));
    named(ui, node, line!() - 1, None)
}

#[inline(never)]
fn generic<T>(ui: &mut Ui<'_>) -> Named {
    let node = ui.add(Leaf(size_of::<T>() as u64));
    named(ui, node, line!() - 1, None)
}

#[inline(never)]
fn explicit(ui: &mut Ui<'_>) -> Named {
    let node = ui.key(9).add(Leaf(9));
    named(ui, node, line!() - 1, Some(9))
}

#[expect(
    clippy::inline_always,
    reason = "inlined probe verifying labeled Button & Toggle keys equal key_at across profiles"
)]
#[inline(always)]
fn inlined_controls(ui: &mut Ui<'_>, style: StyleId) -> [Named; 2] {
    let b = ui.add(Button::labeled("Go", style, ()));
    let nb = named(ui, b, line!() - 1, None);
    let t = ui.add(Toggle::labeled(false, "On", style, ()));
    let nt = named(ui, t, line!() - 1, None);
    [nb, nt]
}

#[inline(never)]
fn outlined_controls(ui: &mut Ui<'_>, style: StyleId) -> [Named; 2] {
    let b = ui.add(Button::labeled("Go", style, ()));
    let nb = named(ui, b, line!() - 1, None);
    let t = ui.add(Toggle::labeled(true, "On", style, ()));
    let nt = named(ui, t, line!() - 1, None);
    [nb, nt]
}

/// Two callers of the helpers, in two modules, never inlined: the
/// inlined helper's site is copied into each.
mod one {
    use super::{Named, StyleId, Ui};

    #[inline(never)]
    pub fn inlined(ui: &mut Ui<'_>) -> Named {
        super::inlined(ui)
    }

    #[inline(never)]
    pub fn outlined(ui: &mut Ui<'_>) -> Named {
        super::outlined(ui)
    }

    #[inline(never)]
    pub fn inlined_controls(ui: &mut Ui<'_>, style: StyleId) -> [Named; 2] {
        super::inlined_controls(ui, style)
    }

    #[inline(never)]
    pub fn outlined_controls(ui: &mut Ui<'_>, style: StyleId) -> [Named; 2] {
        super::outlined_controls(ui, style)
    }
}

mod two {
    use super::{Named, StyleId, Ui};

    #[inline(never)]
    pub fn inlined(ui: &mut Ui<'_>) -> Named {
        super::inlined(ui)
    }

    #[inline(never)]
    pub fn outlined(ui: &mut Ui<'_>) -> Named {
        super::outlined(ui)
    }

    #[inline(never)]
    pub fn inlined_controls(ui: &mut Ui<'_>, style: StyleId) -> [Named; 2] {
        super::inlined_controls(ui, style)
    }

    #[inline(never)]
    pub fn outlined_controls(ui: &mut Ui<'_>, style: StyleId) -> [Named; 2] {
        super::outlined_controls(ui, style)
    }
}

/// The probes, each in a column of its own (keyed by its index), in
/// order: each helper from two callers, the generic helper for two
/// types, a closure from two parents' closures, the inlined helper twice
/// under one parent through `Ui::scope`, then an explicit key; plus
/// `Button::labeled` & `Toggle::labeled` probes (inlined & outlined from two
/// callers); and a keyed scope's seed.
struct Probes {
    style: StyleId,
    look: Look,
    seen: Vec<Named>,
    controls: Vec<Named>,
    /// The columns the last Build named, in order.
    nodes: Vec<NodeId>,
    /// The two scopes: the seed outside them, and the line of the first
    /// one's call (the second's is the next).
    scoped: (u64, u32),
    /// A keyed scope (key 5): the seed outside it, the seed inside it,
    /// and the line of its call.
    keyed: (u64, u64, u32),
}

impl Probes {
    fn new(style: StyleId) -> Self {
        Self {
            style,
            look: Look::BARE,
            seen: Vec::new(),
            controls: Vec::new(),
            nodes: Vec::new(),
            scoped: (0, 0),
            keyed: (0, 0, 0),
        }
    }
}

impl Body for Probes {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Self {
            style,
            look,
            seen,
            controls,
            nodes,
            scoped,
            keyed,
        } = self;
        seen.clear();
        controls.clear();
        nodes.clear();
        let mut ui = Ui::new(cx.kids(), *look);
        let column = Flex::column();
        let mut node = |node: Option<NodeId>| nodes.push(node.expect("a mount"));
        node(ui.key(0).column(column, |ui| seen.push(one::inlined(ui))));
        node(ui.key(1).column(column, |ui| seen.push(two::inlined(ui))));
        node(ui.key(2).column(column, |ui| seen.push(one::outlined(ui))));
        node(ui.key(3).column(column, |ui| seen.push(two::outlined(ui))));
        node(ui.key(4).column(column, |ui| seen.push(generic::<u8>(ui))));
        node(ui.key(5).column(column, |ui| seen.push(generic::<u64>(ui))));
        let closure = |ui: &mut Ui<'_>| {
            let node = ui.add(Leaf(3));
            named(ui, node, line!() - 1, None)
        };
        node(ui.key(6).column(column, |ui| seen.push(closure(ui))));
        node(ui.key(7).column(column, |ui| seen.push(closure(ui))));
        node(ui.column(column, |ui| {
            *scoped = (ui.seed(), line!() + 1);
            seen.push(ui.scope(inlined));
            seen.push(ui.scope(inlined));
        }));
        node(ui.key(8).column(column, |ui| seen.push(explicit(ui))));
        node(ui.key(9).column(column, |ui| {
            controls.extend(one::inlined_controls(ui, *style))
        }));
        node(ui.key(10).column(column, |ui| {
            controls.extend(two::inlined_controls(ui, *style))
        }));
        node(ui.key(11).column(column, |ui| {
            controls.extend(one::outlined_controls(ui, *style))
        }));
        node(ui.key(12).column(column, |ui| {
            controls.extend(two::outlined_controls(ui, *style))
        }));
        let outer = ui.seed();
        let inner = ui.keyed(5, |ui| ui.seed());
        *keyed = (outer, inner, line!() - 1);
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

#[test]
fn a_key_is_its_sites_text_in_every_profile() {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(test_library(), declared));
    let mut phases = Phases::new(cfg, || {}, Probes::new(style));
    {
        let mut lease = phases.lease();
        let theme = kui_widgets::probe::THEME;
        let themes = theme.install(&mut lease);
        let root = lease.root();
        lease.body_mut::<Probes>(root).unwrap().look = themes.look();
    }
    phases.set_viewport(400, 400, 1.0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(false, &mut delta);
    delta.reset();
    let root = phases.root();
    let probes = |phases: &Phases| {
        let probes = phases.body::<Probes>(root).expect("the root");
        (
            probes.seen.clone(),
            probes.controls.clone(),
            probes.nodes.clone(),
            probes.scoped,
            probes.keyed,
        )
    };
    let (seen, controls, nodes, scoped, keyed) = probes(&phases);
    assert_eq!(seen.len(), 11);
    assert_eq!(controls.len(), 8);
    // One site reached two ways gives one key: inlined into two callers,
    // called out of line from two, monomorphized for two types, a closure
    // from two parents. First, so a key that read the copy and not the
    // text fails here in a build that copies the site.
    for pair in seen[..8].chunks(2) {
        assert_eq!(pair[0].key, pair[1].key, "{pair:?}");
    }
    // Same profile gate for `Button::labeled` and `Toggle::labeled` (inlined &
    // outlined from two callers): one site -> one key equal to `key_at`.
    assert_eq!(controls[0].key, controls[2].key, "inlined Button");
    assert_eq!(controls[1].key, controls[3].key, "inlined Toggle");
    assert_eq!(controls[4].key, controls[6].key, "outlined Button");
    assert_eq!(controls[5].key, controls[7].key, "outlined Toggle");
    assert_ne!(controls[0].key, controls[1].key, "Button != Toggle");
    assert_ne!(
        controls[0].key, controls[4].key,
        "inlined != outlined Button"
    );
    let sites: Vec<u64> = seen[..8].iter().step_by(2).map(|named| named.key).collect();
    for (i, a) in sites.iter().enumerate() {
        for b in &sites[i + 1..] {
            assert_ne!(a, b, "distinct sites");
        }
    }
    // Each key is its site's text mixed into its scope's seed (with its
    // explicit key), and each site is the line the call was written on,
    // in this file.
    for named in seen.iter().chain(&controls) {
        let site = named.site;
        let expected = key_at(
            named.seed,
            site.file(),
            site.line(),
            site.column(),
            named.explicit,
        );
        assert_eq!(named.key, expected, "{named:?}");
        assert_eq!((site.file(), site.line()), (file!(), named.line));
    }
    assert_eq!(seen[10].explicit, Some(9));
    // A scope's seed is its call's site (and key, for a keyed scope) over
    // the outer seed: the key of that call, at some column of its line.
    let at = |outer, line, key, seed| {
        (1..=200).any(|column| key_at(outer, file!(), line, column, key) == seed)
    };
    // One site under one parent, from two scopes: two keys, by the
    // scopes' seeds.
    assert_eq!(seen[8].site, seen[9].site);
    assert_ne!(seen[8].key, seen[9].key);
    let (outside, line) = scoped;
    assert!(
        at(outside, line, None, seen[8].seed),
        "the first scope's seed"
    );
    assert!(at(outside, line + 1, None, seen[9].seed), "the second's");
    assert!(!at(outside, line, None, seen[9].seed), "the control");
    // A keyed scope's: the control is another key.
    let (outer, inner, line) = keyed;
    assert!(at(outer, line, Some(5), inner), "the keyed scope's seed");
    assert!(
        !at(outer, line, Some(6), inner),
        "another key gives another seed"
    );
    // A re-run of the Build keeps every node, the leaves and controls included,
    // with the same keys.
    phases.lease().dirty(root, LaneBits::from_bits(1 << BUILD));
    phases.frame(false, &mut delta);
    let (again, controls_again, kept, scoped_again, keyed_again) = probes(&phases);
    assert_eq!(kept, nodes, "every column kept");
    let leaves = |list: &[Named]| list.iter().map(|named| named.node).collect::<Vec<_>>();
    assert_eq!(leaves(&again), leaves(&seen), "every leaf kept");
    assert_eq!(
        leaves(&controls_again),
        leaves(&controls),
        "every control kept"
    );
    assert_eq!(
        again.iter().map(|named| named.key).collect::<Vec<_>>(),
        seen.iter().map(|named| named.key).collect::<Vec<_>>()
    );
    assert_eq!(
        controls_again
            .iter()
            .map(|named| named.key)
            .collect::<Vec<_>>(),
        controls.iter().map(|named| named.key).collect::<Vec<_>>()
    );
    assert_eq!((scoped_again, keyed_again), (scoped, keyed));
}

fn test_library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

kui_core::state! {
    struct NestState {
        outer_tick: Local<u64>,
        order: Local<Vec<u64>>,
    }
}

#[derive(PartialEq)]
struct GenericChild<T: PartialEq + Send + 'static> {
    tag: T,
    style: StyleId,
    builds: ByPtr<Arc<AtomicU64>>,
}

impl<T: PartialEq + Send + 'static> Component for GenericChild<T> {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        self.builds.fetch_add(1, Ordering::Relaxed);
        ui.column(Flex::column(), |ui| {
            ui.add(Label::text("Inside", self.style));
            ui.add(Button::labeled("Go", self.style, ()));
            ui.add(Toggle::labeled(true, "On", self.style, ()));
        });
    }
}

#[derive(PartialEq)]
struct NestOuter {
    st: Option<StateId<NestState>>,
    style: StyleId,
    inner_u8: ByPtr<Arc<AtomicU64>>,
    inner_u64: ByPtr<Arc<AtomicU64>>,
}

impl Component for NestOuter {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let _ = *rd.local(&rd.state(st).outer_tick);
        let order = rd.local(&rd.state(st).order);
        let render_pair = |ui: &mut Ui<'_>| {
            ui.add(Button::labeled("Btn", self.style, ()));
            ui.add(Toggle::labeled(false, "Chk", self.style, ()));
        };
        ui.column(Flex::column(), |ui| {
            // Two monomorphizations of the same generic Component.
            ui.add(GenericChild {
                tag: 1_u8,
                style: self.style,
                builds: self.inner_u8.share(),
            });
            ui.add(GenericChild {
                tag: 1_u64,
                style: self.style,
                builds: self.inner_u64.share(),
            });
            // Same closure reached via two distinct `ui.scope` calls.
            ui.scope(render_pair);
            ui.scope(render_pair);
            // Reorderable `ui.keyed` list of controls.
            for &id in order {
                ui.keyed(id, |ui| {
                    ui.add(Toggle::labeled(id % 2 == 0, "Row", self.style, ()));
                });
            }
        });
    }
}

fn collect_toggles(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<kui_widgets::ToggleBody<()>>(node).is_some() {
            out.push(node);
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

/// Nested components skip Build (and inner compares) when their props are
/// equal, and `ui.keyed` widgets keep their `NodeId`s across a reorder.
#[test]
fn nested_components_skip_on_equal_props_and_keyed_widgets_reorder_without_remounting() {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(test_library(), declared));
    let inner_u8 = Arc::new(AtomicU64::new(0));
    let inner_u64 = Arc::new(AtomicU64::new(0));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| NestState {
            outer_tick: cx.local(0),
            order: cx.local(vec![10, 20, 30]),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(NestOuter {
        st: Some(st),
        style,
        inner_u8: ByPtr::new(Arc::clone(&inner_u8)),
        inner_u64: ByPtr::new(Arc::clone(&inner_u64)),
    }));

    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: 64,
        runs: 256,
        edits: 64,
        ids: 128,
    });
    phases.frame(true, &mut delta);
    delta.reset();
    assert_eq!(inner_u8.load(Ordering::Relaxed), 1);
    assert_eq!(inner_u64.load(Ordering::Relaxed), 1);
    let toggles_before = collect_toggles(&phases);
    assert_eq!(toggles_before.len(), 7, "2 generic + 2 scoped + 3 keyed");
    let keyed_before = toggles_before[4..7].to_vec();

    // Outer rebuild alone: equal nested generic components are skipped whole
    // (0 inner Builds, 0 inner compares), and every scoped/keyed widget keeps
    // its exact NodeId.
    let before_visits = phases.visits();
    phases
        .lease()
        .update(st, |m, marks| m.outer_tick.edit(marks, |t| *t += 1));
    phases.frame(false, &mut delta);
    delta.reset();
    let v = phases.visits().since(before_visits);
    assert_eq!(v.lane(BUILD), 1, "only outer rebuilt");
    // Outer column + 2 generic children + 2*2 scoped controls + 3 keyed toggles = 10 outer compares
    // (0 inner compares inside the skipped generic children).
    assert_eq!(
        v.compares(),
        10,
        "skipped generic children paid 0 inner compares"
    );
    assert_eq!(
        inner_u8.load(Ordering::Relaxed),
        1,
        "u8 child skipped whole"
    );
    assert_eq!(
        inner_u64.load(Ordering::Relaxed),
        1,
        "u64 child skipped whole"
    );
    assert_eq!(
        collect_toggles(&phases),
        toggles_before,
        "every scoped and keyed widget kept its NodeId"
    );

    // Reorder the `ui.keyed` list: each item keeps its exact NodeId in the new
    // order without remounting!
    phases
        .lease()
        .update(st, |m, marks| m.order.set(marks, vec![30, 10, 20]));
    phases.frame(false, &mut delta);
    let toggles_after = collect_toggles(&phases);
    assert_eq!(toggles_after[..4], toggles_before[..4]);
    assert_eq!(
        toggles_after[4..7],
        [keyed_before[2], keyed_before[0], keyed_before[1]],
        "keyed widgets reordered without remounting"
    );
}

#[expect(
    clippy::inline_always,
    reason = "probe of `Node::show` + `Lay` inlined into two callers"
)]
#[inline(always)]
fn show_inlined(ui: &mut Ui<'_>) -> (Named, Named) {
    let mut inner = None;
    let show_line = line!() + 1;
    let node = ui.build().column().gap(4.0).show(|ui| {
        let leaf_line = line!() + 1;
        let leaf = ui.add(Leaf(1).flex(1));
        inner = Some(named(ui, leaf, leaf_line, None));
    });
    (named(ui, node, show_line, None), inner.expect("inner"))
}

#[inline(never)]
fn show_outlined(ui: &mut Ui<'_>) -> Named {
    let show_line = line!() + 1;
    let node = ui.build().row().gap(2.0).center().show(|ui| {
        ui.add(Leaf(2));
    });
    named(ui, node, show_line, None)
}

#[inline(never)]
fn show_generic<T>(ui: &mut Ui<'_>) -> Named {
    let show_line = line!() + 1;
    let node = ui.build().column().show(|ui| {
        ui.add(Leaf(size_of::<T>() as u64));
    });
    named(ui, node, show_line, None)
}

#[inline(never)]
fn show_and_lay_explicit(ui: &mut Ui<'_>) -> (Named, Named) {
    let mut inner = None;
    let show_line = line!() + 1;
    let node = ui.build().column().key(11).show(|ui| {
        let leaf_line = line!() + 1;
        let leaf = ui.add(Leaf(9).key(9).flex(1));
        inner = Some(named(ui, leaf, leaf_line, Some(9)));
    });
    (named(ui, node, show_line, Some(11)), inner.expect("inner"))
}

mod new_one {
    use super::{Named, Ui};

    #[inline(never)]
    pub fn show_inlined(ui: &mut Ui<'_>) -> (Named, Named) {
        super::show_inlined(ui)
    }

    #[inline(never)]
    pub fn show_outlined(ui: &mut Ui<'_>) -> Named {
        super::show_outlined(ui)
    }
}

mod new_two {
    use super::{Named, Ui};

    #[inline(never)]
    pub fn show_inlined(ui: &mut Ui<'_>) -> (Named, Named) {
        super::show_inlined(ui)
    }

    #[inline(never)]
    pub fn show_outlined(ui: &mut Ui<'_>) -> Named {
        super::show_outlined(ui)
    }
}

struct NewProbes {
    seen: Vec<Named>,
    same_line: Vec<Named>,
    nodes: Vec<NodeId>,
}

impl Body for NewProbes {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.seen.clear();
        self.same_line.clear();
        self.nodes.clear();
        let mut ui = Ui::with_reader(cx.kids(), rd, Look::BARE);
        let mut push_col = |k: u64, f: &mut dyn FnMut(&mut Ui<'_>)| {
            let n = ui.build().column().key(k).show(f).expect("mount");
            self.nodes.push(n);
        };
        push_col(0, &mut |ui| {
            let (p, c) = new_one::show_inlined(ui);
            self.seen.push(p);
            self.seen.push(c);
        });
        push_col(1, &mut |ui| {
            let (p, c) = new_two::show_inlined(ui);
            self.seen.push(p);
            self.seen.push(c);
        });
        push_col(2, &mut |ui| self.seen.push(new_one::show_outlined(ui)));
        push_col(3, &mut |ui| self.seen.push(new_two::show_outlined(ui)));
        push_col(4, &mut |ui| self.seen.push(show_generic::<u8>(ui)));
        push_col(5, &mut |ui| self.seen.push(show_generic::<u64>(ui)));
        let closure = |ui: &mut Ui<'_>| {
            let show_line = line!() + 1;
            let node = ui.build().row().show(|ui| {
                ui.add(Leaf(3).flex(1));
            });
            named(ui, node, show_line, None)
        };
        push_col(6, &mut |ui| self.seen.push(closure(ui)));
        push_col(7, &mut |ui| self.seen.push(closure(ui)));
        push_col(8, &mut |ui| {
            let (p, c) = show_and_lay_explicit(ui);
            self.seen.push(p);
            self.seen.push(c);
        });
        // Two `.show(..)` calls on one source line differ by column alone.
        #[rustfmt::skip]
        push_col(9, &mut |ui| {
            let line = line!() + 1;
            let a = { let n = ui.build().row().show(|_| {}); named(ui, n, line, None) }; let b = { let n = ui.build().row().show(|_| {}); named(ui, n, line, None) };
            self.same_line.push(a);
            self.same_line.push(b);
        });
    }
}

/// MT-9 profile gate: `Node::show` and `Lay`/`Hinted` (`Ui::add`) keys equal
/// `key_at` across inlining, monomorphization, closures, and explicit keys,
/// two `.show` calls on one line differ by column, and a Build re-run keeps
/// every node.
#[test]
fn node_show_and_lay_keys_are_source_text_in_every_profile() {
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    };
    let mut phases = Phases::new(
        cfg,
        || {},
        NewProbes {
            seen: Vec::new(),
            same_line: Vec::new(),
            nodes: Vec::new(),
        },
    );
    phases.set_viewport(400, 400, 1.0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(false, &mut delta);
    delta.reset();
    let root = phases.root();
    let read = |phases: &Phases| {
        let p = phases.body::<NewProbes>(root).expect("root");
        (p.seen.clone(), p.same_line.clone(), p.nodes.clone())
    };
    let (seen, same_line, nodes) = read(&phases);
    assert_eq!(seen.len(), 12);
    // Inlined parent & child from two callers match.
    assert_eq!(seen[0].key, seen[2].key, "inlined show parent");
    assert_eq!(seen[1].key, seen[3].key, "inlined Lay::flex leaf");
    // Outlined, generic, and closure `Node::show` pairs match.
    assert_eq!(seen[4].key, seen[5].key, "outlined show");
    assert_eq!(seen[6].key, seen[7].key, "generic show");
    assert_eq!(seen[8].key, seen[9].key, "closure show");
    // Distinct sites differ.
    let distinct = [
        seen[0].key,
        seen[4].key,
        seen[6].key,
        seen[8].key,
        seen[10].key,
    ];
    for (i, a) in distinct.iter().enumerate() {
        for b in &distinct[i + 1..] {
            assert_ne!(a, b, "distinct Node::show sites");
        }
    }
    // Every key equals `key_at` of its site text and explicit key.
    for entry in seen.iter().chain(&same_line) {
        let site = entry.site;
        let expected = key_at(
            entry.seed,
            site.file(),
            site.line(),
            site.column(),
            entry.explicit,
        );
        assert_eq!(entry.key, expected, "{entry:?}");
        assert_eq!((site.file(), site.line()), (file!(), entry.line));
    }
    assert_eq!(seen[10].explicit, Some(11));
    assert_eq!(seen[11].explicit, Some(9));
    // Two `.show` calls on the exact same line differ by column.
    assert_eq!(same_line.len(), 2);
    assert_eq!(same_line[0].site.line(), same_line[1].site.line());
    assert_ne!(same_line[0].site.column(), same_line[1].site.column());
    assert_ne!(same_line[0].key, same_line[1].key);
    // Re-running Build keeps every parent and child node with identical keys.
    phases.lease().dirty(root, LaneBits::from_bits(1 << BUILD));
    phases.frame(false, &mut delta);
    let (seen2, same_line2, nodes2) = read(&phases);
    assert_eq!(nodes2, nodes, "every wrapper column kept");
    assert_eq!(seen2, seen, "every Node::show and Lay node kept");
    assert_eq!(same_line2, same_line, "same-line show nodes kept");
}

#[derive(PartialEq)]
struct ViewUiChild<T: PartialEq + Send + 'static> {
    tag: T,
    builds: ByPtr<Arc<AtomicU64>>,
}

impl<T: PartialEq + Send + 'static> Component for ViewUiChild<T> {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        self.builds.fetch_add(1, Ordering::Relaxed);
        ui.build().column().show(|ui| {
            ui.add(Leaf(1));
        });
    }
}

#[derive(PartialEq)]
struct ViewUiOuter {
    st: StateId<NestState>,
    u8_builds: ByPtr<Arc<AtomicU64>>,
    u64_builds: ByPtr<Arc<AtomicU64>>,
}

impl Component for ViewUiOuter {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let state = ui.state(self.st);
        let _ = *ui.read(&state.outer_tick);
        let order = ui.read(&state.order);
        ui.build().column().show(|ui| {
            ui.add(ViewUiChild {
                tag: 1_u8,
                builds: self.u8_builds.share(),
            });
            ui.add(ViewUiChild {
                tag: 1_u64,
                builds: self.u64_builds.share(),
            });
            for &id in order {
                ui.add(Leaf(id).key(id));
            }
        });
    }
}

#[test]
fn view_ui_components_skip_on_equal_props_and_lay_key_reorders_without_remounting() {
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    };
    let u8_builds = Arc::new(AtomicU64::new(0));
    let u64_builds = Arc::new(AtomicU64::new(0));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let st = unrooted.lease().insert_state(|cx| NestState {
        outer_tick: cx.local(0),
        order: cx.local(vec![10, 20, 30]),
    });
    let mut phases = unrooted.root(kui_widgets::Root::new(ViewUiOuter {
        st,
        u8_builds: ByPtr::new(Arc::clone(&u8_builds)),
        u64_builds: ByPtr::new(Arc::clone(&u64_builds)),
    }));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    delta.reset();
    assert_eq!(
        (
            u8_builds.load(Ordering::Relaxed),
            u64_builds.load(Ordering::Relaxed)
        ),
        (1, 1)
    );
    let col = phases
        .nodes()
        .children(phases.root())
        .unwrap()
        .iter()
        .next()
        .unwrap();
    let kids_before: Vec<NodeId> = phases.nodes().children(col).unwrap().iter().collect();
    assert_eq!(
        kids_before.len(),
        5,
        "2 generic components + 3 keyed leaves"
    );

    let before = phases.visits();
    phases
        .lease()
        .update(st, |m, marks| m.outer_tick.edit(marks, |t| *t += 1));
    phases.frame(false, &mut delta);
    delta.reset();
    let v = phases.visits().since(before);
    assert_eq!(v.lane(BUILD), 1, "only outer rebuilt");
    assert_eq!(
        v.compares(),
        6,
        "column + 2 components + 3 leaves = 6 compares (0 inner)"
    );
    assert_eq!(
        (
            u8_builds.load(Ordering::Relaxed),
            u64_builds.load(Ordering::Relaxed)
        ),
        (1, 1)
    );

    phases
        .lease()
        .update(st, |m, marks| m.order.set(marks, vec![30, 10, 20]));
    phases.frame(false, &mut delta);
    let kids_after: Vec<NodeId> = phases.nodes().children(col).unwrap().iter().collect();
    assert_eq!(kids_after[..2], kids_before[..2]);
    assert_eq!(
        kids_after[2..5],
        [kids_before[4], kids_before[2], kids_before[3]],
        "Lay::key reordered leaves without remounting"
    );
}
