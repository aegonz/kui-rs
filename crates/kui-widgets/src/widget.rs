//! What [`crate::Ui::add`] names: widgets, and components through them.

use std::marker::PhantomData;

use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeKind};
use kui_core::phase::{Body, BuildCx, MeasureCx, Rd, lane};

use crate::Ui;

/// A node the builder names, with this value its props.
///
/// Its body is made once, at mount, and reads them through
/// [`Rd::props`] (and its handler through `EventCx::props`). Equal props
/// keep the node and run nothing at it; unequal ones re-run the lanes
/// whose last run read them.
///
/// A widget's props hold only `Copy` values and shared payloads
/// (`ByPtr`), so a compare is cheap; its body holds only transient
/// interaction state (hover, pressed).
pub trait Widget: PartialEq + Send + 'static {
    /// The node's body.
    type Body: Body;

    /// What the node is mounted with. Its kind, rows and segment, and the
    /// flags fixed at mount (`NodeFlags::AT_MOUNT`: `OVERLAY`), are read
    /// at mount only: a change of one takes a remount, so a widget keys
    /// itself by it. Its other flags and its reserve are re-applied
    /// whenever new props are bound, so they may follow the props (a
    /// disabled button leaves the Tab order; a longer label reserves more
    /// glyphs). A widget whose body draws declares a segment
    /// ([`MountSpec::segment`]): Paint runs only on a node that did.
    ///
    /// It is called at every call that names the node, kept or not, so
    /// it must be cheap, and it must read only what `eq` compares: a field
    /// `eq` ignores would leave the node with the flags of older props.
    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(0))
    }

    /// The body, made at mount.
    fn make() -> Self::Body;
}

/// A part of a view with a view of its own.
///
/// Its Build names its children with a [`Ui`] of its own, so equal props
/// skip it and everything below it (the only whole-subtree skip), and a
/// change it reads re-runs its view alone. A screen is split into
/// components wherever a change should stay local; list rows are
/// components by rule.
///
/// The builder never nests into a component: [`Ui::add`] takes no closure,
/// so the component's own Build is the one reconcile of its children.
///
/// The view's top nodes are stacked at the component's origin ([`View`]),
/// so a view that wants them in a row or a column names that container
/// first.
///
/// ```
/// # use kui_core::phase::{lane, Rd};
/// # use kui_widgets::{Component, Ui};
/// # #[derive(PartialEq)] struct Row;
/// # impl Component for Row { fn view(&self, _: &Rd<'_, lane::Build>, _: &mut Ui<'_>) {} }
/// fn view(ui: &mut Ui<'_>) {
///     ui.add(Row);
/// }
/// ```
///
/// ```compile_fail,E0061
/// # use kui_core::phase::{lane, Rd};
/// # use kui_widgets::{Component, Ui};
/// # #[derive(PartialEq)] struct Row;
/// # impl Component for Row { fn view(&self, _: &Rd<'_, lane::Build>, _: &mut Ui<'_>) {} }
/// fn view(ui: &mut Ui<'_>) {
///     // Children for a component: refused.
///     ui.add(Row, |ui: &mut Ui<'_>| {});
/// }
/// ```
pub trait Component: PartialEq + Send + 'static {
    /// Name the view's nodes with `ui`, reading what it shows through
    /// `rd`: a read re-runs this view when it changes.
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>);
}

impl<C: Component> Widget for C {
    type Body = View<C>;

    fn make() -> View<C> {
        View(PhantomData)
    }
}

/// A component's body: its Build runs the component's view over the
/// node's children.
///
/// It lays them out where the component sits: each is measured under the
/// constraints the component's node was given, not loosened, so a flex
/// share, a stretch or a fixed size reaches the view's nodes as if they
/// were named in the component's place; they are stacked at its origin.
/// No baseline is passed up: in a baseline row, a component lines up by
/// its bottom edge.
pub struct View<C>(PhantomData<fn() -> C>);

impl<C: Component> Body for View<C> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let component = rd.props::<C>();
        component.view(rd, &mut Ui::new(cx.kids()));
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let mut size = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let measured = cx.measure(child, c);
            size = Size::new(
                size.width.max(measured.width),
                size.height.max(measured.height),
            );
        }
        c.constrain(size)
    }
}

/// A window's root that shows `C`.
///
/// The root is not named by a reconcile, so it holds its component, whose
/// view its Build runs. What changes it is a cell its view reads. Its
/// children are laid out loose in the window (the default rule), so a top
/// node may be smaller than it.
pub struct Root<C>(pub C);

impl<C: Component> Body for Root<C> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.0.view(rd, &mut Ui::new(cx.kids()));
    }
}
