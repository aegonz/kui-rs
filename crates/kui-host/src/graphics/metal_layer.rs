//! The window surface's `CAMetalLayer` (macOS).
//!
//! KUI makes the window's Metal layer itself, a `WindowLayer`, and gives
//! it to wgpu when it creates the window's surface
//! (`create_window_surface`). wgpu-hal then keeps it behind a lock
//! (`wgpu_hal::metal::Surface::render_layer`) and calls its `nextDrawable`
//! for every drawable it acquires; `configure_layer` reaches it through
//! `wgpu::Surface::as_hal`, which finds no layer when the surface is not a
//! Metal surface. The layer sits where raw-window-metal put the one wgpu
//! made before: a sublayer of the view's own layer that follows its bounds
//! and scale. Nothing in wgpu-hal writes the properties `configure_layer`
//! sets.
//!
//! Its `zPosition` (1.0, `WINDOW_LAYER_Z`) puts it over the view layer's
//! other sublayers, whatever their order: AppKit adds a subview's layer
//! (the text view's) to the view's layer when it builds or rebuilds that
//! view's layer tree, and can put it after this one.
//!
//! With a [`DrawableTap`], which every KUI window's layer has, the layer
//! adds one presented handler to each drawable it hands out and notes the
//! drawable's id; the handler writes the drawable's presented time into the
//! tap's ring. The handler and the window loop share the ring and
//! nothing else.
//!
//! Cost, in every build. Every acquire passes through the override: a
//! `super` dispatch to `nextDrawable` and an `Option` check, then two
//! Objective-C messages, `addPresentedHandler:` (Metal copies the layer's
//! one heap block, which is a retain) and `drawableID`, and one relaxed
//! store. The handler, on a thread Metal picks, sends `drawableID` and
//! `presentedTime` and pushes one ring entry: atomics only, no lock, no
//! allocation. The surface also keeps the window alive (`Arc<Window>`).
//!
//! Untestable without a window: whether the handlers fire for drawables on
//! screen, and the presented times they report. The layer's geometry, its
//! hand-off to wgpu, the acquires through it and the tap are tested here
//! headless.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use block2_06::RcBlock;
use kui_frame::{PRESENTED_RING_CAPACITY, PresentedEntry, PresentedRing};
use objc2_06::rc::{Retained, Weak};
use objc2_06::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2_06::{AnyThread, ClassType, DefinedClass, define_class, msg_send};
use objc2_core_graphics_03::CGColor;
use objc2_foundation_03::{
    NSDictionary, NSKeyValueChangeKey, NSKeyValueChangeNewKey, NSKeyValueObservingOptions,
    NSNumber, NSObjectNSKeyValueObserverRegistration, NSString, NSValue, ns_string,
};
use objc2_metal_03::MTLDrawable;
use objc2_quartz_core_03::{
    CALayer, CALayerContentsGravity, CAMetalDrawable, CAMetalLayer, CATransaction,
    kCAGravityBottomLeft, kCAGravityTopLeft,
};

use kui_types::Color;

/// What a window's layer shares with the window loop: the ring its
/// drawables' presented handlers write, and the id of the drawable its last
/// `nextDrawable` returned.
///
/// The handlers run on a thread Metal picks and touch only the ring. The
/// last-acquired id is written in `nextDrawable`, which wgpu calls on the
/// window loop's thread inside `get_current_texture`, and read there right
/// after.
#[derive(Debug)]
pub struct DrawableTap {
    ring: PresentedRing,
    /// The last acquired drawable's id + 1 (0 = none yet; ids start at 0).
    last_acquired: AtomicU64,
}

impl DrawableTap {
    /// A tap with an empty ring. Its only allocation.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            ring: PresentedRing::new(PRESENTED_RING_CAPACITY),
            last_acquired: AtomicU64::new(0),
        })
    }

    /// The ring the presented handlers write.
    #[inline]
    pub const fn ring(&self) -> &PresentedRing {
        &self.ring
    }

    /// The id of the drawable the layer's last `nextDrawable` returned.
    #[inline]
    pub fn last_acquired(&self) -> Option<u64> {
        self.last_acquired.load(Ordering::Relaxed).checked_sub(1)
    }

    fn note_acquired(&self, drawable_id: u64) {
        self.last_acquired
            .store(drawable_id.wrapping_add(1), Ordering::Relaxed);
    }

    fn note_presented(&self, drawable_id: u64, presented_host_s: f64) {
        self.ring.push(PresentedEntry {
            drawable_id,
            presented_host_s,
        });
    }
}

/// Discarded drawables a [`DrawableBook`] remembers: more than the layer
/// has in flight, so a dropped drawable's reading, which arrives within a
/// few refreshes, still finds its entry.
pub(crate) const DISCARDED_CAPACITY: usize = 8;

/// The window loop's book of the drawable it holds: which one a present
/// shows, and which ones it dropped without a present.
///
/// Metal reports every drawable it hands out, presented or not (a dropped
/// one with no time), so the book is what tells a dropped drawable's
/// reading from a frame's. Fixed size; it never allocates.
#[derive(Debug, Default)]
pub struct DrawableBook {
    held: Option<u64>,
    discarded: [Option<u64>; DISCARDED_CAPACITY],
    next: usize,
}

impl DrawableBook {
    pub const fn new() -> Self {
        Self {
            held: None,
            discarded: [None; DISCARDED_CAPACITY],
            next: 0,
        }
    }

    /// An acquire returned drawable `drawable_id` (`None`: no id known). A
    /// drawable still held was dropped by the acquire's caller.
    #[inline]
    pub fn acquired(&mut self, drawable_id: Option<u64>) {
        self.discard();
        self.held = drawable_id;
    }

    /// The held drawable was presented: its id, once.
    #[inline]
    pub const fn presented(&mut self) -> Option<u64> {
        self.held.take()
    }

    /// The held drawable was dropped without a present.
    #[inline]
    pub fn discard(&mut self) {
        if let Some(drawable_id) = self.held.take() {
            self.discarded[self.next] = Some(drawable_id);
            self.next = (self.next + 1) % DISCARDED_CAPACITY;
        }
    }

    /// Whether `drawable_id` was dropped unpresented; forgets it.
    #[inline]
    pub fn take_discarded(&mut self, drawable_id: u64) -> bool {
        self.discarded
            .iter_mut()
            .find(|entry| **entry == Some(drawable_id))
            .map(Option::take)
            .is_some()
    }
}

type PresentedHandler = RcBlock<dyn Fn(NonNull<ProtocolObject<dyn MTLDrawable>>)>;

/// A [`WindowLayer`]'s state.
pub(crate) struct WindowLayerIvars {
    /// The view's layer this one follows. Weak: the view's layer holds this
    /// one as a sublayer.
    root: Weak<CALayer>,
    /// The tap and the one handler block every drawable gets, or neither.
    tap: Option<(Arc<DrawableTap>, PresentedHandler)>,
}

const _: () = assert!(
    align_of::<WindowLayerIvars>() <= 8,
    "objc2 0.6 registers no ivars aligned past 8 bytes"
);

define_class!(
    /// The window's Metal layer: a `CAMetalLayer` that follows its view's
    /// layer, and taps the drawables it hands out.
    //
    // SAFETY:
    // - CAMetalLayer has no subclassing requirements this breaks: the
    //   subclass calls super's `nextDrawable` and returns its drawable
    //   unchanged, and forwards key-value notifications it did not register.
    // - `Drop` calls no overridden method and does not retain the layer.
    #[unsafe(super(CAMetalLayer, CALayer, NSObject))]
    #[name = "KuiWindowMetalLayer"]
    #[ivars = WindowLayerIvars]
    pub(crate) struct WindowLayer;

    impl WindowLayer {
        #[unsafe(method_id(nextDrawable))]
        fn next_drawable(&self) -> Option<Retained<ProtocolObject<dyn CAMetalDrawable>>> {
            // SAFETY: super's `nextDrawable` takes no arguments and returns
            // a drawable or nil.
            let drawable: Option<Retained<ProtocolObject<dyn CAMetalDrawable>>> =
                unsafe { msg_send![super(self), nextDrawable] };
            if let (Some(drawable), Some((tap, handler))) = (&drawable, &self.ivars().tap) {
                // SAFETY: the block is a live heap block this layer owns;
                // Metal copies it, which for a heap block is a retain.
                unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(handler)) };
                tap.note_acquired(drawable.drawableID() as u64);
            }
            drawable
        }

        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            key_path: Option<&NSString>,
            object: Option<&AnyObject>,
            change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            context: *mut c_void,
        ) {
            if context != Self::observer_context() {
                // SAFETY: the superclass's own method, with its signature.
                return unsafe {
                    msg_send![
                        super(self),
                        observeValueForKeyPath: key_path,
                        ofObject: object,
                        change: change,
                        context: context,
                    ]
                };
            }
            self.follow_root(key_path, change);
        }
    }
);

impl Drop for WindowLayer {
    fn drop(&mut self) {
        // A view layer that went first took its observers with it.
        if let Some(root) = self.ivars().root.load() {
            // SAFETY: `new` registered this layer for these key paths.
            unsafe {
                root.removeObserver_forKeyPath(self, ns_string!("contentsScale"));
                root.removeObserver_forKeyPath(self, ns_string!("bounds"));
            }
        }
    }
}

impl WindowLayer {
    /// A layer added as a sublayer of `root`, at its bounds and scale and
    /// following them. With a `tap`, its drawables report their presented
    /// times there.
    pub fn new(root: &CALayer, tap: Option<Arc<DrawableTap>>) -> Retained<Self> {
        let tap = tap.map(|tap| {
            let ring_tap = Arc::clone(&tap);
            let handler: PresentedHandler =
                RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
                    // SAFETY: Metal hands the handler the live drawable.
                    let drawable = unsafe { drawable.as_ref() };
                    ring_tap.note_presented(drawable.drawableID() as u64, drawable.presentedTime());
                });
            (tap, handler)
        });
        let this = Self::alloc().set_ivars(WindowLayerIvars {
            root: Weak::new(root),
            tap,
        });
        // SAFETY: CAMetalLayer's initializer on a fresh allocation.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        // Set before it joins the tree, so it is never drawn under a
        // sibling.
        this.setZPosition(WINDOW_LAYER_Z);
        root.addSublayer(&this);
        // Observed rather than autoresized, as raw-window-metal does: on
        // macOS 14 and later an autoresizing mask can leave fractional
        // bounds that do not reach the sublayer. `Initial` sets the values
        // now.
        let options = NSKeyValueObservingOptions::New | NSKeyValueObservingOptions::Initial;
        // SAFETY: `Drop` removes the observers before the layer is freed.
        unsafe {
            root.addObserver_forKeyPath_options_context(
                &this,
                ns_string!("contentsScale"),
                options,
                Self::observer_context(),
            );
            root.addObserver_forKeyPath_options_context(
                &this,
                ns_string!("bounds"),
                options,
                Self::observer_context(),
            );
        }
        this
    }

    /// Tells this class's notifications from its superclass's.
    fn observer_context() -> *mut c_void {
        std::ptr::from_ref::<AnyClass>(Self::class())
            .cast_mut()
            .cast()
    }

    /// Take the view layer's new scale or bounds, in one nested transaction
    /// with implicit actions off: an open transaction alone does not stop a
    /// quarter-second animation, which top-left gravity would show during a
    /// live resize. Its commit restores the enclosing setting. Main thread,
    /// on a resize or a scale change only.
    fn follow_root(
        &self,
        key_path: Option<&NSString>,
        change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
    ) {
        // SAFETY: a framework-provided constant.
        let key = unsafe { NSKeyValueChangeNewKey };
        let Some(new) = change.and_then(|change| change.objectForKey(key)) else {
            return;
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        if key_path == Some(ns_string!("contentsScale")) {
            if let Ok(scale) = new.downcast::<NSNumber>() {
                self.setContentsScale(scale.as_cgfloat());
            }
        } else if key_path == Some(ns_string!("bounds")) {
            // The frame, not just the bounds: it keeps the view layer's
            // origin too.
            if let Some(bounds) = new.downcast::<NSValue>().ok().and_then(|v| v.get_rect()) {
                self.setFrame(bounds);
            }
        }
        CATransaction::commit();
    }
}

/// A window layer's `zPosition`: over its siblings' (0 unless set), so it
/// composites over them in any sublayer order (module doc).
pub(crate) const WINDOW_LAYER_Z: f64 = 1.0;

/// Whether a window's Metal layer is a sublayer of `root`, a view's layer,
/// and nothing composites over it: no sibling has a higher `zPosition`, or
/// an equal one and comes after it. Main thread.
pub(crate) fn window_layer_on_top(root: &CALayer) -> bool {
    // SAFETY: `sublayers` is a plain property read.
    let Some(sublayers) = (unsafe { root.sublayers() }) else {
        return false;
    };
    // The highest `zPosition` before the window layer, then its own.
    let mut before = f64::NEG_INFINITY;
    let mut window = None;
    for index in 0..sublayers.count() {
        let layer = sublayers.objectAtIndex(index);
        let z = layer.zPosition();
        match window {
            None if layer.isKindOfClass(WindowLayer::class()) => {
                if before > z {
                    return false;
                }
                window = Some(z);
            }
            None => before = before.max(z),
            Some(window) if z >= window => return false,
            Some(_) => {}
        }
    }
    window.is_some()
}

/// A surface on the window's own layer, made and added under the view's
/// layer, or `None` when the window is not an AppKit window.
///
/// Call it on the main thread, as wgpu's own surface creation for a window
/// is.
///
/// The surface does not keep the window alive: the caller keeps it at
/// least as long as the surface, so the layer's view outlives its acquires.
///
/// Crate-only: [`super::WindowSurface::new`], which runs on the main
/// thread, is its one caller.
pub(crate) fn create_window_surface(
    instance: &wgpu::Instance,
    window: &winit::window::Window,
    tap: Option<Arc<DrawableTap>>,
) -> Option<wgpu::Surface<'static>> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    // SAFETY: the borrowed handle keeps `ns_view` a live NSView for this
    // call, and window handles are used on the main thread.
    let view: &NSObject = unsafe { appkit.ns_view.cast().as_ref() };
    // SAFETY: `setWantsLayer:` takes a BOOL; `layer` returns the view's
    // layer, which a view that wants one has.
    let root: Option<Retained<CALayer>> = unsafe {
        let _: () = msg_send![view, setWantsLayer: true];
        msg_send![view, layer]
    };
    let layer = WindowLayer::new(&*root?, tap);
    // SAFETY: the layer is live and wgpu-hal retains it; the view's layer
    // holds it too, until the view goes.
    unsafe { surface_on_layer(instance, &layer) }.ok()
}

/// A Metal-only instance and a surface on the window layer, by the path a
/// window's surface takes (tests: a bare layer, no window).
#[cfg(test)]
pub(crate) fn test_surface_on(layer: &WindowLayer) -> (wgpu::Instance, wgpu::Surface<'static>) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    // SAFETY: the layer is live; wgpu-hal retains it, and every test drops
    // the surface before the layer.
    let surface = unsafe { surface_on_layer(&instance, layer) }.expect("a Metal surface");
    (instance, surface)
}

/// A wgpu surface on `layer`.
///
/// # Safety
///
/// `layer` must be live; wgpu-hal retains it.
unsafe fn surface_on_layer(
    instance: &wgpu::Instance,
    layer: &WindowLayer,
) -> Result<wgpu::Surface<'static>, wgpu::CreateSurfaceError> {
    let ptr = std::ptr::from_ref(layer).cast_mut().cast::<c_void>();
    // SAFETY: the caller's.
    unsafe { instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(ptr)) }
}

/// Set up a new window's layer, in one lock of it:
/// - paint the part no drawable covers with `background`: the whole layer
///   before the first frame, and the strip a live resize reveals;
/// - pin the drawable to the layer's visual top-left corner, so a live
///   resize crops the last frame (shrink) or shows it beside that strip
///   (grow) until a frame of the new size arrives, instead of stretching it.
///
/// `false` when the surface is not Metal.
///
/// Crate-only: [`super::WindowSurface::new`], which runs on the main
/// thread, is its one caller.
pub(crate) fn configure_layer(surface: &wgpu::Surface<'_>, background: Color) -> bool {
    with_layer(surface, |layer| {
        paint_background(layer, background);
        layer.setContentsGravity(top_left_gravity(layer.contentsAreFlipped()));
    })
}

/// Update the window surface's `CAMetalLayer` background colour at runtime
/// (`F-219`), inside a `CATransaction` with implicit actions disabled so a
/// theme switch flips resize-edge colour immediately without fading.
///
/// `false` when the surface is not Metal.
pub(crate) fn set_layer_background(surface: &wgpu::Surface<'_>, background: Color) -> bool {
    with_layer(surface, |layer| {
        paint_background(layer, background);
    })
}

/// Convert `background` into an sRGB `NSColor` backed by `CGColor::new_srgb`.
fn srgb_ns_color(background: Color) -> Option<Retained<AnyObject>> {
    let [red, green, blue, alpha] = srgb_unit(background);
    let cg_color = CGColor::new_srgb(red, green, blue, alpha);
    let cls = AnyClass::get(c"NSColor")?;
    // SAFETY: `+[NSColor colorWithCGColor:]` accepts a live `CGColorRef` and
    // returns an autoreleased `NSColor` or nil.
    unsafe { msg_send![cls, colorWithCGColor: &*cg_color] }
}

/// Update both the native `NSWindow` background colour and its content view's
/// backing `CALayer` background colour at runtime (`F-219`).
///
/// Must be called on the main thread (AppKit `NSWindow`). Returns `false` if
/// `window` is not an AppKit window or has no attached `NSWindow`.
pub(crate) fn set_window_background(window: &winit::window::Window, background: Color) -> bool {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return false;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return false;
    };
    let Some(ns_color) = srgb_ns_color(background) else {
        return false;
    };
    // SAFETY: the borrowed handle keeps `ns_view` a live `NSView` for this
    // call on the main thread.
    let view: &NSObject = unsafe { appkit.ns_view.cast().as_ref() };
    // SAFETY: `-[NSView window]` returns the enclosing `NSWindow` or nil.
    let ns_window: Option<Retained<AnyObject>> = unsafe { msg_send![view, window] };
    let updated_window = if let Some(ns_window) = ns_window {
        // SAFETY: `-[NSWindow setBackgroundColor:]` takes an `NSColor *`.
        let (): () = unsafe { msg_send![&*ns_window, setBackgroundColor: &*ns_color] };
        true
    } else {
        false
    };
    // SAFETY: `-[NSView layer]` returns the view's root `CALayer` or nil.
    let root: Option<Retained<CALayer>> = unsafe { msg_send![view, layer] };
    if let Some(root) = root {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        paint_background(&root, background);
        CATransaction::commit();
    }
    updated_window
}

/// Set `layer`'s background to `background`, as an sRGB `CGColor`.
fn paint_background(layer: &CALayer, background: Color) {
    let [red, green, blue, alpha] = srgb_unit(background);
    let color = CGColor::new_srgb(red, green, blue, alpha);
    layer.setBackgroundColor(Some(&color));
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

/// The two layer properties a configure leaves for KUI to check, read
/// back after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayerFlags {
    /// `displaySyncEnabled`, which wgpu-hal sets from the present mode.
    pub(crate) display_sync: bool,
    /// `framebufferOnly`, which wgpu-hal sets on every configure: on only
    /// when the usage is exactly a render attachment, so a drawable a pass
    /// may also sample, copy or store into turns it off.
    pub(crate) framebuffer_only: bool,
}

/// The layer's [`LayerFlags`]; `None` when the surface is not Metal.
///
/// One read of both, under wgpu-hal's lock and with no transaction: every
/// configure calls it, on the frame thread.
pub(crate) fn layer_flags(surface: &wgpu::Surface<'_>) -> Option<LayerFlags> {
    // SAFETY: the hal surface is used only to lock its layer and read two
    // properties, which wgpu-hal itself writes under the same lock.
    let hal = unsafe { surface.as_hal::<wgpu::hal::api::Metal>() }?;
    let layer = hal.render_layer().lock();
    Some(LayerFlags {
        display_sync: layer.displaySyncEnabled(),
        framebuffer_only: layer.framebufferOnly(),
    })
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
    use objc2_06::runtime::NSObjectProtocol;
    use objc2_06::{ClassType, msg_send};
    use objc2_core_graphics_03::{CGColorSpace, kCGColorSpaceSRGB};
    use objc2_quartz_core_03::{CAAction, CALayer, CALayerDelegate, CATransaction};

    use super::*;
    // The tests that make a device hold it (F-255); the rest open none.
    use crate::graphics::METAL_DEVICE;

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; the probe only
        // counts the action lookups Core Animation asks it for.
        #[unsafe(super(NSObject))]
        #[name = "KuiTestActionProbe"]
        #[ivars = std::cell::Cell<usize>]
        struct ActionProbe;

        unsafe impl NSObjectProtocol for ActionProbe {}

        unsafe impl CALayerDelegate for ActionProbe {
            #[unsafe(method_id(actionForLayer:forKey:))]
            fn action_for_layer(
                &self,
                _layer: &CALayer,
                _key: &NSString,
            ) -> Option<Retained<ProtocolObject<dyn CAAction>>> {
                self.ivars().set(self.ivars().get() + 1);
                None
            }
        }
    );

    impl ActionProbe {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(std::cell::Cell::new(0));
            // SAFETY: NSObject's initializer on a fresh allocation.
            unsafe { msg_send![super(this), init] }
        }
    }

    use super::test_surface_on as window_surface_on;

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

    /// The layer's background is the given colour, in sRGB.
    #[test]
    fn layer_background_is_the_given_colour_in_srgb() {
        let background = Color::rgba(255, 51, 0, 204);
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

    /// `set_layer_background` (F-219) updates the bare `CAMetalLayer`'s sRGB
    /// background colour immediately with implicit actions disabled.
    #[test]
    fn set_layer_background_updates_srgb_without_animation() {
        let initial = Color::rgb(12, 16, 20);
        let updated = Color::rgba(255, 204, 102, 255);
        let layer = metal_layer();
        let probe = ActionProbe::new();
        layer.setDelegate(Some(ProtocolObject::from_ref(&*probe)));
        let (_instance, surface) = surface_on(&layer);
        assert!(configure_layer(&surface, initial));

        CATransaction::begin();
        CATransaction::setDisableActions(false);
        let before = probe.ivars().get();
        assert!(set_layer_background(&surface, updated));
        let asked = probe.ivars().get() - before;
        let enclosing = CATransaction::disableActions();
        CATransaction::commit();
        layer.setDelegate(None);

        assert_eq!(asked, 0, "runtime background update must not animate");
        assert!(!enclosing, "enclosing transaction keeps its actions flag");
        let color = layer.backgroundColor().expect("updated background colour");
        let count = CGColor::number_of_components(Some(&color));
        assert_eq!(count, 4);
        // SAFETY: `components` points at `count` CGFloats owned by `color`.
        let components =
            unsafe { std::slice::from_raw_parts(CGColor::components(Some(&color)), count) };
        assert_eq!(components, [1.0, 0.8, 0.4, 1.0]);
        drop(surface);
    }

    /// `srgb_ns_color` constructs a live AppKit `NSColor` from `Color` without
    /// opening a window.
    #[test]
    fn srgb_ns_color_builds_appkit_color_from_cg_color() {
        assert!(srgb_ns_color(Color::rgb(240, 236, 228)).is_some());
        assert!(srgb_ns_color(Color::rgb(18, 20, 24)).is_some());
    }

    /// The window's own layer starts at, and then follows, its view's
    /// layer's bounds and scale, as raw-window-metal's layer did.
    #[test]
    fn the_window_layer_follows_the_view_layer() {
        use objc2_foundation_03::{NSPoint as CGPoint, NSRect as CGRect, NSSize as CGSize};

        let root = CALayer::new();
        root.setContentsScale(2.0);
        root.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(80.0, 60.0)));
        let layer = WindowLayer::new(&root, None);
        assert_eq!(layer.contentsScale(), 2.0, "the scale it starts with");
        assert_eq!(layer.bounds().size, CGSize::new(80.0, 60.0));
        root.setContentsScale(3.0);
        root.setBounds(CGRect::new(
            CGPoint::new(10.0, 20.0),
            CGSize::new(30.0, 40.0),
        ));
        assert_eq!(layer.contentsScale(), 3.0, "a new display's scale");
        assert_eq!(layer.position(), CGPoint::new(25.0, 40.0));
        assert_eq!(
            layer.bounds(),
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(30.0, 40.0))
        );
        // SAFETY: the array is read, not mutated.
        let sublayers = unsafe { root.sublayers() }.expect("the view layer has a sublayer");
        assert_eq!(sublayers.count(), 1);
    }

    /// Following the view layer never animates: a resize or a new scale
    /// inside a transaction with implicit actions on asks the window layer
    /// for no action and adds it no animation, and leaves the enclosing
    /// setting as it was. Core Animation asks a layer's delegate for each
    /// action it would run, headless too, so the probe sees an animating
    /// change.
    #[test]
    fn following_the_view_layer_does_not_animate() {
        use objc2_foundation_03::{NSPoint as CGPoint, NSRect as CGRect, NSSize as CGSize};

        let root = CALayer::new();
        root.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(80.0, 60.0)));
        let layer = WindowLayer::new(&root, None);
        let probe = ActionProbe::new();
        layer.setDelegate(Some(ProtocolObject::from_ref(&*probe)));
        CATransaction::begin();
        CATransaction::setDisableActions(false);
        root.setContentsScale(2.0);
        root.setBounds(CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(300.0, 200.0),
        ));
        let follow_asked = probe.ivars().get();
        let keys = layer.animationKeys().map_or(0, |keys| keys.count());
        let enclosing = CATransaction::disableActions();
        // The control: a change made here, with actions on, is asked for.
        layer.setOpacity(0.5);
        let control_asked = probe.ivars().get() - follow_asked;
        CATransaction::commit();
        layer.setDelegate(None);
        assert_eq!(control_asked, 1, "the probe sees an animating change");
        assert_eq!(follow_asked, 0, "the follow asked for an action");
        assert_eq!(keys, 0, "the follow added an animation");
        assert!(!enclosing, "the enclosing transaction keeps its actions");
        assert_eq!(layer.contentsScale(), 2.0);
        assert_eq!(layer.bounds().size, CGSize::new(300.0, 200.0));
    }

    /// The window layer is on top while no sibling composites over it: not
    /// with no sublayer or a plain one; on top added last, and still with a
    /// plain layer added after it, as AppKit adds a subview's; no more once
    /// a layer of its `zPosition` comes after it, or a higher one before.
    #[test]
    fn the_window_layer_is_on_top_until_a_layer_goes_over_it() {
        let root = CALayer::new();
        assert!(!window_layer_on_top(&root), "no sublayer");
        root.addSublayer(&CALayer::new());
        assert!(!window_layer_on_top(&root), "a plain layer");
        let layer = WindowLayer::new(&root, None);
        assert!(window_layer_on_top(&root), "added last");
        root.addSublayer(&CALayer::new());
        assert!(window_layer_on_top(&root), "a plain layer added after it");
        let equal = CALayer::new();
        equal.setZPosition(layer.zPosition());
        root.addSublayer(&equal);
        assert!(!window_layer_on_top(&root), "an equal one after it");
        equal.removeFromSuperlayer();
        assert!(window_layer_on_top(&root), "the control: it went");
        let higher = CALayer::new();
        higher.setZPosition(layer.zPosition() + 1.0);
        root.insertSublayer_atIndex(&higher, 0);
        assert!(!window_layer_on_top(&root), "a higher one before it");
    }

    /// Either layer can go first: the window layer stops observing a view
    /// layer that outlives it, and outlives one that does not.
    #[test]
    fn the_window_layer_and_its_view_layer_drop_in_either_order() {
        let root = CALayer::new();
        let layer = WindowLayer::new(&root, None);
        drop(root);
        drop(layer);

        let root = CALayer::new();
        let layer = WindowLayer::new(&root, None);
        layer.removeFromSuperlayer();
        drop(layer);
        root.setContentsScale(3.0);
    }

    /// The surface KUI creates is on its own layer, and the layer's set-up
    /// reaches it.
    #[test]
    fn configure_layer_reaches_the_window_layer() {
        let root = CALayer::new();
        root.setGeometryFlipped(true);
        let layer = WindowLayer::new(&root, None);
        let (_instance, surface) = window_surface_on(&layer);
        assert!(configure_layer(&surface, Color::rgb(1, 2, 3)));
        assert!(layer.backgroundColor().is_some(), "the background is set");
        // SAFETY: a framework-provided constant.
        assert_eq!(&*layer.contentsGravity(), unsafe { kCAGravityBottomLeft });
        drop(surface);
    }

    /// A tap records the drawable each acquire returned, and a presented
    /// reading lands in its ring, a zero time as no reading.
    #[test]
    fn a_tap_records_acquires_and_readings() {
        let tap = DrawableTap::new();
        assert_eq!(tap.last_acquired(), None, "no drawable yet");
        tap.note_acquired(0);
        assert_eq!(tap.last_acquired(), Some(0), "drawable ids start at 0");
        tap.note_acquired(7);
        assert_eq!(tap.last_acquired(), Some(7));
        tap.note_presented(7, 12.5);
        tap.note_presented(8, 0.0);
        let mut reader = kui_frame::PresentedReader::new();
        let mut seen = Vec::new();
        tap.ring().drain(&mut reader, |entry| {
            seen.push((entry.drawable_id, entry.reading_host_s()))
        });
        assert_eq!(seen, [(7, Some(12.5)), (8, None)]);
    }

    /// A drawable dropped without a present is remembered, so its reading
    /// (which still comes, with no time) is told from a frame's.
    #[test]
    fn the_drawable_book_tells_discarded_drawables_from_presented_ones() {
        let mut book = DrawableBook::new();
        assert_eq!(book.presented(), None, "nothing held");
        book.acquired(Some(4));
        book.discard();
        book.acquired(Some(5));
        assert_eq!(book.presented(), Some(5));
        assert_eq!(book.presented(), None, "a drawable presents once");
        assert!(book.take_discarded(4), "4 was dropped unpresented");
        assert!(!book.take_discarded(4), "and its reading comes once");
        assert!(!book.take_discarded(5), "5 was presented");
        // A held drawable that a new acquire replaces was dropped too.
        book.acquired(Some(6));
        book.acquired(Some(7));
        assert!(book.take_discarded(6));
        // The book remembers the newest discards.
        for id in 10..10 + DISCARDED_CAPACITY as u64 + 2 {
            book.acquired(Some(id));
            book.discard();
        }
        assert!(!book.take_discarded(10), "the oldest was forgotten");
        assert!(book.take_discarded(10 + DISCARDED_CAPACITY as u64 + 1));
    }

    /// Every drawable wgpu acquires on the surface passes through the
    /// window layer, which records its id, in every build. The ids stay
    /// unique past the layer's pool of drawables (eight acquires, each
    /// dropped unpresented) and across a resize, which reconfigures the
    /// surface. Needs a Metal device, not a window: without one it fails,
    /// unless `KUI_SKIP_METAL_TESTS=1` asks it to skip, which it says.
    #[test]
    fn acquires_on_the_surface_pass_through_the_window_layer() {
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = CALayer::new();
        let tap = DrawableTap::new();
        let layer = WindowLayer::new(&root, Some(Arc::clone(&tap)));
        let (instance, surface) = window_surface_on(&layer);
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            }))
        else {
            assert!(
                std::env::var_os("KUI_SKIP_METAL_TESTS").is_some_and(|skip| skip == "1"),
                "no Metal adapter: set KUI_SKIP_METAL_TESTS=1 to skip this test"
            );
            println!(
                "SKIPPED acquires_on_the_surface_pass_through_the_window_layer: no Metal adapter"
            );
            return;
        };
        let (device, _queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("a device on the Metal adapter");
        let caps = surface.get_capabilities(&adapter);
        let mut config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: caps.formats[0],
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: 64,
            height: 64,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);
        let mut ids = Vec::new();
        for acquire in 0..8 {
            if acquire == 4 {
                // A resize reconfigures the surface: the layer's pool
                // starts over, and its ids keep counting.
                config.width = 96;
                config.height = 48;
                surface.configure(&device, &config);
            }
            let (wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame)) = surface.get_current_texture()
            else {
                panic!("no drawable from the window layer");
            };
            ids.push(
                tap.last_acquired()
                    .expect("the acquire passed through the layer"),
            );
            drop(frame);
        }
        assert!(
            ids.windows(2).all(|pair| pair[0] < pair[1]),
            "a new drawable each time, past the pool and the resize: {ids:?}"
        );
        drop(surface);
    }

    /// The display sync the window surface checks after its configure is
    /// the layer's own: on with two drawables under Fifo at frame latency
    /// 1, and off under Immediate, which only this test configures, as the
    /// read's negative control. Needs a Metal device, not a window: without
    /// one it fails, unless `KUI_SKIP_METAL_TESTS=1` asks it to skip.
    #[test]
    fn display_sync_reads_what_the_configure_set() {
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = CALayer::new();
        let layer = WindowLayer::new(&root, None);
        let (instance, surface) = window_surface_on(&layer);
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            }))
        else {
            assert!(
                std::env::var_os("KUI_SKIP_METAL_TESTS").is_some_and(|skip| skip == "1"),
                "no Metal adapter: set KUI_SKIP_METAL_TESTS=1 to skip this test"
            );
            println!("SKIPPED display_sync_reads_what_the_configure_set: no Metal adapter");
            return;
        };
        let (device, _queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("a device on the Metal adapter");
        let caps = surface.get_capabilities(&adapter);
        let mut config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: caps.formats[0],
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: 64,
            height: 64,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: super::super::surface::FRAME_LATENCY,
        };
        surface.configure(&device, &config);
        let display_sync = |surface| layer_flags(surface).map(|flags| flags.display_sync);
        assert_eq!(display_sync(&surface), Some(true));
        assert_eq!(layer.maximumDrawableCount(), 2, "two drawables");
        assert!(caps.present_modes.contains(&wgpu::PresentMode::Immediate));
        config.present_mode = wgpu::PresentMode::Immediate;
        surface.configure(&device, &config);
        assert_eq!(display_sync(&surface), Some(false));
        drop(surface);
    }
}
