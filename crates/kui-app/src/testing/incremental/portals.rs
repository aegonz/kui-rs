//! The oracle's pop-ups ([`Run::portals`]): their owners and bodies, and
//! the model of the window's pop-up table, beside the reference's nodes.
//!
//! An owner is a leaf of kind [`OWNER_KIND`]: plain by every rule, and
//! never a parent. Its Build names its list ([`Decl`]) in order through
//! `Kids::portal`. Each entry is a pop-up with its pane, the pop-up
//! declared in its content (the same owner, its root at the owner's depth
//! plus one), and the pane's own (the pane is an owner itself).
//! [`Op::Portal`] edits an owner's list and marks its Build; [`Op::Owned`]
//! writes a pane's owned state through a lease.
//!
//! The model follows kui-core's table (`phase/popups.rs`):
//! - the lives: open, owed, latched, closing and exiting;
//! - the naming and the sweep, and the owes with their cascades;
//! - the dismissals delivered at the next dispatch;
//! - the opening placement and the anchor pass, with anchor visibility
//!   from the model's own rects;
//! - the hide rows, and the enters and exits on the frame clock, by the
//!   rows they write (what a row shows is a record, out of scope);
//! - the focus the arms take and give back (`focus`): a pop-up is drawn
//!   generic, or as a widget's preset ([`Arm`]): a popover, whose close
//!   when the focus leaves it the model follows, or a sheet, modal.
//!
//! Pop-up nodes are not model nodes: the model projects them from its
//! table, and [`Check::Popups`](super::Check::Popups),
//! [`Check::States`](super::Check::States) and
//! [`Check::Focus`](super::Check::Focus) check the table's counts, the
//! owned states and the focus. A fresh comparison whose replay would
//! close a popover the live window keeps open is put off, and counted
//! ([`Cover::fresh_skipped`]): the runs hold a floor on its share.
//!
//! Out of scope, for a later change: panes that paint or take hits,
//! hits through the placement offset, input, the anchor-move dismissal,
//! and records or FULL replays under a placement row; the arms' gap,
//! margin and dim, which show only in a placement row; a focus on a model
//! node (an arm is anchored to a window edge and never declared in a
//! generic pop-up, so a close never gives the focus to its anchor); and
//! the tooltip and toast presets. A refusal in a
//! fading root cannot be reached by these draws: a pane in one builds only
//! for an owned-state write, and names nothing there. The quiet unmounts
//! the table makes are outside the retired-id and freed-row checks. The
//! draws never re-declare an entry whose content holds a modal (the fresh
//! window could not open the modal before its host's new root). The
//! model hands a return target on ([`Cover::hand_ons`]), but no run gives
//! the focus back to one: a core that handed none on passes every seed,
//! and the core's own pop-up tests check that restore
//! (`a_menu_swapped_for_a_sheet_hands_on_its_return_target`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use kui_core::anim::Curve;
use kui_core::cells::Local;
use kui_core::input::{Event, Handled, Point};
use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind, NodeTable, RecordReserve};
use kui_core::overlay::{
    Anchor, Dismiss, Edge, Focus, Hits, MAX_POPUPS, Motion, Place as Rules, PopupSpec, Side, Tier,
};
use std::time::Duration;

use kui_core::phase::lane;
use kui_core::phase::{
    BUILD, Body, BuildCx, EventCx, InitCx, Kids, Lease, MEASURE, MeasureCx, Phases, Rd, StateId,
};

use super::{Env, Key, Leaf, Live, Op, Place, Projected, Reference, Rng, Root, Run};

mod focus;

/// An owner's kind: plain by every rule (see `rules`), drawn only here.
pub const OWNER_KIND: u16 = 20;
/// A pop-up root's kind.
pub const POP_ROOT_KIND: u16 = 1040;
/// A pane's kind.
pub const PANE_KIND: u16 = 1041;
/// An owner's top-level portal keys: few, so a key reopens beside its own
/// fading entry.
pub const PKEYS: u8 = 4;
/// The key of the pop-up declared in an entry's content: this plus the
/// entry's key, in its owner's key space.
const INNER: u64 = 64;
/// The key of a pane's own pop-up, in the pane's key space.
const SUB: u64 = 0;
/// The enters drawn: none, a fade over two frames, a shrink and slide
/// over three with no fade, and all three over four and over eighteen.
///
/// The four-frame one is eased in and out; the eighteen-frame one eased
/// out, its last frame showing as its end before its time is up.
pub const ENTERS: [Motion; 5] = [
    Motion::NONE,
    Motion::fade(12),
    Motion {
        ms: 20,
        curve: Curve::EaseOut,
        scale: 0.97,
        slide: 4.0,
        fade: false,
    },
    Motion {
        ms: 30,
        curve: Curve::EaseInOut,
        scale: 0.98,
        slide: 2.0,
        fade: true,
    },
    Motion {
        ms: 144,
        curve: Curve::EaseOut,
        scale: 0.97,
        slide: 4.0,
        fade: true,
    },
];
/// The exits drawn: none (a pop-up closes at once); fades that end at
/// their first, second and third frame; a fade with a shrink and slide;
/// and a shrink with no fade, drawn hidden at its end all the same.
pub const EXITS: [Motion; 6] = [
    Motion::NONE,
    Motion::fade(5),
    Motion::fade(12),
    Motion::fade(20),
    Motion {
        ms: 20,
        curve: Curve::EaseOut,
        scale: 0.97,
        slide: 4.0,
        fade: true,
    },
    Motion {
        ms: 12,
        curve: Curve::Linear,
        scale: 0.98,
        slide: 0.0,
        fade: false,
    },
];
/// The core's first-frame lead: a motion's first sampled frame draws it
/// this far in (`anim::FIRST_FRAME_LEAD`).
const LEAD: Duration = Duration::from_nanos(8_333_333);
/// The panes' sizes: even, so whole device pixels at every scale drawn.
const SIZES: [[f32; 2]; 4] = [[24.0, 16.0], [40.0, 64.0], [120.0, 40.0], [200.0, 120.0]];
/// Owners mounted at most.
const OWNERS: usize = 6;
/// A drain: in the last [`DRAIN`] of every [`DRAIN_EVERY`] steps the draws
/// open no pop-up and close what the lists hold, so the table empties now
/// and then (opens outnumber closes in the other steps, which keeps it near
/// full).
const DRAIN: u64 = 64;
/// The steps from one drain's end to the next one's.
const DRAIN_EVERY: u64 = 512;
/// The window edges a window-anchored pop-up is drawn at.
const EDGES: [Edge; 9] = [
    Edge::Top,
    Edge::Bottom,
    Edge::Left,
    Edge::Right,
    Edge::TopLeft,
    Edge::TopRight,
    Edge::BottomLeft,
    Edge::BottomRight,
    Edge::Center,
];

/// Which control's preset a pop-up is drawn as.
///
/// Design 1.4 §12: each pop-up control joins the random sequence. A
/// generic pop-up's tier, hit rule, modality and resize rule are drawn
/// freely; an arm's are its control's preset
/// (`kui_widgets::popup::Popup`), which [`arm_spec`] copies and a test of
/// the crate pins against the widgets'.
///
/// What an arm adds to the model is its focus ([`Focus::Into`]): the
/// focus goes into it at its opening and back at its close, and a
/// popover closes when the focus leaves it ([`Dismiss::FOCUS_OUT`]). Its
/// other rules wait for input, which the oracle sends none of, and its
/// gap, margin and dim show in its placement row, which the model does
/// not hold (see the module doc). An arm is anchored to a window edge, and
/// a generic pop-up never declares one, so the focus is only ever an arm's
/// root or nowhere: a model node never takes it. The menu and alert
/// presets are not drawn: the alert's spec is the sheet's (its answers
/// show only with input), and the menu, a popover that blocks hits, joins
/// with the tooltip and toast presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm {
    /// Drawn freely; it keeps the focus where it is.
    Generic,
    /// A popover: [`Tier::Float`], passing presses outside it, the focus
    /// into it, closed by the focus leaving it.
    Popover,
    /// A sheet: [`Tier::Modal`] and modal, blocking, at the window's
    /// centre, the focus into it.
    Sheet,
}

impl Arm {
    /// Where the focus goes at its opening: into an arm. A new rule mounts
    /// a kept pop-up anew (`Phases::name_popup`).
    pub const fn focus(self) -> Focus {
        match self {
            Self::Generic => Focus::Keep,
            Self::Popover | Self::Sheet => Focus::Into,
        }
    }

    /// It takes the focus at its opening ([`Focus::Into`]).
    pub const fn takes_focus(self) -> bool {
        matches!(self.focus(), Focus::Into)
    }

    /// It closes when the focus leaves it ([`Dismiss::FOCUS_OUT`]).
    pub const fn focus_out(self) -> bool {
        matches!(self, Self::Popover)
    }
}

/// The spec of `arm`'s preset at `anchor`.
///
/// Its enter and exit `motions` stand in place of the theme's:
/// [`Arm::Generic`] is [`PopupSpec::new`] below its anchor. The widgets'
/// presets with no theme metrics give the same spec (a test of the crate
/// holds them equal).
#[must_use]
pub const fn arm_spec(arm: Arm, anchor: Anchor, motions: [Motion; 2]) -> PopupSpec {
    let mut spec = PopupSpec::new(anchor, Rules::new(Side::Below));
    match arm {
        Arm::Generic => {}
        Arm::Popover => {
            spec.place.gap = 4.0;
            spec.focus = Focus::Into;
            spec.dismiss = Dismiss::OUTSIDE_PRESS
                .with(Dismiss::CANCEL)
                .with(Dismiss::FOCUS_OUT)
                .with(Dismiss::KEY_ELSEWHERE);
        }
        Arm::Sheet => {
            spec.tier = Tier::Modal;
            spec.hits = Hits::Block;
            spec.modal = true;
            spec.focus = Focus::Into;
            spec.dismiss = Dismiss::CANCEL;
        }
    }
    spec.enter = motions[0];
    spec.exit = motions[1];
    spec
}

/// What a pop-up is placed against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aim {
    /// A window edge.
    Window(Edge),
    /// A model node, by key.
    Node(Key),
}

/// One pop-up as declared: flat and `Copy`, as every op is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pop {
    /// Its root's and pane's keys, when it mounts.
    pub keys: [Key; 2],
    /// Its tier.
    pub tier: Tier,
    /// [`Hits::Block`]: its root takes the pointer.
    pub block: bool,
    /// It is modal.
    pub modal: bool,
    /// [`Dismiss::RESIZE`].
    pub resize: bool,
    /// Its enter, an index into [`ENTERS`].
    pub enter: u8,
    /// Its exit, an index into [`EXITS`].
    pub exit: u8,
    /// What it is placed against.
    pub aim: Aim,
    /// Its pane's size, an index into the sizes.
    pub size: u8,
    /// Its pane owns a state, made holding this value at its mount.
    pub seed: Option<u8>,
    /// The control it is drawn as: its tier, hit rule, modality and resize
    /// rule are that control's.
    pub arm: Arm,
}

impl Pop {
    const fn enter(&self) -> Motion {
        ENTERS[self.enter as usize]
    }

    const fn exit(&self) -> Motion {
        EXITS[self.exit as usize]
    }

    /// The props its pane is bound to, with `sub` its own pop-up.
    const fn props(&self, sub: Option<Self>) -> Props {
        Props {
            size: self.size,
            sub,
            seed: self.seed,
        }
    }
}

/// One entry of an owner's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decl {
    /// Its portal key.
    pub pkey: u8,
    /// Its pop-up.
    pub pop: Pop,
    /// The pop-up declared in its content.
    pub inner: Option<Pop>,
    /// The pop-up its pane declares.
    pub sub: Option<Pop>,
}

/// An edit of an owner's list ([`Op::Portal`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// A new key, last.
    Open(Decl),
    /// Out of the list: the owner's next Build closes it.
    Close(u8),
    /// The key's pop-up declared anew.
    Respec(u8, Pop),
    /// The key's content's pop-up.
    Inner(u8, Option<Pop>),
    /// The key's pane's pop-up.
    Sub(u8, Option<Pop>),
    /// The key's entry out and a new one last, in one Build: a sheet
    /// swapped for the popover that opened it.
    Swap(u8, Decl),
}

impl Edit {
    /// Whether it may mount a pop-up.
    const fn mounts(&self) -> bool {
        !matches!(self, Self::Close(_))
    }

    /// The key of the entry it changes.
    const fn pkey(&self) -> u8 {
        match *self {
            Self::Open(decl) | Self::Swap(_, decl) => decl.pkey,
            Self::Close(pkey)
            | Self::Respec(pkey, _)
            | Self::Inner(pkey, _)
            | Self::Sub(pkey, _) => pkey,
        }
    }
}

/// A pane's props, as the model binds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Props {
    size: u8,
    sub: Option<Pop>,
    seed: Option<u8>,
}

// ---------------------------------------------------------------------
// The live side.

/// A pop-up as the live side names it: its anchor resolved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LivePop {
    pop: Pop,
    anchor: Anchor,
}

/// An owner's list entry on the live side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LiveDecl {
    pkey: u8,
    pop: LivePop,
    inner: Option<LivePop>,
    sub: Option<LivePop>,
}

/// A pop-up a Build named open: its keys, root and pane.
#[derive(Debug, Clone, Copy)]
pub(super) struct Opened {
    keys: [Key; 2],
    root: NodeId,
    pane: NodeId,
}

/// A pane's props on the live side: its own pop-up resolved.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PaneProps {
    size: u8,
    sub: Option<LivePop>,
    seed: Option<u8>,
}

kui_core::state! {
    /// A pane's owned state.
    struct PaneState {
        value: Local<u64>,
    }
}

/// `pop` with its anchor's live id.
fn resolve(pop: Pop, ids: &[Option<NodeId>]) -> Result<LivePop, String> {
    let anchor = match pop.aim {
        Aim::Window(edge) => Anchor::Window(edge),
        Aim::Node(key) => Anchor::node(
            ids.get(key as usize)
                .copied()
                .flatten()
                .ok_or_else(|| format!("portal: anchor {key} has no id"))?,
        ),
    };
    Ok(LivePop { pop, anchor })
}

/// Apply `edit` to a live owner's list, its anchors resolved by `ids`.
pub(super) fn edit_list(
    decls: &mut Vec<LiveDecl>,
    edit: Edit,
    ids: &[Option<NodeId>],
) -> Result<(), String> {
    let opt = |pop: Option<Pop>| pop.map(|pop| resolve(pop, ids)).transpose();
    let find = |decls: &[LiveDecl], pkey: u8| {
        decls
            .iter()
            .position(|decl| decl.pkey == pkey)
            .ok_or_else(|| format!("portal: no key {pkey}"))
    };
    match edit {
        Edit::Open(decl) => decls.push(LiveDecl {
            pkey: decl.pkey,
            pop: resolve(decl.pop, ids)?,
            inner: opt(decl.inner)?,
            sub: opt(decl.sub)?,
        }),
        Edit::Close(pkey) => decls.retain(|decl| decl.pkey != pkey),
        Edit::Swap(pkey, decl) => {
            decls.retain(|decl| decl.pkey != pkey);
            decls.push(LiveDecl {
                pkey: decl.pkey,
                pop: resolve(decl.pop, ids)?,
                inner: opt(decl.inner)?,
                sub: opt(decl.sub)?,
            });
        }
        Edit::Respec(pkey, pop) => {
            let at = find(decls, pkey)?;
            decls[at].pop = resolve(pop, ids)?;
        }
        Edit::Inner(pkey, inner) => {
            let at = find(decls, pkey)?;
            decls[at].inner = opt(inner)?;
        }
        Edit::Sub(pkey, sub) => {
            let at = find(decls, pkey)?;
            decls[at].sub = opt(sub)?;
        }
    }
    Ok(())
}

/// `pop`'s spec, placed against `anchor`: an arm's preset, or a generic
/// pop-up's drawn rules.
fn popup_spec(pop: &Pop, anchor: Anchor) -> PopupSpec {
    let mut spec = arm_spec(pop.arm, anchor, [pop.enter(), pop.exit()]);
    if pop.arm == Arm::Generic {
        spec.tier = pop.tier;
        spec.hits = if pop.block { Hits::Block } else { Hits::Pass };
        spec.modal = pop.modal;
        spec.dismiss = if pop.resize {
            Dismiss::RESIZE
        } else {
            Dismiss::NONE
        };
    }
    debug_assert!(
        (
            spec.tier,
            spec.hits == Hits::Block,
            spec.modal,
            spec.dismiss.contains(Dismiss::RESIZE)
        ) == (pop.tier, pop.block, pop.modal, pop.resize),
        "an arm drawn with other rules than its preset's: {pop:?}"
    );
    spec
}

/// An owner's Build: its list named in order, what each named pop-up
/// took kept in `opened`.
pub(super) fn name_decls(
    cx: &mut BuildCx<'_>,
    decls: &[LiveDecl],
    opened: &mut Vec<Opened>,
    refused: &mut Vec<String>,
) {
    opened.clear();
    cx.children(|kids| {
        for decl in decls {
            let props = PaneProps {
                size: decl.pop.pop.size,
                sub: decl.sub,
                seed: decl.pop.pop.seed,
            };
            let key = u64::from(decl.pkey);
            name_pop(kids, key, (decl.pop, props), decl.inner, (opened, refused));
        }
    });
}

/// Name `pop` as portal `key`: its root, its pane bound to `props`, and
/// `inner` declared in its content.
fn name_pop(
    kids: &mut Kids<'_>,
    key: u64,
    (pop, props): (LivePop, PaneProps),
    inner: Option<LivePop>,
    (opened, refused): (&mut Vec<Opened>, &mut Vec<String>),
) {
    let mount = MountSpec::new(NodeKind::new(POP_ROOT_KIND));
    let spec = popup_spec(&pop.pop, pop.anchor);
    match kids.portal(key, spec, mount, (), PopRoot::default) {
        Ok(Some((root, mut content))) => {
            let mut spec = MountSpec::new(NodeKind::new(PANE_KIND));
            spec.init = pop.pop.seed.is_some();
            match content.child_with(1, spec, props, Pane::default) {
                Ok(pane) => opened.push(Opened {
                    keys: pop.pop.keys,
                    root,
                    pane,
                }),
                Err(error) => refused.push(format!("the pane of portal {key}: {error}")),
            }
            if let Some(inner) = inner {
                let props = PaneProps {
                    size: inner.pop.size,
                    sub: None,
                    seed: inner.pop.seed,
                };
                name_pop(
                    &mut content,
                    INNER + key,
                    (inner, props),
                    None,
                    (opened, refused),
                );
            }
        }
        Ok(None) => {}
        Err(error) => refused.push(format!("portal {key}: {error}")),
    }
}

/// A pop-up's root: its pane measured loose under the window. It hears a
/// dismissal and changes nothing, so its owner's naming latches it.
#[derive(Default)]
pub(super) struct PopRoot {
    /// The lanes run since the last look, as bits.
    ran: Cell<u8>,
}

impl Body for PopRoot {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
        self.ran.set(self.ran.get() | 1 << BUILD);
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.ran.set(self.ran.get() | 1 << MEASURE);
        let max = cx.constraints().max;
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, Constraints::loose(max));
            child = cx.next_sibling(at);
        }
        max
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Dismiss { .. }) {
            Handled::Yes
        } else {
            Handled::No
        }
    }
}

/// A pop-up's pane: sized by its props, which its Build and Measure read;
/// its own pop-up named in its Build, which reads the state it may own.
#[derive(Default)]
pub(super) struct Pane {
    state: Option<StateId<PaneState>>,
    /// The lanes run since the last look, as bits.
    ran: Cell<u8>,
    opened: Vec<Opened>,
    refused: RefCell<Vec<String>>,
}

impl Body for Pane {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        let seed = cx
            .props::<PaneProps>()
            .and_then(|props| props.seed)
            .map_or(0, u64::from);
        self.state = cx.state(|state| PaneState {
            value: state.local(seed),
        });
    }

    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.ran.set(self.ran.get() | 1 << BUILD);
        if let Some(state) = self.state {
            let _ = rd.local(&rd.state(state).value);
        }
        let sub = rd.props::<PaneProps>().sub;
        let (opened, mut refused) = (&mut self.opened, Vec::new());
        opened.clear();
        cx.children(|kids| {
            if let Some(sub) = sub {
                let props = PaneProps {
                    size: sub.pop.size,
                    sub: None,
                    seed: sub.pop.seed,
                };
                name_pop(kids, SUB, (sub, props), None, (opened, &mut refused));
            }
        });
        self.refused.borrow_mut().extend(refused);
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let [width, height] = SIZES[usize::from(rd.props::<PaneProps>().size)];
        let max = cx.constraints().max;
        Size::new(width.min(max.width), height.min(max.height))
    }
}

/// Write `value` into the owned state of the pane `id` through a lease:
/// false when it owns none.
pub(super) fn write_owned(lease: &mut Lease<'_>, id: NodeId, value: u8) -> bool {
    let Some(state) = lease.body::<Pane>(id).and_then(|pane| pane.state) else {
        return false;
    };
    lease
        .update(state, |pane, marks| {
            pane.value.set(marks, u64::from(value));
        })
        .is_some()
}

/// The owned value of the pane `id`, if it owns a state.
fn read_owned(lease: &Lease<'_>, id: NodeId) -> Option<u64> {
    let state = lease.body::<Pane>(id)?.state?;
    Some(*lease.state(state)?.value.get(lease))
}

/// Whether `id` is a pop-up node, which no model node is.
pub(super) fn is_pop(nodes: &NodeTable, id: NodeId) -> bool {
    nodes
        .node(id)
        .is_some_and(|node| matches!(node.kind().get(), POP_ROOT_KIND | PANE_KIND))
}

/// Every pop-up the live owners and panes named open, with the refusals
/// noted since the last look.
fn opened(phases: &Phases, owners: &[NodeId]) -> (Vec<Opened>, Vec<String>) {
    let (mut found, mut refused) = (Vec::new(), Vec::new());
    let mut panes = Vec::new();
    for &id in owners {
        if let Some(leaf) = phases.body::<Leaf>(id) {
            found.extend(leaf.opened.iter().copied());
            panes.extend(leaf.opened.iter().map(|opened| opened.pane));
            refused.extend(leaf.refused.borrow_mut().drain(..));
        }
    }
    while let Some(pane) = panes.pop() {
        if let Some(body) = phases.body::<Pane>(pane) {
            found.extend(body.opened.iter().copied());
            panes.extend(body.opened.iter().map(|opened| opened.pane));
            refused.extend(body.refused.borrow_mut().drain(..));
        }
    }
    (found, refused)
}

/// The lanes `id`'s pop-up body ran since the last look, as bits.
fn take_ran(phases: &Phases, id: NodeId) -> u8 {
    phases
        .body::<PopRoot>(id)
        .map(|root| root.ran.replace(0))
        .or_else(|| phases.body::<Pane>(id).map(|pane| pane.ran.replace(0)))
        .unwrap_or(0)
}

/// After a step: the pop-up nodes the owners named are registered under
/// their keys, and those gone dropped. Returns the pop-up bodies' runs
/// and the refusals.
pub(super) fn sync(live: &mut Live) -> (BTreeSet<(Key, u8)>, Vec<String>) {
    let owners: Vec<NodeId> = live
        .ids()
        .filter(|(key, _)| !live.pop_keys.contains(key))
        .map(|(_, id)| id)
        .collect();
    let (found, mut refused) = opened(live.phases(), &owners);
    let nodes = live.nodes();
    let stale: Vec<Key> = live
        .pop_keys
        .iter()
        .copied()
        .filter(|&key| live.id_of(key).is_none_or(|id| !nodes.contains(id)))
        .collect();
    let mut fresh = Vec::new();
    for opened in &found {
        if !nodes.contains(opened.root) || live.root().keys.contains_key(&opened.root) {
            continue;
        }
        // A key a live node holds already is a conflict.
        for (key, id) in [(opened.keys[0], opened.root), (opened.keys[1], opened.pane)] {
            if let Some(held) = live
                .id_of(key)
                .filter(|&held| held != id && nodes.contains(held))
            {
                refused.push(format!("pop-up key {key}: {id:?} named, {held:?} holds it"));
            }
        }
        fresh.push(*opened);
    }
    let harness_root = live.harness.root();
    {
        let mut lease = live.harness.core_mut().lease();
        let root = lease
            .body_mut::<Root>(harness_root)
            .expect("the oracle's root");
        for &key in &stale {
            if let Some(id) = root.ids.get_mut(key as usize).and_then(Option::take) {
                root.keys.remove(&id);
            }
        }
        for opened in &fresh {
            root.register(opened.keys[0], opened.root);
            root.register(opened.keys[1], opened.pane);
        }
    }
    live.pop_ids
        .extend(fresh.iter().flat_map(|opened| [opened.root, opened.pane]));
    for key in stale {
        live.pop_keys.remove(&key);
    }
    live.pop_keys
        .extend(fresh.iter().flat_map(|opened| opened.keys));
    let phases = live.phases();
    let mut ran = BTreeSet::new();
    for &key in &live.pop_keys {
        let Some(id) = live.id_of(key) else {
            continue;
        };
        let bits = take_ran(phases, id);
        for lane in [BUILD, MEASURE] {
            if bits & (1 << lane) != 0 {
                ran.insert((key, lane));
            }
        }
    }
    (ran, refused)
}

/// Each registered pane's owned value, by key.
pub(super) fn owned_values(live: &mut Live) -> BTreeMap<Key, u64> {
    let panes: Vec<(Key, NodeId)> = live
        .pop_keys
        .iter()
        .filter_map(|&key| Some((key, live.id_of(key)?)))
        .collect();
    let lease = live.harness.core_mut().lease();
    panes
        .into_iter()
        .filter_map(|(key, id)| Some((key, read_owned(&lease, id)?)))
        .collect()
}

// ---------------------------------------------------------------------
// The model.

/// Why an entry is owed its dismissal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// A new viewport, with [`Dismiss::RESIZE`].
    Resize,
    /// Its anchor unmounted, or not shown.
    AnchorGone,
    /// A modal opened over it.
    Modal,
    /// The focus left it ([`Dismiss::FOCUS_OUT`]).
    FocusOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Life {
    Open,
    Owed(Why),
    Latched,
    Closing,
    Exiting,
}

impl Life {
    const fn fading(self) -> bool {
        matches!(self, Self::Closing | Self::Exiting)
    }
}

/// How a placement row draws its pop-up, as kui-core's: its opacity,
/// scale and slide.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    opacity: f32,
    scale: f32,
    slide: f32,
}

impl Pose {
    const REST: Self = Self {
        opacity: 1.0,
        scale: 1.0,
        slide: 0.0,
    };

    /// An enter's far end: its fade's opacity 0, its scale and slide.
    const fn away(motion: Motion) -> Self {
        Self {
            opacity: if motion.fade { 0.0 } else { 1.0 },
            scale: motion.scale,
            slide: motion.slide,
        }
    }

    fn toward(self, to: Self, u: f32) -> Self {
        if u >= 1.0 {
            return to;
        }
        let lerp = |a: f32, b: f32| a + (b - a) * u;
        Self {
            opacity: lerp(self.opacity, to.opacity),
            scale: lerp(self.scale, to.scale),
            slide: lerp(self.slide, to.slide),
        }
    }

    /// What a row shows of it: a row is written when this changes.
    fn shown(self) -> [u16; 3] {
        [
            (self.opacity * 255.0).round() as u16,
            ((1.0 - self.scale) * 8192.0).round() as u16,
            (self.slide * 64.0).round() as u16,
        ]
    }
}

/// Whether `motion` changes anything.
fn moves(motion: Motion) -> bool {
    motion.ms > 0 && (motion.fade || motion.scale < 1.0 || motion.slide > 0.0)
}

/// An enter or exit on the frame clock: its first frame, its ends, and
/// whether a frame drew its end.
#[derive(Debug, Clone, Copy)]
struct Move {
    start: Option<u64>,
    from: Pose,
    to: Pose,
    motion: Motion,
    done: bool,
}

impl Move {
    const REST: Self = Self {
        start: None,
        from: Pose::REST,
        to: Pose::REST,
        motion: Motion::NONE,
        done: true,
    };

    const fn new(motion: Motion, from: Pose, to: Pose) -> Self {
        Self {
            start: None,
            from,
            to,
            motion,
            done: false,
        }
    }

    /// Its pose `steps` frames after its first, as kui-core samples it,
    /// the curve held to 0..=1: `None` once its time is up.
    fn at(&self, steps: u64) -> Option<Pose> {
        let ms = f32::from(self.motion.ms.clamp(1, Motion::MAX_MS));
        let elapsed = Env::PANEL.period * u32::try_from(steps).unwrap_or(u32::MAX) + LEAD;
        let t = elapsed.as_secs_f32() * 1000.0 / ms;
        let u = self.motion.curve.sample(t);
        let u = if u.is_nan() { 0.0 } else { u.clamp(0.0, 1.0) };
        (t < 1.0).then(|| self.from.toward(self.to, u))
    }
}

/// One entry of the table, as kui-core's.
#[derive(Debug, Clone, Copy)]
struct Entry {
    owner: Key,
    key: u64,
    /// Its root's and pane's keys.
    keys: [Key; 2],
    /// Its root while mounted.
    root: Option<Key>,
    /// The node whose children named it.
    host: Key,
    /// Its spec as last named.
    pop: Pop,
    /// Its tier, raised by the pop-up it is declared in.
    tier: Tier,
    /// Its root's depth.
    depth: u16,
    life: Life,
    /// The sweep pass it was last named in.
    seen: u64,
    /// Waits for its opening placement.
    fresh: bool,
    placed: bool,
    /// A hide row was written: it is not drawn.
    hid: bool,
    /// The rect it was last placed against.
    anchor: Option<[f32; 4]>,
    /// The pane's size its last placement saw.
    panel: [f32; 2],
    /// Its pane's size as last measured.
    size: Option<[f32; 2]>,
    /// Its pane's props as bound.
    props: Props,
    /// Its enter while open, its exit while it fades.
    motion: Move,
    /// How its row last drew it.
    drawn: Pose,
    /// Its opening's stamp.
    opened: u64,
    /// The focus its opening placement took it from, followed back past
    /// the pop-ups then on their way out: where its close gives it back.
    ret: Option<Key>,
    /// Its opening asked the focus into it.
    took: bool,
    /// Its fade gave up the input it held (`Phases::retire_root`).
    retired: bool,
}

/// What a portal run covered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cover {
    /// Pop-ups mounted.
    pub opens: u64,
    /// Kept entries mounted anew.
    pub remounts: u64,
    /// Deliveries that latched.
    pub latches: u64,
    /// Fades as closing.
    pub closing: u64,
    /// Fades as exiting.
    pub exiting: u64,
    /// Fades evicted from a full table.
    pub evictions: u64,
    /// Owes, by reason: resize, anchor gone, modal, the focus gone out.
    pub owed: [u64; 4],
    /// Pop-ups opened in a content, and in a pane.
    pub nested: [u64; 2],
    /// Entries removed with their owner.
    pub orphans: u64,
    /// Hosted pop-ups closed at once.
    pub hosted_closes: u64,
    /// Steps that ended with an owner flag set and no entry of its open.
    pub stale_flags: u64,
    /// Fresh checks made with pop-ups open.
    pub fresh_open: u64,
    /// Owned-state writes.
    pub owned_writes: u64,
    /// Pop-ups mounted beside an exiting entry of the same key.
    pub beside_exit: u64,
    /// Fresh checks whose pop-up roots compared as sets.
    pub sets_compared: u64,
    /// Kept pop-ups mounted anew for their host: its tier changed, and it
    /// mounted again after them at their tier.
    pub hosted_remounts: [u64; 2],
    /// Builds of a flagged owner over an empty table, which sweep nothing.
    pub empty_builds: u64,
    /// Enters started.
    pub enters: u64,
    /// Exits started mid-enter, from the pose drawn.
    pub cut_enters: u64,
    /// Frames that drew an enter short of its end.
    pub enter_frames: u64,
    /// Motions ended at a frame that showed as their end before their
    /// time was up.
    pub early_ends: u64,
    /// Arms opened: popovers and sheets.
    pub arms: [u64; 2],
    /// Focus moves: into a pop-up, back to one, and to none.
    pub focus_moves: [u64; 3],
    /// Closes that asked the focus back, and those whose ask landed.
    pub restores: [u64; 2],
    /// Asks the modal trap refused: a pop-up below a modal one.
    pub trapped: u64,
    /// Focuses a modal root's mount cleared.
    pub modal_clears: u64,
    /// Fades that gave up a focus in them.
    pub retires: u64,
    /// Focuses that went with their unmounted pop-up.
    pub dropped: u64,
    /// Fresh checks put off, each once: replayed one pop-up a step, the
    /// fresh window's focus would close a popover the live window keeps
    /// open.
    pub fresh_skipped: u64,
    /// Openings whose return target was followed back past a pop-up on
    /// its way out to another node.
    pub chased: u64,
    /// Restores asked to a node below the closing pop-up, a modal one.
    pub restores_past_modal: u64,
    /// Return targets a pop-up a modal's opening closed handed on.
    pub hand_ons: u64,
}

/// The model's pop-up table, beside the [`Reference`]'s nodes.
#[derive(Debug, Clone, Default)]
pub(super) struct Pops {
    list: Vec<Entry>,
    /// Each owner's list.
    decls: BTreeMap<Key, Vec<Decl>>,
    /// The table's roots in order, the model's and the pop-ups'.
    order: Vec<Key>,
    /// Pop-up nodes in the table, each with its root (a root's itself).
    nodes: BTreeMap<Key, Key>,
    /// Nodes holding [`NodeFlags::POPUP_OWNER`].
    flagged: BTreeSet<Key>,
    /// The owners' ids in the window ([`Reference::frame_after`]).
    ids: BTreeMap<Key, NodeId>,
    pass: u64,
    stamps: u64,
    /// The viewport the anchor pass last saw.
    view: Option<[u32; 3]>,
    /// Each owned state's value, by pane.
    values: BTreeMap<Key, u8>,
    /// Model keys the batch unmounted: settled at the frame's start.
    gone: Vec<Key>,
    /// Owners whose list changed since their last Build.
    pending: BTreeSet<Key>,
    /// Panes whose owned state changed.
    dirty: BTreeSet<Key>,
    /// Panes whose Build is due this frame: (depth, stamp, pane).
    due: BTreeSet<(u16, u64, Key)>,
    /// The pop-up bodies' runs this frame.
    ran: BTreeSet<(Key, u8)>,
    /// A row written or removed this frame.
    wrote: bool,
    /// Rows the settle after the present removed: the next frame shows it.
    removing: bool,
    /// The settle after the present runs.
    after_present: bool,
    /// A pop-up node mounted or unmounted, or a pane read its state.
    touched: bool,
    /// The window asks for a frame: a dismissal to deliver, a fade, or
    /// removed rows to show.
    wants: bool,
    latched_names: u32,
    /// The frame clock, in steps.
    step: u64,
    /// The node with the focus, as kui-core's dispatch keeps it (an arm's
    /// root, or none: see [`Arm`]).
    focus: Option<Key>,
    /// The focus ask waiting (`Asked`).
    asked: Ask,
    /// A modal root mounted since the last focus check.
    modal_clear: bool,
    cover: Cover,
}

/// A focus ask waiting, as kui-core's `Asked`: the oracle sends no input
/// and no program ask, so it never clears.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Ask {
    #[default]
    No,
    /// An opening's ask into its root.
    To(Key),
    /// A close's ask back: the weakest.
    Restore(Key),
    /// A fade gave up the focus in it: weaker still.
    Retire,
}

impl Ask {
    const fn waits(self) -> bool {
        !matches!(self, Self::No)
    }
}

/// The viewport as the anchor pass compares it.
fn view_of(reference: &Reference) -> [u32; 3] {
    let max = reference.screen.root().max;
    [
        max.width.to_bits(),
        max.height.to_bits(),
        u32::from(reference.screen.halves),
    ]
}

impl Pops {
    /// Whether the table holds no pop-up, no list and no unmount to settle.
    fn idle(&self) -> bool {
        self.list.is_empty()
            && self.decls.is_empty()
            && self.gone.is_empty()
            && self.focus.is_none()
            && !self.asked.waits()
    }

    /// Whether `key` is an owner (a model node with a list).
    pub(super) fn owns(&self, key: Key) -> bool {
        self.decls.contains_key(&key)
    }

    /// Whether a pop-up root is mounted.
    pub(super) fn has_roots(&self) -> bool {
        !self.nodes.is_empty()
    }

    /// The table's roots in order.
    pub(super) fn order(&self) -> &[Key] {
        &self.order
    }

    /// The counts `Phases::popups` gives: (open, owed, latched, closing,
    /// latched names).
    pub(super) fn stats(&self) -> (u8, u8, u8, u8, u32) {
        let count = |want: fn(&Entry) -> bool| self.list.iter().filter(|e| want(e)).count() as u8;
        (
            count(|e| e.life == Life::Open),
            count(|e| matches!(e.life, Life::Owed(_))),
            count(|e| e.life == Life::Latched),
            count(|e| e.life.fading()),
            self.latched_names,
        )
    }

    /// The owned states' values, by pane.
    pub(super) const fn values(&self) -> &BTreeMap<Key, u8> {
        &self.values
    }

    /// Whether nothing is owed or fading: the fresh comparison's gate. An
    /// enter changes no node, flag or row count, so the comparison runs
    /// while one plays.
    pub(super) fn settled(&self) -> bool {
        !self.removing
            && self
                .list
                .iter()
                .all(|e| matches!(e.life, Life::Open | Life::Latched))
    }

    /// Mounted pop-up nodes and their rows: a root's placement row and its
    /// origin row; a pane has none.
    pub(super) fn count(&self) -> (usize, u32) {
        let roots = self.list.iter().filter(|e| e.root.is_some()).count();
        (roots * 2, roots as u32 * 2)
    }

    /// What the run covered.
    pub(super) const fn cover(&self) -> Cover {
        self.cover
    }

    /// A fresh check made with pop-ups open, as sets or not.
    pub(super) fn count_fresh(&mut self, sets: bool) {
        if self.list.iter().any(|e| e.life == Life::Open) {
            self.cover.fresh_open += 1;
            self.cover.sets_compared += u64::from(sets);
        }
    }

    /// The window asks for a frame.
    pub(super) const fn wants(&self) -> bool {
        self.wants
    }

    /// A row was written or removed this frame.
    pub(super) const fn wrote(&self) -> bool {
        self.wrote
    }

    /// A pop-up node mounted or unmounted, or a pane read its state.
    pub(super) const fn touched(&self) -> bool {
        self.touched
    }

    /// The pop-up bodies' runs this frame.
    pub(super) const fn ran(&self) -> &BTreeSet<(Key, u8)> {
        &self.ran
    }

    fn find(&self, owner: Key, key: u64) -> Option<usize> {
        self.list
            .iter()
            .position(|e| e.owner == owner && e.key == key && e.life != Life::Exiting)
    }

    fn by_root(&self, root: Key) -> Option<usize> {
        self.list.iter().position(|e| e.root == Some(root))
    }

    /// The pop-up root `node` lies in: none for a model node.
    fn top_of(&self, node: Key) -> Option<Key> {
        self.nodes.get(&node).copied()
    }

    /// The entry of the pop-up `node` lies in.
    fn host_entry(&self, node: Key) -> Option<usize> {
        self.top_of(node).and_then(|top| self.by_root(top))
    }

    /// Whether `node` lies in `root`'s tree logically: a pop-up's root is
    /// inside the node that declared it (`Tree::logically_in`).
    fn logically_in(&self, node: Key, root: Key) -> bool {
        let mut at = node;
        for _ in 0..=MAX_POPUPS {
            let Some(top) = self.top_of(at) else {
                return false;
            };
            if top == root {
                return true;
            }
            let Some(i) = self.by_root(top) else {
                return false;
            };
            at = self.list[i].host;
        }
        false
    }

    /// Whether entry `j` is open and declared in `root`'s tree.
    fn hosted_open(&self, j: usize, root: Key) -> bool {
        let e = &self.list[j];
        e.life == Life::Open && e.root != Some(root) && self.logically_in(e.host, root)
    }

    /// Whether `node` lies in a fading pop-up's root.
    fn in_fading_root(&self, node: Key) -> bool {
        self.host_entry(node)
            .is_some_and(|i| self.list[i].life.fading())
    }

    /// Whether entry `i`, closing now, plays an exit.
    fn will_fade(&self, i: usize) -> bool {
        self.exit_of(i).is_some()
    }

    /// The exit entry `i` plays, closing now, as kui-core plans it: from
    /// the pose drawn, never nearer rest than it, for the share of its
    /// length left; none when nothing is drawn or nothing is left.
    fn exit_of(&self, i: usize) -> Option<Move> {
        let e = &self.list[i];
        let (exit, from) = (e.pop.exit(), e.drawn);
        if !moves(exit) || !e.placed || e.hid || from.shown()[0] == 0 {
            return None;
        }
        let to = Pose {
            opacity: if exit.fade { 0.0 } else { from.opacity },
            scale: exit.scale.min(from.scale),
            slide: exit.slide.max(from.slide),
        };
        let mut share = 0.0_f32;
        if exit.fade {
            share = share.max(from.opacity);
        }
        if exit.scale < 1.0 {
            share = share.max((from.scale - exit.scale) / (1.0 - exit.scale));
        }
        if exit.slide > 0.0 {
            share = share.max((exit.slide - from.slide) / exit.slide);
        }
        let ms = (f32::from(exit.ms) * share.min(1.0)).ceil() as u16;
        (ms > 0).then(|| Move::new(Motion { ms, ..exit }, from, to))
    }

    /// Owe entry `i` its dismissal for `why`, and the open pop-ups
    /// declared in its tree with it.
    fn owe(&mut self, i: usize, why: Why) {
        if self.list[i].life != Life::Open {
            return;
        }
        self.list[i].life = Life::Owed(why);
        self.cover.owed[why as usize] += 1;
        let Some(root) = self.list[i].root else {
            return;
        };
        for j in 0..self.list.len() {
            if self.hosted_open(j, root) {
                self.owe(j, why);
            }
        }
    }

    /// Entry `i` starts its exit as `life`, from the pose drawn, its input
    /// given up already when `retired` (a dismissal's); the pop-ups
    /// declared in its tree close with it.
    fn start_fade(&mut self, i: usize, life: Life, retired: bool) {
        let exit = self.exit_of(i).unwrap_or(Move::REST);
        let e = &mut self.list[i];
        e.life = life;
        e.retired = retired;
        self.cover.cut_enters += u64::from(!e.motion.done);
        e.motion = exit;
        if life == Life::Closing {
            self.cover.closing += 1;
        } else {
            self.cover.exiting += 1;
        }
        if let Some(root) = self.list[i].root {
            self.close_hosted(root);
        }
    }

    /// The open pop-ups declared in `root`'s tree close: each fades as
    /// exiting, or goes at once.
    fn close_hosted(&mut self, root: Key) {
        loop {
            let Some(j) = (0..self.list.len()).find(|&j| self.hosted_open(j, root)) else {
                return;
            };
            if self.will_fade(j) {
                self.start_fade(j, Life::Exiting, false);
                continue;
            }
            let e = self.list.remove(j);
            self.cover.hosted_closes += 1;
            if let Some(inner) = e.root {
                self.close_hosted(inner);
                self.unmount_root(inner);
            }
        }
    }

    /// Unmount `root` and its pane; the pop-ups the pane owns go with it.
    fn unmount_root(&mut self, root: Key) {
        let pane = self
            .nodes
            .iter()
            .find(|&(&node, &top)| top == root && node != root)
            .map(|(&node, _)| node);
        self.nodes.retain(|_, top| *top != root);
        self.order.retain(|&key| key != root);
        if self.after_present {
            self.removing = true;
        } else {
            self.wrote = true;
        }
        self.touched = true;
        let Some(pane) = pane else {
            return;
        };
        self.values.remove(&pane);
        self.flagged.remove(&pane);
        self.dirty.remove(&pane);
        self.due.retain(|&(_, _, due)| due != pane);
        while let Some(i) = self.list.iter().position(|e| e.owner == pane) {
            let e = self.list.remove(i);
            self.cover.orphans += 1;
            if let Some(root) = e.root {
                self.unmount_root(root);
            }
        }
    }

    /// Mount `owner`'s new pop-up `key`, named in `host`'s children, its
    /// root at `depth`: the oldest fade evicted from a full table.
    fn mount(
        &mut self,
        (owner, host): (Key, Key),
        key: u64,
        (pop, props): (Pop, Props),
        depth: u16,
    ) -> Option<Key> {
        if self.list.len() >= MAX_POPUPS
            && let Some(j) = self.list.iter().position(|e| e.life == Life::Exiting)
        {
            let e = self.list.remove(j);
            self.cover.evictions += 1;
            if let Some(root) = e.root {
                self.unmount_root(root);
            }
        }
        // The draws keep room; a full table would stop a debug build.
        if self.list.len() >= MAX_POPUPS {
            return None;
        }
        if self
            .list
            .iter()
            .any(|e| e.owner == owner && e.key == key && e.life == Life::Exiting)
        {
            self.cover.beside_exit += 1;
        }
        let tier = self
            .host_entry(host)
            .map_or(pop.tier, |j| self.list[j].tier.max(pop.tier));
        let at = self
            .order
            .iter()
            .position(|&root| self.by_root(root).is_some_and(|j| self.list[j].tier > tier))
            .unwrap_or(self.order.len());
        let [root, pane] = pop.keys;
        self.order.insert(at, root);
        self.nodes.insert(root, root);
        self.nodes.insert(pane, root);
        let new = self.list.len();
        self.stamps += 1;
        self.list.push(Entry {
            owner,
            key,
            keys: pop.keys,
            root: Some(root),
            host,
            pop,
            tier,
            depth,
            life: Life::Open,
            seen: self.pass,
            fresh: true,
            placed: false,
            hid: false,
            anchor: None,
            panel: [0.0; 2],
            size: None,
            props,
            motion: Move::REST,
            drawn: Pose::REST,
            opened: self.stamps,
            ret: None,
            took: false,
            retired: false,
        });
        if let Some(seed) = pop.seed {
            self.values.insert(pane, seed);
        }
        match pop.arm {
            Arm::Generic => {}
            Arm::Popover => self.cover.arms[0] += 1,
            Arm::Sheet => self.cover.arms[1] += 1,
        }
        // Its mount clears a focus below it at the next focus check.
        self.modal_clear |= pop.modal;
        if pop.modal {
            for i in 0..new {
                let e = self.list[i];
                if e.life == Life::Open
                    && e.pop.tier == Tier::Float
                    && let Some(float) = e.root
                    && !self.logically_in(host, float)
                {
                    self.owe(i, Why::Modal);
                }
            }
        }
        self.flagged.insert(owner);
        self.ran
            .extend([(root, BUILD), (root, MEASURE), (pane, BUILD)]);
        self.due.insert((depth + 1, self.stamps, pane));
        self.wrote = true;
        self.touched = true;
        self.cover.opens += 1;
        Some(root)
    }

    /// `owner`'s pop-up `key` named in `host`'s children with `pop`, its
    /// root at `depth` (`Kids::portal`): kept, mounted anew or closed. A
    /// new tier, hit rule, modality or focus rule mounts it anew, as
    /// `Phases::name_popup` does. Returns its root when it is open, for
    /// its content.
    fn name(
        &mut self,
        (owner, host): (Key, Key),
        key: u64,
        (pop, props): (Pop, Props),
        depth: u16,
    ) -> Option<Key> {
        if self.in_fading_root(host) {
            return None;
        }
        let Some(i) = self.find(owner, key) else {
            return self.mount((owner, host), key, (pop, props), depth);
        };
        let host_at = self.host_entry(host);
        let raised = host_at.map_or(pop.tier, |j| self.list[j].tier.max(pop.tier));
        let under = host_at.is_some_and(|j| j > i && self.list[j].tier == self.list[i].tier);
        self.list[i].seen = self.pass;
        let e = self.list[i];
        let Some(root) = e.root.filter(|_| e.life == Life::Open) else {
            self.latched_names += 1;
            return None;
        };
        if e.pop.tier != pop.tier
            || e.tier != raised
            || under
            || e.pop.block != pop.block
            || e.pop.modal != pop.modal
            || e.pop.arm.focus() != pop.arm.focus()
        {
            self.list.remove(i);
            self.cover.remounts += 1;
            self.cover.hosted_remounts[0] += u64::from(e.pop.tier == pop.tier && e.tier != raised);
            self.cover.hosted_remounts[1] += u64::from(under);
            self.unmount_root(root);
            return self.mount((owner, host), key, (pop, props), depth);
        }
        let e = &mut self.list[i];
        e.host = host;
        e.fresh |= e.pop.aim != pop.aim;
        e.pop = pop;
        if e.props != props {
            e.props = props;
            let due = (e.depth + 1, e.opened, e.keys[1]);
            self.due.insert(due);
        }
        Some(root)
    }

    /// The sweep after `owner`'s Build: the pop-ups it did not name close
    /// (`Phases::sweep_popups`), and its flag goes with its last entry. It
    /// runs only while the table holds an entry, so a flag outlives the
    /// last entry's exit until a sweep runs.
    fn sweep(&mut self, owner: Key) {
        if !self.flagged.contains(&owner) {
            return;
        }
        if self.list.is_empty() {
            self.cover.empty_builds += 1;
            return;
        }
        let pass = self.pass;
        self.pass += 1;
        while let Some(i) = self
            .list
            .iter()
            .position(|e| e.owner == owner && e.seen != pass && e.life != Life::Exiting)
        {
            let e = self.list[i];
            if e.life == Life::Closing {
                self.list[i].life = Life::Exiting;
                continue;
            }
            let root = e.root.filter(|_| e.life != Life::Latched);
            if let Some(root) = root {
                // A modal's opening closed it: what it took is below that
                // modal, and it gives nothing back.
                let gives = e.life != Life::Owed(Why::Modal);
                if gives {
                    self.restore_focus(i, root);
                }
                if self.will_fade(i) {
                    self.start_fade(i, Life::Exiting, false);
                    continue;
                }
                if !gives {
                    self.hand_on(root, e.ret);
                }
            }
            self.list.remove(i);
            if let Some(root) = root {
                self.close_hosted(root);
                self.unmount_root(root);
            }
        }
        if !self.list.iter().any(|e| e.owner == owner) {
            self.flagged.remove(&owner);
        }
    }

    /// The dispatch, after kui-app's re-test: fades drawn to their end
    /// unmount, then each owed dismissal is delivered in table order (the
    /// pop-up asks the focus back, then fades and gives up its input, or is
    /// latched and unmounts), then the fades done settle again. The focus
    /// ask waiting is taken after each of the three.
    fn dispatch(&mut self) {
        self.retire_fading();
        self.settle_done();
        self.take_asked();
        let delivers = self.list.iter().any(|e| matches!(e.life, Life::Owed(_)));
        while let Some(i) = self
            .list
            .iter()
            .position(|e| matches!(e.life, Life::Owed(_)))
        {
            let root = self.list[i].root;
            if let Some(root) = root
                && self.list[i].life != Life::Owed(Why::Modal)
            {
                self.restore_focus(i, root);
            }
            if let Some(root) = root.filter(|_| self.will_fade(i)) {
                self.start_fade(i, Life::Closing, true);
                self.retire(root);
                continue;
            }
            self.list[i].life = Life::Latched;
            self.list[i].root = None;
            self.cover.latches += 1;
            if let Some(root) = root {
                self.close_hosted(root);
                self.unmount_root(root);
            }
        }
        if delivers {
            self.take_asked();
        }
        self.retire_fading();
        self.settle_done();
        self.take_asked();
    }

    /// Each fade a frame drew to its end: a closing one latches, an
    /// exiting one goes, and its root unmounts.
    fn settle_done(&mut self) {
        while let Some(i) = self
            .list
            .iter()
            .position(|e| e.life.fading() && e.motion.done)
        {
            let root = self.list[i].root.take();
            if self.list[i].life == Life::Closing {
                self.list[i].life = Life::Latched;
            } else {
                self.list.remove(i);
            }
            if let Some(root) = root {
                self.unmount_root(root);
            }
        }
    }

    /// The batch's unmounts settled: an open pop-up whose anchor went is
    /// owed, and an owner's pop-ups go with it.
    fn settle_gone(&mut self) {
        let gone: BTreeSet<Key> = std::mem::take(&mut self.gone).into_iter().collect();
        if gone.is_empty() {
            return;
        }
        for i in 0..self.list.len() {
            if self.list[i].life == Life::Open
                && let Aim::Node(anchor) = self.list[i].pop.aim
                && gone.contains(&anchor)
            {
                self.owe(i, Why::AnchorGone);
            }
        }
        while let Some(i) = self.list.iter().position(|e| gone.contains(&e.owner)) {
            let e = self.list.remove(i);
            self.cover.orphans += 1;
            if let Some(root) = e.root {
                self.unmount_root(root);
            }
        }
        for owner in &gone {
            self.flagged.remove(owner);
        }
    }

    /// `owner`'s Build, its pop-up roots at `depth`: its list named, then
    /// its sweep.
    fn build_owner(&mut self, owner: Key, depth: u16) {
        self.pending.remove(&owner);
        let decls = self.decls.get(&owner).cloned().unwrap_or_default();
        for decl in decls {
            let pkey = u64::from(decl.pkey);
            let named = (decl.pop, decl.pop.props(decl.sub));
            if let Some(root) = self.name((owner, owner), pkey, named, depth)
                && let Some(inner) = decl.inner
            {
                let new = self.find(owner, INNER + pkey).is_none();
                let named = (inner, inner.props(None));
                if self
                    .name((owner, root), INNER + pkey, named, depth)
                    .is_some()
                    && new
                {
                    self.cover.nested[0] += 1;
                }
            }
        }
        self.sweep(owner);
    }

    /// The Builds of a round, owners' and due panes', shallowest first, as
    /// the window's Build heap pops them: an owner's pane is deeper than it,
    /// so a pane its Build makes due slots in after it. At one depth, owners
    /// go first (the draws keep a modal off a shared depth), in the order
    /// of their ids: an owner whose flag outlived its last pop-up keeps it
    /// if it builds before the one that opens into the empty table.
    fn build_round(&mut self, mut owners: BTreeSet<(u16, Option<NodeId>, Key)>) {
        loop {
            let pane = self.due.first().map(|&(depth, ..)| depth);
            match (owners.first().copied(), pane) {
                (None, None) => return,
                (Some((depth, _, owner)), pane) if pane.is_none_or(|pane| depth <= pane) => {
                    owners.pop_first();
                    self.build_owner(owner, depth + 1);
                }
                _ => {
                    let (_, _, pane) = self.due.pop_first().expect("a pane is due");
                    self.build_pane(pane);
                }
            }
        }
    }

    /// Pane `pane`'s Build: its own pop-up named, then its sweep.
    fn build_pane(&mut self, pane: Key) {
        self.dirty.remove(&pane);
        let Some(e) = self
            .list
            .iter()
            .find(|e| e.root.is_some() && e.keys[1] == pane)
            .copied()
        else {
            return;
        };
        self.ran.insert((pane, BUILD));
        self.touched |= self.values.contains_key(&pane);
        if let Some(sub) = e.props.sub {
            let new = self.find(pane, SUB).is_none();
            let named = (sub, sub.props(None));
            if self.name((pane, pane), SUB, named, e.depth + 2).is_some() && new {
                self.cover.nested[1] += 1;
            }
        }
        self.sweep(pane);
    }

    /// The panes measured this frame: a new size measures the root again,
    /// as a new viewport measures every root.
    fn measure(&mut self, max: Size, roots_marked: bool) {
        for e in &mut self.list {
            let Some(root) = e.root else {
                continue;
            };
            let [width, height] = SIZES[usize::from(e.props.size)];
            let size = [width.min(max.width), height.min(max.height)];
            let Some(was) = e.size.replace(size) else {
                continue;
            };
            if roots_marked || was != size {
                self.ran.insert((root, MEASURE));
            }
        }
    }

    /// Placed: its row written (an equal row too), what it was placed
    /// against kept.
    fn put(&mut self, i: usize, anchor: [f32; 4]) {
        let e = &mut self.list[i];
        self.wrote = true;
        e.placed = true;
        e.anchor = Some(anchor);
        e.panel = e.size.unwrap_or_default();
    }

    /// Open pop-up `e` opened again ([`Reference::replay_pops`]), unless
    /// its host is still to open: then it waits for its host, and the pop-ups
    /// waiting for it open right after it.
    fn replay_one<'a>(&self, e: &'a Entry, open: &[&'a Entry], replay: &mut Replay<'a>) {
        if let Some(top) = self.top_of(e.host)
            && let Some(host) = open.iter().find(|h| h.root == Some(top))
            && !replay.done.contains(&host.opened)
        {
            // Only a pop-up of a higher own tier than its host is kept when
            // the host mounts again, so it is never a float. Nor a modal:
            // the draws never re-declare an entry whose content holds one.
            assert!(
                !e.pop.modal && e.pop.tier != Tier::Float,
                "a pop-up older than its host is a float or a modal: {e:?}"
            );
            replay.faithful = false;
            replay.waiting.entry(host.opened).or_default().push(e);
            return;
        }
        replay.done.insert(e.opened);
        let pop = Pop {
            keys: e.keys,
            seed: self.values.get(&e.keys[1]).copied(),
            ..e.pop
        };
        let op = if self.decls.contains_key(&e.owner) && e.key < INNER {
            Op::Portal {
                owner: e.owner,
                edit: Edit::Open(Decl {
                    pkey: e.key as u8,
                    pop,
                    inner: None,
                    sub: None,
                }),
            }
        } else if self.decls.contains_key(&e.owner) {
            Op::Portal {
                owner: e.owner,
                edit: Edit::Inner((e.key - INNER) as u8, Some(pop)),
            }
        } else {
            // A pane's: its entry's owner and key.
            let Some(outer) = self
                .list
                .iter()
                .find(|o| o.root.is_some() && o.keys[1] == e.owner)
            else {
                return;
            };
            Op::Portal {
                owner: outer.owner,
                edit: Edit::Sub(outer.key as u8, Some(pop)),
            }
        };
        replay.ops.push(op);
        replay.played.push(e);
        for hosted in replay.waiting.remove(&e.opened).unwrap_or_default() {
            self.replay_one(hosted, open, replay);
        }
    }
}

/// The fresh window's replay as it is built ([`Reference::replay_pops`]).
#[derive(Default)]
struct Replay<'a> {
    /// The ops, one step each.
    ops: Vec<Op>,
    /// The pop-ups the ops open, in their order.
    played: Vec<&'a Entry>,
    /// The pop-ups opened, by opening stamp.
    done: BTreeSet<u64>,
    /// The pop-ups waiting for a host to open, by the host's stamp.
    waiting: BTreeMap<u64, Vec<&'a Entry>>,
    /// Whether the ops follow the opening order.
    faithful: bool,
}

// ---------------------------------------------------------------------
// The model's hooks, on the reference.

impl Reference {
    /// `aim`'s rect in the window, as `Tree::anchor_rect` finds a node's:
    /// `None` when its node is not laid out, or when the part its own rect
    /// and every ancestor's leave is empty (a model parent offsets its
    /// children by nothing). A window edge's is the window's.
    fn target(&self, aim: Aim) -> Option<[f32; 4]> {
        let Aim::Node(key) = aim else {
            let view = self.screen.root().max;
            return Some([0.0, 0.0, view.width, view.height]);
        };
        let node = self.nodes.get(key as usize)?.as_ref()?;
        if node.hidden {
            return None;
        }
        let [_, _, width, height] = self.layout.get(&key)?.rect;
        let mut full = [0.0, 0.0, width, height];
        let mut seen = full;
        clip(&mut seen, width, height);
        let mut at = key;
        loop {
            let [dx, dy, ..] = self.rect(at);
            shift(&mut full, dx, dy);
            shift(&mut seen, dx, dy);
            let Some(parent) = self.node(at).parent else {
                break;
            };
            let [_, _, pw, ph] = self.rect(parent);
            clip(&mut seen, pw, ph);
            at = parent;
        }
        let open = |lo: f32, hi: f32, point: bool| if point { lo <= hi } else { lo < hi };
        (open(seen[0], seen[2], width <= 0.0) && open(seen[1], seen[3], height <= 0.0)).then_some([
            full[0],
            full[1],
            full[2] - full[0],
            full[3] - full[1],
        ])
    }

    /// The frame's start: the dispatch, then the batch's unmounts settled
    /// and the panes whose state changed due.
    pub(super) fn pops_begin(&mut self) {
        let pops = &mut self.pops;
        pops.step += 1;
        pops.ran.clear();
        pops.wrote = std::mem::take(&mut pops.removing);
        (pops.touched, pops.wants) = (false, false);
        if pops.idle() {
            return;
        }
        pops.dispatch();
        pops.settle_gone();
        let dirty: Vec<Key> = pops.dirty.iter().copied().collect();
        for pane in dirty {
            if let Some(e) = pops
                .list
                .iter()
                .find(|e| e.root.is_some() && e.keys[1] == pane)
            {
                let due = (e.depth + 1, e.opened, pane);
                pops.due.insert(due);
            }
        }
    }

    /// The model's frame, after `live` stepped: the owners at one depth
    /// build in the order of their ids there ([`Pops::build_round`]).
    pub(super) fn frame_after(&mut self, live: &Live) -> BTreeSet<(Key, u8)> {
        let owners = self.pops.decls.keys();
        self.pops.ids = owners
            .filter_map(|&key| Some((key, live.id_of(key)?)))
            .collect();
        self.frame()
    }

    /// After a Build round over `runs`: each owner among them names its
    /// list and each pane due builds, shallowest first.
    pub(super) fn pops_build(&mut self, runs: &[Key]) {
        if self.pops.idle() {
            return;
        }
        let owners = runs
            .iter()
            .copied()
            .filter(|&key| self.pops.owns(key))
            .map(|key| (self.node(key).depth, self.pops.ids.get(&key).copied(), key))
            .collect();
        self.pops.build_round(owners);
    }

    /// After the layout rounds: the panes measured.
    pub(super) fn pops_measure(&mut self) {
        let max = self.screen.root().max;
        self.pops.measure(max, self.roots_marked);
    }

    /// The Place→Paint boundary: each pop-up opened or re-declared with
    /// another anchor is placed, or owed when its anchor is not shown.
    pub(super) fn pops_place(&mut self) {
        if !self
            .pops
            .list
            .iter()
            .any(|e| e.life == Life::Open && e.fresh)
        {
            return;
        }
        let view = view_of(self);
        self.pops.view.get_or_insert(view);
        for i in 0..self.pops.list.len() {
            let e = &mut self.pops.list[i];
            if !std::mem::take(&mut e.fresh) || e.life != Life::Open || e.root.is_none() {
                continue;
            }
            let (aim, enter, opening) = (e.pop.aim, e.pop.enter(), !e.placed);
            let Some(anchor) = self.target(aim) else {
                self.pops.owe(i, Why::AnchorGone);
                continue;
            };
            // Its enter starts at its opening placement.
            if opening && moves(enter) {
                let from = Pose::away(enter);
                let e = &mut self.pops.list[i];
                e.motion = Move::new(enter, from, Pose::REST);
                e.drawn = from;
                self.pops.cover.enters += 1;
            }
            self.pops.put(i, anchor);
            if opening {
                self.pops.open_focus(i);
            }
        }
    }

    /// After Props: the anchor pass, the hide rows and the fades; then the
    /// settle after the present, and whether the window asks for a frame.
    pub(super) fn pops_end(&mut self) {
        if self.pops.idle() {
            return;
        }
        let full = self.full;
        if self.pops.list.iter().any(|e| e.life == Life::Open) {
            let view = view_of(self);
            let new_view = self.pops.view != Some(view);
            for i in 0..self.pops.list.len() {
                let e = self.pops.list[i];
                if e.life != Life::Open || e.root.is_none() {
                    continue;
                }
                let Some(anchor) = self.target(e.pop.aim) else {
                    self.pops.owe(i, Why::AnchorGone);
                    continue;
                };
                let panel = e.size.unwrap_or_default();
                if Some(anchor) != e.anchor || new_view || panel != e.panel || !e.placed || full {
                    self.pops.put(i, anchor);
                }
            }
            self.pops.view = Some(view);
        }
        let stale = !self.stale_owners().is_empty();
        let pops = &mut self.pops;
        for i in 0..pops.list.len() {
            let e = pops.list[i];
            if !matches!(e.life, Life::Owed(_)) || e.root.is_none() {
                continue;
            }
            let fades = pops.will_fade(i);
            if (e.hid || fades) && !full {
                continue;
            }
            pops.wrote = true;
            pops.list[i].hid = !fades;
        }
        let step = pops.step;
        for e in &mut pops.list {
            let entering = e.life == Life::Open && !e.motion.done;
            let fading = e.life.fading();
            if !(entering || fading) || (e.motion.done && !full) || e.root.is_none() {
                continue;
            }
            let end = if fading {
                Pose {
                    opacity: 0.0,
                    ..e.motion.to
                }
            } else {
                e.motion.to
            };
            let mut pose = if e.motion.done {
                end
            } else {
                let start = *e.motion.start.get_or_insert(step);
                e.motion.at(step - start).unwrap_or(end)
            };
            // A pose that shows as its end is its end.
            if pose != end && pose.shown() == end.shown() {
                pose = end;
                pops.cover.early_ends += 1;
            }
            e.motion.done |= pose == end;
            pops.cover.enter_frames += u64::from(entering && !e.motion.done);
            // The row is written, and shows the pose, when what it shows
            // changes, at an end it does not show exactly, or in a FULL
            // frame.
            if full || pose.shown() != e.drawn.shown() || (pose == end && pose != e.drawn) {
                pops.wrote = true;
                e.drawn = pose;
            }
            if entering && e.motion.done {
                e.motion = Move::REST;
            }
        }
        // The re-test after the present: the fades retire and those done
        // unmount, the ask waiting lands, then the full path's focus
        // checks, and the ask again.
        pops.after_present = true;
        pops.retire_fading();
        pops.settle_done();
        pops.after_present = false;
        pops.take_asked();
        pops.check_live();
        pops.take_asked();
        // A body unmounted after the present is gone before its runs are
        // looked at.
        let nodes = &pops.nodes;
        pops.ran.retain(|(key, _)| nodes.contains_key(key));
        pops.wants = pops.removing
            || pops.list.iter().any(|e| match e.life {
                Life::Owed(_) => true,
                Life::Open => !e.motion.done,
                _ => e.life.fading() && !e.motion.done,
            });
        pops.cover.stale_flags += u64::from(stale);
    }

    /// The batch unmounted `removed`: settled at the next frame's start.
    pub(super) fn pops_unmounted(&mut self, removed: &[Key]) {
        let pops = &mut self.pops;
        pops.order.retain(|key| !removed.contains(key));
        if pops.idle() {
            return;
        }
        for key in removed {
            pops.decls.remove(key);
            pops.pending.remove(key);
        }
        pops.gone.extend_from_slice(removed);
    }

    /// A model node mounted: an owner's list starts empty, and a root
    /// takes its place among the table's roots.
    pub(super) fn pops_mounted(&mut self, key: Key, parent: Option<Key>, at: Place, kind: u16) {
        if kind == OWNER_KIND {
            self.pops.decls.insert(key, Vec::new());
        }
        if parent.is_none() {
            self.place_root(key, at);
        }
    }

    /// A model root takes its place `at` among the table's roots.
    pub(super) fn place_root(&mut self, key: Key, at: Place) {
        let order = &mut self.pops.order;
        order.retain(|&root| root != key);
        let index = Self::index(order, at);
        order.insert(index, key);
    }

    /// [`Op::Portal`]: the list edited, its keys reserved, its owner's
    /// Build marked.
    pub(super) fn edit_portal(&mut self, owner: Key, edit: Edit) {
        let reserved = match edit {
            Edit::Open(decl) | Edit::Swap(_, decl) => [Some(decl.pop), decl.inner, decl.sub]
                .into_iter()
                .flatten()
                .flat_map(|pop| pop.keys)
                .max(),
            Edit::Respec(_, pop) | Edit::Inner(_, Some(pop)) | Edit::Sub(_, Some(pop)) => {
                pop.keys.into_iter().max()
            }
            Edit::Close(_) | Edit::Inner(_, None) | Edit::Sub(_, None) => None,
        };
        if let Some(last) = reserved
            && self.nodes.len() <= last as usize
        {
            self.nodes.resize(last as usize + 1, None);
        }
        let decls = self.pops.decls.entry(owner).or_default();
        match edit {
            Edit::Open(decl) => decls.push(decl),
            Edit::Close(pkey) => decls.retain(|decl| decl.pkey != pkey),
            Edit::Swap(pkey, new) => {
                decls.retain(|decl| decl.pkey != pkey);
                decls.push(new);
            }
            Edit::Respec(pkey, pop) => {
                for decl in decls.iter_mut().filter(|decl| decl.pkey == pkey) {
                    decl.pop = pop;
                }
            }
            Edit::Inner(pkey, inner) => {
                for decl in decls.iter_mut().filter(|decl| decl.pkey == pkey) {
                    decl.inner = inner;
                }
            }
            Edit::Sub(pkey, sub) => {
                for decl in decls.iter_mut().filter(|decl| decl.pkey == pkey) {
                    decl.sub = sub;
                }
            }
        }
        self.pops.pending.insert(owner);
        self.due.insert((owner, BUILD));
    }

    /// [`Op::Owned`]: the pane's state written; a new value builds it.
    pub(super) fn write_owned(&mut self, pane: Key, value: u8) {
        let pops = &mut self.pops;
        pops.cover.owned_writes += 1;
        if let Some(held) = pops.values.get_mut(&pane)
            && *held != value
        {
            *held = value;
            pops.dirty.insert(pane);
        }
    }

    /// A new viewport: each open pop-up with [`Dismiss::RESIZE`] is owed
    /// at once.
    pub(super) fn pops_resized(&mut self) {
        let pops = &mut self.pops;
        for i in 0..pops.list.len() {
            if pops.list[i].life == Life::Open && pops.list[i].pop.resize {
                pops.owe(i, Why::Resize);
            }
        }
    }

    /// The flags a model node takes from the table.
    pub(super) fn pop_flags(&self, key: Key) -> NodeFlags {
        let pops = &self.pops;
        let mut flags = NodeFlags::NONE;
        if pops.flagged.contains(&key) {
            flags.insert(NodeFlags::POPUP_OWNER);
        }
        if pops
            .list
            .iter()
            .any(|e| matches!(e.life, Life::Open | Life::Owed(_)) && e.pop.aim == Aim::Node(key))
        {
            flags.insert(NodeFlags::POPUP_ANCHOR);
        }
        flags
    }

    /// The pop-up nodes, projected into `nodes`.
    pub(super) fn project_pops(&self, nodes: &mut BTreeMap<Key, Projected>) {
        let pops = &self.pops;
        for e in &pops.list {
            let Some(root) = e.root else {
                continue;
            };
            let pane = e.keys[1];
            let mut flags = NodeFlags::OVERLAY | NodeFlags::ORIGIN;
            if e.pop.block || e.pop.modal {
                flags.insert(NodeFlags::POINTER);
            }
            if e.pop.modal {
                flags.insert(NodeFlags::MODAL | NodeFlags::KEYS);
            }
            if e.pop.arm.takes_focus() {
                // It takes the focus when its content cannot, and is no
                // Tab stop.
                flags.insert(NodeFlags::FOCUSABLE | NodeFlags::IN_SCOPE);
            }
            if e.life != Life::Open {
                flags.insert(NodeFlags::INERT);
            }
            nodes.insert(
                root,
                Projected {
                    parent: None,
                    children: vec![pane],
                    depth: e.depth,
                    kind: NodeKind::new(POP_ROOT_KIND),
                    flags,
                    reserve: RecordReserve::default(),
                    rows: 1,
                    origin: true,
                },
            );
            let mut flags = NodeFlags::OVERLAY;
            if pops.values.contains_key(&pane) {
                flags.insert(NodeFlags::OWNS_STATE);
            }
            if pops.flagged.contains(&pane) {
                flags.insert(NodeFlags::POPUP_OWNER);
            }
            nodes.insert(
                pane,
                Projected {
                    parent: Some(root),
                    children: Vec::new(),
                    depth: e.depth + 1,
                    kind: NodeKind::new(PANE_KIND),
                    flags,
                    reserve: RecordReserve::default(),
                    rows: 0,
                    origin: false,
                },
            );
        }
    }

    /// Whether `root` is a pop-up's root.
    pub(super) fn pop_root(&self, root: Key) -> bool {
        self.pops.by_root(root).is_some()
    }

    /// The hit pop-up root `root` takes at `at`: an open one that blocks
    /// the pointer takes every point in the window, an inert one none.
    pub(super) fn pop_hit(&self, root: Key, at: Point) -> Option<Key> {
        let e = &self.pops.list[self.pops.by_root(root)?];
        let view = self.screen.root().max;
        let inside = at.x >= 0.0 && at.x < view.width && at.y >= 0.0 && at.y < view.height;
        (e.life == Life::Open && (e.pop.block || e.pop.modal) && inside).then_some(root)
    }

    /// The first pop-up node whose rect differs from the model's, if one
    /// does: a root's is the window's, a pane's its size.
    pub(super) fn pop_rects_differ(&self, rects: &BTreeMap<Key, [f32; 4]>) -> Option<String> {
        let view = self.screen.root().max;
        let pops = &self.pops;
        rects.iter().find_map(|(&key, &rect)| {
            let top = pops.top_of(key)?;
            let want = if top == key {
                [0.0, 0.0, view.width, view.height]
            } else {
                let Some([width, height]) = pops.by_root(top).and_then(|i| pops.list[i].size)
                else {
                    return Some(format!(
                        "pop-up node {key} is laid out; the model has no size"
                    ));
                };
                [0.0, 0.0, width, height]
            };
            (rect != want)
                .then(|| format!("pop-up node {key}'s rect {rect:?}, the model's {want:?}"))
        })
    }

    /// Nodes whose `POPUP_OWNER` is stale: no entry of theirs is open (a
    /// fresh window declares the open ones only).
    pub(super) fn stale_owners(&self) -> BTreeSet<Key> {
        let pops = &self.pops;
        pops.flagged
            .iter()
            .copied()
            .filter(|&owner| {
                !pops
                    .list
                    .iter()
                    .any(|e| e.owner == owner && e.life == Life::Open)
            })
            .collect()
    }

    /// Whether `key` is a pop-up node in the table.
    pub(super) fn holds_pop(&self, key: Key) -> bool {
        self.pops.nodes.contains_key(&key)
    }

    /// The ops that open the open pop-ups again in a fresh window, one
    /// step each, in opening order, each owned state seeded with its value
    /// now; and whether that order is the opening order. A pop-up opened
    /// before its host (a host mounted again keeps a pop-up of a higher
    /// tier) waits for it, so no host opens earlier than it did.
    pub(super) fn replay_pops(&self) -> (Vec<Op>, bool) {
        let replay = self.replay();
        (replay.ops, replay.faithful)
    }

    /// Whether a fresh window's replay ([`Self::replay_pops`]) would move
    /// the focus out of a popover the live window keeps open, which would
    /// close it there ([`Pops::replay_refocuses`]): the fresh comparison is
    /// not made, and counted ([`Cover::fresh_skipped`]).
    pub(super) fn fresh_refocuses(&self) -> bool {
        self.pops.replay_refocuses(&self.replay().played)
    }

    /// A fresh check not made ([`Self::fresh_refocuses`]).
    pub(super) const fn skip_fresh(&mut self) {
        self.pops.cover.fresh_skipped += 1;
    }

    fn replay(&self) -> Replay<'_> {
        let pops = &self.pops;
        let mut open: Vec<&Entry> = pops
            .list
            .iter()
            .filter(|e| e.life == Life::Open && e.root.is_some())
            .collect();
        open.sort_by_key(|e| e.opened);
        let mut replay = Replay {
            faithful: true,
            ..Replay::default()
        };
        for e in &open {
            pops.replay_one(e, &open, &mut replay);
        }
        replay
    }
}

/// `edges` moved by `(dx, dy)`.
fn shift(edges: &mut [f32; 4], dx: f32, dy: f32) {
    edges[0] += dx;
    edges[1] += dy;
    edges[2] += dx;
    edges[3] += dy;
}

/// `edges` cut by the box `0..width`, `0..height`.
fn clip(edges: &mut [f32; 4], width: f32, height: f32) {
    edges[0] = edges[0].max(0.0);
    edges[1] = edges[1].max(0.0);
    edges[2] = edges[2].min(width);
    edges[3] = edges[3].min(height);
}

// ---------------------------------------------------------------------
// The draws.

/// A portal draw: an owner's mount, an edit of an owner's list, or an
/// owned state's write.
pub(super) fn draw(rng: &mut Rng, reference: &Reference, run: &Run) -> Option<Op> {
    let pops = &reference.pops;
    // An owner whose flag outlived its last pop-up builds over an empty
    // table, which sweeps nothing.
    if pops.list.is_empty()
        && rng.chance(30)
        && let Some(&owner) = pops.flagged.iter().find(|&&key| pops.owns(key))
    {
        return Some(Op::Spin {
            key: owner,
            frames: 1,
        });
    }
    if pops.step % DRAIN_EVERY >= DRAIN_EVERY - DRAIN {
        let declaring: Vec<Key> = pops
            .decls
            .iter()
            .filter(|(_, decls)| !decls.is_empty())
            .map(|(&owner, _)| owner)
            .collect();
        return draw_close(rng, reference, &declaring);
    }
    let owners: Vec<Key> = pops.decls.keys().copied().collect();
    // A fade beside a full table: an open there evicts it. Each owner is
    // tried, from a random one, for an open the rules allow.
    if fading_out(pops) > 0 && pops.list.len() + 3 > MAX_POPUPS && rng.chance(60) {
        let start = rng.below(owners.len().max(1));
        return (0..owners.len())
            .find_map(|i| draw_open_for(rng, reference, owners[(start + i) % owners.len()]));
    }
    match rng.below(10) {
        0 | 1 => draw_owner(rng, reference, run, owners.len()),
        2..=4 if rng.chance(3) => draw_sheet(rng, reference, &owners),
        2..=4 => draw_open(rng, reference, &owners),
        5 => {
            let swap = if rng.chance(50) {
                draw_swap(rng, reference)
            } else {
                None
            };
            swap.or_else(|| draw_close(rng, reference, &owners))
        }
        6..=8 => draw_change(rng, reference, &owners),
        _ => draw_owned(rng, reference),
    }
}

fn draw_owner(rng: &mut Rng, reference: &Reference, run: &Run, owners: usize) -> Option<Op> {
    if owners >= OWNERS || reference.len() >= run.population {
        return None;
    }
    let parent = if reference.is_empty() || rng.chance(25) {
        None
    } else {
        let parent = super::any_live(rng, reference);
        if reference.pops.owns(parent) {
            return None;
        }
        Some(parent)
    };
    let at = super::place(rng, reference.siblings(parent));
    Some(Op::Mount {
        key: reference.next_key(),
        parent,
        at,
        spec: MountSpec::new(NodeKind::new(OWNER_KIND)),
    })
}

/// Whether an edit of `owner`'s list may be drawn: no other owner's list
/// waits for its Build (the order two owners build in is the window's).
/// One that may mount needs none waiting at all, so at most one pane
/// mounts its own pop-up in a frame, and room for three more pop-ups.
///
/// The order two nodes at one depth build in is the window's (by id), and
/// two things depend on it. A modal opening owes the open floating pop-ups,
/// whoever declares them, so a node naming them in the same frame sees them
/// open or owed. And a mount into a full table evicts the first fading
/// pop-up, which a sweep in the same frame may just have made. So an edit
/// that may open a modal, or mount into a full table, is drawn only while no
/// other owner or pane sits at the depth that mounts it: the owner's, for
/// its own pop-up and its content's, and its pane's, for the pane's.
fn may_edit(reference: &Reference, owner: Key, edit: &Edit) -> bool {
    let pops = &reference.pops;
    if !edit.mounts() {
        return pops.pending.iter().all(|&pending| pending == owner);
    }
    let after = pops.list.len() + mounts(edit);
    if !pops.pending.is_empty() || after > MAX_POPUPS + fading_out(pops) {
        return false;
    }
    let (mounting, modal) = levels(pops, owner, edit);
    let evicts = after > MAX_POPUPS;
    let depth = reference.node(owner).depth;
    let named: Vec<u16> = [depth, depth + 2]
        .into_iter()
        .zip(mounting.into_iter().zip(modal))
        .filter(|&(_, (mounts, modal))| modal || (mounts && evicts))
        .map(|(depth, _)| depth)
        .collect();
    if named.is_empty() {
        return true;
    }
    let pkey = edit.pkey();
    let owners = pops
        .decls
        .keys()
        .filter(|&&other| other != owner)
        .any(|&other| named.contains(&reference.node(other).depth));
    // The edited entry's own pane is the node that mounts, or is replaced.
    let panes = pops.list.iter().any(|e| {
        e.root.is_some()
            && named.contains(&(e.depth + 1))
            && !(e.owner == owner && e.key == u64::from(pkey) && e.life != Life::Exiting)
    });
    !owners && !panes
}

/// The pop-ups an exit fades out, which a full table evicts for a new
/// one: none drawn to its end, which the next dispatch unmounts.
fn fading_out(pops: &Pops) -> usize {
    pops.list
        .iter()
        .filter(|e| e.life == Life::Exiting && !e.motion.done)
        .count()
}

/// The pop-ups `edit` may mount, at most: an open's, a new content's or
/// pane's one, and three for a re-declare (its entry may have left the
/// table, its content's and pane's pop-ups with it).
fn mounts(edit: &Edit) -> usize {
    match *edit {
        Edit::Open(decl) | Edit::Swap(_, decl) => {
            1 + usize::from(decl.inner.is_some()) + usize::from(decl.sub.is_some())
        }
        Edit::Close(_) => 0,
        Edit::Respec(..) => 3,
        Edit::Inner(_, pop) | Edit::Sub(_, pop) => usize::from(pop.is_some()),
    }
}

/// The levels `owner`'s entry that `edit` changes may mount a pop-up from,
/// and those it holds a modal at after it: the owner's (the pop-up and its
/// content's) and its pane's.
fn levels(pops: &Pops, owner: Key, edit: &Edit) -> ([bool; 2], [bool; 2]) {
    let decls = &pops.decls[&owner];
    let find = |pkey: u8| decls.iter().find(|decl| decl.pkey == pkey).copied();
    let decl = match *edit {
        Edit::Open(decl) | Edit::Swap(_, decl) => Some(decl),
        Edit::Close(_) => None,
        Edit::Respec(pkey, pop) => find(pkey).map(|decl| Decl { pop, ..decl }),
        Edit::Inner(pkey, inner) => find(pkey).map(|decl| Decl { inner, ..decl }),
        Edit::Sub(pkey, sub) => find(pkey).map(|decl| Decl { sub, ..decl }),
    };
    let Some(decl) = decl else {
        return ([false; 2], [false; 2]);
    };
    let modal = |pop: Option<Pop>| pop.is_some_and(|pop| pop.modal);
    let mounting = match *edit {
        Edit::Open(_) | Edit::Swap(..) | Edit::Respec(..) => [true, decl.sub.is_some()],
        Edit::Inner(_, pop) => [pop.is_some(), false],
        Edit::Sub(_, pop) => [false, pop.is_some()],
        Edit::Close(_) => [false; 2],
    };
    let modal = [modal(Some(decl.pop)) || modal(decl.inner), modal(decl.sub)];
    (mounting, modal)
}

/// A new pop-up keyed from `key`, declared by a model node (`host` none)
/// or in a pop-up of arm `host`: from a model node a popover three in
/// twenty and a sheet two; in an arm's pop-up its own kind one in two (a
/// popover's menu, a sheet's alert), so that a focus handed from one to
/// the other comes back, and in a sheet's a popover one in five (a menu
/// button on a sheet: a later sheet's opening chases its focus back to
/// the first sheet, below the second); else a generic one (see [`Arm`]).
fn draw_pop(rng: &mut Rng, reference: &Reference, key: Key, host: Option<Arm>) -> Pop {
    // Drawn from a copy of the stream at another state, which leaves the
    // stream where it was: an arm's rules put over the generic draws.
    let mut side = Rng(rng.0 ^ 0x4152_4d53_0000_0000);
    let arm = match (host, side.below(20)) {
        (None, 0..=2) => Arm::Popover,
        (None, 3..=4) => Arm::Sheet,
        (Some(arm @ (Arm::Popover | Arm::Sheet)), 0..10) => arm,
        (Some(Arm::Sheet), 10..14) => Arm::Popover,
        _ => Arm::Generic,
    };
    dress(draw_generic(rng, reference, key), arm, &mut side)
}

/// `pop` drawn as `arm`: its preset's rules over the generic draws. Half
/// an arm's exits are none, so that one closed by a sheet's opening can
/// go at once and hand its return target on.
fn dress(pop: Pop, arm: Arm, side: &mut Rng) -> Pop {
    let exit = if side.chance(50) { 0 } else { pop.exit };
    match arm {
        Arm::Generic => pop,
        Arm::Popover => Pop {
            tier: Tier::Float,
            block: false,
            modal: false,
            resize: false,
            aim: Aim::Window(EDGES[side.below(EDGES.len())]),
            exit,
            arm,
            ..pop
        },
        Arm::Sheet => Pop {
            tier: Tier::Modal,
            block: true,
            modal: true,
            resize: false,
            aim: Aim::Window(Edge::Center),
            exit,
            arm,
            ..pop
        },
    }
}

/// A new generic pop-up keyed from `key`.
fn draw_generic(rng: &mut Rng, reference: &Reference, key: Key) -> Pop {
    let tier = match rng.below(10) {
        0..=5 => Tier::Float,
        6 | 7 => Tier::Notice,
        8 => Tier::Modal,
        _ => Tier::Tooltip,
    };
    let aim = if reference.is_empty() || rng.chance(40) {
        Aim::Window(EDGES[rng.below(EDGES.len())])
    } else {
        let anchor = super::any_live(rng, reference);
        // Mostly anchors that show: a hidden one is gone at the opening.
        if reference.node(anchor).hidden && rng.chance(80) {
            Aim::Window(Edge::Center)
        } else {
            Aim::Node(anchor)
        }
    };
    let modal = tier == Tier::Modal && rng.chance(70);
    Pop {
        keys: [key, key + 1],
        tier,
        block: rng.chance(40),
        modal,
        resize: rng.chance(30),
        enter: rng.below(ENTERS.len()) as u8,
        exit: rng.below(EXITS.len()) as u8,
        aim,
        size: rng.below(SIZES.len()) as u8,
        seed: rng.chance(40).then(|| rng.below(4) as u8),
        arm: Arm::Generic,
    }
}

fn draw_open(rng: &mut Rng, reference: &Reference, owners: &[Key]) -> Option<Op> {
    let owner = *owners.get(rng.below(owners.len().max(1)))?;
    draw_open_for(rng, reference, owner)
}

/// A new entry last in `owner`'s list, if it has a free key and the rules
/// allow it.
fn draw_open_for(rng: &mut Rng, reference: &Reference, owner: Key) -> Option<Op> {
    let decls = &reference.pops.decls[&owner];
    let pkey = (0..PKEYS).find(|&pkey| decls.iter().all(|decl| decl.pkey != pkey))?;
    let key = reference.next_key();
    let pop = draw_pop(rng, reference, key, None);
    let arms = Some(pop.arm);
    let inner = rng
        .chance(30)
        .then(|| draw_pop(rng, reference, key + 2, arms));
    let sub = rng
        .chance(30)
        .then(|| draw_pop(rng, reference, key + 4, arms));
    let edit = Edit::Open(Decl {
        pkey,
        pop,
        inner,
        sub,
    });
    may_edit(reference, owner, &edit).then_some(Op::Portal { owner, edit })
}

/// A sheet opened by an owner, tried from a random one: the modal rule
/// refuses most drawn sheets (one at a depth another owner or a pane
/// shares, see [`may_edit`]), so they are aimed at the owners it allows.
fn draw_sheet(rng: &mut Rng, reference: &Reference, owners: &[Key]) -> Option<Op> {
    let start = rng.below(owners.len().max(1));
    (0..owners.len()).find_map(|i| {
        let owner = owners[(start + i) % owners.len()];
        let decls = &reference.pops.decls[&owner];
        let pkey = (0..PKEYS).find(|&pkey| decls.iter().all(|decl| decl.pkey != pkey))?;
        let key = reference.next_key();
        let mut side = Rng(rng.0 ^ 0x5348_4545_0000_0000);
        let pop = dress(draw_generic(rng, reference, key), Arm::Sheet, &mut side);
        let edit = Edit::Open(Decl {
            pkey,
            pop,
            inner: None,
            sub: None,
        });
        may_edit(reference, owner, &edit).then_some(Op::Portal { owner, edit })
    })
}

/// A random entry of a random owner's list.
fn any_decl(rng: &mut Rng, reference: &Reference, owners: &[Key]) -> Option<(Key, Decl)> {
    let owner = *owners.get(rng.below(owners.len().max(1)))?;
    let decls = &reference.pops.decls[&owner];
    let decl = *decls.get(rng.below(decls.len().max(1)))?;
    Some((owner, decl))
}

/// The entry that declares the pop-up holding the focus, and its owner.
/// Keys are never reused, so one entry at most names it. A kept entry's
/// declaration carries newer keys than its nodes: the keys compared are
/// those of the pop-up it last named.
fn focused_decl(reference: &Reference) -> Option<(Key, Decl)> {
    let pops = &reference.pops;
    let top = pops.top_of(pops.focus?)?;
    let keys = pops.list[pops.by_root(top)?].pop.keys;
    pops.decls.iter().find_map(|(&owner, decls)| {
        let names = |decl: &&Decl| {
            [Some(decl.pop), decl.inner, decl.sub]
                .into_iter()
                .flatten()
                .any(|pop| pop.keys == keys)
        };
        decls.iter().find(names).map(|decl| (owner, *decl))
    })
}

/// The entry that declares the pop-up holding the focus swapped for a
/// sheet in one Build (a popover's item that opens a sheet): the sheet's
/// opening closes it, and one with no exit goes at once and hands its
/// return target on (`Phases::hand_on`).
fn draw_swap(rng: &mut Rng, reference: &Reference) -> Option<Op> {
    let (owner, gone) = focused_decl(reference)?;
    let decls = &reference.pops.decls[&owner];
    let pkey = (0..PKEYS).find(|&pkey| decls.iter().all(|decl| decl.pkey != pkey))?;
    let key = reference.next_key();
    let mut side = Rng(rng.0 ^ 0x5357_4150_0000_0000);
    let pop = dress(draw_generic(rng, reference, key), Arm::Sheet, &mut side);
    let decl = Decl {
        pkey,
        pop,
        inner: None,
        sub: None,
    };
    let edit = Edit::Swap(gone.pkey, decl);
    may_edit(reference, owner, &edit).then_some(Op::Portal { owner, edit })
}

fn draw_close(rng: &mut Rng, reference: &Reference, owners: &[Key]) -> Option<Op> {
    let (owner, decl) = any_decl(rng, reference, owners)?;
    let edit = Edit::Close(decl.pkey);
    may_edit(reference, owner, &edit).then_some(Op::Portal { owner, edit })
}

/// An entry declared anew: one or two of its pop-up's fields changed, or
/// its content's or pane's pop-up added, dropped or replaced. A seed stays
/// a seed (a kept pane's state was made once). An arm keeps its preset's
/// rules: its exit, size, seed and window edge change (a sheet's stays the
/// centre).
fn draw_change(rng: &mut Rng, reference: &Reference, owners: &[Key]) -> Option<Op> {
    // Half the time, while an arm holds the focus, its content's or its
    // pane's pop-up in the entry that declares it: one opened there takes
    // the focus from it, and one closed there gives it back.
    let aimed = focused_decl(reference).filter(|_| rng.chance(50));
    let kind = if aimed.is_some() {
        2 + rng.below(2)
    } else {
        rng.below(4)
    };
    let (owner, decl) = match aimed {
        Some(focused) => focused,
        None => any_decl(rng, reference, owners)?,
    };
    let key = reference.next_key();
    let edit = match kind {
        // A modal in its content would be kept when its host mounts again,
        // older than the host: a fresh window could not open the two in
        // that order.
        0 | 1 if decl.inner.is_some_and(|pop| pop.modal) => return None,
        0 | 1 => {
            let drawn = draw_generic(rng, reference, key);
            let mut next = Pop {
                keys: drawn.keys,
                ..decl.pop
            };
            let free = next.arm == Arm::Generic;
            // A new hit rule alone mounts a host again at its tier, over
            // the pop-up in its content; a new tier alone mounts it again
            // and raises that pop-up with it (not modal: a modal's mount
            // would owe it).
            let changes = if decl.inner.is_some() && rng.chance(25) {
                next.block ^= free;
                0
            } else if free && decl.inner.is_some() && rng.chance(33) {
                next.tier = if next.tier == Tier::Float {
                    Tier::Notice
                } else {
                    Tier::Float
                };
                next.modal = false;
                0
            } else {
                1 + rng.below(2)
            };
            for _ in 0..changes {
                match rng.below(7) {
                    0 if free => (next.tier, next.modal) = (drawn.tier, drawn.modal),
                    1 => next.block ^= free,
                    2 => next.exit = drawn.exit,
                    3 if free
                        || (next.arm == Arm::Popover && matches!(drawn.aim, Aim::Window(_))) =>
                    {
                        next.aim = drawn.aim;
                    }
                    4 => next.size = drawn.size,
                    5 => next.resize ^= free,
                    6 => next.seed = next.seed.map(|_| rng.below(4) as u8),
                    _ => {}
                }
            }
            // An anchor unmounted since has no id to name it by.
            if let Aim::Node(anchor) = next.aim
                && reference.nodes[anchor as usize].is_none()
            {
                next.aim = drawn.aim;
            }
            Edit::Respec(decl.pkey, next)
        }
        2 => Edit::Inner(
            decl.pkey,
            (decl.inner.is_none() || rng.chance(50))
                .then(|| draw_pop(rng, reference, key, Some(decl.pop.arm))),
        ),
        _ => Edit::Sub(
            decl.pkey,
            (decl.sub.is_none() || rng.chance(50))
                .then(|| draw_pop(rng, reference, key, Some(decl.pop.arm))),
        ),
    };
    may_edit(reference, owner, &edit).then_some(Op::Portal { owner, edit })
}

fn draw_owned(rng: &mut Rng, reference: &Reference) -> Option<Op> {
    let values = &reference.pops.values;
    let pane = *values.keys().nth(rng.below(values.len().max(1)))?;
    Some(Op::Owned {
        pane,
        value: rng.below(4) as u8,
    })
}
