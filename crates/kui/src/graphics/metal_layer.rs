//! The window surface's `CAMetalLayer` (macOS).
//!
//! wgpu-hal creates the layer, as a sublayer of the window view's own layer
//! (raw-window-metal), and keeps it behind a lock
//! (`wgpu_hal::metal::Surface::render_layer`); these calls reach it through
//! `wgpu::Surface::as_hal`, which finds no layer when the surface is not a
//! Metal surface. Nothing in wgpu-hal or raw-window-metal writes the
//! properties set here: raw-window-metal's observer writes only the layer's
//! `contentsScale` and `frame`.

use objc2_core_graphics_03::CGColor;
use objc2_quartz_core_03::{
    CALayerContentsGravity, CAMetalLayer, CATransaction, kCAGravityBottomLeft, kCAGravityTopLeft,
};

use crate::style::Color;

/// Set up a new window's layer, in one lock of it:
/// - paint the part no drawable covers with `background`: the whole layer
///   before the first frame, and the strip a live resize reveals;
/// - pin the drawable to the layer's visual top-left corner, so a live
///   resize crops the last frame (shrink) or shows it beside that strip
///   (grow) until a frame of the new size arrives, instead of stretching it.
///
/// `false` when the surface is not Metal.
pub(crate) fn configure_layer(surface: &wgpu::Surface<'_>, background: Color) -> bool {
    with_layer(surface, |layer| {
        let [red, green, blue, alpha] = srgb_unit(background);
        let color = CGColor::new_srgb(red, green, blue, alpha);
        layer.setBackgroundColor(Some(&color));
        layer.setContentsGravity(top_left_gravity(layer.contentsAreFlipped()));
    })
}

/// The gravity constant that pins contents to the visual top-left corner.
///
/// Core Animation names its gravity constants for a layer whose y axis
/// points up. When a layer's contents are flipped, "top" and "bottom" swap:
/// `kCAGravityBottomLeft` is then the visual top-left corner. Whether they
/// are depends on the layer and every layer above it (winit's view is
/// flipped, so AppKit flips its layer, and the Metal layer inherits that),
/// so the layer is asked rather than assumed.
fn top_left_gravity(contents_are_flipped: bool) -> &'static CALayerContentsGravity {
    // SAFETY: framework-provided constants, immutable for the process's
    // lifetime.
    unsafe {
        if contents_are_flipped {
            kCAGravityBottomLeft
        } else {
            kCAGravityTopLeft
        }
    }
}

/// `color`'s sRGB channels and alpha, each in 0..=1, as `CGColor::new_srgb`
/// takes them (`Color` holds sRGB bytes).
fn srgb_unit(color: Color) -> [f64; 4] {
    [color.r, color.g, color.b, color.a].map(|channel| f64::from(channel) / 255.0)
}

fn with_layer(surface: &wgpu::Surface<'_>, apply: impl FnOnce(&CAMetalLayer)) -> bool {
    // SAFETY: the hal surface is used only to lock its layer and set layer
    // properties, which wgpu-hal itself does under the same lock when it
    // configures; nothing here replaces the layer or touches a drawable.
    let Some(hal) = (unsafe { surface.as_hal::<wgpu::hal::api::Metal>() }) else {
        return false;
    };
    let layer = hal.render_layer().lock();
    // One nested transaction with implicit actions off: a change to an
    // animatable property (the background) must not fade in over a quarter
    // second. Its commit restores the enclosing transaction's setting.
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    apply(&layer);
    CATransaction::commit();
    true
}

#[cfg(test)]
mod tests {
    use objc2_06::rc::Retained;
    use objc2_06::{ClassType, msg_send};
    use objc2_core_graphics_03::{CGColorSpace, kCGColorSpaceSRGB};
    use objc2_quartz_core_03::{CALayer, CATransaction};

    use super::*;

    /// A Metal-only instance and a surface on `layer`, with no window.
    fn surface_on(layer: &CAMetalLayer) -> (wgpu::Instance, wgpu::Surface<'static>) {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let ptr = std::ptr::from_ref(layer)
            .cast_mut()
            .cast::<std::ffi::c_void>();
        // SAFETY: `layer` is a live `CAMetalLayer`; wgpu-hal retains it, and
        // every test drops the surface before the layer.
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(ptr))
        }
        .expect("a Metal surface on a CAMetalLayer");
        (instance, surface)
    }

    fn metal_layer() -> Retained<CAMetalLayer> {
        // SAFETY: `+new` on `CAMetalLayer` takes no arguments and returns a
        // retained, initialised layer.
        unsafe { msg_send![CAMetalLayer::class(), new] }
    }

    fn gravity(layer: &CAMetalLayer) -> Retained<CALayerContentsGravity> {
        layer.contentsGravity()
    }

    /// A layer that is not flipped is pinned with `kCAGravityTopLeft`.
    #[test]
    fn top_left_gravity_reaches_an_unflipped_layer() {
        let layer = metal_layer();
        let (_instance, surface) = surface_on(&layer);
        assert!(!layer.contentsAreFlipped());
        assert!(configure_layer(&surface, Color::BLACK));
        // SAFETY: a framework-provided constant.
        assert_eq!(&*gravity(&layer), unsafe { kCAGravityTopLeft });
        drop(surface);
    }

    /// Under a flipped superlayer, as wgpu's layer sits under winit's
    /// flipped view, the visual top-left corner is `kCAGravityBottomLeft`.
    #[test]
    fn top_left_gravity_follows_a_flipped_superlayer() {
        let root = CALayer::new();
        root.setGeometryFlipped(true);
        let layer = metal_layer();
        root.addSublayer(&layer);
        let (_instance, surface) = surface_on(&layer);
        assert!(layer.contentsAreFlipped(), "the sublayer inherits the flip");
        assert!(configure_layer(&surface, Color::BLACK));
        // SAFETY: a framework-provided constant.
        assert_eq!(&*gravity(&layer), unsafe { kCAGravityBottomLeft });
        drop(surface);
    }

    /// A new window's layer gets both its background and its gravity.
    #[test]
    fn configure_layer_sets_the_background_and_the_gravity() {
        let root = CALayer::new();
        root.setGeometryFlipped(true);
        let layer = metal_layer();
        root.addSublayer(&layer);
        let (_instance, surface) = surface_on(&layer);
        assert!(configure_layer(&surface, Color::rgb(1, 2, 3)));
        assert!(layer.backgroundColor().is_some(), "the background is set");
        // SAFETY: a framework-provided constant.
        assert_eq!(&*gravity(&layer), unsafe { kCAGravityBottomLeft });
        drop(surface);
    }

    /// The layer's properties are set inside a Core Animation transaction
    /// with implicit actions disabled, so a change to an animatable property
    /// (the background) cannot fade in; the caller's setting is restored.
    #[test]
    fn layer_properties_are_set_with_actions_disabled() {
        let layer = metal_layer();
        let (_instance, surface) = surface_on(&layer);
        let before = CATransaction::disableActions();
        let mut inside = None;
        assert!(with_layer(&surface, |_| {
            inside = Some(CATransaction::disableActions());
        }));
        assert_eq!(inside, Some(true), "actions are disabled while setting");
        assert_eq!(CATransaction::disableActions(), before, "and restored");
        drop(surface);
    }

    /// The layer's background is the window's background colour, in sRGB.
    #[test]
    fn layer_background_matches_window_options() {
        let background = crate::window::WindowOptions::new("test")
            .background(Color::rgba(255, 51, 0, 204))
            .background;
        assert_eq!(srgb_unit(background), [1.0, 0.2, 0.0, 0.8]);
        let layer = metal_layer();
        let (_instance, surface) = surface_on(&layer);
        assert!(configure_layer(&surface, background));
        let color = layer.backgroundColor().expect("a background colour");
        let count = CGColor::number_of_components(Some(&color));
        assert_eq!(count, 4, "an sRGB colour has three channels and alpha");
        // SAFETY: `components` points at `count` CGFloats owned by `color`,
        // which outlives the slice.
        let components =
            unsafe { std::slice::from_raw_parts(CGColor::components(Some(&color)), count) };
        assert_eq!(components, [1.0, 0.2, 0.0, 0.8]);
        // Four components hold in any RGB space: the colour is tagged sRGB.
        let space = CGColor::color_space(Some(&color));
        let name = CGColorSpace::name(space.as_deref());
        // SAFETY: a framework-provided constant.
        let srgb = unsafe { kCGColorSpaceSRGB };
        assert!(name.as_deref() == Some(srgb), "the background is in sRGB");
        drop(surface);
    }
}
