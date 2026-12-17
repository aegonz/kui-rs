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
/// A member that edits text keeps every key: while it has the focus the
/// scope takes none (as a scroll around a field takes only Page Up and Page
/// Down). From it, Tab and Shift-Tab step to the scope's next and previous
/// member in tree order (a container's own Tab order does not change it),
/// as Tab does from a search field in a macOS toolbar, passing the
/// controls when Full Keyboard Access is off; at the scope's ends they go
/// on to the next and previous member of a scope around it, and leave the
/// outermost one.
///
/// Put a scope inside a scroll, not around one. A scroll's keys reach the
/// node nearest the focus first, so around a scrolling strip of buttons the
/// strip takes the arrows and scrolls, and the focus moves only at the
/// strip's end; inside it, the scope takes them. To keep a scope around a
/// scroll, turn the scroll's own keys off (`Scroll::scroll_keys(false)`).
///
/// A scope whose members are all controls (buttons, a toolbar) says so
/// with [`Self::controls`]: with Full Keyboard Access off, Tab then passes
/// it as it passes each of them, without looking inside.
///
/// ```
/// use kui_widgets::{Button, FocusScope, Ui};
///
/// fn toolbar(ui: &mut Ui<'_>) {
///     ui.focus_scope(FocusScope::row().gap(4.0).controls()).show(|ui| {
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
    /// Whether its members are all controls, which Tab reaches only with
    /// Full Keyboard Access on ([`NodeFlags::TAB_CONTROL`]).
    pub controls: bool,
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
        Self {
            flex,
            wrap: false,
            controls: false,
        }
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

    /// Its members are all controls: with Full Keyboard Access off, Tab
    /// passes it whole. Mark only such a scope: a member that is not a
    /// control (a text field) is then passed too when Tab comes to this
    /// scope itself, while the arrows and a program still reach it; a debug
    /// build stops at the first arrow step in such a scope.
    #[must_use]
    pub const fn controls(mut self) -> Self {
        self.controls = true;
        self
    }

    pub(crate) const fn spec(&self) -> MountSpec {
        let mut flags = NodeFlags::FOCUS_SCOPE.bits() | NodeFlags::FOCUSABLE.bits();
        if self.controls {
            flags |= NodeFlags::TAB_CONTROL.bits();
        }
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
        // A field member keeps its keys.
        if cx.focus_takes_text() {
            return Handled::No;
        }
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
