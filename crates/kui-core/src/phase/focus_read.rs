//! The tracked read of the focused child ([`super::BuildCx::focused_child`]).
//!
//! A Build that reads it flags its node [`NodeFlags::READS_FOCUS`], and a
//! read that answers a node is kept with that answer ([`FocusReads`]). The
//! answer is taken on the focus's logical chain: the focus and its
//! ancestors to its root, then on from a pop-up's root to the node that
//! declared the pop-up, as [`Tree::logically_in`] counts. So a list's row
//! whose menu holds the focus is the list's focused child.
//!
//! A focus move ([`Tree::focus_moved`]) makes the new chain once and runs
//! the Build of each reader whose answer it changes: each kept answer the
//! chain no longer gives, and each flagged node on the chain that answered
//! none. A reader whose answer stays is not run. A pop-up that holds the
//! focus and is named in another node moves the chain with no focus move:
//! the same check runs at the re-test after the frame. A window where no
//! Build ever read pays one test a move, and a Build that never reads pays
//! nothing.
//!
//! A dead focus (unmounted, until dispatch's fallback moves it on) answers
//! none. The fallback is a move: it compares with what each reader last
//! read, not with the chain the focus had, so a reader that read the dead
//! focus, or read before its unmount, is corrected. A reader's flag is
//! cleared with the mark a move gives it, never at its Build's start: a
//! Build that stops reading keeps the flag until the next move that would
//! change its answer runs it once more.

use crate::node::{NodeFlags, NodeId};
use crate::overlay::MAX_POPUPS;

use super::dispatch::DEPTH;
use super::{BUILD, Tree, dirty};

/// The readers of the focused child: their last answers, and the move's
/// scratch chain. Kept in the window's cold side
/// ([`super::overlay::Overlay`]), made at the first read.
#[derive(Debug, Default)]
pub(crate) struct FocusReads {
    /// Each reader whose last read answered a node, with that node. A
    /// reader that answered none is not listed: its flag alone says it
    /// reads. Entries of unmounted readers go at the next move, or when a
    /// push would grow the list.
    answers: Vec<(NodeId, NodeId)>,
    /// The focus's logical chain, the focus first, made at each move. Its
    /// room is taken at the first read (a Build), so a move, in dispatch,
    /// allocates nothing for a chain within [`DEPTH`].
    chain: Vec<NodeId>,
}

impl Tree {
    /// The node before `node` on the focus's logical chain: the child of
    /// `node` the focus is in, or the pop-up root `node` declared when that
    /// pop-up holds the focus. `None` with no focus, a dead one, the focus
    /// on `node` itself, or the focus outside it.
    pub(super) fn focus_answer(&self, node: NodeId) -> Option<NodeId> {
        let mut at = self.focus.filter(|&focus| self.table.contains(focus))?;
        let mut before = None;
        // A host is never inside the pop-up it declared, so each hop leaves
        // a pop-up root behind; the bound only keeps the walk finite.
        for _ in 0..=MAX_POPUPS {
            let mut top = at;
            for up in self.table.ancestors(at) {
                if up == node {
                    return before;
                }
                before = Some(up);
                top = up;
            }
            at = self.popup_host(top)?;
        }
        None
    }

    /// The focus's logical chain into `chain`, the focus first (empty with
    /// no focus or a dead one).
    fn fill_focus_chain(&self, chain: &mut Vec<NodeId>) {
        chain.clear();
        let Some(mut at) = self.focus.filter(|&focus| self.table.contains(focus)) else {
            return;
        };
        for _ in 0..=MAX_POPUPS {
            let mut top = at;
            for up in self.table.ancestors(at) {
                chain.push(up);
                top = up;
            }
            match self.popup_host(top) {
                Some(host) => at = host,
                None => return,
            }
        }
    }

    /// `node`'s Build reads the focused child: flag it, keep its answer,
    /// and return it.
    pub(super) fn read_focus(&mut self, node: NodeId) -> Option<NodeId> {
        let answer = self.focus_answer(node);
        self.reads_focus = true;
        self.table
            .set_core_flags(node, NodeFlags::READS_FOCUS, true);
        let Self { table, overlay, .. } = self;
        let reads = &mut overlay.get_or_insert_with(Box::default).focus;
        if reads.chain.capacity() == 0 {
            reads.chain.reserve(DEPTH);
        }
        let answers = &mut reads.answers;
        // A linear find: the list holds one chain's readers, and the dead
        // ones until the next move.
        let kept = answers.iter().position(|&(reader, _)| reader == node);
        match (kept, answer) {
            (Some(i), Some(child)) => answers[i].1 = child,
            (Some(i), None) => {
                answers.swap_remove(i);
            }
            (None, Some(child)) => {
                // Unmounted readers' entries go before the list would grow.
                if answers.len() == answers.capacity() {
                    answers.retain(|&(reader, _)| table.contains(reader));
                }
                answers.push((node, child));
            }
            (None, None) => {}
        }
        answer
    }

    /// The focus moved, or a pop-up holding it was named in another node:
    /// run the Build of each reader whose answer changed, clearing its flag
    /// (its Build flags it again if it reads). Nothing when no Build ever
    /// read.
    pub(super) fn focus_moved(&mut self) {
        if !self.reads_focus {
            return;
        }
        // A compare covers every host move before it.
        self.host_moves_compared();
        let Some(overlay) = self.overlay.as_deref_mut() else {
            return;
        };
        let mut chain = std::mem::take(&mut overlay.focus.chain);
        let mut answers = std::mem::take(&mut overlay.focus.answers);
        self.fill_focus_chain(&mut chain);
        let mut i = 0;
        while i < answers.len() {
            let (reader, child) = answers[i];
            let now = chain
                .iter()
                .position(|&node| node == reader)
                .and_then(|at| at.checked_sub(1))
                .map(|at| chain[at]);
            // On the chain, so mounted.
            if now == Some(child) {
                i += 1;
                continue;
            }
            answers.swap_remove(i);
            self.mark_focus_reader(reader);
        }
        // The chain's flagged nodes that answered none answer one now: the
        // focus itself, first, answers none still.
        for &reader in chain.iter().skip(1) {
            let flagged = self
                .table
                .node(reader)
                .is_some_and(|node| node.flags().contains(NodeFlags::READS_FOCUS));
            if flagged && !answers.iter().any(|&(kept, _)| kept == reader) {
                self.mark_focus_reader(reader);
            }
        }
        let overlay = self
            .overlay
            .as_deref_mut()
            .expect("the cold side is kept once made");
        overlay.focus.chain = chain;
        overlay.focus.answers = answers;
    }

    /// Run `reader`'s Build next frame and clear its flag; nothing when it
    /// is not mounted.
    fn mark_focus_reader(&mut self, reader: NodeId) {
        if self
            .table
            .set_core_flags(reader, NodeFlags::READS_FOCUS, false)
        {
            dirty(&mut self.table, &mut self.work, reader, BUILD);
        }
    }
}
