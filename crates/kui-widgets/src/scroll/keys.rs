//! The keys that scroll, and how far one step goes.
//!
//! A key the controls inside a [`super::Scroll`] left bubbles to its frame,
//! which reads it with [`scroll_key`] and moves with [`scroll_step`]. With
//! no focus, only a main scroll ([`super::Scroll::main`]) hears one; an app
//! that maps a key itself calls the same two.

use kui_core::input::{Key, Modifiers, NamedKey};
use kui_core::layout::Axis;
use kui_core::phase::Lease;

use super::{ScrollAt, ScrollAxes, ScrollExtent, ScrollModel};

/// A line, and what a page keeps in view of the page before, in points.
const LINE: f32 = 40.0;

/// How far one step of a scroll goes along an axis, in points
/// ([`ScrollModel::steps`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollSteps {
    /// An arrow key's move.
    pub line: f32,
    /// A page: Page Down's move, and a press's on the scrollbar's track.
    pub page: f32,
}

impl ScrollSteps {
    /// The steps of a viewport `length` points long: a page keeps the last
    /// 40 points of the page before in view (an eighth of a short
    /// viewport), and a line is 40 points, or a page if that is less.
    #[must_use]
    pub fn of(length: f32) -> Self {
        let length = super::sanitize_offset(length);
        let page = length - LINE.min(length / 8.0);
        Self {
            line: LINE.min(page),
            page,
        }
    }
}

/// How far a key scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScrollStep {
    /// One line ([`ScrollSteps::line`]).
    Line,
    /// One page ([`ScrollSteps::page`]).
    Page,
    /// To the end.
    End,
}

/// The move a key asks a scroll for ([`scroll_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScrollKey {
    /// The axis it moves ([`Axis::Column`] is y).
    pub axis: Axis,
    /// Toward the end, or toward the start.
    pub forward: bool,
    /// How far.
    pub step: ScrollStep,
}

/// The move `key` asks for with `modifiers` held, as macOS scrolls.
///
/// An arrow moves a line its way, with Option a page, with Command to the
/// end. Page Up and Page Down, or Shift-Space and Space, move a page up or
/// down, and Home and End to the top and the end: these never move across.
/// `None` for any other key or set of modifiers.
#[must_use]
pub fn scroll_key(key: Key, modifiers: Modifiers) -> Option<ScrollKey> {
    let Key::Named(named) = key else {
        return None;
    };
    let (axis, forward) = match named {
        NamedKey::ArrowUp => (Axis::Column, false),
        NamedKey::ArrowDown => (Axis::Column, true),
        NamedKey::ArrowLeft => (Axis::Row, false),
        NamedKey::ArrowRight => (Axis::Row, true),
        _ => return page_key(named, modifiers),
    };
    let step = if modifiers.is_empty() {
        ScrollStep::Line
    } else if modifiers == Modifiers::ALT {
        ScrollStep::Page
    } else if modifiers == Modifiers::SUPER {
        ScrollStep::End
    } else {
        return None;
    };
    Some(ScrollKey {
        axis,
        forward,
        step,
    })
}

/// [`scroll_key`] for the keys that move down the page only.
fn page_key(named: NamedKey, modifiers: Modifiers) -> Option<ScrollKey> {
    let (forward, step) = match named {
        NamedKey::Space if modifiers == Modifiers::SHIFT => (false, ScrollStep::Page),
        _ if !modifiers.is_empty() => return None,
        NamedKey::PageUp => (false, ScrollStep::Page),
        NamedKey::PageDown | NamedKey::Space => (true, ScrollStep::Page),
        NamedKey::Home => (false, ScrollStep::End),
        NamedKey::End => (true, ScrollStep::End),
        _ => return None,
    };
    Some(ScrollKey {
        axis: Axis::Column,
        forward,
        step,
    })
}

/// Make `to`'s move on the scroll at `state`, which scrolls along `axes`.
///
/// Returns whether it moved: `false` at the end, on an axis that does not
/// scroll, and with nothing to scroll. The move goes through
/// [`ScrollAt::scroll_by`], as the wheel's does.
pub fn scroll_step<A: ScrollAt>(
    lease: &mut Lease<'_>,
    state: A,
    axes: ScrollAxes,
    to: ScrollKey,
) -> bool {
    let scrolls = match to.axis {
        Axis::Row => axes.scrolls_x(),
        Axis::Column => axes.scrolls_y(),
    };
    let Some(root) = lease.state(state.state()).filter(|_| scrolls) else {
        return false;
    };
    let length = match to.step {
        ScrollStep::Line => state.steps(root, lease, to.axis).line,
        ScrollStep::Page => state.steps(root, lease, to.axis).page,
        // Past either end from anywhere, and still far from `f32`'s: a model
        // adds it to its offset.
        ScrollStep::End => {
            let ScrollExtent { content, viewport } = state.get(root).bar_extent(lease);
            2.0 * match to.axis {
                Axis::Row => content.width.max(viewport.width),
                Axis::Column => content.height.max(viewport.height),
            }
        }
    };
    // A hidden scroll has no extent, so its steps are zero: a move of zero
    // would clamp its stored place to the start.
    if length.is_nan() || length <= 0.0 {
        return false;
    }
    let by = if to.forward { length } else { -length };
    let by = match to.axis {
        Axis::Row => [by, 0.0],
        Axis::Column => [0.0, by],
    };
    let moved = lease.update(state.state(), |root, marks| {
        state.scroll_by(root, marks, axes, by)
    });
    moved.is_some_and(|moved| moved != [0.0, 0.0])
}
