//! A window's drawing: its renderer and retained target ([`Drawing`]),
//! and the drawable a frame's target reaches ([`Blit`]).

use std::sync::Arc;

use kui_host::graphics::surface::SurfaceFrame;
use kui_render::{DeviceShared, RetainedTarget, WindowConfig, WindowRenderer};

use crate::window::Viewport;

/// A drawable a frame's retained target is copied onto
/// ([`UiCore::encode`](kui_host::app::window_loop::UiCore::encode)).
pub trait Blit {
    /// Copy `target` onto the drawable.
    fn blit(&mut self, target: &RetainedTarget);
}

impl Blit for SurfaceFrame {
    fn blit(&mut self, target: &RetainedTarget) {
        let (width, height) = target.size();
        self.encoder.copy_texture_to_texture(
            target.texture().as_image_copy(),
            self.texture.as_image_copy(),
            wgpu::Extent3d {
                width: width.min(self.texture.width()),
                height: height.min(self.texture.height()),
                depth_or_array_layers: 1,
            },
        );
    }
}

/// The headless surface's drawable: there is nothing to copy onto.
impl Blit for () {
    fn blit(&mut self, _target: &RetainedTarget) {}
}

/// A window's renderer and the retained target it draws into.
pub struct Drawing {
    shared: Arc<DeviceShared>,
    pub(crate) renderer: WindowRenderer,
    pub(crate) target: RetainedTarget,
}

impl Drawing {
    /// A renderer with `config`'s capacities and a target of `viewport`'s
    /// size, on `shared`'s device.
    pub fn new(shared: &Arc<DeviceShared>, config: WindowConfig, viewport: Viewport) -> Self {
        Self {
            shared: Arc::clone(shared),
            renderer: WindowRenderer::new(shared, config),
            target: RetainedTarget::new(shared, viewport.width, viewport.height),
        }
    }

    /// The retained target.
    pub const fn target(&self) -> &RetainedTarget {
        &self.target
    }

    /// The target's pixels (B, G, R, A: sRGB-encoded, rows packed) once
    /// every frame so far has drawn. Measurement only: it allocates and
    /// blocks.
    pub fn read_pixels(&self) -> Vec<u8> {
        self.target.read_pixels(&self.shared)
    }
}

impl std::fmt::Debug for Drawing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drawing")
            .field("target", &self.target.size())
            .finish()
    }
}
