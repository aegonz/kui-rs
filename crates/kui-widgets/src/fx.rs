//! Closed-form overlay-band visual effects (`WFX1b` / `WFX2`, look/motion
//! design §3.2–§3.5, §5, §6.4–§6.5).
//!
//! An effect is pure data attached to a theme [`Feel`] per
//! `(Part, Finish)` or overridden per control instance via `.fx` / `.fx_also`.
//! At a [`Cue`], the control resolves the recipe untracked, maps its
//! [`Token`]s to palette slots through its [`Look`] (never literal RGBA),
//! computes the local `[0..w, 0..h]` [`Anchor`], and hands closed-form
//! [`EmitterRec`] records to the window's overlay-band table keyed by
//! `(node, slot)` so auto-repeat restarts in place without stacking bursts.
//!
//! State-bound looping [`Ambient`] effects attach to [`EffectSet::ambient`].
//! [`AmbientKind::Drift`] emits a closed-form `life_ms == 0` overlay-band
//! emitter whose occlusion stop/resume, out-of-view culling, perceptual-step
//! pacing, `MotionMode::{Calm, Off}`, and opt-in idle timeout are enforced by
//! `kui-core`; [`AmbientKind::Pulse`] stays gated off by
//! [`crate::feel::fidelity::AMBIENT_PULSES`] until R5 dirty-subtree row resolve
//! (`w-design` ruling 10).

use std::ops::{BitOr, BitOrAssign};

use kui_core::anim::Curve;
use kui_core::input::Point;
use kui_core::layout::Size;
use kui_core::node::NodeId;
use kui_records::{
    BurstSpec, EmitterBlend, EmitterCurve, EmitterRec, EmitterShape, RingSpec, RowIndex,
};

use crate::chassis::{CUES, Cue};
use crate::feel::{Feel, Finish, Part, STATES, State};
use crate::look::Look;
use crate::theme::{CHROME_TOKENS, Token};

/// Maximum emitters in a single [`EffectRecipe`] (§3.4).
pub const FX_EMITTERS: usize = 2;

/// Maximum particles in a single [`Emitter::Burst`] (§3.4).
pub const FX_PARTICLES: u16 = 64;

/// Maximum finite one-shot lifetime in milliseconds (§3.4).
pub const FX_LIFE_MS: u16 = 1_200;

/// Maximum logical-point reach outside a control's bounds (§3.4).
pub const FX_REACH: f32 = 96.0;

/// Minimum allowed cycle period (ms) for an [`Ambient`] pulse or drift.
pub const MIN_AMBIENT_PERIOD_MS: u16 = 100;

/// Reserved overlay-band slot on each control for its [`AmbientKind::Drift`]
/// emitter, disjoint from all one-shot cue slots `0..(CUES * FX_EMITTERS)`.
pub const AMBIENT_DRIFT_SLOT: u8 = (CUES * FX_EMITTERS) as u8;

/// Bitset of control visual [`State`]s (plus visible keyboard focus) in which
/// an [`Ambient`] effect is active (§5 #3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct States(u8);

impl States {
    /// Empty state set (refused by [`Ambient::fits`]).
    pub const EMPTY: Self = Self(0);
    /// Resting idle state.
    pub const IDLE: Self = Self::of(State::Idle);
    /// Pointer hover state.
    pub const HOVER: Self = Self::of(State::Hover);
    /// Pressed / held state.
    pub const PRESSED: Self = Self::of(State::Pressed);
    /// Latched / selected state.
    pub const SELECTED: Self = Self::of(State::Selected);
    /// Disabled state.
    pub const DISABLED: Self = Self::of(State::Disabled);
    /// Blocked state.
    pub const BLOCKED: Self = Self::of(State::Blocked);
    /// Refused state.
    pub const REFUSED: Self = Self::of(State::Refused);
    /// Visible keyboard focus ring active on the control.
    pub const FOCUS: Self = Self(1u8 << (STATES as u8));
    /// All seven visual [`State`] variants.
    pub const ALL: Self = Self((1u8 << STATES) - 1);

    /// Singleton set containing `state`.
    #[must_use]
    pub const fn of(state: State) -> Self {
        Self(1u8 << (state as u8))
    }

    /// Raw bitmask.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether no state bit is set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether `state` is in this set.
    #[must_use]
    pub const fn contains(self, state: State) -> bool {
        self.0 & (1u8 << (state as u8)) != 0
    }

    /// Whether [`Self::FOCUS`] is in this set.
    #[must_use]
    pub const fn contains_focus(self) -> bool {
        self.0 & Self::FOCUS.0 != 0
    }

    /// Whether this set matches a control in visual `state` with visible
    /// keyboard focus `focused`.
    #[must_use]
    pub const fn matches(self, state: State, focused: bool) -> bool {
        self.contains(state) || (focused && self.contains_focus())
    }

    /// Union of `self` and `other`.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Return `self` with `state` added.
    #[must_use]
    pub const fn with(self, state: State) -> Self {
        Self(self.0 | (1u8 << (state as u8)))
    }
}

impl From<State> for States {
    fn from(state: State) -> Self {
        Self::of(state)
    }
}

impl BitOr for States {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOr<State> for States {
    type Output = Self;

    fn bitor(self, rhs: State) -> Self::Output {
        self.with(rhs)
    }
}

impl BitOr for State {
    type Output = States;

    fn bitor(self, rhs: Self) -> Self::Output {
        States::of(self).with(rhs)
    }
}

impl BitOrAssign for States {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitOrAssign<State> for States {
    fn bitor_assign(&mut self, rhs: State) {
        self.0 |= 1u8 << (rhs as u8);
    }
}

/// Kind of state-gated ambient loop declared in [`EffectSet::ambient`]
/// (`WFX2`, look/motion design §5).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AmbientKind {
    /// Periodic opacity breathing on the control's opacity row (`row(1)`).
    ///
    /// Validated at compile time by [`Ambient::fits`], and gated off at run
    /// time by [`crate::feel::fidelity::AMBIENT_PULSES`] (`false`) until R5
    /// dirty-subtree row resolve (`w-design` ruling 10).
    Pulse {
        /// `[min, max]` opacity bounds in `0.0..=1.0` (`min <= max`).
        opacity: [f32; 2],
        /// Full ping-pong cycle period in milliseconds
        /// (`>= MIN_AMBIENT_PERIOD_MS`).
        period_ms: u16,
        /// Easing curve applied to each half-cycle.
        curve: Curve,
    },
    /// Continuous closed-form overlay-band emitter (`life_ms == 0`), rendered
    /// in `Layer::Overlay` with 60 s shader rebasing and zero per-frame record
    /// writes.
    Drift {
        /// Closed-form GPU emitter (palette token only; [`Token::Clear`]
        /// refused by [`Ambient::fits`]).
        emitter: Emitter,
        /// Cycle period in milliseconds (`>= MIN_AMBIENT_PERIOD_MS`).
        period_ms: u16,
        /// Anchor point within the control's local `[0..w, 0..h]` bounds.
        anchor: Anchor,
        /// Maximum logical-point reach outside the control (`0.0..=FX_REACH`).
        reach: f32,
    },
}

/// Declarative, state-bound ambient effect attached via [`EffectSet::ambient`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ambient {
    /// Control states (and/or visible keyboard focus) in which the ambient
    /// effect runs (§5 #3).
    pub when: States,
    /// Pulse (gated off until R5) or Drift (overlay-band emitter).
    pub kind: AmbientKind,
}

impl Ambient {
    /// Whether this ambient declaration satisfies all compile-time `WFX2`
    /// invariants: a non-empty `when`, finite parameters, `period_ms >= 100`,
    /// an emitter that fits, and a drift that stays within its `reach` over
    /// one period ([`Emitter::extent`], review S5). A drift anchored at
    /// [`Anchor::Pointer`] is refused: `Props` has no pointer (review M6).
    #[must_use]
    pub const fn fits(&self) -> bool {
        if self.when.is_empty() {
            return false;
        }
        match self.kind {
            AmbientKind::Pulse {
                opacity,
                period_ms,
                curve,
            } => {
                period_ms >= MIN_AMBIENT_PERIOD_MS
                    && opacity[0].is_finite()
                    && opacity[1].is_finite()
                    && opacity[0] >= 0.0
                    && opacity[0] <= 1.0
                    && opacity[1] >= 0.0
                    && opacity[1] <= 1.0
                    && opacity[0] <= opacity[1]
                    && curve_is_finite(curve)
            }
            AmbientKind::Drift {
                emitter,
                period_ms,
                anchor,
                reach,
            } => {
                period_ms >= MIN_AMBIENT_PERIOD_MS
                    && !matches!(anchor, Anchor::Pointer)
                    && reach.is_finite()
                    && reach >= 0.0
                    && reach <= FX_REACH
                    && emitter.fits()
                    && emitter.extent(period_ms) <= reach
            }
        }
    }

    /// Whether this ambient effect is a [`AmbientKind::Pulse`].
    #[must_use]
    pub const fn is_pulse(&self) -> bool {
        matches!(self.kind, AmbientKind::Pulse { .. })
    }

    /// Whether this ambient effect is a [`AmbientKind::Drift`].
    #[must_use]
    pub const fn is_drift(&self) -> bool {
        matches!(self.kind, AmbientKind::Drift { .. })
    }
}

/// Reserved sound identifier for cue audio hooks (always [`SoundId::NONE`] in
/// `WFX1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SoundId(u16);

impl SoundId {
    /// No sound cue.
    pub const NONE: Self = Self(0);

    /// Construct a sound identifier from its numeric slot.
    #[must_use]
    pub const fn new(id: u16) -> Self {
        Self(id)
    }

    /// Raw numeric identifier (`0` is [`Self::NONE`]).
    #[must_use]
    pub const fn raw(self) -> u16 {
        self.0
    }

    /// Whether this sound identifier is [`Self::NONE`].
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }
}

/// Edge of a control's local `[0..w, 0..h]` bounding box for [`Anchor::Edge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    /// Top midpoint `[w / 2, 0]`.
    Top,
    /// Right midpoint `[w, h / 2]`.
    Right,
    /// Bottom midpoint `[w / 2, h]`.
    Bottom,
    /// Left midpoint `[0, h / 2]`.
    Left,
}

/// Emission origin in the control's local `[0..w, 0..h]` coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Anchor {
    /// Centre of the control `[w / 2, h / 2]`.
    #[default]
    Center,
    /// Event pointer position clamped to `[0..w, 0..h]`, falling back to
    /// [`Self::Center`] for keyboard or `Props`-driven cues.
    Pointer,
    /// Midpoint of the named control edge.
    Edge(Side),
}

/// Blending mode for an overlay-band [`Emitter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Blend {
    /// Standard premultiplied source-over blending.
    #[default]
    Over,
    /// Additive glow blending (outputs premultiplied RGB with alpha `0`).
    Add,
}

impl Blend {
    const fn to_record(self) -> EmitterBlend {
        match self {
            Self::Over => EmitterBlend::Over,
            Self::Add => EmitterBlend::Add,
        }
    }
}

/// Sprite geometry for [`Emitter::Burst`] particles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Sprite {
    /// Soft anti-aliased disc.
    #[default]
    Dot,
    /// Velocity-aligned spark capsule.
    Spark,
}

impl Sprite {
    const fn to_record(self) -> EmitterShape {
        match self {
            Self::Dot => EmitterShape::Disc,
            Self::Spark => EmitterShape::Spark,
        }
    }
}

/// One closed-form GPU emitter in an [`EffectRecipe`].
///
/// Effect colours are strictly palette [`Token`]s (never literal RGBA),
/// resolved through the widget's [`Look`] at cue playback so scheme and palette
/// switches recolour in-flight effects in the same frame with zero record
/// writes.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Emitter {
    /// Deterministic instanced particle burst with exponential drag and
    /// gravity.
    Burst {
        /// Number of particles in `1..=FX_PARTICLES`.
        count: u16,
        /// Initial speed range `[min, max]` in logical points per second
        /// (`0.0 <= min <= max`).
        speed: [f32; 2],
        /// Emission cone `[centre_deg, spread_deg]` in degrees
        /// (`spread_deg` in `0.0..=360.0`).
        cone: [f32; 2],
        /// Downward acceleration in logical points per second squared.
        gravity: f32,
        /// Exponential velocity drag coefficient (`>= 0.0`).
        drag: f32,
        /// Particle diameter `[start, end]` in logical points
        /// (`>= 0.0`, at least one `> 0.0`).
        size: [f32; 2],
        /// Alpha fade curve over the lifetime.
        fade: Curve,
        /// Palette colour token ([`Token::Clear`] is refused by
        /// [`Emitter::fits`]).
        token: Token,
        /// Blending mode.
        blend: Blend,
        /// Particle sprite shape.
        shape: Sprite,
    },
    /// Expanding anti-aliased stroke ripple.
    Ring {
        /// Starting radius in logical points (`>= 0.0`).
        from: f32,
        /// Ending radius in logical points (`>= 0.0`).
        to: f32,
        /// Stroke width `[start, end]` in logical points
        /// (`>= 0.0`, at least one `> 0.0`).
        width: [f32; 2],
        /// Radius expansion easing curve.
        ease: Curve,
        /// Alpha fade curve over the lifetime.
        fade: Curve,
        /// Palette colour token ([`Token::Clear`] is refused by
        /// [`Emitter::fits`]).
        token: Token,
        /// Blending mode.
        blend: Blend,
    },
}

const fn curve_is_finite(curve: Curve) -> bool {
    match curve {
        Curve::Linear | Curve::EaseOut | Curve::EaseInOut | Curve::Snap => true,
        Curve::CubicBezier([x1, y1, x2, y2]) => {
            x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite()
        }
    }
}

/// The emitter's form of `curve`, when it has one: the shader draws
/// linear, ease-out and ease-in-out only, so [`Curve::Snap`] and a
/// [`Curve::CubicBezier`] have none, and [`Emitter::fits`] refuses them
/// (review S6: never a guess at the nearest).
const fn to_emitter_curve(curve: Curve) -> Option<EmitterCurve> {
    match curve {
        Curve::Linear => Some(EmitterCurve::Linear),
        Curve::EaseOut => Some(EmitterCurve::EaseOut),
        Curve::EaseInOut => Some(EmitterCurve::EaseInOut),
        Curve::Snap | Curve::CubicBezier(_) => None,
    }
}

/// [`Sprite::Spark`]'s greatest half-length over its radius (the shader's
/// `SPARK_MAX_LEN_SCALE`, which a test keeps equal: review S5's reach bound
/// depends on it).
const SPARK_MAX_LEN_SCALE: f32 = 5.0;

impl Emitter {
    /// Whether this emitter satisfies all compile-time `WFX1` budgets and
    /// finite-parameter invariants.
    #[must_use]
    pub const fn fits(&self) -> bool {
        match *self {
            Self::Burst {
                count,
                speed,
                cone,
                gravity,
                drag,
                size,
                fade,
                token,
                ..
            } => {
                count >= 1
                    && count <= FX_PARTICLES
                    && speed[0].is_finite()
                    && speed[1].is_finite()
                    && speed[0] >= 0.0
                    && speed[1] >= speed[0]
                    && cone[0].is_finite()
                    && cone[1].is_finite()
                    && cone[1] >= 0.0
                    && cone[1] <= 360.0
                    && gravity.is_finite()
                    && drag.is_finite()
                    && drag >= 0.0
                    && size[0].is_finite()
                    && size[1].is_finite()
                    && size[0] >= 0.0
                    && size[1] >= 0.0
                    && (size[0] > 0.0 || size[1] > 0.0)
                    && to_emitter_curve(fade).is_some()
                    && !matches!(token, Token::Clear)
            }
            Self::Ring {
                from,
                to,
                width,
                ease,
                fade,
                token,
                ..
            } => {
                from.is_finite()
                    && to.is_finite()
                    && from >= 0.0
                    && to >= 0.0
                    && width[0].is_finite()
                    && width[1].is_finite()
                    && width[0] >= 0.0
                    && width[1] >= 0.0
                    && (width[0] > 0.0 || width[1] > 0.0)
                    && to_emitter_curve(ease).is_some()
                    && to_emitter_curve(fade).is_some()
                    && !matches!(token, Token::Clear)
            }
        }
    }

    /// A conservative bound, in logical points, on how far this emitter
    /// draws from its anchor over its first `ms` milliseconds of age (a
    /// one-shot's life, a drift's period): a burst particle's farthest
    /// travel, `speed_max · min(t, 1 / drag) + ½·|gravity|·t²`, plus its
    /// sprite's half-extent (a spark's half-length is at most five times its
    /// radius); a ring's outer edge, `max(from, to) + max(width) / 2`. The
    /// anchor lies within the control, so this bounds the reach outside it
    /// (review S5). Meaningful for an emitter that [`Self::fits`].
    #[must_use]
    pub const fn extent(&self, ms: u16) -> f32 {
        let t = ms as f32 * 0.001;
        match *self {
            Self::Burst {
                speed,
                gravity,
                drag,
                size,
                shape,
                ..
            } => {
                let moving = if drag > 0.0 { (1.0 / drag).min(t) } else { t };
                let radius = 0.5 * size[0].max(size[1]);
                let sprite = match shape {
                    Sprite::Dot => radius,
                    Sprite::Spark => radius * SPARK_MAX_LEN_SCALE,
                };
                speed[1] * moving + 0.5 * gravity.abs() * t * t + sprite
            }
            Self::Ring {
                from, to, width, ..
            } => from.max(to) + 0.5 * width[0].max(width[1]),
        }
    }

    /// The palette token this emitter draws in.
    #[must_use]
    pub const fn token(&self) -> Token {
        match *self {
            Self::Burst { token, .. } | Self::Ring { token, .. } => token,
        }
    }

    /// GPU instance count expanded by this emitter (`count` for a burst, `1`
    /// for a ring).
    #[must_use]
    pub const fn particles(&self) -> u16 {
        match *self {
            Self::Burst { count, .. } => count,
            Self::Ring { .. } => 1,
        }
    }
}

/// One cue's closed-form visual effect recipe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectRecipe {
    /// Emitters launched together on the cue (`1..=FX_EMITTERS`).
    pub emitters: &'static [Emitter],
    /// Finite lifetime in milliseconds (`1..=FX_LIFE_MS`; `0` is refused).
    pub life_ms: u16,
    /// Anchor position in the control's local `[0..w, 0..h]` bounds.
    pub anchor: Anchor,
    /// Maximum logical-point reach outside the control (`0.0..=FX_REACH`).
    pub reach: f32,
}

impl EffectRecipe {
    /// Whether this recipe fits within [`FX_EMITTERS`], [`FX_PARTICLES`],
    /// [`FX_LIFE_MS`], [`FX_REACH`], and all emitter invariants, with every
    /// emitter within `reach` over its life ([`Emitter::extent`], review S5).
    #[must_use]
    pub const fn fits(&self) -> bool {
        if self.emitters.is_empty() || self.emitters.len() > FX_EMITTERS {
            return false;
        }
        if self.life_ms == 0 || self.life_ms > FX_LIFE_MS {
            return false;
        }
        if !self.reach.is_finite() || self.reach < 0.0 || self.reach > FX_REACH {
            return false;
        }
        let mut i = 0;
        while i < self.emitters.len() {
            let emitter = &self.emitters[i];
            if !emitter.fits() || emitter.extent(self.life_ms) > self.reach {
                return false;
            }
            i += 1;
        }
        true
    }
}

/// Cue-indexed table of effects (and optional state-bound [`Ambient`] loop)
/// attached to a `(Part, Finish)` in a [`Feel`] or overridden per control
/// instance via `.fx` / `.fx_also`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectSet {
    on: [Option<&'static EffectRecipe>; CUES],
    ambient: Option<&'static Ambient>,
    /// Reserved audio cue table (always [`SoundId::NONE`] in `WFX1`/`WFX2`).
    sound: [SoundId; CUES],
}

impl EffectSet {
    /// An empty effect set: no cue effects and no ambient effect.
    pub const NONE: Self = Self {
        on: [None; CUES],
        ambient: None,
        sound: [SoundId::NONE; CUES],
    };

    /// Return a copy of this set with `recipe` bound to `cue`.
    #[must_use]
    pub const fn on(mut self, cue: Cue, recipe: &'static EffectRecipe) -> Self {
        self.on[cue as usize] = Some(recipe);
        self
    }

    /// Return a copy of this set with state-bound ambient effect `ambient`
    /// attached (§5).
    #[must_use]
    pub const fn ambient(mut self, ambient: &'static Ambient) -> Self {
        self.ambient = Some(ambient);
        self
    }

    /// The effect recipe bound to `cue`, if any.
    #[must_use]
    pub const fn get(&self, cue: Cue) -> Option<&'static EffectRecipe> {
        self.on[cue as usize]
    }

    /// The ambient effect attached to this set, if any.
    #[must_use]
    pub const fn ambient_effect(&self) -> Option<&'static Ambient> {
        self.ambient
    }

    /// Whether this set declares an [`Ambient`] effect.
    #[must_use]
    pub const fn has_ambient(&self) -> bool {
        self.ambient.is_some()
    }

    /// The reserved sound cue slot for `cue` (always [`SoundId::NONE`] in
    /// `WFX1`/`WFX2`).
    #[must_use]
    pub const fn sound_for(&self, cue: Cue) -> SoundId {
        self.sound[cue as usize]
    }

    /// Whether no cue and no ambient effect is declared in this set.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        if self.ambient.is_some() {
            return false;
        }
        let mut i = 0;
        while i < CUES {
            if self.on[i].is_some() {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Whether every cue recipe and ambient entry in this set fits the
    /// compile-time `WFX1`/`WFX2` budgets.
    #[must_use]
    pub const fn fits(&self) -> bool {
        if let Some(ambient) = self.ambient
            && !ambient.fits()
        {
            return false;
        }
        let mut i = 0;
        while i < CUES {
            if let Some(recipe) = self.on[i]
                && !recipe.fits()
            {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Whether every cue recipe and ambient entry in this set fits for `part`.
    /// Every part has the same budgets today, so this is [`Self::fits`]: the
    /// part names where the set attaches, for a budget that comes to differ
    /// by part (review M6).
    #[must_use]
    pub const fn fits_part(&self, _part: Part) -> bool {
        self.fits()
    }
}

/// Per-instance effect override carried by a control (`Button`, `Toggle`).
#[derive(Debug, Clone, Copy, Default)]
pub enum FxOverride {
    /// Inherit the theme feel's [`EffectSet`] for `(part, finish)`.
    #[default]
    Theme,
    /// Replace the theme feel's [`EffectSet`] completely (including
    /// [`EffectSet::NONE`] to silence theme effects).
    Replace(&'static EffectSet),
    /// Overlay non-`None` cue entries on top of the theme feel's [`EffectSet`].
    Overlay(&'static EffectSet),
}

impl PartialEq for FxOverride {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Theme, Self::Theme) => true,
            (Self::Replace(a), Self::Replace(b)) | (Self::Overlay(a), Self::Overlay(b)) => {
                std::ptr::eq(a, b) || *a == *b
            }
            _ => false,
        }
    }
}

impl FxOverride {
    /// Resolve the active [`EffectRecipe`] for `(feel, part, finish, cue)`.
    #[must_use]
    pub const fn resolve(
        self,
        feel: Option<&'static Feel>,
        part: Part,
        finish: Finish,
        cue: Cue,
    ) -> Option<&'static EffectRecipe> {
        match self {
            Self::Theme => match feel {
                Some(f) => f.effect_set(part, finish).get(cue),
                None => None,
            },
            Self::Replace(set) => set.get(cue),
            Self::Overlay(set) => match set.get(cue) {
                Some(recipe) => Some(recipe),
                None => match feel {
                    Some(f) => f.effect_set(part, finish).get(cue),
                    None => None,
                },
            },
        }
    }

    /// Whether this instance installs a `.fx(...)` or `.fx_also(...)` override
    /// (fast single-byte tag check without copying or dereferencing).
    #[inline]
    #[must_use]
    pub(crate) const fn is_override(&self) -> bool {
        !matches!(self, Self::Theme)
    }

    /// Whether this instance override carries its own ambient declaration
    /// (independent of the theme feel).
    #[must_use]
    pub const fn has_own_ambient(self) -> bool {
        match self {
            Self::Theme => false,
            Self::Replace(set) | Self::Overlay(set) => set.has_ambient(),
        }
    }

    /// Resolve the active [`Ambient`] effect for `(feel, part, finish)`
    /// respecting `.fx` replace, `.fx_also` overlay, and [`Feel::is_still`].
    #[must_use]
    pub const fn resolve_ambient(
        self,
        feel: Option<&'static Feel>,
        part: Part,
        finish: Finish,
    ) -> Option<&'static Ambient> {
        match self {
            Self::Theme => match feel {
                Some(f) => f.ambient(part, finish),
                None => None,
            },
            Self::Replace(set) => set.ambient_effect(),
            Self::Overlay(set) => match set.ambient_effect() {
                Some(ambient) => Some(ambient),
                None => match feel {
                    Some(f) => f.ambient(part, finish),
                    None => None,
                },
            },
        }
    }
}

/// Deterministic overlay-band slot for `(cue, emitter_idx)` so re-triggering
/// the same cue on a control restarts its slots in place without stacking
/// bursts.
#[must_use]
pub const fn cue_slot(cue: Cue, emitter_idx: usize) -> u8 {
    (cue as usize * FX_EMITTERS + emitter_idx) as u8
}

/// Resolve `token` to a palette slot index through `look`'s chrome/accent
/// blocks (`None` for [`Token::Clear`]). Never produces a literal colour.
#[must_use]
pub const fn palette_slot(look: Look, token: Token) -> Option<u16> {
    match token {
        Token::Clear => None,
        _ if token.is_accent() => {
            Some(look.accent().base() + (token as u16 - CHROME_TOKENS as u16))
        }
        _ => Some(look.chrome().base() + token as u16),
    }
}

/// Compute `anchor` in the control's local `[0..w, 0..h]` coordinate space.
#[must_use]
pub fn resolve_anchor(anchor: Anchor, size: Size, pointer: Option<Point>) -> [f32; 2] {
    let w = crate::non_negative(size.width);
    let h = crate::non_negative(size.height);
    match anchor {
        Anchor::Center => [0.5 * w, 0.5 * h],
        Anchor::Pointer => match pointer {
            Some(p) if p.x.is_finite() && p.y.is_finite() => [p.x.clamp(0.0, w), p.y.clamp(0.0, h)],
            _ => [0.5 * w, 0.5 * h],
        },
        Anchor::Edge(Side::Top) => [0.5 * w, 0.0],
        Anchor::Edge(Side::Right) => [w, 0.5 * h],
        Anchor::Edge(Side::Bottom) => [0.5 * w, h],
        Anchor::Edge(Side::Left) => [0.0, 0.5 * h],
    }
}

/// Deterministic 32-bit particle seed mixed from `(node, slot, salt)`.
#[must_use]
pub(crate) const fn emitter_seed(node: NodeId, slot: u8, salt: u64) -> u32 {
    let mut x = node.index().wrapping_mul(0x9e37_79b1)
        ^ (slot as u32).wrapping_mul(0x85eb_ca77)
        ^ (salt as u32)
        ^ ((salt >> 32) as u32).wrapping_mul(0xc2b2_ae35);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// Build one resolved [`EmitterRec`] from a declarative [`Emitter`] and
/// [`EffectRecipe`].
///
/// Core stamps it when it publishes. Returns `None` for a clear token, a
/// zero lifetime or a curve the emitter cannot draw.
#[must_use]
pub fn build_emitter_rec(
    emitter: &Emitter,
    recipe: &EffectRecipe,
    look: Look,
    size: Size,
    pointer: Option<Point>,
    row: RowIndex,
    seed: u32,
) -> Option<EmitterRec> {
    if recipe.life_ms == 0 {
        return None;
    }
    let anchor = resolve_anchor(recipe.anchor, size, pointer);
    build_rec(emitter, look, anchor, row, seed, recipe.life_ms)
}

/// Build the looping [`EmitterRec`] of `ambient`'s [`AmbientKind::Drift`].
///
/// It carries its period; core stamps it when it publishes. Returns `None`
/// for a pulse, a clear token, `period_ms < MIN_AMBIENT_PERIOD_MS` or a
/// curve the emitter cannot draw.
#[must_use]
pub fn build_ambient_drift_rec(
    ambient: &Ambient,
    look: Look,
    size: Size,
    row: RowIndex,
    seed: u32,
) -> Option<EmitterRec> {
    let AmbientKind::Drift {
        ref emitter,
        period_ms,
        anchor,
        ..
    } = ambient.kind
    else {
        return None;
    };
    if period_ms < MIN_AMBIENT_PERIOD_MS {
        return None;
    }
    let anchor = resolve_anchor(anchor, size, None);
    let rec = build_rec(emitter, look, anchor, row, seed, 0)?;
    Some(
        rec.looping()
            .with_ambient_period_s(f32::from(period_ms) * 0.001),
    )
}

/// `emitter`'s record at local `anchor` with `life_ms` (0 for a loop, whose
/// caller sets the loop bit and the period).
fn build_rec(
    emitter: &Emitter,
    look: Look,
    anchor: [f32; 2],
    row: RowIndex,
    seed: u32,
    life_ms: u16,
) -> Option<EmitterRec> {
    match *emitter {
        Emitter::Burst {
            count,
            speed,
            cone,
            gravity,
            drag,
            size,
            fade,
            token,
            blend,
            shape,
        } => Some(EmitterRec::burst(BurstSpec {
            anchor,
            count,
            speed,
            cone: [cone[0].to_radians(), cone[1].to_radians()],
            gravity,
            drag,
            size,
            fade: to_emitter_curve(fade)?,
            seed,
            palette_slot: palette_slot(look, token)?,
            blend: blend.to_record(),
            shape: shape.to_record(),
            start_ns: 0,
            life_ms,
            row,
        })),
        Emitter::Ring {
            from,
            to,
            width,
            ease,
            fade,
            token,
            blend,
        } => Some(EmitterRec::ring(RingSpec {
            anchor,
            from_r: from,
            to_r: to,
            width,
            ease: to_emitter_curve(ease)?,
            fade: to_emitter_curve(fade)?,
            palette_slot: palette_slot(look, token)?,
            blend: blend.to_record(),
            start_ns: 0,
            life_ms,
            row,
        })),
    }
}

/// Where a cue's effect plays: the control's look, node, size, the event's
/// pointer and the node's origin row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    pub(crate) look: Look,
    pub(crate) node: NodeId,
    pub(crate) size: Size,
    pub(crate) pointer: Option<Point>,
    pub(crate) row: RowIndex,
}

/// Emit every emitter of `recipe` for `cue` through `emit(slot, rec)`,
/// returning how many emitters were accepted. Performs zero heap allocations.
pub(crate) fn play_recipe(
    recipe: &EffectRecipe,
    cue: Cue,
    place: Place,
    salt: u64,
    mut emit: impl FnMut(u8, EmitterRec) -> bool,
) -> usize {
    let mut accepted = 0;
    for (idx, emitter) in recipe.emitters.iter().take(FX_EMITTERS).enumerate() {
        let slot = cue_slot(cue, idx);
        let seed = emitter_seed(place.node, slot, salt);
        if let Some(rec) = build_emitter_rec(
            emitter,
            recipe,
            place.look,
            place.size,
            place.pointer,
            place.row,
            seed,
        ) && emit(slot, rec)
        {
            accepted += 1;
        }
    }
    accepted
}

#[cfg(test)]
mod tests {
    use super::{SPARK_MAX_LEN_SCALE, States};
    use crate::feel::State;

    #[test]
    fn states_bitset_holds_seven_states_and_focus_bit() {
        assert_eq!(States::ALL.bits(), 0x7F);
        assert_eq!(States::FOCUS.bits(), 0x80);
        assert_eq!(States::REFUSED.bits(), 1u8 << 6);
        assert!(States::ALL.contains(State::Refused));
        assert!(States::REFUSED.matches(State::Refused, false));
        assert!(!States::ALL.contains_focus());
        assert!(States::FOCUS.contains_focus());
    }

    /// The reach bound's spark length cap is the emitter shader's
    /// (fix-check N3): the shader's text declares the same value.
    #[test]
    fn spark_max_len_scale_matches_the_emitter_shader() {
        const SHADER: &str = include_str!("../../kui-render/src/shaders/emitter.wgsl");
        let literal = SHADER
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("const SPARK_MAX_LEN_SCALE: f32 = ")
            })
            .expect("the emitter shader declares SPARK_MAX_LEN_SCALE");
        let shader: f32 = literal
            .trim_end_matches(';')
            .trim()
            .parse()
            .expect("a float literal");
        assert_eq!(
            shader.to_bits(),
            SPARK_MAX_LEN_SCALE.to_bits(),
            "fx.rs has {SPARK_MAX_LEN_SCALE}, emitter.wgsl has {shader}"
        );
    }
}
