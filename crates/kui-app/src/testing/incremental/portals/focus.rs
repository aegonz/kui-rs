//! The focus the arms' pop-ups take and give back ([`Arm`](super::Arm)),
//! as kui-core moves it: `open_focus`, `restore_focus` and the exits'
//! retire in `phase/popups.rs`; `take_asked`, `set_focus`,
//! `focus_gate`, `check_live` and `below_modal` in `phase/dispatch.rs`.
//!
//! The oracle sends no input and asks no focus, so only the pop-ups move
//! it, and only to an arm's root or to none (see [`Arm`](super::Arm)):
//! - an arm's opening placement keeps the node asked for (by a pop-up
//!   opened before it in the same frame, a modal one or one it is declared
//!   in, where that can take the focus), else the restore waiting, else the
//!   focus it finds, followed back past the pop-ups on their way out, as
//!   its return target, and asks the focus into its root. Every ask waits for
//!   the next take: in the dispatch (after its dismissals, and as its
//!   exits settle, before their roots unmount) and at the re-test after a
//!   frame;
//! - a close (a dismissal delivered, a sweep, but not a modal's opening)
//!   with the focus in it, or with none when it took one, asks the focus
//!   back to its return target when that can take it: the weakest ask,
//!   which an opening's ask overrides. A fade gives up a focus still in it
//!   once a dispatch or a re-test settles it, and the focus goes to none;
//! - a move from one node to another dismisses each open popover that
//!   held the one and does not hold the other ([`Why::FocusOut`]), heard
//!   at the next dispatch;
//! - while a modal root is up, nothing below the topmost one takes the
//!   focus, and its mount clears a focus below it at the re-test after
//!   its frame; a focus whose root unmounted goes to none there too.
//!
//! [`Pops::replay_refocuses`] tells a fresh window's replay that would
//! move the focus as no live step did: it opens the pop-ups one a step,
//! so each arm takes the focus in turn, and a popover the live window
//! keeps open beside a later one (both opened in one frame, or the first
//! below a modal then) would close.

use kui_core::overlay::{MAX_POPUPS, Tier};

use super::{Aim, Ask, Entry, Key, Life, Pops, Why};

impl Pops {
    /// The node with the focus.
    pub(in crate::testing::incremental) const fn focus(&self) -> Option<Key> {
        self.focus
    }

    /// The model's focus, its ask waiting, and each entry's part in them,
    /// for a failure's text.
    pub(in crate::testing::incremental) fn focus_story(&self) -> String {
        let entries: Vec<String> = self
            .list
            .iter()
            .map(|e| {
                format!(
                    "{}:{:?} {:?} {:?} ret {:?}{}{}",
                    e.owner,
                    e.root,
                    e.pop.arm,
                    e.life,
                    e.ret,
                    if e.took { " took" } else { "" },
                    if e.retired { " retired" } else { "" },
                )
            })
            .collect();
        format!(
            "focus {:?}, asked {:?}, order {:?}, entries [{}]",
            self.focus,
            self.asked,
            self.order,
            entries.join("; ")
        )
    }

    /// Whether `node` is a mounted pop-up node.
    fn mounted(&self, node: Key) -> bool {
        self.nodes.contains_key(&node)
    }

    /// Whether `node` is a mounted root that takes the focus
    /// (`FOCUSABLE`): an arm's, fading or not.
    fn focusable(&self, node: Key) -> bool {
        self.by_root(node)
            .is_some_and(|i| self.list[i].pop.arm.takes_focus())
    }

    /// `Phases::below_modal`: `node`'s root lies below the topmost modal
    /// root that is open (an inert one holds nothing) and is not `past`.
    fn below_modal(&self, node: Key, past: Option<Key>) -> bool {
        let Some(top) = self.top_of(node) else {
            return false;
        };
        for &at in self.order.iter().rev() {
            if at == top {
                return false;
            }
            let modal = self.by_root(at).is_some_and(|i| {
                let e = &self.list[i];
                e.pop.modal && e.life == Life::Open
            });
            if modal && Some(at) != past {
                return true;
            }
        }
        false
    }

    /// The node a close's restore waits to give the focus to.
    const fn pending_restore(&self) -> Option<Key> {
        match self.asked {
            Ask::Restore(to) => Some(to),
            _ => None,
        }
    }

    /// `Phases::ask_restore`: the weakest ask, over a waiting restore only
    /// when `over`; a waiting retire is weaker still.
    const fn ask_restore(&mut self, to: Key, over: bool) {
        let weaker = match self.asked {
            Ask::No | Ask::Retire => true,
            Ask::Restore(_) => over,
            Ask::To(_) => false,
        };
        if weaker {
            self.asked = Ask::Restore(to);
        }
    }

    /// `Phases::restore_focus`: entry `i` closes, its root `root` still
    /// mounted. With the focus in it, or with none when it took one, the
    /// focus is asked back to its return target, when that can take it.
    /// An arm's anchor is a window edge, and no focus is ever in a generic
    /// pop-up, so the anchor is never the fallback.
    pub(super) fn restore_focus(&mut self, i: usize, root: Key) {
        let (ret, took) = (self.list[i].ret, self.list[i].took);
        let waits = self.pending_restore();
        let into = waits.is_some_and(|node| self.logically_in(node, root));
        let inside = into
            || match self.focus.filter(|&node| self.mounted(node)) {
                Some(node) => self.logically_in(node, root),
                None => took,
            };
        if !inside {
            return;
        }
        debug_assert!(
            matches!(self.list[i].pop.aim, Aim::Window(_)),
            "a focus in a pop-up anchored to a node: its anchor is the fallback"
        );
        let (ret, _) = self.past_closing(ret);
        let stale = into || waits.is_some_and(|node| self.in_fading_root(node));
        if let Some(to) = ret.filter(|&node| self.takes_back(node, root)) {
            self.cover.restores[0] += 1;
            self.cover.restores_past_modal += u64::from(self.below_modal(to, None));
            self.ask_restore(to, stale);
        }
    }

    /// `Phases::retire_root`: a fading root gives up a focus in it, unless
    /// an ask waits.
    pub(super) fn retire(&mut self, root: Key) {
        if self.focus.is_some_and(|node| self.logically_in(node, root)) && !self.asked.waits() {
            self.asked = Ask::Retire;
            self.cover.retires += 1;
        }
    }

    /// `Phases::settle_exits`'s first half: each fade not yet retired
    /// gives up its input, in the table's order.
    pub(super) fn retire_fading(&mut self) {
        for i in 0..self.list.len() {
            let e = self.list[i];
            if !e.life.fading() || e.retired {
                continue;
            }
            self.list[i].retired = true;
            if let Some(root) = e.root {
                self.retire(root);
            }
        }
    }

    /// `Phases::takes_back`: whether `node` can take the focus from the
    /// pop-up rooted at `root`.
    fn takes_back(&self, node: Key, root: Key) -> bool {
        self.focusable(node)
            && !self.logically_in(node, root)
            && !self.below_modal(node, Some(root))
            && !self.in_fading_root(node)
    }

    /// `Phases::past_closing`: `ret` followed back past the pop-ups on their
    /// way out, and how many there were.
    fn past_closing(&self, mut ret: Option<Key>) -> (Option<Key>, u64) {
        let mut passed = 0;
        for _ in 0..MAX_POPUPS {
            let closing = ret.and_then(|node| {
                self.list.iter().find(|e| {
                    e.life != Life::Open && e.root.is_some_and(|root| self.logically_in(node, root))
                })
            });
            let Some(closing) = closing else {
                break;
            };
            ret = closing.ret;
            passed += 1;
        }
        (ret, passed)
    }

    /// `Phases::asked_before`: the node an ask waits to give the focus to,
    /// when that can take it back from entry `i`, rooted at `root`, and lies
    /// in a modal pop-up or in one `i` is declared in.
    fn asked_before(&self, i: usize, root: Key) -> Option<Key> {
        let Ask::To(node) = self.asked else {
            return None;
        };
        if !self.takes_back(node, root) {
            return None;
        }
        let (j, top) = (self.host_entry(node)?, self.top_of(node)?);
        let held = j != i && (self.list[j].pop.modal || self.logically_in(self.list[i].host, top));
        held.then_some(node)
    }

    /// `Phases::open_focus`: entry `i`'s opening placement is written. It
    /// keeps the node asked for, else the restore waiting, else the focus it
    /// finds, followed back past the pop-ups on their way out, and an arm
    /// asks the focus into its root (its pane takes none, and names none).
    pub(super) fn open_focus(&mut self, i: usize) {
        let asked = (self.list[i].root).and_then(|root| self.asked_before(i, root));
        self.cover.asked_targets += u64::from(asked.is_some());
        let restore = self.pending_restore().filter(|&node| self.mounted(node));
        let live = self.focus.filter(|&node| self.mounted(node));
        let (ret, passed) = self.past_closing(asked.or(restore).or(live));
        self.cover.chased += u64::from(passed > 0 && ret.is_some());
        let e = &mut self.list[i];
        e.ret = ret;
        if let Some(root) = e.root.filter(|_| e.pop.arm.takes_focus()) {
            e.took = true;
            self.asked = Ask::To(root);
        }
    }

    /// `Phases::take_asked`: the ask waiting lands, if its node can take
    /// the focus; then a focus in a fading pop-up goes to none.
    pub(super) fn take_asked(&mut self) {
        let ask = std::mem::take(&mut self.asked);
        let to = match ask {
            Ask::No => return,
            Ask::To(node) | Ask::Restore(node) => Some(node),
            Ask::Retire => None,
        };
        if let Some(node) = to.filter(|&node| self.focusable(node)) {
            let moved = self.set_focus(Some(node));
            if moved && matches!(ask, Ask::Restore(_)) {
                self.cover.restores[1] += 1;
            }
        }
        if self.focus.is_some_and(|node| self.in_fading_root(node)) {
            self.set_focus(None);
        }
    }

    /// `Phases::set_focus`, as far as the oracle reaches it: the modal
    /// trap, a fading pop-up taking none, a waiting restore dropped, and
    /// the popovers the move leaves dismissed. Returns whether it moved.
    fn set_focus(&mut self, to: Option<Key>) -> bool {
        let from = self.focus;
        if from == to {
            return false;
        }
        let mut to = to;
        if let Some(node) = to
            && self.below_modal(node, None)
        {
            if from.is_none_or(|from| self.mounted(from)) {
                self.cover.trapped += 1;
                return false;
            }
            to = None;
        }
        if let Some(node) = to
            && self.in_fading_root(node)
        {
            if from.is_none_or(|from| self.mounted(from) && !self.in_fading_root(from)) {
                return false;
            }
            to = None;
        }
        if matches!(self.asked, Ask::Restore(_)) {
            self.asked = Ask::No;
        }
        if let (Some(from), Some(to)) = (from, to) {
            self.focus_gate(from, to);
        }
        self.focus = to;
        let kind = match to {
            None => 2,
            Some(_) if from.is_none() => 0,
            Some(_) => 1,
        };
        self.cover.focus_moves[kind] += 1;
        true
    }

    /// `Phases::focus_gate`: each open popover that held `from` and does
    /// not hold `to` is owed its dismissal, with the pop-ups declared in it.
    fn focus_gate(&mut self, from: Key, to: Key) {
        for i in 0..self.list.len() {
            let e = self.list[i];
            let Some(root) = e.root else {
                continue;
            };
            if e.life == Life::Open
                && e.pop.arm.focus_out()
                && self.logically_in(from, root)
                && !self.logically_in(to, root)
            {
                self.owe(i, Why::FocusOut);
            }
        }
    }

    /// The re-test's full path after a frame (`Phases::check_live`): a
    /// focus whose root unmounted goes to none (an arm's root is a table
    /// root: nothing above it on its last path takes the focus), and a
    /// modal root's mount clears a focus below it.
    pub(super) fn check_live(&mut self) {
        if self.focus.is_some_and(|node| !self.mounted(node)) {
            self.cover.dropped += 1;
            self.set_focus(None);
        }
        if std::mem::take(&mut self.modal_clear)
            && self.focus.is_some_and(|node| self.below_modal(node, None))
        {
            self.cover.modal_clears += 1;
            self.set_focus(None);
        }
    }

    /// Whether a fresh window's replay of `order` (its pop-ups opened one
    /// a step, see [`Self::replay_pops`]) moves the focus out of a popover
    /// it keeps open: each arm's opening takes the focus unless a modal
    /// root above it traps the ask, and a modal's mount clears a focus
    /// below it, as in the live window.
    pub(super) fn replay_refocuses(&self, order: &[&Entry]) -> bool {
        // The fresh window's pop-up roots, bottom to top, and whether each
        // is modal: each mounts after the roots of its tier.
        let mut roots: Vec<(Key, Tier, bool)> = Vec::with_capacity(order.len());
        let below = |roots: &[(Key, Tier, bool)], node: Key| {
            for &(at, _, modal) in roots.iter().rev() {
                if at == node {
                    return false;
                }
                if modal {
                    return true;
                }
            }
            false
        };
        let mut focus: Option<Key> = None;
        for (n, e) in order.iter().enumerate() {
            let Some(root) = e.root else {
                continue;
            };
            let at = roots
                .iter()
                .position(|&(_, tier, _)| tier > e.tier)
                .unwrap_or(roots.len());
            roots.insert(at, (root, e.tier, e.pop.modal));
            if e.pop.arm.takes_focus() && !below(&roots, root) {
                if let Some(from) = focus {
                    let leaves = order[..n].iter().any(|o| {
                        o.pop.arm.focus_out()
                            && o.root.is_some_and(|held| {
                                self.logically_in(from, held) && !self.logically_in(root, held)
                            })
                    });
                    if leaves {
                        return true;
                    }
                }
                focus = Some(root);
            }
            if e.pop.modal && focus.is_some_and(|node| below(&roots, node)) {
                focus = None;
            }
        }
        false
    }
}
