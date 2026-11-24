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

use kui_core::layout::{Flex, Size};
use kui_core::node::{LaneBits, NodeId};
use kui_core::phase::{BUILD, Body, BuildCx, Config, MeasureCx, Phases, Rd, lane};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::{Look, Ui, Widget, key_at};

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
