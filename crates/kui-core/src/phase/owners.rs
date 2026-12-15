//! Which states each node owns: the ones its init made
//! ([`super::InitCx::state`]), kept by the core from the init to their
//! removal, so no body can forget one or name another's.
//!
//! A window where no node owns a state has none of this: it is in the
//! tree's cold side ([`super::overlay::Overlay`]), reached at an unmount
//! only for a node with [`crate::node::NodeFlags::OWNS_STATE`].

use super::state::{ErasedStateId, Owned};
use crate::node::NodeId;

/// The owners, and the states of the ones that left.
#[derive(Debug, Default)]
pub(super) struct Owners {
    /// By node slot: its owner's place in [`Self::list`], from 1 (0: the
    /// node there owns nothing).
    at: Vec<u32>,
    /// Each owner and its states. An empty place holds its last owner's.
    list: Vec<(NodeId, Owned)>,
    /// The empty places.
    free: Vec<u32>,
    /// The states of nodes unmounted and not yet removed
    /// ([`super::Phases::free_owned`]).
    gone: Vec<ErasedStateId>,
    /// The owned states made and not yet removed through [`Self::gone`] (an
    /// app's own removal of one leaves it counted: room to spare, never
    /// too little).
    live: usize,
}

impl Owners {
    /// `node`, in a table of `slots` slots, owns `made`. Every list gets
    /// its room here, in the frame that mounts it: however many owners
    /// leave at once, none grows.
    pub(super) fn insert(&mut self, node: NodeId, slots: usize, made: Owned) {
        if self.at.len() < slots {
            self.at.resize(slots, 0);
        }
        let place = if let Some(place) = self.free.pop() {
            self.list[place as usize] = (node, made);
            place
        } else {
            self.list.push((node, made));
            self.free.reserve(self.list.len());
            u32::try_from(self.list.len() - 1).expect("fewer owners than node slots")
        };
        let at = &mut self.at[node.index() as usize];
        debug_assert_eq!(*at, 0, "{node:?} owns states its slot's last node left");
        *at = place + 1;
        self.live += made.len();
        self.gone.reserve(self.live.saturating_sub(self.gone.len()));
    }

    /// What `node`, which is mounted, owns: `None` when that is nothing.
    pub(super) fn get(&self, node: NodeId) -> Option<&Owned> {
        let place = self.at.get(node.index() as usize)?.checked_sub(1)?;
        let (owner, states) = self.list.get(place as usize)?;
        (*owner == node).then_some(states)
    }

    /// `node` left: queue what it owned for its removal, once. Its slot may
    /// hold a new node by now, but none that owns a state: the init that
    /// makes one runs in a Build, after this.
    pub(super) fn leave(&mut self, node: NodeId) {
        let Some(at) = self.at.get_mut(node.index() as usize) else {
            return;
        };
        let Some(place) = at.checked_sub(1) else {
            return;
        };
        let (owner, states) = &self.list[place as usize];
        if *owner != node {
            return;
        }
        *at = 0;
        self.gone.extend(states.iter());
        self.free.push(place);
    }

    /// Whether states wait for their removal.
    pub(super) const fn owes_frees(&self) -> bool {
        !self.gone.is_empty()
    }

    /// The waiting states, to remove; [`Self::removed`] takes the list back.
    pub(super) fn take_gone(&mut self) -> Vec<ErasedStateId> {
        let gone = std::mem::take(&mut self.gone);
        self.live = self.live.saturating_sub(gone.len());
        gone
    }

    /// The states of `gone` are removed: keep its room.
    pub(super) fn removed(&mut self, mut gone: Vec<ErasedStateId>) {
        gone.clear();
        self.gone = gone;
    }
}

#[cfg(all(test, not(loom)))]
impl Owners {
    /// How many owned states can leave before a list grows.
    pub(super) fn room(&self) -> usize {
        self.gone.capacity()
    }
}
