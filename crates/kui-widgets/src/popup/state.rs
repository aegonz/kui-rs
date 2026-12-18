//! Whether a pop-up is open, and which opening it is.

use kui_core::cells::Local;
use kui_core::input::Step;
use kui_core::overlay::Reason;
use kui_core::phase::{Action, ActionCx, Lens, State, StateId};

/// Whether a pop-up is open, and its generation: which opening it is.
///
/// A plain value in the app's state. An action opens and closes it; a view
/// reads it and declares the pop-up while it is open ([`crate::Ui::popup`]).
/// Each opening from closed is a new generation, which [`crate::Ui::popup`]
/// folds into the pop-up's key: a pop-up closed and opened again in one
/// dispatch mounts fresh beside the one still leaving, never revives it.
///
/// A pop-up declared from other state (a sheet shown while an `Option` is
/// `Some`) keeps one of these beside it all the same, so its reopen is a
/// new generation too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PopupState {
    open: bool,
    generation: u32,
}

impl PopupState {
    /// Closed, at generation 0.
    pub const CLOSED: Self = Self {
        open: false,
        generation: 0,
    };

    /// Closed, at generation 0.
    #[must_use]
    pub const fn new() -> Self {
        Self::CLOSED
    }

    /// Whether it is open.
    #[must_use]
    pub const fn is_open(self) -> bool {
        self.open
    }

    /// Its generation: which opening it is, or was last.
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation
    }

    /// Open it: from closed, a new generation; open already, nothing. A
    /// state its owner kept open past a dismissal (its pop-up latched
    /// closed) is open already: close it first to open it again.
    pub const fn open(&mut self) {
        if !self.open {
            self.open = true;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Close it. Its pop-up closes at the next Build, which reads this:
    /// until then it is open, and Enter in the same input still runs its
    /// [`crate::Popup::on_enter`]. A control that must stop that closes the
    /// pop-up from its event first
    /// ([`kui_core::phase::EventCx::dismiss`]).
    pub const fn close(&mut self) {
        self.open = false;
    }

    /// Open it when closed ([`Self::open`]), close it when open.
    pub const fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// The pop-up of `generation` was dismissed: close it, unless that was
    /// an earlier opening's (one closed and opened again since, whose
    /// dismissal came late). Whether it closed.
    pub const fn dismissed(&mut self, generation: u32) -> bool {
        if self.open && generation == self.generation {
            self.open = false;
            true
        } else {
            false
        }
    }

    /// The pop-up's `on_dismiss` for the state `field` reaches: it closes
    /// the opening it was dismissed for, never a newer one
    /// ([`Self::dismissed`]). What [`crate::Ui::popup`]'s example writes by
    /// hand.
    ///
    /// Two made in one crate for the same field compare equal. Its reducer
    /// is generic, so two made in two crates may not: a view that rebinds on
    /// that pays one rebind.
    ///
    /// ```
    /// use kui_core::cells::Local;
    /// use kui_core::phase::{Config, Phases};
    /// use kui_widgets::{Dismissed, PopupState};
    /// use kui_widgets::popup::Reason;
    ///
    /// kui_core::state! {
    ///     struct Page {
    ///         filter: Local<PopupState>,
    ///     }
    /// }
    ///
    /// let mut phases = Phases::new(Config::default(), || {}, ());
    /// let mut lease = phases.lease();
    /// let st = lease.insert_state(|cx| Page { filter: cx.local(PopupState::new()) });
    /// let closed = PopupState::closer(Page::filter(st));
    /// let open = |lease: &mut kui_core::phase::Lease<'_>| {
    ///     lease.update(st, |page, marks| page.filter.edit(marks, PopupState::open));
    ///     lease.state(st).unwrap().filter.get(&*lease).generation()
    /// };
    /// let first = open(&mut lease);
    /// let heard = |generation| Dismissed {
    ///     reason: Reason::OutsidePress,
    ///     generation,
    ///     tab: None,
    /// };
    /// lease.fire(&closed, heard(first));
    /// assert!(!lease.state(st).unwrap().filter.get(&lease).is_open());
    /// // A late dismissal of the first opening leaves the second open.
    /// let second = open(&mut lease);
    /// lease.fire(&closed, heard(first));
    /// assert!(lease.state(st).unwrap().filter.get(&lease).is_open());
    /// lease.fire(&closed, heard(second));
    /// assert!(!lease.state(st).unwrap().filter.get(&lease).is_open());
    /// assert_eq!(closed, PopupState::closer(Page::filter(st)));
    /// ```
    #[must_use]
    pub const fn closer<S: State>(
        field: Lens<S, Local<Self>>,
    ) -> Action<S, Lens<S, Local<Self>>, Dismissed> {
        Action::new(field.state(), field, close::<S>)
    }
}

/// [`PopupState::closer`]'s reducer.
#[inline(never)]
fn close<S: State>(
    cx: &mut ActionCx<'_>,
    st: StateId<S>,
    field: Lens<S, Local<PopupState>>,
    heard: Dismissed,
) {
    cx.update(st, |state, marks| {
        // A late dismissal of an older opening changes nothing, and marks
        // nothing.
        field
            .get_mut(state)
            .edit_if(marks, |popup| ((), popup.dismissed(heard.generation)));
    });
}

/// A pop-up's dismissal, as its `on_dismiss` action gets it: why it closes,
/// which opening it was ([`PopupState::dismissed`]) and the Tab it hands
/// back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dismissed {
    /// Why it closes.
    pub reason: Reason,
    /// The generation of the opening it closes.
    pub generation: u32,
    /// The step of the Tab or Shift-Tab that closed it, for its owner to
    /// take ([`crate::Popup::tab_hands_back`]); with it the reason is
    /// [`Reason::Key`]. `None` for every other close, and for a menu's Tab,
    /// which steps on itself.
    pub tab: Option<Step>,
}
