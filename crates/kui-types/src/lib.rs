//! KUI's plain value types, shared by `kui`, `kui-text` and the crates
//! built beside them.
//!
//! The crate holds values with no behaviour beyond their own arithmetic.
//! It must never depend on another KUI crate, the view tree, winit or
//! wgpu; the one exception is `Color::to_wgpu`, behind the `wgpu` feature
//! that only `kui` turns on.
