//! A focus scope: controls in a row or a column that are one Tab stop
//! together, the arrow keys moving among them.

use kui_core::input::{Event, Handled, Key, NamedKey, ScopeStep};
use kui_core::layout::{Axis, Flex, Size};
use kui_core::node::{MountSpec, NodeFlags};
use kui_core::phase::{Body, EventCx, MeasureCx, PlaceCx, Rd, lane};

use crate::kinds;

/// A [`Flex`] row or column whose controls are one Tab stop
/// ([`crate::Ui::focus_scope`]): a toolbar, a group of buttons, a list of
/// choices each its own control.
///
/// Tab gives the focus to the control that had it last, else to the first;
/// Tab again leaves them all. The arrow keys along its axis move to the next
/// and the previous one, Home and End to the first and the last. A control
/// hears its keys first, so one that uses the arrows itself (a segmented
/// control) keeps them. At an end the arrow stops there, and the page
/// behind does not scroll; in a scope inside another, it goes on to the
/// outer one, whose member the inner scope is.
///
/// ```
/// use kui_widgets::{Button, FocusScope, Ui};
///
/// fn toolbar(ui: &mut Ui<'_>) {
///     ui.focus_scope(FocusScope::row().gap(4.0)).show(|ui| {
///         ui.add(Button::new(()));
///         ui.add(Button::new(()));
///     });
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FocusScope {
    /// How its children are laid out, and the axis of its arrow keys.
    pub flex: Flex,
    /// Whether an arrow at one end goes on at the other.
    pub wrap: bool,
}

impl FocusScope {
    /// A row: the left and right arrows.
    #[must_use]
    pub const fn row() -> Self {
        Self::new(Flex::row())
    }

    /// A column: the up and down arrows.
    #[must_use]
    pub const fn column() -> Self {
        Self::new(Flex::column())
    }

    /// Laid out as `flex`.
    #[must_use]
    pub const fn new(flex: Flex) -> Self {
        Self { flex, wrap: false }
    }

    /// With `gap` points between the children.
    #[must_use]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.flex.gap = gap;
        self
    }

    /// An arrow at one end goes on at the other.
    #[must_use]
    pub const fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }

    pub(crate) const fn spec() -> MountSpec {
        let flags = NodeFlags::FOCUS_SCOPE.bits() | NodeFlags::FOCUSABLE.bits();
        MountSpec {
            flags: NodeFlags::from_bits(flags | NodeFlags::KEYS.bits()),
            ..MountSpec::new(kinds::CONTAINER)
        }
    }

    /// The step `key` asks for.
    const fn step(&self, key: Key) -> Option<ScopeStep> {
        let Key::Named(key) = key else {
            return None;
        };
        Some(match (key, self.flex.axis) {
            (NamedKey::ArrowRight, Axis::Row) | (NamedKey::ArrowDown, Axis::Column) => {
                ScopeStep::Next
            }
            (NamedKey::ArrowLeft, Axis::Row) | (NamedKey::ArrowUp, Axis::Column) => ScopeStep::Back,
            (NamedKey::Home, _) => ScopeStep::First,
            (NamedKey::End, _) => ScopeStep::Last,
            _ => return None,
        })
    }
}

/// A [`FocusScope`]'s body.
pub(crate) struct FocusScopeBody;

impl Body for FocusScopeBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        rd.props::<FocusScope>().flex.measure(rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut flex = rd.props::<FocusScope>().flex;
        flex.place(rd, cx);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } = *event
        else {
            return Handled::No;
        };
        let Some(&scope) = cx.props::<FocusScope>() else {
            return Handled::No;
        };
        let Some(step) = scope.step(key).filter(|_| modifiers.is_empty()) else {
            return Handled::No;
        };
        if cx.focus_step_in_scope(step, scope.wrap) {
            return Handled::Yes;
        }
        // At an end: an outer scope steps on; with none, the key stops here.
        let node = cx.node();
        let inner = cx
            .lease()
            .nodes()
            .node(node)
            .is_some_and(|node| node.flags().contains(NodeFlags::IN_SCOPE));
        if inner { Handled::No } else { Handled::Yes }
    }
}
