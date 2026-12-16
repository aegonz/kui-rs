//! The plain-data vocabulary between KUI's app thread and its drawing
//! thread.
//!
//! Paint code writes **records**: fixed-size structs in the exact byte
//! layout the GPU reads, one array per kind, drawn by vertex pulling from
//! storage buffers. The drawing thread copies record bytes into GPU memory
//! and never rewrites a field. Each record ends with `row: u32, flags: u32`;
//! `row` indexes the resolved property rows (the world transform, opacity
//! and clip) and `flags` holds the common bits ([`flags`]) in bits 0-7 and
//! the kind's own bits from bit 8.
//!
//! What crosses between the threads in one frame is a [`FrameDelta`]: the
//! changed segments' runs of records copied into its pooled, 16-aligned
//! byte arena, segment removals, order-key edits, local property rows,
//! palette writes and glyph slot assignments. Each run carries its row and
//! footprint, so the drawing thread never scans records. A reused delta
//! allocates nothing.
//!
//! The crate reaches no KUI crate but `kui-types` and no GPU or window
//! crate, so paint code can write records without pulling in wgpu.
//! kui-core's `tests/dependency_gate.rs` checks this and holds its direct
//! dependencies to `bytemuck` and `kui-types`. Each GPU-visible struct's WGSL
//! declaration is exported from [`wgsl`], and the `records_match_wgsl` test
//! holds the Rust and WGSL layouts equal member by member.
//!
//! The crate denies `unsafe_code`: its only unsafe is the footprint
//! fold's NEON intrinsics, in one module that allows it, so new unsafe
//! needs an allow of its own.

#![deny(unsafe_code)]

mod arena;
pub mod bindings;
mod color;
mod dash;
mod delta;
mod emitter;
pub mod f16;
pub mod flags;
mod fold;
mod footprint;
mod globals;
mod handles;
#[cfg(test)]
mod layout_tests;
mod line;
mod quad;
mod record;
mod reserved;
mod row;
mod slots;
pub mod wgsl;

pub use arena::AlignedArena;
pub use color::{Paint, Paint32, PaletteEntry};
pub use dash::DashEntry;
pub use delta::{
    ARENA_BUDGET_BYTES, BaseDim, DeltaCapacity, DeltaFlags, FrameDelta, Layer, MixedRows,
    OrderEdit, PaletteRangeError, PaletteWrite, PresentTime, RANGE_MAX_POINTS, RangeTooLong,
    RangeWrite, Riders, RowWrite, Run, SegmentHeader, SegmentRecorder, SegmentWrite,
    SurfaceGeometry,
};
pub use emitter::{
    BurstSpec, DEFAULT_AMBIENT_PERIOD_S, EMITTER_LOOP, EMITTER_REBASE_INTERVAL_NS, EmitterBlend,
    EmitterCurve, EmitterGlobals, EmitterKind, EmitterRec, EmitterShape, MAX_BURST_PARTICLES,
    MIN_AMBIENT_PERIOD_MS, MIN_AMBIENT_PERIOD_S, RingSpec,
};
pub use fold::{FoldBudget, FoldReport};
pub use footprint::{AA_PAD_PX, Footprint, GivenBounds, RunFootprint, SNAP_PAD_PX};
pub use globals::FrameGlobals;
pub use handles::{GLYPH_SLOTS, IndexTooLarge, PropId, RangeId, RowIndex, SegmentId, SlotRef};
pub use line::{LineCap, LineRec};
pub use quad::{
    GradientAngle, QuadRadii, QuadRec, QuadVariant, ShadowShape, encode_gradient_angle,
};
pub use record::{KindId, Record};
pub use reserved::{EffectRec, GlyphRec, ImageRec, SeriesDrawRec, SpriteRec};
pub use row::{NO_PARENT, RowKind, RowLocal, RowResolved};
pub use slots::{GlyphKeyBits, SlotAssign, SlotAssignError, SlotEntry, SlotFormat};
