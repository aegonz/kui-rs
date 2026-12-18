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
    /// What Tab does in it.
    pub(crate) tab: TabRule,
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
            && self.tab == other.tab
            && self.anchor == other.anchor
            && self.margin.to_bits() == other.margin.to_bits()
            && self.answers == other.answers
    }
}

/// What Tab and Shift-Tab do in a pop-up when its content leaves them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabRule {
    /// Nothing: the core's Tab traversal runs.
    Pass,
    /// Close it and step on from its anchor: a menu.
    Step,
    /// Close it and step nowhere, the step in its dismissal
    /// ([`Dismissed::tab`]): [`super::Popup::tab_hands_back`].
    HandBack,
}

/// A pop-up's root: its panel measured loose to the window less its
/// margin; no row written (the core draws its placement, enter and exit);
/// a press on itself, the scrim, swallowed, and closing it when its rules
/// hold [`Dismiss::OUTSIDE_PRESS`]; a cancel the content left unhandled
/// closing it ([`Dismiss::CANCEL`]), or, modal, only asking (an alert's
/// answering it: closed, and answered by nothing else before it is gone);
/// Tab or Shift-Tab, in a menu, closing it and stepping on from its anchor,
/// or, told to hand it back, closing it with the step in its dismissal;
/// Enter the content left unhandled running its `enter` (a sheet's or an
/// alert's default button), taken and unused while that is off; its
/// dismissal fired as its `on_dismiss`. A held key's repeats ask nothing.
pub(crate) struct HostBody<S, M, E> {
    /// The step of the Tab whose dismissal it asked
    /// ([`TabRule::HandBack`]), until that dismissal is heard.
    handed: Option<Step>,
    types: PhantomData<Types<S, M, E>>,
}

/// The types a [`HostBody`] reads its props as, held by type alone.
type Types<S, M, E> = fn() -> (S, M, E);

impl<S, M, E> HostBody<S, M, E> {
    pub(crate) const fn new() -> Self {
        Self {
            handed: None,
            types: PhantomData,
        }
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
                // A step is kept only when the Tab's own dismissal took
                // (the core owes the pop-up that key's reason from then), so
                // it is heard with that dismissal.
                let tab = self.handed.take();
                debug_assert!(
                    tab.is_none() || reason == Reason::Key,
                    "a handed-back Tab is heard with its own dismissal, not {reason:?}"
                );
                let heard = Dismissed {
                    reason,
                    generation,
                    tab,
                };
                cx.lease().fire(&props.on_dismiss, heard);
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
                let heard = Dismissed {
                    reason,
                    generation,
                    tab: None,
                };
                lease.fire(&props.on_dismiss, heard);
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
            Ask::Tab(step) => match props.tab {
                TabRule::Pass => return Handled::No,
                TabRule::Step => {
                    cx.dismiss(Reason::Key);
                    if let Some(anchor) = props.anchor {
                        cx.lease().focus_step(anchor, step);
                    }
                }
                // Its close gives the focus back to its return target. The
                // step is kept only for a dismissal this Tab asked: one
                // closing already (its content picked on the same key)
                // hears its own reason, and no step.
                TabRule::HandBack => {
                    if cx.dismiss(Reason::Key) {
                        self.handed = Some(step);
                    }
                }
            },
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
    /// Tab or Shift-Tab: in a menu stepping on from its anchor, or handed
    /// back ([`TabRule`]).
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
