use std::hash::Hash;

use rpds::{HashTrieMapSync, RedBlackTreeMapSync};
use rustc_hash::FxBuildHasher;

pub(super) type PersistentHashMap<Key, Value> = HashTrieMapSync<Key, Value, FxBuildHasher>;
pub(super) type PersistentOrderedMap<Key, Value> = RedBlackTreeMapSync<Key, Value>;

pub(super) fn hash_map<Key: Eq + Hash, Value>() -> PersistentHashMap<Key, Value> {
    HashTrieMapSync::new_with_hasher_and_ptr_kind(FxBuildHasher)
}

pub(super) fn ordered_map<Key: Ord, Value>() -> PersistentOrderedMap<Key, Value> {
    RedBlackTreeMapSync::new_sync()
}
