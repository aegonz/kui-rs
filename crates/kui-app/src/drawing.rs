//! A window's drawing: its renderer and retained target ([`Drawing`]),
//! the drawable a frame's target is composited onto ([`Drawable`]), and
//! what a built frame asks of the loop ([`Present`]).

use std::sync::Arc;

use kui_host::graphics::surface::SurfaceFrame;
use kui_render::{
    DeviceShared, FrameReport, Outcome, RetainedTarget, WindowConfig, WindowRenderer,
};

use crate::window::Viewport;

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
    /// was FULL), what the renderer did with its records (`rendered`: `None`
    /// when it was not called, on a clean build or with no renderer),
    /// whether a repaint is owed (a redraw, resize, un-occlusion or failed
    /// acquire since the last present), and whether the device is `lost`.
    ///
    /// A lost device presents nothing: its acquire would fail and owe the
    /// repaint again. Otherwise a frame is new when the renderer drew it
    /// into the retained target (a whole or damaged redraw), or, with no
    /// renderer, when its phases showed anything. A frame that is not new
    /// (a clean build; an identical composite, which drew and submitted
    /// nothing; a resync awaited after a content loss, which drew nothing)
    /// leaves the target holding the last frame's picture, and is
    /// presented only for an owed repaint. After a resize the target is new
    /// ([`Drawing::fit`]): if that frame's draw awaits a resync, the owed
    /// repaint presents the new target before anything is drawn into it.
    pub(crate) const fn decide(
        shown: bool,
        rendered: Option<&FrameReport>,
        repaint_owed: bool,
        lost: bool,
    ) -> Self {
        if lost {
            return Self::Nothing;
        }
        let new = match rendered {
            Some(report) => {
                !report.device_lost
                    && !report.awaiting_resync
                    && !matches!(report.outcome, Outcome::IdenticalComposite)
            }
            None => shown,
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
}

impl Drawing {
    /// A renderer with `config`'s capacities at `viewport`'s scale (its
    /// `scale` is not read) and a target of `viewport`'s size, on
    /// `shared`'s device.
    pub fn new(shared: &Arc<DeviceShared>, config: WindowConfig, viewport: Viewport) -> Self {
        let config = WindowConfig {
            scale: viewport.scale,
            ..config
        };
        Self {
            shared: Arc::clone(shared),
            renderer: WindowRenderer::new(shared, config),
            target: RetainedTarget::new(shared, viewport.width, viewport.height),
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

    /// Give the target `viewport`'s size (F-170): a new target when the
    /// size changed. Returns whether it did; the new target holds nothing
    /// until a frame renders into it, and the renderer draws it whole
    /// (another target is all damage to `WindowRenderer::render`).
    pub(crate) fn fit(&mut self, viewport: Viewport) -> bool {
        if self.target.size() == (viewport.width, viewport.height) {
            return false;
        }
        self.target = RetainedTarget::new(&self.shared, viewport.width, viewport.height);
        true
    }
}

impl std::fmt::Debug for Drawing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drawing")
            .field("target", &self.target.size())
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
        use Present::{Composite, Nothing, RetainedAndComposite as Retained};
        let full = report(Outcome::Full, false, false);
        let damaged = report(Outcome::Damaged(3), false, false);
        let identical = report(Outcome::IdenticalComposite, false, false);
        let lost = report(Outcome::Full, true, false);
        let awaiting = report(Outcome::Full, false, true);
        // (shown, rendered, owed, device lost) => present
        let table: [(bool, Option<&FrameReport>, bool, bool, Present); 20] = [
            // No renderer, or a clean build that rendered nothing.
            (false, None, false, false, Nothing),
            (false, None, true, false, Composite),
            (true, None, false, false, Retained),
            (true, None, true, false, Retained),
            // A whole or damaged redraw is new, owed or not.
            (true, Some(&full), false, false, Retained),
            (true, Some(&full), true, false, Retained),
            (true, Some(&damaged), false, false, Retained),
            (true, Some(&damaged), true, false, Retained),
            // Nothing changed: no acquire unless a repaint is owed.
            (true, Some(&identical), false, false, Nothing),
            (true, Some(&identical), true, false, Composite),
            // A resync awaited drew nothing: the target keeps its picture.
            (true, Some(&awaiting), false, false, Nothing),
            (true, Some(&awaiting), true, false, Composite),
            // A lost device presents nothing, owed or not, drawn or not.
            (true, Some(&lost), false, true, Nothing),
            (true, Some(&lost), true, true, Nothing),
            (false, None, true, true, Nothing),
            (true, Some(&full), true, true, Nothing),
            // A frame the renderer reports lost is not new, even before the
            // device's flag reads it.
            (true, Some(&lost), false, false, Nothing),
            (true, Some(&lost), true, false, Composite),
            // `shown` is read only when the renderer was not called.
            (false, Some(&damaged), false, false, Retained),
            (false, Some(&identical), true, false, Composite),
        ];
        for (shown, rendered, owed, lost, expected) in table {
            assert_eq!(
                Present::decide(shown, rendered, owed, lost),
                expected,
                "shown {shown}, rendered {rendered:?}, owed {owed}, lost {lost}"
            );
        }
    }
}
