//! Focus scopes, Full Keyboard Access and a container's own Tab order: the
//! part of Tab that its first scan ([`Phases::tab`]) does not do.
//!
//! **A focus scope** ([`NodeFlags::FOCUS_SCOPE`]) is one Tab stop made of
//! many controls: a toolbar, a radio list. Its members are the `FOCUSABLE`
//! nodes below it, each flagged [`NodeFlags::IN_SCOPE`] from its mount, so
//! the first scan passes them with the one flags test it makes anyway. Tab
//! stops at the scope and the focus goes on to one of its members: the one
//! it was on when it last left the scope, else the first
//! ([`Tree::scope_member`]). From inside, Tab counts from the scope and
//! leaves it. The scope's body moves the focus among the members
//! ([`super::EventCx::focus_step_in_scope`]), arrows usually. A scope inside
//! another is one member of it. A member that takes text keeps the arrows,
//! so from it Tab and Shift-Tab step to the next and previous member of its
//! scope first, as Tab does from a search field in a macOS toolbar
//! ([`Phases::tab_in_scope`]); at that scope's end, to the outer scope's
//! next or previous member; at the outermost scope's end they leave it.
//! These steps follow the tree's order, not a container's own Tab order.
//!
//! **Full Keyboard Access** is the macOS setting that lets Tab reach every
//! control. Off, Tab passes the [`NodeFlags::TAB_CONTROL`] nodes, and a
//! scope whose members are all such ones. A scope that carries the flag
//! itself (a toolbar marked as controls) is passed by the first scan, as a
//! control is; an unmarked one is picked, found to have no member it can
//! take, and passed by the second.
//!
//! **A Tab order of a container's own** ([`super::Kids::tab_order`]) puts
//! some of its descendants first, in an order given; the rest follow in tree
//! order, then what comes after the container.
//!
//! **Cost.** A window with none of these pays for none: the first scan tests
//! the same word for the flags, and its pick alone is looked at. A pick that
//! is hidden, a scope with no member to take the focus, or one an order
//! touches makes a second, whole scan ([`Phases::tab_walk`]).

use super::by_node::ByNode;
use super::dispatch::{has, hidden, tab_stop};
use super::{EventCx, Kids, Phases, Tree};
use crate::input::ScopeStep;
use crate::node::{NodeFlags, NodeId, NodeTable};

/// What the window's scopes and orders keep, in its cold side
/// ([`super::overlay::Overlay`]).
#[derive(Debug, Default)]
pub(crate) struct Scopes {
    /// The member each scope last held the focus on, by scope: an entry
    /// made at the scope's mount, so that the focus leaving it allocates
    /// nothing on an input. A sleeping page's root keeps its focus here
    /// too ([`super::sleep::Pages`]).
    pub(super) left: ByNode<Option<NodeId>>,
    /// Each container's own Tab order.
    orders: ByNode<Vec<NodeId>>,
    /// The node a pop-up's content named to take the focus, by the
    /// pop-up's root.
    initial: ByNode<NodeId>,
}

/// The stops about the focus, as a scan meets them in Tab order.
struct Near {
    focus: Option<NodeId>,
    /// Shift-Tab's scan: it ends at the focus once a stop came before.
    back: bool,
    past: bool,
    /// Whether a stop met now could change what the scan finds: going
    /// forward, none before the focus once the first is known.
    wants: bool,
    first: Option<NodeId>,
    last: Option<NodeId>,
    before: Option<NodeId>,
    after: Option<NodeId>,
}

impl Near {
    const fn new(focus: Option<NodeId>, back: bool) -> Self {
        Self {
            focus,
            back,
            past: false,
            wants: true,
            first: None,
            last: None,
            before: None,
            after: None,
        }
    }

    /// Whether the scan has what it looks for: the stop after the focus,
    /// or the one before it.
    const fn found(&self) -> bool {
        if self.back {
            self.past && self.before.is_some()
        } else if self.focus.is_none() {
            self.first.is_some()
        } else {
            self.after.is_some()
        }
    }

    /// The scan passes the focus.
    const fn pass(&mut self) {
        self.past = true;
        self.wants = true;
    }

    /// The scan passes over the hidden `node` and all below it: the focus
    /// may sit in it (hidden before the re-test, or focused on trust).
    #[cold]
    fn pass_hidden(&mut self, table: &NodeTable, node: NodeId) {
        if self.focus.is_some_and(|focus| within(table, focus, node)) {
            self.pass();
        }
    }

    /// The next stop but the focus.
    fn stop(&mut self, node: NodeId) {
        self.first = self.first.or(Some(node));
        self.last = Some(node);
        self.wants = self.back || self.past;
        if !self.past {
            self.before = Some(node);
        } else if self.after.is_none() {
            self.after = Some(node);
        }
    }
}

/// The nodes an ordered container lists, and the ones of the containers
/// around it: each is walked at its place in the list, and passed where it
/// stands in the tree.
struct Listed<'a> {
    nodes: &'a [NodeId],
    up: Option<&'a Self>,
}

impl Listed<'_> {
    fn holds(listed: Option<&Self>, node: NodeId) -> bool {
        listed.is_some_and(|at| at.nodes.contains(&node) || Self::holds(at.up, node))
    }
}

impl Tree {
    /// Whether `node`, met from above, is hidden or asleep, and all below
    /// it.
    #[inline]
    fn passed_over(&self, node: NodeId) -> bool {
        let at = node.index() as usize;
        self.entries[at].committed.is_none()
            && (self.dry[at].built.since_mount() || Self::asleep(&self.table, node))
    }

    /// The node Tab counts `node` as: the outermost scope it is in, or
    /// itself.
    #[inline]
    pub(super) fn tab_place(&self, node: NodeId) -> NodeId {
        if !has(&self.table, node, NodeFlags::IN_SCOPE) {
            return node;
        }
        self.outer_scope(node, None).unwrap_or(node)
    }

    /// The outermost scope `node` is in, below `within`.
    #[cold]
    fn outer_scope(&self, node: NodeId, within: Option<NodeId>) -> Option<NodeId> {
        self.table
            .ancestors(node)
            .take_while(|&up| Some(up) != within)
            .filter(|&up| up != node && has(&self.table, up, NodeFlags::FOCUS_SCOPE))
            .last()
    }

    /// Call `f` for each member of `scope` in tree order until it returns
    /// true: a shown `FOCUSABLE` node in it, a scope inside it standing for
    /// its own members.
    fn find_member(&self, scope: NodeId, mut f: impl FnMut(NodeId) -> bool) -> Option<NodeId> {
        let mut order = self.table.preorder(scope)?;
        order.next();
        while let Some(node) = order.next() {
            if self.passed_over(node) {
                order.skip_children();
                continue;
            }
            if has(&self.table, node, NodeFlags::FOCUSABLE) && tab_stop(self, node) && f(node) {
                return Some(node);
            }
            if has(&self.table, node, NodeFlags::FOCUS_SCOPE) {
                order.skip_children();
            }
        }
        None
    }

    /// The node of `scope` the focus goes to: the one it is on, or was on
    /// when it left the scope, else the first member. A node with a flag of
    /// `skip` takes none. Never a scope: one inside `scope` gives its own.
    #[cold]
    #[inline(never)]
    pub(super) fn scope_member(&self, scope: NodeId, skip: NodeFlags) -> Option<NodeId> {
        let left = || {
            let scopes = &self.overlay.as_deref()?.scopes;
            scopes.left.get(scope).copied().flatten()
        };
        let takes = |node: &NodeId| {
            has(&self.table, *node, NodeFlags::FOCUSABLE)
                && !self.skipped(*node, skip)
                && tab_stop(self, *node)
                && !hidden(self, *node)
                && within(&self.table, *node, scope)
                && *node != scope
        };
        // A scope inside, which took the focus itself as it had no member
        // to give, stands for its own member now.
        let member = |node: NodeId| {
            if has(&self.table, node, NodeFlags::FOCUS_SCOPE) {
                self.scope_member(node, skip)
            } else {
                Some(node)
            }
        };
        let kept = self.focus.filter(takes).or_else(|| left().filter(takes));
        if let Some(node) = kept.and_then(member) {
            return Some(node);
        }
        let mut inner = None;
        self.find_member(scope, |node| {
            inner = if has(&self.table, node, NodeFlags::FOCUS_SCOPE) {
                self.scope_member(node, skip)
            } else {
                (!self.skipped(node, skip)).then_some(node)
            };
            inner.is_some()
        });
        inner
    }

    fn skipped(&self, node: NodeId, skip: NodeFlags) -> bool {
        self.table
            .node(node)
            .is_none_or(|node| node.flags().intersects(skip))
    }

    /// Where a focus asked for `node` goes: on to its member when it is a
    /// scope, if one can take it.
    #[inline]
    pub(super) fn scope_target(&self, node: NodeId) -> NodeId {
        if has(&self.table, node, NodeFlags::FOCUS_SCOPE) {
            self.scope_member(node, NodeFlags::NONE).unwrap_or(node)
        } else {
            node
        }
    }

    /// `scope` was mounted: its entry for the member it is left on.
    #[cold]
    #[inline(never)]
    pub(super) fn made_scope(&mut self, scope: NodeId) {
        let Self { table, overlay, .. } = self;
        let scopes = &mut overlay.get_or_insert_with(Box::default).scopes;
        scopes.left.entry(table, scope, || None);
    }

    /// The focus moves from `from` to `to`: each scope it leaves keeps
    /// `from`.
    #[inline]
    pub(super) fn scope_focus_left(&mut self, from: NodeId, to: Option<NodeId>) {
        if has(&self.table, from, NodeFlags::IN_SCOPE) {
            self.keep_scope_focus(from, to);
        }
    }

    #[cold]
    #[inline(never)]
    fn keep_scope_focus(&mut self, from: NodeId, to: Option<NodeId>) {
        let Self { table, overlay, .. } = self;
        let scopes = &mut overlay.get_or_insert_with(Box::default).scopes;
        for up in table.ancestors(from) {
            if up != from
                && has(table, up, NodeFlags::FOCUS_SCOPE)
                && !to.is_some_and(|to| within(table, to, up))
            {
                *scopes.left.entry(table, up, || None) = Some(from);
            }
        }
    }

    /// `container`'s own Tab order is `order` from now on ([`Kids::tab_order`]).
    pub(super) fn set_tab_order(
        &mut self,
        container: NodeId,
        order: impl Iterator<Item = NodeId> + Clone,
    ) {
        let Self { table, overlay, .. } = self;
        if order.clone().next().is_none() {
            if let Some(overlay) = overlay {
                overlay.scopes.orders.take(container);
            }
            return;
        }
        let orders = &mut overlay.get_or_insert_with(Box::default).scopes.orders;
        let kept = orders.entry(table, container, Vec::new);
        if !kept.iter().copied().eq(order.clone()) {
            // A node listed twice counts once, where it is first listed.
            kept.clear();
            for node in order {
                if !kept.contains(&node) {
                    kept.push(node);
                }
            }
        }
    }

    /// Whether `node` is in a container with a Tab order of its own.
    fn in_tab_order(&self, node: NodeId) -> bool {
        self.overlay.as_deref().is_some_and(|overlay| {
            !overlay.scopes.orders.is_empty()
                && self
                    .table
                    .ancestors(node)
                    .any(|up| overlay.scopes.orders.get(up).is_some())
        })
    }

    /// The node a pop-up's content named to take the focus, when it can: a
    /// control only when Tab would stop at it (no flag of `skip`), as on
    /// macOS, where a button takes no focus without Full Keyboard Access.
    pub(super) fn initial_focus(&self, root: NodeId, skip: NodeFlags) -> Option<NodeId> {
        let scopes = &self.overlay.as_deref()?.scopes;
        let node = *scopes.initial.get(root)?;
        (has(&self.table, node, NodeFlags::FOCUSABLE)
            && !self.skipped(node, skip)
            && tab_stop(self, node)
            && !hidden(self, node)
            && within(&self.table, node, root))
        .then_some(node)
    }
}

impl Phases {
    /// Whether Tab reaches every control (the macOS setting Full Keyboard
    /// Access), as it does until this says otherwise. Off, it passes the
    /// nodes with [`NodeFlags::TAB_CONTROL`]. The focus stays where it is.
    pub const fn set_full_keyboard_access(&mut self, on: bool) {
        self.input.set_tab_controls(on);
    }

    /// Whether Tab reaches every control
    /// ([`Self::set_full_keyboard_access`]).
    #[must_use]
    pub const fn full_keyboard_access(&self) -> bool {
        self.input.tab_controls()
    }

    /// Whether a primary press on a scroll bar's track jumps there (the
    /// macOS setting "Click in the scroll bar to: Jump to the spot that's
    /// clicked"), where it pages toward it until this says otherwise. The
    /// handlers read it at the press
    /// ([`EventCx::scroll_track_jumps`](crate::phase::EventCx::scroll_track_jumps));
    /// a press already held keeps what it began as.
    pub const fn set_scroll_track_jumps(&mut self, on: bool) {
        self.input.set_track_jumps(on);
    }

    /// Whether a press on a scroll bar's track jumps there
    /// ([`Self::set_scroll_track_jumps`]).
    #[must_use]
    pub const fn scroll_track_jumps(&self) -> bool {
        self.input.track_jumps()
    }

    /// The flags that keep a `FOCUSABLE` node from being a Tab stop.
    #[inline]
    pub(super) const fn tab_skip(&self) -> NodeFlags {
        if self.input.tab_controls() {
            NodeFlags::IN_SCOPE
        } else {
            NodeFlags::from_bits(NodeFlags::IN_SCOPE.bits() | NodeFlags::TAB_CONTROL.bits())
        }
    }

    /// `node`, the first scan's pick in `root` from `focus`, or what takes
    /// its place: see the module doc.
    #[inline]
    pub(super) fn tab_settle(
        &self,
        node: NodeId,
        (root, focus): (NodeId, Option<NodeId>),
        back: bool,
    ) -> Option<NodeId> {
        let hid = self.tree.entries[node.index() as usize].committed.is_none()
            && hidden(&self.tree, node);
        let ordered = self
            .tree
            .overlay
            .as_deref()
            .is_some_and(|overlay| !overlay.scopes.orders.is_empty());
        if !hid && !ordered && !has(&self.tree.table, node, NodeFlags::FOCUS_SCOPE) {
            return Some(node);
        }
        self.tab_resettle(hid, node, (root, focus), back)
    }

    #[cold]
    #[inline(never)]
    fn tab_resettle(
        &self,
        hid: bool,
        node: NodeId,
        (root, focus): (NodeId, Option<NodeId>),
        back: bool,
    ) -> Option<NodeId> {
        let ordered = |node: NodeId| self.tree.in_tab_order(node);
        if !hid && !ordered(node) && !focus.is_some_and(ordered) {
            if !has(&self.tree.table, node, NodeFlags::FOCUS_SCOPE) {
                return Some(node);
            }
            if let Some(member) = self.tree.scope_member(node, self.scope_skip()) {
                return Some(member);
            }
        }
        self.tab_walk(root, focus, back)
    }

    /// The flags that keep a scope's member from making it a Tab stop.
    pub(super) const fn scope_skip(&self) -> NodeFlags {
        if self.input.tab_controls() {
            NodeFlags::NONE
        } else {
            NodeFlags::TAB_CONTROL
        }
    }

    /// Tab's whole scan of `root` from `focus`: every stop in Tab order,
    /// the hidden subtrees and the scopes with no member passed, each
    /// container's own order followed.
    #[cold]
    #[inline(never)]
    pub(super) fn tab_walk(
        &self,
        root: NodeId,
        focus: Option<NodeId>,
        back: bool,
    ) -> Option<NodeId> {
        let mut near = Near::new(focus, back);
        let orders = self
            .tree
            .overlay
            .as_deref()
            .map(|overlay| &overlay.scopes.orders);
        self.walk_stops(
            root,
            (orders.filter(|orders| !orders.is_empty()), None),
            &mut near,
        );
        let to = if back {
            near.before.or(near.last)
        } else {
            near.after.or(near.first)
        }?;
        if has(&self.tree.table, to, NodeFlags::FOCUS_SCOPE) {
            self.tree.scope_member(to, self.scope_skip())
        } else {
            Some(to)
        }
    }

    /// The stops of `top`'s subtree into `near`, less the subtrees `listed`,
    /// with the window's orders, until it has found what it looks for.
    fn walk_stops(
        &self,
        top: NodeId,
        (orders, listed): (Option<&ByNode<Vec<NodeId>>>, Option<&Listed<'_>>),
        near: &mut Near,
    ) {
        let tree = &self.tree;
        let Some(mut order) = tree.table.preorder(top) else {
            return;
        };
        let of = NodeFlags::FOCUSABLE.bits() | self.tab_skip().bits();
        let member_skip = self.scope_skip();
        if near.found() {
            return;
        }
        // `top` may be below a hidden node: a listed one is met from the
        // list, not from above. One with a layout is shown.
        if tree.entries[top.index() as usize].committed.is_none() && hidden(tree, top) {
            near.pass_hidden(&tree.table, top);
            return;
        }
        while let Some(node) = order.next() {
            if Listed::holds(listed, node) && node != top {
                order.skip_children();
                continue;
            }
            if tree.passed_over(node) {
                near.pass_hidden(&tree.table, node);
                if near.found() {
                    return;
                }
                order.skip_children();
                continue;
            }
            let flags = tree.table.node(node).map_or(0, |node| node.flags().bits());
            let scope = flags & NodeFlags::FOCUS_SCOPE.bits() != 0;
            if near.focus == Some(node) {
                near.pass();
                if near.found() {
                    return;
                }
            } else if near.wants
                && flags & of == NodeFlags::FOCUSABLE.bits()
                && tab_stop(tree, node)
                && (!scope || tree.scope_member(node, member_skip).is_some())
            {
                near.stop(node);
                if near.found() {
                    return;
                }
            }
            if let Some(nodes) = orders.and_then(|orders| orders.get(node)) {
                let here = Some(&Listed { nodes, up: listed });
                for &first in nodes {
                    if first != node
                        && within(&tree.table, first, node)
                        && !Listed::holds(listed, first)
                    {
                        self.walk_stops(first, (orders, here), near);
                    }
                }
                for child in tree.table.children(node).into_iter().flatten() {
                    if !nodes.contains(&child) && !Listed::holds(listed, child) {
                        self.walk_stops(child, (orders, here), near);
                    }
                }
                if near.found() {
                    return;
                }
                order.skip_children();
            } else if scope {
                // Its members are no stops, and the focus in one was taken
                // for the scope.
                order.skip_children();
            }
        }
    }

    /// Tab from `focus`, a member that takes text: the next member of its
    /// scope (the previous `back`), passing the nodes Tab passes (the
    /// controls, with Full Keyboard Access off); at that scope's end, the
    /// next member of the scope around it; `None` at the outermost scope's
    /// end, where Tab leaves it. Its arrows are the text's, so without this
    /// the other members would be out of the keys' reach. The members are
    /// taken in tree order: a container's own Tab order
    /// ([`super::Kids::tab_order`]) does not change it.
    #[cold]
    #[inline(never)]
    pub(super) fn tab_in_scope(&self, focus: NodeId, back: bool) -> Option<NodeId> {
        let tree = &self.tree;
        let skip = if self.input.tab_controls() {
            NodeFlags::NONE
        } else {
            NodeFlags::TAB_CONTROL
        };
        let scopes = (tree.table.ancestors(focus).skip(1))
            .filter(|&up| has(&tree.table, up, NodeFlags::FOCUS_SCOPE));
        for scope in scopes {
            let mut near = Near::new(Some(focus), back);
            tree.find_member(scope, |node| {
                // The focus, or the scope it is in, is met before the tests
                // of a stop: a control Tab passes may hold it, focused by a
                // click or a program.
                let inner = has(&tree.table, node, NodeFlags::FOCUS_SCOPE);
                if node == focus || (inner && within(&tree.table, focus, node)) {
                    near.pass();
                } else if !tree.skipped(node, skip) {
                    // A control Tab passes, or a scope of them, is none.
                    let member = if inner {
                        tree.scope_member(node, skip)
                    } else {
                        Some(node)
                    };
                    if let Some(member) = member {
                        near.stop(member);
                    }
                }
                near.found()
            });
            if !near.past {
                // The scan never met the focus (a zero-size one): Tab's
                // own scan counts from its place.
                return None;
            }
            let to = if back { near.before } else { near.after };
            if to.is_some() {
                return to;
            }
        }
        None
    }

    /// Ask for the focus to move among the members of `scope`
    /// ([`EventCx::focus_step_in_scope`]).
    fn ask_scope_step(&mut self, scope: NodeId, step: ScopeStep, wrap: bool) -> bool {
        let tree = &self.tree;
        debug_assert!(
            has(&tree.table, scope, NodeFlags::FOCUS_SCOPE),
            "{scope:?} steps the focus in a scope, and is none"
        );
        // A scope of controls whose member is none: without Full Keyboard
        // Access Tab passes that member unseen. Checked here, on an arrow,
        // where it costs a key's dispatch only.
        debug_assert!(
            !has(&tree.table, scope, NodeFlags::TAB_CONTROL)
                || tree.scope_member(scope, NodeFlags::TAB_CONTROL).is_none(),
            "{scope:?} is a focus scope of controls (TAB_CONTROL) with a member \
             that is no control: without Full Keyboard Access, Tab never stops at it"
        );
        // The member the focus is in: itself, or the scope of its own.
        let focus = tree
            .focus
            .filter(|&focus| focus != scope && within(&tree.table, focus, scope))
            .map(|focus| tree.outer_scope(focus, Some(scope)).unwrap_or(focus));
        let mut near = Near::new(focus, false);
        let (mut first, mut last) = (None, None);
        tree.find_member(scope, |node| {
            if has(&tree.table, node, NodeFlags::FOCUS_SCOPE)
                && tree.scope_member(node, NodeFlags::NONE).is_none()
            {
                return false;
            }
            first = first.or(Some(node));
            last = Some(node);
            if near.focus == Some(node) {
                near.pass();
            } else {
                near.stop(node);
            }
            false
        });
        let to = match step {
            ScopeStep::First => first,
            ScopeStep::Last => last,
            // With the focus on no member, either end.
            ScopeStep::Next if wrap || focus.is_none() => near.after.or(first),
            ScopeStep::Back if wrap || focus.is_none() => near.before.or(last),
            ScopeStep::Next => near.after,
            ScopeStep::Back => near.before,
        };
        let Some(to) = to.filter(|&to| Some(to) != focus) else {
            return false;
        };
        self.ask_key_focus(to);
        true
    }
}

impl EventCx<'_> {
    /// Move the focus among the members of this node's focus scope
    /// ([`NodeFlags::FOCUS_SCOPE`]): to the next or the previous one in tree
    /// order, going round at the ends when `wrap`, or to the first or the
    /// last. A member is a shown `FOCUSABLE` node in the scope, or a scope
    /// inside it. It lands with the input, as a key's focus: visible. False
    /// when the focus stays.
    pub fn focus_step_in_scope(&mut self, step: ScopeStep, wrap: bool) -> bool {
        let node = self.node();
        self.lease().phases.ask_scope_step(node, step, wrap)
    }
}

impl super::Lease<'_> {
    /// Give `container` a Tab order of its own, as
    /// [`Kids::tab_order`] does from its Build.
    pub fn set_tab_order(&mut self, container: NodeId, order: &[NodeId]) {
        self.phases
            .tree
            .set_tab_order(container, order.iter().copied());
    }
}

impl Kids<'_> {
    /// Give the node whose children these are a Tab order of its own: `order`
    /// first, in that order, then its other stops in tree order. Each is a
    /// descendant of it, a stop or a subtree of stops; one that is neither,
    /// or is gone, is passed. The order stays until another is given, or an
    /// empty one; equal to the last, it costs the compare.
    pub fn tab_order<I: IntoIterator<Item = NodeId>>(&mut self, order: I)
    where
        I::IntoIter: Clone,
    {
        let container = self.parent();
        self.tree_mut().set_tab_order(container, order.into_iter());
    }

    /// Give `node` the focus when the pop-up whose content holds it opens,
    /// in place of its first Tab stop
    /// ([`crate::overlay::Focus::Into`]). The last one named before it opens
    /// counts. Nothing outside a pop-up.
    pub fn initial_focus(&mut self, node: NodeId) {
        let Tree { table, overlay, .. } = self.tree_mut();
        let Some(overlay) = overlay.as_deref_mut() else {
            return;
        };
        if let Some(root) = table.ancestors(node).last()
            && overlay.popups.by_root(root).is_some()
        {
            *overlay.scopes.initial.entry(table, root, || node) = node;
        }
    }
}

/// Whether `node` is `root` or below it.
pub(super) fn within(table: &NodeTable, node: NodeId, root: NodeId) -> bool {
    table.ancestors(node).any(|up| up == root)
}
