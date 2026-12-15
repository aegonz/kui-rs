//! Pop-ups: menus, popovers, lists, sheets, alerts, tooltips and toasts,
//! each its own root in the window's overlay band, declared by a view
//! while its [`PopupState`] is open ([`crate::Ui::popup`]).
//!
//! A preset gives a kind's tier, hit rule, focus rule and dismissal rules;
//! the builders change its placement and rules. The feel gives its enter,
//! exit and margin ([`crate::feel::PopupMetrics`]), which the core draws and
//! keeps to.

mod host;
mod state;
mod surface;

#[cfg(test)]
mod tests;

pub use kui_core::overlay::{
    Anchor, Dismiss, Edge, Focus, Hits, Motion, Place, PopupSpec, Reason, Side, Tier,
};
use kui_core::phase::Action;
use kui_types::Align;

pub(crate) use host::{HostBody, HostProps, PanelBody};
pub use state::{Dismissed, PopupState};
pub use surface::Popover;
pub(crate) use surface::PopoverBody;

use crate::feel::PopupMetrics;

/// A pop-up's kind and rules: its [`PopupSpec`] and the action its
/// dismissal fires.
///
/// Made by a preset ([`Self::menu`], [`Self::sheet`] and the others),
/// changed by the builders, declared by [`crate::Ui::popup`].
///
/// `on_dismiss` is required: the core closes a pop-up only when its owner
/// stops declaring it, so the action must close its [`PopupState`]. It gets
/// the [`Dismissed`] reason and generation; [`Action::on`] and
/// [`Action::with`] ignore it, so an action that must not close a newer
/// opening ([`PopupState::dismissed`]) is [`PopupState::closer`], or made
/// with [`Action::new`].
#[derive(Debug)]
pub struct Popup<S, M> {
    spec: PopupSpec,
    on_dismiss: Action<S, M, Dismissed>,
    /// Its enter has no fade: a menu, list or tooltip is opaque in its
    /// first frame.
    opaque: bool,
    /// Its panel takes presses: all but a tooltip.
    pressed: bool,
    /// Tab closes it and steps on from its anchor: a menu.
    tab_steps: bool,
}

impl<S, M: Copy> Clone for Popup<S, M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, M: Copy> Copy for Popup<S, M> {}

impl<S, M> Popup<S, M> {
    const fn of(spec: PopupSpec, on_dismiss: Action<S, M, Dismissed>) -> Self {
        Self {
            spec,
            on_dismiss,
            opaque: false,
            pressed: true,
            tab_steps: false,
        }
    }

    /// A menu at `anchor`: [`Tier::Float`], blocking presses outside it,
    /// the focus into it, closed by a press outside, a cancel, the focus
    /// leaving and the app going to the background; below its anchor, at
    /// its start. Opaque in its first frame. Tab closes it and steps on
    /// from its anchor.
    #[must_use]
    pub const fn menu(anchor: Anchor, on_dismiss: Action<S, M, Dismissed>) -> Self {
        let mut spec = PopupSpec::new(anchor, Place::new(Side::Below));
        spec.hits = Hits::Block;
        spec.focus = Focus::Into;
        spec.dismiss = Dismiss::OUTSIDE_PRESS
            .with(Dismiss::CANCEL)
            .with(Dismiss::FOCUS_OUT)
            .with(Dismiss::DEACTIVATE);
        let mut popup = Self::of(spec, on_dismiss);
        popup.opaque = true;
        popup.tab_steps = true;
        popup
    }

    /// A popover at `anchor`: [`Tier::Float`], 4 points below it, passing
    /// presses outside it, the focus into it, closed by a press outside, a
    /// cancel, the focus leaving and a key going to another window.
    #[must_use]
    pub const fn popover(anchor: Anchor, on_dismiss: Action<S, M, Dismissed>) -> Self {
        let mut spec = PopupSpec::new(anchor, Place::new(Side::Below));
        spec.place.gap = 4.0;
        spec.focus = Focus::Into;
        spec.dismiss = Dismiss::OUTSIDE_PRESS
            .with(Dismiss::CANCEL)
            .with(Dismiss::FOCUS_OUT)
            .with(Dismiss::KEY_ELSEWHERE);
        Self::of(spec, on_dismiss)
    }

    /// A pop-up list at `anchor` (a combo box's): [`Tier::Float`], passing
    /// presses outside it, the focus kept in its field, closed by a press
    /// outside and the app going to the background. Opaque in its first
    /// frame.
    #[must_use]
    pub const fn list(anchor: Anchor, on_dismiss: Action<S, M, Dismissed>) -> Self {
        let mut spec = PopupSpec::new(anchor, Place::new(Side::Below));
        spec.dismiss = Dismiss::OUTSIDE_PRESS.with(Dismiss::DEACTIVATE);
        let mut popup = Self::of(spec, on_dismiss);
        popup.opaque = true;
        popup
    }

    /// A sheet from the window's top: [`Tier::Modal`] and modal, blocking
    /// presses, the focus into it. A cancel only asks: its `on_dismiss`
    /// hears [`Reason::Cancel`] and the sheet stays until it is closed.
    #[must_use]
    pub const fn sheet(on_dismiss: Action<S, M, Dismissed>) -> Self {
        Self::modal(Edge::Top, on_dismiss)
    }

    /// An alert at the window's centre: a sheet's rules ([`Self::sheet`]).
    #[must_use]
    pub const fn alert(on_dismiss: Action<S, M, Dismissed>) -> Self {
        Self::modal(Edge::Center, on_dismiss)
    }

    const fn modal(edge: Edge, on_dismiss: Action<S, M, Dismissed>) -> Self {
        let mut spec = PopupSpec::new(Anchor::Window(edge), Place::new(Side::Below));
        spec.tier = Tier::Modal;
        spec.hits = Hits::Block;
        spec.modal = true;
        spec.focus = Focus::Into;
        spec.dismiss = Dismiss::CANCEL;
        Self::of(spec, on_dismiss)
    }

    /// A tooltip at `anchor`: [`Tier::Tooltip`], taking no press and no
    /// focus, closed by any key, a press, the app going to the background,
    /// its anchor moving and the window resizing. Opaque in its first
    /// frame.
    #[must_use]
    pub const fn tooltip(anchor: Anchor, on_dismiss: Action<S, M, Dismissed>) -> Self {
        let mut spec = PopupSpec::new(anchor, Place::new(Side::Below));
        spec.tier = Tier::Tooltip;
        spec.dismiss = Dismiss::ANY_KEY
            .with(Dismiss::OUTSIDE_PRESS)
            .with(Dismiss::DEACTIVATE)
            .with(Dismiss::ANCHOR_MOVE)
            .with(Dismiss::RESIZE);
        let mut popup = Self::of(spec, on_dismiss);
        popup.opaque = true;
        popup.pressed = false;
        popup
    }

    /// Toasts in the window's `corner`: [`Tier::Notice`], passing presses
    /// outside them, the focus kept, closed by nothing but their owner.
    #[must_use]
    pub const fn toasts(corner: Edge, on_dismiss: Action<S, M, Dismissed>) -> Self {
        let mut spec = PopupSpec::new(Anchor::Window(corner), Place::new(Side::Below));
        spec.tier = Tier::Notice;
        Self::of(spec, on_dismiss)
    }

    /// It opens on `side` of its anchor (flipped and shifted to fit, as
    /// [`Place`] has it).
    #[must_use]
    pub const fn side(mut self, side: Side) -> Self {
        self.spec.place.side = side;
        self
    }

    /// Its alignment along its anchor's side.
    #[must_use]
    pub const fn align(mut self, align: Align) -> Self {
        self.spec.place.align = align;
        self
    }

    /// Its gap from its anchor, in points.
    #[must_use]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.spec.place.gap = gap;
        self
    }

    /// The rules that close it, in place of its preset's.
    #[must_use]
    pub const fn dismiss(mut self, dismiss: Dismiss) -> Self {
        self.spec.dismiss = dismiss;
        self
    }

    /// Where the focus goes when it opens, in place of its preset's. Read
    /// when it mounts: declared open again with another rule, it keeps the
    /// keys it mounted with until it closes.
    #[must_use]
    pub const fn focus(mut self, focus: Focus) -> Self {
        self.spec.focus = focus;
        self
    }

    /// Its spec under `metrics`: their enter (without its fade when it is
    /// opaque), exit and margin, and their dim when it is modal.
    pub(crate) const fn spec(&self, metrics: &PopupMetrics) -> PopupSpec {
        let mut spec = self.spec;
        spec.enter = metrics.enter;
        if self.opaque {
            spec.enter.fade = false;
        }
        spec.exit = metrics.exit;
        spec.place.margin = metrics.margin;
        if spec.modal {
            spec.dim = metrics.dim;
        }
        spec
    }

    /// The action its dismissal fires.
    pub(crate) const fn on_dismiss(&self) -> &Action<S, M, Dismissed> {
        &self.on_dismiss
    }

    /// Whether its panel takes presses.
    pub(crate) const fn pressed(&self) -> bool {
        self.pressed
    }

    /// Whether Tab closes it and steps on from its anchor.
    pub(crate) const fn tab_steps(&self) -> bool {
        self.tab_steps
    }
}
