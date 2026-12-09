//! Control motion cues ([`Cue`], [`Cues`]) and internal chassis motion runner.
//!
//! Built-in interactive controls ([`crate::Button`], [`crate::Toggle`]) share
//! one internal event/props runner so pointer capture, `Paint`/`Props`
//! dirtying, instant `PressIn` depth & scale (`w-design` ruling 9), `S-anim`
//! (`Activity::Decorative`) return/hover/focus/ink transitions with C0
//! mid-flight retargeting, and `Mute::MOTION` / [`MotionMode::Off`] policy
//! (even inside [`Look::sealed`] subtrees) stay consistent.

use std::cell::Cell;
use std::ops::{BitOr, BitOrAssign};
use std::time::Duration;

use kui_core::anim::{Activity, MotionMode};
use kui_core::input::{Event, Point};
use kui_core::layout::Size;
use kui_core::node::LaneBits;
use kui_core::phase::{EventCx, PAINT, PROPS, PaintCx, PropsCx};
use kui_records::{PropId, RowIndex, RowKind, RowLocal};

use crate::button::{Interaction, Response};
use crate::feel::{Feel, Finish, Motion, Part, Press, Recipe, State, Sweep, Transition, fidelity};
use crate::fx::{
    AMBIENT_DRIFT_SLOT, AmbientKind, FxOverride, build_ambient_drift_rec, emitter_seed,
    palette_slot,
};
use crate::look::{FeelSource, Look, Mute};
use crate::theme::Token;

/// Paint + Props lane bits.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);
const PROPS_LANE: LaneBits = LaneBits::from_bits(1 << PROPS);

/// Identity 2x3 affine matrix.
const IDENTITY_AFFINE: [[f32; 2]; 3] = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];

/// S-anim channel driving press scale on `row(0)` (strictly one channel per row).
/// `1.0` = fully pressed (`press.scale`), `0.0` = resting (`1.0`).
pub(crate) const CH_PRESS: u16 = 0;

/// S-anim channel driving opacity fades (`Sweep::Fade`, focus ring, or the
/// label ink's cross-fade under `Motion::Ink`) on `row(1)` (`0.0` -> `1.0`,
/// strictly one channel per row).
pub(crate) const CH_FADE: u16 = 1;

/// Number of [`Cue`] variants.
pub const CUES: usize = 13;

/// Interaction and application cues that drive chassis transitions and effect slots.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cue {
    /// Control was pressed down (primary pointer down or Space down while enabled).
    PressIn = 0,
    /// A held press ended (up, drag-out, cancel, focus loss, or disable).
    Release = 1,
    /// Control activated (pointer click up inside, Space up, or bare Enter down).
    Activate = 2,
    /// Pointer entered an enabled control.
    HoverIn = 3,
    /// Pointer left a hovered control.
    HoverOut = 4,
    /// A latched control transitioned to selected (`checked: false -> true`).
    Select = 5,
    /// A latched control transitioned to deselected (`checked: true -> false`).
    Deselect = 6,
    /// Control gained visible keyboard focus (`FocusGained { visible: true }`).
    FocusIn = 7,
    /// Control refused an attempted press while disabled or blocked.
    Blocked = 8,
    /// Application-fired cue slot 0.
    App0 = 9,
    /// Application-fired cue slot 1.
    App1 = 10,
    /// Application-fired cue slot 2.
    App2 = 11,
    /// Application-fired cue slot 3.
    App3 = 12,
}

impl Cue {
    /// All [`CUES`] variants in discriminant order.
    pub const ALL: [Self; CUES] = [
        Self::PressIn,
        Self::Release,
        Self::Activate,
        Self::HoverIn,
        Self::HoverOut,
        Self::Select,
        Self::Deselect,
        Self::FocusIn,
        Self::Blocked,
        Self::App0,
        Self::App1,
        Self::App2,
        Self::App3,
    ];

    /// Bitmask containing only this cue.
    #[must_use]
    pub const fn bit(self) -> u16 {
        1u16 << (self as u8)
    }

    /// Whether this cue is one of the application-triggered slots
    /// (`App0..=App3`).
    #[must_use]
    pub const fn is_app(self) -> bool {
        matches!(self, Self::App0 | Self::App1 | Self::App2 | Self::App3)
    }
}

/// Compact 16-bit set of [`Cue`]s raised by an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Cues(u16);

impl Cues {
    /// Empty cue set.
    pub const EMPTY: Self = Self(0);

    /// Set containing a single [`Cue`].
    #[must_use]
    pub const fn of(cue: Cue) -> Self {
        Self(cue.bit())
    }

    /// Raw bitmask.
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Whether no cues are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether `cue` is present in `self`.
    #[must_use]
    pub const fn contains(self, cue: Cue) -> bool {
        (self.0 & cue.bit()) != 0
    }

    /// Whether `self` and `other` share at least one cue.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Return `self` with `cue` added.
    #[must_use]
    pub const fn with(self, cue: Cue) -> Self {
        Self(self.0 | cue.bit())
    }

    /// Return the union of `self` and `other`.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Insert `cue` into `self`.
    pub const fn insert(&mut self, cue: Cue) {
        self.0 |= cue.bit();
    }
}

impl From<Cue> for Cues {
    fn from(cue: Cue) -> Self {
        Self::of(cue)
    }
}

impl BitOr for Cue {
    type Output = Cues;

    fn bitor(self, rhs: Self) -> Self::Output {
        Cues::of(self).with(rhs)
    }
}

impl BitOr<Cue> for Cues {
    type Output = Self;

    fn bitor(self, rhs: Cue) -> Self::Output {
        self.with(rhs)
    }
}

impl BitOr for Cues {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for Cues {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitOrAssign<Cue> for Cues {
    fn bitor_assign(&mut self, rhs: Cue) {
        self.insert(rhs);
    }
}

const FLAG_UNINITIALIZED: u8 = 1 << 0;
const FLAG_FEEL_STILL: u8 = 1 << 1;
const FLAG_HAS_DRIFT: u8 = 1 << 2;
/// The feel last read declares an ambient effect (`!Feel::idles`).
const FLAG_FEEL_AMBIENT: u8 = 1 << 3;
/// Measure read a look whose feel comes from another scope or seal than
/// the one the feel flags were read from (a look swap by rebuild: review
/// B1, failure 3).
const FLAG_LOOK_CHANGED: u8 = 1 << 4;
/// The flags that send a `Props` run to [`ChassisMotion::sync_ambient_cold`].
const AMBIENT_SYNC: u8 =
    FLAG_UNINITIALIZED | FLAG_HAS_DRIFT | FLAG_FEEL_AMBIENT | FLAG_LOOK_CHANGED;

/// Per-control transient chassis motion state owned by a control body.
///
/// Tracks the last laid-out size, active press parameters, whether the control
/// is currently held down, destination-state fade/ink row routing, and the last
/// written row values so resting controls record ungrouped on `origin_row` and
/// emit zero `Props` work and zero row writes on steady frames.
#[derive(Debug, Clone)]
pub(crate) struct ChassisMotion {
    size: Size,
    press: Press,
    press_t: f32,
    row0: Option<PropId>,
    held: bool,
    fade_mask: u8,
    ring_fade: bool,
    ink_fade: bool,
    /// The two inks of a hover's or a release's ink cross-fade (F-579): the
    /// label in `ink_under` stays under at full opacity and the label in
    /// `ink_over` rides `row(1)`, whose opacity is `CH_FADE`. An ease runs
    /// `CH_FADE` to 1.0; a reversal mid-ease turns it back to 0.0 and keeps
    /// both inks, so the label never jumps and never fades from transparent.
    /// `ink_to` is the ink the track heads for (`ink_over` at 1.0,
    /// `ink_under` at 0.0); Paint draws the pair only while the live ink is
    /// that one, else the live ink alone (a rebind or a feel switch mid-ease).
    /// Read only while `ink_fade` is set.
    ink_under: Token,
    ink_over: Token,
    ink_to: Token,
    /// A cross-fade started since the last Props run: no frame has sampled
    /// its track yet, so `row(1)` still shows `ink_under` alone whatever
    /// `last_opacity` says (F-579 review).
    ink_unsampled: bool,
    /// A `Cell` only so `Measure` can set [`FLAG_LOOK_CHANGED`]
    /// ([`Self::note_look`]); every other access holds `&mut self`.
    ambient_flags: Cell<u8>,
    /// Where the feel the flags were read from comes from
    /// ([`Self::note_look`]).
    feel_source: FeelSource,
    last_affine: [[f32; 2]; 3],
    last_opacity: f32,
    fx_salt: u64,
    /// Active [`AmbientKind::Drift`] identity `(ambient_addr, size_bits, palette_slot)`
    /// so steady frames never re-submit unchanged looping records.
    ambient_drift: Option<(usize, [u32; 2], u16)>,
}

impl Default for ChassisMotion {
    fn default() -> Self {
        Self::new()
    }
}

impl ChassisMotion {
    /// Resting chassis motion state (identity affine, opacity 1.0).
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            size: Size::ZERO,
            press: Press::NONE,
            press_t: 0.0,
            row0: None,
            held: false,
            fade_mask: 0,
            ring_fade: false,
            ink_fade: false,
            ink_under: Token::Clear,
            ink_over: Token::Clear,
            ink_to: Token::Clear,
            ink_unsampled: false,
            ambient_flags: Cell::new(FLAG_UNINITIALIZED),
            feel_source: FeelSource::Bare,
            last_affine: IDENTITY_AFFINE,
            last_opacity: 1.0,
            fx_salt: 0,
            ambient_drift: None,
        }
    }

    /// Whether this control currently owns a live ambient drift registration.
    #[inline]
    pub(crate) const fn has_ambient_active(&self) -> bool {
        (self.ambient_flags.get() & FLAG_HAS_DRIFT) != 0
    }

    /// Whether this `Props` run reads the feel untracked (the cold run,
    /// [`Self::note_feel`]): the first run, a live drift (to retire or
    /// move it), a feel that declares any ambient effect, or a look Measure
    /// saw change. The caller adds [`PropsCx::whole_pass`], which a feel
    /// switch that changes the ambient table or the stillness asks
    /// ([`crate::look::Scope::hold`]), so the cached feel flags are never
    /// read stale (review B1). Under an idle feel with no drift it is false,
    /// so a release ease goes straight to [`Self::write_props`] with no
    /// state lookup.
    #[inline]
    pub(crate) const fn needs_ambient_sync(&self) -> bool {
        (self.ambient_flags.get() & AMBIENT_SYNC) != 0
    }

    /// Note the look the control's `Measure` read. Measure is the lane an
    /// unequal rebind re-runs (it reads the props) before the frame's
    /// `Props` when the control is measured, and the one no feel switch
    /// that keeps the layouts and no steady frame runs: so when a rebuild
    /// swaps in a look whose feel comes from another scope or seal, that
    /// `Props` run reads the new feel ([`FLAG_LOOK_CHANGED`]), and Paint
    /// and Props pay nothing for it. A control a parent does not measure
    /// skips Measure: its `Props` runs warm on the old flags until it is
    /// measured again, when this sets the flag and its Paint asks for
    /// `Props` ([`Self::note_size`], review F1). A block or mute change
    /// keeps the flags: they hold only for an idle feel with no drift,
    /// where neither shows.
    #[inline]
    pub(crate) fn note_look(&self, look: Look) {
        if look.feel_source() != self.feel_source {
            self.ambient_flags
                .set(self.ambient_flags.get() | FLAG_LOOK_CHANGED);
        }
    }

    #[inline]
    const fn initialized(&self) -> bool {
        (self.ambient_flags.get() & FLAG_UNINITIALIZED) == 0
    }

    #[inline]
    const fn feel_still(&self) -> bool {
        (self.ambient_flags.get() & FLAG_FEEL_STILL) != 0
    }

    /// Keep what a cold `Props` run read untracked: `feel`'s flags and
    /// where `look` takes it from, which the gate trusts until a pass or a
    /// look change ([`PropsCx::whole_pass`], [`Self::note_look`]). Returns
    /// whether the run syncs ambient ([`Self::sync_ambient_cold`]): the
    /// first run, a live drift (to retire or move it), or a feel that
    /// declares any ambient effect. Otherwise the run is the warm one, so
    /// a pass under an idle feel costs a control one feel read.
    #[inline]
    pub(crate) fn note_feel(&mut self, look: Look, feel: Option<&Feel>) -> bool {
        self.set_feel_flags(feel);
        self.feel_source = look.feel_source();
        let flags = self.ambient_flags.get_mut();
        *flags &= !FLAG_LOOK_CHANGED;
        (*flags & AMBIENT_SYNC) != 0
    }

    /// Keep `feel`'s stillness and whether it declares an ambient effect,
    /// read untracked by a cold `Props` run or an event.
    #[inline]
    fn set_feel_flags(&mut self, feel: Option<&Feel>) {
        let flags = self.ambient_flags.get_mut();
        *flags &= !(FLAG_FEEL_STILL | FLAG_FEEL_AMBIENT);
        if let Some(feel) = feel {
            if feel.is_still() {
                *flags |= FLAG_FEEL_STILL;
            }
            if !feel.idles() {
                *flags |= FLAG_FEEL_AMBIENT;
            }
        }
    }

    /// Cached chassis affine row (`row(0)`), queried from `cx` once when active.
    #[inline]
    pub(crate) fn chassis_row(&mut self, cx: &PaintCx<'_>) -> Option<PropId> {
        if let Some(row) = self.row0 {
            return Some(row);
        }
        let row = cx.row(0);
        if !cx.is_recheck() {
            self.row0 = row;
        }
        row
    }

    /// Whether any press scale, release ease, layer fade, ring fade, or ink
    /// fade is active (false on resting controls so hot `Paint` records
    /// ungrouped onto `origin_row` with zero `cx.group` calls, `P1`).
    #[inline]
    pub(crate) const fn is_active(&self) -> bool {
        self.tracks_size() || self.has_fade()
    }

    /// Whether any destination-state layer, ring, or ink fade is currently armed.
    #[inline]
    pub(crate) const fn has_fade(&self) -> bool {
        self.fade_mask != 0 || self.ring_fade || self.ink_fade
    }

    /// Whether press scale or release-return easing currently drives `row(0)`.
    ///
    /// Both `handle_press_in` and `write_props` maintain `press_t == 1.0`
    /// whenever `held && fidelity::MOTION && press.scale != 1.0`, so `press_t != 0.0`
    /// is exact and costs a single load on the hot resting paint path.
    #[inline]
    pub(crate) const fn tracks_size(&self) -> bool {
        self.press_t != 0.0
    }

    /// Record the node's current logical size from `Paint` (used by `Props` to
    /// centre `press.scale` about `(width / 2, height / 2)` and to anchor a
    /// drift). Asks for this node's `Props` ([`Self::ask_props_cold`]) when a
    /// live drift's size changed (review S3: a resize re-runs Measure and
    /// Paint, not Props), which moves the drift in place, or when Measure saw
    /// a look swap the feel flags have not caught (review F1). Otherwise this
    /// is one mask test.
    #[inline]
    pub(crate) fn note_size(&mut self, cx: &mut PaintCx<'_>, size: Size) {
        let flags = *self.ambient_flags.get_mut();
        if flags & (FLAG_HAS_DRIFT | FLAG_LOOK_CHANGED) != 0 {
            self.ask_props_cold(cx, flags, size);
        }
        self.size = size;
    }

    /// [`Self::note_size`]'s ask, out of line. A look swap is asked for when
    /// Measure saw it after the first `Props` run: a control a parent stopped
    /// measuring keeps its flags through a rebuild that swaps its look (its
    /// Measure is skipped, its `Props` runs warm), and when it is measured
    /// again it is resized from 0, so this Paint runs before that frame's
    /// `Props` (review F1). Before the first run the cold first run reads the
    /// feel anyway, so a mount asks nothing.
    #[cold]
    #[inline(never)]
    fn ask_props_cold(&self, cx: &mut PaintCx<'_>, flags: u8, size: Size) {
        let look_swapped = flags & (FLAG_LOOK_CHANGED | FLAG_UNINITIALIZED) == FLAG_LOOK_CHANGED;
        if look_swapped || (flags & FLAG_HAS_DRIFT != 0 && size != self.size) {
            cx.request_props();
        }
    }

    /// Destination-state layer fade mask active on `row(1)` (`0` when no fade is active).
    #[inline]
    pub(crate) const fn fade_mask(&self) -> u8 {
        self.fade_mask
    }

    /// Whether the focus ring is routed through `row(1)` for a focus-in fade.
    #[inline]
    pub(crate) const fn ring_fade(&self) -> bool {
        self.ring_fade
    }

    /// Whether the label ink is routed through `row(1)` for an ink fade.
    #[inline]
    pub(crate) const fn ink_fade(&self) -> bool {
        self.ink_fade
    }

    /// The running ink cross-fade's `(under, over)` inks when the control's
    /// live ink is the one it heads for (F-579): the control draws its label
    /// in `under` off `row(1)` and in `over` on `row(1)`. `None` when no ink
    /// cross-fade runs, or when the live ink left the pair (a rebind or a
    /// feel switch mid-ease): the control then draws the live ink alone.
    #[inline]
    pub(crate) fn ink_pair_for(&self, ink: Token) -> Option<(Token, Token)> {
        (self.ink_fade && ink == self.ink_to).then_some((self.ink_under, self.ink_over))
    }

    /// The ink of a running cross-fade that shows most now: `ink_over` from
    /// half way (`last_opacity` is `row(1)`'s last written opacity), and
    /// `ink_under` before a frame has sampled the cross-fade at all.
    #[inline]
    fn nearer_ink(&self) -> Token {
        if !self.ink_unsampled && self.last_opacity >= 0.5 {
            self.ink_over
        } else {
            self.ink_under
        }
    }

    /// Write the chassis affine row (`row(0)`) and fade/ink opacity row (`row(1)`)
    /// from `S-anim`'s sampled planned-time values during `Body::props`.
    ///
    /// Writes nothing when unchanged on non-full frames after initialization, so
    /// controls at rest emit zero row writes and release-ease frames perform
    /// zero `Scope` state lookups. The first run is always the cold one, which
    /// ends it ([`Self::finish_first_run`]), so the warm run stores no flag.
    pub(crate) fn write_props(&mut self, cx: &mut PropsCx<'_>, look: Look, enabled: bool) {
        let Some(row0) = cx.row(0) else {
            return;
        };
        // Read once: `cx` goes to calls between the three tests below.
        let force = cx.full() || !self.initialized();
        let was_active = self.is_active();
        self.row0 = Some(row0);
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let muted_or_off = !fidelity::MOTION
            || self.feel_still()
            || look.muted().contains(Mute::MOTION)
            || cx.motion_mode() == MotionMode::Off;

        if !enabled {
            self.held = false;
            self.press_t = 0.0;
            self.fade_mask = 0;
            self.ring_fade = false;
            self.ink_fade = false;
        }

        let press_t = if !enabled {
            0.0
        } else if muted_or_off {
            let snapped = if self.held && self.press.scale != 1.0 {
                1.0
            } else {
                0.0
            };
            self.press_t = snapped;
            snapped
        } else if self.press_t != 0.0
            && let Some(sampled) = cx.anim_value(CH_PRESS)
        {
            let clamped = sampled.clamp(0.0, 1.0);
            self.press_t = clamped;
            clamped
        } else {
            self.press_t
        };

        // `row(0)` eases centered scale only (`R3`); vertical press travel
        // (`press.dy`) stays strictly in `Paint` on label/pip so release never
        // jumps the chassis face or double-shifts a newly selected toggle.
        let affine = if !fidelity::MOTION || press_t == 0.0 || self.press.scale == 1.0 {
            IDENTITY_AFFINE
        } else {
            let s = 1.0 + (self.press.scale - 1.0) * press_t;
            let half_w = 0.5 * self.size.width;
            let half_h = 0.5 * self.size.height;
            [[s, 0.0], [0.0, s], [half_w * (1.0 - s), half_h * (1.0 - s)]]
        };

        if force || affine != self.last_affine {
            cx.delta().write_row(
                row0,
                RowLocal::new(parent, RowKind::Affine).with_affine(affine),
            );
            self.last_affine = affine;
        }

        // A fade runs on `CH_FADE`: all of its work stays in this branch, so
        // a frame with no fade (a release ease alone) pays one test here.
        let mut fade_ended = false;
        if self.has_fade() {
            // This run samples `CH_FADE`: from here `last_opacity` is the
            // cross-fade's (or `row(1)` opacity equals it already).
            self.ink_unsampled = false;
            // A fade that settles this frame writes the resting opacity: an
            // ink cross-fade turned back settles at 0.0 (F-579), and its
            // label leaves `row(1)` in the same-frame Paint requested below.
            let resting = muted_or_off || cx.anim_settled(CH_FADE);
            if let Some(row1) = cx.row(1) {
                let opacity = if resting {
                    1.0
                } else {
                    cx.anim_value(CH_FADE).map_or(1.0, |v| v.clamp(0.0, 1.0))
                };
                self.write_opacity(cx, row0, row1, opacity, force);
            }
            // Clear fade routing flags as soon as `CH_FADE` settles so later
            // unrelated fades never re-route stale layers or labels onto
            // `row(1)` and subsequent repaints return to the ungrouped fast
            // path (`R1`).
            if resting {
                self.fade_mask = 0;
                self.ring_fade = false;
                self.ink_fade = false;
                fade_ended = true;
            }
        } else if (force || self.last_opacity != 1.0)
            && let Some(row1) = cx.row(1)
        {
            self.write_opacity(cx, row0, row1, 1.0, force);
        }

        // Transitioning active -> resting requests one same-frame Paint so
        // records return from `row(0)`/`row(1)` onto ungrouped `origin_row`
        // (`P1`, restoring byte-for-byte `incremental == fresh` parity). A
        // fade that ends while the release scale still eases repaints too:
        // an ink cross-fade turned back to 0.0 must take its label off
        // `row(1)`, now opaque, in this frame (F-579).
        if fade_ended || (was_active && !self.is_active()) {
            cx.request_paint();
        }
    }

    /// Write `row(1)`'s opacity when it changed (or on a forced run).
    #[inline]
    fn write_opacity(
        &mut self,
        cx: &mut PropsCx<'_>,
        row0: PropId,
        row1: PropId,
        opacity: f32,
        force: bool,
    ) {
        if force || opacity != self.last_opacity {
            let mut local = RowLocal::new(RowIndex::new(row0.index()).ok(), RowKind::Opacity);
            local.opacity = opacity;
            cx.delta().write_row(row1, local);
            self.last_opacity = opacity;
        }
    }

    /// End the first `Props` run, after [`Self::write_props`] wrote every row.
    /// Only the cold run calls it: the gate sends every run before this one
    /// cold ([`AMBIENT_SYNC`] holds [`FLAG_UNINITIALIZED`]). A node with no
    /// row stays uninitialized, as `write_props` returns before writing.
    #[inline]
    pub(crate) fn finish_first_run(&mut self, cx: &PropsCx<'_>) {
        if cx.row(0).is_some() {
            *self.ambient_flags.get_mut() &= !FLAG_UNINITIALIZED;
        }
    }

    /// Cold ambient effect synchronizer (`WFX2`, §3.5, §5), run by a
    /// control's `Props` when [`Self::note_feel`] says so (or under an fx
    /// override), with the feel that run read untracked:
    /// - starts, moves or retires the state-bound [`AmbientKind::Drift`]
    ///   overlay-band loop (core stamps its start; a replay that moves only
    ///   its anchor or palette slot keeps its phase);
    /// - puts ambient at rest under `fidelity::EFFECTS`, `Mute::EFFECTS`,
    ///   `Mute::AMBIENT`, `Mute::MOTION` and a still feel (design §4.3).
    ///   Occlusion, out-of-view culling, `MotionMode::{Calm, Off}` and the
    ///   opt-in idle timeout are the core band's;
    /// - skips a drift with no origin row or palette slot, and retires the
    ///   old drift when the band refuses its replacement (review M7);
    /// - keeps [`AmbientKind::Pulse`] off while `!fidelity::AMBIENT_PULSES`
    ///   (`w-design` ruling 10 until R5 dirty-subtree row resolve).
    #[cold]
    #[inline(never)]
    pub(crate) fn sync_ambient_cold(
        &mut self,
        cx: &mut PropsCx<'_>,
        target: ControlTarget,
        feel: Option<&'static Feel>,
        fx: FxOverride,
        state: State,
        focused: bool,
    ) {
        let look = target.look;
        let allowed = fidelity::EFFECTS
            && !look
                .muted()
                .intersects(Mute::EFFECTS | Mute::AMBIENT | Mute::MOTION)
            && !feel.is_some_and(Feel::is_still);
        let active = fx
            .resolve_ambient(feel, target.part, target.finish)
            .filter(|amb| allowed && amb.when.matches(state, focused));
        let Some(amb) = active else {
            self.retire_drift(cx);
            return;
        };
        let emitter = match &amb.kind {
            AmbientKind::Drift { emitter, .. } => emitter,
            AmbientKind::Pulse { .. } => {
                // `AmbientKind::Pulse` stays gated off until R5 dirty-subtree
                // row resolve (`w-design` ruling 10, `fidelity::AMBIENT_PULSES`).
                const { assert!(!fidelity::AMBIENT_PULSES) };
                self.retire_drift(cx);
                return;
            }
        };
        let (Some(slot), Some(row)) = (
            palette_slot(look, emitter.token()),
            cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok()),
        ) else {
            self.retire_drift(cx);
            return;
        };
        let key = (
            std::ptr::from_ref(amb) as usize,
            [self.size.width.to_bits(), self.size.height.to_bits()],
            slot,
        );
        if self.ambient_drift == Some(key) && cx.has_band(AMBIENT_DRIFT_SLOT) {
            return;
        }
        let seed = emitter_seed(cx.node(), AMBIENT_DRIFT_SLOT, 0);
        match build_ambient_drift_rec(amb, look, self.size, row, seed) {
            Some(rec) if cx.play_band(AMBIENT_DRIFT_SLOT, rec) => {
                self.ambient_drift = Some(key);
                *self.ambient_flags.get_mut() |= FLAG_HAS_DRIFT;
            }
            _ => self.retire_drift(cx),
        }
    }

    /// Retire the live drift, if any.
    fn retire_drift(&mut self, cx: &mut PropsCx<'_>) {
        if self.ambient_drift.take().is_some() {
            *self.ambient_flags.get_mut() &= !FLAG_HAS_DRIFT;
            cx.retire_band(AMBIENT_DRIFT_SLOT);
        }
    }
}

/// Styling and enablement inputs for [`react_with`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ControlTarget {
    /// Resolved theme look scope.
    pub(crate) look: Look,
    /// Theme part recipe (for example [`Part::KEY`]).
    pub(crate) part: Part,
    /// Theme finish variant.
    pub(crate) finish: Finish,
    /// Whether the control accepts input.
    pub(crate) enabled: bool,
}

impl ControlTarget {
    /// Construct a control target from its styling and enablement inputs.
    #[must_use]
    pub(crate) const fn new(look: Look, part: Part, finish: Finish, enabled: bool) -> Self {
        Self {
            look,
            part,
            finish,
            enabled,
        }
    }
}

/// Internal specification for [`react_with`], extending [`ControlTarget`] with
/// optional pinned recipes and latched toggle state.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReactSpec {
    pub(crate) target: ControlTarget,
    pub(crate) pinned: Option<&'static Recipe>,
    pub(crate) checked: Option<bool>,
    pub(crate) fx: FxOverride,
}

/// Shared chassis reaction helper supporting pinned per-instance recipes,
/// latched toggles (`checked: Some(bool)` emitting [`Cue::Select`] /
/// [`Cue::Deselect`]), and custom visual state mappings (e.g.
/// [`crate::toggle_state`]).
pub(crate) fn react_with(
    cx: &mut EventCx<'_>,
    interaction: &mut Interaction,
    motion: &mut ChassisMotion,
    event: &Event<'_>,
    spec: ReactSpec,
    visual: impl Fn(Interaction) -> State,
) -> Response {
    let target = spec.target;
    let before_state = visual(*interaction);
    let size = cx.size();
    motion.size = size;

    let mut out = interaction.event_with(event, target.enabled, size, &visual);
    if let Some(was_checked) = spec.checked
        && out.activate
    {
        if was_checked {
            out.cues.insert(Cue::Deselect);
        } else {
            out.cues.insert(Cue::Select);
        }
    }

    if out.capture {
        cx.capture();
    }

    // Fast early return on no-op events (e.g. pointer moves inside a hovered
    // control) without touching theme state, motion mode, or S-anim (`R5`).
    if out.cues.is_empty() && !out.changed {
        return out;
    }

    let after_state = visual(*interaction);
    let node = cx.node();

    let (feel, recipe, ring_recipe) = {
        let lease = cx.lease();
        let feel = target.look.try_feel_untracked(lease);
        // A part with no rows draws statically, whatever recipe it draws
        // (a lent one too): motion needs the part's own rows.
        let recipe = if target.part.spec().rows == 0 {
            None
        } else {
            spec.pinned
                .or_else(|| feel.map(|f| f.recipe(target.part, target.finish)))
        };
        let ring = feel.and_then(|f| target.part.ring().map(|r| f.recipe(r, target.finish)));
        (feel, recipe, ring)
    };

    motion.set_feel_flags(feel);
    let feel_still = motion.feel_still();
    let motion_allowed = target.enabled
        && fidelity::MOTION
        && !feel_still
        && !target.look.muted().contains(Mute::MOTION)
        && cx.lease().motion_mode() != MotionMode::Off;

    let mut tcx = TransitionCx {
        cx,
        node,
        motion_allowed,
        dirty_paint: out.changed,
        dirty_props: false,
        started_fade_this_event: false,
        ink_dropped: false,
    };

    if (out.changed || out.cues.contains(Cue::FocusIn) || matches!(event, Event::FocusLost))
        && (spec
            .fx
            .resolve_ambient(feel, target.part, target.finish)
            .is_some()
            || motion.has_ambient_active())
    {
        tcx.dirty_props = true;
    }

    if let Some(recipe) = recipe {
        if out.cues.contains(Cue::PressIn) {
            tcx.handle_press_in(motion, recipe);
        }
        if out.cues.contains(Cue::Release) {
            tcx.handle_release(motion, recipe);
        }
        if out.changed
            && (out.cues.contains(Cue::HoverIn) || out.cues.contains(Cue::HoverOut))
            && !out.cues.contains(Cue::PressIn)
        {
            tcx.apply_visual(motion, recipe.motion[Motion::Hover as usize]);
        }
        if out.cues.contains(Cue::Select) || out.cues.contains(Cue::Deselect) {
            tcx.apply_visual(motion, recipe.motion[Motion::Select as usize]);
        }
        let ink_from = recipe.look(before_state).ink;
        let ink_to = recipe.look(after_state).ink;
        if ink_from != ink_to
            || (spec.checked.is_some()
                && out.activate
                && recipe.look(State::Idle).ink != recipe.look(State::Selected).ink)
        {
            tcx.react_ink(motion, recipe, out.cues, ink_from, ink_to);
        }
    }

    if out.cues.contains(Cue::FocusIn)
        && let Some(ring) = ring_recipe
    {
        tcx.apply_focus_ring(motion, ring);
    } else if !interaction.ring(target.enabled) && motion.ring_fade {
        let was_active = motion.is_active();
        motion.ring_fade = false;
        if motion.fade_mask == 0 && !motion.ink_fade {
            tcx.cx.lease().cancel_animation(tcx.node, CH_FADE);
            if motion.last_opacity != 1.0 {
                tcx.dirty_props = true;
            }
        }
        if was_active && !motion.is_active() {
            tcx.dirty_paint = true;
        }
    }

    if !motion_allowed {
        tcx.clear_disallowed(motion, !target.enabled);
    }

    tcx.flush_dirty();

    if !out.cues.is_empty() {
        play_cue_effects(
            cx,
            node,
            size,
            event_pointer(event),
            target,
            feel,
            spec.fx,
            out.cues,
            &mut motion.fx_salt,
        );
    }

    out
}

/// Local pointer position carried by `event`, if any.
const fn event_pointer(event: &Event<'_>) -> Option<Point> {
    match *event {
        Event::Move { at }
        | Event::Down { at, .. }
        | Event::Up { at, .. }
        | Event::Click { at, .. }
        | Event::DragStart { at, .. }
        | Event::LongPress { at, .. } => Some(at),
        _ => None,
    }
}

/// Cold overlay-band cue playback: resolves each raised cue untracked through
/// `.fx` / `.fx_also` / theme `Feel`, skips every effect under
/// `fidelity::EFFECTS`, `Mute::EFFECTS`, `Mute::MOTION`, a still feel
/// (design §4.3) and `MotionMode::Off` (including inside `Look::sealed`),
/// and emits closed-form records on `(node, slot)` with core-stamped starts.
/// A node with no origin row plays nothing (it would draw at the window's
/// origin).
#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "the event's values react_with already holds, passed once to this cold path"
)]
fn play_cue_effects(
    cx: &mut EventCx<'_>,
    node: kui_core::node::NodeId,
    size: Size,
    pointer: Option<Point>,
    target: ControlTarget,
    feel: Option<&'static Feel>,
    fx: FxOverride,
    cues: Cues,
    fx_salt: &mut u64,
) {
    if !effects_play(target.look, feel) || cx.lease().motion_mode() == MotionMode::Off {
        return;
    }
    let mut row: Option<RowIndex> = None;
    let mut bits = cues.bits();
    while bits != 0 {
        let cue = Cue::ALL[bits.trailing_zeros() as usize];
        bits &= bits - 1;
        let Some(recipe) = fx.resolve(feel, target.part, target.finish, cue) else {
            continue;
        };
        let row = match row {
            Some(row) => row,
            None => {
                let Some(found) = cx
                    .lease()
                    .origin_row(node)
                    .and_then(|p| RowIndex::new(p.index()).ok())
                else {
                    return;
                };
                *row.insert(found)
            }
        };
        *fx_salt = fx_salt.wrapping_add(1);
        let salt = fx_salt.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let lease = cx.lease();
        let mut band = lease.band();
        let place = crate::fx::Place {
            look: target.look,
            node,
            size,
            pointer,
            row,
        };
        crate::fx::play_recipe(recipe, cue, place, salt, |slot, rec| {
            band.play(node, slot, rec)
        });
    }
}

/// Whether cue effects play under `look` and `feel`: `fidelity::EFFECTS`,
/// and neither `Mute::EFFECTS`, `Mute::MOTION` nor a still feel (design
/// §4.3: still means effects skipped). [`MotionMode::Off`] is the caller's.
pub(crate) fn effects_play(look: Look, feel: Option<&Feel>) -> bool {
    fidelity::EFFECTS
        && !look.muted().intersects(Mute::EFFECTS | Mute::MOTION)
        && !feel.is_some_and(Feel::is_still)
}

/// Shared state for applying chassis transitions within one [`react_with`] call.
struct TransitionCx<'a, 'cx> {
    cx: &'a mut EventCx<'cx>,
    node: kui_core::node::NodeId,
    motion_allowed: bool,
    dirty_paint: bool,
    dirty_props: bool,
    started_fade_this_event: bool,
    /// A layer fade of this event cancelled a running ink cross-fade
    /// (F-579): an ink ease later in the event starts from its nearer ink.
    ink_dropped: bool,
}

impl TransitionCx<'_, '_> {
    /// Single S-anim track-start funnel. The core stamps the start at the
    /// next sampled frame (review N3), so a press or hover shows its first
    /// step on the first frame, never a jump from the event's time; `AC1`
    /// changes only this call when it lands.
    fn start_track(&mut self, channel: u16, fallback_from: f32, to: f32, tr: Transition) {
        self.cx.lease().retarget_track(
            self.node,
            channel,
            Activity::Decorative,
            fallback_from,
            to,
            Duration::from_millis(u64::from(tr.ms)),
            tr.curve.to_core(),
        );
    }

    /// `PressIn`: w-design ruling 9 — first press frame carries full `press.scale`.
    fn handle_press_in(&mut self, motion: &mut ChassisMotion, recipe: &Recipe) {
        self.cx.lease().cancel_animation(self.node, CH_PRESS);
        self.cx.lease().cancel_animation(self.node, CH_FADE);
        let scales = fidelity::MOTION && recipe.press.scale != 1.0;
        motion.press = recipe.press;
        motion.held = true;
        motion.press_t = if scales { 1.0 } else { 0.0 };
        motion.fade_mask = 0;
        motion.ring_fade = false;
        motion.ink_fade = false;
        if scales {
            // Dirty Paint too so a resting/selected toggle whose visual state
            // did not change still switches from ungrouped `origin_row` onto
            // `row(0)` before `Props` applies `press.scale` (`P1`).
            self.dirty_paint = true;
            self.dirty_props = true;
        }
        if motion.last_opacity != 1.0 || motion.last_affine != IDENTITY_AFFINE {
            self.dirty_props = true;
        }
    }

    /// `Release`: ease scale return via `S-anim` (`Activity::Decorative`) or snap instantly.
    ///
    /// Keeps `motion.press` as captured at `PressIn` (`R6`): `Props` holds zero
    /// `Scope` cell edges so warm presses never allocate and resting feel
    /// switches run zero `Props`; if a feel switch occurs while a key is held,
    /// retaining `motion.press` through release guarantees a C0-continuous
    /// return from the scale actually on `row(0)` with no scale step (and no
    /// spurious jump when switching from a `scale == 1.0` feel to a scaling
    /// feel mid-hold).
    fn handle_release(&mut self, motion: &mut ChassisMotion, recipe: &Recipe) {
        let was_active = motion.is_active();
        motion.held = false;
        let rel = recipe.motion[Motion::Release as usize];
        if self.motion_allowed
            && rel.ms > 0
            && matches!(rel.sweep, Sweep::Scale)
            && motion.press.scale != 1.0
            && motion.press_t != 0.0
        {
            self.start_track(CH_PRESS, motion.press_t, 0.0, rel);
            self.dirty_props = true;
        } else {
            self.cx.lease().cancel_animation(self.node, CH_PRESS);
            if motion.press_t != 0.0 || motion.last_affine != IDENTITY_AFFINE {
                motion.press_t = 0.0;
                self.dirty_props = true;
            }
            if was_active && !motion.is_active() {
                self.dirty_paint = true;
            }
        }
    }

    /// Start or retarget a destination-state `Fade(mask)` or `Ink` transition on `CH_FADE`.
    fn apply_visual(&mut self, motion: &mut ChassisMotion, tr: Transition) {
        if !self.motion_allowed || tr.ms == 0 {
            return;
        }
        match tr.sweep {
            Sweep::Fade(mask) if mask != 0 => {
                if !self.started_fade_this_event && (motion.ring_fade || motion.ink_fade) {
                    self.ink_dropped |= motion.ink_fade;
                    motion.ring_fade = false;
                    motion.ink_fade = false;
                    self.cx.lease().cancel_animation(self.node, CH_FADE);
                }
                motion.fade_mask = mask;
                self.started_fade_this_event = true;
                self.start_track(CH_FADE, 0.0, 1.0, tr);
                self.dirty_paint = true;
                self.dirty_props = true;
            }
            // The label's ink has one owner, `react_ink` with `Motion::Ink`
            // (F-579): a hover's or a select's `Sweep::Ink` eases nothing
            // here, so it never arms an ink fade without its two inks.
            Sweep::Ink | Sweep::Flip | Sweep::Fade(_) | Sweep::Scale => {}
        }
    }

    /// An ink change takes the motion of its cause (F-579, owner 2026-12-01).
    /// A press-in or a select changes the ink in the change's own frame, so
    /// a press confirms at once; a hover or a release eases it as a
    /// cross-fade from the ink it leaves, never from transparent. Any other
    /// cause flips. The click fires on release whatever the ink does.
    fn react_ink(
        &mut self,
        motion: &mut ChassisMotion,
        recipe: &Recipe,
        cues: Cues,
        from: Token,
        to: Token,
    ) {
        let flips = cues.contains(Cue::PressIn)
            || cues.contains(Cue::Select)
            || cues.contains(Cue::Deselect);
        let eases = !flips
            && from != to
            && (cues.contains(Cue::Release)
                || cues.contains(Cue::HoverIn)
                || cues.contains(Cue::HoverOut));
        if eases {
            self.apply_ink(motion, recipe, from, to);
        } else {
            self.flip_ink(motion);
        }
    }

    /// Start or turn a hover's or a release's ink cross-fade on `CH_FADE`
    /// (F-579): the label in `from` stays under the one in `to`, which fades
    /// in on `row(1)`.
    ///
    /// A change back to either ink of a cross-fade still running and alone
    /// on `CH_FADE` (a pointer crossing a key inside the ease) retargets its
    /// track, C0, toward that ink: 1.0 for its `over` ink, 0.0 for its
    /// `under` ink. Any other change while a cross-fade runs (a third ink,
    /// or a track shared with a layer or ring fade) starts a fresh one from
    /// the running pair's ink that shows most, so the label steps by at most
    /// half the old blend; where that ink is `to` already, it flips. A change
    /// from or to `Clear` flips. With no ease allowed (motion off, muted, an
    /// instant `Motion::Ink`), it flips.
    fn apply_ink(&mut self, motion: &mut ChassisMotion, recipe: &Recipe, from: Token, to: Token) {
        let ink_tr = recipe.motion[Motion::Ink as usize];
        if self.motion_allowed && ink_tr.ms > 0 && matches!(ink_tr.sweep, Sweep::Ink) {
            let alone = !self.started_fade_this_event && motion.fade_mask == 0 && !motion.ring_fade;
            // The pair is what the label shows only while the ink this event
            // leaves is the one the track heads for: after a rebind or a feel
            // switch mid-ease, Paint draws the live ink alone, so the change
            // starts from that ink, never from the stale pair.
            let live = (motion.ink_fade || self.ink_dropped) && from == motion.ink_to;
            if motion.ink_fade && alone && live {
                let back = if to == motion.ink_over {
                    Some(1.0)
                } else if to == motion.ink_under {
                    Some(0.0)
                } else {
                    None
                };
                if let Some(target) = back {
                    motion.ink_to = to;
                    self.started_fade_this_event = true;
                    self.start_track(CH_FADE, 1.0, target, ink_tr);
                    self.dirty_paint = true;
                    self.dirty_props = true;
                    return;
                }
            }
            let under = if live { motion.nearer_ink() } else { from };
            // Nothing to cross-fade from or to (a `Clear` ink draws no
            // label): the change flips, so a label never lingers at full
            // opacity for the ease and then drops.
            if under == to || under == Token::Clear || to == Token::Clear {
                self.flip_ink(motion);
                return;
            }
            if motion.ink_fade && alone {
                self.cx.lease().cancel_animation(self.node, CH_FADE);
            }
            if !self.started_fade_this_event && (motion.fade_mask != 0 || motion.ring_fade) {
                motion.fade_mask = 0;
                motion.ring_fade = false;
                self.cx.lease().cancel_animation(self.node, CH_FADE);
            }
            motion.ink_fade = true;
            motion.ink_under = under;
            motion.ink_over = to;
            motion.ink_to = to;
            motion.ink_unsampled = true;
            self.started_fade_this_event = true;
            self.start_track(CH_FADE, 0.0, 1.0, ink_tr);
            self.dirty_paint = true;
            self.dirty_props = true;
        } else {
            self.flip_ink(motion);
        }
    }

    /// An ink change caused by a press-in or a select lands in its own frame
    /// (F-579). An ink ease still running is dropped, so the label leaves
    /// `row(1)` and shows the new ink at full opacity. A layer or ring fade
    /// sharing `CH_FADE` keeps its track; with neither, the track is the ink
    /// ease's alone and goes with it.
    fn flip_ink(&mut self, motion: &mut ChassisMotion) {
        if !motion.ink_fade {
            return;
        }
        motion.ink_fade = false;
        if motion.fade_mask == 0 && !motion.ring_fade {
            self.cx.lease().cancel_animation(self.node, CH_FADE);
        }
        if motion.last_opacity != 1.0 {
            self.dirty_props = true;
        }
        self.dirty_paint = true;
    }

    /// Start or retarget the part's focus-ring focus-in fade on `CH_FADE`.
    fn apply_focus_ring(&mut self, motion: &mut ChassisMotion, ring: &Recipe) {
        let tr = pick_ring_transition(ring);
        if self.motion_allowed && tr.ms > 0 && matches!(tr.sweep, Sweep::Fade(mask) if mask != 0) {
            if !self.started_fade_this_event && (motion.fade_mask != 0 || motion.ink_fade) {
                motion.fade_mask = 0;
                motion.ink_fade = false;
                self.cx.lease().cancel_animation(self.node, CH_FADE);
            }
            motion.ring_fade = true;
            self.started_fade_this_event = true;
            self.start_track(CH_FADE, 0.0, 1.0, tr);
            self.dirty_paint = true;
            self.dirty_props = true;
        }
    }

    /// Cancel any armed press-release or fade/ink track when disabled, muted,
    /// or `MotionMode::Off`.
    fn clear_disallowed(&mut self, motion: &mut ChassisMotion, disabled: bool) {
        if disabled {
            motion.held = false;
        }
        let had_fade = motion.fade_mask != 0 || motion.ring_fade || motion.ink_fade;
        let had_release = !motion.held && motion.press_t != 0.0;
        let cancelled_fade = self.cx.lease().cancel_animation(self.node, CH_FADE);
        let cancelled_press = self.cx.lease().cancel_animation(self.node, CH_PRESS);
        if !had_fade
            && !had_release
            && !cancelled_fade
            && !cancelled_press
            && motion.last_opacity == 1.0
            && (motion.held || motion.last_affine == IDENTITY_AFFINE)
        {
            return;
        }
        let was_active = motion.is_active();
        if had_release {
            motion.press_t = 0.0;
        }
        motion.fade_mask = 0;
        motion.ring_fade = false;
        motion.ink_fade = false;
        self.dirty_props = true;
        if was_active && !motion.is_active() {
            self.dirty_paint = true;
        }
    }

    /// Mark accumulated `Paint` / `Props` dirty lanes on the node.
    fn flush_dirty(self) {
        let mut lanes = LaneBits::NONE;
        if self.dirty_paint {
            lanes |= PAINT_LANE;
        }
        if self.dirty_props {
            lanes |= PROPS_LANE;
        }
        if lanes != LaneBits::NONE {
            self.cx.lease().dirty(self.node, lanes);
        }
    }
}

/// Select the focus ring's active transition (`Motion::Select` preferred, else `Motion::Hover`).
const fn pick_ring_transition(ring: &Recipe) -> Transition {
    let sel = ring.motion[Motion::Select as usize];
    if sel.ms > 0 {
        sel
    } else {
        ring.motion[Motion::Hover as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    use kui_core::input::{
        Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text,
    };
    use kui_core::layout::Size;
    use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeKind};
    use kui_core::phase::{Body, Config, MeasureCx, Phases, Rd, lane};
    use kui_records::{FrameDelta, QuadRec, QuadVariant};

    use crate::catalog::{Catalog, PartId, PartSpec, room};
    use crate::dashboard;
    use crate::feel::{Curve, MOTIONS, PartDraw, paint_part, paint_part_styled};
    use crate::look::{Theme, WidgetInput, WidgetProps};
    use crate::probe;
    use crate::{Component, Ui, Widget};

    const RING_FADE: [Transition; MOTIONS] = [
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
        Transition {
            ms: 110,
            curve: Curve::Ease,
            sweep: Sweep::Fade(0b001),
        },
    ];
    const KEY_SCALE_RELEASE: [Transition; MOTIONS] = [
        Transition::INSTANT,
        Transition {
            ms: 110,
            curve: Curve::EaseOut,
            sweep: Sweep::Scale,
        },
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
    ];

    static FADE_FOCUS_RING: Recipe = Recipe {
        motion: RING_FADE,
        ..*probe::FEEL.recipe(Part::FOCUS_RING, Finish::Neutral)
    };
    static ANIM_KEY: Recipe = Recipe {
        press: Press {
            scale: 0.982,
            dy: 0.0,
        },
        motion: KEY_SCALE_RELEASE,
        ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
    };
    static SCALED_MICRO: Recipe = Recipe {
        press: Press {
            scale: 0.982,
            dy: 0.0,
        },
        motion: [Transition::INSTANT; MOTIONS],
        ..*probe::FEEL.recipe(Part::MICRO_KEY, Finish::Neutral)
    };
    static UNSCALED_MICRO: Recipe = Recipe {
        press: Press {
            scale: 1.0,
            dy: 0.5,
        },
        motion: [Transition::INSTANT; MOTIONS],
        ..*probe::FEEL.recipe(Part::MICRO_KEY, Finish::Neutral)
    };
    static STRIP_KEY_RECIPE: Recipe = Recipe {
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
        ..*probe::FEEL.recipe(Part::STRIP_KEY, Finish::Neutral)
    };
    static SCALED_FEEL: Feel = probe::FEEL
        .derive("scaled-feel")
        .part(Part::KEY, &ANIM_KEY)
        .part(Part::FOCUS_RING, &FADE_FOCUS_RING)
        .part(Part::MICRO_KEY, &SCALED_MICRO)
        .part(Part::STRIP_KEY, &STRIP_KEY_RECIPE);
    static UNSCALED_FEEL: Feel = probe::FEEL
        .derive("unscaled-feel")
        .part(Part::KEY, &ANIM_KEY)
        .part(Part::FOCUS_RING, &FADE_FOCUS_RING)
        .part(Part::MICRO_KEY, &UNSCALED_MICRO)
        .part(Part::STRIP_KEY, &STRIP_KEY_RECIPE);

    #[derive(Clone, Copy, PartialEq)]
    struct PartControl {
        part: Part,
        checked: Option<bool>,
    }

    struct PartControlBody {
        interaction: Interaction,
        motion: ChassisMotion,
    }

    impl Body for PartControlBody {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(80.0, 32.0))
        }

        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let w = rd.widget::<PartControl>();
            let recipe = w.look.recipe(rd, w.part, Finish::Neutral);
            let ring = if self.interaction.ring(true) {
                w.part.ring().map(|r| w.look.recipe(rd, r, Finish::Neutral))
            } else {
                None
            };
            let size = cx.size();
            self.motion.note_size(cx, size);
            let state = match w.checked {
                Some(true) => State::Selected,
                _ => self.interaction.state(true),
            };
            let draw = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]).ring(ring);
            if self.motion.is_active() {
                let cr = if self.motion.tracks_size() {
                    self.motion.chassis_row(cx)
                } else {
                    None
                };
                let fr = if self.motion.has_fade() {
                    cx.row(1)
                } else {
                    None
                };
                let _ = paint_part_styled(
                    cx,
                    w.look,
                    draw,
                    cr,
                    fr,
                    self.motion.fade_mask(),
                    self.motion.ring_fade(),
                );
            } else {
                let _ = paint_part(cx, w.look, draw);
            }
        }

        fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
            let w = rd.widget::<PartControl>();
            self.motion.write_props(cx, w.look, true);
        }

        fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> kui_core::input::Handled {
            let Some(w) = cx.widget::<PartControl>() else {
                return kui_core::input::Handled::No;
            };
            let (look, part, checked) = (w.look, w.part, w.checked);
            react_with(
                cx,
                &mut self.interaction,
                &mut self.motion,
                event,
                ReactSpec {
                    target: ControlTarget::new(look, part, Finish::Neutral, true),
                    pinned: None,
                    checked,
                    fx: FxOverride::Theme,
                },
                |i| match checked {
                    Some(true) => State::Selected,
                    _ => i.state(true),
                },
            )
            .handled
        }
    }

    impl Widget for PartControl {
        type Body = PartControlBody;
        fn spec(&self) -> MountSpec {
            let ch = self.part.chassis();
            MountSpec {
                flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE,
                reserve: ch.reserve,
                rows: ch.rows,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 241)).segment(ch.segment)
            }
        }
        fn make() -> PartControlBody {
            PartControlBody {
                interaction: Interaction::default(),
                motion: ChassisMotion::default(),
            }
        }
    }

    #[derive(PartialEq)]
    struct One(Part, Option<bool>);
    impl Component for One {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(PartControl {
                part: self.0,
                checked: self.1,
            });
        }
    }

    /// An app catalog with one part of no rows that lends KEY's row: its
    /// recipe presses, but the part has no row to press on.
    static ROWLESS_SPECS: [PartSpec; 1] = [PartSpec::new(5, &room::KEY)
        .falls_back_to(Part::KEY.id())
        .named("ROWLESS", PartId::of(CatalogId::app(0), 0))];
    static ROWLESS_CATALOG: Catalog =
        Catalog::new(CatalogId::app(0), "rowless", &[], &ROWLESS_SPECS);
    const ROWLESS: Part = Part::of(&ROWLESS_SPECS[0]);

    fn drive_part(
        feel: &'static Feel,
        part: Part,
        checked: Option<bool>,
    ) -> (usize, bool, u64, u64, u64, Vec<QuadRec>) {
        let t0 = Instant::now();
        let theme = Theme::new(probe::SCHEME, probe::PALETTE, feel);
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(120, 60, 1.0);
        let themes = theme.install_with(
            &mut unrooted.lease(),
            &[&crate::dashboard::CATALOG, &ROWLESS_CATALOG],
        );
        let mut phases = unrooted.root(themes.root(One(part, checked)));
        let mut delta = FrameDelta::new();
        phases.frame_sampled(true, t0, &mut delta);
        delta.reset();

        // Tab to focus-in (focus-visible).
        let mut pending = Pending::new();
        let tab_in = |t: Instant, pressed: bool| Input::Key {
            key: Key::Named(NamedKey::Tab),
            code: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: Text::EMPTY,
            command: None,
            stamp: Stamp::at(t),
        };
        let t1 = t0 + Duration::from_millis(10);
        pending.push(tab_in(t1, true));
        pending.push(tab_in(t1, false));
        let before_focus = phases.visits();
        phases.dispatch(&mut pending, t1);
        phases.frame_sampled(false, t1, &mut delta);
        let focus_anims = phases.active_animations();
        let focus_wants = phases.wants_frame();
        let focus_props = phases.visits().since(before_focus).lane(PROPS);
        let focus_quads: Vec<QuadRec> = delta
            .segments()
            .iter()
            .flat_map(|s| delta.runs_of(s).iter())
            .filter_map(|r| delta.run_records::<QuadRec>(r))
            .flatten()
            .copied()
            .collect();
        delta.reset();

        // Advance past any focus ring fade, then hover, press, release.
        let t2 = t1 + Duration::from_millis(200);
        phases.frame_sampled(false, t2, &mut delta);
        delta.reset();

        let pt = Point::new(20.0, 16.0);
        pending.push(Input::Move {
            at: pt,
            stamp: Stamp::at(t2),
        });
        phases.dispatch(&mut pending, t2);
        phases.frame_sampled(false, t2, &mut delta);
        delta.reset();
        assert_eq!(phases.active_animations(), 0, "{part:?} hover anims");

        let t3 = t2 + Duration::from_millis(10);
        let before_press = phases.visits();
        pending.push(Input::Down {
            button: Pointer::Primary,
            at: pt,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(t3),
        });
        phases.dispatch(&mut pending, t3);
        phases.frame_sampled(false, t3, &mut delta);
        let press_props = phases.visits().since(before_press).lane(PROPS);
        assert_eq!(phases.active_animations(), 0, "{part:?} press anims");
        delta.reset();

        let t4 = t3 + Duration::from_millis(10);
        let before_rel = phases.visits();
        pending.push(Input::Up {
            button: Pointer::Primary,
            at: pt,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(t4),
        });
        phases.dispatch(&mut pending, t4);
        phases.frame_sampled(false, t4, &mut delta);
        let rel_props = phases.visits().since(before_rel).lane(PROPS);
        if part != Part::KEY {
            assert_eq!(phases.active_animations(), 0, "{part:?} release anims");
            assert!(!phases.wants_frame(), "{part:?} release wants_frame");
        }
        (
            focus_anims,
            focus_wants,
            focus_props,
            press_props,
            rel_props,
            focus_quads,
        )
    }

    /// MT-D6 §11 test 9: nothing animates on the new interactive parts except
    /// the outside `FOCUS_RING` on standalone `MICRO_KEY` and `STRIP_KEY`.
    #[test]
    fn nothing_animates_but_the_outside_focus_ring() {
        for feel in [&SCALED_FEEL, &UNSCALED_FEEL] {
            // (a) Segments and ACTION_PAD: 0 tracks, 0 frames, 0 Props, flush SEGMENT_RING inside box.
            for (part, checked) in [
                (Part::GROUP_SEGMENT, Some(false)),
                (Part::STRIP_SEGMENT, Some(false)),
                (dashboard::ACTION_PAD, Some(false)),
            ] {
                let (focus_anims, focus_wants, focus_props, press_props, rel_props, quads) =
                    drive_part(feel, part, checked);
                assert_eq!(focus_anims, 0, "{} {part:?} focus anims", feel.name);
                assert!(!focus_wants, "{} {part:?} focus wants_frame", feel.name);
                assert_eq!(focus_props, 0, "{} {part:?} focus props", feel.name);
                assert_eq!(press_props, 0, "{} {part:?} press props", feel.name);
                assert_eq!(rel_props, 0, "{} {part:?} release props", feel.name);
                let ring = quads
                    .iter()
                    .find(|q| {
                        q.variant() == Some(QuadVariant::Rect)
                            && q.fill_paint() == Some(kui_records::Paint::CLEAR)
                    })
                    .expect("flush SEGMENT_RING drawn");
                assert_eq!(
                    ring.rect,
                    [0.0, 0.0, 80.0, 32.0],
                    "SEGMENT_RING is flush inside box"
                );
            }

            // (b) Standalone MICRO_KEY and STRIP_KEY: FOCUS_RING fade on focus-in, outside box;
            // MICRO_KEY under SCALED_FEEL dirties Props once on press & release (scale != 1.0).
            for part in [Part::MICRO_KEY, Part::STRIP_KEY] {
                let (focus_anims, focus_wants, _focus_props, press_props, rel_props, quads) =
                    drive_part(feel, part, None);
                assert_eq!(focus_anims, 1, "{} {part:?} FOCUS_RING CH_FADE", feel.name);
                assert!(focus_wants, "{} {part:?} focus wants_frame", feel.name);
                let ring = quads
                    .iter()
                    .find(|q| {
                        q.variant() == Some(QuadVariant::Rect)
                            && q.fill_paint() == Some(kui_records::Paint::CLEAR)
                    })
                    .expect("outside FOCUS_RING drawn");
                assert!(
                    ring.rect[0] < 0.0 && ring.rect[2] > 80.0,
                    "FOCUS_RING grows outside box"
                );
                let expect_scale_props =
                    std::ptr::eq(feel, &raw const SCALED_FEEL) && part == Part::MICRO_KEY;
                let want = u64::from(expect_scale_props);
                assert_eq!(press_props, want, "{} {part:?} press props", feel.name);
                assert_eq!(rel_props, want, "{} {part:?} release props", feel.name);
            }

            // Positive control: KEY still starts its FOCUS_RING fade.
            let (key_anims, key_wants, ..) = drive_part(feel, Part::KEY, None);
            assert_eq!(
                key_anims, 1,
                "positive control: KEY starts its FOCUS_RING fade"
            );
            assert!(key_wants);
        }
    }

    /// A part with no rows that lends a pressing recipe draws it statically:
    /// no press scale, no fade and no `Props`, where KEY under the same feel
    /// presses (the fallback rule: motion only where the part has rows).
    #[test]
    fn rowless_fallback_draws_static() {
        assert_eq!(ROWLESS.chassis().rows, 0);
        assert!(std::ptr::eq(
            SCALED_FEEL.recipe(ROWLESS, Finish::Neutral),
            &raw const ANIM_KEY
        ));
        assert_ne!(
            ANIM_KEY.press.scale, 1.0,
            "control: the lent recipe presses"
        );
        let (focus_anims, focus_wants, focus_props, press_props, rel_props, _) =
            drive_part(&SCALED_FEEL, ROWLESS, None);
        assert_eq!(focus_anims, 0, "no ring to fade");
        assert!(!focus_wants);
        assert_eq!(
            (focus_props, press_props, rel_props),
            (0, 0, 0),
            "a part with no rows runs no Props on focus, press or release"
        );
    }
}
