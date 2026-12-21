//! Sleeping subtrees: a page its container hides and keeps mounted
//! ([`super::BuildCx::set_child_awake`]). While it sleeps no body of it
//! runs, whatever it reads: what changes is remembered, and runs once when
//! it wakes.
//!
//! **How.** A lane's bit is set on a node while the node is in the lane's
//! list, and a mark of a lane whose bit is set lists nothing
//! (`super::mark`). So a sleeping node has every lane's bit set and is in no
//! list: the paths that mark it stay as they are, and pay nothing for it.
//! Each lane's check flag says what happened meanwhile. The sleep sets it on
//! every lane that was clean; a mark of a source the lane read clears it, as
//! it makes a listed lane definite; a memo's flag leaves it. So, at the wake,
//! a lane with no check flag runs, one with it runs only if a memo it read
//! changed, and one that read no memo is clean.
//!
//! **Its records** go at once, without its Paints: they are taken out of the
//! painter ([`crate::paint::Painter::clear`]), whatever a body would draw at
//! the size of a hidden node. Its segment roots keep their origin rows, which
//! a move above the page while it sleeps does not reach: the wake queues
//! each one, written at publish if its value changed.
//!
//! **Its layout** is forgotten as a hidden subtree's is
//! (`super::measure::unmeasure_unvisited`): a wake's parent measures it
//! afresh, which runs its Measure, Place and Paint. Only the constraints
//! its Builds read are kept ([`Kept`]), so that a list shown again in a
//! window of the same size builds once, or not at all.
//!
//! **Sleep nests.** The child the verb named is marked apart ([`ROOT`]), so
//! the wake of a page around it leaves it asleep. A node mounted under a
//! sleeping one sleeps too: the table gives it every lane's bit and the
//! asleep one ([`LaneBits::under`]), and no check flag, so each of its lanes
//! runs when it wakes.

use super::by_node::ByNode;
use super::edges::{Edges, LANES};
use super::memo::Memos;
use super::overlay::Overlay;
use super::scope::within;
use super::{BuildCx, MEASURE, PAINT, PLACE, SEMANTICS, Tree, check_mark, dirty};
use crate::layout::Constraints;
use crate::node::{LaneBits, NodeFlags, NodeId, NodeRef, NodeTable};

/// On every node of a sleeping subtree, beside its lanes' bits.
pub(super) const ASLEEP: LaneBits = LaneBits::from_bits(1 << 6);
/// On the child put to sleep, beside [`ASLEEP`].
const ROOT: LaneBits = LaneBits::from_bits(1 << 7);
/// Every lane's bit.
const EVERY: u8 = (1 << LANES) - 1;

// The lanes leave the two bits free, and a node mounted under a sleeping
// one has every lane's bit and the asleep one.
const _: () = assert!(LANES == 6);
const _: () = assert!(ASLEEP.under().bits() == EVERY | ASLEEP.bits());

/// The constraints last committed to the sleeping nodes whose Build read
/// them: a Build of one reads them until it is laid out again, and a layout
/// under the same ones asks for no Build. An entry goes at its node's first
/// commit after it had no layout. A list searched from the start: one
/// entry for each list a page holds, not one a row.
#[derive(Debug, Default)]
pub(crate) struct Kept(ByNode<Constraints>);

impl Kept {
    /// `node`, which sleeps, loses its layout under `c`.
    #[cold]
    pub(super) fn keep(&mut self, table: &NodeTable, node: NodeId, c: Constraints) {
        *self.0.entry(table, node, || c) = c;
    }

    /// What was kept for `node`, which has no layout: one length test when
    /// nothing is.
    #[inline]
    pub(super) fn get(&self, node: NodeId) -> Option<Constraints> {
        if self.0.is_empty() {
            None
        } else {
            self.find(node)
        }
    }

    #[cold]
    fn find(&self, node: NodeId) -> Option<Constraints> {
        self.0.get(node).copied()
    }

    /// `node`, which had no layout, is committed under `c`: whether that is
    /// what was kept for it, which is forgotten. One length test when
    /// nothing is kept.
    #[inline]
    pub(super) fn took(&mut self, node: NodeId, c: Constraints) -> bool {
        !self.0.is_empty() && self.take(node) == Some(c)
    }

    #[cold]
    fn take(&mut self, node: NodeId) -> Option<Constraints> {
        self.0.take(node)
    }
}

/// The pages of a window: the children [`BuildCx::set_child_awake`] was
/// called for. Kept in its cold side ([`Overlay`]).
///
/// The focus a page remembers is kept where a focus scope keeps its member
/// ([`super::scope::Scopes::left`]), by the page's root: one list of the
/// nodes the focus left, for both. A root that is a scope too has one
/// entry, which the two rules write alike (the focus left it from that
/// node); a page's press or wake forgets the scope's member with it.
#[derive(Debug, Default)]
pub(crate) struct Pages {
    /// The page roots.
    list: ByNode<()>,
    /// The focus to give back after the frame ([`Tree::take_page_focus`]):
    /// one slot, so of two pages that wake in one frame, the last one's.
    restore: Option<NodeId>,
    /// The subtree a sleep or a wake walks; its room is kept.
    walk: Vec<NodeId>,
}

impl BuildCx<'_> {
    /// Put this node's child `child` to sleep (`awake` false) or wake it.
    ///
    /// For a container that shows one of several mounted children and
    /// leaves the others out of its Measure, which hides them. A hidden
    /// child still runs whatever reads a source that changes; a sleeping one
    /// runs nothing until it wakes, when what it read and changed runs once.
    /// Both act at once, from this Build on, and a call that changes nothing
    /// does nothing. One that changes something runs this node's Measure in
    /// this frame.
    ///
    /// - **Never measure a sleeping child**, nor ask its size: it would show
    ///   nothing. A debug build stops. So wake a child in the Build whose
    ///   Measure shows it, and put it to sleep in the one whose Measure
    ///   leaves it out.
    /// - **Put pages to sleep before waking the next.** Waking a new child
    ///   before putting the old one to sleep momentarily counts both as awake
    ///   and spikes the window's awake high-water (growing frame lists to the
    ///   sum).
    /// - **Put it to sleep before a Measure hides it.** The constraints its
    ///   Builds read are kept when it loses its layout asleep; one hidden
    ///   first keeps none, and a list in it builds twice when it is shown. A
    ///   Measure that decides to close a child keeps it in this round and
    ///   asks for the Build that puts it to sleep, as it does to open one.
    /// - What its nodes drew is gone in this frame's picture.
    /// - The focus it held is given back when it wakes, unless the focus is
    ///   somewhere outside a sleeping page by then, or a press in the page
    ///   had taken it. Call this with `true` for the shown child from its
    ///   first show: a page is known from its first call, and keeps only the
    ///   focus that leaves it after that.
    /// - Its deadlines still fire, and inboxes and commands still reach the
    ///   states it reads.
    /// - Shortcuts belong above the pages: a
    ///   [`NodeFlags::HOTKEYS`](crate::node::NodeFlags::HOTKEYS) node in a
    ///   sleeping page hears none.
    ///
    /// # Panics
    ///
    /// When `child` is not this node's child.
    pub fn set_child_awake(&mut self, child: NodeId, awake: bool) {
        let at = self.tree.table.node(child);
        assert!(
            at.and_then(NodeRef::parent) == Some(self.node),
            "{:?} puts {child:?} to sleep or wakes it, which is not its child",
            self.node
        );
        let asleep = at.is_some_and(|node| node.lanes().contains(ASLEEP));
        match (asleep, awake) {
            (false, false) => self.tree.sleep(child),
            (true, true) => {
                // This node builds now: its stamp is the frame's number, the
                // one the layout stamps the entries it touches with.
                let frame = self.tree.dry[self.node.index() as usize].built.frame();
                self.tree.wake(child, frame, self.edges, self.memos);
            }
            // Known from its first show: it keeps the focus that leaves it
            // before it first sleeps.
            (false, true) => {
                let Tree { table, overlay, .. } = &mut *self.tree;
                Pages::page(overlay.get_or_insert_with(Box::default), table, child);
                return;
            }
            (true, false) => return,
        }
        // Its Measure shows the child that woke and leaves out the one that
        // sleeps, whatever it reads them from: one mark a switch.
        dirty(
            &mut self.tree.table,
            &mut self.tree.work,
            self.node,
            MEASURE,
        );
    }
}

impl Tree {
    /// Put `root`'s subtree to sleep (see the module doc).
    #[cold]
    fn sleep(&mut self, root: NodeId) {
        let overlay = self.overlay.get_or_insert_with(Box::default);
        Pages::page(overlay, &self.table, root);
        let mut walk = std::mem::take(&mut overlay.pages.walk);
        self.walk_awake(root, ASLEEP, &mut walk);
        let slept = u32::try_from(walk.len()).expect("awake count fits u32");
        self.paint.note_awake_removed(slept);
        let mut listed = 0;
        for &node in &walk {
            let lanes = self.table.lanes_mut(node).expect("a walk's node");
            let clean = EVERY & !lanes.bits();
            *lanes = LaneBits::from_bits(EVERY) | ASLEEP;
            listed |= EVERY & !clean;
            self.work.park(node, clean);
            self.paint.clear(node);
        }
        if let Some(lanes) = self.table.lanes_mut(root) {
            lanes.insert(ROOT);
        }
        self.table.sync_hotkey_sleep();
        // The ones that were listed leave their lists.
        if listed != 0 {
            self.work.stale |= listed;
            self.work.drop_stale(&self.table);
        }
        self.keep_walk(walk);
    }

    /// Wake `root`'s subtree (see the module doc) in the frame numbered
    /// `frame`.
    #[cold]
    fn wake(&mut self, root: NodeId, frame: u32, edges: &Edges, memos: &Memos) {
        let Some(overlay) = self.overlay.as_deref_mut() else {
            return;
        };
        // A root that kept its layout (asleep and awake again in one Build)
        // was never hidden: what its page remembers stays.
        if self.entries[root.index() as usize].committed.is_none() {
            Pages::woke(overlay, root);
        }
        let mut walk = std::mem::take(&mut overlay.pages.walk);
        self.walk_awake(root, ROOT, &mut walk);
        // Off, it is owed to every node, and runs once it is turned on.
        let semantics = self.semantics;
        let Self {
            table,
            work,
            entries,
            paint,
            ..
        } = self;
        let woke = u32::try_from(walk.len()).expect("awake count fits u32");
        if paint.note_awake_added(woke) {
            // Room first in the lists a wake can fill before its frame's
            // Measure: the Work lists, which the marks below fill in this
            // Build, and the painter's. The frame's other lists get theirs
            // before that Measure (`Phases::fit_awake_room`).
            let awake = paint.awake_high_water().min(table.slots()) as usize;
            work.fit_awake(awake);
            paint.fit_awake(awake);
            work.awake_grew = true;
        }
        for &node in &walk {
            // A segment root's origin row may be stale: a move above it
            // while it slept walked no sleeping node (`Phases::paint_moves`),
            // and its own offset, unchanged, lists no move when it is
            // placed again. Its row is written at publish if its value
            // changed.
            if table
                .node(node)
                .is_some_and(|at| at.flags().contains(NodeFlags::ORIGIN))
            {
                paint.queue_origin(node);
            }
            let lanes = table.lanes_mut(node).expect("a walk's node");
            *lanes = LaneBits::NONE;
            let clean = work.unpark(node);
            // With no layout, the Measure that shows it runs, and its Place
            // and Paint after it. One that lost its layout in this frame (a
            // Measure hid it, and a later round's Build wakes it) may come
            // back at the size it had, which marks neither: so they are
            // listed, as for one that kept its layout.
            let entry = &entries[node.index() as usize];
            let shown = entry.committed.is_some() || entry.touched == frame;
            for lane in 0..LANES as u8 {
                match lane {
                    MEASURE if !shown => {}
                    SEMANTICS if !semantics => {}
                    PLACE | PAINT => {
                        if shown {
                            dirty(table, work, node, lane);
                        }
                    }
                    _ if clean & (1 << lane) == 0 => dirty(table, work, node, lane),
                    _ => {
                        let memo = |fwd: &super::edges::Fwd| memos.of(fwd.src).is_some();
                        if edges.fwd(node, lane).iter().any(memo) {
                            check_mark(table, work, node, lane);
                        }
                    }
                }
            }
        }
        table.sync_hotkey_sleep();
        self.keep_walk(walk);
    }

    /// `root`'s subtree in preorder into `walk`, less the subtrees inside it
    /// whose root has `stop`.
    fn walk_awake(&self, root: NodeId, stop: LaneBits, walk: &mut Vec<NodeId>) {
        walk.clear();
        let Some(mut nodes) = self.table.preorder(root) else {
            return;
        };
        while let Some(id) = nodes.next() {
            let node = self.table.node(id).expect("a preorder walks mounted nodes");
            if id != root && node.lanes().contains(stop) {
                nodes.skip_children();
            } else {
                walk.push(id);
            }
        }
    }

    fn keep_walk(&mut self, walk: Vec<NodeId>) {
        if let Some(overlay) = self.overlay.as_deref_mut() {
            overlay.pages.walk = walk;
        }
    }

    /// Whether `node` is in a sleeping subtree.
    #[inline]
    pub(super) fn asleep(table: &NodeTable, node: NodeId) -> bool {
        table
            .node(node)
            .is_some_and(|node| node.lanes().contains(ASLEEP))
    }

    /// The focus moves from `from` to `to`: each page it leaves keeps
    /// `from`.
    #[inline]
    pub(super) fn page_focus_left(&mut self, from: NodeId, to: Option<NodeId>) {
        if let Some(overlay) = self.overlay.as_deref_mut()
            && !overlay.pages.list.is_empty()
        {
            Pages::left(overlay, &self.table, from, to);
        }
    }

    /// A press on `target` took the focus from `from`: a page that holds
    /// both forgets it, as the user left it on purpose.
    #[cold]
    pub(super) fn page_focus_dropped(&mut self, from: NodeId, target: Option<NodeId>) {
        let Some(overlay) = self.overlay.as_deref_mut() else {
            return;
        };
        let Some(target) = target else {
            return;
        };
        let Overlay { pages, scopes, .. } = overlay;
        for root in pages.list.nodes() {
            if let Some(kept) = scopes.left.get_mut(root)
                && *kept == Some(from)
                && within(&self.table, target, root)
            {
                *kept = None;
            }
        }
    }

    /// Whether a page that woke in the last frame waits to give the focus
    /// back.
    #[inline]
    pub(super) fn page_focus_waits(&self) -> bool {
        matches!(self.overlay.as_deref(), Some(overlay) if overlay.pages.restore.is_some())
    }

    /// The node to give the focus back to, taken: if the focus is on
    /// nothing or in a subtree that sleeps, and the node is mounted and
    /// awake (a page around a sleeping one may have kept a node of it).
    #[cold]
    pub(super) fn take_page_focus(&mut self) -> Option<NodeId> {
        let node = self.overlay.as_deref_mut()?.pages.restore.take()?;
        let free = match self.focus {
            None => true,
            Some(focus) => !self.table.contains(focus) || Self::asleep(&self.table, focus),
        };
        (free && self.table.contains(node) && !Self::asleep(&self.table, node)).then_some(node)
    }

    /// O(1) awake-count bounds check run after every frame in debug builds,
    /// whether or not the window holds pages.
    #[cfg(any(test, debug_assertions))]
    pub(super) fn check_awake_bounds(&self) {
        let awake = self.paint.awake();
        let high = self.paint.awake_high_water();
        let live = u32::try_from(self.table.len()).unwrap_or(u32::MAX);
        assert!(
            awake <= high,
            "awake {awake} exceeds awake_high_water {high}"
        );
        assert!(awake <= live, "awake {awake} exceeds live nodes {live}");
    }

    /// Full slot scan verifying `self.paint.awake()` matches the count of
    /// mounted nodes without `ASLEEP` (for tests on windows with or without
    /// pages).
    #[cfg(test)]
    pub(super) fn check_awake(&self) {
        self.check_awake_bounds();
        let mut live_awake = 0_u32;
        for index in 0..self.table.slots() {
            let Some(node) = self.table.id_at(index) else {
                continue;
            };
            if !Self::asleep(&self.table, node) {
                live_awake += 1;
            }
        }
        assert_eq!(
            self.paint.awake(),
            live_awake,
            "tracked awake count does not match mounted awake nodes"
        );
    }

    /// That every sleeping node has every lane's bit set (no pass took it),
    /// is in no list, has no layout and holds no records: what makes a
    /// mark's test of one bit enough, and a hidden page blank. A debug build
    /// asks after each frame of a window with pages.
    #[cfg(debug_assertions)]
    pub(super) fn check_sleep(&self) {
        let Some(overlay) = self.overlay.as_deref() else {
            return;
        };
        if overlay.pages.list.is_empty() {
            return;
        }
        let mut live_awake = 0_u32;
        let hotkey = self.table.hotkey_node();
        assert_eq!(
            self.table.hotkey_asleep(),
            hotkey.is_some_and(|node| Self::asleep(&self.table, node)),
            "the hotkey node's kept sleep ({hotkey:?}) is not its lane bits'"
        );
        for lane in 0..LANES as u8 {
            self.work.each(lane, |node| {
                assert!(
                    !Self::asleep(&self.table, node),
                    "{node:?} sleeps and is listed in {}",
                    super::lane::NAMES[lane as usize]
                );
            });
        }
        for index in 0..self.table.slots() {
            let Some(node) = self.table.id_at(index) else {
                continue;
            };
            let lanes = self.table.node(node).map_or(LaneBits::NONE, NodeRef::lanes);
            if !lanes.contains(ASLEEP) {
                live_awake += 1;
                continue;
            }
            assert_eq!(
                lanes.bits() & EVERY,
                EVERY,
                "{node:?} sleeps with a lane's bit clear: a pass took it"
            );
            assert!(
                self.entries[index as usize].committed.is_none(),
                "{node:?} sleeps and is laid out: its container's Measure did not leave it out"
            );
            assert!(
                !self.paint.has_records(node),
                "{node:?} sleeps and holds records"
            );
            assert!(
                !self.paint.has_chunk(node),
                "{node:?} sleeps and still holds a paint chunk"
            );
        }
        assert_eq!(
            self.paint.awake(),
            live_awake,
            "tracked awake count does not match mounted awake nodes"
        );
    }
}

impl Pages {
    /// `root` is a page from now on, if it was not: its entries are made
    /// here, so that the focus leaving it allocates nothing on an input.
    fn page(overlay: &mut Overlay, table: &NodeTable, root: NodeId) {
        overlay.pages.list.entry(table, root, || ());
        overlay.scopes.left.entry(table, root, || None);
    }

    /// `root` wakes, having lost its layout: the focus it kept waits to be
    /// given back.
    fn woke(overlay: &mut Overlay, root: NodeId) {
        if let Some(focus) = overlay.scopes.left.get_mut(root).and_then(Option::take) {
            overlay.pages.restore = Some(focus);
        }
    }

    /// The focus moves from `from` to `to`: each page it leaves keeps
    /// `from`, the last node in it that held the focus. Taken at the page's
    /// next wake: given back then, or forgotten when the focus is elsewhere.
    #[cold]
    fn left(overlay: &mut Overlay, table: &NodeTable, from: NodeId, to: Option<NodeId>) {
        let Overlay { pages, scopes, .. } = overlay;
        for root in pages.list.nodes() {
            if within(table, from, root) && !to.is_some_and(|to| within(table, to, root)) {
                *scopes.left.entry(table, root, || None) = Some(from);
            }
        }
    }
}
