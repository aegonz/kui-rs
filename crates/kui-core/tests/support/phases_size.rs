//! The pinned size of `Phases`, one constant for every test that bounds
//! it: the exact pins in `palette_crossfade.rs`, and the upper bounds the
//! zero-allocation tests in `band_emitters.rs` and `text_shape_handle.rs`
//! check before they count. A re-pin moves them all at once.
//!
//! What the sizes hold, by re-pin: the overflow counter's count and last
//! offender are test-only. The window's menu words take 32 B of `Marks`,
//! and its bar 8 B of `Config`. The Paint wakes take 8 B of `Tree`: the
//! boxed table, which holds each node's slot. F-621's two hide/show bits
//! on `Layout` and the hidden-check counter fit padding in the default
//! build and take 8 B under the mutants feature (3432 -> 3440). The
//! window's host outbox handle takes 8 B in both (host-seam note B1a:
//! 3416 -> 3424, 3440 -> 3448). The read edges' two arenas each keep 32
//! classes' first free span inline (their free lists link through the
//! free spans, so a release or a first read never allocates), and the
//! free heads' list becomes one index (3424 -> 3616, 3448 -> 3632). Each
//! arena's largest class takes 8 B with its padding, and the work lists'
//! mount flag and unmount count fit padding (3616 -> 3632, 3632 -> 3648).
//! The tree's cold pop-up and owned-state side, one boxed pointer, takes
//! 8 B in both (3632 -> 3640, 3648 -> 3656). The menu words' app box takes
//! 8 B of `Marks` in both, its flags byte and the input serial their padding
//! (run-time menu titles, the one move for the app box: 3640 -> 3648,
//! 3656 -> 3664). The key focus moves from the input state into the
//! tree, its one field, where a Build's read of the focused child finds
//! it, with the one bit that read keeps (a host move waits in the pop-up
//! table's gate byte): the input state gives back 8 B and the tree takes
//! 16 B in the default build, 8 B under the mutants feature, whose test
//! bits leave the tree less padding (3648 -> 3656, 3664 -> 3664). A
//! release build's ids carry no tag: there the focus and its bit fill the
//! tree's padding and `Phases` keeps its size, 3600 B, which the crate
//! pins itself (a const check beside `Phases`), as the frame's loads are
//! laid out by it. The boxes a window uses again are three boxed pools, the
//! bodies' in the tree and the states' and the memos' in their tables: 8 B
//! each in every build (3656 -> 3680, 3664 -> 3688, 3600 -> 3624). The
//! window's locale facts are one box in its states, 8 B in every build
//! (3680 -> 3688, 3688 -> 3696, 3624 -> 3632). `Config::shown` is an
//! `Option<usize>`, 16 B in every build, while the awake counts sit inside
//! the boxed `Painter` and `awake_grew` fits `Work`'s padding
//! (3688 -> 3704, 3696 -> 3712, 3632 -> 3648).

/// `size_of::<Phases>()` in a debug build with neither the `mutants` nor
/// the `counters` feature: each id carries its debug tag.
pub const PHASES_BYTES: usize = 3704;

/// `size_of::<Phases>()` in a debug build with the `mutants` feature alone.
pub const PHASES_BYTES_MUTANTS: usize = 3712;

/// `size_of::<Phases>()` in a release build with neither feature: the ids
/// carry no tag. The crate pins the same number itself (the const check
/// beside `Phases`), which a re-pin moves with this one. A release build
/// with the `mutants` feature is not pinned.
pub const PHASES_BYTES_RELEASE: usize = 3648;
