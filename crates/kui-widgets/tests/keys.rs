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
use kui_widgets::{
    Button, Component, Feel, Label, Look, Palette, Root, Scheme, Theme, Toggle, Ui, Widget, key_at,
};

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

/// Two callers of the helpers, in two modules, never inlined: the
/// inlined helper's site is copied into each.
mod one {
    use super::{Named, Ui};

    #[inline(never)]
    pub fn inlined(ui: &mut Ui<'_>) -> Named {
        super::inlined(ui)
    }

    #[inline(never)]
    pub fn outlined(ui: &mut Ui<'_>) -> Named {
        super::outlined(ui)
    }
}

mod two {
    use super::{Named, Ui};

    #[inline(never)]
    pub fn inlined(ui: &mut Ui<'_>) -> Named {
        super::inlined(ui)
    }

    #[inline(never)]
    pub fn outlined(ui: &mut Ui<'_>) -> Named {
        super::outlined(ui)
    }
}

/// The probes, each in a column of its own (keyed by its index), in
/// order: each helper from two callers, the generic helper for two
/// types, a closure from two parents' closures, the inlined helper twice
/// under one parent through `Ui::scope`, then an explicit key; and a
/// keyed scope's seed.
#[derive(Default)]
struct Probes {
    seen: Vec<Named>,
    /// The columns the last Build named, in order.
    nodes: Vec<NodeId>,
    /// The two scopes: the seed outside them, and the line of the first
    /// one's call (the second's is the next).
    scoped: (u64, u32),
    /// A keyed scope (key 5): the seed outside it, the seed inside it,
    /// and the line of its call.
    keyed: (u64, u64, u32),
}

impl Body for Probes {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Self {
            seen,
            nodes,
            scoped,
            keyed,
        } = self;
        seen.clear();
        nodes.clear();
        let mut ui = Ui::new(cx.kids(), Look::BARE);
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
        let outer = ui.seed();
        let inner = ui.keyed(5, |ui| ui.seed());
        *keyed = (outer, inner, line!() - 1);
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

#[test]
fn a_key_is_its_sites_text_in_every_profile() {
    let mut phases = Phases::new(Config::default(), || {}, Probes::default());
    phases.set_viewport(400, 400, 1.0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(false, &mut delta);
    delta.reset();
    let root = phases.root();
    let probes = |phases: &Phases| {
        let probes = phases.body::<Probes>(root).expect("the root");
        let seen = probes.seen.clone();
        (seen, probes.nodes.clone(), probes.scoped, probes.keyed)
    };
    let (seen, nodes, scoped, keyed) = probes(&phases);
    assert_eq!(seen.len(), 11);
    // One site reached two ways gives one key: inlined into two callers,
    // called out of line from two, monomorphized for two types, a closure
    // from two parents. First, so a key that read the copy and not the
    // text fails here in a build that copies the site.
    for pair in seen[..8].chunks(2) {
        assert_eq!(pair[0].key, pair[1].key, "{pair:?}");
    }
    let sites: Vec<u64> = seen[..8].iter().step_by(2).map(|named| named.key).collect();
    for (i, a) in sites.iter().enumerate() {
        for b in &sites[i + 1..] {
            assert_ne!(a, b, "distinct sites");
        }
    }
    // Each key is its site's text mixed into its scope's seed (with its
    // explicit key), and each site is the line the call was written on,
    // in this file.
    for named in &seen {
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
    // A re-run of the Build keeps every node, the leaves included, with
    // the same keys.
    phases.lease().dirty(root, LaneBits::from_bits(1 << BUILD));
    phases.frame(false, &mut delta);
    let (again, kept, scoped_again, keyed_again) = probes(&phases);
    assert_eq!(kept, nodes, "every column kept");
    let leaves = |seen: &[Named]| seen.iter().map(|named| named.node).collect::<Vec<_>>();
    assert_eq!(leaves(&again), leaves(&seen), "every leaf kept");
    assert_eq!(
        again.iter().map(|named| named.key).collect::<Vec<_>>(),
        seen.iter().map(|named| named.key).collect::<Vec<_>>()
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

/// Component nesting boundary + generic/closure/scope/keyed stability across
/// dev, fat-LTO (`--release`), and thin-LTO (`--profile bench`) profiles
/// (`w-design.md:293, 315`).
#[test]
fn component_nesting_and_widget_keys_are_stable_across_generics_closures_and_scopes() {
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
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(NestOuter {
            st: None,
            style,
            inner_u8: ByPtr::new(Arc::clone(&inner_u8)),
            inner_u64: ByPtr::new(Arc::clone(&inner_u64)),
        }),
    );
    phases.set_viewport(400, 400, 1.0);
    let st = {
        let mut lease = phases.lease();
        let theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);
        let themes = theme.install(&mut lease);
        assert!(Root::<NestOuter>::set_look(&mut lease, themes.look()));
        let st = lease.insert_state(|cx| NestState {
            outer_tick: cx.local(0),
            order: cx.local(vec![10, 20, 30]),
        });
        let root = lease.root();
        lease
            .body_mut::<Root<NestOuter>>(root)
            .unwrap()
            .component
            .st = Some(st);
        st
    };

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
