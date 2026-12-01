//! The app's menu items a window enables and checks at run time: one bit
//! per gated item and one per checkable item of the window's bar
//! ([`Config::menu_bar`](super::Config::menu_bar)), by the item's place in
//! the bar's [`CommandIndex`](kui_types::CommandIndex).
//!
//! The words are written wherever the window's state is: a handler or a
//! setup through the [`Lease`], a `Props` body through its [`PropsCx`], an
//! ingest's apply through its [`Marks`]. A write that changes a bit marks
//! the words dirty, and the window hands them to its host at the end of the
//! step that wrote them ([`Phases::take_command_words`]): a covered or
//! hidden window too, which builds no frame. The host's menu reads them
//! when it opens and when it matches a chord.
//!
//! The bits are per window, and the menu shows the key window's: each
//! window sets its own.

use kui_types::{CheckedBar, CommandId};

use super::cx::{Marks, PropsCx};
use super::{Lease, Phases};

/// A window's enabled and checked words.
#[derive(Debug)]
pub(crate) struct CommandBits {
    /// The bar whose index places each item's bit.
    bar: &'static CheckedBar,
    /// Bit `i`: the bar's gated item `i` is enabled. All set at first.
    enabled: u64,
    /// Bit `i`: the bar's checkable item `i` is checked. None at first.
    checked: u64,
    /// Changed since the window last took them. Set at first, so the
    /// window's first hand-over carries them whatever ran before it.
    dirty: bool,
}

impl CommandBits {
    /// `bar`'s words: every gated item enabled, no item checked.
    pub(crate) const fn new(bar: &'static CheckedBar) -> Self {
        Self {
            bar,
            enabled: u64::MAX,
            checked: 0,
            dirty: true,
        }
    }

    fn set_enabled(&mut self, id: CommandId, enabled: bool) {
        let bit = self.bar.index().gated_bit(id);
        debug_assert!(
            bit.is_some(),
            "set_command_enabled: {id:?} is not a gated item of the window's Config::menu_bar"
        );
        if let Some(bit) = bit {
            self.dirty |= set_bit(&mut self.enabled, bit, enabled);
        }
    }

    fn set_checked(&mut self, id: CommandId, checked: bool) {
        let bit = self.bar.index().checkable_bit(id);
        debug_assert!(
            bit.is_some(),
            "set_command_checked: {id:?} is not a checkable item of the window's Config::menu_bar"
        );
        if let Some(bit) = bit {
            self.dirty |= set_bit(&mut self.checked, bit, checked);
        }
    }
}

/// Set or clear `bit` of `word`; whether that changed it.
const fn set_bit(word: &mut u64, bit: u32, on: bool) -> bool {
    let old = *word;
    let mask = 1 << bit;
    *word = if on { old | mask } else { old & !mask };
    *word != old
}

/// The app's menu items, from a handler or a setup.
impl Lease<'_> {
    /// Enable or disable the app's item `id` in this window's menu bar: an
    /// item the bar declares [`gated`](kui_types::Item::gated), which
    /// starts enabled. The menu greys a disabled item, and its typed chord
    /// goes on to the window as a key-down. A `Props` body writes it with
    /// [`PropsCx::set_command_enabled`], an ingest's apply with
    /// [`Marks::set_command_enabled`]. The window hands its words to the
    /// host at the end of the step that wrote them, covered or hidden too
    /// (one compare, then two atomic stores); a write that changes nothing
    /// hands over nothing.
    ///
    /// Until then the menu matches presses against the old words, and
    /// commands already waiting in the window are still delivered: a press
    /// the menu took before the hand-over reaches its handler after this
    /// call, so a handler that must not run while its item is disabled
    /// checks its own state.
    ///
    /// The bits are per window, and the menu shows the key window's.
    ///
    /// # Panics
    ///
    /// In a debug build, when `id` is not a gated item of the window's bar
    /// ([`Config::menu_bar`](super::Config::menu_bar)); a release build
    /// ignores the call.
    pub fn set_command_enabled(&mut self, id: CommandId, enabled: bool) {
        self.phases.marks.commands.set_enabled(id, enabled);
    }

    /// Show or clear the check mark beside the app's item `id` in this
    /// window's menu bar: an item the bar declares
    /// [`checkable`](kui_types::Item::checkable), which starts with none.
    /// Handed to the host as [`Self::set_command_enabled`]'s bits are.
    ///
    /// # Panics
    ///
    /// In a debug build, when `id` is not a checkable item of the window's
    /// bar; a release build ignores the call.
    pub fn set_command_checked(&mut self, id: CommandId, checked: bool) {
        self.phases.marks.commands.set_checked(id, checked);
    }
}

/// The app's menu items, from a `Props` body: a bridge that reads what an
/// item should show writes it here as it runs.
impl PropsCx<'_> {
    /// [`Lease::set_command_enabled`], from a `Props` body.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_enabled`].
    pub fn set_command_enabled(&mut self, id: CommandId, enabled: bool) {
        self.commands.set_enabled(id, enabled);
    }

    /// [`Lease::set_command_checked`], from a `Props` body.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_checked`].
    pub fn set_command_checked(&mut self, id: CommandId, checked: bool) {
        self.commands.set_checked(id, checked);
    }
}

/// The app's menu items, from an ingest's apply: a feed's event can
/// enable an item with no frame, in a window that is covered or hidden.
impl Marks {
    /// [`Lease::set_command_enabled`], from an ingest's apply.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_enabled`].
    pub fn set_command_enabled(&mut self, id: CommandId, enabled: bool) {
        self.commands.set_enabled(id, enabled);
    }

    /// [`Lease::set_command_checked`], from an ingest's apply.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_checked`].
    pub fn set_command_checked(&mut self, id: CommandId, checked: bool) {
        self.commands.set_checked(id, checked);
    }
}

impl Phases {
    /// The window's menu words, enabled then checked, when a write changed
    /// them since the last take ([`Lease::set_command_enabled`]); `None`
    /// otherwise, at the cost of one compare. The window's first take
    /// carries them, written or not. The window hands them to its host at
    /// the end of each step.
    pub const fn take_command_words(&mut self) -> Option<(u64, u64)> {
        let bits = &mut self.marks.commands;
        if bits.dirty {
            bits.dirty = false;
            Some((bits.enabled, bits.checked))
        } else {
            None
        }
    }

    /// The window's menu words as they stand, enabled then checked, read
    /// without taking them: the next [`Self::take_command_words`] answers
    /// as it would have. A window gives them to a host's cell as it is
    /// attached, so the host's menu shows the setup's words before the
    /// window's first step.
    pub const fn command_words(&self) -> (u64, u64) {
        let bits = &self.marks.commands;
        (bits.enabled, bits.checked)
    }
}
