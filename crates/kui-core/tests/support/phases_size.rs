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
//! (run-time menu titles, U0, the one move for the app box: 3640 -> 3648,
//! 3656 -> 3664).

/// `size_of::<Phases>()` with neither the `mutants` nor the `counters`
/// feature.
pub const PHASES_BYTES: usize = 3648;

/// `size_of::<Phases>()` with the `mutants` feature alone.
pub const PHASES_BYTES_MUTANTS: usize = 3664;
