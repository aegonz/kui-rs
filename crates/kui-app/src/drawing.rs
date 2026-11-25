//! A window's drawing: its renderer and retained target ([`Drawing`]),
//! the drawable a frame's target is composited onto ([`Drawable`]), and
//! what a built frame asks of the loop ([`Present`]).

use std::sync::Arc;

use kui_host::graphics::surface::SurfaceFrame;
use kui_records::PaletteEntry;
use kui_render::{
    DeviceShared, FrameReport, Outcome, RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_types::Color;

use crate::window::Viewport;

/// The renderer's clear colour for a window of `background`: the colour as
/// the palette holds one (linear, premultiplied), so the retained target's
/// clear, a damaged rect's fill and the composite's clear all store the
/// layer's colour. Only an opaque background looks the same on the layer and
/// the opaque drawable: the layer shows a translucent one with its alpha,
/// while the opaque drawable shows the premultiplied colour.
pub(crate) fn clear_colour(background: Color) -> wgpu::Color {
    let [r, g, b, a] = PaletteEntry::from_color(background).rgba.map(f64::from);
    wgpu::Color { r, g, b, a }
}

/// A drawable a frame's retained target is composited onto
/// ([`UiCore::encode`](kui_host::app::window_loop::UiCore::encode)).
pub trait Drawable {
    /// Composite `drawing`'s retained target onto the drawable.
    fn composite(&mut self, drawing: &Drawing);
}

/// A window's drawable: the composite is recorded into the frame's
/// encoder, which the surface submits.
impl Drawable for SurfaceFrame {
    fn composite(&mut self, drawing: &Drawing) {
        drawing
            .renderer
            .composite(&mut self.encoder, &drawing.target, &self.texture);
    }
}

/// The headless surface's drawable: there is nothing to composite onto.
impl Drawable for () {
    fn composite(&mut self, _drawing: &Drawing) {}
}

/// What the renderer did for a built frame ([`Present::decide`]).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Drawn<'a> {
    /// The window has no renderer attached.
    NoRenderer,
    /// The window has a renderer, but `render` was not called this frame (a
    /// clean build, or an overflowed delta that keeps the last drawn target
    /// so its extent can be composited at the new window size).
    Skipped,
    /// `WindowRenderer::render` ran and returned this report.
    Rendered(&'a FrameReport),
}

/// What a built frame asks of the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Present {
    /// Nothing: no acquire, no composite, no present.
    Nothing,
    /// The retained target as it is, composited and presented: nothing new
    /// was drawn, but a repaint is owed.
    Composite,
    /// The frame's retained pass, then the composite. The pass was
    /// submitted by the build (`WindowRenderer::render`), before the
    /// acquire.
    RetainedAndComposite,
}

impl Present {
    /// The frame decision: what a build asks of the loop, from whether its
    /// phases showed anything (`shown`: its delta changed something, or it
    /// was FULL), what the renderer did with its records (`drawn`),
    /// whether a repaint is owed (a redraw, resize, un-occlusion or failed
    /// acquire since the last present), and whether the device is `lost`.
    ///
    /// A lost device presents nothing: its acquire would fail and owe the
    /// repaint again. Otherwise a frame is new when the renderer drew it
    /// into the retained target (a whole or damaged redraw), or, with no
    /// renderer, when its phases showed anything. A frame that is not new
    /// (a clean build; an overflowed delta that skipped `render`; an identical
    /// composite, which drew and submitted nothing; a resync awaited after a
    /// content loss, which drew nothing) leaves the target holding the last
    /// frame's picture at its last drawn extent, and is presented only for an
    /// owed repaint.
    pub(crate) const fn decide(
        shown: bool,
        drawn: Drawn<'_>,
        repaint_owed: bool,
        lost: bool,
    ) -> Self {
        if lost {
            return Self::Nothing;
        }
        let new = match drawn {
            Drawn::Rendered(report) => {
                !report.device_lost
                    && !report.awaiting_resync
                    && !matches!(report.outcome, Outcome::IdenticalComposite)
            }
            Drawn::Skipped => false,
            Drawn::NoRenderer => shown,
        };
        if new {
            Self::RetainedAndComposite
        } else if repaint_owed {
            Self::Composite
        } else {
            Self::Nothing
        }
    }
}

/// A window's renderer and the retained target it draws into.
pub struct Drawing {
    shared: Arc<DeviceShared>,
    pub(crate) renderer: WindowRenderer,
    pub(crate) target: RetainedTarget,
    /// The backing texture was reallocated outside `fit` (for example on a
    /// display move to a larger screen) and holds nothing until rendered.
    reallocated: bool,
}

impl Drawing {
    /// A renderer with `config`'s capacities at `viewport`'s scale (its
    /// `scale` is not read) and a target of `viewport`'s size, on
    /// `shared`'s device.
    pub fn new(shared: &Arc<DeviceShared>, config: WindowConfig, viewport: Viewport) -> Self {
        Self::with_max_size(shared, config, viewport, None)
    }

    /// As [`Self::new`], sizing the target's backing texture to at least
    /// `max_drawable_px` (when supplied) so live resizes within that screen
    /// allocate nothing, while keeping the drawn extent at `viewport`'s size.
    pub fn with_max_size(
        shared: &Arc<DeviceShared>,
        config: WindowConfig,
        viewport: Viewport,
        max_drawable_px: Option<(u32, u32)>,
    ) -> Self {
        let config = WindowConfig {
            scale: viewport.scale,
            ..config
        };
        let target = match max_drawable_px {
            Some(max_size) => {
                RetainedTarget::with_capacity(shared, (viewport.width, viewport.height), max_size)
            }
            None => RetainedTarget::new(shared, viewport.width, viewport.height),
        };
        Self {
            shared: Arc::clone(shared),
            renderer: WindowRenderer::new(shared, config),
            target,
            reallocated: false,
        }
    }

    /// The renderer.
    pub const fn renderer(&self) -> &WindowRenderer {
        &self.renderer
    }

    /// Whether the device was lost: one atomic load.
    pub(crate) fn lost(&self) -> bool {
        self.shared.is_lost()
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

    /// Reallocations of the retained backing texture since open.
    pub const fn target_reallocations(&self) -> u64 {
        self.target.reallocations()
    }

    /// Grow the backing texture when a display change reports a larger
    /// maximum drawable size (`width` × `height`). Returns whether the texture
    /// was reallocated (leaving it blank until the next render).
    pub(crate) fn ensure_capacity(&mut self, width: u32, height: u32) -> bool {
        if self.target.ensure_capacity(&self.shared, width, height) {
            self.reallocated = true;
            true
        } else {
            false
        }
    }

    /// Whether the backing texture was reallocated and still awaits a redraw.
    pub(crate) const fn needs_redraw(&self) -> bool {
        self.reallocated
    }

    /// Consume the pending reallocation redraw flag.
    pub(crate) const fn take_reallocated(&mut self) -> bool {
        let was = self.reallocated;
        self.reallocated = false;
        was
    }

    /// Give the target `viewport`'s drawn extent (F-170, R4-3): updates the
    /// drawn extent in place with zero allocations when it fits in the backing
    /// texture, and grows the backing texture (counted) when it exceeds it.
    /// Returns whether the extent or backing texture changed; the renderer
    /// redraws the extent whole whenever it did.
    pub(crate) fn fit(&mut self, viewport: Viewport) -> bool {
        self.target
            .set_extent(&self.shared, viewport.width, viewport.height)
    }
}

impl std::fmt::Debug for Drawing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drawing")
            .field("target", &self.target.size())
            .field("texture", &self.target.texture_size())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(outcome: Outcome, device_lost: bool, awaiting_resync: bool) -> FrameReport {
        FrameReport {
            frame: 1,
            outcome,
            device_lost,
            awaiting_resync,
            ..FrameReport::default()
        }
    }

    /// Every input the decision reads, and what it asks of the loop.
    #[test]
    fn the_frame_decision_table() {
        use Drawn::{NoRenderer, Rendered, Skipped};
        use Present::{Composite, Nothing, RetainedAndComposite as Retained};
        let full = report(Outcome::Full, false, false);
        let damaged = report(Outcome::Damaged(3), false, false);
        let identical = report(Outcome::IdenticalComposite, false, false);
        let lost = report(Outcome::Full, true, false);
        let awaiting = report(Outcome::Full, false, true);
        // (shown, drawn, owed, device lost) => present
        let table: [(bool, Drawn<'_>, bool, bool, Present); 25] = [
            // No renderer: `shown` decides whether the frame is new.
            (false, NoRenderer, false, false, Nothing),
            (false, NoRenderer, true, false, Composite),
            (true, NoRenderer, false, false, Retained),
            (true, NoRenderer, true, false, Retained),
            // Renderer skipped (clean build or overflowed delta carrying a
            // resize): never new, so only an owed repaint composites the
            // retained target at its last drawn extent.
            (false, Skipped, false, false, Nothing),
            (false, Skipped, true, false, Composite),
            (true, Skipped, false, false, Nothing),
            (true, Skipped, true, false, Composite),
            (true, Skipped, true, true, Nothing),
            // A whole or damaged redraw is new, owed or not.
            (true, Rendered(&full), false, false, Retained),
            (true, Rendered(&full), true, false, Retained),
            (true, Rendered(&damaged), false, false, Retained),
            (true, Rendered(&damaged), true, false, Retained),
            // Nothing changed: no acquire unless a repaint is owed.
            (true, Rendered(&identical), false, false, Nothing),
            (true, Rendered(&identical), true, false, Composite),
            // A resync awaited drew nothing: the target keeps its picture.
            (true, Rendered(&awaiting), false, false, Nothing),
            (true, Rendered(&awaiting), true, false, Composite),
            // A lost device presents nothing, owed or not, drawn or not.
            (true, Rendered(&lost), false, true, Nothing),
            (true, Rendered(&lost), true, true, Nothing),
            (false, NoRenderer, true, true, Nothing),
            (true, Rendered(&full), true, true, Nothing),
            // A frame the renderer reports lost is not new, even before the
            // device's flag reads it.
            (true, Rendered(&lost), false, false, Nothing),
            (true, Rendered(&lost), true, false, Composite),
            // `shown` is read only when no renderer is attached.
            (false, Rendered(&damaged), false, false, Retained),
            (false, Rendered(&identical), true, false, Composite),
        ];
        for (shown, drawn, owed, lost, expected) in table {
            assert_eq!(
                Present::decide(shown, drawn, owed, lost),
                expected,
                "shown {shown}, drawn {drawn:?}, owed {owed}, lost {lost}"
            );
        }
    }
}
