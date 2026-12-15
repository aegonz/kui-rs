//! Values that few nodes have, in a list by node: for a question few frames
//! ask, where a field on every node would cost them all.

use crate::node::{NodeId, NodeTable};

/// A value for each of a few nodes. The entries of unmounted nodes go before
/// the list would grow, so it holds no more than were mounted at once.
#[derive(Debug)]
pub(super) struct ByNode<T>(Vec<(NodeId, T)>);

impl<T> Default for ByNode<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> ByNode<T> {
    pub(super) const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn at(&self, node: NodeId) -> Option<usize> {
        self.0.iter().position(|&(of, _)| of == node)
    }

    pub(super) fn get(&self, node: NodeId) -> Option<&T> {
        self.at(node).map(|i| &self.0[i].1)
    }

    /// `node`'s value, made by `make` when it has none.
    pub(super) fn entry(
        &mut self,
        table: &NodeTable,
        node: NodeId,
        make: impl FnOnce() -> T,
    ) -> &mut T {
        let i = self.at(node).unwrap_or_else(|| {
            if self.0.len() == self.0.capacity() {
                self.0.retain(|&(of, _)| table.contains(of));
            }
            self.0.push((node, make()));
            self.0.len() - 1
        });
        &mut self.0[i].1
    }

    /// Take `node`'s value out.
    pub(super) fn take(&mut self, node: NodeId) -> Option<T> {
        let i = self.at(node)?;
        Some(self.0.swap_remove(i).1)
    }

    pub(super) fn get_mut(&mut self, node: NodeId) -> Option<&mut T> {
        self.at(node).map(|i| &mut self.0[i].1)
    }

    /// The nodes that have a value, mounted or not.
    pub(super) fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.0.iter().map(|&(node, _)| node)
    }
}
