//! KUI's renderer.
//!
//! The drawing thread takes a [`kui_records::FrameDelta`], copies its
//! record bytes into GPU slabs and draws every kind by vertex pulling from
//! those slabs into a retained target. One device ([`DeviceShared`]) serves
//! every window; each window ([`WindowRenderer`]) owns its slabs, store and
//! bind group.
//!
//! - **Uploads** go into persistently mapped shared buffers, in place once
//!   a zero-timeout poll says the window's last submission is complete,
//!   otherwise staged for the frame (counted); textures always take the
//!   staging ring. Without mappable buffers the reported queue-write route
//!   is taken ([`UploadRoute`]).
//! - **The store** keeps each segment's records in size-classed blocks of
//!   its kind's slab, frees them once the GPU is done with them, caps them
//!   with a byte budget (past it, a counted transient path), grows a full
//!   slab, and rebuilds from a FULL delta on RESYNC ([`StoreStats`]).
//! - **The encode** layers the runs so that a layer rises only where a
//!   different kind overlaps, and draws each (layer, kind) list through the
//!   order ring with one `vs_ordered` draw: draws do not grow with segments
//!   ([`EncodeStats`]).
//! - **Glyphs** draw coverage rasters from one heap the device's windows
//!   share, each window naming them through its own slot table, assigned
//!   in its deltas ([`GlyphStats`], [`AtlasStats`]). The heap holds RGBA
//!   rasters too, under an RGBA budget that orders evictions; they draw on
//!   the colour pipeline. The device's raster
//!   worker ([`RasterWorker`], on a thread its caller spawns) rasters the
//!   keys a window's first use or prewarm queues, through a
//!   [`RasterSource`] its caller builds over the fonts.
//! - **Allocations** are split by [`regions`]: the renderer's own per steady
//!   frame are zero; wgpu's are counted apart.
//! - **Pipelines**: this crate makes all of its render pipelines at device
//!   setup ([`DeviceShared::new`]), never during a frame: wgpu-hal 31
//!   compiles every Metal render pipeline twice (a plain one and one that
//!   can run from an indirect command buffer), so a pipeline made on demand
//!   would cost the frame that made it two compiles. A new kind or effect
//!   adds its pipelines there; a host or app that makes its own on the
//!   shared device pays the same two compiles for each.
//! - **`unsafe`** is denied crate-wide; only the mapped-upload module
//!   allows it, each block with its safety argument.
//!
//! The crate reaches no KUI crate but `kui-records` and `kui-types`: not the
//! core, the host or the text crate, and not winit (checked by kui-core's
//! `tests/dependency_gate.rs`).

#![deny(unsafe_code)]

mod atlas;
mod bounds_tree;
mod composite;
mod device;
mod encode;
mod gpu;
mod kinds;
mod raster_worker;
pub mod regions;
mod store;
mod upload;
mod window;

pub use atlas::{
    AtlasStats, DEFAULT_HEAP_BYTES as DEFAULT_GLYPH_HEAP_BYTES, GlyphRaster, GlyphStats,
    GlyphUnplaced,
};
pub use device::{DeviceOptions, DeviceShared, LockWaits, NoAdapter, upload_from_env};
pub use encode::{
    CutFallback, CutFallbacks, DIRECT_MIN, DamageStats, EncodeMode, EncodeStats, SLIM_MIN,
};
#[cfg(feature = "testing")]
pub use raster_worker::pad_raster;
pub use raster_worker::{
    CHUNK as RASTER_CHUNK, CHUNK_BUDGET as RASTER_CHUNK_BUDGET, Raster, RasterOut, RasterSource,
    RasterStop, RasterWorker,
};
pub use store::{RangeStoreStats, StoreStats};
pub use upload::{TextureWrite, UploadRoute, UploadStats};
pub use window::{
    ApplyReport, Counters, FrameReport, FullReason, Outcome, Readback, RetainedTarget,
    WindowConfig, WindowRenderer,
};

/// Whether `kui-render` was built with its test-only `testing` feature.
pub const TESTING_ENABLED: bool = cfg!(feature = "testing");
