//! The motion gallery's window (`motion_gallery`): one Soft Rubber window
//! that follows the OS light/dark scheme, fits 1280 x 800, and shows every
//! kind of KUI motion, one captioned panel per kind. It judges nothing.
//!
//! - **Curves**: one lane per [`Curve`]; `Play` sends every dot to the other
//!   end over [`TRAVEL`], and again mid-flight sends it back. Each lane is a
//!   [`Lane`] whose dot runs on its own channel: `Play` flips the curves'
//!   end flag, which each lane's Props reads for where its dot rests, and
//!   retargets each lane's track ([`Lease::retarget_track`]). Props moves
//!   the dot by a prop row: no rebuild and no Paint per step.
//! - **Springs**: three [`SpringConfig`]s; `Toggle ends` retargets each
//!   ([`Lease::retarget_spring`]) the same way, keeping its velocity
//!   mid-flight.
//! - **Follow**: a dot that springs after the pointer's x on every move.
//! - **Controls**: a key in each [`Finish`], a [`Toggle`], a disabled key,
//!   and Tab focus across them (the chassis eases, Select and Deselect, the
//!   focus-ring fade). The disabled key's press shows nothing: Soft Rubber
//!   gives the Blocked cue neither a transition nor an effect.
//! - **Cue effects**: per-key [`Button::fx_also`] effects on Activate,
//!   PressIn, Blocked and FocusIn, and one application cue (`Fire` and a
//!   [`Cue::App0`] watcher).
//! - **Ambients**: a drift and a pulse key, mounted only while `Run
//!   ambients` is on, so the window opens idle (unless opened with
//!   `--ambients`, [`opened`]).
//! - **Theme**: the five palettes (a cross-fade) and a still feel; the
//!   checked feel key is the feel the window holds.
//! - **Motion mode**: `Full`, `Calm` and `Off` ([`Themes::set_motion`]).
//! - **Pop-ups**: a key that opens a popover (its enter and exit motions)
//!   holding a caption, a toggle and a Done key, and beside it three keys
//!   with tooltips (the delay, the warm-up from one to the next, a long
//!   tip at once). The window is on a plain [`Root`], so its view adds the
//!   [`TipHost`] itself, and its setup hands the app's active state to it.
//! - **Lone ticks** (`--lone`, [`opened`]): a lane under the ambients whose
//!   dot steps once for each tick its inbox takes ([`LoneTick`]), so each
//!   tick is one small frame.
//!
//! `kui-proofs` may not depend on the `kui` facade, so this is written
//! against kui-app, kui-core and kui-widgets directly.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kui_app::{SetupCx, WindowOptions};
use kui_core::anim::{Activity, Curve, MotionMode, SpringConfig};
use kui_core::cells::Local;
use kui_core::inbox::Inbox;
use kui_core::input::{Event, Handled};
use kui_core::layout::{EdgeInsets, Size, SizedBox};
use kui_core::node::{
    CatalogId, MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve, SegmentSpec,
};
use kui_core::paint::CornerRadii;
use kui_core::phase::{
    Action, ActionCx, Body, BuildCx, Config, EventCx, Lease, Marks, MeasureCx, PaintCx, PropsCx,
    Rd, StateId, Untracked, lane,
};
use kui_records::{KindId, RowIndex, RowKind, RowLocal};
use kui_text::{FontLibrary, StyleId, TextStyle};
use kui_theme_rubber::{RUBBER, THEME};
use kui_theme_trough::{CERAMIC_FIELD, CLOUD, CYAN, GLACIER, PLUM};
use kui_widgets::{
    Ambient, AmbientKind, Anchor, Blend, Button, Click, Component, Cue, EffectRecipe, EffectSet,
    Elevation, Emitter, Feel, FeelId, Finish, FocusScope, Label, Lay, OnToggle, PaletteId, Popover,
    Popup, PopupState, Root, SchemeId, Sprite, State, States, Themes, TipHost, Toggle, Token, Ui,
    Widget, WidgetProps,
};

use crate::showcase::{CLEAR_SLOT, follow_system};

/// A key's label and a panel's title: 13 pt, one line.
const LABEL: StyleId = StyleId::at(0);
/// A caption line and a lane's name: 11 pt, one line.
const CAPTION: StyleId = StyleId::at(1);
/// A tooltip's text: 11 pt, at most four lines.
const TIP: StyleId = StyleId::at(2);

/// The window's text styles, in the order of [`LABEL`], [`CAPTION`] and
/// [`TIP`].
fn styles() -> [TextStyle; 3] {
    [
        TextStyle::default().font_size(13.0).max_lines(1),
        TextStyle::default().font_size(11.0).max_lines(1),
        TextStyle::default().font_size(11.0).max_lines(4),
    ]
}

// ---------------------------------------------------------------------------
// The lanes
// ---------------------------------------------------------------------------

/// The channel a lane's dot moves on: each lane is its own node, so one
/// channel each is enough.
pub const CH_DOT: u16 = 0;
/// A curve lane's travel time, each way.
pub const TRAVEL: Duration = Duration::from_millis(900);
/// A spring lane's span. Springs run in a 1,000-unit space, so their settle
/// threshold (half a device pixel, read as units) stays fine whatever the
/// lane's width.
pub const SPAN: f32 = 1_000.0;
/// The dot's diameter, in points.
const DOT: f32 = 12.0;
/// A curve or spring lane's height.
const LANE_H: f32 = 18.0;
/// The follow strip's height: room for the pointer.
const FOLLOW_H: f32 = 34.0;
/// A lane name's width.
const NAME_W: f32 = 120.0;
/// The lane's node kind, in the first proof catalog (the table stores it
/// and never reads it).
const LANE_KIND: NodeKind = NodeKind::of(CatalogId::proof(0), 0);
/// The track and its two end ticks on the origin row, the dot in its group.
const LANE_RESERVE: RecordReserve = RecordReserve::NONE
    .records(KindId::Quad, 3)
    .records(KindId::Quad, 1);

/// What moves a lane's dot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LaneKind {
    /// A timed [`Curve`] from 0 to 1 over [`TRAVEL`].
    Curve(Curve),
    /// A spring from 0 to [`SPAN`].
    Spring(SpringConfig),
    /// A spring after the pointer's x, in points.
    Follow(SpringConfig),
    /// The lone ticks' lane: a step for each tick ([`LoneState::seq`]),
    /// [`TICK_STEPS`] across, with no motion between.
    Tick(StateId<LoneState>),
}

/// The tick lane's places. Prime, so a refresh's ticks in a burst (2 to 9
/// of them from 240 Hz down to 60 Hz, a tick every 2 ms) never bring the
/// dot back to where it was.
pub const TICK_STEPS: u64 = 61;

impl LaneKind {
    /// The share of the travel kept free past each end, for overshoot: the
    /// overshooting bezier passes its end by about 10 %, the loose spring
    /// by about 41 % (more when it turns mid-flight).
    const fn margin(self) -> f32 {
        match self {
            Self::Curve(_) | Self::Tick(_) => 0.12,
            Self::Spring(_) => 0.5,
            Self::Follow(_) => 0.0,
        }
    }

    /// The far end's value (the near end is 0).
    pub const fn end(self) -> f32 {
        match self {
            Self::Curve(_) | Self::Tick(_) => 1.0,
            Self::Spring(_) => SPAN,
            Self::Follow(_) => 0.0,
        }
    }

    /// The dot's x at `value` in a lane `width` points wide.
    fn x_of(self, width: f32, value: f32) -> f32 {
        let room = (width - DOT).max(0.0);
        match self {
            Self::Follow(_) => value.clamp(0.0, room),
            Self::Curve(_) | Self::Spring(_) | Self::Tick(_) => {
                let (start, travel) = self.travel(width);
                (start + value / self.end() * travel).clamp(0.0, room)
            }
        }
    }

    /// Where the near end's dot sits and how far it travels to the far end.
    fn travel(self, width: f32) -> (f32, f32) {
        let room = (width - DOT).max(0.0);
        let margin = self.margin();
        let travel = room / (1.0 + 2.0 * margin);
        (margin * travel, travel)
    }
}

/// Which key's lanes a lane is among: the end flag its dot rests by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// The curve lanes, sent by `Play`.
    Curves,
    /// The spring lanes, sent by `Toggle ends`.
    Springs,
}

/// Where a curve or spring lane reads its end flag: group `group`'s in
/// state `state` ([`GalleryState::at_end`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ends {
    /// The gallery's state.
    pub state: StateId<GalleryState>,
    /// The lane's group.
    pub group: Group,
}

/// One lane: a dot on a track, moved by its own one-shot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lane {
    /// What moves the dot.
    pub kind: LaneKind,
    /// The end flag a curve or spring lane's dot rests by; `None` on the
    /// follow strip, which rests where the pointer last sent it.
    pub ends: Option<Ends>,
}

impl Widget for Lane {
    type Body = LaneBody;

    fn spec(&self) -> MountSpec {
        let flags = match self.kind {
            LaneKind::Follow(_) => NodeFlags::POINTER,
            LaneKind::Curve(_) | LaneKind::Spring(_) | LaneKind::Tick(_) => NodeFlags::NONE,
        };
        MountSpec {
            flags,
            reserve: LANE_RESERVE,
            rows: 1,
            ..MountSpec::new(LANE_KIND).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        }
    }

    fn make() -> LaneBody {
        LaneBody::new()
    }
}

/// A lane's body: where its dot rests and where it was last drawn.
#[derive(Debug)]
pub struct LaneBody {
    /// The props' kind, kept at Build.
    kind: Option<LaneKind>,
    /// The props' end flag, kept at Build.
    ends: Option<Ends>,
    /// The value the dot rests at when no one-shot runs: its end flag's
    /// end, or on the follow strip where the pointer last sent it.
    target: f32,
    /// The value Props last wrote.
    value: f32,
    /// The velocity Props last read (units per second).
    velocity: f32,
    /// The size Paint last drew at.
    size: Size,
    /// The row Props last wrote.
    written: Option<RowLocal>,
}

impl LaneBody {
    const fn new() -> Self {
        Self {
            kind: None,
            ends: None,
            target: 0.0,
            value: 0.0,
            velocity: 0.0,
            size: Size::ZERO,
            written: None,
        }
    }

    /// The value Props last wrote: 0 to 1 on a curve lane, 0 to [`SPAN`]
    /// on a spring lane, points on the follow strip.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn value(&self) -> f32 {
        self.value
    }

    /// The velocity Props last read, in units per second.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn velocity(&self) -> f32 {
        self.velocity
    }

    /// The lane's kind, once built.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn kind(&self) -> Option<LaneKind> {
        self.kind
    }
}

impl Body for LaneBody {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
        let lane = rd.widget::<Lane>().widget;
        self.kind = Some(lane.kind);
        self.ends = lane.ends;
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let height = match rd.widget::<Lane>().widget.kind {
            LaneKind::Follow(_) => FOLLOW_H,
            LaneKind::Curve(_) | LaneKind::Spring(_) | LaneKind::Tick(_) => LANE_H,
        };
        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            360.0
        };
        c.constrain(Size::new(width, height))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let lane = rd.widget::<Lane>();
        let look = lane.look;
        let size = cx.size();
        // Props places the dot from the size: a resize runs Paint, not Props.
        if !cx.is_recheck() && size != self.size {
            self.size = size;
            cx.request_props();
        }
        let mid = 0.5 * size.height;
        match lane.widget.kind {
            LaneKind::Follow(_) => {
                cx.fill_rrect(
                    [0.0, 0.0, size.width, size.height],
                    CornerRadii::all(0.5 * size.height),
                    look.paint(Token::Bay),
                );
            }
            kind @ (LaneKind::Curve(_) | LaneKind::Spring(_) | LaneKind::Tick(_)) => {
                let (start, travel) = kind.travel(size.width);
                let (near, far) = (start + 0.5 * DOT, start + travel + 0.5 * DOT);
                cx.fill_rrect(
                    [near, mid - 1.0, far, mid + 1.0],
                    CornerRadii::all(1.0),
                    look.paint(Token::Hairline),
                );
                for x in [near, far] {
                    cx.fill_rrect(
                        [x - 1.0, mid - 6.0, x + 1.0, mid + 6.0],
                        CornerRadii::all(1.0),
                        look.paint(Token::Muted),
                    );
                }
            }
        }
        if let Some(row) = cx.row(0) {
            cx.group(row, |cx| {
                cx.fill_rrect_soft(
                    [0.0, mid - 0.5 * DOT, DOT, mid + 0.5 * DOT],
                    CornerRadii::all(0.5 * DOT),
                    look.paint(Token::Accent),
                );
            });
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let Some(kind) = self.kind else {
            return;
        };
        // Read here, the flag's flip re-runs Props: the dot rests at its
        // new end once the key's one-shot has run.
        if let Some(ends) = self.ends {
            let at_end = *rd.local(rd.state(ends.state).at_end(ends.group));
            self.target = if at_end { kind.end() } else { 0.0 };
        }
        if let LaneKind::Tick(lone) = kind {
            let step = *rd.local(&rd.state(lone).seq) % TICK_STEPS;
            self.target = step as f32 / (TICK_STEPS - 1) as f32;
        }
        self.value = cx.anim_value(CH_DOT).unwrap_or(self.target);
        self.velocity = cx.anim_velocity(CH_DOT).unwrap_or(0.0);
        let Some(row) = cx.row(0) else {
            return;
        };
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let next = RowLocal::new(parent, RowKind::Affine)
            .with_translation(kind.x_of(self.size.width, self.value), 0.0);
        if cx.full() || self.written != Some(next) {
            cx.delta().write_row(row, next);
            self.written = Some(next);
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let (Some(LaneKind::Follow(config)), Event::Move { at }) = (self.kind, *event) else {
            return Handled::No;
        };
        let room = (cx.size().width - DOT).max(0.0);
        let to = (at.x - 0.5 * DOT).clamp(0.0, room);
        self.target = to;
        let (node, from) = (cx.node(), self.value);
        cx.lease()
            .retarget_spring(node, CH_DOT, Activity::Essential, from, to, config);
        Handled::Yes
    }
}

/// A key's click that sends group `group`'s lanes to their other ends.
///
/// It flips the group's end flag ([`GalleryState::at_end`]), which each
/// lane's Props reads for where its dot rests, and retargets each lane's
/// dot on its own channel ([`Lease::retarget_track`],
/// [`Lease::retarget_spring`]) from the end it rested at. The core stamps
/// the start at the next sampled frame and keeps a motion still running
/// continuous: a track's value, a spring's value and velocity. The lanes
/// are named by node, with their kinds: no Props can start a one-shot, so
/// the key carries them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SendLanes<const N: usize> {
    /// The lanes, as their row mounted them.
    pub lanes: [Option<NodeId>; N],
    /// Their kinds, in the same order.
    pub kinds: [LaneKind; N],
    /// Their end flag.
    pub ends: Ends,
}

impl<const N: usize> Click for SendLanes<N> {
    fn click(&self, lease: &mut Lease<'_>) {
        let group = self.ends.group;
        let Some(at_end) = lease.update(self.ends.state, |state, marks| {
            state.at_end_mut(group).edit(marks, |at_end| {
                *at_end = !*at_end;
                *at_end
            })
        }) else {
            return;
        };
        for (node, kind) in self.lanes.into_iter().zip(self.kinds) {
            let Some(node) = node else {
                continue;
            };
            let (from, to) = if at_end {
                (0.0, kind.end())
            } else {
                (kind.end(), 0.0)
            };
            let activity = Activity::Decorative;
            let _ = match kind {
                LaneKind::Curve(curve) => {
                    lease.retarget_track(node, CH_DOT, activity, from, to, TRAVEL, curve)
                }
                LaneKind::Spring(config) => {
                    lease.retarget_spring(node, CH_DOT, activity, from, to, config)
                }
                LaneKind::Follow(_) | LaneKind::Tick(_) => false,
            };
        }
    }
}

/// A lane named `name`, keyed `key` among its siblings; its node.
fn lane_row(ui: &mut Ui<'_>, key: u64, name: &'static str, lane: Lane) -> Option<NodeId> {
    let mut node = None;
    ui.row().key(key).gap(8.0).center().show(|ui| {
        ui.sized(SizedBox::width(NAME_W)).show(|ui| {
            ui.add(Label::text(name, CAPTION).ink(Token::Muted));
        });
        node = ui.add(lane.flex(1));
    });
    node
}

// ---------------------------------------------------------------------------
// Effects
// ---------------------------------------------------------------------------

/// A burst on Activate: 24 dots in every direction.
static BURST: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: 24,
        speed: [40.0, 90.0],
        cone: [270.0, 360.0],
        gravity: 60.0,
        drag: 3.0,
        size: [5.0, 1.0],
        fade: Curve::EaseOut,
        token: Token::Accent,
        blend: Blend::Add,
        shape: Sprite::Dot,
    }],
    life_ms: 700,
    anchor: Anchor::Center,
    reach: 60.0,
};
const _: () = assert!(BURST.fits());

/// A ring on PressIn.
static PRESS_RING: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Ring {
        from: 4.0,
        to: 40.0,
        width: [3.0, 0.5],
        ease: Curve::EaseOut,
        fade: Curve::EaseOut,
        token: Token::Accent,
        blend: Blend::Over,
    }],
    life_ms: 500,
    anchor: Anchor::Center,
    reach: 48.0,
};
const _: () = assert!(PRESS_RING.fits());

/// Sparks on Blocked: a disabled key's press.
static SPARKS: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: 16,
        speed: [60.0, 120.0],
        cone: [270.0, 120.0],
        gravity: 120.0,
        drag: 4.0,
        size: [3.0, 1.0],
        fade: Curve::EaseOut,
        token: Token::Danger,
        blend: Blend::Add,
        shape: Sprite::Spark,
    }],
    life_ms: 500,
    anchor: Anchor::Center,
    reach: 64.0,
};
const _: () = assert!(SPARKS.fits());

/// A ring on FocusIn.
static FOCUS_RING: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Ring {
        from: 2.0,
        to: 28.0,
        width: [2.0, 0.5],
        ease: Curve::EaseOut,
        fade: Curve::EaseInOut,
        token: Token::Accent,
        blend: Blend::Over,
    }],
    life_ms: 450,
    anchor: Anchor::Center,
    reach: 32.0,
};
const _: () = assert!(FOCUS_RING.fits());

/// The watcher's burst on [`Cue::App0`]: 40 dots, so a test can tell it.
pub static APP_BURST: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: 40,
        speed: [30.0, 80.0],
        cone: [270.0, 360.0],
        gravity: 0.0,
        drag: 2.0,
        size: [6.0, 1.0],
        fade: Curve::EaseOut,
        token: Token::Success,
        blend: Blend::Add,
        shape: Sprite::Dot,
    }],
    life_ms: 900,
    anchor: Anchor::Center,
    reach: 56.0,
};
const _: () = assert!(APP_BURST.fits());

static BURST_FX: EffectSet = EffectSet::NONE.on(Cue::Activate, &BURST);
const _: () = assert!(BURST_FX.fits());
static PRESS_FX: EffectSet = EffectSet::NONE.on(Cue::PressIn, &PRESS_RING);
const _: () = assert!(PRESS_FX.fits());
static SPARKS_FX: EffectSet = EffectSet::NONE.on(Cue::Blocked, &SPARKS);
const _: () = assert!(SPARKS_FX.fits());
static FOCUS_FX: EffectSet = EffectSet::NONE.on(Cue::FocusIn, &FOCUS_RING);
const _: () = assert!(FOCUS_FX.fits());
static APP_FX: EffectSet = EffectSet::NONE.on(Cue::App0, &APP_BURST);
const _: () = assert!(APP_FX.fits());

/// The drift key's ambient: eight particles rising from its centre every
/// 2 s while it rests or is hovered.
static DRIFT: Ambient = Ambient {
    when: States::IDLE.with(State::Hover),
    kind: AmbientKind::Drift {
        emitter: Emitter::Burst {
            count: 8,
            speed: [6.0, 18.0],
            cone: [240.0, 300.0],
            gravity: -4.0,
            drag: 1.0,
            size: [6.0, 2.0],
            fade: Curve::EaseOut,
            token: Token::Accent,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        period_ms: 2_000,
        anchor: Anchor::Center,
        reach: 48.0,
    },
};
const _: () = assert!(DRIFT.fits());

/// The pulse key's ambient: an opacity breath every 1.6 s, which stays at
/// rest while `fidelity::AMBIENT_PULSES` is off (until R5).
static PULSE: Ambient = Ambient {
    when: States::IDLE.with(State::Hover),
    kind: AmbientKind::Pulse {
        opacity: [0.55, 1.0],
        period_ms: 1_600,
        curve: Curve::EaseInOut,
    },
};
const _: () = assert!(PULSE.fits());

static DRIFT_FX: EffectSet = EffectSet::NONE.ambient(&DRIFT);
const _: () = assert!(DRIFT_FX.fits());
static PULSE_FX: EffectSet = EffectSet::NONE.ambient(&PULSE);
const _: () = assert!(PULSE_FX.fits());

/// Soft Rubber, still: chassis transitions, cue effects and ambients off.
static STILL: Feel = RUBBER.derive("Gallery Still").still();
const _: () = assert!(STILL.fits());

// ---------------------------------------------------------------------------
// State and catalog
// ---------------------------------------------------------------------------

kui_core::state! {
    /// What the gallery's keys change.
    pub struct GalleryState {
        /// The Controls panel's toggle.
        pub toggled: Local<bool>,
        /// The ambient keys are mounted.
        pub ambients: Local<bool>,
        /// `Fire`'s count, which the watcher plays [`Cue::App0`] on.
        pub fired: Local<u32>,
        /// The app's motion mode (the window runs the stricter of it and
        /// the OS cap).
        pub motion: Local<MotionMode>,
        /// The feel the window held after the last feel key ([`SetFeel`]).
        pub feel: Local<FeelId>,
        /// The curve lanes rest at their far end ([`SendLanes`]).
        pub curves_at_end: Local<bool>,
        /// The spring lanes rest at their far end.
        pub springs_at_end: Local<bool>,
        /// The Pop-ups panel's popover.
        pub popover: Local<PopupState>,
    }
}

impl GalleryState {
    /// Group `group`'s end flag: its lanes rest at their far end.
    pub const fn at_end(&self, group: Group) -> &Local<bool> {
        match group {
            Group::Curves => &self.curves_at_end,
            Group::Springs => &self.springs_at_end,
        }
    }

    /// [`Self::at_end`], to write.
    pub const fn at_end_mut(&mut self, group: Group) -> &mut Local<bool> {
        match group {
            Group::Curves => &mut self.curves_at_end,
            Group::Springs => &mut self.springs_at_end,
        }
    }
}

kui_core::state! {
    /// The lone ticks (`--lone`): what the tick lane shows, and the newest
    /// tick for the frame hooks.
    pub struct LoneState {
        /// The newest tick's number: the tick lane's dot steps with it.
        pub seq: Local<u64>,
        /// The newest tick's word, for the frame hooks: the frame that
        /// applied it takes it.
        pub applied: Untracked<Arc<AtomicU64>>,
    }
}

/// A lone tick, as the tick thread sends it: its number, and its word for
/// the frame hooks (opaque here).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoneTick {
    /// Its number: the tick lane's dot steps with it.
    pub seq: u64,
    /// Its word, which [`LoneState::applied`] keeps.
    pub word: u64,
}

/// The lone inbox's handler, on the UI thread in the frame's build: the
/// tick lane steps, and the frame keeps the tick's word. Ticks the inbox
/// merged count as the newest.
pub fn on_tick(state: &mut LoneState, marks: &mut Marks, tick: &mut LoneTick) {
    state.seq.set(marks, tick.seq);
    state.applied.get_mut().store(tick.word, Ordering::Relaxed);
}

/// The lone inbox's merge ([`kui_core::inbox::Tail`]): a tick pushed while
/// another waits replaces it, so a frame applies the newest.
pub fn keep_newest(tail: &mut LoneTick, new: &mut LoneTick) -> bool {
    *tail = *new;
    true
}

/// The lone ticks' wiring (`--lone`): the inbox the tick thread sends to,
/// and where the frame hooks read the applied tick.
pub struct Lone {
    /// The window's inbox for the ticks.
    pub inbox: Inbox<LoneTick>,
    /// The newest applied tick's word ([`LoneState::applied`]).
    pub applied: Arc<AtomicU64>,
}

/// The watcher's selector.
fn fired(state: &GalleryState) -> &Local<u32> {
    &state.fired
}

fn flip_toggled(state: &mut GalleryState, marks: &mut Marks) {
    state.toggled.edit(marks, |on| *on = !*on);
}

fn flip_ambients(state: &mut GalleryState, marks: &mut Marks) {
    state.ambients.edit(marks, |on| *on = !*on);
}

fn bump_fired(state: &mut GalleryState, marks: &mut Marks) {
    state.fired.edit(marks, |n| *n = n.wrapping_add(1));
}

/// The Pop-ups panel's keys: `true` opens or closes the popover, `false`
/// closes it. A message of their own keeps their buttons' type apart from
/// the window's other keys', which the motion proof finds by type.
fn popover_key(cx: &mut ActionCx<'_>, st: StateId<GalleryState>, toggle: bool, (): ()) {
    cx.update(st, |state, marks| {
        let change: fn(&mut PopupState) = if toggle {
            PopupState::toggle
        } else {
            PopupState::close
        };
        state.popover.edit(marks, change);
    });
}

/// A motion key's toggle: the window's mode through [`Themes::set_motion`],
/// and the app's choice kept for the keys to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetMotion {
    /// The window's themes.
    pub themes: Themes,
    /// Where the app's choice is kept.
    pub state: StateId<GalleryState>,
    /// The mode the key picks.
    pub mode: MotionMode,
}

impl OnToggle for SetMotion {
    fn toggle(&self, lease: &mut Lease<'_>) {
        self.themes.set_motion(lease, self.mode);
        let mode = self.mode;
        let _ = lease.update(self.state, |state, marks| state.motion.set(marks, mode));
    }
}

/// A feel key's toggle: the window's feel through [`Themes::set_feel`],
/// and the feel the window then holds kept for the keys to show (no phase
/// reads the theme registry, so a view cannot read the held feel). The
/// held feel, not the pick: a refused pick leaves the keys as they were.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetFeel {
    /// The window's themes.
    pub themes: Themes,
    /// Where the pick is kept.
    pub state: StateId<GalleryState>,
    /// The feel the key holds.
    pub feel: FeelId,
}

impl OnToggle for SetFeel {
    fn toggle(&self, lease: &mut Lease<'_>) {
        let _ = self.themes.set_feel(lease, self.feel);
        let held = self.themes.feel(lease);
        let _ = lease.update(self.state, |state, marks| state.feel.set(marks, held));
    }
}

/// The gallery's registered schemes, feels, palettes and state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Catalog {
    /// The window's themes.
    pub themes: Themes,
    /// Dark Titanium, the theme's own: the dark scheme the OS follows.
    pub dark: SchemeId,
    /// Ceramic Field: the light scheme the OS follows.
    pub light: SchemeId,
    /// Soft Rubber, the theme's own.
    pub rubber: FeelId,
    /// Soft Rubber, still ([`Feel::still`]).
    pub still: FeelId,
    /// Persimmon (the theme's own), Glacier, Plum, Cloud and Cyan.
    pub palettes: [PaletteId; 5],
    /// What the keys change.
    pub state: StateId<GalleryState>,
}

impl Catalog {
    /// Install Soft Rubber and register the rest.
    pub fn install(lease: &mut Lease<'_>) -> Self {
        let themes = THEME.install(lease);
        let light = themes.add_scheme(lease, CERAMIC_FIELD);
        let still = themes.add_feel(lease, &STILL);
        let palettes = [
            PaletteId::INSTALLED,
            themes.add_palette(lease, GLACIER),
            themes.add_palette(lease, PLUM),
            themes.add_palette(lease, CLOUD),
            themes.add_palette(lease, CYAN),
        ];
        let state = lease.insert_state(|cx| GalleryState {
            toggled: cx.local(false),
            ambients: cx.local(false),
            fired: cx.local(0),
            motion: cx.local(MotionMode::Full),
            feel: cx.local(FeelId::INSTALLED),
            curves_at_end: cx.local(false),
            springs_at_end: cx.local(false),
            popover: cx.local(PopupState::new()),
        });
        Self {
            themes,
            dark: SchemeId::INSTALLED,
            light,
            rubber: FeelId::INSTALLED,
            still,
            palettes,
            state,
        }
    }

    /// Turn `Run ambients` on or off, as its toggle does: the next frame
    /// mounts the drift and pulse keys, or unmounts them.
    pub fn run_ambients(&self, lease: &mut Lease<'_>, on: bool) {
        let _ = lease.update(self.state, |state, marks| state.ambients.set(marks, on));
    }
}

/// The phases' settings, room for the view, with `fonts`.
pub fn config(fonts: Arc<FontLibrary>) -> Config {
    Config {
        nodes: 1_024,
        rows: 512,
        ..Config::default()
    }
    .with_text(THEME.text_config(fonts, &styles()))
}

/// The window's title, which the motion gallery's window watch finds it by.
pub const TITLE: &str = "kui: motion gallery";

/// The window: 1280 x 800, resizable, Soft Rubber's background following
/// [`CLEAR_SLOT`].
pub fn options(fonts: Arc<FontLibrary>) -> WindowOptions {
    WindowOptions {
        title: TITLE.to_owned(),
        size: Size::new(1_280.0, 800.0),
        resizable: true,
        config: config(fonts),
        background: THEME.layer_background(),
        clear_slot: Some(CLEAR_SLOT),
        ..WindowOptions::default()
    }
}

/// The window's root: the catalog installed, the OS scheme followed, then
/// [`opened`].
pub fn root(cx: &mut SetupCx<'_>, ambients: bool, lone: Option<Lone>) -> Root<Gallery> {
    let catalog = Catalog::install(cx.lease());
    cx.on_app_active(TipHost::set_app_active);
    follow_system(cx, catalog.themes, catalog.dark, catalog.light);
    opened(cx.lease(), catalog, ambients, lone)
}

/// `catalog`'s root, once its scheme is set: the cross-fade set, so the
/// window opens on its scheme without a fade, and with `ambients`, `Run
/// ambients` on as it opens (`--ambients`), so a window check needs no
/// click in the window (F-671). The lone ticks' state is made either way,
/// as the root's other handles are; with `lone` (`--lone`) the window owns
/// the ticks' inbox and shows the tick lane.
pub fn opened(
    lease: &mut Lease<'_>,
    catalog: Catalog,
    ambients: bool,
    lone: Option<Lone>,
) -> Root<Gallery> {
    catalog.themes.set_crossfade(lease, Themes::SCHEME_FADE);
    if ambients {
        catalog.run_ambients(lease, true);
    }
    let (inbox, applied) = match lone {
        Some(Lone { inbox, applied }) => (Some(inbox), applied),
        None => (None, Arc::default()),
    };
    let ticks = inbox.is_some();
    let lone = lease.insert_state(|cx| LoneState {
        seq: cx.local(0),
        applied: Untracked::new(applied),
    });
    if let Some(inbox) = inbox {
        lease.own_inbox(inbox, lone, on_tick);
    }
    catalog.themes.root(Gallery {
        catalog,
        lone,
        ticks,
    })
}

// ---------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------

/// A panel: a title, caption lines and its body, on a raised surface.
fn panel(
    ui: &mut Ui<'_>,
    title: &'static str,
    lines: &[&'static str],
    body: impl FnOnce(&mut Ui<'_>),
) {
    ui.surface(Elevation::Raised)
        .padding(EdgeInsets::all(8.0))
        .show(|ui| {
            ui.column().gap(4.0).stretch().show(|ui| {
                ui.add(Label::text(title, LABEL));
                for (key, line) in (100_u64..).zip(lines) {
                    ui.add(Label::text(*line, CAPTION).ink(Token::Muted).key(key));
                }
                ui.column().key(200).gap(4.0).stretch().show(body);
            });
        });
}

/// A row of keys.
fn keys(ui: &mut Ui<'_>, key: u64, body: impl FnOnce(&mut Ui<'_>)) {
    ui.row().key(key).gap(6.0).show(body);
}

/// The gallery's view: two columns of panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gallery {
    /// What its keys switch.
    pub catalog: Catalog,
    /// The lone ticks' state: made for every window, ticked only with
    /// `--lone`.
    pub lone: StateId<LoneState>,
    /// Whether the tick lane shows (`--lone`).
    pub ticks: bool,
}

impl Component for Gallery {
    fn view(&self, ui: &mut Ui<'_>) {
        let c = self.catalog;
        ui.padding(EdgeInsets::all(12.0)).show(|ui| {
            ui.column().gap(8.0).show(|ui| {
                ui.add(Label::text(
                    "kui motion gallery: one panel per kind of motion. The frame readout \
                     prints to stdout.",
                    LABEL,
                ));
                ui.row().gap(12.0).show(|ui| {
                    ui.column().key(1).flex(1).gap(8.0).stretch().show(|ui| {
                        ui.add(CurvesPanel { state: c.state }.key(1));
                        ui.add(SpringsPanel { state: c.state }.key(2));
                        ui.add(FollowPanel.key(3));
                        ui.add(ThemePanel { catalog: c }.key(4));
                    });
                    ui.column().key(2).flex(1).gap(8.0).stretch().show(|ui| {
                        ui.add(ControlsPanel { state: c.state }.key(5));
                        ui.add(EffectsPanel { state: c.state }.key(6));
                        ui.add(
                            AmbientsPanel {
                                state: c.state,
                                lone: self.lone,
                                ticks: self.ticks,
                            }
                            .key(7),
                        );
                        ui.add(PopupsPanel { state: c.state }.key(9));
                        ui.add(
                            MotionPanel {
                                themes: c.themes,
                                state: c.state,
                            }
                            .key(8),
                        );
                    });
                });
            });
        });
        // The window's tooltips: an AppRoot would add it.
        ui.add(TipHost);
    }
}

/// The curves' lanes, in order.
const CURVES: [(Curve, &str); 6] = [
    (Curve::Linear, "Linear"),
    (Curve::EaseOut, "EaseOut"),
    (Curve::EaseInOut, "EaseInOut"),
    (Curve::EASE, "Curve::EASE"),
    (
        Curve::CubicBezier([0.34, 1.56, 0.64, 1.0]),
        "Overshoot bezier",
    ),
    (Curve::Snap, "Snap"),
];

/// The loose spring: underdamped enough to ring visibly (damping ratio
/// about 0.27, a first overshoot of about 41 %).
pub const LOOSE: SpringConfig = SpringConfig::new(120.0, 6.0);

/// The springs' lanes, in order.
const SPRINGS: [(SpringConfig, &str); 3] = [
    (SpringConfig::SNAPPY, "SNAPPY"),
    (SpringConfig::GENTLE, "GENTLE"),
    (LOOSE, "Loose (120, 6)"),
];

/// Curves: one lane per curve and `Play`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CurvesPanel {
    state: StateId<GalleryState>,
}

impl Component for CurvesPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        panel(
            ui,
            "Curves (Track)",
            &[
                "Play sends every dot to the other end over 900 ms; press it again \
                 mid-flight to send them back.",
                "Play retargets each lane's own track (Lease::retarget_track); its dot \
                 moves by a prop row in Props.",
                "Look for: Snap jumps at once, Linear moves evenly, the bezier passes the \
                 end and comes back.",
            ],
            |ui| {
                let ends = Ends {
                    state: self.state,
                    group: Group::Curves,
                };
                let kinds = CURVES.map(|(curve, _)| LaneKind::Curve(curve));
                let mut lanes = [None; CURVES.len()];
                for (key, (slot, (curve, name))) in (0_u64..).zip(lanes.iter_mut().zip(CURVES)) {
                    let lane = Lane {
                        kind: LaneKind::Curve(curve),
                        ends: Some(ends),
                    };
                    *slot = lane_row(ui, key, name, lane);
                }
                let send = SendLanes { lanes, kinds, ends };
                keys(ui, 50, |ui| {
                    ui.add(Button::labeled("Play", LABEL, send).primary());
                });
            },
        );
    }
}

/// Springs: one lane per spring and `Toggle ends`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SpringsPanel {
    state: StateId<GalleryState>,
}

impl Component for SpringsPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        panel(
            ui,
            "Springs",
            &[
                "Toggle ends retargets each spring (Lease::retarget_spring); press it again \
                 mid-flight.",
                "Look for: each dot turns without a jump, keeping its speed; the loose \
                 spring rings past its end.",
            ],
            |ui| {
                let ends = Ends {
                    state: self.state,
                    group: Group::Springs,
                };
                let kinds = SPRINGS.map(|(config, _)| LaneKind::Spring(config));
                let mut lanes = [None; SPRINGS.len()];
                for (key, (slot, (config, name))) in (0_u64..).zip(lanes.iter_mut().zip(SPRINGS)) {
                    let lane = Lane {
                        kind: LaneKind::Spring(config),
                        ends: Some(ends),
                    };
                    *slot = lane_row(ui, key, name, lane);
                }
                let send = SendLanes { lanes, kinds, ends };
                keys(ui, 50, |ui| {
                    ui.add(Button::labeled("Toggle ends", LABEL, send).primary());
                });
            },
        );
    }
}

/// Follow: a strip whose dot springs after the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FollowPanel;

impl Component for FollowPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        panel(
            ui,
            "Follow",
            &[
                "Move the pointer across the strip: every move retargets a spring (SNAPPY) \
               toward the pointer's x.",
            ],
            |ui| {
                let lane = Lane {
                    kind: LaneKind::Follow(SpringConfig::SNAPPY),
                    ends: None,
                };
                let _ = lane_row(ui, 0, "Pointer x", lane);
            },
        );
    }
}

/// The finishes' names, in [`Finish::ALL`]'s order.
const FINISHES: [&str; kui_widgets::feel::FINISHES] =
    ["Neutral", "Primary", "Positive", "Negative", "Warning"];

/// Controls: the chassis's own motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlsPanel {
    state: StateId<GalleryState>,
}

impl Component for ControlsPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let toggled = *ui.read(&ui.state(self.state).toggled);
        let state = self.state;
        panel(
            ui,
            "Controls (Soft Rubber chassis)",
            &[
                "Hover and press each key: the hover and press eases. Click Toggle: \
                 Select and Deselect.",
                "Press Tab: the focus ring fades in on each key in turn.",
                "Press Disabled: nothing moves, as Soft Rubber gives the Blocked cue no \
                 motion (Sparks gives it one).",
            ],
            |ui| {
                keys(ui, 0, |ui| {
                    for (key, (finish, name)) in
                        (0_u64..).zip(Finish::ALL.into_iter().zip(FINISHES))
                    {
                        ui.add(Button::labeled(name, LABEL, ()).finish(finish).key(key));
                    }
                    ui.add(
                        Toggle::labeled(toggled, "Toggle", LABEL, Action::on(state, flip_toggled))
                            .key(10),
                    );
                    ui.add(
                        Button::labeled("Disabled", LABEL, ())
                            .enabled(false)
                            .key(11),
                    );
                });
            },
        );
    }
}

/// Cue effects: per-key effects and an application cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EffectsPanel {
    state: StateId<GalleryState>,
}

impl Component for EffectsPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let state = self.state;
        panel(
            ui,
            "Cue effects (each key's own, Button::fx_also)",
            &[
                "Burst bursts on Activate, Ring rings on PressIn, the disabled Sparks \
                 sparks on Blocked,",
                "and Focus rings on FocusIn (Tab to it). Fire bumps a counter: Watcher \
                 bursts on App0 each time.",
            ],
            |ui| {
                keys(ui, 0, |ui| {
                    ui.add(Button::labeled("Burst", LABEL, ()).fx_also(&BURST_FX));
                    ui.add(Button::labeled("Ring", LABEL, ()).fx_also(&PRESS_FX));
                    ui.add(
                        Button::labeled("Sparks", LABEL, ())
                            .enabled(false)
                            .fx_also(&SPARKS_FX),
                    );
                    ui.add(Button::labeled("Focus", LABEL, ()).fx_also(&FOCUS_FX));
                });
                keys(ui, 1, |ui| {
                    ui.add(Button::labeled("Fire", LABEL, Action::on(state, bump_fired)).primary());
                    ui.add(
                        Button::labeled("Watcher", LABEL, ())
                            .fx_also(&APP_FX)
                            .cue_on(state, fired, Cue::App0),
                    );
                });
            },
        );
    }
}

/// A key row's height, held while the ambient keys are unmounted so the
/// panels below keep their place.
const KEY_ROW_H: f32 = 34.0;

/// Ambients: a drift and a pulse key, mounted on demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AmbientsPanel {
    state: StateId<GalleryState>,
    lone: StateId<LoneState>,
    ticks: bool,
}

impl Component for AmbientsPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let on = *ui.read(&ui.state(self.state).ambients);
        let state = self.state;
        panel(
            ui,
            "Ambients",
            &[
                "Run ambients mounts two keys; off, they unmount and the window goes idle \
                 (it opens off).",
                "Drift emits a slow particle drift while it rests or is hovered.",
                "Pulse stays still until R5 turns pulses on (fidelity::AMBIENT_PULSES is \
                 false).",
            ],
            |ui| {
                keys(ui, 0, |ui| {
                    ui.add(Toggle::labeled(
                        on,
                        "Run ambients",
                        LABEL,
                        Action::on(state, flip_ambients),
                    ));
                });
                ui.sized(SizedBox::height(KEY_ROW_H)).key(1).show(|ui| {
                    if on {
                        // One Tab stop: the arrows move between them.
                        ui.focus_scope(FocusScope::row().gap(6.0).controls())
                            .show(|ui| {
                                ui.add(Button::labeled("Drift", LABEL, ()).fx_also(&DRIFT_FX));
                                ui.add(Button::labeled("Pulse", LABEL, ()).fx_also(&PULSE_FX));
                            });
                    }
                });
                if self.ticks {
                    let tick = Lane {
                        kind: LaneKind::Tick(self.lone),
                        ends: None,
                    };
                    lane_row(ui, 2, "Lone ticks", tick);
                }
            },
        );
    }
}

/// Pop-ups: a popover from a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PopupsPanel {
    state: StateId<GalleryState>,
}

impl Component for PopupsPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let gallery = ui.state(self.state);
        let (popover, toggled) = (*ui.read(&gallery.popover), *ui.read(&gallery.toggled));
        let state = self.state;
        panel(
            ui,
            "Pop-ups",
            &[
                "Click Popover: a card opens below the key, the focus on its first control \
                 (with Full Keyboard Access off, on the pop-up itself).",
                "A press outside it, Escape and Done close it, and the focus goes back.",
            ],
            |ui| {
                keys(ui, 0, |ui| {
                    let open = Action::new(state, true, popover_key);
                    let Some(key) = ui.add(Button::labeled("Popover", LABEL, open)) else {
                        return;
                    };
                    let closed = PopupState::closer(GalleryState::popover(state));
                    let at = kui_widgets::popup::Anchor::node(key);
                    ui.popup(&popover, Popup::popover(at, closed)).show(|ui| {
                        ui.popover(Popover::new().width(240.0)).show(|ui| {
                            ui.column().gap(8.0).stretch().show(|ui| {
                                let note = Label::text("Changes apply at once.", CAPTION);
                                ui.add(note.ink(Token::Muted));
                                let flip = Action::on(state, flip_toggled);
                                ui.add(Toggle::labeled(toggled, "Toggle", LABEL, flip));
                                let done = Action::new(state, false, popover_key);
                                let done = Button::labeled("Done", LABEL, done);
                                ui.add(done.finish(Finish::Primary));
                            });
                        });
                    });
                    // Tooltips: the delay, the warm-up to the next key, a long one at once.
                    let tried = Action::new(state, TipKey, tip_key);
                    let tip = ui.tip("Shows half a second after the pointer rests here.", TIP);
                    tip.show(|ui| {
                        ui.add(Button::labeled("Rest here", LABEL, tried));
                    });
                    let tip = ui.tip("Moved here from a tip, this one shows at once.", TIP);
                    tip.show(|ui| {
                        ui.add(Button::labeled("Then here", LABEL, tried));
                    });
                    let long = ui.tip(LONG_TIP, TIP).delay(Duration::ZERO);
                    long.show(|ui| {
                        ui.add(Button::labeled("Long, at once", LABEL, tried));
                    });
                });
            },
        );
    }
}

/// A long tooltip: it wraps inside its card, at most 280 points wide, and
/// [`TIP`] keeps it to four lines.
const LONG_TIP: &str = "A long tip wraps inside its card, which is at most 280 points wide, \
                        and its style keeps it to four lines: this one shows with no delay, \
                        and the rest of its text, past the fourth line, is cut short at the \
                        card's last line.";

/// The tooltip keys' message: a type of their own, so the motion proof,
/// which finds keys by type, does not count them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TipKey;

/// A tooltip key's press: nothing; the key is there for its tip.
fn tip_key(_cx: &mut ActionCx<'_>, _st: StateId<GalleryState>, _key: TipKey, (): ()) {}

/// The palettes' names, in [`Catalog::palettes`]' order.
const PALETTES: [&str; 5] = ["Persimmon", "Glacier", "Plum", "Cloud", "Cyan"];

/// Theme: palette cross-fades and the still feel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ThemePanel {
    catalog: Catalog,
}

impl Component for ThemePanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let c = self.catalog;
        let t = c.themes;
        let held = *ui.read(&ui.state(c.state).feel);
        panel(
            ui,
            "Theme",
            &[
                "A palette key cross-fades the window's palette (Themes::SCHEME_FADE).",
                "Still feel: the keys' eases flip at once, every cue effect (the feel's \
                 and each key's own) is skipped,",
                "and ambients rest; the lanes, the springs and the palette fade still \
                 move. Rubber switches back.",
                "The checked feel key is the feel the window holds.",
            ],
            |ui| {
                keys(ui, 0, |ui| {
                    for (key, (palette, name)) in
                        (0_u64..).zip(c.palettes.into_iter().zip(PALETTES))
                    {
                        ui.add(Button::labeled(name, LABEL, t.palette_action(palette)).key(key));
                    }
                });
                keys(ui, 1, |ui| {
                    for (key, (feel, name)) in
                        (0_u64..).zip([(c.still, "Still feel"), (c.rubber, "Rubber")])
                    {
                        ui.add(
                            Toggle::labeled(
                                held == feel,
                                name,
                                LABEL,
                                SetFeel {
                                    themes: t,
                                    state: c.state,
                                    feel,
                                },
                            )
                            .key(key),
                        );
                    }
                });
            },
        );
    }
}

/// The motion modes' keys, in order.
const MODES: [(MotionMode, &str); 3] = [
    (MotionMode::Full, "Full"),
    (MotionMode::Calm, "Calm"),
    (MotionMode::Off, "Off"),
];

/// Motion mode: the window's [`MotionMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MotionPanel {
    themes: Themes,
    state: StateId<GalleryState>,
}

impl Component for MotionPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let app = *ui.read(&ui.state(self.state).motion);
        let (themes, state) = (self.themes, self.state);
        panel(
            ui,
            "Motion mode (Themes::set_motion)",
            &[
                "Full plays everything. Calm plays eases, springs, fades and cue effects, \
                 and rests ambients.",
                "Off snaps every one-shot to its end at once, and skips cue effects and \
                 ambients.",
                "macOS Reduce Motion caps the window at Off whatever the app picks: the \
                 stricter mode wins.",
                "The checked key is the app's own pick.",
            ],
            |ui| {
                keys(ui, 0, |ui| {
                    for (key, (mode, name)) in (0_u64..).zip(MODES) {
                        ui.add(
                            Toggle::labeled(
                                app == mode,
                                name,
                                LABEL,
                                SetMotion {
                                    themes,
                                    state,
                                    mode,
                                },
                            )
                            .key(key),
                        );
                    }
                });
            },
        );
    }
}
