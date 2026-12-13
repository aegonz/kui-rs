//! The builder's keys: a node's key mixes its call site into its scope's
//! seed.
//!
//! A call site is its file name, line and column ([`Location`]), read as
//! text: never its address. So a key is a function of the source and the
//! seeds alone, the same in a debug build, a release build with LTO and
//! one codegen unit, and a build with sixteen units, whatever is inlined
//! or monomorphized where (w-design ruling 1's condition: a key never
//! depends on optimisation). An address would not do: a helper inlined
//! at two calls has two `Location`s in a build with many codegen units
//! and one with fat LTO, so a helper called twice without a scope would
//! stop one build and match by position in another.
//!
//! A pop-up's key is the one exception: it is kept among its owner's
//! pop-ups, across every container the owner's view names, so one call
//! reached in many containers (each row of a list) must still give many
//! keys. Without an id it folds the node it is declared in, by that node's
//! slot and generation: a value of the run, not of the source, but the
//! same for as long as that node lives. A container that remounts names
//! its pop-up afresh, as it does its children.
//!
//! The file name is the path rustc was given, so two crates with a file
//! of one path, each naming a node at the same line and column under one
//! parent in one scope, share a key by construction: a debug build stops
//! there, and a scope (`Ui::scope`) parts them.
//!
//! The site is hashed first and the seed mixed in last, and the builder's
//! naming calls and this key path are always inlined into the view (the
//! node's binding is not): there the site is a constant, so in a release
//! build its hash folds to one and a key costs one mix and the finish,
//! three multiplies, as an address's would. Without the inlining, or in a
//! debug build, the file name's hash runs at each call: a loop over its
//! bytes.

#![expect(
    clippy::inline_always,
    reason = "the key path is inlined into the view, where the site is a constant and its hash folds"
)]

use std::panic::Location;

use kui_core::node::NodeId;

/// Tags that keep a site's input apart from an explicit key's, and both
/// from a pop-up's declaring node.
const SITE: u64 = 0x5155_e5be_7a1f_0c01;
const EXPLICIT: u64 = 0x2b6f_93d4_0e8c_51a7;
const DECLARED_IN: u64 = 0x7c1d_a6e2_39f4_b80d;

/// One step of the mix: `h` takes in `word`.
#[inline]
const fn absorb(h: u64, word: u64) -> u64 {
    (h ^ word)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .rotate_left(29)
}

/// splitmix64's finish: every input bit reaches every key bit.
#[inline]
const fn finish(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The hash of the call site at `file`, `line` and `column`: its file
/// name's bytes, their count, then the line and column.
#[inline(always)]
fn site_hash(file: &str, line: u32, column: u32) -> u64 {
    let file = file.as_bytes();
    let mut h = absorb(SITE, file.len() as u64);
    let mut chunks = file.chunks_exact(8);
    for chunk in &mut chunks {
        let mut word = [0; 8];
        word.copy_from_slice(chunk);
        h = absorb(h, u64::from_le_bytes(word));
    }
    let rest = chunks.remainder();
    let mut word = [0; 8];
    word[..rest.len()].copy_from_slice(rest);
    h = absorb(h, u64::from_le_bytes(word));
    absorb(h, u64::from(line) << 32 | u64::from(column))
}

/// The key of a call at `file`, `line` and `column` in a scope seeded
/// `seed`: the site's hash, then the seed.
#[inline(always)]
fn of_site(seed: u64, file: &str, line: u32, column: u32) -> u64 {
    finish(absorb(site_hash(file, line, column), seed))
}

/// `site`'s key with explicit key `key` mixed in.
#[inline(always)]
const fn with_key(site: u64, key: u64) -> u64 {
    finish(absorb(absorb(site, EXPLICIT), key))
}

/// The key of call site `at` in a scope seeded `seed`.
#[inline(always)]
pub(crate) fn site(seed: u64, at: &Location<'_>) -> u64 {
    of_site(seed, at.file(), at.line(), at.column())
}

/// The key of explicit key `key` given at call site `at` in a scope
/// seeded `seed`: two loops under one parent may give the same ids.
#[inline(always)]
pub(crate) fn explicit(seed: u64, at: &Location<'_>, key: u64) -> u64 {
    with_key(site(seed, at), key)
}

/// The key of a pop-up declared at call site `at` in a scope seeded
/// `seed`, in the node `parent`, at generation `generation`: with the id
/// `id` it was keyed by, [`explicit`]'s key, wherever it is declared;
/// without one, the site's key with `parent`'s slot and generation. The
/// generation is mixed in last.
#[inline(always)]
pub(crate) fn popup(
    seed: u64,
    at: &Location<'_>,
    id: Option<u64>,
    parent: NodeId,
    generation: u32,
) -> u64 {
    popup_in(
        site(seed, at),
        id,
        parent.index(),
        parent.generation(),
        generation,
    )
}

/// [`popup`]'s key from the site's key `site`: the declaring node is its
/// slot `slot` and its generation `node_generation`.
#[inline(always)]
fn popup_in(site: u64, id: Option<u64>, slot: u32, node_generation: u32, generation: u32) -> u64 {
    let site = match id {
        None => finish(absorb(
            absorb(site, DECLARED_IN),
            u64::from(slot) << 32 | u64::from(node_generation),
        )),
        Some(id) => with_key(site, id),
    };
    with_key(site, u64::from(generation))
}

/// The key the builder gives a call at `file`, `line` and `column` in a
/// scope seeded `seed` (with an explicit key, `key`): what a node's key is
/// a function of, for the key-stability test. Not for apps.
#[doc(hidden)]
#[must_use]
pub fn key_at(seed: u64, file: &str, line: u32, column: u32, key: Option<u64>) -> u64 {
    let site = of_site(seed, file, line, column);
    key.map_or(site, |key| with_key(site, key))
}

/// The keys each live builder named, in a debug build: a call site
/// reached twice under one parent is a bug the reconcile cannot see (it
/// mounts a second child of that key), so the builder stops it. One set
/// a nesting depth, kept by the thread with its capacity, so a warm Build
/// allocates nothing for it. Release builds have none: their duplicates
/// match by position through the reconcile's cursor.
#[cfg(debug_assertions)]
pub(crate) mod seen {
    use std::cell::{Cell, RefCell};
    use std::collections::HashSet;
    use std::hash::{BuildHasherDefault, Hasher};

    /// The keys are finished already: their bits are the hash.
    #[derive(Default)]
    pub(crate) struct Same(u64);

    impl Hasher for Same {
        fn finish(&self) -> u64 {
            self.0
        }

        fn write(&mut self, bytes: &[u8]) {
            for &byte in bytes {
                self.0 = self.0.rotate_left(8) ^ u64::from(byte);
            }
        }

        fn write_u64(&mut self, key: u64) {
            self.0 = key;
        }
    }

    type Keys = HashSet<u64, BuildHasherDefault<Same>>;

    thread_local! {
        /// The live builders' depth: the next one's set.
        static DEPTH: Cell<usize> = const { Cell::new(0) };
        static SEEN: RefCell<Vec<Keys>> = const { RefCell::new(Vec::new()) };
    }

    /// A builder starts: its depth, its set emptied.
    pub(crate) fn enter() -> usize {
        let depth = DEPTH.get();
        DEPTH.set(depth + 1);
        SEEN.with_borrow_mut(|seen| {
            if seen.len() <= depth {
                seen.resize_with(depth + 1, Keys::default);
            }
            seen[depth].clear();
        });
        depth
    }

    /// The builder at `depth` ends.
    pub(crate) fn leave(depth: usize) {
        DEPTH.set(depth);
    }

    /// The builder at `depth` names `key`: whether it had not yet.
    pub(crate) fn first(depth: usize, key: u64) -> bool {
        SEEN.with_borrow_mut(|seen| seen[depth].insert(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hidden twin computes what the builder does, for a site and an
    /// explicit key.
    #[test]
    fn key_at_is_the_builders_key() {
        let at = Location::caller();
        let (file, line, column) = (at.file(), at.line(), at.column());
        assert_eq!(site(7, at), key_at(7, file, line, column, None));
        assert_eq!(explicit(7, at, 42), key_at(7, file, line, column, Some(42)));
    }

    /// Every input changes the key: the seed, each part of the site, and
    /// the explicit key; a file name one byte longer too (the length is
    /// mixed in, so zero padding cannot hide it).
    #[test]
    fn every_input_changes_the_key() {
        let base = key_at(0, "src/a.rs", 10, 5, None);
        let others = [
            key_at(1, "src/a.rs", 10, 5, None),
            key_at(0, "src/b.rs", 10, 5, None),
            key_at(0, "src/a.rs", 11, 5, None),
            key_at(0, "src/a.rs", 10, 6, None),
            key_at(0, "src/a.rs", 10, 5, Some(0)),
            key_at(0, "src/a.rs\0", 10, 5, None),
            key_at(0, "src/a.rs", 5, 10, None),
        ];
        for (i, other) in others.iter().enumerate() {
            assert_ne!(base, *other, "input {i}");
        }
        assert_ne!(
            key_at(0, "src/a.rs", 10, 5, Some(1)),
            key_at(0, "src/a.rs", 10, 5, Some(2))
        );
    }

    /// A pop-up's key. Without an id it changes with the declaring node's
    /// slot, with that node's generation (a new node in a freed slot while
    /// the old one's pop-up still leaves), with the state's generation and
    /// with the site; it is not a keyed one's at the same site, id 0 too.
    /// With an id it is the explicit key with the state's generation, the
    /// same in any node, and changes with the id and the generation.
    #[test]
    fn a_pop_ups_key_folds_its_node_unless_it_has_an_id() {
        let site = key_at(0, "src/a.rs", 10, 5, None);
        let bare = popup_in(site, None, 3, 1, 1);
        let others = [
            popup_in(site, None, 4, 1, 1),
            popup_in(site, None, 3, 2, 1),
            popup_in(site, None, 3, 1, 2),
            popup_in(key_at(0, "src/a.rs", 11, 5, None), None, 3, 1, 1),
            popup_in(site, Some(0), 3, 1, 1),
            popup_in(site, None, 1, 3, 1),
        ];
        for (i, other) in others.iter().enumerate() {
            assert_ne!(bare, *other, "input {i}");
        }
        let keyed = popup_in(site, Some(7), 3, 1, 1);
        assert_eq!(keyed, popup_in(site, Some(7), 9, 4, 1), "any node");
        assert_eq!(keyed, with_key(key_at(0, "src/a.rs", 10, 5, Some(7)), 1));
        assert_ne!(keyed, popup_in(site, Some(8), 3, 1, 1));
        assert_ne!(keyed, popup_in(site, Some(7), 3, 1, 2));
    }
}
