//! What a [`super::Request`] reads besides its remote: whether its server
//! can be reached, when its value was loaded, and whether it is pending.

use std::fmt;

use kui_core::cells::{Latest, Local, Words};
use kui_core::phase::{Lens, Rd, State, lane};
use kui_core::remote::{HasReach, Reach, Remote};

use crate::spinner::ActiveSource;
use crate::ui::Ui;

/// Seals [`ReachSource`] and [`UpdatedSource`], one each: a lens on a
/// text cell whose value also tells a reach is both.
mod own {
    pub trait Reach {}
    pub trait Updated {}
}

/// Whether the server behind a request can be reached. Sealed.
///
/// `()` (always [`Reach::Live`]), or a lens on a `Local` or `Latest` cell
/// of a [`HasReach`] value, such as kui-tokio's link state. The presenter
/// reads it in Build only while there is no value to show, and its status
/// line in Paint.
pub trait ReachSource: own::Reach + Copy + PartialEq + Send + 'static {
    /// The reach now, a tracked Build read.
    #[doc(hidden)]
    fn reach_in_build(self, ui: &Ui<'_>) -> Reach;

    /// The reach now, a tracked Paint read.
    #[doc(hidden)]
    fn reach_in_paint(self, rd: &Rd<'_, lane::Paint>) -> Reach;
}

impl own::Reach for () {}
impl ReachSource for () {
    #[inline]
    fn reach_in_build(self, _ui: &Ui<'_>) -> Reach {
        Reach::Live
    }

    #[inline]
    fn reach_in_paint(self, _rd: &Rd<'_, lane::Paint>) -> Reach {
        Reach::Live
    }
}

impl<S: State, V: HasReach + Send + 'static> own::Reach for Lens<S, Local<V>> {}
impl<S: State, V: HasReach + Send + 'static> ReachSource for Lens<S, Local<V>> {
    #[inline]
    fn reach_in_build(self, ui: &Ui<'_>) -> Reach {
        ui.read(ui.field(self)).reach()
    }

    #[inline]
    fn reach_in_paint(self, rd: &Rd<'_, lane::Paint>) -> Reach {
        rd.local(rd.field(self)).reach()
    }
}

impl<S: State, V: HasReach + Words + Send + 'static> own::Reach for Lens<S, Latest<V>> {}
impl<S: State, V: HasReach + Words + Send + 'static> ReachSource for Lens<S, Latest<V>> {
    #[inline]
    fn reach_in_build(self, ui: &Ui<'_>) -> Reach {
        ui.latest(ui.field(self)).reach()
    }

    #[inline]
    fn reach_in_paint(self, rd: &Rd<'_, lane::Paint>) -> Reach {
        rd.latest(rd.field(self)).reach()
    }
}

/// When the shown value was loaded, as the app words it ("12:04"): `()`
/// (no time), or a lens on a text cell the app's reply handler sets. Read
/// by the status line in Paint. Sealed.
pub trait UpdatedSource: own::Updated + Copy + PartialEq + Send + 'static {
    /// The text now, a tracked Paint read; `""` for none.
    #[doc(hidden)]
    fn read_updated<'r>(self, rd: &'r Rd<'_, lane::Paint>) -> &'r str;
}

impl own::Updated for () {}
impl UpdatedSource for () {
    #[inline]
    fn read_updated<'r>(self, _rd: &'r Rd<'_, lane::Paint>) -> &'r str {
        ""
    }
}

impl<S: State, T: AsRef<str> + Send + 'static> own::Updated for Lens<S, Local<T>> {}
impl<S: State, T: AsRef<str> + Send + 'static> UpdatedSource for Lens<S, Local<T>> {
    #[inline]
    fn read_updated<'r>(self, rd: &'r Rd<'_, lane::Paint>) -> &'r str {
        rd.local(rd.field(self)).as_ref()
    }
}

/// "This remote is pending", and with `.1` only while it has a value to
/// show: a spinner's [`ActiveSource`], read in Paint, so a refresh turns the
/// spinner on and off with no Build. The status line's spinner is the
/// second kind: with no value, the content's place shows the wait.
pub(crate) struct Pending<S, T, E>(pub(crate) Lens<S, Local<Remote<T, E>>>, pub(crate) bool);

impl<S, T, E> Clone for Pending<S, T, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, T, E> Copy for Pending<S, T, E> {}

impl<S, T, E> PartialEq for Pending<S, T, E> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 && self.1 == other.1
    }
}

impl<S, T, E> fmt::Debug for Pending<S, T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Pending")
            .field(&self.0)
            .field(&self.1)
            .finish()
    }
}

impl<S: State, T: Send + 'static, E: Send + 'static> ActiveSource for Pending<S, T, E> {
    #[inline]
    fn read_active(self, rd: &Rd<'_, lane::Paint>) -> bool {
        let remote = rd.local(rd.field(self.0));
        remote.is_pending() && (!self.1 || remote.value().is_some())
    }
}
