//! [`MenuButton`]: a button that shows a label and opens a menu of actions
//! (design 1.4 §5.1, §5.3).

use kui_core::cells::Local;
use kui_core::layout::{EdgeInsets, SizedBox};
use kui_core::overlay::{Anchor, Dismiss};
use kui_core::phase::{Action, ActionCx, StateId};
use kui_text::StyleId;

use super::{MenuItems, MenuList, RowMask};
use crate::button::Button;
use crate::popup::{Popover, Popup, PopupState};
use crate::text::Text;
use crate::ui::Ui;
use crate::widget::{Component, OwnCx};

kui_core::state! {
    /// What a [`MenuButton`] keeps: whether its menu is open, and which
    /// opening it is. Owned by the button, so each button has its own.
    pub struct MenuButtonState {
        /// Its menu.
        pub menu: Local<PopupState>,
    }
}

/// A button showing a label that opens a menu of `items` below it, at its
/// start (above when there is no room below); a picked row's value goes to
/// one action.
///
/// - **Opening.** A click, or Space, Enter, Up or Down on the key's down.
///   The button keeps that key's repeats and its release, so the Space
///   that opens the menu does not also pick in it.
/// - **Picking** is the menu's ([`MenuList`]): the action gets the value,
///   then the menu closes with
///   [`Reason::Chosen`](kui_core::overlay::Reason::Chosen), in one event,
///   once. Letters typed while it is open jump to a row (design 1.4 §5.5).
/// - **Nothing to pick:** with no items, or none that `enabled` lets be
///   picked, the button draws disabled and does not open; disabled while
///   its menu is open, the menu closes with no pick at the next dispatch.
/// - **Closing:** a press outside, Escape, the focus leaving, the app going
///   to the background and a resize close it with no pick; Tab closes it
///   and steps on from the button.
/// - **Width:** its label's, or [`Self::width`]'s; the menu is at least as
///   wide as a button of a fixed width.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, ActionCx, Config, Phases, StateId};
/// use kui_text::StyleId;
/// use kui_widgets::menu::{MenuButton, MenuItem, MenuItems};
///
/// #[derive(Debug, Clone, Copy, PartialEq)]
/// enum Add {
///     Row,
///     Column,
/// }
///
/// kui_core::state! {
///     struct Sheet {
///         rows: Local<u32>,
///     }
/// }
///
/// fn add(cx: &mut ActionCx<'_>, st: StateId<Sheet>, (): (), what: Add) {
///     if what == Add::Row {
///         cx.update(st, |sheet, marks| sheet.rows.edit(marks, |rows| *rows += 1));
///     }
/// }
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let st = phases.lease().insert_state(|cx| Sheet { rows: cx.local(0) });
/// let adds = MenuItems::new([
///     MenuItem::new("Row", Add::Row),
///     MenuItem::new("Column", Add::Column),
/// ]);
/// // Columns cannot be added now: that row is drawn dimmed.
/// let button = MenuButton::new("Add", &adds, StyleId::at(0), Action::new(st, (), add))
///     .enabled(adds.mask(|what| *what == Add::Row));
/// # let _ = button;
/// ```
pub struct MenuButton<S, M, T> {
    label: Text,
    items: MenuItems<T>,
    style: StyleId,
    pick: Action<S, M, T>,
    enabled: RowMask,
    checked: RowMask,
    width: Option<f32>,
}

impl<S, M: PartialEq, T: PartialEq> PartialEq for MenuButton<S, M, T> {
    fn eq(&self, other: &Self) -> bool {
        self.label == other.label
            && self.items == other.items
            && self.style == other.style
            && self.pick == other.pick
            && self.enabled == other.enabled
            && self.checked == other.checked
            && self.width.map(f32::to_bits) == other.width.map(f32::to_bits)
    }
}

impl<S, M, T> MenuButton<S, M, T>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    /// A button showing `label` in `style`, opening `items` in the same
    /// style; a picked row's value goes to `pick`.
    #[must_use]
    pub fn new(
        label: impl Into<Text>,
        items: &MenuItems<T>,
        style: StyleId,
        pick: Action<S, M, T>,
    ) -> Self {
        Self {
            label: label.into(),
            items: items.clone(),
            style,
            pick,
            enabled: RowMask::ALL,
            checked: RowMask::NONE,
            width: None,
        }
    }

    /// Only the rows on in `enabled` can be picked; with none, the button
    /// draws disabled and does not open, and an open menu closes with no
    /// pick.
    #[must_use]
    pub const fn enabled(mut self, enabled: RowMask) -> Self {
        self.enabled = enabled;
        self
    }

    /// The rows on in `checked` carry a check.
    #[must_use]
    pub const fn checked(mut self, checked: RowMask) -> Self {
        self.checked = checked;
        self
    }

    /// `width` points wide, in place of its label's width; its menu is at
    /// least as wide.
    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
}

impl<S, M, T> Component for MenuButton<S, M, T>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    const OWNS: bool = true;

    fn own(&self, cx: &mut OwnCx<'_>) {
        cx.state(|s| MenuButtonState {
            menu: s.local(PopupState::new()),
        });
    }

    fn view(&self, ui: &mut Ui<'_>) {
        let st = ui.own::<MenuButtonState>();
        let menu = *ui.read(&ui.state(st).menu);
        let can_open = self.items.can_pick(self.enabled);
        let button = Button::labeled(self.label.clone(), self.style, Action::new(st, (), open))
            .enabled(can_open)
            .opens_menu();
        let anchor = match self.width {
            Some(width) => {
                let mut anchor = None;
                ui.sized(SizedBox::width(width)).show(|ui| {
                    anchor = ui.add(button);
                });
                anchor
            }
            None => ui.add(button),
        };
        let Some(anchor) = anchor else {
            return;
        };
        // With nothing left to pick, the list closes its menu with no pick
        // at the next dispatch (`MenuList::shuts_with_nothing_to_pick`):
        // the menu stays declared, so its state is closed by the dismissal,
        // and enabling the button again opens nothing.
        let closed = PopupState::closer(MenuButtonState::menu(st));
        let popup = Popup::menu(Anchor::node(anchor), closed).dismiss_also(Dismiss::RESIZE);
        let list = MenuList::new(&self.items, self.style, self.pick)
            .enabled(self.enabled)
            .checked(self.checked)
            .least_width(self.width.unwrap_or(0.0))
            .shuts_with_nothing_to_pick();
        ui.popup(&menu, popup).show(|ui| {
            ui.popover(Popover::new().padding(EdgeInsets::ZERO))
                .show(|ui| {
                    ui.add(list);
                });
        });
    }
}

/// The button's action: open its menu.
fn open(cx: &mut ActionCx<'_>, st: StateId<MenuButtonState>, (): (), (): ()) {
    cx.update(st, |state, marks| state.menu.edit(marks, PopupState::open));
}
