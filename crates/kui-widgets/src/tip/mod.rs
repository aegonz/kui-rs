//! Tooltips: [`Tip`], one node around a control that shows its text after
//! the pointer rests on it, and [`TipHost`], the one host a window keeps
//! for them (an [`crate::AppRoot`] mounts it).
//!
//! A tip draws nothing and keeps nothing but whether the pointer is on it.
//! The host keeps the rest: which tip is waiting, which is shown, when the
//! last one closed. It uses one of the window's eight deadlines for all
//! tips, so a control's own deadline (a held key's repeat, a search
//! field's pause) stays free, and it declares the one tooltip pop-up
//! ([`Popup::tooltip`]).

use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{Event, Handled};
use kui_core::layout::{Constraints, Size, snap};
use kui_core::node::{MountSpec, NodeFlags, NodeId};
use kui_core::phase::{
    Body, BuildCx, EventCx, InitCx, Lease, MeasureCx, PaintCx, PlaceCx, Rd, StateId, lane,
    lane::Lane,
};
use kui_text::StyleId;
use kui_types::Align;

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::{Themed, WidgetProps};
use crate::popup::{Anchor, Popup, PopupState};
use crate::{Label, Text, Ui, Widget};

/// How long the pointer rests on a control before its tip shows.
pub const TIP_DELAY: Duration = Duration::from_millis(500);

/// How soon after a tip closed because the pointer left it another tip
/// shows at once, when the pointer itself moved onto it and no wheel came
/// in between.
pub const TIP_WARM: Duration = Duration::from_millis(300);

/// A tip's card is at most this wide, padding included; its text wraps
/// inside it.
pub const TIP_MAX_WIDTH: f32 = 280.0;

/// A tip's gap from the control, below it (above it when there is no
/// room).
const TIP_GAP: f32 = 6.0;

/// A tooltip around a control, named with [`crate::Ui::tip`]: its text
/// shows on a small card below the control once the pointer has rested on
/// it for [`TIP_DELAY`].
///
/// - **One node, no drawing.** It hears the pointer entering and leaving
///   anything inside it, so a disabled control can have a tip too.
/// - **Invisible to layout.** Its children get its constraints as they
///   are, it takes their size, and it hands on its first child's baseline.
///   Layout hints (`.flex(1)`) go on the tip, which is the row's child.
/// - **It takes the pointer inside its rectangle**, so it is never larger
///   than its control: something lying under it gets no hits there.
/// - **A press, a key, a held button or the window losing key** while it
///   waits means no tip until the pointer leaves and comes back. **A
///   wheel** starts the wait again, so a list scrolling under a resting
///   pointer shows nothing until it rests. An enter that a scroll or a
///   layout caused waits the full delay, at least [`TIP_DELAY`] for a tip
///   whose own delay is shorter.
/// - **Warm:** moving onto another tip within [`TIP_WARM`] after one closed
///   as the pointer left it shows the new one at once.
/// - **Closed** by the pointer leaving, any key, a press, the control
///   moving, a resize and the window going to the background.
/// - **Only while the app is active**, as AppKit's tooltips: none opens
///   while it is not, and one open or waiting as it resigns closes
///   ([`TipHost::set_app_active`], which `kui::App` calls). Within an
///   active app a window that is not key shows them too.
/// - Nested tips: the innermost wins.
/// - Its text is in `style`; declare that style with
///   `max_lines(4)` to keep a long tip to four lines. The card is at most
///   [`TIP_MAX_WIDTH`] wide.
///
/// The window's [`TipHost`] does the waiting: a window on
/// [`crate::AppRoot`] has one. In a window on a plain [`crate::Root`]
/// without one, a debug build stops when the pointer first enters a tip,
/// and a release build shows none.
///
/// The card shows the text and style the tip had when the pointer entered
/// it (a change to them while it waits or shows is seen at the next
/// enter), in the window's own look.
///
/// ```
/// use kui_text::StyleId;
/// use kui_widgets::{Button, Ui};
///
/// fn view(ui: &mut Ui<'_>, style: StyleId) {
///     ui.tip("Refresh now", style).show(|ui| {
///         ui.add(Button::labeled("Refresh", style, ()));
///     });
/// }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Tip {
    /// The text it shows.
    pub(crate) text: Text,
    /// Its text's style.
    pub(crate) style: StyleId,
    /// How long the pointer rests before it shows ([`TIP_DELAY`]); zero
    /// shows it at the enter.
    pub(crate) delay: Duration,
}

impl Tip {
    /// A tip showing `text` in `style` after [`TIP_DELAY`].
    pub(crate) fn new(text: impl Into<Text>, style: StyleId) -> Self {
        Self {
            text: text.into(),
            style,
            delay: TIP_DELAY,
        }
    }

    /// Its node: a pointer target of kind `TIP` that draws nothing.
    pub(crate) const fn spec() -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(kinds::TIP)
        }
    }
}

/// [`Tip`]'s body: whether the pointer is on it.
#[derive(Debug, Default)]
pub(crate) struct TipBody {
    hovered: bool,
}

impl Body for TipBody {
    /// Its children under its own constraints, not loosened; its size is
    /// theirs, its baseline its first child's.
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let mut size = Size::ZERO;
        let mut baseline = None;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let at = cx.measure(child, c);
            if baseline.is_none() {
                baseline = Some(cx.baseline(child));
            }
            size = Size::new(size.width.max(at.width), size.height.max(at.height));
        }
        if let Some(Some(y)) = baseline {
            cx.set_baseline(y);
        }
        c.constrain(size)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match event {
            Event::Enter => {
                self.hovered = true;
                entered(cx);
            }
            Event::Leave => {
                self.hovered = false;
                left(cx);
            }
            _ => {}
        }
        Handled::No
    }
}

/// The window's tooltips, found by type ([`Lease::window_state`]): their
/// host, once its first Build kept it, and whether the app is inactive
/// ([`TipHost::set_app_active`]), which a call before that Build keeps for
/// it. One of the window's [`kui_core::phase::MAX_WINDOW_STATES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Tips {
    host: Option<Host>,
    inactive: bool,
}

/// The window's tooltip host and its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Host {
    host: NodeId,
    st: StateId<TipState>,
}

kui_core::state! {
    /// The host's open flag: its pop-up is declared while it is open.
    struct TipState {
        open: Local<PopupState>,
    }
}

/// Whether the window was told the app is inactive.
fn inactive(lease: &Lease<'_>) -> bool {
    lease
        .window_state::<Tips>()
        .is_some_and(|tips| tips.inactive)
}

/// The window's [`Host`]; `None` in a window without one, where a debug
/// build stops, as it does once the host has unmounted.
fn tips(lease: &Lease<'_>) -> Option<Host> {
    let host = lease.window_state::<Tips>().and_then(|tips| tips.host);
    debug_assert!(
        host.is_some(),
        "a Tip needs its window's TipHost: show the window on an AppRoot (or add a TipHost to its \
         root view)"
    );
    debug_assert!(
        host.is_none_or(|host| lease.body::<TipHostBody>(host.host).is_some()),
        "the window's TipHost unmounted: keep it mounted while the window shows tips"
    );
    host
}

/// A tip heard the pointer enter: it waits, or shows at once (warm, or no
/// delay).
fn entered(cx: &mut EventCx<'_>) {
    let Some(tip) = cx.props::<Tip>() else {
        return;
    };
    let (node, now, by_move) = (cx.node(), cx.now(), cx.hover_by_move());
    let lease = cx.lease();
    // An inactive app opens no tip and starts no wait.
    if inactive(lease) {
        return;
    }
    let Some(Host { host, st }) = tips(lease) else {
        return;
    };
    let input = lease.last_input();
    let Some(body) = lease.body_mut::<TipHostBody>(host) else {
        return;
    };
    // An inner tip's enter, which comes after its outer one's, replaces it.
    body.pending = None;
    let warm = by_move
        && body.left.is_some_and(|left| {
            now.saturating_duration_since(left) <= TIP_WARM
                && input.wheel.is_none_or(|wheel| wheel < left)
        });
    // An enter a scroll or a layout caused waits at least the default, or
    // a list of zero-delay tips scrolling under the pointer would open one
    // on every row.
    let delay = if by_move {
        tip.delay
    } else {
        tip.delay.max(TIP_DELAY)
    };
    if (warm || delay.is_zero()) && !input.button_down {
        body.shown = Some(Shown::of(node, tip, now));
        let _ = lease.arm_deadline(host, None);
        show(lease, st);
        return;
    }
    body.pending = Some(Pending {
        since: now,
        delay,
        shown: Shown::of(node, tip, now),
    });
    // All eight deadlines held, or a delay past the clock's end: no tip this
    // time (shown at once, it would flicker over a moving pointer). A wait
    // this enter replaced (an outer tip's) leaves no deadline armed: its wake
    // would find nothing to do.
    let armed = match now.checked_add(delay) {
        Some(at) => lease.arm_deadline(host, Some(at)),
        None => {
            let _ = lease.arm_deadline(host, None);
            false
        }
    };
    if !armed && let Some(body) = lease.body_mut::<TipHostBody>(host) {
        body.pending = None;
    }
}

/// A tip heard the pointer leave: its wait ends, and its tooltip closes.
///
/// A tip gone in the same walk as its host (a plain Root's view that
/// unmounts both) hears its gone `Leave` after the host went: nothing is
/// left to close, so it reads the window value without [`tips`]'s
/// mounted-host check.
fn left(cx: &mut EventCx<'_>) {
    let (node, now, by_move) = (cx.node(), cx.now(), cx.hover_by_move());
    let lease = cx.lease();
    let Some(Host { host, st }) = lease.window_state::<Tips>().and_then(|tips| tips.host) else {
        return;
    };
    let open = {
        let lease: &Lease<'_> = lease;
        let state = lease.state(st);
        state.map_or_else(PopupState::default, |state| *state.open.get(lease))
    };
    let Some(body) = lease.body_mut::<TipHostBody>(host) else {
        return;
    };
    let waited = body.pending.as_ref().is_some_and(|p| p.shown.tip == node);
    if waited {
        body.pending = None;
    }
    let shown_at = body.shown.as_ref().filter(|s| s.tip == node).map(|s| s.at);
    let shown = shown_at.is_some();
    if shown {
        body.shown = None;
        // Warm only when the pointer itself left the tooltip it showed, and
        // only one shown before this dispatch (one a frame may have drawn).
        body.left =
            (by_move && open.is_open() && shown_at.is_some_and(|at| at < now)).then_some(now);
    }
    if waited {
        let _ = lease.arm_deadline(host, None);
    }
    // Closed already by its own rules (a key, the control moving): nothing
    // to mark.
    if shown && open.is_open() {
        lease.update(st, |state, marks| state.open.edit(marks, PopupState::close));
    }
}

/// Show the host's tooltip as a new opening: one already shown for another
/// tip leaves and this one enters at its own control.
fn show(lease: &mut Lease<'_>, st: StateId<TipState>) {
    lease.update(st, |state, marks| {
        state.open.edit(marks, |open| {
            open.close();
            open.open();
        });
    });
}

/// A tip waiting for its delay: since when, how long, and what it shows.
#[derive(Debug)]
struct Pending {
    since: Instant,
    delay: Duration,
    shown: Shown,
}

/// A tip's node and its text and style as they were at the pointer's
/// enter (a tip's props are its own node's, so the host keeps a copy; the
/// text is shared, not copied), and the dispatch that showed it.
#[derive(Debug)]
struct Shown {
    tip: NodeId,
    text: Text,
    style: StyleId,
    at: Instant,
}

impl Shown {
    fn of(tip: NodeId, props: &Tip, at: Instant) -> Self {
        Self {
            tip,
            text: props.text.share(),
            style: props.style,
            at,
        }
    }
}

/// The window's tooltip host: one leaf with no drawing that keeps every
/// tip's wait on one deadline and declares the one tooltip pop-up.
///
/// [`crate::AppRoot`] mounts it after its view; a window on a plain
/// [`crate::Root`] that shows tips adds it to its root view itself, once,
/// where it stays mounted: tips find the host through the window value its
/// first Build sets, and a host mounted again sets it again. Such a window
/// also registers [`Self::set_app_active`] with its host's reports
/// (kui-app's `SetupCx::on_app_active`), as `kui::App` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TipHost;

impl TipHost {
    /// Tell the window's tooltips whether the app is active. While it is not,
    /// no tip opens and no wait starts, and as it resigns the tip open or
    /// waiting closes and the warm-up ends, as AppKit's tooltips do
    /// (`NSWindow.allowsToolTipsWhenApplicationIsInactive` is NO): once it is
    /// active again, a tip shows only for a new hover. Within an active app, a
    /// window that is not key shows tips as a key one does.
    ///
    /// `kui::App` calls it with the host's reports (kui-app's
    /// `SetupCx::on_app_active`); a window on kui-app alone registers it
    /// itself. The state lives in the window value the host keeps (one of
    /// the window's [`kui_core::phase::MAX_WINDOW_STATES`]), so a call
    /// before the host's first Build holds for it, and a state equal to the
    /// last changes nothing. Only a window that keeps every other value and
    /// no tips yet, so no host to close, can refuse it: a debug build stops
    /// there.
    ///
    /// The resign closes the tip whether a frame has declared it yet or not
    /// (one shown in the dispatch just before, by its deadline or at once):
    /// the host's Build, which declares it, reads the open flag this closes.
    /// It also disarms the deadline of the wait it ends.
    ///
    /// **Cost.** Nothing on a frame or at rest: a tip's enter reads the
    /// state, one look-up among the window's values.
    pub fn set_app_active(lease: &mut Lease<'_>, active: bool) {
        let tips = lease.window_state::<Tips>().copied().unwrap_or_default();
        if tips.inactive != active {
            return;
        }
        // Replacing the host's value never fails: a refusal means no host.
        let kept = lease
            .set_window_state(Tips {
                inactive: !active,
                ..tips
            })
            .is_ok();
        debug_assert!(kept, "the window keeps too many values for its tips");
        let Some(Host { host, st }) = tips.host.filter(|_| !active) else {
            return;
        };
        let Some(body) = lease.body_mut::<TipHostBody>(host) else {
            return;
        };
        let waited = body.pending.take().is_some();
        // The tip shown goes with the open flag, closed below.
        body.shown = None;
        body.left = None;
        if waited {
            let _ = lease.arm_deadline(host, None);
        }
        let open = {
            let lease: &Lease<'_> = lease;
            lease
                .state(st)
                .is_some_and(|state| state.open.get(lease).is_open())
        };
        if open {
            lease.update(st, |state, marks| state.open.edit(marks, PopupState::close));
        }
    }
}

impl Widget for TipHost {
    type Body = TipHostBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::TIP_HOST).init()
    }

    fn make() -> TipHostBody {
        TipHostBody::default()
    }
}

/// [`TipHost`]'s body: the tip waiting, the tip shown, and when the last
/// one closed as the pointer left it.
#[derive(Default)]
pub struct TipHostBody {
    st: Option<StateId<TipState>>,
    /// Whether its Build kept [`Tips`] for the window.
    kept: bool,
    pending: Option<Pending>,
    shown: Option<Shown>,
    left: Option<Instant>,
}

impl Body for TipHostBody {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        self.st = cx.state(|s| TipState {
            open: s.local(PopupState::CLOSED),
        });
    }

    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Some(st) = self.st else {
            return;
        };
        if !self.kept {
            let host = Some(Host {
                host: cx.node(),
                st,
            });
            // The app's state a call before this Build kept.
            let inactive = cx.window_state::<Tips>().is_some_and(|tips| tips.inactive);
            self.kept = cx.set_window_state(Tips { host, inactive }).is_ok();
            debug_assert!(
                self.kept,
                "the window keeps too many values for its TipHost"
            );
        }
        let look = rd.widget::<TipHost>().look;
        let mut ui = Ui::new(cx.kids(), rd, look);
        let open = *ui.read(&ui.state(st).open);
        let Some(shown) = self.shown.as_ref().filter(|_| open.is_open()) else {
            return;
        };
        let closed = PopupState::closer(TipState::open(st));
        let popup = Popup::tooltip(Anchor::node(shown.tip), closed)
            .align(Align::Center)
            .gap(TIP_GAP);
        ui.popup(&open, popup).show(|ui| {
            ui.tip_card(TipCard).show(|ui| {
                ui.add(Label::text(shown.text.share(), shown.style));
            });
        });
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().min
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Deadline { .. } = event else {
            return Handled::No;
        };
        let Some(mut pending) = self.pending.take() else {
            return Handled::Yes;
        };
        let Some(st) = self.st else {
            return Handled::Yes;
        };
        let input = cx.lease().last_input();
        // A press, a key, a held button or the window losing key since the
        // enter: none until the pointer leaves and comes back.
        if input.button_down
            || input.press.is_some_and(|press| press >= pending.since)
            || input.blur.is_some_and(|blur| blur >= pending.since)
        {
            return Handled::Yes;
        }
        // A wheel since: the wait starts again from it.
        if let Some(wheel) = input.wheel.filter(|&wheel| wheel > pending.since) {
            pending.since = wheel;
            let at = wheel.checked_add(pending.delay);
            if at.is_some_and(|at| cx.arm_deadline(Some(at))) {
                self.pending = Some(pending);
            }
            return Handled::Yes;
        }
        // The tip may have gone, or the pointer with it, since the enter.
        let on_it = cx
            .lease()
            .body::<TipBody>(pending.shown.tip)
            .is_some_and(|tip| tip.hovered);
        if on_it {
            self.shown = Some(Shown {
                at: cx.now(),
                ..pending.shown
            });
            show(cx.lease(), st);
        }
        Handled::Yes
    }
}

/// A tooltip's card: the theme's [`Part::TOOLTIP`] look and padding, at
/// most [`TIP_MAX_WIDTH`] wide, its text inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TipCard;

impl TipCard {
    /// Its node: the [`Part::TOOLTIP`] chassis's rows and segment.
    pub(crate) const fn spec() -> MountSpec {
        let chassis = Part::TOOLTIP.chassis();
        MountSpec {
            reserve: chassis.reserve,
            rows: chassis.rows,
            ..MountSpec::new(kinds::TOOLTIP).segment(chassis.segment)
        }
    }
}

/// [`TipCard`]'s body: its text inside its padding, its card behind it.
pub(crate) struct TipCardBody;

/// The card's padding at `scale`, as `[left, top, right, bottom]` points
/// rounded to whole device pixels.
fn insets<L: Lane>(rd: &Rd<'_, L>, card: &Themed<TipCard>, scale: f32) -> [f32; 4] {
    let insets = card.look.layout(rd, Part::TOOLTIP).insets;
    [insets.left, insets.top, insets.right, insets.bottom].map(|at| snap(at.max(0.0), scale))
}

impl Body for TipCardBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let card = rd.widget::<TipCard>();
        let [left, top, right, bottom] = insets(rd, card, cx.scale());
        let (across, down) = (left + right, top + bottom);
        let c = cx.constraints();
        let widest = c.max.width.min(snap(TIP_MAX_WIDTH, cx.scale()));
        let inner = Constraints {
            min: Size::ZERO,
            max: Size::new(
                (widest - across).max(0.0),
                if c.max.height.is_finite() {
                    (c.max.height - down).max(0.0)
                } else {
                    c.max.height
                },
            ),
        };
        let mut size = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let at = cx.measure(child, inner);
            size = Size::new(size.width.max(at.width), size.height.max(at.height));
        }
        c.constrain(Size::new(size.width + across, size.height + down))
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let card = rd.widget::<TipCard>();
        let [left, top, ..] = insets(rd, card, cx.scale());
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, left, top);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let card = rd.widget::<TipCard>();
        let look = card.look;
        let recipe = look.recipe(rd, Part::TOOLTIP, Finish::Neutral);
        let size = cx.size();
        let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
        let _ink = paint_part(cx, look, part);
    }
}
