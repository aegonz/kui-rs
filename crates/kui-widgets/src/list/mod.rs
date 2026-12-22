//! A virtual list of fixed-pitch rows, at any count: [`Ui::list`].
//!
//! ```text
//! List          ScrollFrame over the ListState (the wheel); the bar (the thumb)
//! └─ ListPort   the scroll port over the ListState: Props writes 1 row
//!    └─ body    Build: constraints, first, count, pins; size min(count - base, 12,288) x pitch
//!       └─ row x W   one component per realized row, keyed by its key; tight
//! ```
//!
//! The body realizes the window: the visible rows and [`OVERSCAN`] rows
//! (or more, for the scroll layer's ring) on each side, from the window's
//! first row, which the writers move by [`STEP`] rows before the frame's
//! Build. A scroll inside a step writes only the position, so it runs no
//! Build, Measure, Place or Paint; the port and the bar write their rows.
//! A step names `STEP` new rows and drops `STEP`; kept rows are
//! components with equal props, so their subtrees are skipped.
//!
//! The body reads the viewport from the constraints it was last measured
//! under: the port gives it the viewport as its min
//! ([`crate::ScrollModel::VIEWPORT_MIN`]), so a resize realizes the rows it
//! brings into view in the same frame (F-132's layout round), and the first
//! frame's second round names the first rows. The rows are placed from a
//! base row that moves with hysteresis, so their offsets stay small at any
//! count, and the body covers what it places, so hit tests reach every row.
//!
//! Rows are keyed by identity ([`ListRowsNode::keys`]; the position by
//! default), so a row's owned state follows it and is dropped when it
//! leaves the window. The rows that leave go before the window is named,
//! so a step in either direction moves no kept row.
//!
//! Two kinds of rows stay realized out of the window, at their position,
//! clipped by the port: a pinned one ([`ListState::pin`]), and the row the
//! key focus is in, so a focused field keeps its focus and its caret
//! through a scroll away and back. A row whose own pop-up holds the focus
//! counts ([`BuildCx::focused_child`]). The focused row is let go when the
//! focus leaves it. Rows are named in the order of their positions, the
//! kept ones too, so Tab goes on from a kept row to the rows on its side of
//! the window. When the rows move and the focused row's new place is out of
//! the window, the row is dropped unless its key is pinned there: the list
//! asks for a position's key, never for a key's position.
//!
//! A list needs a bounded height: under an unbounded one (an auto track)
//! it realizes only its overscan rows, and a debug build says so once.

// The timing check's `list/` frames (kui-render-bench). Not API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod ab;
mod state;
#[cfg(test)]
mod tests;

pub use state::{
    Align, BODY_ROWS, ListPos, ListState, MIN_PITCH, OVERSCAN, PINS, STEP, Window, snap_pitch,
};

use std::marker::PhantomData;

use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeId, NodeKind};
use kui_core::phase::{Body, BuildCx, MeasureCx, PlaceCx, Rd, StateId, lane};

use crate::look::WidgetProps;
use crate::scroll::{Scroll, ScrollAt};
use crate::{Component, Elevation, Node, Ui, Widget};

use state::{sizing, window};

/// A row's view: it names row `position`'s nodes, with the list's `arg`.
pub type RowView<T> = fn(&mut Ui<'_>, u32, T);

/// A row's key from its position and the list's `arg`: rows are named by
/// it, so it must differ between rows.
pub type RowKey<T> = fn(u32, T) -> u64;

/// What a list's state is addressed by: a [`StateId<ListState>`], or a
/// [`kui_core::phase::Lens`] into an app state.
pub trait ListAt: ScrollAt<Model = ListState> {}

impl<A: ScrollAt<Model = ListState>> ListAt for A {}

/// A virtual list named with [`Ui::list`]: its state, and the scroll
/// container's chassis and scrollbar.
///
/// Made with [`Self::of`]: more fields will come.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct List<A: ListAt = StateId<ListState>> {
    /// The list's state: count, pitch, position, window.
    pub state: A,
    /// An elevation chassis drawn behind the rows.
    pub chassis: Option<Elevation>,
    /// Whether to show the scrollbar (`false` by default).
    pub scrollbar: bool,
    /// Whether the keys scroll it (`true` by default): see
    /// [`Scroll::scroll_keys`].
    pub scroll_keys: bool,
    /// Whether it takes the key focus itself (`false` by default): see
    /// [`Scroll::focusable`].
    pub focusable: bool,
    /// Whether it is the window's main scroll (`false` by default): see
    /// [`Self::main`].
    pub main: bool,
}

impl<A: ListAt> List<A> {
    /// A list over `state`, with no chassis and no scrollbar.
    #[must_use]
    pub const fn of(state: A) -> Self {
        Self {
            state,
            chassis: None,
            scrollbar: false,
            scroll_keys: true,
            focusable: false,
            main: false,
        }
    }

    /// Draw `elevation`'s chassis behind the rows.
    #[must_use]
    pub const fn chassis(mut self, elevation: Elevation) -> Self {
        self.chassis = Some(elevation);
        self
    }

    /// Show the scrollbar, or not.
    #[must_use]
    pub const fn scrollbar(mut self, show: bool) -> Self {
        self.scrollbar = show;
        self
    }

    /// Whether the keys nothing in a row took scroll the list, by whole
    /// rows ([`Scroll::scroll_keys`]). Off for rows with keys of their own,
    /// such as a cursor the arrows move.
    #[must_use]
    pub const fn scroll_keys(mut self, on: bool) -> Self {
        self.scroll_keys = on;
        self
    }

    /// Whether the list takes the key focus itself ([`Scroll::focusable`]).
    #[must_use]
    pub const fn focusable(mut self, on: bool) -> Self {
        self.focusable = on;
        self
    }

    /// Make it the window's main scroll ([`Scroll::main`]): while nothing
    /// has the key focus, the keys that scroll it ([`Self::scroll_keys`])
    /// move it by whole rows, as macOS sends keys to a window's main scroll
    /// view. Each build names the list the window's newest key home; the
    /// last main list or scroll built hears, and when it unmounts, sleeps,
    /// is hidden or goes under a sheet, the one built before it hears again.
    #[must_use]
    pub const fn main(mut self) -> Self {
        self.main = true;
        self
    }
}

impl<'k> Ui<'k> {
    /// A virtual [`List`], given its rows with [`ListNode::row`] and
    /// mounted with [`ListRowsNode::show`].
    #[inline]
    pub fn list<A: ListAt>(&mut self, list: List<A>) -> ListNode<'_, 'k, A> {
        let node = self
            .scroll(list.state)
            .scrollbar(list.scrollbar)
            .scroll_keys(list.scroll_keys)
            .focusable(list.focusable);
        let node = match list.chassis {
            Some(elevation) => node.chassis(elevation),
            None => node,
        };
        let node = if list.main { node.main() } else { node };
        ListNode {
            node,
            state: list.state,
        }
    }
}

/// A list being configured: [`Self::row`] gives its rows.
#[must_use = "it names no node until `.row(..).show()`"]
pub struct ListNode<'u, 'k, A: ListAt> {
    node: Node<'u, 'k, Scroll<A>>,
    state: A,
}

impl<'u, 'k, A: ListAt> ListNode<'u, 'k, A> {
    /// Name each realized row with `view(ui, position, arg)`.
    pub fn row<T: Copy + PartialEq + Send + 'static>(
        self,
        view: RowView<T>,
        arg: T,
    ) -> ListRowsNode<'u, 'k, A, T> {
        ListRowsNode {
            node: self.node,
            state: self.state,
            view,
            arg,
            keys: None,
        }
    }
}

/// A list with its rows, mounted with [`Self::show`].
#[must_use = "it names no node until `.show()`"]
pub struct ListRowsNode<'u, 'k, A: ListAt, T> {
    node: Node<'u, 'k, Scroll<A>>,
    state: A,
    view: RowView<T>,
    arg: T,
    keys: Option<RowKey<T>>,
}

impl<A: ListAt, T: Copy + PartialEq + Send + 'static> ListRowsNode<'_, '_, A, T> {
    /// Key each row by `keys(position, arg)` instead of its position, so a
    /// row's state follows it when rows move.
    pub const fn keys(mut self, keys: RowKey<T>) -> Self {
        self.keys = Some(keys);
        self
    }

    /// Key the list among its siblings.
    pub const fn key(mut self, key: u64) -> Self {
        self.node = self.node.key(key);
        self
    }

    /// Take a flex share `weight` in a row or column.
    pub const fn flex(mut self, weight: u16) -> Self {
        self.node = self.node.flex(weight);
        self
    }

    /// Take a loose flex share `weight` in a row or column.
    pub const fn loose(mut self, weight: u16) -> Self {
        self.node = self.node.loose(weight);
        self
    }

    /// Name the list at this call site.
    #[track_caller]
    pub fn show(self) -> Option<NodeId> {
        let rows = Rows {
            state: self.state,
            view: self.view,
            arg: self.arg,
            keys: self.keys,
        };
        self.node.show(move |ui| {
            let _ = ui.add(rows);
        })
    }
}

/// The body's props: the list's state and its rows' view, arg and keys.
pub(crate) struct Rows<A, T> {
    state: A,
    view: RowView<T>,
    arg: T,
    keys: Option<RowKey<T>>,
}

impl<A: PartialEq, T: PartialEq> PartialEq for Rows<A, T> {
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state
            && std::ptr::fn_addr_eq(self.view, other.view)
            && self.arg == other.arg
            && match (self.keys, other.keys) {
                (Some(a), Some(b)) => std::ptr::fn_addr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

impl<A: ListAt, T: Copy + PartialEq + Send + 'static> Widget for Rows<A, T> {
    type Body = ListBody<A, T>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(0))
    }

    fn make() -> ListBody<A, T> {
        ListBody {
            named: Vec::new(),
            last: Vec::new(),
            viewport: None,
            rows: PhantomData,
        }
    }
}

/// One realized row: a component, so equal props skip its subtree.
struct Row<T> {
    position: u32,
    arg: T,
    view: RowView<T>,
}

impl<T: PartialEq> PartialEq for Row<T> {
    fn eq(&self, other: &Self) -> bool {
        self.position == other.position
            && self.arg == other.arg
            && std::ptr::fn_addr_eq(self.view, other.view)
    }
}

impl<T: Copy + PartialEq + Send + 'static> Component for Row<T> {
    fn view(&self, ui: &mut Ui<'_>) {
        (self.view)(ui, self.position, self.arg);
    }
}

/// Name row `position` under `key`: one call site for every row, so a row
/// kept out of the window keeps its node.
fn name_row<T: Copy + PartialEq + Send + 'static>(
    ui: &mut Ui<'_>,
    key: u64,
    position: u32,
    arg: T,
    view: RowView<T>,
) -> Named {
    let node = ui.keyed(key, |ui| {
        ui.add(Row {
            position,
            arg,
            view,
        })
    });
    Named {
        key,
        position,
        node,
    }
}

/// A row a Build named: its key, its position and its node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Named {
    pub(crate) key: u64,
    pub(crate) position: u32,
    node: Option<NodeId>,
}

/// A kept row's key and position.
type KeptRow = (u64, u32);

/// The rows a Build keeps out of the window, in the order of their
/// positions: the pinned ones and the focused one.
#[derive(Default)]
struct Kept {
    rows: [KeptRow; PINS + 1],
    len: usize,
}

impl Kept {
    fn rows(&self) -> &[KeptRow] {
        &self.rows[..self.len]
    }

    /// Whether `position` is kept.
    fn holds(&self, position: u32) -> bool {
        self.rows().iter().any(|row| row.1 == position)
    }

    /// Keep `key` at `position`, once.
    fn insert(&mut self, key: u64, position: u32) {
        if self.holds(position) {
            return;
        }
        debug_assert!(self.len < self.rows.len(), "the pins and the focused row");
        let at = self.rows().partition_point(|row| row.1 < position);
        self.rows.copy_within(at..self.len, at + 1);
        self.rows[at] = (key, position);
        self.len += 1;
    }

    /// The rows before a window that starts at `start`, and the ones past
    /// it: no kept row is in the window.
    fn split(&self, start: u32) -> (&[KeptRow], &[KeptRow]) {
        let at = self.rows().partition_point(|row| row.1 < start);
        self.rows().split_at(at)
    }
}

/// The list's body: names the window's rows (and the kept ones), sizes
/// itself over the rows past the base, and places each at its position.
pub struct ListBody<A, T> {
    /// Each row the last Build named, in order.
    named: Vec<Named>,
    /// The Build before's rows: the ones that leave go first.
    last: Vec<Named>,
    /// The viewport height of the last Build that had constraints: a Build
    /// while the body is unmeasured (a hidden page) keeps its rows.
    viewport: Option<f32>,
    rows: PhantomData<fn() -> (A, T)>,
}

impl<A: ListAt, T: Copy + PartialEq + Send + 'static> Body for ListBody<A, T> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let props = rd.widget::<Rows<A, T>>();
        let rows = &props.widget;
        let list = rows.state.get(rd.state(rows.state.state()));
        let first = *rd.local(&list.first);
        let count = *rd.local(&list.rows);
        let pitch = *rd.local(&list.pitch);
        let pins = *rd.local(&list.pins);
        let w = *rd.local(&list.shape);
        std::mem::swap(&mut self.named, &mut self.last);
        self.named.clear();
        // The viewport from the constraints last committed. None yet (the
        // first frame's first round): no rows, and the round after the
        // port's Measure names them. Unmeasured since (a hidden page): the
        // last viewport, so the rows and their states stay.
        if let Some(c) = cx.constraints() {
            self.viewport = Some(c.min.height);
        }
        let realized = self.viewport.map_or(0..0, |vh| {
            let (v, o) = sizing(w, vh, pitch);
            window(first, count, v, o)
        });
        // The row the key focus is in, by its node: tracked, so a focus
        // that leaves it runs this Build, which lets it go.
        let focused = cx.focused_child();
        let (view, arg, keys) = (rows.view, rows.arg, rows.keys);
        let key_at = |position: u32| keys.map_or(u64::from(position), |keys| keys(position, arg));
        // The rows kept out of the window, in the order of their positions:
        // the pinned ones and the focused one, each while its position is
        // out of the window, in the rows, and still holds its key.
        let mut kept = Kept::default();
        let held = |key: u64, position: u32| {
            !realized.contains(&position) && position < count && key_at(position) == key
        };
        for (key, position) in pins.rows() {
            if held(key, position) {
                kept.insert(key, position);
            }
        }
        if focused.is_some()
            && let Some(n) = self.last.iter().find(|n| n.node == focused)
            && held(n.key, n.position)
        {
            kept.insert(n.key, n.position);
        }
        // The rows that leave go first, so the rows that stay meet the
        // reconcile in order: no step moves a row, and a forward one with
        // no row kept past the window looks no key up. A row leaves when
        // its position is out of the window and still holds its key (so
        // the key is nowhere else: keys differ between rows), and it is
        // not kept. A row past the count, or one whose key moved, is left
        // to the reconcile.
        for n in &self.last {
            if let Some(node) = n.node
                && held(n.key, n.position)
                && !kept.holds(n.position)
            {
                let _ = cx.unmount(node, |_| {});
            }
        }
        // Room for the kept rows too, so the first one grows nothing later.
        self.named.reserve(realized.len() + PINS + 1);
        let mut ui = Ui::new(cx.kids(), rd, props.look);
        let (before, after) = kept.split(realized.start);
        let window = realized.map(|position| (key_at(position), position));
        for (key, position) in before
            .iter()
            .copied()
            .chain(window)
            .chain(after.iter().copied())
        {
            self.named.push(name_row(&mut ui, key, position, arg, view));
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let rows = &rd.widget::<Rows<A, T>>().widget;
        let list = rows.state.get(rd.state(rows.state.state()));
        let count = *rd.local(&list.rows);
        let base = *rd.local(&list.base);
        let pitch = snap_pitch(*rd.local(&list.pitch), cx.scale());
        let gap = *rd.local(&list.gap);
        let c = cx.constraints();
        let height = (pitch - gap).max(0.0);
        let bounded = c.max.width.is_finite();
        let row = if bounded {
            Constraints::tight(Size::new(c.max.width, height))
        } else {
            Constraints {
                min: Size::new(0.0, height),
                max: Size::new(f32::INFINITY, height),
            }
        };
        let mut widest = 0.0_f32;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            widest = widest.max(cx.measure(child, row).width);
        }
        let rows_past_base = count.saturating_sub(base).min(BODY_ROWS);
        Size::new(
            if bounded { c.max.width } else { widest },
            rows_past_base as f32 * pitch,
        )
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let rows = &rd.widget::<Rows<A, T>>().widget;
        let list = rows.state.get(rd.state(rows.state.state()));
        let base = f64::from(*rd.local(&list.base));
        let pitch = f64::from(snap_pitch(*rd.local(&list.pitch), cx.scale()));
        let mut named = self.named.iter();
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let Some(n) = named.next() else {
                break;
            };
            let y = (f64::from(n.position) - base) * pitch;
            cx.place(child, 0.0, y as f32);
        }
    }
}
