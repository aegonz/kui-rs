//! A pop-up's root body and its panel's.

use std::marker::PhantomData;

use kui_core::input::{Event, Handled, Key, Modifiers, NamedKey, Step};
use kui_core::layout::{Constraints, Size};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::overlay::{Dismiss, Reason};
use kui_core::phase::{Action, Body, EventCx, MeasureCx, Rd, lane};

use super::Dismissed;
use crate::button::Click;

/// A pop-up root's props ([`HostBody`]).
#[derive(Debug)]
pub(crate) struct HostProps<S, M, E> {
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
    /// What Enter does when the content leaves it.
    pub(crate) enter: Option<E>,
    /// A cancel answers it, as its buttons do: an alert.
    pub(crate) answers: bool,
}

impl<S, M: Copy, E: Copy> Clone for HostProps<S, M, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, M: Copy, E: Copy> Copy for HostProps<S, M, E> {}

impl<S, M: PartialEq, E: PartialEq> PartialEq for HostProps<S, M, E> {
    fn eq(&self, other: &Self) -> bool {
        self.on_dismiss == other.on_dismiss
            && self.enter == other.enter
            && self.generation == other.generation
            && self.rules == other.rules
            && self.modal == other.modal
            && self.tab_steps == other.tab_steps
            && self.anchor == other.anchor
            && self.margin.to_bits() == other.margin.to_bits()
            && self.answers == other.answers
    }
}

/// A pop-up's root: its panel measured loose to the window less its
/// margin; no row written (the core draws its placement, enter and exit);
/// a press on itself, the scrim, swallowed, and closing it when its rules
/// hold [`Dismiss::OUTSIDE_PRESS`]; a cancel the content left unhandled
/// closing it ([`Dismiss::CANCEL`]), or, modal, only asking (an alert's
/// answering it: closed, and answered by nothing else before it is gone);
/// Tab or Shift-Tab, in a menu, closing it and stepping on from its anchor;
/// Enter the content left unhandled running its `enter` (a sheet's or an
/// alert's default button), taken and unused while that is off; its
/// dismissal fired as its `on_dismiss`. A held key's repeats ask nothing.
pub(crate) struct HostBody<S, M, E>(PhantomData<Types<S, M, E>>);

/// The types a [`HostBody`] reads its props as, held by type alone.
type Types<S, M, E> = fn() -> (S, M, E);

impl<S, M, E> HostBody<S, M, E> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static, E: Click> Body for HostBody<S, M, E> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let max = cx.constraints().max;
        let margin = crate::non_negative(rd.props::<HostProps<S, M, E>>().margin);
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
        // The event first: one the host has no arm for (a pointer move over
        // the scrim) leaves before its props are read.
        let ask = match *event {
            Event::Dismiss { reason } => Ask::Heard(reason),
            // A press that missed the panel, on the scrim.
            Event::Down { .. } => Ask::Press,
            Event::Key {
                key: Key::Named(NamedKey::Escape),
                pressed: true,
                repeat: false,
                ..
            } => Ask::Cancel,
            Event::Key {
                key: Key::Named(NamedKey::Enter),
                pressed: true,
                repeat,
                modifiers,
                ..
            } if modifiers.is_empty() => Ask::Enter { repeat },
            Event::Key {
                key: Key::Named(NamedKey::Tab),
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } if modifiers.is_empty() => Ask::Tab(Step::Next),
            Event::Key {
                key: Key::Named(NamedKey::Tab),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::SHIFT,
                ..
            } => Ask::Tab(Step::Back),
            _ => return Handled::No,
        };
        let Some(&props) = cx.props::<HostProps<S, M, E>>() else {
            return Handled::No;
        };
        let generation = props.generation;
        match ask {
            Ask::Heard(reason) => {
                cx.lease()
                    .fire(&props.on_dismiss, Dismissed { reason, generation });
            }
            Ask::Press => {
                if props.rules.contains(Dismiss::OUTSIDE_PRESS) {
                    cx.dismiss(Reason::OutsidePress);
                }
            }
            Ask::Cancel if !props.rules.contains(Dismiss::CANCEL) => return Handled::No,
            // An alert's cancel answers it: it closes, and nothing else
            // answers it before it is gone (a focused button's Enter after
            // Escape runs nothing). Its dismissal is heard after the input.
            Ask::Cancel if props.modal && props.answers => {
                let node = cx.node();
                cx.lease().answer_modal(node, Reason::Cancel);
            }
            // A sheet's cancel asks: noted in the core, so nothing answers
            // it until the next frame (Escape then Enter runs no confirm).
            Ask::Cancel if props.modal => {
                let node = cx.node();
                let lease = cx.lease();
                let _ = lease.ask_modal(node);
                let reason = Reason::Cancel;
                lease.fire(&props.on_dismiss, Dismissed { reason, generation });
            }
            Ask::Cancel => {
                cx.dismiss(Reason::Cancel);
            }
            Ask::Enter { .. } if props.enter.is_none() => return Handled::No,
            // A repeat is taken and runs nothing: a held Enter whose press
            // ran the default runs it once. (The core sends a press's
            // repeats only to the node that took the press, so one held
            // from before the pop-up opened never comes here.)
            Ask::Enter { repeat: true } => {}
            // A pop-up closed earlier in the same input (dismissed, or
            // answered by a captor that passed the key on: its root inert)
            // takes the key and runs nothing, and so does a sheet asked to
            // close, until the next frame builds its owner's answer. This
            // gate holds every `on_enter`; a `Sheet`'s confirm checks again.
            Ask::Enter { repeat: false } => {
                if let Some(enter) = props.enter {
                    let node = cx.node();
                    let lease = cx.lease();
                    let takes = if props.modal {
                        lease.modal_takes_answer(node)
                    } else {
                        // The host is the pop-up's root, inert from its
                        // dismissal on.
                        lease
                            .nodes()
                            .node(node)
                            .is_some_and(|root| !root.flags().contains(NodeFlags::INERT))
                    };
                    if takes {
                        enter.click_from(lease, node);
                    }
                }
            }
            Ask::Tab(_) if !props.tab_steps => return Handled::No,
            Ask::Tab(step) => {
                cx.dismiss(Reason::Key);
                if let Some(anchor) = props.anchor {
                    cx.lease().focus_step(anchor, step);
                }
            }
        }
        Handled::Yes
    }
}

/// What an event asks of a pop-up's root ([`HostBody`]).
#[derive(Clone, Copy)]
enum Ask {
    /// Its dismissal, heard from the core.
    Heard(Reason),
    /// A press on its scrim.
    Press,
    /// Escape.
    Cancel,
    /// Enter, bare; `repeat` for a held key's repeats.
    Enter { repeat: bool },
    /// Tab, stepping on from its anchor.
    Tab(Step),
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
