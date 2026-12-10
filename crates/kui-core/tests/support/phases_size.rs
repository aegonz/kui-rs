//! The pinned size of `Phases`, one constant for every test that bounds
//! it: the exact pins in `palette_crossfade.rs`, and the upper bounds the
//! zero-allocation tests in `band_emitters.rs` and `text_shape_handle.rs`
//! check before they count. A re-pin moves them all at once.

/// `size_of::<Phases>()` with neither the `mutants` nor the `counters`
/// feature.
pub const PHASES_BYTES: usize = 3616;

/// `size_of::<Phases>()` with the `mutants` feature alone.
pub const PHASES_BYTES_MUTANTS: usize = 3632;
