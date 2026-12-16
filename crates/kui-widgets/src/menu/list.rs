//! [`MenuList`]: a menu's rows in a pop-up's content, and the state an
//! opening owns ([`MenuState`]).

use std::sync::Arc;

use kui_core::cells::Local;
use kui_core::phase::{Action, MeasureCx};
use kui_text::StyleId;

use super::highlight::Highlight;
use super::items::MenuRows;
use super::layout::Layout;
use super::rows::Rows;
use super::{CHECK_COLUMN, INSET, MenuItems, RowMask, TRAIL};
use crate::scroll::{ScrollAxes, ScrollState, Shown};
use crate::ui::Ui;
use crate::widget::{Component, OwnCx};

/// Who decides which row is highlighted (design 1.4 §5.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InCharge {
    /// Nobody: no row is highlighted.
    Nobody,
    /// The pointer, at this height in the scroll's port (in points from
    /// the port's top edge): the row the port draws there, none outside
    /// the port.
    Pointer(f32),
    /// The keys, on this row.
    Keys(usize),
}

kui_core::state! {
    /// What one opening of a [`MenuList`] keeps: who is in charge of the
    /// highlight, and the scroll. Owned by the list's node and made when
    /// it mounts, so each opening starts afresh (from pooled boxes: a
    /// second opening allocates nothing).
    pub struct MenuState {
        /// Who is in charge of the highlight. Read by the highlight's
        /// Props alone.
        pub in_charge: Local<InCharge>,
        /// The list's scroll.
        pub scroll: ScrollState,
    }
}

/// A menu's rows shown in a menu pop-up's content: highlighted by the
/// pointer or the arrow keys, picked by a click, Enter or Space.
///
/// A pick hands the row's value to `pick`, then closes the menu with
/// [`Reason::Chosen`](kui_core::overlay::Reason::Chosen), in one event,
/// once: the pop-up's dismissal hands the keys back and cancels the rows'
/// press before the batch's next input (a list outside a pop-up closes
/// nothing, so a second Enter picks again). Enter picks the highlighted
/// row where the port shows it; a release picks only after a press on the
/// rows. A menu-bar command, or a chord with Command or Control, closes the
/// menu with `Reason::Key` and goes on to the window's hotkeys; a modifier
/// already held when the menu took the keys (a Control-click's Control) is
/// no part of a chord until it is pressed again. Tab and Escape are the
/// pop-up's.
///
/// A change to the enabled or checked rows while the menu is open builds
/// the list again and runs the rows' and the highlight's lanes that read
/// its props, not only a Paint and a Props: the masks are props, not cells
/// (the menu tests pin the count).
///
/// The list is as wide as its widest label plus the check column and the
/// insets, at least [`Self::least_width`], at most the room. It sets
/// `TEXT_ENTRY` while it has the focus, so a single-letter app shortcut
/// does not fire under an open menu.
pub struct MenuList<S, M, T> {
    items: MenuItems<T>,
    style: StyleId,
    pick: Action<S, M, T>,
    enabled: RowMask,
    checked: RowMask,
    least_width: f32,
    scrolled: f32,
    keys_on: Option<usize>,
}

impl<S, M: PartialEq, T: PartialEq> PartialEq for MenuList<S, M, T> {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
            && self.style == other.style
            && self.pick == other.pick
            && self.enabled == other.enabled
            && self.checked == other.checked
            && self.least_width.to_bits() == other.least_width.to_bits()
            && self.scrolled.to_bits() == other.scrolled.to_bits()
            && self.keys_on == other.keys_on
    }
}

impl<S, M, T> MenuList<S, M, T>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    /// `items`' rows in `style`, each picked row's value handed to `pick`.
    #[must_use]
    pub fn new(items: &MenuItems<T>, style: StyleId, pick: Action<S, M, T>) -> Self {
        Self {
            items: items.clone(),
            style,
            pick,
            enabled: RowMask::ALL,
            checked: RowMask::NONE,
            least_width: 0.0,
            scrolled: 0.0,
            keys_on: None,
        }
    }

    /// Only the rows on in `enabled` can be picked; the others are drawn
    /// dimmed and the keys pass them.
    #[must_use]
    pub const fn enabled(mut self, enabled: RowMask) -> Self {
        self.enabled = enabled;
        self
    }

    /// The rows on in `checked` carry a check in the check column.
    #[must_use]
    pub const fn checked(mut self, checked: RowMask) -> Self {
        self.checked = checked;
        self
    }

    /// At least `width` points wide: a pop-up button's own width.
    #[must_use]
    pub const fn least_width(mut self, width: f32) -> Self {
        self.least_width = width;
        self
    }

    /// Opened scrolled `y` points down.
    #[must_use]
    pub const fn scrolled(mut self, y: f32) -> Self {
        self.scrolled = y;
        self
    }

    /// Opened with the keys in charge on `row`: a menu opened by a key,
    /// on its current row.
    #[must_use]
    pub const fn keys_on(mut self, row: usize) -> Self {
        self.keys_on = Some(row);
        self
    }
}

impl<S, M, T> Component for MenuList<S, M, T>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    const OWNS: bool = true;

    fn own(&self, cx: &mut OwnCx<'_>) {
        let in_charge = self.keys_on.map_or(InCharge::Nobody, InCharge::Keys);
        let scrolled = self.scrolled;
        cx.state(|s| MenuState {
            in_charge: s.local(in_charge),
            scroll: ScrollState::at(s, 0.0, scrolled),
        });
    }

    fn view(&self, ui: &mut Ui<'_>) {
        let st = ui.own::<MenuState>();
        let size = Sizing {
            style: self.style,
            least_width: self.least_width,
        };
        ui.scroll(MenuState::scroll(st))
            .scrollbar(true)
            .scroll_keys(false)
            .show(|ui| {
                ui.add(Highlight {
                    st,
                    rows: RowsRef(Arc::clone(&self.items.rows)),
                    size,
                    enabled: self.enabled,
                });
                ui.add(Rows {
                    st,
                    items: self.items.clone(),
                    pick: self.pick,
                    size,
                    enabled: self.enabled,
                    checked: self.checked,
                });
            });
    }
}

/// A list's rows as the highlight holds them: equal when shared, or else
/// when their content is equal (as [`MenuItems`] compares).
#[derive(Debug)]
pub(crate) struct RowsRef(pub(crate) Arc<MenuRows>);

impl PartialEq for RowsRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

/// What a list's width is made from, beside its rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sizing {
    pub(crate) style: StyleId,
    pub(crate) least_width: f32,
}

impl Sizing {
    /// The list's width: the widest label, the check column, the trail and
    /// both insets; at least the least width; within the constraints. The
    /// labels are measured as the rows draw them, at their whole width,
    /// once per list, window, style and scale; a label wider than the room
    /// is cut by the panel's clip, not shortened with an ellipsis.
    pub(crate) fn width(self, rows: &MenuRows, cx: &mut MeasureCx<'_>) -> f32 {
        let style = self.style;
        let (styles, scale) = (cx.styles_id(), cx.scale());
        let widest = rows.widest(styles, style, scale, |label| {
            cx.text_within(label, style, f32::INFINITY).size.width
        });
        let c = cx.constraints();
        let least = if self.least_width.is_finite() {
            self.least_width
        } else {
            0.0
        };
        (INSET + CHECK_COLUMN + widest + TRAIL + INSET)
            .max(least)
            .max(c.min.width)
            .min(c.max.width)
    }
}

/// The scroll's port as it is drawn: its offset (snapped as the port snaps
/// it) and its height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PortView {
    pub(crate) offset: f32,
    pub(crate) height: f32,
}

impl PortView {
    /// From what the scroll shows, read in a phase.
    pub(crate) fn of(shown: Shown) -> Self {
        Self {
            offset: drawn(shown.offset[1], shown.scale),
            height: shown.viewport.height,
        }
    }

    /// From the scroll as a writer holds it.
    pub(crate) fn current(scroll: &mut ScrollState) -> Self {
        let y = scroll.shown_y(ScrollAxes::Vertical);
        let scale = scroll.placed_scale();
        Self {
            offset: drawn(y, scale),
            height: scroll.viewport_h(),
        }
    }
}

/// The offset `y` as the port draws it: its translation snapped to whole
/// device pixels at `scale`, as `scroll/port.rs`'s `snap_scroll` does.
fn drawn(y: f32, scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        let snapped = (-y * scale).round() / scale;
        if snapped.is_finite() {
            return if snapped == 0.0 { 0.0 } else { -snapped };
        }
    }
    y
}

/// The highlighted row: the keys' row, or the row the port draws under
/// the pointer (none outside the port); none when that row cannot be
/// picked. The highlight's Props, Enter and a release all call it.
pub(crate) fn highlighted(
    in_charge: InCharge,
    port: PortView,
    layout: &Layout,
    enabled: RowMask,
) -> Option<usize> {
    let row = match in_charge {
        InCharge::Nobody => None,
        InCharge::Keys(row) => Some(row),
        InCharge::Pointer(y) if y >= 0.0 && y < port.height => layout.row_at(y + port.offset),
        InCharge::Pointer(_) => None,
    };
    row.filter(|&row| layout.selectable(row, enabled))
}
