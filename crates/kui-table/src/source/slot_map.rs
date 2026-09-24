use std::sync::Arc;

use super::TableDataError;

const RADIX_BITS: u32 = 4;
const RADIX_WIDTH: usize = 1 << RADIX_BITS;
const RADIX_LEVELS: u32 = u64::BITS / RADIX_BITS;

pub(crate) struct SlotMap<Value> {
    root: Option<Arc<SlotNode<Value>>>,
    len: u64,
}

impl<Value> Clone for SlotMap<Value> {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
            len: self.len,
        }
    }
}

enum SlotNode<Value> {
    Branch([Option<Arc<SlotNode<Value>>>; RADIX_WIDTH]),
    Leaf(Arc<Value>),
}

impl<Value> Default for SlotMap<Value> {
    fn default() -> Self {
        Self { root: None, len: 0 }
    }
}

impl<Value> SlotMap<Value> {
    pub(crate) const fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn get(&self, slot: u64) -> Option<Arc<Value>> {
        let mut node = self.root.as_ref()?;
        for level in 0..RADIX_LEVELS {
            match &**node {
                SlotNode::Branch(children) => {
                    node = children[nibble(slot, level)].as_ref()?;
                }
                SlotNode::Leaf(_) => return None,
            }
        }
        match &**node {
            SlotNode::Leaf(value) => Some(Arc::clone(value)),
            SlotNode::Branch(_) => None,
        }
    }

    pub(crate) fn insert(&self, slot: u64, value: Value) -> Result<Self, TableDataError> {
        let existed = self.get(slot).is_some();
        let len = if existed {
            self.len
        } else {
            self.len
                .checked_add(1)
                .ok_or_else(|| TableDataError::invalid("slot map length exhausted"))?
        };
        Ok(Self {
            root: Some(insert_node(self.root.as_ref(), slot, 0, Arc::new(value))),
            len,
        })
    }

    #[cfg(test)]
    pub(crate) fn remove(&self, slot: u64) -> Self {
        if self.get(slot).is_none() {
            return self.clone();
        }
        Self {
            root: remove_node(self.root.as_ref(), slot, 0),
            len: self.len - 1,
        }
    }

    pub(crate) fn for_each(&self, mut visitor: impl FnMut(u64, &Value)) {
        if let Some(root) = &self.root {
            visit_node(root, 0, 0, &mut visitor);
        }
    }

    #[cfg(test)]
    pub(crate) fn storage_nodes(&self) -> usize {
        self.root.as_ref().map_or(0, |root| count_nodes(root))
    }
}

fn nibble(slot: u64, level: u32) -> usize {
    let shift = u64::BITS - RADIX_BITS * (level + 1);
    ((slot >> shift) & (RADIX_WIDTH as u64 - 1)) as usize
}

fn empty_children<Value>() -> [Option<Arc<SlotNode<Value>>>; RADIX_WIDTH] {
    std::array::from_fn(|_| None)
}

fn insert_node<Value>(
    current: Option<&Arc<SlotNode<Value>>>,
    slot: u64,
    level: u32,
    value: Arc<Value>,
) -> Arc<SlotNode<Value>> {
    if level == RADIX_LEVELS {
        return Arc::new(SlotNode::Leaf(value));
    }
    let mut children = match current.map(AsRef::as_ref) {
        Some(SlotNode::Branch(children)) => children.clone(),
        Some(SlotNode::Leaf(_)) | None => empty_children(),
    };
    let index = nibble(slot, level);
    children[index] = Some(insert_node(
        children[index].as_ref(),
        slot,
        level + 1,
        value,
    ));
    Arc::new(SlotNode::Branch(children))
}

#[cfg(test)]
fn remove_node<Value>(
    current: Option<&Arc<SlotNode<Value>>>,
    slot: u64,
    level: u32,
) -> Option<Arc<SlotNode<Value>>> {
    let current = current?;
    if level == RADIX_LEVELS {
        return None;
    }
    let SlotNode::Branch(existing) = &**current else {
        return Some(Arc::clone(current));
    };
    let mut children = existing.clone();
    let index = nibble(slot, level);
    children[index] = remove_node(children[index].as_ref(), slot, level + 1);
    if children.iter().all(Option::is_none) {
        None
    } else {
        Some(Arc::new(SlotNode::Branch(children)))
    }
}

fn visit_node<Value>(
    node: &SlotNode<Value>,
    level: u32,
    prefix: u64,
    visitor: &mut impl FnMut(u64, &Value),
) {
    match node {
        SlotNode::Leaf(value) => visitor(prefix, value),
        SlotNode::Branch(children) => {
            let shift = u64::BITS - RADIX_BITS * (level + 1);
            for (index, child) in children.iter().enumerate() {
                if let Some(child) = child {
                    visit_node(
                        child,
                        level + 1,
                        prefix | ((index as u64) << shift),
                        visitor,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
fn count_nodes<Value>(node: &SlotNode<Value>) -> usize {
    match node {
        SlotNode::Leaf(_) => 1,
        SlotNode::Branch(children) => {
            1 + children
                .iter()
                .flatten()
                .map(|child| count_nodes(child))
                .sum::<usize>()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_are_constant_depth_and_preserve_old_roots() {
        let empty = SlotMap::default();
        let first = empty.insert(0, 10).unwrap();
        let second = first.insert(u64::MAX, 20).unwrap();
        let replaced = second.insert(0, 30).unwrap();
        let removed = replaced.remove(u64::MAX);

        assert_eq!(empty.get(0).as_deref(), None);
        assert_eq!(first.get(0).as_deref(), Some(&10));
        assert_eq!(second.get(u64::MAX).as_deref(), Some(&20));
        assert_eq!(replaced.get(0).as_deref(), Some(&30));
        assert_eq!(removed.get(u64::MAX).as_deref(), None);
        assert_eq!(second.len(), 2);
        assert_eq!(removed.len(), 1);
        assert!(replaced.storage_nodes() <= second.storage_nodes() + RADIX_LEVELS as usize);
    }

    #[test]
    fn iteration_recovers_sparse_numeric_slots_in_order() {
        let map = SlotMap::default()
            .insert(9, "nine")
            .unwrap()
            .insert(1, "one")
            .unwrap()
            .insert(u64::MAX, "max");
        let map = map.unwrap();
        let mut seen = Vec::new();
        map.for_each(|slot, value| seen.push((slot, *value)));
        assert_eq!(seen, vec![(1, "one"), (9, "nine"), (u64::MAX, "max")]);
    }

    #[test]
    fn length_exhaustion_rejects_without_wrapping() {
        let exhausted = SlotMap::<u64> {
            root: None,
            len: u64::MAX,
        };
        assert!(exhausted.insert(1, 1).is_err());
        assert_eq!(exhausted.len(), u64::MAX);
    }
}
