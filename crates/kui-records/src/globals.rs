//! The frame globals: the one uniform every kind's shader reads.

use bytemuck::{Pod, Zeroable};

/// What every shader reads once per frame, at binding
/// [`crate::bindings::GLOBALS`]: 16 bytes, alignment 16, rewritten whole
/// when it changes.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `viewport` | the target's width and height in device pixels, then their reciprocals |
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct FrameGlobals {
    /// Width, height, 1/width and 1/height of the target, in device pixels.
    pub viewport: [f32; 4],
}

impl FrameGlobals {
    /// The globals for a target of `width` × `height` device pixels.
    pub fn for_target(width: u32, height: u32) -> Self {
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        Self {
            viewport: [w, h, 1.0 / w, 1.0 / h],
        }
    }
}

const _: () = {
    assert!(size_of::<FrameGlobals>() == 16);
    assert!(align_of::<FrameGlobals>() == 16);
    assert!(std::mem::offset_of!(FrameGlobals, viewport) == 0);
};
