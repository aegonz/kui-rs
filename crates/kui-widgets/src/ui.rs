//! [`Ui`]: the scoped builder a component's view is written with.

use std::panic::Location;

use kui_core::layout::{
    Align2, AlignBox, Axis, EdgeInsets, Flex, Padding, ParentData, SizedBox, Stack,
};
use kui_core::node::{MountSpec, NodeError, NodeId};
use kui_core::phase::{Body, Kids, Named};

use crate::clip::{Clip, ClipBody};
use crate::container::{Container, GridLayout, Laid, LaidGrid};
use crate::look::{Look, Mute, Themed};
use crate::scroll::{
    Scroll, ScrollBar, ScrollBarBody, ScrollFrameBody, ScrollPort, ScrollPortBody,
};
use crate::surface::SurfaceProps;
use crate::widget::Widget;
use crate::{key, kinds};

/// The builder a view names its nodes with.
///
/// Each call names one node under the current parent, in order, and a
/// container's call takes a closure that names that container's
/// children, nested. So a view is one depth-first pass over Rust's own
/// `if`, `match` and `for`; see the crate doc for what each call costs.
///
/// **Keys.** A node's key is its call site (file, line and column) mixed
/// into its scope's seed, so an `if` that adds a node moves no other node.
/// A call site reached twice under one parent (a loop, a helper called
/// twice, two calls in one macro invocation) needs its own key:
/// [`Self::key`] for one node (a list item's id), [`Self::keyed`] for the
/// nodes of a closure, or [`Self::scope`] for a helper's nodes, seeded by
/// the scope's own call site. A debug build stops at a site reached twice;
/// a release build matches such nodes by position.
///
/// A helper that names nodes takes `&mut Ui<'_>` and is called through
/// [`Self::scope`] when it is called more than once under one parent. It
/// is not `#[track_caller]`: that would give each of its calls its
/// caller's site, the same one.
///
/// **The look.** A builder carries a [`Look`], and every widget or
/// component it names is bound to it with its props ([`Themed`]): a
/// container's builder passes its own on, and a component's Build starts
/// from the look it was named under.
pub struct Ui<'k> {
    kids: Kids<'k>,
    look: Look,
    seed: u64,
    /// The key last named and its call site, for the key-stability test
    /// (`last_key`, `last_site`): two words written for each node named.
    last: (u64, Option<&'static Location<'static>>),
    /// The builder's depth among the live ones (`key::seen`).
    #[cfg(debug_assertions)]
    depth: usize,
}

#[expect(
    clippy::inline_always,
    reason = "a naming call is inlined into the view so its site is a constant there and its key folds \
              (key.rs); the node's binding stays out of line"
)]
impl<'k> Ui<'k> {
    /// A builder over the reconcile `kids` that names its widgets with
    /// `look`: a body's Build makes one over
    /// [`kui_core::phase::BuildCx::kids`] to name its children as a view
    /// ([`Look::BARE`] for a view with no themed widget). It ends when it
    /// is dropped, unmounting the children it did not name.
    #[inline]
    #[must_use]
    pub fn new(kids: Kids<'k>, look: Look) -> Self {
        Self {
            kids,
            look,
            seed: 0,
            last: (0, None),
            #[cfg(debug_assertions)]
            depth: key::seen::enter(),
        }
    }

    /// Name a widget or a component: one node, `widget` its props. Equal
    /// props keep it and run nothing at it; a component, whose own Build
    /// names its children, is then skipped whole. `None` when the node
    /// table refused the mount (a debug build stops there).
    #[inline(always)]
    #[track_caller]
    pub fn add<W: Widget>(&mut self, widget: W) -> Option<NodeId> {
        self.next().add(widget)
    }

    /// Name a container (`container` its configuration) and, nested,
    /// its children: `children` names them. `None` when the node table
    /// refused the mount (a debug build stops there; a release build then
    /// skips `children`).
    #[inline(always)]
    #[track_caller]
    pub fn container<C: Container>(
        &mut self,
        container: C,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        self.next().container(container, children)
    }

    /// A [`Flex`] column of the children `children` names: `flex` with its
    /// axis set to [`Axis::Column`].
    #[inline(always)]
    #[track_caller]
    pub fn column(&mut self, flex: Flex, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.next().column(flex, children)
    }

    /// A [`Flex`] row of the children `children` names: `flex` with its
    /// axis set to [`Axis::Row`].
    #[inline(always)]
    #[track_caller]
    pub fn row(&mut self, flex: Flex, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.next().row(flex, children)
    }

    /// A [`Stack`] of the children `children` names.
    #[inline(always)]
    #[track_caller]
    pub fn stack(&mut self, stack: Stack, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.next().stack(stack, children)
    }

    /// The children `children` names, inside `insets` ([`Padding`]).
    #[inline(always)]
    #[track_caller]
    pub fn padding(
        &mut self,
        insets: EdgeInsets,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        self.next().padding(insets, children)
    }

    /// The children `children` names, within `sized`'s bounds.
    #[inline(always)]
    #[track_caller]
    pub fn sized(&mut self, sized: SizedBox, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.next().sized(sized, children)
    }

    /// The children `children` names, placed by `align` in all the space
    /// the node may take ([`AlignBox`]).
    #[inline(always)]
    #[track_caller]
    pub fn align(&mut self, align: Align2, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.next().align(align, children)
    }

    /// A [`kui_core::layout::Grid`] of the children `children` names,
    /// configured by `grid` ([`GridLayout`]).
    #[inline(always)]
    #[track_caller]
    pub fn grid(&mut self, grid: GridLayout, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.next().grid(grid, children)
    }

    /// A themed [`Surface`](crate::Surface) panel (`Deck`, `Bay`, `Raised`
    /// or `Float`) wrapping the children `children` names. Its chassis
    /// paints behind its children from the active look's feel recipes, and
    /// its children inherit the builder's look. A
    /// [`crate::ClippedSurface`] ([`Surface::clipped`](crate::Surface::clipped))
    /// also clips them inside its rim.
    #[inline(always)]
    #[track_caller]
    pub fn surface<S: SurfaceProps>(
        &mut self,
        surface: S,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        self.next().surface(surface, children)
    }

    /// A [`Clip`] holding the children `children` names: laid out where it
    /// sits, cut at its box by one `RowKind::Clip` row.
    #[inline(always)]
    #[track_caller]
    pub fn clip(&mut self, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.next().clip(children)
    }

    /// A clipped [`Scroll`] viewport wrapping the children `children` names.
    /// Mounts as a segment root with `rows: 1` and `child_row(0)`, so
    /// descendants scroll via a single `RowKind::Scroll` write with zero
    /// record uploads.
    #[inline(always)]
    #[track_caller]
    pub fn scroll(&mut self, scroll: Scroll, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.next().scroll(scroll, children)
    }

    /// The next node with explicit key `key` (mixed with the call's site,
    /// so two loops under one parent may use the same ids): for a list
    /// item, keyed by its id so it keeps its node when the list reorders.
    #[inline]
    pub const fn key(&mut self, key: u64) -> Next<'_, 'k> {
        Next {
            ui: self,
            key: Some(key),
            data: ParentData::NONE,
        }
    }

    /// The next node with flex factor `flex` in its [`Flex`] parent
    /// ([`ParentData::flex`]). A node named without one has none: the
    /// factor is the call's, not a setting that stays.
    #[inline]
    pub const fn flex(&mut self, flex: u16) -> Next<'_, 'k> {
        self.data(ParentData::flex(flex))
    }

    /// The next node with parent data `data`.
    #[inline]
    pub const fn data(&mut self, data: ParentData) -> Next<'_, 'k> {
        Next {
            ui: self,
            key: None,
            data,
        }
    }

    /// Run `scope` with a seed of its own, from this call's site: the
    /// nodes a helper names keep apart from another call's of the same
    /// helper under the same parent.
    #[inline(always)]
    #[track_caller]
    pub fn scope<R>(&mut self, scope: impl FnOnce(&mut Self) -> R) -> R {
        let seed = key::site(self.seed, Location::caller());
        self.seeded(seed, scope)
    }

    /// Run `scope` with a seed of its own, from `key` (and this call's
    /// site): for a list item that names several nodes.
    #[inline(always)]
    #[track_caller]
    pub fn keyed<R>(&mut self, key: u64, scope: impl FnOnce(&mut Self) -> R) -> R {
        let seed = key::explicit(self.seed, Location::caller(), key);
        self.seeded(seed, scope)
    }

    /// The key of the node last named, for the key-stability test. Not
    /// for apps.
    #[doc(hidden)]
    #[must_use]
    pub const fn last_key(&self) -> u64 {
        self.last.0
    }

    /// The call site of the node last named, for the key-stability test.
    /// Not for apps.
    #[doc(hidden)]
    #[must_use]
    pub const fn last_site(&self) -> Option<&'static Location<'static>> {
        self.last.1
    }

    /// The seed of this builder's scope, for the key-stability test. Not
    /// for apps.
    #[doc(hidden)]
    #[must_use]
    pub const fn seed(&self) -> u64 {
        self.seed
    }

    /// The look the widgets it names are bound to.
    #[inline]
    #[must_use]
    pub const fn current_look(&self) -> Look {
        self.look
    }

    /// Run `scope` with the nodes it names bound to `look`: another scope
    /// ([`crate::Themes::add_scope`]), a sealed feel ([`Look::sealed`]), or
    /// other palette blocks ([`Look::with_chrome`]).
    ///
    /// Enclosing [`Mute`] flags on the builder's current look are preserved by
    /// unioning them into `look`, so switching to a sealed feel or preview
    /// scope never silently drops an ancestor's opt-out; call
    /// [`Look::unmuted`] on `look` to clear enclosing mutes explicitly. A
    /// builder call, not a node, so it adds no box and moves no key; the look
    /// is in each node's props, so a subtree whose look changes is rebound and
    /// re-reads.
    #[inline]
    pub fn look<R>(&mut self, look: Look, scope: impl FnOnce(&mut Self) -> R) -> R {
        /// The builder under a look, and the look it had outside.
        struct Looked<'u, 'k>(&'u mut Ui<'k>, Look);

        impl Drop for Looked<'_, '_> {
            fn drop(&mut self) {
                self.0.look = self.1;
            }
        }

        let effective = look.apply_outer_mute(self.look.muted());
        let outer = std::mem::replace(&mut self.look, effective);
        let looked = Looked(self, outer);
        scope(&mut *looked.0)
    }

    /// Run `scope` with `mute` added to the builder's current look
    /// (`self.look(self.current_look().mute(mute), scope)`).
    #[inline]
    pub fn mute<R>(&mut self, mute: Mute, scope: impl FnOnce(&mut Self) -> R) -> R {
        self.look(self.look.mute(mute), scope)
    }

    #[inline]
    const fn next(&mut self) -> Next<'_, 'k> {
        self.data(ParentData::NONE)
    }

    /// Run `scope` with this builder seeded `seed`, then give the outer
    /// seed back, on an unwind too.
    fn seeded<R>(&mut self, seed: u64, scope: impl FnOnce(&mut Self) -> R) -> R {
        /// The builder in a scope, and the seed it had outside.
        struct Scoped<'u, 'k>(&'u mut Ui<'k>, u64);

        impl Drop for Scoped<'_, '_> {
            fn drop(&mut self) {
                self.0.seed = self.1;
            }
        }

        let outer = std::mem::replace(&mut self.seed, seed);
        let scoped = Scoped(self, outer);
        scope(&mut *scoped.0)
    }

    /// A debug build stops when this builder named `key` already: the
    /// call at `at`, with explicit key `explicit` if it gave one.
    #[cfg(debug_assertions)]
    fn first(&self, key: u64, at: &Location<'_>, explicit: Option<u64>) {
        let first = key::seen::first(self.depth, key);
        match explicit {
            None => assert!(
                first,
                "the builder call at {at} was reached twice under one parent: give each call \
                 its own key (`Ui::key`, `Ui::keyed`), or call the helper that names it through \
                 `Ui::scope`"
            ),
            Some(id) => assert!(
                first,
                "the key {id} was given twice at {at} under one parent: the ids a list is keyed \
                 by must differ"
            ),
        }
    }

    /// Name the node of `key`, a `B` bound to `props`, with parent data
    /// `data`: a mount takes `spec`; a rebind re-applies its reserve and
    /// flags, which follow the props, but for the flags fixed at mount,
    /// which the node keeps; a kept node keeps them. `None` when the node
    /// table refused the mount.
    ///
    /// Out of line: the naming calls are inlined into the view for their
    /// keys, and one call here per node keeps the view's code small.
    #[inline(never)]
    fn bind<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        key: u64,
        at: &'static Location<'static>,
        spec: MountSpec,
        props: P,
        make: impl FnOnce() -> B,
        data: ParentData,
    ) -> Option<NodeId> {
        self.last = (key, Some(at));
        let (node, named) = match self.kids.child_named(key, spec, props, data, make) {
            Ok(named) => named,
            Err(error) => {
                refused(at, error);
                return None;
            }
        };
        if named == Named::Rebound {
            self.kids
                .set_reserve(node, spec.reserve)
                .expect("a node just named is mounted");
            // Refused, the node keeps its old flags until its props next
            // change; it is named all the same, with its new props, reserve
            // and parent data.
            let flags = self.kids.set_flags(node, spec.flags);
            #[cfg(debug_assertions)]
            if let Ok(mounted) = flags {
                fixed_kept::<P>(&self.kids, at, spec, mounted);
            }
            if let Err(error) = flags {
                refused(at, error);
            }
        }
        Some(node)
    }
}

#[cfg(debug_assertions)]
impl Drop for Ui<'_> {
    fn drop(&mut self) {
        key::seen::leave(self.depth);
    }
}

/// The node table refused the node named at `at`, or its new flags: a
/// debug build stops. A release build goes on, and with the `metrics`
/// feature counts it (`metrics::refusals`): a refused mount names
/// nothing, and is tried again at each Build that names it; refused flags
/// leave the node its old ones until its props next change.
#[cold]
fn refused(at: &Location<'_>, error: NodeError) {
    #[cfg(feature = "metrics")]
    crate::metrics::note_refusal();
    debug_assert!(
        false,
        "the node table refused the node named at {at}: {error:?}"
    );
}

/// Stops a debug build when a rebind's spec gives other flags fixed at
/// mount ([`kui_core::node::NodeFlags::AT_MOUNT`]: `OVERLAY`, and the
/// segment's `ORIGIN` and `PAINTS`) than the node's: the node keeps its
/// own, so the new props would be ignored without a word. A widget keys
/// itself by what decides them, so a change remounts it. A release build
/// does not check.
#[cfg(debug_assertions)]
fn fixed_kept<P>(
    kids: &Kids<'_>,
    at: &Location<'_>,
    spec: MountSpec,
    mounted: kui_core::node::NodeFlags,
) {
    let fixed = kui_core::node::NodeFlags::AT_MOUNT.bits();
    let (was, now) = (mounted.bits() & fixed, kids.fixed_at_mount(spec).bits());
    assert!(
        was == now,
        "{} named at {at}: its new props give other flags fixed at mount ({now:#x}; mounted with \
         {was:#x}), which the node keeps: key the widget to remount",
        std::any::type_name::<P>()
    );
}

/// The next node's key and parent data ([`Ui::key`], [`Ui::flex`]),
/// then its call: [`Self::add`] or a container's, as [`Ui`] has them.
#[must_use = "it names no node until a call names one"]
pub struct Next<'u, 'k> {
    ui: &'u mut Ui<'k>,
    key: Option<u64>,
    data: ParentData,
}

#[expect(
    clippy::inline_always,
    reason = "as `Ui`'s: the site's key folds in the view; the binding stays out of line"
)]
impl Next<'_, '_> {
    /// With explicit key `key` ([`Ui::key`]).
    #[inline]
    pub const fn key(mut self, key: u64) -> Self {
        self.key = Some(key);
        self
    }

    /// With flex factor `flex` ([`Ui::flex`]): it replaces the whole
    /// parent data, so `.data(ParentData::loose(2)).flex(1)` drops the
    /// loose fit.
    #[inline]
    pub const fn flex(mut self, flex: u16) -> Self {
        self.data = ParentData::flex(flex);
        self
    }

    /// With parent data `data` ([`Ui::data`]).
    #[inline]
    pub const fn data(mut self, data: ParentData) -> Self {
        self.data = data;
        self
    }

    /// [`Ui::add`]: the widget is bound with the builder's look
    /// ([`Themed`]).
    #[inline(always)]
    #[track_caller]
    #[expect(
        clippy::should_implement_trait,
        reason = "`ui.key(id).add(widget)` names a node; nothing here adds numbers"
    )]
    pub fn add<W: Widget>(self, widget: W) -> Option<NodeId> {
        let at = Location::caller();
        let key = self.key_at(at);
        let spec = widget.spec();
        let look = self.ui.look;
        self.ui
            .bind(key, at, spec, Themed { widget, look }, W::make, self.data)
    }

    /// [`Ui::container`].
    #[inline(always)]
    #[track_caller]
    pub fn container<C: Container>(
        self,
        container: C,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        let at = Location::caller();
        self.nest(
            at,
            MountSpec::new(kinds::CONTAINER),
            container,
            Laid::<C>::new,
            children,
        )
    }

    /// [`Ui::column`].
    #[inline(always)]
    #[track_caller]
    pub fn column(self, flex: Flex, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        let flex = Flex {
            axis: Axis::Column,
            ..flex
        };
        self.container(flex, children)
    }

    /// [`Ui::row`].
    #[inline(always)]
    #[track_caller]
    pub fn row(self, flex: Flex, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        let flex = Flex {
            axis: Axis::Row,
            ..flex
        };
        self.container(flex, children)
    }

    /// [`Ui::stack`].
    #[inline(always)]
    #[track_caller]
    pub fn stack(self, stack: Stack, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.container(stack, children)
    }

    /// [`Ui::padding`].
    #[inline(always)]
    #[track_caller]
    pub fn padding(self, insets: EdgeInsets, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.container(Padding { insets }, children)
    }

    /// [`Ui::sized`].
    #[inline(always)]
    #[track_caller]
    pub fn sized(self, sized: SizedBox, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.container(sized, children)
    }

    /// [`Ui::align`].
    #[inline(always)]
    #[track_caller]
    pub fn align(self, align: Align2, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        self.container(AlignBox { align }, children)
    }

    /// [`Ui::grid`].
    #[inline(always)]
    #[track_caller]
    pub fn grid(self, grid: GridLayout, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        let at = Location::caller();
        self.nest(
            at,
            MountSpec::new(kinds::CONTAINER),
            grid,
            LaidGrid::new,
            children,
        )
    }

    /// [`Ui::surface`].
    #[inline(always)]
    #[track_caller]
    pub fn surface<S: SurfaceProps>(
        self,
        surface: S,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        let at = Location::caller();
        let spec = surface.spec();
        let look = self.ui.look;
        self.nest(
            at,
            spec,
            Themed {
                widget: surface,
                look,
            },
            S::body,
            children,
        )
    }

    /// [`Ui::clip`].
    #[inline(always)]
    #[track_caller]
    pub fn clip(self, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        let at = Location::caller();
        self.nest(at, Clip::spec(), Clip, ClipBody::new, children)
    }

    /// Shared bind-and-nest body for container wrappers (`container`, `grid`,
    /// `surface`): computes the call-site key, binds the parent node, and runs
    /// `children` in a nested [`Ui`] inheriting the active [`Look`].
    #[inline(always)]
    fn nest<P: PartialEq + Send + 'static, B: Body>(
        self,
        at: &'static Location<'static>,
        spec: MountSpec,
        props: P,
        make: impl FnOnce() -> B,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        let key = self.key_at(at);
        let ui = self.ui;
        let node = ui.bind(key, at, spec, props, make, self.data)?;
        let mut nested = Ui::new(ui.kids.nest(node), ui.look);
        children(&mut nested);
        Some(node)
    }

    /// [`Ui::scroll`].
    #[inline(always)]
    #[track_caller]
    pub fn scroll(self, scroll: Scroll, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        const PORT_KEY: u64 = 0;
        const BAR_KEY: u64 = 1;

        let at = Location::caller();
        let frame_key = self.key_at(at);
        let ui = self.ui;
        let look = ui.look;
        let frame_props = scroll.frame_props();
        let frame = ui.bind(
            frame_key,
            at,
            frame_props.spec(),
            Themed {
                widget: frame_props,
                look,
            },
            ScrollFrameBody::new,
            self.data,
        )?;
        let mut frame_ui = Ui::new(ui.kids.nest(frame), look);
        let port = frame_ui.bind(
            PORT_KEY,
            at,
            ScrollPort::spec(),
            scroll.port_props(),
            ScrollPortBody::new,
            ParentData::NONE,
        )?;
        {
            let mut port_ui = Ui::new(frame_ui.kids.nest(port), look);
            children(&mut port_ui);
        }
        if scroll.scrollbar {
            let _ = frame_ui.bind(
                BAR_KEY,
                at,
                ScrollBar::spec(),
                Themed {
                    widget: scroll.bar_props(),
                    look,
                },
                ScrollBarBody::new,
                ParentData::NONE,
            );
        }
        Some(frame)
    }

    /// The key of the call at `at`; a debug build stops when the builder
    /// named it already.
    #[inline(always)]
    fn key_at(&self, at: &Location<'_>) -> u64 {
        let key = match self.key {
            None => key::site(self.ui.seed, at),
            Some(key) => key::explicit(self.ui.seed, at, key),
        };
        #[cfg(debug_assertions)]
        self.ui.first(key, at, self.key);
        key
    }
}
