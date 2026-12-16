//! Sheets and alerts: modal cards on the window, a title over the app's
//! content or a message, and a row of buttons ([`crate::Ui::sheet`],
//! [`crate::Ui::alert`]).
//!
//! One rule for Enter, in this order, the first that uses it: the focused
//! control (a focused button presses itself, a text field with its own
//! submit keeps it), then the pop-up's root, which runs the default button
//! ([`crate::Popup::on_enter`]). An alert that destroys something has no
//! default: Enter does nothing there. A sheet's Escape asks the owner,
//! through `on_dismiss` with [`Reason::Cancel`], and the sheet stays until
//! the owner closes it; an alert's Escape answers it through the core and
//! closes it, with the same reason.

use std::time::Instant;

use kui_core::node::NodeId;
use kui_core::overlay::Reason;
use kui_core::phase::{Action, Lease};
use kui_text::StyleId;

use crate::button::{Button, Click};
use crate::feel::Finish;
use crate::label::Label;
use crate::popup::{Dismissed, OnEnter, Popover};
use crate::spacer::Spacer;
use crate::text::Text;
use crate::ui::{Lay, PopupNode, Ui};

/// A sheet's width when it is told none, in points.
pub const SHEET_WIDTH: f32 = 480.0;

/// An alert's width when it is told none, in points.
pub const ALERT_WIDTH: f32 = 280.0;

/// The space between a card's title, its content and its buttons, in
/// points.
const GAP: f32 = 12.0;

/// The space between two buttons, in points.
const BUTTON_GAP: f32 = 8.0;

/// The label of the Cancel an alert with a destructive button gets when it
/// declares none.
const CANCEL: &str = "Cancel";

/// The label of the one button of an alert that declares none.
const OK: &str = "OK";

/// A sheet's or an alert's two text styles: its title's, and its
/// message's and buttons'.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogText {
    /// The title's.
    pub title: StyleId,
    /// The message's and the buttons'.
    pub body: StyleId,
}

impl DialogText {
    /// `title` for the title, `body` for the rest.
    #[must_use]
    pub const fn new(title: StyleId, body: StyleId) -> Self {
        Self { title, body }
    }
}

/// A sheet ([`crate::Ui::sheet`]): a title, the app's content, then its
/// buttons, on a card at the window's centre ([`Self::from_top`] hangs it
/// from the top), the window dimmed behind it.
///
/// - **Confirm does not close it.** Its action does, by closing the
///   sheet's [`crate::PopupState`], because a save can fail. Enter runs it
///   when the content leaves the key; while [`Self::confirm_enabled`] is
///   false neither the button nor Enter runs it.
/// - **Cancel and Escape only ask**: they fire `on_dismiss` with
///   [`Reason::Cancel`], so an app can ask about unsaved edits first.
///   [`crate::PopupState::closer`] closes at once. After an ask, confirm
///   (its button or Enter) runs nothing for the rest of that dispatch (the
///   input handled at one clock sample, [`kui_core::phase::Lease::ask_modal`]):
///   Escape then Enter in one dispatch never confirms after a cancel the
///   app takes; a sheet the app keeps open takes the next Enter. A
///   decision made inside `on_dismiss` is covered whole. Two inputs can
///   reach two dispatches before the frame that builds the app's answer
///   (a window dispatches what waits before an app event, and dispatches
///   each input as it comes while it is covered): an Enter in the second
///   confirms. An app that decides later (it awaits something before it
///   closes or keeps the sheet) turns confirm off
///   ([`Self::confirm_enabled`]) while it decides.
/// - It starts at its content's first Tab stop, or the field the content
///   names ([`crate::Ui::initial_focus`]); with Full Keyboard Access off and
///   no field, on its root, where Enter and Escape still work.
/// - Its content is not scrolled for it: content that can be taller than a
///   low window brings its own [`crate::Scroll`].
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, Marks, StateId};
/// use kui_widgets::{DialogText, PopupState, Sheet, Ui};
///
/// kui_core::state! {
///     struct Page {
///         editing: Local<PopupState>,
///         valid: Local<bool>,
///     }
/// }
///
/// fn save(page: &mut Page, marks: &mut Marks) {
///     // The save went through: close the sheet.
///     page.editing.edit(marks, PopupState::close);
/// }
///
/// fn view(ui: &mut Ui<'_>, st: StateId<Page>, text: DialogText) {
///     let page = ui.state(st);
///     let (editing, valid) = (*ui.read(&page.editing), *ui.read(&page.valid));
///     let closed = PopupState::closer(Page::editing(st));
///     let sheet = Sheet::new("Edit item", text, closed)
///         .confirm("Save", Action::on(st, save))
///         .confirm_enabled(valid)
///         .cancel("Cancel");
///     ui.sheet(&editing, sheet).show(|ui| {
///         // The form's fields.
///     });
/// }
/// ```
#[derive(Debug)]
pub struct Sheet<S, M, C = ()> {
    title: Text,
    text: DialogText,
    on_dismiss: Action<S, M, Dismissed>,
    confirm: Option<(Text, C)>,
    enabled: bool,
    cancel: Option<Text>,
    width: f32,
    from_top: bool,
}

impl<S, M> Sheet<S, M> {
    /// A sheet titled `title`, in `text`, whose Cancel and Escape fire
    /// `on_dismiss`; no buttons until they are declared.
    #[must_use]
    pub fn new(
        title: impl Into<Text>,
        text: DialogText,
        on_dismiss: Action<S, M, Dismissed>,
    ) -> Self {
        Self {
            title: title.into(),
            text,
            on_dismiss,
            confirm: None,
            enabled: true,
            cancel: None,
            width: SHEET_WIDTH,
            from_top: false,
        }
    }
}

impl<S, M, C> Sheet<S, M, C> {
    /// Its default button, labelled `label`, at the row's trailing end:
    /// `click` runs from it and from Enter. It does not close the sheet.
    #[must_use]
    pub fn confirm<D: Click>(self, label: impl Into<Text>, click: D) -> Sheet<S, M, D> {
        Sheet {
            title: self.title,
            text: self.text,
            on_dismiss: self.on_dismiss,
            confirm: Some((label.into(), click)),
            enabled: self.enabled,
            cancel: self.cancel,
            width: self.width,
            from_top: self.from_top,
        }
    }

    /// Whether its default button takes a press and Enter (`true` until
    /// told). A view that reads the form's validity passes it here. It is
    /// the last build's value: an Enter in a field commits the field and
    /// goes on to the default in one press, so a value that Enter commits
    /// cannot turn the default off for that press. A `click` that must
    /// refuse such a value checks the form itself.
    #[must_use]
    pub fn confirm_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// A Cancel button labelled `label`, before the default: it fires
    /// `on_dismiss` with [`Reason::Cancel`], as Escape does.
    #[must_use]
    pub fn cancel(mut self, label: impl Into<Text>) -> Self {
        self.cancel = Some(label.into());
        self
    }

    /// Its card's width, in points ([`SHEET_WIDTH`] until told).
    #[must_use]
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Hung from the window's top edge, in place of its centre.
    #[must_use]
    pub fn from_top(mut self) -> Self {
        self.from_top = true;
        self
    }
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static, C: Click> Sheet<S, M, C> {
    /// Declared on `ui` while `state` is open, at the caller's site.
    #[track_caller]
    pub(crate) fn declare<'u, 'k>(
        self,
        ui: &'u mut Ui<'k>,
        state: &crate::PopupState,
    ) -> SheetNode<'u, 'k, S, M, C> {
        let generation = state.generation();
        let mut popup = crate::Popup::sheet(self.on_dismiss);
        if self.from_top {
            popup = popup.from_top();
        }
        let enabled = self.enabled;
        let enter = self
            .confirm
            .as_ref()
            .map(|(_, click)| OnEnter::new(Unasked(*click), enabled));
        let node = ui.popup(state, popup.with_enter(enter));
        SheetNode {
            node,
            body: SheetBody {
                title: self.title,
                text: self.text,
                cancel: self
                    .cancel
                    .map(|label| (label, Closing::ask(self.on_dismiss, generation))),
                confirm: self.confirm,
                enabled,
                width: self.width,
            },
        }
    }
}

/// A sheet being declared ([`crate::Ui::sheet`]): [`Self::show`] names its
/// content.
#[must_use]
pub struct SheetNode<'u, 'k, S, M, C> {
    node: PopupNode<'u, 'k, S, M, OnEnter<Unasked<C>, bool>>,
    body: SheetBody<S, M, C>,
}

/// What a sheet draws around its content.
struct SheetBody<S, M, C> {
    title: Text,
    text: DialogText,
    cancel: Option<(Text, Closing<(), S, M>)>,
    confirm: Option<(Text, C)>,
    enabled: bool,
    width: f32,
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static, C: Click> SheetNode<'_, '_, S, M, C> {
    /// Its content, named by `content` between its title and its buttons,
    /// while its state is open. Its root; `None` when its state is closed,
    /// or it is latched closed or refused ([`PopupNode::show`]).
    pub fn show(self, content: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        let Self { node, body } = self;
        node.show(|ui| {
            ui.popover(Popover::new().width(body.width)).show(|ui| {
                ui.column().gap(GAP).hug().stretch().show(|ui| {
                    ui.add(Label::text(body.title, body.text.title));
                    content(ui);
                    let style = body.text.body;
                    ui.row().gap(BUTTON_GAP).show(|ui| {
                        for slot in order() {
                            match slot {
                                Slot::Cancel => {
                                    if let Some((label, click)) = &body.cancel {
                                        ui.add(Button::labeled(label.clone(), style, *click));
                                    }
                                }
                                Slot::Main => {
                                    if let Some((label, click)) = &body.confirm {
                                        let click = Unasked(*click);
                                        let button = Button::labeled(label.clone(), style, click);
                                        ui.add(
                                            button.finish(Finish::Primary).enabled(body.enabled),
                                        );
                                    }
                                }
                                Slot::Other => {}
                                Slot::Space => {
                                    ui.add(Spacer::new().flex(1));
                                }
                            }
                        }
                    });
                });
            });
        })
    }
}

/// What an alert's main button is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The default: Enter presses it.
    Confirm,
    /// It destroys something: Enter presses nothing.
    Destructive,
}

/// An alert ([`crate::Ui::alert`]): a title, an optional message and at most
/// three buttons, on a card at the window's centre, the window dimmed
/// behind it.
///
/// | Declared with | Look | Enter | Escape |
/// |---|---|---|---|
/// | [`Self::confirm`] | `Primary` | presses it | |
/// | [`Self::destructive`] | `Negative` | presses nothing | |
/// | [`Self::other`] | `Neutral` | | |
/// | [`Self::cancel`] | `Neutral` | | presses it |
/// | neither `confirm` nor `destructive` | one "OK", `Primary` | presses it | |
///
/// - **Any button closes it**, after its action ran, and it hears
///   `on_dismiss` ([`Reason::Chosen`]; Cancel, as Escape, with
///   [`Reason::Cancel`]), which must close its state, as
///   [`crate::PopupState::closer`] does.
/// - **It is answered once an opening.** A second press or Enter before it
///   is gone (two in one dispatch) runs nothing.
/// - **A button answers its own alert**, the one it is in: a press held on
///   it while another alert opens over it answers it, not the new one; a
///   press on it while the one above it fades answers it.
/// - **Escape always closes it** ([`Reason::Cancel`]), also when it draws
///   no Cancel; its main action does not run, and nothing else answers it
///   after it (Escape then Enter in one dispatch runs no button). An alert
///   that must be answered reads the reason in `on_dismiss`.
/// - With a destructive button there is no default, so a reflex Enter does
///   nothing; one with no Cancel gets one.
/// - The buttons go in the platform's order: on macOS the main one trails,
///   Cancel before it, the other at the leading end.
/// - Its first focus, with Full Keyboard Access on, is its default button,
///   or Cancel when it has a destructive one; with it off, its root, where
///   Enter and Escape still work and from which the focus goes back.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, ActionCx, StateId};
/// use kui_widgets::{Alert, DialogText, PopupState, Ui};
///
/// kui_core::state! {
///     struct Page {
///         confirm: Local<PopupState>,
///     }
/// }
///
/// fn delete(_cx: &mut ActionCx<'_>, _st: StateId<Page>, _draft: u32, (): ()) {}
///
/// fn view(ui: &mut Ui<'_>, st: StateId<Page>, text: DialogText, draft: u32) {
///     let confirm = *ui.read(&ui.state(st).confirm);
///     let closed = PopupState::closer(Page::confirm(st));
///     let alert = Alert::new("Delete 3 drafts?", text, closed)
///         .message("You can't undo this.")
///         .destructive("Delete", Action::new(st, draft, delete))
///         .cancel("Cancel");
///     ui.alert(&confirm, alert);
/// }
/// ```
#[derive(Debug)]
pub struct Alert<S, M, C = (), O = ()> {
    title: Text,
    text: DialogText,
    on_dismiss: Action<S, M, Dismissed>,
    message: Option<Text>,
    main: Option<(Text, C, Role)>,
    other: Option<(Text, O)>,
    cancel: Option<Text>,
    width: f32,
}

impl<S, M> Alert<S, M> {
    /// An alert titled `title`, in `text`, whose buttons and Escape fire
    /// `on_dismiss`; one "OK" until buttons are declared.
    #[must_use]
    pub fn new(
        title: impl Into<Text>,
        text: DialogText,
        on_dismiss: Action<S, M, Dismissed>,
    ) -> Self {
        Self {
            title: title.into(),
            text,
            on_dismiss,
            message: None,
            main: None,
            other: None,
            cancel: None,
            width: ALERT_WIDTH,
        }
    }
}

impl<S, M, C, O> Alert<S, M, C, O> {
    /// Its message, under the title.
    #[must_use]
    pub fn message(mut self, message: impl Into<Text>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Its default button, labelled `label`: `click`, then it closes. Enter
    /// presses it. In place of [`Self::destructive`]: the later call wins.
    #[must_use]
    pub fn confirm<D: Click>(self, label: impl Into<Text>, click: D) -> Alert<S, M, D, O> {
        self.main(label.into(), click, Role::Confirm)
    }

    /// Its button that destroys something, labelled `label`: `click`, then
    /// it closes. Never the default: Enter presses nothing. In place of
    /// [`Self::confirm`]: the later call wins. With no [`Self::cancel`] the
    /// alert gets one.
    #[must_use]
    pub fn destructive<D: Click>(self, label: impl Into<Text>, click: D) -> Alert<S, M, D, O> {
        self.main(label.into(), click, Role::Destructive)
    }

    /// A third button, labelled `label` ("Don't Save"): `click`, then it
    /// closes.
    #[must_use]
    pub fn other<P: Click>(self, label: impl Into<Text>, click: P) -> Alert<S, M, C, P> {
        Alert {
            title: self.title,
            text: self.text,
            on_dismiss: self.on_dismiss,
            message: self.message,
            main: self.main,
            other: Some((label.into(), click)),
            cancel: self.cancel,
            width: self.width,
        }
    }

    /// A Cancel button labelled `label`: it closes, as Escape does
    /// ([`Reason::Cancel`]).
    #[must_use]
    pub fn cancel(mut self, label: impl Into<Text>) -> Self {
        self.cancel = Some(label.into());
        self
    }

    /// Its card's width, in points ([`ALERT_WIDTH`] until told).
    #[must_use]
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    fn main<D>(self, label: Text, click: D, role: Role) -> Alert<S, M, D, O> {
        Alert {
            title: self.title,
            text: self.text,
            on_dismiss: self.on_dismiss,
            message: self.message,
            main: Some((label, click, role)),
            other: self.other,
            cancel: self.cancel,
            width: self.width,
        }
    }
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static, C: Click, O: Click>
    Alert<S, M, C, O>
{
    /// Declared on `ui` while `state` is open, at the caller's site.
    #[track_caller]
    pub(crate) fn declare(self, ui: &mut Ui<'_>, state: &crate::PopupState) -> Option<NodeId> {
        let generation = state.generation();
        let on_dismiss = self.on_dismiss;
        let (chosen, cancelled) = (Reason::Chosen, Reason::Cancel);
        let (main_label, click, role) = match self.main {
            Some((label, click, role)) => (label, Some(click), role),
            None => (Text::from(OK), None, Role::Confirm),
        };
        let main_click = Closing::answer(click, on_dismiss, chosen, generation);
        let cancel = match (self.cancel, role) {
            (Some(label), _) => Some(label),
            (None, Role::Destructive) => Some(Text::from(CANCEL)),
            (None, Role::Confirm) => None,
        };
        let cancel = cancel.map(|label| {
            let closes = Closing::answer(None::<()>, on_dismiss, cancelled, generation);
            (label, closes)
        });
        let other = self.other.map(|(label, click)| {
            (
                label,
                Closing::answer(Some(click), on_dismiss, chosen, generation),
            )
        });
        let destructive = role == Role::Destructive;
        // A destructive alert takes Enter and presses nothing.
        let popup = crate::Popup::alert(on_dismiss).on_enter(main_click, !destructive);
        let (title, message, text, width) = (self.title, self.message, self.text, self.width);
        ui.popup(state, popup).show(|ui| {
            ui.popover(Popover::new().width(width)).show(|ui| {
                ui.column().gap(GAP).hug().stretch().show(|ui| {
                    ui.add(Label::text(title, text.title));
                    if let Some(message) = message {
                        ui.add(Label::text(message, text.body));
                    }
                    let style = text.body;
                    ui.row().gap(BUTTON_GAP).show(|ui| {
                        let mut first = None;
                        for slot in order() {
                            match slot {
                                Slot::Other => {
                                    if let Some((label, click)) = &other {
                                        ui.add(Button::labeled(label.clone(), style, *click));
                                    }
                                }
                                Slot::Space => {
                                    ui.add(Spacer::new().flex(1));
                                }
                                Slot::Cancel => {
                                    if let Some((label, click)) = &cancel {
                                        let node =
                                            ui.add(Button::labeled(label.clone(), style, *click));
                                        if destructive {
                                            first = node;
                                        }
                                    }
                                }
                                Slot::Main => {
                                    let finish = if destructive {
                                        Finish::Negative
                                    } else {
                                        Finish::Primary
                                    };
                                    let button =
                                        Button::labeled(main_label.clone(), style, main_click);
                                    let node = ui.add(button.finish(finish));
                                    if !destructive {
                                        first = node;
                                    }
                                }
                            }
                        }
                        ui.initial_focus(first);
                    });
                });
            });
        })
    }
}

/// A place in a card's row of buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// An alert's third button.
    Other,
    /// The flexible space that pushes the rest to the trailing end.
    Space,
    /// Cancel.
    Cancel,
    /// The default, or the destructive button.
    Main,
}

/// The buttons' order along the row, from its leading end: the platform's,
/// here alone. macOS: the other button leads, the space between, then
/// Cancel, then the main button at the trailing end.
const fn order() -> [Slot; 4] {
    [Slot::Other, Slot::Space, Slot::Cancel, Slot::Main]
}

/// A sheet's confirm, from its button or Enter: it runs unless the sheet
/// was asked to close in this dispatch ([`Lease::modal_asked`]), so Escape
/// then Enter in one dispatch runs no confirm after the cancel. Its plain
/// [`Click::click`], with no node, is unguarded: nothing calls it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Unasked<C>(C);

impl<C: Click> Click for Unasked<C> {
    fn click(&self, lease: &mut Lease<'_>) {
        self.0.click(lease);
    }

    fn click_from(&self, lease: &mut Lease<'_>, node: NodeId, now: Instant) {
        if !lease.modal_asked(node, now) {
            self.0.click_from(lease, node, now);
        }
    }
}

/// A card button's action. An alert's button answers the alert it is in
/// (its button's node, or the root's for Enter): the first answer of an
/// opening closes that alert ([`Lease::answer_modal`]) and runs `click`, if
/// any, and the alert's root then fires `on_dismiss` with the reason; a
/// later one in the same dispatch (a second Enter or press before the alert
/// is gone, or any after Escape) does nothing. A sheet's Cancel only asks:
/// it fires `on_dismiss` with `dismissed`, as Escape does.
#[derive(Debug)]
pub(crate) struct Closing<C, S, M> {
    click: Option<C>,
    on_dismiss: Action<S, M, Dismissed>,
    dismissed: Dismissed,
    /// An alert's answer, not a sheet's ask.
    answers: bool,
}

impl<C, S, M> Closing<C, S, M> {
    /// An alert's button: `click` (if any) on the opening's first answer,
    /// which closes the alert for `reason`.
    const fn answer(
        click: Option<C>,
        on_dismiss: Action<S, M, Dismissed>,
        reason: Reason,
        generation: u32,
    ) -> Self {
        Self {
            click,
            on_dismiss,
            dismissed: Dismissed { reason, generation },
            answers: true,
        }
    }
}

impl<S, M> Closing<(), S, M> {
    /// A sheet's Cancel: `on_dismiss` with [`Reason::Cancel`], a request.
    const fn ask(on_dismiss: Action<S, M, Dismissed>, generation: u32) -> Self {
        Self {
            click: None,
            on_dismiss,
            dismissed: Dismissed {
                reason: Reason::Cancel,
                generation,
            },
            answers: false,
        }
    }
}

impl<C: Copy, S, M: Copy> Clone for Closing<C, S, M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Copy, S, M: Copy> Copy for Closing<C, S, M> {}

impl<C: PartialEq, S, M: PartialEq> PartialEq for Closing<C, S, M> {
    fn eq(&self, other: &Self) -> bool {
        self.click == other.click
            && self.on_dismiss == other.on_dismiss
            && self.dismissed == other.dismissed
            && self.answers == other.answers
    }
}

impl<C: Click, S: Send + 'static, M: Copy + PartialEq + Send + 'static> Click for Closing<C, S, M> {
    /// A sheet's ask; an alert's answer runs nothing here, as it needs the
    /// node it came from ([`Self::click_from`], which its button and the
    /// alert's root call).
    fn click(&self, lease: &mut Lease<'_>) {
        debug_assert!(
            !self.answers,
            "an alert's button answers from its node: call click_from"
        );
        if !self.answers {
            lease.fire(&self.on_dismiss, self.dismissed);
        }
    }

    /// An alert's answer from `node`: it answers the alert holding `node`
    /// (not the one in front), once an opening. A sheet's Cancel asks, and
    /// the sheet then takes no answer in this dispatch.
    fn click_from(&self, lease: &mut Lease<'_>, node: NodeId, now: Instant) {
        if !self.answers {
            let _ = lease.ask_modal(node, now);
            lease.fire(&self.on_dismiss, self.dismissed);
        } else if lease.answer_modal(node, self.dismissed.reason, now)
            && let Some(click) = &self.click
        {
            click.click_from(lease, node, now);
        }
    }
}
