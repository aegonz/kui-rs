//! Closed-form overlay-band visual effects (`WFX1b`, look/motion design
//! §3.2–§3.5, §6.4–§6.5).
//!
//! An effect is pure data attached to a theme [`Feel`] per
//! `(Part, Finish)` or overridden per control instance via `.fx` / `.fx_also`.
//! At a [`Cue`], the control resolves the recipe untracked, maps its
//! [`Token`]s to palette slots through its [`Look`] (never literal RGBA),
//! computes the local `[0..w, 0..h]` [`Anchor`], and hands closed-form
//! [`EmitterRec`] records to the window's overlay-band table keyed by
//! `(node, slot)` so auto-repeat restarts in place without stacking bursts.

use kui_core::anim::Curve;
use kui_core::input::Point;
use kui_core::layout::Size;
use kui_core::node::NodeId;
use kui_records::{
    BurstSpec, EmitterBlend, EmitterCurve, EmitterRec, EmitterShape, RingSpec, RowIndex,
};

use crate::chassis::{CUES, Cue};
use crate::feel::{Feel, Finish, Part};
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

/// Reserved sound identifier for cue audio hooks (always [`SoundId::NONE`] in
/// `WFX1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SoundId(u16);

impl SoundId {
    /// No sound cue.
    pub const NONE: Self = Self(0);

    /// Construct a sound identifier from its numeric slot.
    pub const fn new(id: u16) -> Self {
        Self(id)
    }

    /// Raw numeric identifier (`0` is [`Self::NONE`]).
    pub const fn raw(self) -> u16 {
        self.0
    }

    /// Whether this sound identifier is [`Self::NONE`].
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

const fn to_emitter_curve(curve: Curve) -> EmitterCurve {
    match curve {
        Curve::Linear | Curve::Snap => EmitterCurve::Linear,
        Curve::EaseOut => EmitterCurve::EaseOut,
        Curve::EaseInOut => EmitterCurve::EaseInOut,
        Curve::CubicBezier([x1, y1, x2, y2]) => {
            if x1 <= 0.45 && y2 >= 0.85 {
                EmitterCurve::EaseOut
            } else if y1 <= 0.15 && x2 >= 0.75 && y2 <= 0.55 {
                EmitterCurve::EaseIn
            } else {
                EmitterCurve::EaseInOut
            }
        }
    }
}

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
                    && curve_is_finite(fade)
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
                    && curve_is_finite(ease)
                    && curve_is_finite(fade)
                    && !matches!(token, Token::Clear)
            }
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
    /// [`FX_LIFE_MS`], [`FX_REACH`], and all emitter invariants.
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
            if !self.emitters[i].fits() {
                return false;
            }
            i += 1;
        }
        true
    }
}

/// Cue-indexed table of effects attached to a `(Part, Finish)` in a
/// [`Feel`] or overridden per control instance via `.fx` / `.fx_also`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectSet {
    on: [Option<&'static EffectRecipe>; CUES],
    /// Reserved for `WFX2` ambient effects (always `None` in `WFX1`).
    ambient: Option<()>,
    /// Reserved audio cue table (always [`SoundId::NONE`] in `WFX1`).
    sound: [SoundId; CUES],
}

impl EffectSet {
    /// An empty effect set: no effects on any cue.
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

    /// The effect recipe bound to `cue`, if any.
    #[must_use]
    pub const fn get(&self, cue: Cue) -> Option<&'static EffectRecipe> {
        self.on[cue as usize]
    }

    /// The reserved sound cue slot for `cue` (always [`SoundId::NONE`] in
    /// `WFX1`).
    #[must_use]
    pub const fn sound_for(&self, cue: Cue) -> SoundId {
        self.sound[cue as usize]
    }

    /// Whether no cue in this set has an effect recipe.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        let mut i = 0;
        while i < CUES {
            if self.on[i].is_some() {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Whether every recipe in this set fits the `WFX1` compile-time budgets.
    #[must_use]
    pub const fn fits(&self) -> bool {
        if self.ambient.is_some() {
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

    /// Whether every recipe in this set fits the `WFX1` budgets for `part`.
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
/// [`EffectRecipe`]. Returns `None` for invalid/clear tokens or zero lifetime.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_emitter_rec(
    emitter: &Emitter,
    recipe: &EffectRecipe,
    look: Look,
    size: Size,
    pointer: Option<Point>,
    row: RowIndex,
    start_ns: u64,
    seed: u32,
) -> Option<EmitterRec> {
    if recipe.life_ms == 0 {
        return None;
    }
    let anchor = resolve_anchor(recipe.anchor, size, pointer);
    match *emitter {
        Emitter::Burst {
            count,
            speed,
            cone,
            gravity,
            drag,
            size: p_size,
            fade,
            token,
            blend,
            shape,
        } => {
            let slot = palette_slot(look, token)?;
            Some(EmitterRec::burst(BurstSpec {
                anchor,
                count,
                speed,
                cone: [cone[0].to_radians(), cone[1].to_radians()],
                gravity,
                drag,
                size: p_size,
                fade: to_emitter_curve(fade),
                seed,
                palette_slot: slot,
                blend: blend.to_record(),
                shape: shape.to_record(),
                start_ns,
                life_ms: recipe.life_ms,
                row,
            }))
        }
        Emitter::Ring {
            from,
            to,
            width,
            ease,
            fade,
            token,
            blend,
        } => {
            let slot = palette_slot(look, token)?;
            Some(EmitterRec::ring(RingSpec {
                anchor,
                from_r: from,
                to_r: to,
                width,
                ease: to_emitter_curve(ease),
                fade: to_emitter_curve(fade),
                palette_slot: slot,
                blend: blend.to_record(),
                start_ns,
                life_ms: recipe.life_ms,
                row,
            }))
        }
    }
}

/// Emit every emitter of `recipe` for `cue` through `emit(slot, rec)`,
/// returning how many emitters were accepted. Performs zero heap allocations.
#[allow(clippy::too_many_arguments)]
pub(crate) fn play_recipe(
    recipe: &EffectRecipe,
    cue: Cue,
    look: Look,
    node: NodeId,
    size: Size,
    pointer: Option<Point>,
    row: RowIndex,
    start_ns: u64,
    salt: u64,
    mut emit: impl FnMut(u8, EmitterRec) -> bool,
) -> usize {
    let mut accepted = 0;
    for (idx, emitter) in recipe.emitters.iter().take(FX_EMITTERS).enumerate() {
        let slot = cue_slot(cue, idx);
        let seed = emitter_seed(node, slot, salt);
        if let Some(rec) =
            build_emitter_rec(emitter, recipe, look, size, pointer, row, start_ns, seed)
            && emit(slot, rec)
        {
            accepted += 1;
        }
    }
    accepted
}
