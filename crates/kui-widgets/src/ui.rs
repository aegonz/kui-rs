//! [`Ui`]: the scoped builder a component's view is written with.

use std::panic::Location;

use kui_core::cells::{Latest, Local, Shared, Words};
use kui_core::layout::{
    Align2, AlignBox, Axis, Cross, EdgeInsets, Flex, Main, MainSize, Padding, ParentData, SizedBox,
    Stack, StackFit,
};
use kui_core::node::{MountSpec, NodeError, NodeId};
use kui_core::phase::{Body, Kids, Lens, LensAt, Memo, Named, Rd, State, StateId, lane};

use crate::clip::{Clip, ClipBody};
use crate::container::{Container, GridLayout, Laid, LaidGrid, Tracks};
use crate::look::{Look, Mute, Themed};
use crate::scroll::{
    Scroll, ScrollAxes, ScrollBar, ScrollBarBody, ScrollFrameBody, ScrollPort, ScrollPortBody,
    ScrollState,
};
use crate::surface::{ClippedSurface, Elevation, Surface, SurfaceProps};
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
    /// The Build reader, when constructed through [`Self::with_reader`]
    /// (every [`crate::Component`]'s view has one). `None` only on legacy
    /// [`Self::new`] builders until MT-11 deletes that constructor.
    rd: Option<&'k Rd<'k, lane::Build>>,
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
    ///
    /// Prefer [`Self::with_reader`] when the view reads cells through `ui`
    /// ([`Self::read`], [`Self::state`], etc.).
    #[inline]
    #[must_use]
    pub fn new(kids: Kids<'k>, look: Look) -> Self {
        Self::nested(kids, None, look)
    }

    /// A builder over the reconcile `kids` carrying the Build reader `rd`
    /// for tracked cell reads ([`Self::read`], [`Self::latest`],
    /// [`Self::shared`], [`Self::memo`], [`Self::state`], [`Self::field`],
    /// [`Self::field_at`]), naming its widgets with `look`.
    #[inline]
    #[must_use]
    pub fn with_reader(kids: Kids<'k>, rd: &'k Rd<'k, lane::Build>, look: Look) -> Self {
        Self::nested(kids, Some(rd), look)
    }

    #[inline]
    fn nested(kids: Kids<'k>, rd: Option<&'k Rd<'k, lane::Build>>, look: Look) -> Self {
        Self {
            kids,
            rd,
            look,
            seed: 0,
            last: (0, None),
            #[cfg(debug_assertions)]
            depth: key::seen::enter(),
        }
    }

    #[inline]
    fn rd(&self) -> &'k Rd<'k, lane::Build> {
        self.rd.expect(
            "this Ui has no Build reader: construct it with `Ui::with_reader` to read cells",
        )
    }

    /// A tracked Build read of a [`Local`] cell: a change re-runs this view.
    ///
    /// The returned reference borrows `cell` for `'c`, not `&self`, so
    /// [`Self::add`] and parent builders may follow while it is still held.
    #[inline]
    #[must_use]
    pub fn read<'c, T>(&self, cell: &'c Local<T>) -> &'c T {
        self.rd().local(cell)
    }

    /// A tracked Build read of a [`Latest`] cell as of this frame's drain: a
    /// store re-runs this view.
    #[inline]
    #[must_use]
    pub fn latest<T: Words>(&self, cell: &Latest<T>) -> T {
        self.rd().latest(cell)
    }

    /// A tracked Build read of a [`Shared`] cell's publication as of this
    /// frame's drain, in place: a store re-runs this view.
    ///
    /// The returned reference lives for `'c` (bounded by the Build reader's
    /// `'k`), not `&self`, so [`Self::add`] and parent builders may follow
    /// while it is still held.
    #[inline]
    #[must_use]
    pub fn shared<'c, T: Send + Sync + 'static>(&self, cell: &'c Shared<T>) -> &'c T
    where
        'k: 'c,
    {
        self.rd().shared(cell)
    }

    /// A tracked Build read of a [`Memo`]: validated on demand, re-running
    /// this view when its value changes.
    ///
    /// The returned reference lives for the Build reader's `'k`, not
    /// `&self`, so [`Self::add`] and parent builders may follow while it is
    /// still held.
    #[inline]
    #[must_use]
    pub fn memo<T: 'static>(&self, memo: &Memo<T>) -> &'k T {
        self.rd().memo(memo)
    }

    /// Read a [`State`] handle to reach its cells: records no edge of its
    /// own. The returned reference lives for the Build reader's `'k`, not
    /// `&self`.
    #[inline]
    #[must_use]
    pub fn state<S: State>(&self, id: StateId<S>) -> &'k S {
        self.rd().state(id)
    }

    /// Read a [`Lens`]'s field of its state to reach its cells: records no
    /// edge of its own. The returned reference lives for the Build reader's
    /// `'k`, not `&self`.
    #[inline]
    #[must_use]
    pub fn field<S: State, T>(&self, lens: Lens<S, T>) -> &'k T {
        self.rd().field(lens)
    }

    /// Read a [`LensAt`]'s element of its state to reach its cells: records
    /// no edge of its own. The returned reference lives for the Build
    /// reader's `'k`, not `&self`.
    #[inline]
    #[must_use]
    pub fn field_at<S: State, C>(&self, lens: LensAt<S, C>) -> &'k C {
        self.rd().field_at(lens)
    }

    /// Start a fluent [`Node`] parent builder (`column`, `row`, `stack`,
    /// `grid`, `surface`, `scroll`, `padding`, `sized`, `align`, `clip`,
    /// `container`) while the legacy two-argument parent methods and [`Next`]
    /// remain on [`Ui`].
    ///
    /// MT-9/MT-10 transition seam: in MT-11, once the legacy parent methods
    /// are removed, these constructors move directly onto [`Ui`].
    #[inline(always)]
    pub const fn build(&mut self) -> ParentBuilder<'_, 'k> {
        ParentBuilder { ui: self }
    }

    /// Name a widget or a component (or a [`Hinted`] one carrying [`Lay`]
    /// hints such as `.key(..)` or `.flex(..)`): one node, its widget its
    /// props. Equal props keep it and run nothing at it; a component, whose
    /// own Build names its children, is then skipped whole. `None` when the
    /// node table refused the mount (a debug build stops there).
    #[inline(always)]
    #[track_caller]
    pub fn add<N: IntoNode>(&mut self, node: N) -> Option<NodeId> {
        let at = Location::caller();
        let (widget, explicit, data) = node.into_parts();
        let key = self.key_at(at, explicit);
        let spec = widget.spec();
        let look = self.look;
        self.bind(
            key,
            at,
            spec,
            Themed { widget, look },
            N::Widget::make,
            data,
        )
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

    /// The key of the call at `at` with optional explicit key `explicit`; a
    /// debug build stops when this builder named it already.
    #[inline(always)]
    fn key_at(&self, at: &Location<'_>, explicit: Option<u64>) -> u64 {
        let key = match explicit {
            None => key::site(self.seed, at),
            Some(id) => key::explicit(self.seed, at, id),
        };
        #[cfg(debug_assertions)]
        self.first(key, at, explicit);
        key
    }

    /// Shared bind-and-nest body for parent nodes (`Node::show` and
    /// `Next::nest`): binds the parent node out of line and runs `children`
    /// in a nested [`Ui`] inheriting the active [`Look`] and Build reader.
    #[inline(always)]
    fn show_nested<P: PartialEq + Send + 'static, B: Body>(
        &mut self,
        site: Site,
        spec: MountSpec,
        props: P,
        make: impl FnOnce() -> B,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        let node = self.bind(site.key, site.at, spec, props, make, site.data)?;
        let mut nested = Ui::nested(self.kids.nest(node), self.rd, self.look);
        children(&mut nested);
        Some(node)
    }

    /// Shared three-node mount for [`Scroll`] (`Node::show` and
    /// `Next::scroll`): `ScrollFrame`, `ScrollPort` (fixed key `0`) with
    /// `children`, and optional foreground `ScrollBar` (fixed key `1`).
    #[inline(always)]
    fn show_scroll(
        &mut self,
        site: Site,
        scroll: Scroll,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        const PORT_KEY: u64 = 0;
        const BAR_KEY: u64 = 1;

        let look = self.look;
        let rd = self.rd;
        let frame_props = scroll.frame_props();
        let frame = self.bind(
            site.key,
            site.at,
            frame_props.spec(),
            Themed {
                widget: frame_props,
                look,
            },
            ScrollFrameBody::new,
            site.data,
        )?;
        let mut frame_ui = Ui::nested(self.kids.nest(frame), rd, look);
        let port = frame_ui.bind(
            PORT_KEY,
            site.at,
            ScrollPort::spec(),
            scroll.port_props(),
            ScrollPortBody::new,
            ParentData::NONE,
        )?;
        {
            let mut port_ui = Ui::nested(frame_ui.kids.nest(port), rd, look);
            children(&mut port_ui);
        }
        if scroll.scrollbar {
            let _ = frame_ui.bind(
                BAR_KEY,
                site.at,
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
        let site = Site {
            key,
            at,
            data: self.data,
        };
        self.ui.show_nested(site, spec, props, make, children)
    }

    /// [`Ui::scroll`].
    #[inline(always)]
    #[track_caller]
    pub fn scroll(self, scroll: Scroll, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        let at = Location::caller();
        let key = self.key_at(at);
        let site = Site {
            key,
            at,
            data: self.data,
        };
        self.ui.show_scroll(site, scroll, children)
    }

    /// The key of the call at `at`; a debug build stops when the builder
    /// named it already.
    #[inline(always)]
    fn key_at(&self, at: &Location<'_>) -> u64 {
        self.ui.key_at(at, self.key)
    }
}

/// Internal call-site bundle passed into `Ui::show_nested` / `Ui::show_scroll`.
#[derive(Clone, Copy)]
struct Site {
    key: u64,
    at: &'static Location<'static>,
    data: ParentData,
}

/// Layout hints attached to a leaf ([`Hinted`]) or parent ([`Node`]).
///
/// In MT-9 (ADR-056 PR 4), hints carry only an explicit reconcile key and
/// parent flex data (`ParentData`); box-sizing and alignment hints join in
/// PR 8 and PR 9.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Hints {
    key: Option<u64>,
    data: ParentData,
}

impl Hints {
    const NONE: Self = Self {
        key: None,
        data: ParentData::NONE,
    };
}

/// A leaf [`Widget`] carrying layout hints ([`Lay`]), passed to [`Ui::add`].
///
/// Hints are unpacked at [`Ui::add`] rather than stored inside the node's
/// props, so changing a hint never grows props comparisons. Because `Hinted<W>`
/// exposes only hint methods, widget configuration comes first and hints come
/// last:
///
/// ```
/// use kui_widgets::{Button, Lay, Ui};
///
/// fn view(ui: &mut Ui<'_>) {
///     ui.add(Button::new(()).primary().flex(1).key(7));
/// }
/// ```
///
/// Putting a widget method after a hint is a compile error:
///
/// ```compile_fail,E0599
/// use kui_widgets::{Button, Lay, Ui};
///
/// fn view(ui: &mut Ui<'_>) {
///     ui.add(Button::new(()).flex(1).primary());
/// }
/// ```
#[must_use = "pass the hinted widget to `Ui::add`"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hinted<W> {
    widget: W,
    hints: Hints,
}

impl<W> Hinted<W> {
    /// With explicit key `key`, mixed with the [`Ui::add`] call's site.
    #[inline]
    pub const fn key(mut self, key: u64) -> Self {
        self.hints.key = Some(key);
        self
    }

    /// With tight flex weight `weight` in its [`Flex`] parent
    /// ([`ParentData::flex`]).
    #[inline]
    pub const fn flex(mut self, weight: u16) -> Self {
        self.hints.data = ParentData::flex(weight);
        self
    }

    /// With loose flex weight `weight` in its [`Flex`] parent
    /// ([`ParentData::loose`]).
    #[inline]
    pub const fn loose(mut self, weight: u16) -> Self {
        self.hints.data = ParentData::loose(weight);
        self
    }

    /// With parent data `data`.
    #[inline]
    pub const fn data(mut self, data: ParentData) -> Self {
        self.hints.data = data;
        self
    }
}

/// Layout hints on any leaf [`Widget`] (and any [`crate::Component`]),
/// through a blanket extension trait.
///
/// Each method wraps the widget in [`Hinted`], whose methods chain further
/// hints in any order before passing the result to [`Ui::add`]. A widget's own
/// inherent method always wins over a trait method of the same name, and
/// hints come last in a builder chain (see [`Hinted`]).
pub trait Lay: Widget + Sized {
    /// Give this node explicit key `key`, mixed with the [`Ui::add`] call's
    /// site.
    #[inline]
    fn key(self, key: u64) -> Hinted<Self> {
        Hinted {
            widget: self,
            hints: Hints {
                key: Some(key),
                data: ParentData::NONE,
            },
        }
    }

    /// Give this node tight flex weight `weight` in its [`Flex`] parent
    /// ([`ParentData::flex`]).
    #[inline]
    fn flex(self, weight: u16) -> Hinted<Self> {
        Hinted {
            widget: self,
            hints: Hints {
                key: None,
                data: ParentData::flex(weight),
            },
        }
    }

    /// Give this node loose flex weight `weight` in its [`Flex`] parent
    /// ([`ParentData::loose`]).
    #[inline]
    fn loose(self, weight: u16) -> Hinted<Self> {
        Hinted {
            widget: self,
            hints: Hints {
                key: None,
                data: ParentData::loose(weight),
            },
        }
    }

    /// Give this node parent data `data`.
    #[inline]
    fn data(self, data: ParentData) -> Hinted<Self> {
        Hinted {
            widget: self,
            hints: Hints { key: None, data },
        }
    }
}

impl<W: Widget> Lay for W {}

/// What [`Ui::add`] accepts: any [`Widget`] directly, or a [`Hinted`] widget
/// carrying layout hints from [`Lay`].
pub trait IntoNode: sealed::IntoNode {}

impl<W: Widget> IntoNode for W {}
impl<W: Widget> IntoNode for Hinted<W> {}

/// What [`Node::show`] can mount as a parent node. Sealed: each built-in
/// container, [`GridLayout`], [`Surface`], [`ClippedSurface`], [`Scroll`] and
/// [`Clip`] implements it with zero runtime dispatch.
pub trait ParentNode: sealed::ParentNode {}

impl<C: Container> ParentNode for C {}
impl ParentNode for GridLayout {}
impl ParentNode for Surface {}
impl ParentNode for ClippedSurface {}
impl ParentNode for Scroll {}
impl ParentNode for Clip {}

#[expect(
    clippy::inline_always,
    reason = "inlined into `Ui::add` and `Node::show` so call-site keys fold in the view while \
              `Ui::bind` stays out of line"
)]
mod sealed {
    use std::panic::Location;

    use kui_core::layout::ParentData;
    use kui_core::node::{MountSpec, NodeId};

    use super::{Hinted, Site, Ui};
    use crate::clip::{Clip, ClipBody};
    use crate::container::{Container, GridLayout, Laid, LaidGrid};
    use crate::kinds;
    use crate::look::Themed;
    use crate::scroll::Scroll;
    use crate::surface::{ClippedSurface, Surface, SurfaceProps};
    use crate::widget::Widget;

    pub trait IntoNode {
        type Widget: Widget;
        fn into_parts(self) -> (Self::Widget, Option<u64>, ParentData);
    }

    impl<W: Widget> IntoNode for W {
        type Widget = W;
        #[inline(always)]
        fn into_parts(self) -> (W, Option<u64>, ParentData) {
            (self, None, ParentData::NONE)
        }
    }

    impl<W: Widget> IntoNode for Hinted<W> {
        type Widget = W;
        #[inline(always)]
        fn into_parts(self) -> (W, Option<u64>, ParentData) {
            (self.widget, self.hints.key, self.hints.data)
        }
    }

    pub trait ParentNode: Sized {
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId>;
    }

    impl<C: Container> ParentNode for C {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            let spec = MountSpec::new(kinds::CONTAINER);
            ui.show_nested(Site { key, at, data }, spec, self, Laid::<C>::new, children)
        }
    }

    impl ParentNode for GridLayout {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            let spec = MountSpec::new(kinds::CONTAINER);
            ui.show_nested(Site { key, at, data }, spec, self, LaidGrid::new, children)
        }
    }

    #[inline(always)]
    fn show_surface<S: SurfaceProps>(
        surface: S,
        ui: &mut Ui<'_>,
        site: Site,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        let (spec, look) = (surface.spec(), ui.look);
        let props = Themed {
            widget: surface,
            look,
        };
        ui.show_nested(site, spec, props, S::body, children)
    }

    impl ParentNode for Surface {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            show_surface(self, ui, Site { key, at, data }, children)
        }
    }

    impl ParentNode for ClippedSurface {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            show_surface(self, ui, Site { key, at, data }, children)
        }
    }

    impl ParentNode for Scroll {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            ui.show_scroll(Site { key, at, data }, self, children)
        }
    }

    impl ParentNode for Clip {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            ui.show_nested(
                Site { key, at, data },
                Clip::spec(),
                Clip,
                ClipBody::new,
                children,
            )
        }
    }
}

/// Entry point for the fluent [`Node`] parent builders ([`Ui::build`]).
///
/// MT-9/MT-10 transition seam: keeps the new zero-argument/fluent parent
/// builders beside the legacy two-argument [`Ui`] methods until MT-11 deletes
/// [`Next`] and moves these constructors directly onto [`Ui`].
#[must_use = "choose a parent builder (e.g. `.column()`, `.row()`, `.surface(..)`)"]
pub struct ParentBuilder<'u, 'k> {
    ui: &'u mut Ui<'k>,
}

#[expect(
    clippy::inline_always,
    reason = "zero-cost transition proxy into `Node`; disappears in MT-11"
)]
impl<'u, 'k> ParentBuilder<'u, 'k> {
    /// A [`Flex`] column (`Axis::Column`), configured fluently then mounted
    /// with [`Node::show`].
    #[inline(always)]
    pub const fn column(self) -> Node<'u, 'k, Flex> {
        Node::new(self.ui, Flex::column())
    }

    /// A [`Flex`] row (`Axis::Row`), configured fluently then mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn row(self) -> Node<'u, 'k, Flex> {
        Node::new(self.ui, Flex::row())
    }

    /// A [`Stack`], configured fluently then mounted with [`Node::show`].
    #[inline(always)]
    pub const fn stack(self) -> Node<'u, 'k, Stack> {
        Node::new(
            self.ui,
            Stack {
                align: Align2::LEFT_TOP,
                fit: StackFit::Loose,
            },
        )
    }

    /// A [`GridLayout`] over `columns`, configured fluently then mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub fn grid(self, columns: impl Into<Tracks>) -> Node<'u, 'k, GridLayout> {
        Node::new(self.ui, GridLayout::new(columns))
    }

    /// A themed [`Surface`] panel at `elevation`, configured fluently (e.g.
    /// `.padding(..)`, `.clipped()`) then mounted with [`Node::show`].
    #[inline(always)]
    pub const fn surface(self, elevation: Elevation) -> Node<'u, 'k, Surface> {
        Node::new(self.ui, Surface::new(elevation))
    }

    /// A clipped [`Scroll`] viewport backed by `state`, configured fluently
    /// (e.g. `.axes(..)`, `.chassis(..)`, `.scrollbar(..)`) then mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn scroll(self, state: StateId<ScrollState>) -> Node<'u, 'k, Scroll> {
        Node::new(self.ui, Scroll::new(state))
    }

    /// A [`Padding`] container with `insets`, mounted with [`Node::show`].
    #[inline(always)]
    pub const fn padding(self, insets: EdgeInsets) -> Node<'u, 'k, Padding> {
        Node::new(self.ui, Padding { insets })
    }

    /// A [`SizedBox`] container with `sized`'s bounds, mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn sized(self, sized: SizedBox) -> Node<'u, 'k, SizedBox> {
        Node::new(self.ui, sized)
    }

    /// An [`AlignBox`] container placing children by `align`, mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn align(self, align: Align2) -> Node<'u, 'k, AlignBox> {
        Node::new(self.ui, AlignBox { align })
    }

    /// A [`Clip`] container cutting children at its box, mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn clip(self) -> Node<'u, 'k, Clip> {
        Node::new(self.ui, Clip)
    }

    /// Any [`Container`] configuration `container`, mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn container<C: Container>(self, container: C) -> Node<'u, 'k, C> {
        Node::new(self.ui, container)
    }
}

/// A parent node being configured: its own settings, layout hints
/// ([`Self::key`], [`Self::flex`], [`Self::loose`], [`Self::data`]), and
/// finally its children via [`Self::show`].
///
/// Dropping a `Node` without calling [`Self::show`] mounts nothing; the
/// `#[must_use]` attribute catches it under `deny(unused_must_use)`:
///
/// ```compile_fail
/// #![deny(unused_must_use)]
/// use kui_widgets::Ui;
///
/// fn forgotten(ui: &mut Ui<'_>) {
///     ui.build().column().gap(8.0);
/// }
/// ```
///
/// Calling [`Self::show`] consumes the `Node` and mounts the parent:
///
/// ```
/// #![deny(unused_must_use)]
/// use kui_widgets::Ui;
///
/// fn shown(ui: &mut Ui<'_>) {
///     ui.build().column().gap(8.0).stretch().show(|_ui| {});
/// }
/// ```
#[must_use = "it names no node until `.show`"]
pub struct Node<'u, 'k, P> {
    ui: &'u mut Ui<'k>,
    parent: P,
    hints: Hints,
}

impl<'u, 'k, P> Node<'u, 'k, P> {
    #[inline]
    const fn new(ui: &'u mut Ui<'k>, parent: P) -> Self {
        Self {
            ui,
            parent,
            hints: Hints::NONE,
        }
    }

    /// With explicit key `key`, mixed with the [`Self::show`] call's site.
    #[inline]
    pub const fn key(mut self, key: u64) -> Self {
        self.hints.key = Some(key);
        self
    }

    /// With tight flex weight `weight` in its [`Flex`] parent
    /// ([`ParentData::flex`]).
    #[inline]
    pub const fn flex(mut self, weight: u16) -> Self {
        self.hints.data = ParentData::flex(weight);
        self
    }

    /// With loose flex weight `weight` in its [`Flex`] parent
    /// ([`ParentData::loose`]).
    #[inline]
    pub const fn loose(mut self, weight: u16) -> Self {
        self.hints.data = ParentData::loose(weight);
        self
    }

    /// With parent data `data`.
    #[inline]
    pub const fn data(mut self, data: ParentData) -> Self {
        self.hints.data = data;
        self
    }
}

#[expect(
    clippy::inline_always,
    reason = "the naming entry is inlined into the view so its site is a constant there and its \
              key folds (key.rs); `Ui::bind` stays out of line"
)]
impl<P: ParentNode> Node<'_, '_, P> {
    /// Name this parent node at this call site and run `children` to name its
    /// children inside a nested [`Ui`].
    ///
    /// Returns `None` when the node table refused the mount (a debug build
    /// stops there; a release build skips `children`).
    #[inline(always)]
    #[track_caller]
    pub fn show(self, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        let at = Location::caller();
        let key = self.ui.key_at(at, self.hints.key);
        self.parent
            .show_at(self.ui, key, at, self.hints.data, children)
    }
}

impl Node<'_, '_, Flex> {
    /// Gap between adjacent children along the main axis, in logical points.
    #[inline]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.parent.gap = gap;
        self
    }

    /// Placement of children along the main axis.
    #[inline]
    pub const fn main(mut self, main: Main) -> Self {
        self.parent.main = main;
        self
    }

    /// Placement of children across the main axis.
    #[inline]
    pub const fn cross(mut self, cross: Cross) -> Self {
        self.parent.cross = cross;
        self
    }

    /// Extent of the flex container along its main axis.
    #[inline]
    pub const fn main_size(mut self, main_size: MainSize) -> Self {
        self.parent.main_size = main_size;
        self
    }

    /// Stretch children across the main axis (`cross(Cross::Stretch)`).
    #[inline]
    pub const fn stretch(self) -> Self {
        self.cross(Cross::Stretch)
    }

    /// Center children across the main axis (`cross(Cross::Center)`).
    #[inline]
    pub const fn center(self) -> Self {
        self.cross(Cross::Center)
    }

    /// Hug children along the main axis (`main_size(MainSize::Min)`).
    #[inline]
    pub const fn hug(self) -> Self {
        self.main_size(MainSize::Min)
    }
}

impl Node<'_, '_, Stack> {
    /// Where each child sits within the stack.
    #[inline]
    pub const fn align(mut self, align: Align2) -> Self {
        self.parent.align = align;
        self
    }

    /// How the stack constrains its children.
    #[inline]
    pub const fn fit(mut self, fit: StackFit) -> Self {
        self.parent.fit = fit;
        self
    }

    /// Expand children to the stack's bounded maximum (`fit(StackFit::Expand)`).
    #[inline]
    pub const fn expand(self) -> Self {
        self.fit(StackFit::Expand)
    }
}

impl Node<'_, '_, GridLayout> {
    /// Gap between adjacent columns and adjacent rows, in logical points.
    #[inline]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.parent.gap = gap;
        self
    }
}

impl<'u, 'k> Node<'u, 'k, Surface> {
    /// Override the feel's default insets for this surface.
    #[inline]
    pub const fn padding(mut self, insets: EdgeInsets) -> Self {
        self.parent = self.parent.padding(insets);
        self
    }

    /// Clip children inside this surface's rim and rounded corners
    /// ([`ClippedSurface`]).
    #[inline]
    pub const fn clipped(self) -> Node<'u, 'k, ClippedSurface> {
        Node {
            ui: self.ui,
            parent: self.parent.clipped(),
            hints: self.hints,
        }
    }
}

impl Node<'_, '_, ClippedSurface> {
    /// Override the feel's default insets for this clipped surface.
    #[inline]
    pub const fn padding(mut self, insets: EdgeInsets) -> Self {
        self.parent.surface = self.parent.surface.padding(insets);
        self
    }
}

impl Node<'_, '_, Scroll> {
    /// Scroll along `axes`.
    #[inline]
    pub const fn axes(mut self, axes: ScrollAxes) -> Self {
        self.parent = self.parent.axes(axes);
        self
    }

    /// Vertical scrolling only.
    #[inline]
    pub const fn vertical(self) -> Self {
        self.axes(ScrollAxes::Vertical)
    }

    /// Horizontal scrolling only.
    #[inline]
    pub const fn horizontal(self) -> Self {
        self.axes(ScrollAxes::Horizontal)
    }

    /// Both vertical and horizontal scrolling.
    #[inline]
    pub const fn both(self) -> Self {
        self.axes(ScrollAxes::Both)
    }

    /// Draw an [`Elevation`] chassis behind scrolled content and inset the
    /// viewport inside its rim and rounded corners.
    #[inline]
    pub const fn chassis(mut self, elevation: Elevation) -> Self {
        self.parent = self.parent.chassis(elevation);
        self
    }

    /// Enable or disable the foreground scrollbar overlay.
    #[inline]
    pub const fn scrollbar(mut self, show: bool) -> Self {
        self.parent = self.parent.scrollbar(show);
        self
    }
}
