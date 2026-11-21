//! The frame globals: the one uniform every kind's shader reads.

use bytemuck::{Pod, Zeroable};

/// What every shader reads once per frame, at binding
/// [`crate::bindings::GLOBALS`]: 48 bytes, alignment 16, rewritten whole
/// when it changes.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `viewport` | the target's width and height in device pixels, then their reciprocals |
/// | 16 | `scale` | the window's device pixels per root unit, x and y |
/// | 24 | `reserved` | 0 |
/// | 32 | `clear` | the colour the target is cleared to (linear, premultiplied RGBA) |
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct FrameGlobals {
    /// Width, height, 1/width and 1/height of the target, in device pixels.
    pub viewport: [f32; 4],
    /// The window's scale: device pixels per root unit, x and y (equal on
    /// every display so far). A glyph run whose row maps by exactly this
    /// scale and a translation draws its rasters texel for pixel; any other
    /// row takes the glyph kind's transformed path.
    pub scale: [f32; 2],
    pub(crate) reserved: [f32; 2],
    /// The clear colour, linear and premultiplied: what a damaged rect is
    /// filled with before it is drawn again, as a full redraw clears to it.
    pub clear: [f32; 4],
}

impl FrameGlobals {
    /// The globals for a target of `width` × `height` device pixels, at
    /// scale 1, cleared to transparent.
    pub fn for_target(width: u32, height: u32) -> Self {
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        Self {
            viewport: [w, h, 1.0 / w, 1.0 / h],
            scale: [1.0, 1.0],
            reserved: [0.0; 2],
            clear: [0.0; 4],
        }
    }

    /// The same globals cleared to `clear` (linear, premultiplied RGBA).
    pub const fn with_clear(mut self, clear: [f32; 4]) -> Self {
        self.clear = clear;
        self
    }

    /// The same globals at `scale` device pixels per root unit on both
    /// axes.
    pub const fn with_scale(mut self, scale: f32) -> Self {
        self.scale = [scale, scale];
        self
    }
}

const _: () = {
    assert!(size_of::<FrameGlobals>() == 48);
    assert!(align_of::<FrameGlobals>() == 16);
    assert!(std::mem::offset_of!(FrameGlobals, viewport) == 0);
    assert!(std::mem::offset_of!(FrameGlobals, scale) == 16);
    assert!(std::mem::offset_of!(FrameGlobals, reserved) == 24);
    assert!(std::mem::offset_of!(FrameGlobals, clear) == 32);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_starts_at_scale_1_and_takes_a_scale() {
        let globals = FrameGlobals::for_target(800, 0);
        assert_eq!(globals.viewport, [800.0, 1.0, 1.0 / 800.0, 1.0]);
        assert_eq!(globals.scale, [1.0, 1.0]);
        let retina = globals.with_scale(2.0);
        assert_eq!(retina.scale, [2.0, 2.0]);
        assert_eq!(retina.viewport, globals.viewport);
        assert_ne!(retina, globals, "a scale change rewrites the uniform");
        assert_eq!(retina.reserved, [0.0; 2]);
    }

    #[test]
    fn a_target_starts_transparent_and_takes_a_clear() {
        let globals = FrameGlobals::for_target(800, 600);
        assert_eq!(globals.clear, [0.0; 4]);
        let cleared = globals.with_clear([0.1, 0.2, 0.3, 1.0]).with_scale(2.0);
        assert_eq!(cleared.clear, [0.1, 0.2, 0.3, 1.0]);
        assert_eq!(
            (cleared.viewport, cleared.scale),
            (globals.viewport, [2.0, 2.0])
        );
        assert_ne!(cleared, globals, "a clear change rewrites the uniform");
    }
}
