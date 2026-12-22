//! [`Ui`]: the scoped builder a component's view is written with.

use std::panic::Location;
use std::time::Duration;

use kui_core::cells::{Latest, Local, Shared, Words};
use kui_core::layout::{
    Align2, AlignBox, Cross, EdgeInsets, Flex, Main, MainSize, Padding, ParentData, SizedBox,
    Stack, StackFit,
};
use kui_core::node::{MountSpec, NodeError, NodeFlags, NodeId};
use kui_core::overlay::Focus;
use kui_core::phase::{Body, Kids, Lens, LensAt, Memo, Named, Rd, State, StateId, lane};
use kui_text::StyleId;

use crate::button::Click;
use crate::clip::Clip;
use crate::container::{Container, GridLayout, Tracks};
use crate::dialog::{Alert, Sheet, SheetNode};
use crate::focus_scope::FocusScope;
use crate::key;
use crate::kinds;
use crate::look::{Look, Mute, Themed};
use crate::notice::BareCell;
use crate::popup::{HostBody, HostProps, PanelBody, Popover, Popup, PopupState};
use crate::scroll::{
    Scroll, ScrollAt, ScrollAxes, ScrollBar, ScrollBarBody, ScrollFrameBody, ScrollGrip,
    ScrollGripBody, ScrollGripSlotBody, ScrollPort, ScrollPortBody,
};
use crate::surface::{ClippedSurface, Elevation, Surface};
use crate::text::Text;
use crate::tip::{Tip, TipCard};
use crate::toast::{ToastCard, ToastCardBody};
use crate::widget::Widget;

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
/// `.key(..)` on a leaf ([`Lay::key`]) or parent ([`Node::key`]) for one node
/// (a list item's id), [`Self::keyed`] for the nodes of a closure, or
/// [`Self::scope`] for a helper's nodes, seeded by the scope's own call site.
/// A debug build stops at a site reached twice; a release build matches such
/// nodes by position.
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
    /// The Build reader carried by every `Ui`, enabling tracked cell reads
    /// (`Ui::read`, `Ui::state`, `Ui::field`, etc.) without a separate `&Rd`
    /// argument.
    rd: &'k Rd<'k, lane::Build>,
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
    /// A builder over the reconcile `kids` carrying the Build reader `rd`
    /// for tracked cell reads ([`Self::read`], [`Self::latest`],
    /// [`Self::shared`], [`Self::memo`], [`Self::state`], [`Self::field`],
    /// [`Self::field_at`]), naming its widgets with `look` ([`Look::BARE`] for
    /// a view with no themed widget). It ends when it is dropped, unmounting
    /// the children it did not name.
    #[inline]
    #[must_use]
    pub fn new(kids: Kids<'k>, rd: &'k Rd<'k, lane::Build>, look: Look) -> Self {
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

    /// A tracked Build read of a [`Local`] cell: a change re-runs this view.
    ///
    /// The returned reference borrows `cell` for `'c`, not `&self`, so
    /// [`Self::add`] and parent builders may follow while it is still held.
    #[inline]
    #[must_use]
    pub fn read<'c, T>(&self, cell: &'c Local<T>) -> &'c T {
        self.rd.local(cell)
    }

    /// A tracked Build read of a [`Local`] cell's edit count: an edit
    /// re-runs this view, as with [`Self::read`].
    #[inline]
    #[must_use]
    pub(crate) fn revision<T>(&self, cell: &Local<T>) -> u32 {
        self.rd.revision(cell)
    }

    /// A tracked Build read of a [`Latest`] cell as of this frame's drain: a
    /// store re-runs this view.
    #[inline]
    #[must_use]
    pub fn latest<T: Words>(&self, cell: &Latest<T>) -> T {
        self.rd.latest(cell)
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
        self.rd.shared(cell)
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
        self.rd.memo(memo)
    }

    /// Read a [`State`] handle to reach its cells: records no edge of its
    /// own. The returned reference lives for the Build reader's `'k`, not
    /// `&self`.
    #[inline]
    #[must_use]
    pub fn state<S: State>(&self, id: StateId<S>) -> &'k S {
        self.rd.state(id)
    }

    /// Read a [`Lens`]'s field of its state to reach its cells: records no
    /// edge of its own. The returned reference lives for the Build reader's
    /// `'k`, not `&self`.
    #[inline]
    #[must_use]
    pub fn field<S: State, T>(&self, lens: Lens<S, T>) -> &'k T {
        self.rd.field(lens)
    }

    /// Read a [`LensAt`]'s element of its state to reach its cells: records
    /// no edge of its own. The returned reference lives for the Build
    /// reader's `'k`, not `&self`.
    #[inline]
    #[must_use]
    pub fn field_at<S: State, C>(&self, lens: LensAt<S, C>) -> &'k C {
        self.rd.field_at(lens)
    }

    /// The state of type `S` the node being built made at its init: a
    /// component's ([`crate::Component::own`]), in its view and the builders
    /// nested in it, a pop-up's content among them; or a widget body's
    /// ([`kui_core::phase::Body::init`]), in the [`Ui::new`] it runs. A scan
    /// of at most [`kui_core::phase::MAX_OWNED`] ids, by type, allocating
    /// nothing. Read its cells through [`Self::state`].
    ///
    /// # Panics
    ///
    /// When that node has no `S`: a component that does not set
    /// [`crate::Component::OWNS`] or whose `own` makes no `S`, a state the
    /// app removed, or a builder of another node's (a component named in
    /// the owner's view: pass the id in its props).
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn own<S: State>(&self) -> StateId<S> {
        match self.kids.owned(self.rd) {
            Some(id) => id,
            None => missing_owned::<S>(),
        }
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

    /// A [`Flex`] column (`Axis::Column`), configured fluently then mounted
    /// with [`Node::show`].
    #[inline(always)]
    pub const fn column(&mut self) -> Node<'_, 'k, Flex> {
        Node::new(self, Flex::column())
    }

    /// A [`Flex`] row (`Axis::Row`), configured fluently then mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn row(&mut self) -> Node<'_, 'k, Flex> {
        Node::new(self, Flex::row())
    }

    /// A [`Stack`], configured fluently then mounted with [`Node::show`].
    #[inline(always)]
    pub const fn stack(&mut self) -> Node<'_, 'k, Stack> {
        Node::new(self, Stack::new())
    }

    /// A [`GridLayout`] over `columns`, configured fluently then mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub fn grid(&mut self, columns: impl Into<Tracks>) -> Node<'_, 'k, GridLayout> {
        Node::new(self, GridLayout::new(columns))
    }

    /// A themed [`Surface`] panel at `elevation`, configured fluently (e.g.
    /// `.padding(..)`, `.clipped()`) then mounted with [`Node::show`].
    #[inline(always)]
    pub const fn surface(&mut self, elevation: Elevation) -> Node<'_, 'k, Surface> {
        Node::new(self, Surface::new(elevation))
    }

    /// A clipped [`Scroll`] viewport backed by `state`, configured fluently
    /// (e.g. `.axes(..)`, `.chassis(..)`, `.scrollbar(..)`) then mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn scroll<A: ScrollAt>(&mut self, state: A) -> Node<'_, 'k, Scroll<A>> {
        Node::new(self, Scroll::new(state))
    }

    /// A [`Padding`] container with `insets`, mounted with [`Node::show`].
    #[inline(always)]
    pub const fn padding(&mut self, insets: EdgeInsets) -> Node<'_, 'k, Padding> {
        Node::new(self, Padding { insets })
    }

    /// A [`SizedBox`] container with `sized`'s bounds, mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn sized(&mut self, sized: SizedBox) -> Node<'_, 'k, SizedBox> {
        Node::new(self, sized)
    }

    /// An [`AlignBox`] container placing children by `align`, mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn align(&mut self, align: Align2) -> Node<'_, 'k, AlignBox> {
        Node::new(self, AlignBox { align })
    }

    /// A [`Clip`] container cutting children at its box, mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn clip(&mut self) -> Node<'_, 'k, Clip> {
        Node::new(self, Clip)
    }

    /// Any [`Container`] configuration `container`, mounted with
    /// [`Node::show`].
    #[inline(always)]
    pub const fn container<C: Container>(&mut self, container: C) -> Node<'_, 'k, C> {
        Node::new(self, container)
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
                 its own key (`.key(..)`, `Ui::keyed`), or call the helper that names it through \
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

    /// Shared bind-and-nest body for parent nodes ([`Node::show`]): binds the
    /// parent node out of line and runs `children` in a nested [`Ui`]
    /// inheriting the active [`Look`] and Build reader.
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
        let mut nested = Ui::new(self.kids.nest(node), self.rd, self.look);
        children(&mut nested);
        Some(node)
    }

    /// Declare `popup` while `state` is open, its content named by
    /// [`PopupNode::show`] or [`PopupNode::add`]: a root of its own in the
    /// window's overlay band, owned by this view's node and keyed by this
    /// call's site, the container it is declared in and `state`'s
    /// generation, so an opening after a close mounts fresh beside the one
    /// still leaving. A pop-up this view stops declaring (its state closed)
    /// leaves with its exit.
    ///
    /// - The view reads `state` tracked ([`Self::read`]): one that copies
    ///   it untracked never sees it open.
    /// - Its content is stacked in its panel at the panel's origin: two
    ///   children overlap unless a column or row holds them.
    /// - Its panel draws nothing: the content brings its own surface.
    /// - It is kept among the pop-ups of this view's node, by the
    ///   container it is declared in: a call reached in each row of a list,
    ///   each row its own container, declares one pop-up a row. A call
    ///   reached twice in one container keys each by its own id
    ///   ([`PopupNode::key`]), as does a pop-up that must stay open while
    ///   its declaration moves to another container: an id stands for the
    ///   container. A container that remounts declares its pop-up afresh.
    /// - So a pop-up with no id follows its container's node, not the
    ///   row's data: rows keyed by position keep their nodes when the data
    ///   reorders, and an open pop-up then leaves one row and enters on
    ///   another, giving back a focus inside it. Key each row's container
    ///   by the row's identity, or the pop-up by an id.
    /// - A dismissed pop-up stays closed, by its key, while the view goes
    ///   on declaring it: one with no id whose container remounts has a new
    ///   key, so it opens again unless its state was closed first; one with
    ///   an id stays closed.
    /// - One with an id stays open across a move only while its anchor
    ///   does: a container replaced under its key by one of another type
    ///   unmounts first, and with it the anchor, which dismisses it.
    ///
    /// Its `on_dismiss`, [`PopupState::closer`] of the state's field,
    /// closes the opening it was asked for and never a newer one
    /// ([`PopupState::dismissed`]):
    ///
    /// ```
    /// use kui_core::cells::Local;
    /// use kui_core::phase::{Action, Marks, StateId};
    /// use kui_text::StyleId;
    /// use kui_widgets::popup::Anchor;
    /// use kui_widgets::{Button, Popup, PopupState, Ui};
    ///
    /// kui_core::state! {
    ///     struct Page {
    ///         menu: Local<PopupState>,
    ///     }
    /// }
    ///
    /// fn toggle(page: &mut Page, marks: &mut Marks) {
    ///     page.menu.edit(marks, PopupState::toggle);
    /// }
    ///
    /// fn pick(page: &mut Page, marks: &mut Marks) {
    ///     page.menu.edit(marks, PopupState::close);
    /// }
    ///
    /// fn view(ui: &mut Ui<'_>, st: StateId<Page>, style: StyleId) {
    ///     let menu = *ui.read(&ui.state(st).menu);
    ///     let Some(anchor) = ui.add(Button::labeled("Edit", style, Action::on(st, toggle)))
    ///     else {
    ///         return;
    ///     };
    ///     let popup = Popup::menu(Anchor::node(anchor), PopupState::closer(Page::menu(st)));
    ///     ui.popup(&menu, popup).show(|ui| {
    ///         ui.column().show(|ui| {
    ///             ui.add(Button::labeled("Cut", style, Action::on(st, pick)));
    ///             ui.add(Button::labeled("Copy", style, Action::on(st, pick)));
    ///         });
    ///     });
    /// }
    /// ```
    #[inline(always)]
    #[track_caller]
    pub fn popup<S, M, E>(
        &mut self,
        state: &PopupState,
        popup: Popup<S, M, E>,
    ) -> PopupNode<'_, 'k, S, M, E> {
        PopupNode {
            ui: self,
            at: Location::caller(),
            id: None,
            open: state.is_open().then_some(state.generation()),
            popup,
        }
    }

    /// The card a popover's content sits on ([`Popover`]), its content
    /// named with [`Node::show`]: inside the content of a
    /// [`Popup::popover`].
    #[inline(always)]
    pub const fn popover(&mut self, popover: Popover) -> Node<'_, 'k, Popover> {
        Node::new(self, popover)
    }

    /// A tooltip around the control [`Node::show`] names ([`Tip`]):
    /// `text` in `style`, shown below it once the pointer has rested on it.
    /// The window's [`crate::TipHost`] (an [`crate::AppRoot`]'s) shows it.
    #[inline(always)]
    pub fn tip(&mut self, text: impl Into<Text>, style: StyleId) -> Node<'_, 'k, Tip> {
        Node::new(self, Tip::new(text, style))
    }

    /// A tooltip's card, its text named with [`Node::show`].
    #[inline(always)]
    pub(crate) const fn tip_card(&mut self, card: TipCard) -> Node<'_, 'k, TipCard> {
        Node::new(self, card)
    }

    /// A bare notice's cell, its row named with [`Node::show`].
    #[inline(always)]
    pub(crate) const fn bare_cell(&mut self, cell: BareCell) -> Node<'_, 'k, BareCell> {
        Node::new(self, cell)
    }

    /// A toast's card, its notice named with [`Node::show`].
    #[inline(always)]
    pub(crate) const fn toast_card<H>(&mut self, card: ToastCard<H>) -> Node<'_, 'k, ToastCard<H>> {
        Node::new(self, card)
    }

    /// Declare `sheet` while `state` is open ([`Sheet`]): its title, the
    /// content [`SheetNode::show`] names, and its buttons, on a card at the
    /// window's centre. Keyed as [`Self::popup`] keys a pop-up, by this
    /// call's site.
    #[inline(always)]
    #[track_caller]
    pub fn sheet<S: Send + 'static, M: Copy + PartialEq + Send + 'static, C: Click>(
        &mut self,
        state: &PopupState,
        sheet: Sheet<S, M, C>,
    ) -> SheetNode<'_, 'k, S, M, C> {
        sheet.declare(self, state)
    }

    /// Declare `alert` while `state` is open ([`Alert`]): its title,
    /// message and buttons on a card at the window's centre. Keyed as
    /// [`Self::popup`] keys a pop-up, by this call's site. Its root; `None`
    /// while `state` is closed, or when it is latched closed or refused.
    #[inline(always)]
    #[track_caller]
    pub fn alert<S: Send + 'static, M: Copy + PartialEq + Send + 'static, C: Click, O: Click>(
        &mut self,
        state: &PopupState,
        alert: Alert<S, M, C, O>,
    ) -> Option<NodeId> {
        alert.declare(self, state)
    }

    /// Children that are one Tab stop together, the arrow keys moving among
    /// them ([`FocusScope`]): a toolbar, a group of buttons.
    #[inline(always)]
    pub const fn focus_scope(&mut self, scope: FocusScope) -> Node<'_, 'k, FocusScope> {
        Node::new(self, scope)
    }

    /// Give the pop-up whose content this is `node` to focus when it opens,
    /// in place of its first Tab stop: what [`Self::add`] returned for a
    /// field in it, from the content or from a component in it. The last one
    /// named before it opens counts; `None`, and a call outside a pop-up, do
    /// nothing.
    pub fn initial_focus(&mut self, node: Option<NodeId>) {
        if let Some(node) = node {
            self.kids.initial_focus(node);
        }
    }

    /// A Tab order of its own for the container whose children this builder
    /// names: `order` first, as [`Self::add`] returned them, then its other
    /// stops in tree order. Name it in each Build that names the children;
    /// an empty one goes back to the tree's order.
    pub fn tab_order<I: IntoIterator<Item = Option<NodeId>>>(&mut self, order: I)
    where
        I::IntoIter: Clone,
    {
        self.kids.tab_order(order.into_iter().flatten());
    }

    /// The pop-up root of `popup` at generation `generation`, named at
    /// `at` with id `id`, and its panel with `children` in it: the root's
    /// spec under the look's pop-up metrics, `KEYS` when it takes the
    /// focus. `None` when it is latched closed, declared in a leaving
    /// pop-up, or refused. A debug build stops when this builder declared
    /// it already.
    #[inline(never)]
    fn show_popup<S: Send + 'static, M: Copy + PartialEq + Send + 'static, E: Click>(
        &mut self,
        at: &'static Location<'static>,
        (id, generation): (Option<u64>, u32),
        popup: &Popup<S, M, E>,
        children: impl FnOnce(&mut Ui<'_>),
    ) -> Option<NodeId> {
        let key = key::popup(self.seed, at, id, self.kids.parent(), generation);
        #[cfg(debug_assertions)]
        assert!(
            key::seen::first(self.depth, key),
            "the pop-up at {at} was declared twice in one container: key each declaration by \
             its own id (`PopupNode::key`)"
        );
        self.last = (key, Some(at));
        let metrics = self.look.popup_metrics_or_none(self.rd);
        let spec = popup.spec(&metrics);
        let flags = if matches!(spec.focus, Focus::Keep) {
            NodeFlags::NONE
        } else {
            NodeFlags::KEYS
        };
        let mount = MountSpec {
            flags,
            ..MountSpec::new(kinds::POPUP_HOST)
        };
        let props = HostProps {
            on_dismiss: *popup.on_dismiss(),
            generation,
            rules: spec.dismiss,
            modal: spec.modal,
            tab: popup.tab(),
            anchor: spec.anchor.anchor_node(),
            margin: metrics.margin,
            enter: popup.enter().copied(),
            answers: popup.answers(),
        };
        let (root, content) =
            match self
                .kids
                .portal(key, spec, mount, props, HostBody::<S, M, E>::new)
            {
                Ok(Some(named)) => named,
                Ok(None) => return None,
                Err(error) => {
                    refused(at, error);
                    return None;
                }
            };
        let mut ui = Ui::new(content, self.rd, self.look);
        let panel = MountSpec {
            flags: if popup.pressed() {
                NodeFlags::POINTER
            } else {
                NodeFlags::NONE
            },
            ..MountSpec::new(kinds::POPUP_PANEL)
        };
        let site = Site {
            key: 0,
            at,
            data: ParentData::NONE,
        };
        ui.show_nested(site, panel, (), || PanelBody, children);
        Some(root)
    }

    /// Shared three-node mount for [`Scroll`] ([`Node::show`]): `ScrollFrame`,
    /// `ScrollPort` (fixed key `0`) with `children`, and optional foreground
    /// `ScrollBar` (fixed key `1`) with a grip slot and its grip per
    /// scrolling axis.
    #[inline(always)]
    fn show_scroll<A: ScrollAt>(
        &mut self,
        site: Site,
        scroll: Scroll<A>,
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
            ScrollFrameBody::<A>::new,
            site.data,
        )?;
        // The window's key home while it is main ([`Scroll::main`], F-932).
        self.kids.set_key_home(frame, scroll.main);
        let mut frame_ui = Ui::new(self.kids.nest(frame), rd, look);
        let port = frame_ui.bind(
            PORT_KEY,
            site.at,
            ScrollPort::<A>::spec(),
            scroll.port_props(),
            ScrollPortBody::<A>::new,
            ParentData::NONE,
        )?;
        {
            let mut port_ui = Ui::new(frame_ui.kids.nest(port), rd, look);
            children(&mut port_ui);
        }
        if scroll.scrollbar
            && let Some(bar) = frame_ui.bind(
                BAR_KEY,
                site.at,
                ScrollBar::<A>::spec(),
                Themed {
                    widget: scroll.bar_props(),
                    look,
                },
                ScrollBarBody::<A>::new,
                ParentData::NONE,
            )
        {
            // One grip slot per scrolling axis (keys 0 vertical, 1
            // horizontal), each holding its grip (key 0).
            let mut bar_ui = Ui::new(frame_ui.kids.nest(bar), rd, look);
            for (key, grip) in (0_u64..).zip(scroll.grip_props(bar)) {
                let Some(grip) = grip else { continue };
                let Some(slot) = bar_ui.bind(
                    key,
                    site.at,
                    ScrollGrip::<A>::slot_spec(),
                    Themed { widget: grip, look },
                    ScrollGripSlotBody::<A>::new,
                    ParentData::NONE,
                ) else {
                    continue;
                };
                let mut slot_ui = Ui::new(bar_ui.kids.nest(slot), rd, look);
                let _ = slot_ui.bind(
                    0,
                    site.at,
                    ScrollGrip::<A>::grip_spec(),
                    Themed { widget: grip, look },
                    ScrollGripBody::<A>::new,
                    ParentData::NONE,
                );
            }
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
/// mount ([`kui_core::node::NodeFlags::AT_MOUNT`]: `OVERLAY`, the
/// segment's `ORIGIN` and `PAINTS`, `FOCUS_SCOPE` and `IN_SCOPE`) than the
/// node's: the node keeps its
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

/// Internal call-site bundle passed into `Ui::show_nested` / `Ui::show_scroll`.
#[derive(Clone, Copy)]
struct Site {
    key: u64,
    at: &'static Location<'static>,
    data: ParentData,
}

/// A pop-up being declared ([`Ui::popup`]): [`Self::show`] or
/// [`Self::add`] names its content, in its panel.
#[must_use]
pub struct PopupNode<'u, 'k, S, M, E = ()> {
    ui: &'u mut Ui<'k>,
    at: &'static Location<'static>,
    /// The id it is keyed by ([`Self::key`]).
    id: Option<u64>,
    /// Its state's generation while it is open.
    open: Option<u32>,
    popup: Popup<S, M, E>,
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static, E: Click> PopupNode<'_, '_, S, M, E> {
    /// Keyed by `id` beside its call site and its state's generation, in
    /// place of the container it is declared in: a call reached twice in
    /// one container gives each its own id, and a pop-up keyed by an id
    /// stays open when its declaration moves to another container
    /// ([`Ui::popup`]). The ids are the app's, unique among the view's
    /// pop-ups at one site.
    #[inline]
    pub const fn key(mut self, id: u64) -> Self {
        self.id = Some(id);
        self
    }

    /// Its content, named by `children` in its panel, while its state is
    /// open. Its root; `None` when its state is closed, or it is latched
    /// closed, declared in a leaving pop-up, or refused.
    pub fn show(self, children: impl FnOnce(&mut Ui<'_>)) -> Option<NodeId> {
        let generation = self.open?;
        self.ui
            .show_popup(self.at, (self.id, generation), &self.popup, children)
    }

    /// Its content, one widget or component ([`Self::show`]).
    #[expect(
        clippy::should_implement_trait,
        reason = "the builder's verb, as `Ui::add`: it takes the node by value and is no sum"
    )]
    pub fn add<N: IntoNode>(self, node: N) -> Option<NodeId> {
        self.show(|ui| {
            ui.add(node);
        })
    }
}

/// Layout hints attached to a leaf ([`Hinted`]) or parent ([`Node`]).
///
/// Hints carry an explicit reconcile key and the parent data
/// ([`ParentData`]) the parent reads.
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

    /// With tight flex weight `weight` in its [`Flex`] parent, keeping the
    /// other parent-data fields ([`ParentData::with_flex`]).
    #[inline]
    pub const fn flex(mut self, weight: u16) -> Self {
        self.hints.data = self.hints.data.with_flex(weight);
        self
    }

    /// With loose flex weight `weight` in its [`Flex`] parent, keeping the
    /// other parent-data fields ([`ParentData::with_loose`]).
    #[inline]
    pub const fn loose(mut self, weight: u16) -> Self {
        self.hints.data = self.hints.data.with_loose(weight);
        self
    }

    /// With parent data `data`, replacing every parent-data field an
    /// earlier hint set (so `.data(..)` goes before `.flex(..)`).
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
/// hints before passing the result to [`Ui::add`]: `key`, `flex` and `loose`
/// in any order, `data` first (it replaces every parent-data field). Hints
/// come last in a builder chain (see [`Hinted`]). Do not name a widget's own
/// method `key`, `flex`, `loose` or `data`: one that takes `self` by value
/// hides the hint, and one that takes `&self` is hidden by it on an owned
/// widget.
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

/// What [`Node::show`] can mount as a parent node.
///
/// Any [`Container`] (the built-in ones and an app's own, through
/// [`Ui::container`]), and [`GridLayout`], [`Surface`], [`ClippedSurface`],
/// [`Scroll`], [`Clip`], [`FocusScope`] and [`Popover`], each with zero
/// runtime dispatch. Sealed beyond those.
pub trait ParentNode: sealed::ParentNode {}

impl<C: Container> ParentNode for C {}
impl ParentNode for GridLayout {}
impl ParentNode for Surface {}
impl ParentNode for ClippedSurface {}
impl<A: ScrollAt> ParentNode for Scroll<A> {}
impl ParentNode for Clip {}
impl ParentNode for FocusScope {}
impl ParentNode for Popover {}
impl ParentNode for Tip {}
impl ParentNode for TipCard {}
impl ParentNode for BareCell {}
impl<H: 'static> ParentNode for ToastCard<H> where ToastCardBody<H>: Body {}

#[expect(
    clippy::inline_always,
    reason = "inlined into `Ui::add` and `Node::show` so call-site keys fold in the view while \
              `Ui::bind` stays out of line"
)]
mod sealed {
    use std::panic::Location;

    use kui_core::layout::ParentData;
    use kui_core::node::{MountSpec, NodeId};
    use kui_core::phase::Body;

    use super::{Hinted, Site, Ui};
    use crate::clip::{Clip, ClipBody};
    use crate::container::{Container, GridLayout, Laid, LaidGrid};
    use crate::focus_scope::{FocusScope, FocusScopeBody};
    use crate::kinds;
    use crate::look::Themed;
    use crate::notice::{BareCell, BareCellBody};
    use crate::popup::{Popover, PopoverBody};
    use crate::scroll::{Scroll, ScrollAt};
    use crate::surface::{ClippedSurface, Surface, SurfaceProps};
    use crate::tip::{Tip, TipBody, TipCard, TipCardBody};
    use crate::toast::{ToastCard, ToastCardBody};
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

    impl<A: ScrollAt> ParentNode for Scroll<A> {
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

    impl ParentNode for FocusScope {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            let site = Site { key, at, data };
            ui.show_nested(site, self.spec(), self, || FocusScopeBody, children)
        }
    }

    impl ParentNode for Popover {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            let props = Themed {
                widget: self,
                look: ui.look,
            };
            let site = Site { key, at, data };
            ui.show_nested(site, Self::spec(), props, || PopoverBody, children)
        }
    }

    impl ParentNode for Tip {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            let site = Site { key, at, data };
            ui.show_nested(site, Self::spec(), self, TipBody::default, children)
        }
    }

    impl ParentNode for TipCard {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            let props = Themed {
                widget: self,
                look: ui.look,
            };
            let site = Site { key, at, data };
            ui.show_nested(site, Self::spec(), props, || TipCardBody, children)
        }
    }

    impl ParentNode for BareCell {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            let props = Themed {
                widget: self,
                look: ui.look,
            };
            let site = Site { key, at, data };
            ui.show_nested(site, Self::spec(), props, || BareCellBody, children)
        }
    }

    impl<H: 'static> ParentNode for ToastCard<H>
    where
        ToastCardBody<H>: Body,
    {
        #[inline(always)]
        fn show_at(
            self,
            ui: &mut Ui<'_>,
            key: u64,
            at: &'static Location<'static>,
            data: ParentData,
            children: impl FnOnce(&mut Ui<'_>),
        ) -> Option<NodeId> {
            let spec = self.spec();
            let props = Themed {
                widget: self,
                look: ui.look,
            };
            let site = Site { key, at, data };
            ui.show_nested(site, spec, props, ToastCardBody::new, children)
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
///     ui.column().gap(8.0);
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
///     ui.column().gap(8.0).stretch().show(|_ui| {});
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

    /// With tight flex weight `weight` in its [`Flex`] parent, keeping the
    /// other parent-data fields ([`ParentData::with_flex`]).
    #[inline]
    pub const fn flex(mut self, weight: u16) -> Self {
        self.hints.data = self.hints.data.with_flex(weight);
        self
    }

    /// With loose flex weight `weight` in its [`Flex`] parent, keeping the
    /// other parent-data fields ([`ParentData::with_loose`]).
    #[inline]
    pub const fn loose(mut self, weight: u16) -> Self {
        self.hints.data = self.hints.data.with_loose(weight);
        self
    }

    /// With parent data `data`, replacing every parent-data field an
    /// earlier hint set (so `.data(..)` goes before `.flex(..)`).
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

impl Node<'_, '_, Tip> {
    /// It shows `delay` after the pointer enters, in place of
    /// [`crate::TIP_DELAY`]; zero shows it at once when the pointer moved
    /// onto it (an enter a scroll or a layout caused waits at least
    /// [`crate::TIP_DELAY`]).
    #[inline]
    pub const fn delay(mut self, delay: Duration) -> Self {
        self.parent.delay = delay;
        self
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

impl<A: ScrollAt> Node<'_, '_, Scroll<A>> {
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

    /// Whether the keys nothing inside took scroll it
    /// ([`Scroll::scroll_keys`]); on by default.
    #[inline]
    pub const fn scroll_keys(mut self, on: bool) -> Self {
        self.parent = self.parent.scroll_keys(on);
        self
    }

    /// Whether the scroll takes the key focus itself
    /// ([`Scroll::focusable`]); off by default.
    #[inline]
    pub const fn focusable(mut self, on: bool) -> Self {
        self.parent = self.parent.focusable(on);
        self
    }

    /// Make it the window's main scroll ([`Scroll::main`]): while nothing
    /// has the key focus, its keys scroll it. The last main scroll built
    /// hears them; when it unmounts, sleeps or goes under a sheet, the one
    /// built before it hears them again.
    #[inline]
    pub const fn main(mut self) -> Self {
        self.parent = self.parent.main();
        self
    }
}

/// [`Ui::own`] found no `S`: out of line, so the lookup stays small.
#[cold]
#[inline(never)]
#[track_caller]
fn missing_owned<S>() -> ! {
    panic!(
        "Ui::own::<{}>(): the component has no such state (set Component::OWNS and make it in \
         Component::own; or it was removed; or this builder is another node's: pass the id in \
         its props)",
        std::any::type_name::<S>()
    )
}
