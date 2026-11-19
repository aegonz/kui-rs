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
//!   otherwise staged for the frame (counted). Without mappable buffers the
//!   reported queue-write route is taken ([`UploadRoute`]).
//! - **Allocations** are split by [`regions`]: the renderer's own per steady
//!   frame are zero; wgpu's are counted apart.
//! - **`unsafe`** is denied crate-wide; only the mapped-upload module
//!   allows it, each block with its safety argument.
//!
//! The crate depends on no framework crate (`crates/kui`) and no text crate
//! (checked by `kui-test`'s `leaf_crate_dependencies`).

#![deny(unsafe_code)]

mod device;
mod encode;
mod gpu;
mod kinds;
pub mod regions;
mod store;
mod upload;
mod window;

pub use device::{DeviceOptions, DeviceShared, NoAdapter, upload_from_env};
pub use store::StoreStats;
pub use upload::{UploadRoute, UploadStats};
pub use window::{
    ApplyReport, Counters, FrameReport, Readback, RetainedTarget, WindowConfig, WindowRenderer,
};
