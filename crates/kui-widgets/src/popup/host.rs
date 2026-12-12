//! A pop-up's root body and its panel's.

use std::marker::PhantomData;

use kui_core::input::{Event, Handled, Key, Modifiers, NamedKey, Step};
use kui_core::layout::{Constraints, Size};
use kui_core::node::NodeId;
use kui_core::overlay::{Dismiss, Reason};
use kui_core::phase::{Action, Body, EventCx, MeasureCx, Rd, lane};

use super::Dismissed;

/// A pop-up root's props ([`HostBody`]).
#[derive(Debug)]
pub(crate) struct HostProps<S, M> {
    /// The action its dismissal fires.
    pub(crate) on_dismiss: Action<S, M, Dismissed>,
    /// The generation of its opening.
    pub(crate) generation: u32,
    /// Its rules: a press on its scrim closes it with
    /// [`Dismiss::OUTSIDE_PRESS`], a cancel with [`Dismiss::CANCEL`].
    pub(crate) rules: Dismiss,
    /// Modal: a cancel only asks.
    pub(crate) modal: bool,
    /// Tab closes it and steps on from `anchor`.
    pub(crate) tab_steps: bool,
    /// Its anchor node, if it has one.
    pub(crate) anchor: Option<NodeId>,
    /// The least distance from its panel to the window's edge, in points.
    pub(crate) margin: f32,
}

impl<S, M: Copy> Clone for HostProps<S, M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, M: Copy> Copy for HostProps<S, M> {}

impl<S, M: PartialEq> PartialEq for HostProps<S, M> {
    fn eq(&self, other: &Self) -> bool {
        self.on_dismiss == other.on_dismiss
            && self.generation == other.generation
            && self.rules == other.rules
            && self.modal == other.modal
            && self.tab_steps == other.tab_steps
            && self.anchor == other.anchor
            && self.margin.to_bits() == other.margin.to_bits()
    }
}

/// A pop-up's root: its panel measured loose to the window less its
/// margin; no row written (the core draws its placement, enter and exit);
/// a press on itself, the scrim, swallowed, and closing it when its rules
/// hold [`Dismiss::OUTSIDE_PRESS`]; a cancel the content left unhandled
/// closing it ([`Dismiss::CANCEL`]), or, modal, only asking; Tab, in a
/// menu, closing it and stepping on from its anchor; its dismissal fired
/// as its `on_dismiss`.
pub(crate) struct HostBody<S, M>(PhantomData<fn() -> (S, M)>);

impl<S, M> HostBody<S, M> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static> Body for HostBody<S, M> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let max = cx.constraints().max;
        let margin = crate::non_negative(rd.props::<HostProps<S, M>>().margin);
        let room = Size::new(
            (max.width - 2.0 * margin).max(0.0),
            (max.height - 2.0 * margin).max(0.0),
        );
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, Constraints::loose(room));
            child = cx.next_sibling(at);
        }
        max
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(&props) = cx.props::<HostProps<S, M>>() else {
            return Handled::No;
        };
        let generation = props.generation;
        match *event {
            Event::Dismiss { reason } => {
                cx.lease()
                    .fire(&props.on_dismiss, Dismissed { reason, generation });
                Handled::Yes
            }
            // A press that missed the panel, on the scrim.
            Event::Down { .. } => {
                if props.rules.contains(Dismiss::OUTSIDE_PRESS) {
                    cx.dismiss(Reason::OutsidePress);
                }
                Handled::Yes
            }
            Event::Key {
                key: Key::Named(NamedKey::Escape),
                pressed: true,
                ..
            } if props.rules.contains(Dismiss::CANCEL) => {
                if props.modal {
                    cx.lease().fire(
                        &props.on_dismiss,
                        Dismissed {
                            reason: Reason::Cancel,
                            generation,
                        },
                    );
                } else {
                    cx.dismiss(Reason::Cancel);
                }
                Handled::Yes
            }
            Event::Key {
                key: Key::Named(NamedKey::Tab),
                pressed: true,
                modifiers,
                ..
            } if props.tab_steps => {
                cx.dismiss(Reason::Key);
                if let Some(anchor) = props.anchor {
                    let step = if modifiers.contains(Modifiers::SHIFT) {
                        Step::Back
                    } else {
                        Step::Next
                    };
                    cx.lease().focus_step(anchor, step);
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

/// A pop-up's panel, its root's first child: its content stacked at its
/// origin, and a press on it kept from the scrim.
pub(crate) struct PanelBody;

impl Body for PanelBody {
    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Down { .. }) {
            Handled::Yes
        } else {
            Handled::No
        }
    }
}
