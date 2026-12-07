//! What [`crate::Ui::add`] names: widgets, and components through them.

use std::marker::PhantomData;

use kui_core::layout::Size;
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind};
use kui_core::phase::{BUILD, Body, BuildCx, Lease, MeasureCx, Rd, lane};

use crate::look::{Look, Mute, WidgetProps};
use crate::{Surface, Themes, Ui};

/// A node the builder names, with this value its props.
///
/// The builder binds it with its look, as a [`crate::Themed`]: its body
/// is made once, at mount, and reads it through
/// [`crate::WidgetProps::widget`] (its handler and cursor query through
/// [`crate::WidgetInput::widget`]). Equal props (and look) keep the node
/// and run nothing at it; unequal ones re-run the lanes whose last run
/// read them.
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
    /// Legacy two-argument view: name the view's nodes with `ui`, reading what
    /// it shows through `rd` or `ui`.
    ///
    /// During the MT-9..MT-11 transition, new components implement
    /// [`Self::view_ui`] (taking `&mut Ui<'_>` alone); this method's default
    /// delegates directly to it. In MT-11, once every crate has migrated, the
    /// `rd` parameter is removed and `view_ui` becomes `view`.
    #[inline]
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        self.view_ui(ui);
    }

    /// ADR-056 one-argument view: name nodes and read tracked cells through
    /// `ui` ([`Ui::read`], [`Ui::state`], [`Ui::field`], [`Ui::latest`],
    /// [`Ui::shared`], [`Ui::memo`]).
    ///
    /// MT-9/MT-10 transition seam: becomes [`Self::view`] in MT-11.
    ///
    /// ```
    /// use kui_widgets::{Component, Divider, Ui};
    ///
    /// #[derive(PartialEq)]
    /// struct Panel;
    ///
    /// impl Component for Panel {
    ///     fn view_ui(&self, ui: &mut Ui<'_>) {
    ///         ui.build().column().gap(8.0).stretch().show(|ui| {
    ///             ui.add(Divider::horizontal());
    ///         });
    ///     }
    /// }
    /// ```
    fn view_ui(&self, _ui: &mut Ui<'_>) {
        panic!(
            "{}: implement either `Component::view_ui` (ADR-056) or `Component::view` (legacy)",
            std::any::type_name::<Self>()
        );
    }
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
        let component = rd.widget::<C>();
        component
            .widget
            .view(rd, &mut Ui::with_reader(cx.kids(), rd, component.look));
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
/// view its Build runs, and the look its view starts from. What changes
/// it is a cell its view reads, or a new look ([`Self::set_look`]). Its
/// children are laid out loose in the window (the default rule), so a top
/// node may be smaller than it.
///
/// The component field is private; read it through [`Self::component`]:
///
/// ```compile_fail,E0616
/// use kui_core::phase::{lane, Rd};
/// use kui_widgets::{Component, Root, Ui};
///
/// #[derive(PartialEq)]
/// struct Screen(u32);
/// impl Component for Screen {
///     fn view(&self, _: &Rd<'_, lane::Build>, _: &mut Ui<'_>) {}
/// }
///
/// let mut root = Root::new(Screen(0));
/// root.component.0 = 1;
/// ```
pub struct Root<C> {
    component: C,
    look: Look,
}

impl<C: Component> Root<C> {
    /// A root that shows `component`, with no theme yet
    /// ([`Look::BARE`]).
    pub const fn new(component: C) -> Self {
        Self::with_look(component, Look::BARE)
    }

    /// A root that shows `component` with the look `look`: an overlay's
    /// root (a menu, a modal), mounted as another table root once the
    /// window's theme is installed.
    pub const fn with_look(component: C, look: Look) -> Self {
        Self {
            component,
            look: look.apply_outer_mute(Mute::NONE),
        }
    }

    /// The component this root shows.
    pub const fn component(&self) -> &C {
        &self.component
    }

    /// The look its view starts from.
    pub const fn look(&self) -> Look {
        self.look
    }

    /// Give the window's root, a `Root<C>`, the look `look` (the root
    /// scope's, [`crate::Themes::look`], from the handle
    /// [`crate::Theme::install`] returns): [`Self::set_look_of`] the
    /// window's root.
    pub fn set_look(lease: &mut Lease<'_>, look: Look) -> bool {
        let root = lease.root();
        Self::set_look_of(lease, root, look)
    }

    /// Give `node`, a `Root<C>` (the window's root or an overlay's), the
    /// look `look`: its view is built again next frame when the look
    /// differs. Returns whether `node` is a mounted `Root<C>`.
    pub fn set_look_of(lease: &mut Lease<'_>, node: NodeId, look: Look) -> bool {
        let Some(body) = lease.body_mut::<Self>(node) else {
            return false;
        };
        let look = look.apply_outer_mute(Mute::NONE);
        if body.look != look {
            body.look = look;
            lease.dirty(node, LaneBits::from_bits(1 << BUILD));
        }
        true
    }
}

impl<C: Component> Body for Root<C> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.component
            .view(rd, &mut Ui::with_reader(cx.kids(), rd, self.look));
    }
}

/// A window's root on its installed theme: the deck, the window's ground,
/// under `C`'s view (`kui::App` makes one; an app does not).
///
/// Its Build names one deck [`Surface`] first, which draws the scheme's
/// [`Token::Bg`](crate::Token::Bg) through the palette, then runs `C`'s
/// view beside it. The deck alone is committed tight to the window, so it
/// covers every pixel; the view's top nodes are laid out as under a
/// [`Root`], loose in the window and stacked at its origin, over the deck.
///
/// A window's clear colour follows a palette slot only when the window
/// binds one (`WindowOptions::clear_slot`, which `kui::App` binds to the
/// ambient `Bg`); otherwise it is fixed when the window opens, and without
/// the deck a scheme switch would leave the old background wherever no
/// widget draws.
/// The deck is a leaf whose props never change: a change the view reads
/// re-runs this root's Build, which compares them once.
pub struct AppRoot<C> {
    component: C,
    look: Look,
}

impl<C: Component> AppRoot<C> {
    /// A root that shows `component` on the deck, under `themes`' root
    /// scope ([`crate::Themes::look`]).
    pub const fn new(themes: Themes, component: C) -> Self {
        Self::with_look(component, themes.look())
    }

    /// A root on `look`, bound as [`Root::with_look`] binds one: the opt-out
    /// bit an unapplied [`Look::unmuted`] carries is stripped, so the root
    /// holds normalized mute bits only.
    const fn with_look(component: C, look: Look) -> Self {
        Self {
            component,
            look: look.apply_outer_mute(Mute::NONE),
        }
    }

    /// The component this root shows.
    pub const fn component(&self) -> &C {
        &self.component
    }

    /// The look its view starts from.
    pub const fn look(&self) -> Look {
        self.look
    }
}

impl<C: Component> Body for AppRoot<C> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let mut ui = Ui::with_reader(cx.kids(), rd, self.look);
        ui.surface(Surface::deck(), |_| {});
        self.component.view(rd, &mut ui);
    }

    /// The deck under the window's own constraints (tight to it), and every
    /// other child loose, as the stack rule measures them.
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let window = cx.constraints();
        let loose = window.loosen();
        let mut size = Size::ZERO;
        let mut next = cx.first_child();
        let mut under = window;
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let measured = cx.measure(child, under);
            under = loose;
            size = Size::new(
                size.width.max(measured.width),
                size.height.max(measured.height),
            );
        }
        window.constrain(size)
    }
}

#[cfg(test)]
mod tests {
    use kui_core::phase::{Rd, lane};

    use super::{AppRoot, Component, Root};
    use crate::Ui;
    use crate::look::{Look, Mute};

    #[derive(PartialEq)]
    struct Blank;

    impl Component for Blank {
        fn view(&self, _rd: &Rd<'_, lane::Build>, _ui: &mut Ui<'_>) {}
    }

    /// `AppRoot` binds its look as `Root::with_look` does (F-407): the
    /// opt-out bit of an unapplied `Look::unmuted` is stripped, so the
    /// root's look is the plain one and later compares equal to it.
    #[test]
    fn app_root_strips_the_outer_mute_as_root_does() {
        let base = Look::BARE;
        assert_ne!(base.unmuted(), base, "unmuted carries the opt-out bit");
        // `Look`'s Debug shows the public mute bits only, so a failure here
        // prints two equal-looking looks: the hidden opt-out bit differs.
        assert_eq!(
            AppRoot::with_look(Blank, base.unmuted()).look(),
            base,
            "the opt-out bit is stripped"
        );
        assert_eq!(
            AppRoot::with_look(Blank, base.unmuted().mute(Mute::EFFECTS)).look(),
            base.mute(Mute::EFFECTS),
            "the opt-out bit is stripped and the local mutes stay"
        );
        for look in [
            base,
            base.unmuted(),
            base.unmuted().mute(Mute::MOTION),
            base.mute(Mute::ALL),
        ] {
            assert_eq!(
                AppRoot::with_look(Blank, look).look(),
                Root::with_look(Blank, look).look(),
                "AppRoot and Root bind the same look"
            );
        }
    }
}
