//! How a focused field answers Undo and Redo while it keeps no edit
//! history: shared by [`super::TextField`] and [`crate::NumField`].

use kui_core::input::{Command, Handled};
use kui_core::phase::{EventCx, Lease};
use kui_core::undo::{TextUndo, Tier};

/// What the user typed into a focused field, as one change in the window's
/// undo order. The field cannot reverse it yet, but it keeps Undo while
/// the typing is the window's newest change, and beeps, so an Undo meant
/// for the typing never reverses the app's last edit behind the field. It
/// reports the typing too, so the Edit menu says "Undo Typing" whenever the
/// key reaches the field, and the app's edit whenever it reaches that.
///
/// Typing the app recorded, an undo edit it pushed as the field told it of
/// the change, the submit or the commit, is the app's to undo: the field
/// then passes Undo on, though it keeps the focus.
#[derive(Debug, Default)]
pub(crate) struct Typing {
    /// The typing's stamp ([`EventCx::undo_stamp`]), or none while the
    /// field holds nothing typed since it took the focus. A field without
    /// the focus holds none.
    stamp: Option<u64>,
    /// The app recorded the last change it was told of.
    recorded: bool,
}

impl Typing {
    /// The user changed the text. Typing takes a stamp once, and again only
    /// after another change in the window, as it is then the newer one again
    /// (and, as any new change, voids what the hub could redo, unless the
    /// field is in a modal pop-up open over the app).
    pub(crate) fn edited(&mut self, cx: &mut EventCx<'_>) {
        if self.stamp != Some(cx.undo_state().newest) {
            self.stamp = Some(cx.undo_stamp());
            cx.set_text_undo(self.report());
        }
    }

    /// Tell the app with `fire` what the user did: changed the text, or
    /// submitted or committed it (`typed`: it is an edit too). An app that
    /// records it has it in the window's undo order already, so the field
    /// claims nothing, and takes no stamp, which lets the app's edits of one
    /// run of typing merge.
    pub(crate) fn told(
        &mut self,
        cx: &mut EventCx<'_>,
        typed: bool,
        fire: impl FnOnce(&mut Lease<'_>),
    ) {
        let epoch = cx.undo_state().epoch;
        fire(cx.lease());
        self.recorded = cx.undo_state().epoch != epoch;
        if self.recorded {
            self.settled(cx);
        } else if typed {
            self.edited(cx);
        }
    }

    /// The user changed the text, and the app was not told: it holds no
    /// edit of it, whatever it recorded before.
    pub(crate) fn untold(&mut self, cx: &mut EventCx<'_>, typed: bool) {
        self.recorded = false;
        if typed {
            self.edited(cx);
        }
    }

    /// A composition was committed as it stood, which changes no text, so
    /// the app is not told. It is the app's if its last step was.
    pub(crate) fn kept(&mut self, cx: &mut EventCx<'_>) {
        if !self.recorded {
            self.edited(cx);
        }
    }

    /// Whether the field holds nothing typed, as one that takes the focus
    /// always does: the window drops what a field without it reports.
    pub(crate) const fn is_empty(&self) -> bool {
        self.stamp.is_none()
    }

    /// No typing is left that is the field's to answer for: it lost the
    /// focus, the user took it back, or the app recorded it.
    pub(crate) fn settled(&mut self, cx: &mut EventCx<'_>) {
        if self.stamp.take().is_some() {
            cx.set_text_undo(self.report());
        }
    }

    /// Undo or Redo (`command`) at the focused field. An open composition
    /// (`composing`) keeps both and changes nothing, so neither reverses an
    /// app's edit behind it. Otherwise the field passes them on unless it
    /// holds typing and the app has no newer change to answer with.
    pub(crate) fn command(
        &self,
        cx: &mut EventCx<'_>,
        command: Command,
        repeat: bool,
        composing: bool,
    ) -> Handled {
        if composing {
            return Handled::Yes;
        }
        if self.stamp.is_none() || cx.undo_tier(&self.report(), command) == Tier::App {
            return Handled::No;
        }
        if !repeat {
            cx.lease().beep();
        }
        Handled::Yes
    }

    const fn report(&self) -> TextUndo {
        TextUndo {
            undo_top: self.stamp,
            redo_top: None,
            redo_epoch: 0,
        }
    }
}
