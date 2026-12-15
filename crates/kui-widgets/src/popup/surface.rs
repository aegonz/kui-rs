//! [`Popover`]: the card a popover's content sits on.

use kui_core::layout::{Constraints, EdgeInsets, Size, snap};
use kui_core::node::MountSpec;
use kui_core::phase::{Body, MeasureCx, PaintCx, PlaceCx, Rd, lane};

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::WidgetProps;

/// The card a popover's content sits on, named with [`crate::Ui::popover`]
/// inside the content of a [`super::Popup::popover`]: the theme's
/// [`Part::POPOVER`] look, its padding, and a width of its own.
///
/// It is only the look. The pop-up around it places it by its anchor,
/// closes it, and moves the focus into it and back; its content is laid out
/// in it as in a [`crate::Surface`].
///
/// - **Save as you go.** A press outside closes a popover at once, so the
///   controls in it bind their values or commit them as they change. Only a
///   button called Cancel may throw work away.
/// - **A question from inside it** (an alert asking "Delete this?") is
///   declared inside its content, where the popover stays open under it.
///   Declared anywhere else, the alert closes the popover.
/// - It has no arrow: a gap to its anchor (4 points in
///   [`super::Popup::popover`]) and the enter motion show what it belongs to.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, Marks, StateId};
/// use kui_widgets::popup::Anchor;
/// use kui_widgets::{Button, Popover, Popup, PopupState, Ui};
///
/// kui_core::state! {
///     struct Page {
///         details: Local<PopupState>,
///         confirm: Local<PopupState>,
///     }
/// }
///
/// fn show(page: &mut Page, marks: &mut Marks) {
///     page.details.edit(marks, PopupState::toggle);
/// }
///
/// fn ask(page: &mut Page, marks: &mut Marks) {
///     page.confirm.edit(marks, PopupState::open);
/// }
///
/// fn view(ui: &mut Ui<'_>, st: StateId<Page>) {
///     let details = *ui.read(&ui.state(st).details);
///     let Some(anchor) = ui.add(Button::new(Action::on(st, show))) else {
///         return;
///     };
///     let closed = PopupState::closer(Page::details(st));
///     let popup = Popup::popover(Anchor::node(anchor), closed);
///     ui.popup(&details, popup).show(|ui| {
///         ui.popover(Popover::new().width(280.0)).show(|ui| {
///             ui.add(Button::new(Action::on(st, ask)));
///             // Declared in the content: the popover stays open under it.
///             let confirm = *ui.read(&ui.state(st).confirm);
///             let answered = PopupState::closer(Page::confirm(st));
///             ui.popup(&confirm, Popup::alert(answered)).show(|ui| {
///                 ui.add(Button::new(()));
///             });
///         });
///     });
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Popover {
    /// Its width, padding included, rounded to whole device pixels: `None`
    /// (or a width that is not finite) is its content's, within what the
    /// window leaves it.
    pub width: Option<f32>,
    /// Its padding: `None` is the theme's for [`Part::POPOVER`].
    pub padding: Option<EdgeInsets>,
}

impl Popover {
    /// A popover's card, as wide as its content, with the theme's padding.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            width: None,
            padding: None,
        }
    }

    /// `width` points wide, padding included, within what the window leaves
    /// it.
    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Its padding `insets`, in place of the theme's.
    #[must_use]
    pub const fn padding(mut self, insets: EdgeInsets) -> Self {
        self.padding = Some(insets);
        self
    }

    /// Its node: the [`Part::POPOVER`] chassis's rows and segment.
    pub(crate) const fn spec() -> MountSpec {
        let chassis = Part::POPOVER.chassis();
        MountSpec {
            reserve: chassis.reserve,
            rows: chassis.rows,
            ..MountSpec::new(kinds::POPOVER).segment(chassis.segment)
        }
    }
}

/// [`Popover`]'s body: its content inside its padding, its card behind it.
pub(crate) struct PopoverBody;

/// `insets` rounded to whole device pixels at `scale`, as a padding's are,
/// as `[left, top, right, bottom]` points.
fn snapped(insets: EdgeInsets, scale: f32) -> [f32; 4] {
    [insets.left, insets.top, insets.right, insets.bottom].map(|at| snap(at.max(0.0), scale))
}

impl Body for PopoverBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let popover = rd.widget::<Popover>();
        let layout = popover.look.layout(rd, Part::POPOVER);
        let insets = popover.widget.padding.unwrap_or(layout.insets);
        let [left, top, right, bottom] = snapped(insets, cx.scale());
        let (across, down) = (left + right, top + bottom);
        let mut c = cx.constraints();
        // A width that is not a number of points is no width.
        if let Some(width) = popover.widget.width.filter(|width| width.is_finite()) {
            let width = snap(width, cx.scale()).min(c.max.width).max(c.min.width);
            c.min.width = width;
            c.max.width = width;
        }
        let less = |value: f32, by: f32| {
            if value.is_finite() {
                (value - by).max(0.0)
            } else {
                value
            }
        };
        let inner = Constraints {
            min: Size::new(less(c.min.width, across), less(c.min.height, down)),
            max: Size::new(less(c.max.width, across), less(c.max.height, down)),
        };
        let mut size = inner.min;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let at = cx.measure(child, inner);
            size = Size::new(size.width.max(at.width), size.height.max(at.height));
        }
        c.constrain(Size::new(
            (size.width + across).max(layout.min.width),
            (size.height + down).max(layout.min.height),
        ))
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let popover = rd.widget::<Popover>();
        let insets = popover
            .widget
            .padding
            .unwrap_or_else(|| popover.look.layout(rd, Part::POPOVER).insets);
        let [left, top, ..] = snapped(insets, cx.scale());
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, left, top);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let popover = rd.widget::<Popover>();
        let look = popover.look;
        let recipe = look.recipe(rd, Part::POPOVER, Finish::Neutral);
        let size = cx.size();
        let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
        let _ink = paint_part(cx, look, part);
    }
}
