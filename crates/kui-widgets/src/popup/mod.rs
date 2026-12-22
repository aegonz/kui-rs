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

use kui_core::node::{NodeFlags, NodeId};
pub use kui_core::overlay::{
    Anchor, Dismiss, Edge, Focus, Hits, Motion, Place, PopupSpec, Reason, Side, Tier,
};
use kui_core::phase::{Action, EventCx, Lease};
use kui_types::Align;

pub(crate) use host::{HostBody, HostProps, PanelBody, TabRule};
pub use state::{Dismissed, PopupState};
pub use surface::Popover;
pub(crate) use surface::PopoverBody;

use crate::button::Click;
use crate::feel::PopupMetrics;
use crate::segmented::BoolSource;

/// Whether `cx`'s node is in an open sheet or alert: its root is a
/// [`NodeFlags::MODAL`] pop-up root that is not closing
/// ([`NodeFlags::INERT`]). False on the page while a closed one fades out,
/// and in a popover opened from one, whose keys end at its own root. A
/// field asks it on Enter and Escape only.
pub(crate) fn in_open_modal(cx: &mut EventCx<'_>) -> bool {
    if !cx.modal() {
        return false;
    }
    let node = cx.node();
    let nodes = cx.lease().nodes();
    (nodes.ancestors(node).last())
        .and_then(|root| nodes.node(root))
        .is_some_and(|root| {
            let flags = root.flags();
            flags.contains(NodeFlags::MODAL) && !flags.contains(NodeFlags::INERT)
        })
}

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
///
/// `E` is what Enter does when the content leaves it ([`Self::on_enter`]):
/// none by default, so the key goes on.
#[derive(Debug)]
pub struct Popup<S, M, E = ()> {
    spec: PopupSpec,
    on_dismiss: Action<S, M, Dismissed>,
    /// Its enter has no fade: a menu, list or tooltip is opaque in its
    /// first frame.
    opaque: bool,
    /// Its panel takes presses: all but a tooltip.
    pressed: bool,
    /// What Tab does in it: steps on from its anchor in a menu.
    tab: TabRule,
    /// What Enter does when the content leaves it: its default button's
    /// action.
    enter: Option<E>,
    /// A cancel answers it as its buttons do: an alert.
    answers: bool,
}

// By hand: a derive would ask `S: Clone`. It is not `Copy`, as a pop-up will
// carry a name, and a name is a `Text`.
impl<S, M: Copy, E: Clone> Clone for Popup<S, M, E> {
    fn clone(&self) -> Self {
        Self {
            spec: self.spec,
            on_dismiss: self.on_dismiss,
            opaque: self.opaque,
            pressed: self.pressed,
            tab: self.tab,
            enter: self.enter.clone(),
            answers: self.answers,
        }
    }
}

impl<S, M> Popup<S, M> {
    const fn of(spec: PopupSpec, on_dismiss: Action<S, M, Dismissed>) -> Self {
        Self {
            spec,
            on_dismiss,
            opaque: false,
            pressed: true,
            tab: TabRule::Pass,
            enter: None,
            answers: false,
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
        popup.tab = TabRule::Step;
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

    /// A sheet at the window's centre, a card on the dimmed window
    /// ([`Self::from_top`] hangs it from the top edge): [`Tier::Modal`] and
    /// modal, blocking presses, the focus into it. A cancel only asks: its
    /// `on_dismiss` hears [`Reason::Cancel`] and the sheet stays until it is
    /// closed. [`crate::Sheet`] is one with a title and buttons.
    #[must_use]
    pub const fn sheet(on_dismiss: Action<S, M, Dismissed>) -> Self {
        Self::modal(Edge::Center, on_dismiss)
    }

    /// An alert at the window's centre, laid out and blocking as a sheet
    /// ([`Self::sheet`]), but a cancel does not only ask: Escape answers
    /// it through the core
    /// ([`kui_core::phase::Lease::answer_modal`]), so it is inert at once
    /// and closes, its `on_dismiss` hearing [`Reason::Cancel`], and nothing
    /// after the Escape in that dispatch reaches its buttons.
    /// [`crate::Alert`] is one with a message and buttons.
    #[must_use]
    pub const fn alert(on_dismiss: Action<S, M, Dismissed>) -> Self {
        let mut popup = Self::modal(Edge::Center, on_dismiss);
        popup.answers = true;
        popup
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

    /// Toasts in the window's `corner`: [`Tier::Notice`], the focus kept,
    /// closed by nothing but their owner. Its panel takes no press, so a
    /// press between two toasts, or where none shows, reaches the page:
    /// each toast's card takes its own ([`crate::ToastHost`]).
    #[must_use]
    pub const fn toasts(corner: Edge, on_dismiss: Action<S, M, Dismissed>) -> Self {
        let mut spec = PopupSpec::new(Anchor::Window(corner), Place::new(Side::Below));
        spec.tier = Tier::Notice;
        let mut popup = Self::of(spec, on_dismiss);
        popup.pressed = false;
        popup
    }
}

impl<S, M, E> Popup<S, M, E> {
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

    /// Closed by `more` too, beside its preset's rules: a menu button's
    /// menu adds [`Dismiss::RESIZE`] (design 1.4 §4.4).
    #[must_use]
    pub(crate) const fn dismiss_also(mut self, more: Dismiss) -> Self {
        self.spec.dismiss = self.spec.dismiss.with(more);
        self
    }

    /// Tab and Shift-Tab close it and step the focus nowhere: its
    /// `on_dismiss` hears [`Reason::Key`] with the step in
    /// [`Dismissed::tab`], and the focus goes back to its return target (or
    /// else its anchor, if a click focuses it), for its owner to move on (a
    /// table's pick list hands Tab back to the table, which opens the next
    /// cell). In place of a menu's step on from its anchor. A Tab its content took, or one that
    /// closed it some other way first (a pick), hands back no step; a
    /// pop-up that took no focus hears no Tab.
    #[must_use]
    pub const fn tab_hands_back(mut self) -> Self {
        self.tab = TabRule::HandBack;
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

    /// A modal one ([`Self::sheet`]) hung from the window's top edge, in
    /// place of its centre; others are left as they are.
    #[must_use]
    pub const fn from_top(mut self) -> Self {
        if self.spec.modal {
            self.spec.anchor = Anchor::Window(Edge::Top);
        }
        self
    }

    /// Enter runs `click` when the content leaves the key (no focused
    /// control or text field took it) and `enabled` reads true: the default
    /// button's action, of a sheet or an alert. While `enabled` reads false
    /// the key is taken and does nothing; a held key runs it once (its
    /// repeats do nothing). A pop-up closed earlier in the same input
    /// (dismissed, answered or fading) takes the key and runs nothing, and
    /// a modal one asked to close (a sheet's Escape) takes it and runs
    /// nothing until the next frame
    /// ([`kui_core::phase::Lease::modal_takes_answer`]). One its owner
    /// closes only through its state ([`PopupState::close`]) stays open
    /// until the next Build, so Enter later in the same input still runs
    /// `click`: a control that closes it from an event and must stop that
    /// closes it first, as a menu row does
    /// ([`kui_core::phase::EventCx::dismiss`], or for a modal one
    /// [`kui_core::phase::Lease::answer_modal`]).
    /// `enabled` is `true`, or a
    /// `bool` cell read when the key is pressed; `()` reads false, so it
    /// never runs.
    #[must_use]
    pub fn on_enter<C: Click, B: BoolSource>(
        self,
        click: C,
        enabled: B,
    ) -> Popup<S, M, OnEnter<C, B>> {
        self.with_enter(Some(OnEnter::new(click, enabled)))
    }

    /// With `enter` as what Enter does, in place of its own.
    #[must_use]
    pub(crate) fn with_enter<F>(self, enter: Option<F>) -> Popup<S, M, F> {
        Popup {
            spec: self.spec,
            on_dismiss: self.on_dismiss,
            opaque: self.opaque,
            pressed: self.pressed,
            tab: self.tab,
            enter,
            answers: self.answers,
        }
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

    /// [`Self::spec`] for kui-app's incremental oracle, whose pop-up arms
    /// are this crate's presets: its test holds the two equal. Not API.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub const fn spec_under(&self, metrics: &PopupMetrics) -> PopupSpec {
        self.spec(metrics)
    }

    /// The action its dismissal fires.
    pub(crate) const fn on_dismiss(&self) -> &Action<S, M, Dismissed> {
        &self.on_dismiss
    }

    /// Whether its panel takes presses.
    pub(crate) const fn pressed(&self) -> bool {
        self.pressed
    }

    /// What Tab does in it.
    pub(crate) const fn tab(&self) -> TabRule {
        self.tab
    }

    /// What Enter does when the content leaves it.
    pub(crate) const fn enter(&self) -> Option<&E> {
        self.enter.as_ref()
    }

    /// Whether a cancel answers it: an alert.
    pub(crate) const fn answers(&self) -> bool {
        self.answers
    }
}

/// A pop-up's Enter ([`Popup::on_enter`]): `click`, when `enabled` reads
/// true at the press.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OnEnter<C, B> {
    click: C,
    enabled: B,
}

impl<C, B> OnEnter<C, B> {
    pub(crate) const fn new(click: C, enabled: B) -> Self {
        Self { click, enabled }
    }
}

impl<C: Click, B: BoolSource> Click for OnEnter<C, B> {
    fn click(&self, lease: &mut Lease<'_>) {
        if self.enabled.peek_bool(lease) {
            self.click.click(lease);
        }
    }

    fn click_from(&self, lease: &mut Lease<'_>, node: NodeId) {
        if self.enabled.peek_bool(lease) {
            self.click.click_from(lease, node);
        }
    }
}
