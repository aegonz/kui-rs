//! Whether a pop-up is open, and which opening it is.

use kui_core::overlay::Reason;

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

    /// Close it.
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
}

/// A pop-up's dismissal, as its `on_dismiss` action gets it: why it closes
/// and which opening it was ([`PopupState::dismissed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dismissed {
    /// Why it closes.
    pub reason: Reason,
    /// The generation of the opening it closes.
    pub generation: u32,
}
