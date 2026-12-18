//! [`Spinner`] and [`BusyBar`]: something is happening, and nobody knows
//! for how long.
//!
//! Each is one leaf in the overlay band, the layer drawn straight onto the
//! window's drawable, over the retained picture. While its wait is on and
//! shown, its Paint asks for a frame at its next change: the next refresh
//! for the turning spinner, the next device pixel for the bar's moving
//! part. So a step runs that Paint (and the bar's Props) and draws the band
//! again; nothing is built, measured or placed, and the retained picture is
//! not redrawn. A covered window, a figure scrolled out of view or with no
//! room to draw in asks for no frame; one under an opaque pop-up of its own
//! window still does.

mod bar;
mod wait;

use std::marker::PhantomData;
use std::time::Duration;

use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, Rd, lane};
use kui_records::{KindId, Paint};

pub use bar::{BusyBar, BusyBarBody};

use crate::look::WidgetProps;
use crate::segmented::BoolSource;
use crate::theme::Token;
use crate::widget::Widget;
use crate::{kinds, non_negative};

pub(crate) use wait::SHOW_AFTER;
use wait::{Cycle, Pace, Shown, Wait};

/// What turns a [`Spinner`] on: every [`BoolSource`] (the public
/// [`Spinner::active`]'s), and inside the crate "this request is pending"
/// ([`crate::Request`]'s). Read in Paint. A trait in a private module: no
/// app names or implements it.
mod active {
    use kui_core::phase::{Rd, lane};

    use crate::segmented::BoolSource;

    pub trait ActiveSource: Copy + PartialEq + Send + 'static {
        /// Whether the wait is on now: a tracked Paint read.
        fn read_active(self, rd: &Rd<'_, lane::Paint>) -> bool;
    }

    impl<B: BoolSource> ActiveSource for B {
        #[inline]
        fn read_active(self, rd: &Rd<'_, lane::Paint>) -> bool {
            self.read_bool(rd)
        }
    }
}

pub(crate) use active::ActiveSource;

/// The spokes, from the top, clockwise.
const SPOKES: [[f32; 2]; 8] = {
    const D: f32 = std::f32::consts::FRAC_1_SQRT_2;
    [
        [0.0, -1.0],
        [D, -D],
        [1.0, 0.0],
        [D, D],
        [0.0, 1.0],
        [-D, D],
        [-1.0, 0.0],
        [-D, -D],
    ]
};
/// One turn.
const TURN: Duration = Duration::from_secs(1);
/// The strength of the spoke the turn left longest ago.
const FAINT: f32 = 0.2;

/// The spokes' records, reserved at mount so Paint never grows a buffer.
const RESERVE: RecordReserve = RecordReserve::NONE.records(KindId::Line, SPOKES.len() as u32);

/// Eight short lines, the strongest going round once a second: a wait of
/// unknown length.
///
/// **It does not flash.** For the first 300 ms of a wait it draws nothing,
/// and then it fades in over 200 ms. It has no least time on screen: the
/// answer shows in the frame it arrives. [`Self::after`] changes the delay;
/// zero, for a wait the user has just asked for, shows it at once.
///
/// **It costs a frame at every refresh** while it shows, so give the wait
/// an end (a time-out on the request), and use [`Self::stepped`] where it
/// may last for minutes. Switched off ([`Self::active`]), out of view, in a
/// covered window or with no room to draw in (under 8 device pixels across)
/// it costs nothing. Under an opaque pop-up or sheet of its own window it
/// still costs its frames.
///
/// Where motion is reduced (the system's Reduce Motion, the window's
/// [`MotionMode`], [`Mute::MOTION`]) it does not turn: the whole figure
/// fades slowly down and back, so it never looks stuck. A change of the
/// mode shows at its next step: up to about a third of a second while it
/// fades. A feel that is still does not stop it: it says that work goes
/// on, which is information and not an effect.
///
/// **It draws over what comes after it** on the page (pop-ups excepted), as
/// everything in the overlay band does. Put it in the place of the content
/// it waits for or beside it, not in a row that scrolls under a pinned
/// header.
///
/// ```
/// use std::time::Duration;
///
/// use kui_core::cells::Local;
/// use kui_core::phase::StateId;
/// use kui_widgets::{Spinner, Token, Ui};
///
/// kui_core::state! {
///     struct Library {
///         loading: Local<bool>,
///     }
/// }
///
/// fn view(ui: &mut Ui<'_>, library: StateId<Library>) {
///     // Mounted only while it is needed.
///     ui.add(Spinner::new());
///     // Always mounted: the cell turns it on and off, and nothing moves.
///     ui.add(Spinner::new().active(Library::loading(library)));
///     // The answer to a press: at once.
///     ui.add(Spinner::new().size(24.0).ink(Token::Accent).after(Duration::ZERO));
/// }
/// # let _ = view;
/// ```
///
/// [`MotionMode`]: kui_core::anim::MotionMode
/// [`Mute::MOTION`]: crate::Mute::MOTION
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spinner<A = bool> {
    size: f32,
    ink: Token,
    active: A,
    after: Duration,
    stepped: bool,
}

impl Default for Spinner {
    fn default() -> Self {
        Self::new()
    }
}

impl Spinner {
    /// 16 points across, in [`Token::Muted`], shown once the wait has
    /// lasted 300 ms.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            size: 16.0,
            ink: Token::Muted,
            active: true,
            after: SHOW_AFTER,
            stepped: false,
        }
    }
}

impl<A> Spinner<A> {
    /// On while the crate's own `active` says so ([`ActiveSource`]).
    #[must_use]
    pub(crate) fn active_when<B: ActiveSource>(self, active: B) -> Spinner<B> {
        Spinner {
            size: self.size,
            ink: self.ink,
            active,
            after: self.after,
            stepped: self.stepped,
        }
    }
}

impl<A: BoolSource> Spinner<A> {
    /// `size` points across, rounded to an even number of device pixels;
    /// under 8 of them it draws nothing.
    #[must_use]
    pub const fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    /// In `ink`, the spokes fainter than it.
    #[must_use]
    pub const fn ink(mut self, ink: Token) -> Self {
        self.ink = ink;
        self
    }

    /// On while `active` says so: a `bool`, or a lens on a `bool` cell,
    /// which turns it on and off without a Build. Each turn on that a frame
    /// sees starts a new wait, with its delay: off and on again before the
    /// next frame is the same wait, and so is a new source that is on while
    /// it is (a state swapped mid-request), so a spinner already showing does
    /// not flicker. Off, it keeps its place and draws nothing.
    #[must_use]
    pub fn active<B: BoolSource>(self, active: B) -> Spinner<B> {
        Spinner {
            size: self.size,
            ink: self.ink,
            active,
            after: self.after,
            stepped: self.stepped,
        }
    }

    /// Shown once the wait has lasted `delay`. [`Duration::ZERO`] shows it
    /// at once and at full strength: the answer to a press. A delay only
    /// shortens while a wait lasts: a longer one given during the wait
    /// changes nothing, so a figure once shown is never hidden or faded.
    #[must_use]
    pub const fn after(mut self, delay: Duration) -> Self {
        self.after = delay;
        self
    }

    /// Going round in eight steps a second, not at every refresh: for a
    /// wait that may last for minutes. At 120 refreshes a second it costs a
    /// fifteenth.
    #[must_use]
    pub const fn stepped(mut self) -> Self {
        self.stepped = true;
        self
    }
}

impl<A: ActiveSource> Widget for Spinner<A> {
    type Body = SpinnerBody<A>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::WAKES,
            reserve: RESERVE,
            ..MountSpec::new(kinds::SPINNER).segment(SegmentSpec {
                overlay: true,
                root: true,
            })
        }
    }

    fn make() -> Self::Body {
        SpinnerBody {
            wait: Wait::default(),
            widget: PhantomData,
        }
    }
}

/// [`Spinner`]'s body: the wait it stands for.
pub struct SpinnerBody<A> {
    wait: Wait,
    widget: PhantomData<fn() -> A>,
}

impl<A: ActiveSource> Body for SpinnerBody<A> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let scale = cx.scale();
        // An even number of device pixels: the centre is on a pixel's edge.
        let half = (non_negative(rd.widget::<Spinner<A>>().size) * scale * 0.5).round();
        let side = half * 2.0 / scale;
        cx.constraints().constrain(Size::new(side, side))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let props = rd.widget::<Spinner<A>>();
        let look = props.look;
        look.assert_themed();
        let cycle = Cycle {
            period: TURN,
            pace: if props.stepped {
                Pace::Steps(TURN / SPOKES.len() as u32)
            } else {
                Pace::Refresh
            },
        };
        let active = props.active.read_active(rd);
        let side = side(cx);
        let room = side >= LEAST_SIDE;
        if let Some(shown) = self.wait.show(cx, look, active, room, props.after, cycle) {
            spokes(cx, look.paint(props.ink), shown, side);
        }
    }
}

/// The least side the figure is drawn at, in device pixels: below it the
/// spokes' two radii meet, and eight dots in a ring read as a blob.
const LEAST_SIDE: f32 = 8.0;

/// The figure's side, in whole device pixels: the node's shorter one. A
/// hair is added before the floor, as a whole number of pixels may come
/// back from `f32` a hair under (62 at 1.75x is 61.99999).
fn side(cx: &PaintCx<'_>) -> f32 {
    let (room, scale) = (cx.size(), cx.scale());
    (room.width.min(room.height) * scale + 1e-3).floor()
}

/// Draw the figure in the middle of the node.
///
/// Its width and both its radii are whole device pixels, the width an even
/// number of them, so about a centre on a pixel's edge the level and the
/// upright spokes are crisp, and as heavy as the others.
fn spokes(cx: &mut PaintCx<'_>, ink: Paint, shown: Shown, side: f32) {
    let (room, scale) = (cx.size(), cx.scale());
    let width = 2.0 * (side * 0.055).round().max(1.0);
    let outer = ((side - width) * 0.5).floor();
    let inner = (side * 0.28).round().min(outer);
    let centre = [room.width, room.height].map(|span| (span * scale * 0.5).round() / scale);
    let on = |[x, y]: [f32; 2], radius: f32| {
        [
            centre[0] + x * radius / scale,
            centre[1] + y * radius / scale,
        ]
    };
    // How far round the turn is, in spokes.
    let turned = shown
        .at
        .map(|at| at.as_secs_f32() / TURN.as_secs_f32() * SPOKES.len() as f32);
    for (i, spoke) in SPOKES.into_iter().enumerate() {
        let strength = turned.map_or(1.0, |turned| spoke_strength(turned - i as f32));
        cx.draw_line_round(
            on(spoke, inner),
            on(spoke, outer),
            width / scale,
            fainter(ink, shown.strength * strength),
        );
    }
}

/// The strength of a spoke the turn passed `passed` spokes ago, at most one
/// turn ahead of it: full as it is passed, falling evenly for seven
/// spokes, and rising over the last as the turn comes back, so that no
/// spoke ever jumps.
fn spoke_strength(passed: f32) -> f32 {
    let passed = if passed < 0.0 {
        passed + SPOKES.len() as f32
    } else {
        passed
    };
    let last = SPOKES.len() as f32 - 1.0;
    let gone = if passed <= last {
        passed / last
    } else {
        1.0 - (passed - last)
    };
    1.0 - (1.0 - FAINT) * gone
}

/// `ink` at `strength` of its own.
fn fainter(ink: Paint, strength: f32) -> Paint {
    let of = |alpha: u8| (f32::from(alpha) * strength).round() as u8;
    match ink {
        Paint::Palette { slot, alpha } => Paint::Palette {
            slot,
            alpha: of(alpha),
        },
        Paint::Literal(color) => Paint::Literal(color.with_alpha(of(color.a))),
    }
}
