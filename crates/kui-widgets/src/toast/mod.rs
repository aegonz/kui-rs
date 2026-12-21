//! Toasts: short messages that float in a corner of the window and go by
//! themselves. [`Toasts`] is the list, plain data in the app's state;
//! [`ToastHost`] shows it.
//!
//! A toast is a [`Notice`]'s content ([`Notice::bare`]) on a floating
//! [`Part::POPOVER`] card. The host keeps every toast's clock on one of
//! the window's deadlines and declares the one pop-up that holds them
//! ([`Popup::toasts`]).

use std::collections::VecDeque;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{Event, Handled};
use kui_core::layout::{Constraints, Size, snap};
use kui_core::node::{MountSpec, NodeFlags, NodeId};
use kui_core::overlay::Edge;
use kui_core::phase::{
    Action, ActionCx, Body, BuildCx, EventCx, Lease, Lens, MeasureCx, PaintCx, PlaceCx, Rd, State,
    StateId, lane, lane::Lane,
};
use kui_text::StyleId;

use crate::button::Click;
use crate::feel::{Finish, Part, PartDraw, State as PartState, paint_part};
use crate::kinds;
use crate::look::{Themed, WidgetProps};
use crate::notice::{Notice, bare_height};
use crate::popup::{Dismissed, Popup, PopupState};
use crate::theme::Tone;
use crate::{Text, Ui, Widget};

/// How long a toast without an action shows.
pub const TOAST_LIFE: Duration = Duration::from_secs(5);

/// How long a toast with an action shows: long enough to reach its key.
pub const TOAST_LIFE_WITH_ACTION: Duration = Duration::from_secs(10);

/// The least time a toast has left once the pointer leaves the toasts.
pub const TOAST_AFTER_HOVER: Duration = Duration::from_secs(2);

/// How many toasts show at once, each in a place of its own.
pub const TOAST_PLACES: usize = 3;

/// How many toasts wait for a place; past it the oldest waiting toast
/// without an action is dropped ([`Toasts::dropped`]).
pub const TOAST_WAITING: usize = 8;

/// A toast's width, padding included, within what the window leaves it:
/// every toast is as wide as the others, and as high.
pub const TOAST_WIDTH: f32 = 360.0;

/// The space between two places, in points.
const TOAST_GAP: f32 = 8.0;

/// A toast: a tone, one line of text, at most one action, and how long it
/// shows.
///
/// Plain data: the app pushes it onto its [`Toasts`], and the action is a
/// value `M` the [`ToastHost`] sends to the app's one action.
///
/// It shows for [`TOAST_LIFE`], or [`TOAST_LIFE_WITH_ACTION`] with an
/// action, or until closed ([`Self::stay`]). Every toast has a close key.
/// An error that needs a decision is not a toast: it belongs in a
/// [`Notice`] in the page, or an [`crate::Alert`].
#[derive(Debug, Clone, PartialEq)]
pub struct Toast<M> {
    tone: Tone,
    text: Text,
    action: Option<(Text, M)>,
    key: Option<u64>,
    stay: bool,
}

impl<M> Toast<M> {
    /// A plain toast saying `text`.
    #[must_use]
    pub fn new(text: impl Into<Text>) -> Self {
        Self {
            tone: Tone::Plain,
            text: text.into(),
            action: None,
            key: None,
            stay: false,
        }
    }

    /// Of `tone`: its glyph shows it ([`Notice::bare`]).
    #[must_use]
    pub const fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// With an action: a key labelled `label` that sends `message` to the
    /// host's action and closes the toast.
    #[must_use]
    pub fn action(mut self, label: impl Into<Text>, message: M) -> Self {
        self.action = Some((label.into(), message));
        self
    }

    /// Keyed by `key`: a later toast with the same key takes its place, in
    /// its place, and shows for a whole life again ("3 moved" becomes
    /// "4 moved"), from the frame that shows it. While its action's label
    /// stays the same (or it has none) its keys stay too: a press on one
    /// outlasts the change, and its release acts on the later toast. A
    /// later toast with another action, or none, comes with keys of its
    /// own, so a press on the old action never fires the new one.
    #[must_use]
    pub const fn key(mut self, key: u64) -> Self {
        self.key = Some(key);
        self
    }

    /// It shows until closed.
    #[must_use]
    pub const fn stay(mut self) -> Self {
        self.stay = true;
        self
    }

    /// How long it shows: `None` until closed ([`Self::stay`]).
    #[must_use]
    pub const fn life(&self) -> Option<Duration> {
        if self.stay {
            None
        } else if self.action.is_some() {
            Some(TOAST_LIFE_WITH_ACTION)
        } else {
            Some(TOAST_LIFE)
        }
    }

    /// Its tone.
    #[must_use]
    pub const fn tone_of(&self) -> Tone {
        self.tone
    }

    /// Its text.
    #[must_use]
    pub const fn text(&self) -> &Text {
        &self.text
    }

    /// Its action's label and message, if it has one.
    #[must_use]
    pub const fn action_of(&self) -> Option<&(Text, M)> {
        self.action.as_ref()
    }

    /// Its key ([`Self::key`]), if it has one.
    #[must_use]
    pub const fn key_of(&self) -> Option<u64> {
        self.key
    }
}

/// Which toast this is, among those one [`Toasts`] was given: unique while
/// it shows or waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToastId(u32);

/// A toast, its id, and its card's.
#[derive(Debug, Clone, PartialEq)]
struct Entry<M> {
    id: ToastId,
    /// The card it shows on: its own id's number when it came, kept by a
    /// toast keyed like it that takes its place with an action labelled
    /// the same, or none on both ([`Toast::key`]). The card and its keys
    /// are then not mounted again, a press on a key stays down, and the
    /// keys' props, which name the card, stay equal: only the text runs
    /// again.
    card: u32,
    toast: Toast<M>,
}

impl<M> Entry<M> {
    /// Whether `next`, keyed like it, keeps its card: its action key says
    /// the same, by text, or neither has one.
    fn keeps_card(&self, next: &Toast<M>) -> bool {
        action_label(&self.toast) == action_label(next)
    }
}

/// What `toast`'s action key says, if it has one.
fn action_label<M>(toast: &Toast<M>) -> Option<&str> {
    toast.action.as_ref().map(|(label, _)| label.as_str())
}

/// The toasts a window shows and those waiting: plain data in the app's
/// state, shown by its [`ToastHost`].
///
/// - **[`TOAST_PLACES`] fixed places**, one above the other. A toast takes
///   the free place nearest the corner and **stays there until it goes**:
///   nothing on screen moves for an arrival or when another one goes, so
///   an action key stays under the pointer on its way to it. A gap may
///   show for a while.
/// - **Up to [`TOAST_WAITING`] wait**; the first takes a place as soon as
///   one is free. Past that the oldest waiting toast without an action is
///   dropped (the oldest at all when each has one), and counted
///   ([`Self::dropped`]).
/// - A toast **keyed** like one shown or waiting takes its place
///   ([`Toast::key`]).
///
/// Any reducer may push a toast, one that handles a background result
/// too: the host starts its clock.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, ActionCx, Marks, StateId};
/// use kui_text::StyleId;
/// use kui_widgets::{Toast, ToastHost, Toasts, Ui};
///
/// #[derive(Debug, Clone, Copy, PartialEq)]
/// enum Msg {
///     Undo,
/// }
///
/// kui_core::state! {
///     struct Page {
///         toasts: Local<Toasts<Msg>>,
///     }
/// }
///
/// fn moved(page: &mut Page, marks: &mut Marks) {
///     page.toasts.edit(marks, |toasts| {
///         toasts.push(Toast::new("3 items moved").action("Undo", Msg::Undo));
///     });
/// }
///
/// fn on_msg(_: &mut ActionCx<'_>, _: StateId<Page>, _: (), msg: Msg) {
///     match msg {
///         Msg::Undo => {}
///     }
/// }
///
/// // Once, in the root view.
/// fn view(ui: &mut Ui<'_>, st: StateId<Page>, style: StyleId) {
///     ui.add(ToastHost::new(Page::toasts(st), Action::new(st, (), on_msg), style));
/// }
/// # let _ = (moved, view);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Toasts<M> {
    places: [Option<Entry<M>>; TOAST_PLACES],
    /// The toasts waiting for a place, the first first: none while a
    /// place is free (`settled`).
    waiting: VecDeque<Entry<M>>,
    next: u32,
    dropped: u32,
    /// The pop-up that holds them: open while one shows, a new generation
    /// each time the first one comes.
    stack: PopupState,
}

impl<M> Default for Toasts<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M> Toasts<M> {
    /// No toast.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            places: [None, None, None],
            waiting: VecDeque::new(),
            next: 0,
            dropped: 0,
            stack: PopupState::CLOSED,
        }
    }

    /// Show `toast`: in the place of one keyed like it ([`Toast::key`]),
    /// else in the free place nearest the corner, else after those
    /// waiting. Its id.
    pub fn push(&mut self, toast: Toast<M>) -> ToastId {
        let id = ToastId(self.next);
        self.next = self.next.wrapping_add(1);
        self.put(Entry {
            id,
            card: id.0,
            toast,
        });
        debug_assert!(self.settled(), "a toast waits only while no place is free");
        id
    }

    /// [`Self::push`]'s placing of `entry`.
    fn put(&mut self, mut entry: Entry<M>) {
        if let Some(key) = entry.toast.key {
            let keyed = |slot: &&mut Entry<M>| slot.toast.key == Some(key);
            let same = self.places.iter_mut().flatten().find(keyed);
            if let Some(slot) = same.or_else(|| self.waiting.iter_mut().find(keyed)) {
                if slot.keeps_card(&entry.toast) {
                    entry.card = slot.card;
                }
                *slot = entry;
                return;
            }
        }
        if let Some(place) = self.places.iter_mut().find(|place| place.is_none()) {
            *place = Some(entry);
            self.stack.open();
            return;
        }
        self.waiting.push_back(entry);
        if self.waiting.len() > TOAST_WAITING {
            let plain = self.waiting.iter().position(|e| e.toast.action.is_none());
            let _ = self.waiting.remove(plain.unwrap_or(0));
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// Close toast `id`: its place goes to the first one waiting. Whether
    /// it was there.
    pub fn remove(&mut self, id: ToastId) -> bool {
        if let Some(place) = self
            .places
            .iter_mut()
            .find(|place| place.as_ref().is_some_and(|e| e.id == id))
        {
            *place = self.waiting.pop_front();
            debug_assert!(self.settled(), "a freed place takes the first waiting");
            if self.is_empty() {
                self.stack.close();
            }
            return true;
        }
        if let Some(at) = self.waiting.iter().position(|e| e.id == id) {
            let _ = self.waiting.remove(at);
            return true;
        }
        false
    }

    /// Close every toast, shown and waiting.
    pub fn clear(&mut self) {
        self.places = [None, None, None];
        self.waiting.clear();
        self.stack.close();
    }

    /// The toast shown on card `card`.
    fn on_card(&self, card: u32) -> Option<&Entry<M>> {
        self.places.iter().flatten().find(|e| e.card == card)
    }

    /// Toast `id`, shown or waiting.
    #[must_use]
    pub fn get(&self, id: ToastId) -> Option<&Toast<M>> {
        self.places
            .iter()
            .flatten()
            .chain(&self.waiting)
            .find(|e| e.id == id)
            .map(|e| &e.toast)
    }

    /// The toasts shown: each place, nearest the corner first, with the id
    /// and toast in it.
    pub fn shown(&self) -> impl Iterator<Item = (usize, ToastId, &Toast<M>)> {
        (self.places.iter().enumerate())
            .filter_map(|(place, e)| e.as_ref().map(|e| (place, e.id, &e.toast)))
    }

    /// How many wait for a place.
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// How many were dropped because too many waited, wrapping never:
    /// it stops at `u32::MAX`.
    #[must_use]
    pub const fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Whether none shows and none waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.places.iter().all(Option::is_none) && self.waiting.is_empty()
    }

    /// Whether a toast waits only while every place is full, as every
    /// change keeps it: a place that frees takes the first one waiting.
    fn settled(&self) -> bool {
        self.waiting.is_empty() || self.places.iter().all(Option::is_some)
    }

    /// The pop-up of `generation` was dismissed: every toast goes, unless
    /// that was an earlier stack's.
    fn dismissed(&mut self, generation: u32) {
        if self.stack.generation() == generation && self.stack.is_open() {
            self.clear();
        }
    }
}

/// The window's toasts, shown in a corner (bottom right by default) from
/// the app's [`Toasts`]: add it once to the root view.
///
/// - **Life:** a toast goes when its life ends ([`Toast::life`]), when its
///   action or close key is pressed, or when the app removes it.
/// - **The pointer over any toast** stops every clock; after it leaves,
///   each has what it had left, at least [`TOAST_AFTER_HOVER`].
/// - **A covered window** wakes for none, and while covered no life ends:
///   a toast whose life ended while the window was covered at any moment
///   of it lives a whole life again, so it is seen for one at least.
/// - **Under a sheet or an alert** a toast's end waits: the host is called
///   once the last one is gone (one wake, no frame, for a sheet of any
///   length), and each toast whose time was up lives a whole life again.
/// - **Each toast** shows one whole life from the frame that shows it, a
///   keyed one replaced in every frame too ([`ToastHostBody`]).
/// - **Presses** reach only the toasts: a press between two places, or
///   where no toast is, goes to the page.
/// - Its text is in `style`; a [`Notice`] is one line, so every toast
///   stands as high as the others.
///
/// All its toasts share one of the window's eight deadlines. Only the
/// whole stack fades in and out: a second toast comes without a motion of
/// its own.
///
/// `S` is the state that holds the list and `M` a toast's message; `A`
/// and `Mo` are the state and the message of the action that hears it.
pub struct ToastHost<S, M, A, Mo> {
    toasts: Lens<S, Local<Toasts<M>>>,
    on_action: Action<A, Mo, M>,
    style: StyleId,
    corner: Edge,
}

impl<S, M, A, Mo: Copy> Clone for ToastHost<S, M, A, Mo> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, M, A, Mo: Copy> Copy for ToastHost<S, M, A, Mo> {}

impl<S, M, A, Mo: PartialEq> PartialEq for ToastHost<S, M, A, Mo> {
    fn eq(&self, other: &Self) -> bool {
        self.toasts == other.toasts
            && self.on_action == other.on_action
            && self.style == other.style
            && self.corner == other.corner
    }
}

impl<S, M, A, Mo> std::fmt::Debug for ToastHost<S, M, A, Mo> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToastHost")
            .field("toasts", &self.toasts)
            .field("style", &self.style)
            .field("corner", &self.corner)
            .finish_non_exhaustive()
    }
}

impl<S, M, A, Mo> ToastHost<S, M, A, Mo> {
    /// The host of the toasts `toasts` names, sending an action's message
    /// to `on_action`, their text in `style`, at the bottom right. A card is
    /// as high as an action key in `style`, a one-line style
    /// ([`TextStyle::single_line`](kui_text::TextStyle::single_line)): a
    /// text that wraps passes its card.
    #[must_use]
    pub const fn new(
        toasts: Lens<S, Local<Toasts<M>>>,
        on_action: Action<A, Mo, M>,
        style: StyleId,
    ) -> Self {
        Self {
            toasts,
            on_action,
            style,
            corner: Edge::BottomRight,
        }
    }

    /// In the window's `corner` ([`Popup::toasts`]): a top one stacks its
    /// places downwards, any other upwards.
    #[must_use]
    pub const fn corner(mut self, corner: Edge) -> Self {
        self.corner = corner;
        self
    }
}

impl<S, M, A, Mo> Widget for ToastHost<S, M, A, Mo>
where
    S: State,
    M: Copy + PartialEq + Send + 'static,
    A: Send + 'static,
    Mo: Copy + PartialEq + Send + 'static,
{
    type Body = ToastHostBody<Self>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::TOAST_HOST)
    }

    fn make() -> ToastHostBody<Self> {
        ToastHostBody::new()
    }
}

/// A shown toast's clock in the host.
#[derive(Debug, Clone, Copy)]
struct Clock {
    id: ToastId,
    /// `None`: it shows until closed.
    life: Option<Duration>,
    /// Its life left when it last stopped, or when it started.
    left: Duration,
    /// Running since; `None` while it stops for the pointer, and once its
    /// time was up under a modal pop-up. It may be later than a handler's
    /// `now`: a Build before any dispatch reads the window's making.
    since: Option<Instant>,
    /// Its time was up under a modal pop-up: it lives a whole life again
    /// once the last one is gone.
    owed: bool,
    /// The window's covers and shows when it started
    /// ([`EventCx::covered_epoch`]).
    epoch: u32,
}

impl Clock {
    /// Toast `id`'s clock: a whole life from `now`, in the window's
    /// `epoch`, running unless `paused`.
    fn new(id: ToastId, life: Option<Duration>, now: Instant, epoch: u32, paused: bool) -> Self {
        let mut clock = Self {
            id,
            life,
            left: Duration::ZERO,
            since: None,
            owed: false,
            epoch,
        };
        clock.live(now, epoch, paused);
        clock
    }

    /// When it ends, if it runs.
    fn end(&self) -> Option<Instant> {
        self.since.and_then(|since| since.checked_add(self.left))
    }

    /// A whole life from `now`, in the window's `epoch`: running unless
    /// `paused`.
    fn live(&mut self, now: Instant, epoch: u32, paused: bool) {
        self.owed = false;
        self.epoch = epoch;
        self.left = self.life.unwrap_or(Duration::ZERO);
        self.since = (!paused && self.life.is_some()).then_some(now);
    }
}

/// [`ToastHost`]'s body: each place's clock, and which places the pointer
/// is on. `H` is its host's widget type.
///
/// A new toast's clock starts in the Build that shows it, from the last
/// dispatch's clock sample ([`BuildCx::dispatched_at`]) and in the window's
/// covers and shows then ([`BuildCx::covered_epoch`]): one whole life from
/// that frame. The host's deadline is its handler's ([`EventCx::arm_deadline`]),
/// so the Build asks for a call at the next dispatch ([`BuildCx::hear_next`])
/// only when all four hold:
///
/// 1. the new clock runs: it has a life, and the pointer stops none;
/// 2. the host does not wait for a modal pop-up to go;
/// 3. no call it asked for is still to come;
/// 4. it ends strictly sooner than the deadline the host last asked for,
///    none counting as later than any end, or that deadline has passed
///    with no call: it was refused (every deadline held), and was kept as
///    asked for. The toasts then wait for the host's next dispatch; a
///    Build before that instant asks only for a sooner end, and the first
///    one past it asks again, once a life at most.
///
/// A keyed toast replaced in every frame ("12 of 300 copied") ends later
/// with each replacement and asks for nothing: the armed end comes, the
/// host finds nothing up and arms the new end, one empty wake for each
/// armed end the burst passes. A toast in a place with no clock yet when
/// the host's handler runs (it waited for the place an end freed there, or
/// was pushed before) gets its end armed there, `now` plus its life, and
/// its Build, at or after that, asks for nothing. So a toast arriving
/// alone with nothing armed asks once; replacements, toasts arriving while
/// a sooner end is armed and toasts that waited ask for nothing.
///
/// A debug build stops a node that asks in more than 8 frames in a row,
/// counted by frame, not time. The asks stay below it: lives are exactly
/// 5 s, 10 s or none ([`TOAST_LIFE`], [`TOAST_LIFE_WITH_ACTION`]) and the
/// dispatch's sample never goes back, so a chain of strictly sooner ends
/// has two links at most; nothing armed after the handler, with no pause
/// and no wait for a modal pop-up, means no timed toast was in a place,
/// and the call's handler arms the clock just built. Two cases could still
/// reach it, each under a driver that builds frames only on demand: a
/// handler that pushes after the host's in the very dispatch where the
/// last timed toast ended, nine ends in a row; and the pointer resting on
/// a place while the app pushes a toast there and removes it in turn,
/// nine frames in a row (a toast gone from under the pointer asks, so its
/// clocks run again). A window builds a frame at each wake, which ends the
/// first; the second needs the app's own frame-by-frame churn.
pub struct ToastHostBody<H> {
    clocks: [Option<Clock>; TOAST_PLACES],
    hovered: [bool; TOAST_PLACES],
    /// The clocks stopped for the pointer.
    paused: bool,
    /// A toast's time was up under a modal pop-up: the host waits for the
    /// last one to go ([`Lease::hear_after_modal`]), with no deadline.
    waiting: bool,
    /// A Build asked for a call that has not come yet.
    asked: bool,
    /// The deadline the host last asked for, kept when refused (the
    /// instant tried); `None` after a cancel, a pause for the pointer or a
    /// wait for a modal pop-up.
    armed: Option<Instant>,
    host: PhantomData<fn() -> H>,
}

impl<H> ToastHostBody<H> {
    const fn new() -> Self {
        Self {
            clocks: [None; TOAST_PLACES],
            hovered: [false; TOAST_PLACES],
            paused: false,
            waiting: false,
            asked: false,
            armed: None,
            host: PhantomData,
        }
    }

    /// Whether the pointer is on a toast.
    fn hovering(&self) -> bool {
        self.hovered.iter().any(|&on| on)
    }

    /// The first end of a running clock.
    fn next_end(&self) -> Option<Instant> {
        self.clocks.iter().flatten().filter_map(Clock::end).min()
    }

    /// Stop every clock at `now`, keeping what each has left.
    fn pause(&mut self, now: Instant) {
        self.paused = true;
        for clock in self.clocks.iter_mut().flatten() {
            if let Some(since) = clock.since.take() {
                let ran = now.saturating_duration_since(since);
                clock.left = clock.left.saturating_sub(ran);
            }
        }
    }

    /// Run every stopped clock from `now` again, with at least
    /// [`TOAST_AFTER_HOVER`] left; one whose time was up under a modal
    /// pop-up waits for its call.
    fn resume(&mut self, now: Instant) {
        self.paused = false;
        for clock in self.clocks.iter_mut().flatten() {
            if !clock.owed && clock.life.is_some() && clock.since.is_none() {
                clock.left = clock.left.max(TOAST_AFTER_HOVER);
                clock.since = Some(now);
            }
        }
    }

    /// Whether a Build that made `clock` at `now` asks for a call: the
    /// four rules in the body's doc.
    fn calls_for(&self, clock: &Clock, now: Instant) -> bool {
        let sooner = |end: Instant| self.armed.is_none_or(|armed| end < armed || armed <= now);
        !self.waiting && !self.asked && clock.end().is_some_and(sooner)
    }

    /// The pointer came onto (`on`) or left the toast in `place`, as a
    /// card's handler heard it: the clocks stop or run again, and the
    /// host's deadline follows.
    fn hover(cx: &mut EventCx<'_>, host: NodeId, place: usize, on: bool)
    where
        Self: Body,
    {
        let now = cx.now();
        let lease = cx.lease();
        let Some(body) = lease.body_mut::<Self>(host) else {
            return;
        };
        let Some(slot) = body.hovered.get_mut(place) else {
            return;
        };
        *slot = on;
        let hovering = body.hovering();
        if hovering == body.paused {
            return;
        }
        let at = if hovering {
            body.pause(now);
            None
        } else {
            body.resume(now);
            body.next_end()
        };
        // Waiting for a modal pop-up to go, the host arms nothing.
        if !body.waiting {
            // Refused only with every deadline held: the toasts stay until
            // the host's next dispatch arms again, and the instant tried
            // stays recorded (see the body's doc).
            body.armed = at;
            let _ = lease.arm_deadline(host, at);
        }
    }
}

impl<S, M, A, Mo> ToastHostBody<ToastHost<S, M, A, Mo>>
where
    S: State,
    M: Copy + PartialEq + Send + 'static,
    A: Send + 'static,
    Mo: Copy + PartialEq + Send + 'static,
{
    /// A dispatch the host asked for, or its deadline: end the lives that
    /// are over, and arm the next end.
    fn tick(&mut self, cx: &mut EventCx<'_>) {
        let Some(&Themed { widget: host, .. }) = cx.props::<Themed<ToastHost<S, M, A, Mo>>>()
        else {
            return;
        };
        let (node, now, epoch) = (cx.node(), cx.now(), cx.covered_epoch());
        self.asked = false;
        let hovering = self.hovering();
        // A toast closed by its own key went from under the pointer with no
        // `Leave` behind it.
        if self.paused && !hovering {
            self.resume(now);
        }
        let up = |clock: &Clock| clock.owed || clock.end().is_some_and(|end| end <= now);
        if self.waiting || self.clocks.iter().flatten().any(up) {
            if cx.lease().hear_after_modal(node) {
                // Under a sheet or an alert no life ends: the host hears the
                // first dispatch after the last one goes, and arms nothing,
                // so a sheet of any length costs one wake.
                self.waiting = true;
                for clock in self.clocks.iter_mut().flatten().filter(|c| up(c)) {
                    clock.owed = true;
                    clock.since = None;
                }
                self.armed = None;
                let _ = cx.arm_deadline(None);
                return;
            }
            if std::mem::take(&mut self.waiting) {
                // It is gone: every toast whose time was up lives a whole
                // life again.
                for clock in self.clocks.iter_mut().flatten().filter(|c| up(c)) {
                    clock.live(now, epoch, hovering);
                }
            }
        }
        // While covered no life ends (a driver may build then, and a call
        // come under the same cover as the Build that started a clock).
        let shown = !cx.covered();
        let mut ended = [None; TOAST_PLACES];
        for (slot, end) in self.clocks.iter_mut().zip(&mut ended) {
            let Some(clock) = slot else {
                continue;
            };
            if clock.end().is_none_or(|at| at > now) {
                continue;
            }
            if clock.epoch == epoch && shown {
                *end = Some(clock.id);
                *slot = None;
            } else {
                // The window was covered at some moment of its life, or is
                // now: a whole life again, so it is seen for one.
                clock.live(now, epoch, hovering);
            }
        }
        if ended.iter().any(Option::is_some) {
            let toasts = host.toasts;
            let _ = cx.update(toasts.state(), |state, marks| {
                toasts.get_mut(state).edit(marks, |list| {
                    for id in ended.into_iter().flatten() {
                        let _ = list.remove(id);
                    }
                });
            });
        }
        let mut at = self.next_end();
        // A timed toast in a place with no clock yet (it waited for one
        // freed here, or was pushed before this call): its end is armed
        // now, so its Build, at this dispatch's sample or later, asks for
        // nothing.
        if !self.paused {
            let lease: &Lease<'_> = cx.lease();
            let list = lease
                .state(host.toasts.state())
                .map(|state| host.toasts.get(state));
            for (place, id, toast) in list.into_iter().flat_map(|list| list.get(lease).shown()) {
                if self.clocks[place].is_some_and(|clock| clock.id == id) {
                    continue;
                }
                if let Some(end) = toast.life().and_then(|life| now.checked_add(life)) {
                    at = Some(at.map_or(end, |at| at.min(end)));
                }
            }
        }
        // Refused only with every deadline held: see `hover`.
        self.armed = at;
        let _ = cx.arm_deadline(at);
    }
}

impl<S, M, A, Mo> Body for ToastHostBody<ToastHost<S, M, A, Mo>>
where
    S: State,
    M: Copy + PartialEq + Send + 'static,
    A: Send + 'static,
    Mo: Copy + PartialEq + Send + 'static,
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let props = rd.widget::<ToastHost<S, M, A, Mo>>();
        let (host, look) = (props.widget, props.look);
        let toasts = rd.local(rd.field(host.toasts));
        // A place whose toast changed gets a new clock, started here (see
        // the body's doc). A toast gone from under the pointer (its own key
        // closed it) leaves no `Leave`: the call runs the clocks again.
        let (now, epoch) = (cx.dispatched_at(), cx.covered_epoch());
        let mut ask = false;
        for (place, entry) in toasts.places.iter().enumerate() {
            let old = self.clocks[place];
            if old.map(|clock| clock.id) == entry.as_ref().map(|e| e.id) {
                continue;
            }
            // A toast replaced in its place keeps the pointer: a keyed one
            // shows on the same card, and any other's card stands where the
            // old one did, so the re-test enters it.
            if entry.is_none() {
                ask |= std::mem::take(&mut self.hovered[place]);
            }
            self.clocks[place] = entry.as_ref().map(|e| {
                let clock = Clock::new(e.id, e.toast.life(), now, epoch, self.paused);
                ask |= self.calls_for(&clock, now);
                clock
            });
        }
        // Refused only with too many nodes waiting (a debug build stops
        // there): the new end then comes at the next one the host arms.
        if ask && !self.asked && cx.hear_next() {
            self.asked = true;
        }
        let node = cx.node();
        let mut ui = Ui::new(cx.kids(), rd, look);
        let closed = Action::new(host.toasts.state(), host.toasts, dismissed::<S, M>);
        let corner = host.corner;
        // The place nearest the corner is the column's first at the top,
        // its last anywhere else.
        let top_first = matches!(corner, Edge::Top | Edge::TopLeft | Edge::TopRight);
        ui.popup(&toasts.stack, Popup::toasts(corner, closed))
            .show(|ui| {
                ui.column().gap(TOAST_GAP).hug().show(|ui| {
                    for at in 0..TOAST_PLACES {
                        let place = if top_first { at } else { TOAST_PLACES - 1 - at };
                        show_place(ui, node, host, place, toasts.places[place].as_ref());
                    }
                });
            });
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().min
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Deadline { .. } = event {
            self.tick(cx);
            Handled::Yes
        } else {
            Handled::No
        }
    }
}

/// The place `place` of host `node`: its toast's card, or an empty one as
/// high, which takes no press.
fn show_place<S, M, A, Mo>(
    ui: &mut Ui<'_>,
    node: NodeId,
    host: ToastHost<S, M, A, Mo>,
    place: usize,
    entry: Option<&Entry<M>>,
) where
    S: State,
    M: Copy + PartialEq + Send + 'static,
    A: Send + 'static,
    Mo: Copy + PartialEq + Send + 'static,
{
    let Some(entry) = entry else {
        let card = ToastCard::<ToastHost<S, M, A, Mo>>::empty(place, host.style);
        // Keys past every id: an id is a `u32`.
        ui.toast_card(card)
            .key(u64::MAX - place as u64)
            .show(|_| {});
        return;
    };
    let toast = &entry.toast;
    // A key names its card, not its toast: its release acts on the toast
    // shown on the card then, and its props stay equal through a keyed
    // replacement.
    let click = |act| ToastClick {
        toasts: host.toasts,
        on_action: host.on_action,
        card: entry.card,
        act,
    };
    let notice = Notice::new(toast.tone, toast.text.share(), host.style).bare();
    let card = ToastCard::<ToastHost<S, M, A, Mo>>::of(node, place, host.style);
    // Keyed by the card's number: a toast that takes a freed place gets a
    // card of its own, which the pointer resting there enters afresh, and a
    // press on a key of the toast that went fires nothing on it. One keyed
    // like the toast it replaces, its action labelled the same, keeps that
    // card and its keys.
    ui.toast_card(card).key(u64::from(entry.card)).show(|ui| {
        let close = click(false);
        match &toast.action {
            Some((label, _)) => {
                ui.add(notice.action(label.share(), click(true)).close(close));
            }
            None => {
                ui.add(notice.close(close));
            }
        }
    });
}

/// The stack's dismissal: every toast goes. The preset names no rule that
/// dismisses it, so only its owner closes it.
fn dismissed<S: State, M>(
    cx: &mut ActionCx<'_>,
    st: StateId<S>,
    toasts: Lens<S, Local<Toasts<M>>>,
    heard: Dismissed,
) {
    let _ = cx.update(st, |state, marks| {
        toasts
            .get_mut(state)
            .edit(marks, |list| list.dismissed(heard.generation));
    });
}

/// The action key (`act`) or close key of the toast shown on card `card`:
/// it sends that toast's action's message, if any, then removes it. A card
/// whose toast is already gone (removed earlier in the same frame, or
/// replaced by one with another action) does nothing.
struct ToastClick<S, M, A, Mo> {
    toasts: Lens<S, Local<Toasts<M>>>,
    on_action: Action<A, Mo, M>,
    card: u32,
    act: bool,
}

impl<S, M, A, Mo: Copy> Clone for ToastClick<S, M, A, Mo> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, M, A, Mo: Copy> Copy for ToastClick<S, M, A, Mo> {}

impl<S, M, A, Mo: PartialEq> PartialEq for ToastClick<S, M, A, Mo> {
    fn eq(&self, other: &Self) -> bool {
        self.toasts == other.toasts
            && self.on_action == other.on_action
            && self.card == other.card
            && self.act == other.act
    }
}

impl<S, M, A, Mo> Click for ToastClick<S, M, A, Mo>
where
    S: State,
    M: Copy + PartialEq + Send + 'static,
    A: Send + 'static,
    Mo: Copy + PartialEq + Send + 'static,
{
    fn click(&self, lease: &mut Lease<'_>) {
        let toasts = self.toasts;
        let found = {
            let lease: &Lease<'_> = lease;
            lease
                .state(toasts.state())
                .and_then(|state| toasts.get(state).get(lease).on_card(self.card))
                .map(|e| (e.id, e.toast.action.as_ref().map(|(_, message)| *message)))
        };
        let Some((id, message)) = found else {
            return;
        };
        if self.act
            && let Some(message) = message
        {
            lease.fire(&self.on_action, message);
        }
        let _ = lease.update(toasts.state(), |state, marks| {
            toasts.get_mut(state).edit(marks, |list| list.remove(id))
        });
    }
}

/// A toast's card in place `place` of host `host`: the theme's
/// [`Part::POPOVER`] look and padding around a bare [`Notice`]; empty, as
/// high and drawing nothing. A card takes presses and tells the host when
/// the pointer comes onto it or leaves; an empty one takes nothing. `H` is
/// the host's widget type.
pub(crate) struct ToastCard<H> {
    host: Option<NodeId>,
    place: usize,
    /// The host's text style: the card stands as high as a bare notice in
    /// it, empty or not.
    style: StyleId,
    kind: PhantomData<fn() -> H>,
}

impl<H> Clone for ToastCard<H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<H> Copy for ToastCard<H> {}

impl<H> PartialEq for ToastCard<H> {
    fn eq(&self, other: &Self) -> bool {
        self.host == other.host && self.place == other.place && self.style == other.style
    }
}

impl<H> std::fmt::Debug for ToastCard<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToastCard")
            .field("host", &self.host)
            .field("place", &self.place)
            .field("style", &self.style)
            .finish()
    }
}

impl<H> ToastCard<H> {
    /// The card of a toast in `place` of host `host`, its text in `style`.
    const fn of(host: NodeId, place: usize, style: StyleId) -> Self {
        Self {
            host: Some(host),
            place,
            style,
            kind: PhantomData,
        }
    }

    /// An empty place, as high as a card with text in `style`.
    const fn empty(place: usize, style: StyleId) -> Self {
        Self {
            host: None,
            place,
            style,
            kind: PhantomData,
        }
    }

    /// Its node: the [`Part::POPOVER`] chassis's rows and segment; a
    /// pointer target unless empty.
    pub(crate) const fn spec(&self) -> MountSpec {
        let chassis = Part::POPOVER.chassis();
        MountSpec {
            flags: if self.host.is_some() {
                NodeFlags::POINTER
            } else {
                NodeFlags::NONE
            },
            reserve: chassis.reserve,
            rows: chassis.rows,
            ..MountSpec::new(kinds::TOAST).segment(chassis.segment)
        }
    }
}

/// [`ToastCard`]'s body.
pub(crate) struct ToastCardBody<H>(PhantomData<fn() -> H>);

impl<H> ToastCardBody<H> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

/// The card's padding at `scale`, as `[left, top, right, bottom]` points
/// rounded to whole device pixels.
fn insets<L: Lane, H: 'static>(rd: &Rd<'_, L>, scale: f32) -> [f32; 4] {
    let card = rd.widget::<ToastCard<H>>();
    let insets = card.look.layout(rd, Part::POPOVER).insets;
    [insets.left, insets.top, insets.right, insets.bottom].map(|at| snap(at.max(0.0), scale))
}

impl<H: 'static> Body for ToastCardBody<H>
where
    ToastHostBody<H>: Body,
{
    /// [`TOAST_WIDTH`] wide within what the window leaves it, and as high
    /// as a bare notice in the host's style and its padding, empty or not,
    /// so the places never move. Its notice fills it inside its padding.
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let scale = cx.scale();
        let [left, top, right, bottom] = insets::<_, H>(rd, scale);
        let card = rd.widget::<ToastCard<H>>();
        let notice = bare_height(card.look, rd, cx, card.widget.style);
        let c = cx.constraints();
        let size = c.constrain(Size::new(snap(TOAST_WIDTH, scale), notice + top + bottom));
        let inner = Size::new(
            (size.width - left - right).max(0.0),
            (size.height - top - bottom).max(0.0),
        );
        let tight = Constraints::tight(inner);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let _ = cx.measure(child, tight);
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let [left, top, ..] = insets::<_, H>(rd, cx.scale());
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, left, top);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let card = rd.widget::<ToastCard<H>>();
        if card.widget.host.is_none() {
            return;
        }
        let look = card.look;
        let recipe = look.recipe(rd, Part::POPOVER, Finish::Neutral);
        let size = cx.size();
        let part = PartDraw::new(recipe, PartState::Idle, [0.0, 0.0, size.width, size.height]);
        let _ink = paint_part(cx, look, part);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let on = match event {
            // A press on the card, not on its keys, stays off the page.
            Event::Down { .. } => return Handled::Yes,
            Event::Enter => true,
            Event::Leave => false,
            _ => return Handled::No,
        };
        let Some(&Themed { widget: card, .. }) = cx.props::<Themed<ToastCard<H>>>() else {
            return Handled::No;
        };
        if let Some(host) = card.host {
            ToastHostBody::<H>::hover(cx, host, card.place, on);
        }
        Handled::No
    }
}
