//! Overlay-band emitter records (`KindId::Emitter`) and their planned-time
//! uniform ([`EmitterGlobals`]).
//!
//! One [`EmitterRec`] (64 bytes, 16-aligned) describes an entire closed-form
//! effect drawn in the overlay band pass (`Layer::Overlay` only, never in the
//! retained target):
//! - **`Burst`**: up to [`MAX_BURST_PARTICLES`] (64) deterministic instanced
//!   particles with ballistic drag & gravity (`p = p0 + v * (1 - e^(-drag*t)) /
//!   drag + 0.5 * g * t^2`), expanding/shrinking disc or velocity-aligned spark
//!   shapes, and curve-driven fade-out.
//! - **`Ring`**: an expanding anti-aliased stroke ripple interpolating radius
//!   and width over its lifetime with independent ease and fade curves.
//!
//! A record ends after `life_ms`, or loops for ever (until its segment is
//! removed) when it carries [`EMITTER_LOOP`], set only by
//! [`EmitterRec::looping`]. A zero life without that bit has already
//! expired: a computed life that rounds to 0 ms draws nothing and wakes
//! nothing, instead of turning into a loop. A loop has no life, so the 16
//! bits that hold a one-shot's life hold a loop's cycle period in
//! milliseconds instead ([`EmitterRec::with_ambient_period_s`]), for both
//! kinds.
//!
//! Colours are strictly **palette slot `u16` references** (no literal colour
//! constructor and no `LIT0`/`LIT1` flags), so theme and palette switches
//! recolour live emitters in place with zero segment rewrites. Timestamps are
//! full `u64` nanoseconds (`start_ns`), never a global `f32` clock; the GPU
//! receives the frame's planned time in [`EmitterGlobals`] (with 60 s rebase
//! epochs for long-running ambient emitters).

use bytemuck::{Pod, Zeroable};

use crate::flags;
use crate::handles::RowIndex;

/// Maximum particles a single [`EmitterKind::Burst`] record expands to on the GPU.
pub const MAX_BURST_PARTICLES: u16 = 64;

/// Minimum cycle period (in seconds) for ambient looping emitters
/// ([`EmitterRec::looping`]).
pub const MIN_AMBIENT_PERIOD_S: f32 = 0.05;

/// [`MIN_AMBIENT_PERIOD_S`] in milliseconds, the unit a loop's period is
/// stored in ([`EmitterRec::timing`] bits 0..16).
pub const MIN_AMBIENT_PERIOD_MS: u16 = 50;

/// Default cycle period (in seconds) for ambient looping emitters
/// ([`EmitterRec::looping`]).
pub const DEFAULT_AMBIENT_PERIOD_S: f32 = 1.0;

/// Bit 23 of [`EmitterRec::timing`]: the record is an ambient loop.
///
/// Set by [`EmitterRec::looping`], which clears the life: with the bit,
/// `timing` bits 0..16 are the loop's period in milliseconds (`0`: the
/// default [`DEFAULT_AMBIENT_PERIOD_S`]), never a life. It lives in `timing`,
/// not `flags`: every bit of an emitter's `flags` is taken (kind 8-9, blend
/// 10, shape 11, fade 12-13, ease 14-15, a palette slot of a 65,536-slot
/// palette 16-31), while the particle count needs 7 of its byte (`0..=64`).
pub const EMITTER_LOOP: u32 = 1 << 23;

/// The particle count's bits in [`EmitterRec::timing`], after a shift by 16.
const COUNT_MASK: u32 = 0x7F;

/// Rebase epoch length (60 s in nanoseconds) for long-running ambient emitters
/// (`s-anim-design-rules.md:16`: no global `f32` clock wrap).
pub const EMITTER_REBASE_INTERVAL_NS: u64 = 60_000_000_000;

/// Which closed-form emitter geometry an [`EmitterRec`] evaluates.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EmitterKind {
    /// Instanced particle burst (`0..=64` particles).
    #[default]
    Burst = 0,
    /// Expanding anti-aliased ring ripple (`1` instance).
    Ring = 1,
}

impl EmitterKind {
    pub(crate) const fn from_bits(bits: u32) -> Option<Self> {
        match bits {
            0 => Some(Self::Burst),
            1 => Some(Self::Ring),
            _ => None,
        }
    }
}

/// Blending mode for an [`EmitterRec`] in the premultiplied-alpha composite pass.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EmitterBlend {
    /// Standard premultiplied-alpha source-over compositing.
    #[default]
    Over = 0,
    /// Additive light emission (outputs premultiplied RGB with alpha = 0 under
    /// premultiplied alpha blending so `dst_new.rgb = dst.rgb + src.rgb`).
    Add = 1,
}

/// Particle silhouette for [`EmitterKind::Burst`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EmitterShape {
    /// Anti-aliased circular disc.
    #[default]
    Disc = 0,
    /// Velocity-aligned elongated spark capsule.
    Spark = 1,
}

/// Closed-form curve code used for emitter fade-out and ring radius easing.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EmitterCurve {
    /// `f(u) = u`.
    #[default]
    Linear = 0,
    /// Cubic ease-out: `f(u) = 1 - (1 - u)^3`.
    EaseOut = 1,
    /// Smoothstep ease-in-out: `f(u) = u^2 * (3 - 2u)`.
    EaseInOut = 2,
    /// Cubic ease-in: `f(u) = u^3`.
    EaseIn = 3,
}

impl EmitterCurve {
    pub(crate) const fn from_bits(bits: u32) -> Self {
        match bits & 0b11 {
            1 => Self::EaseOut,
            2 => Self::EaseInOut,
            3 => Self::EaseIn,
            _ => Self::Linear,
        }
    }

    /// Maximum magnitude of `df/du` on `u in [0, 1]`.
    pub(crate) const fn max_derivative(self) -> f32 {
        match self {
            Self::Linear => 1.0,
            Self::EaseOut | Self::EaseIn => 3.0,
            Self::EaseInOut => 1.5,
        }
    }
}

/// Parameters for constructing a closed-form [`EmitterKind::Burst`] record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BurstSpec {
    /// Anchor `[x, y]` in the row's local units.
    pub anchor: [f32; 2],
    /// Particle count, clamped to `0..=64` ([`MAX_BURST_PARTICLES`]); `0` emits nothing.
    pub count: u16,
    /// Speed range `[min, max]` in local units per second.
    pub speed: [f32; 2],
    /// Emission cone `[centre_angle_rad, full_spread_rad]` in radians.
    pub cone: [f32; 2],
    /// Downward (+y) gravitational acceleration in local units per second².
    pub gravity: f32,
    /// Exponential velocity drag coefficient (1/s, clamped `>= 0.0`).
    pub drag: f32,
    /// Particle diameter `[start, end]` in local units.
    pub size: [f32; 2],
    /// Fade-out curve over normalized lifetime `u in [0, 1]`.
    pub fade: EmitterCurve,
    /// Deterministic PRNG seed.
    pub seed: u32,
    /// Palette slot index (`0..=65535`); emitters never carry literal colours.
    pub palette_slot: u16,
    /// Blend mode (`Over` or `Add`).
    pub blend: EmitterBlend,
    /// Particle silhouette (`Disc` or `Spark`).
    pub shape: EmitterShape,
    /// Start timestamp in nanoseconds (`u64`).
    pub start_ns: u64,
    /// Lifetime in milliseconds; `0` has already expired (a loop is made
    /// with [`EmitterRec::looping`]).
    pub life_ms: u16,
    /// Resolved property row index (emitter scrolls/clips with this row).
    pub row: RowIndex,
}

/// Parameters for constructing a closed-form [`EmitterKind::Ring`] record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RingSpec {
    /// Ring centre `[x, y]` in the row's local units.
    pub anchor: [f32; 2],
    /// Starting radius in local units.
    pub from_r: f32,
    /// Ending radius in local units.
    pub to_r: f32,
    /// Stroke width `[start, end]` in local units.
    pub width: [f32; 2],
    /// Radius interpolation curve over normalized lifetime `u in [0, 1]`.
    pub ease: EmitterCurve,
    /// Alpha fade-out curve over normalized lifetime `u in [0, 1]`.
    pub fade: EmitterCurve,
    /// Palette slot index (`0..=65535`); emitters never carry literal colours.
    pub palette_slot: u16,
    /// Blend mode (`Over` or `Add`).
    pub blend: EmitterBlend,
    /// Start timestamp in nanoseconds (`u64`).
    pub start_ns: u64,
    /// Lifetime in milliseconds; `0` has already expired (a loop is made
    /// with [`EmitterRec::looping`]).
    pub life_ms: u16,
    /// Resolved property row index (ring scrolls/clips with this row).
    pub row: RowIndex,
}

/// One closed-form overlay-band emitter record (`KindId::Emitter`): 64 bytes,
/// alignment 16, read directly by the GPU emitter shader.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `anchor` | `[x, y]` origin in row-local units |
/// | 8 | `start_ns` | `u64` start timestamp in ns, split `[lo, hi]` |
/// | 16 | `p0` | Burst: `[speed_min, speed_max, cone_angle, cone_spread]`; Ring: `[from_r, to_r, width_start, width_end]` |
/// | 32 | `p1` | Burst: `[gravity, drag, size_start, size_end]`; Ring: `[0, 0, 0, 0]` |
/// | 48 | `seed` | Burst PRNG seed (0 for Ring) |
/// | 52 | `timing` | bits 0..16 `life_ms` (one-shot) or the period in ms (loop: 0 is 1 s), 16..23 `count`, 23 [`EMITTER_LOOP`], 24..32 `alpha` (255 = 1.0) |
/// | 56 | `row` | resolved property row index |
/// | 60 | `flags` | common bits (never `LIT0`/`LIT1`), kind/blend/shape/curves (8..16), `palette_slot` (16..32) |
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct EmitterRec {
    /// Anchor `[x, y]` in the row's local units.
    pub anchor: [f32; 2],
    /// Start timestamp in nanoseconds split `[lo, hi]`.
    pub start_ns: [u32; 2],
    /// Primary geometry parameters (`Burst` speed+cone or `Ring` radii+width).
    pub p0: [f32; 4],
    /// Secondary dynamics/sizing parameters (`Burst` gravity+drag+size;
    /// unused by `Ring`).
    pub p1: [f32; 4],
    /// Deterministic PRNG seed (`Burst`).
    pub seed: u32,
    /// Packed `life_ms | (count << 16) | loop << 23 | (alpha << 24)`
    /// ([`EMITTER_LOOP`]); a loop's bits 0..16 are its period in ms.
    pub timing: u32,
    /// Resolved property row index.
    pub row: u32,
    /// Common flags (`0..8`), emitter kind/blend/shape/curves (`8..16`), and
    /// `palette_slot` (`16..32`).
    pub flags: u32,
}

impl EmitterRec {
    /// Build a closed-form [`EmitterKind::Burst`] record.
    pub const fn burst(spec: BurstSpec) -> Self {
        let count = if spec.count > MAX_BURST_PARTICLES {
            MAX_BURST_PARTICLES
        } else {
            spec.count
        };
        let drag = if spec.drag < 0.0 { 0.0 } else { spec.drag };
        let flags_word = ((EmitterKind::Burst as u32) << flags::EMITTER_KIND_SHIFT)
            | (if matches!(spec.blend, EmitterBlend::Add) {
                flags::EMITTER_ADD
            } else {
                0
            })
            | (if matches!(spec.shape, EmitterShape::Spark) {
                flags::EMITTER_SPARK
            } else {
                0
            })
            | ((spec.fade as u32) << flags::EMITTER_FADE_SHIFT)
            | ((spec.palette_slot as u32) << flags::EMITTER_PALETTE_SHIFT);
        Self {
            anchor: spec.anchor,
            start_ns: [spec.start_ns as u32, (spec.start_ns >> 32) as u32],
            p0: [spec.speed[0], spec.speed[1], spec.cone[0], spec.cone[1]],
            p1: [spec.gravity, drag, spec.size[0], spec.size[1]],
            seed: spec.seed,
            timing: (spec.life_ms as u32) | ((count as u32) << 16) | (0xFF << 24),
            row: spec.row.get(),
            flags: flags_word,
        }
    }

    /// Build a closed-form [`EmitterKind::Ring`] record.
    pub const fn ring(spec: RingSpec) -> Self {
        let flags_word = ((EmitterKind::Ring as u32) << flags::EMITTER_KIND_SHIFT)
            | (if matches!(spec.blend, EmitterBlend::Add) {
                flags::EMITTER_ADD
            } else {
                0
            })
            | ((spec.fade as u32) << flags::EMITTER_FADE_SHIFT)
            | ((spec.ease as u32) << flags::EMITTER_EASE_SHIFT)
            | ((spec.palette_slot as u32) << flags::EMITTER_PALETTE_SHIFT);
        Self {
            anchor: spec.anchor,
            start_ns: [spec.start_ns as u32, (spec.start_ns >> 32) as u32],
            p0: [spec.from_r, spec.to_r, spec.width[0], spec.width[1]],
            p1: [0.0; 4],
            seed: 0,
            timing: (spec.life_ms as u32) | (1u32 << 16) | (0xFF << 24),
            row: spec.row.get(),
            flags: flags_word,
        }
    }

    /// Set the palette alpha multiplier (`0..=255`, default `255` = 1.0).
    pub const fn with_alpha(mut self, alpha: u8) -> Self {
        self.timing = (self.timing & 0x00FF_FFFF) | ((alpha as u32) << 24);
        self
    }

    /// Make this an ambient loop: it cycles for ever (until its segment is
    /// removed) instead of ending after `life_ms`. Sets [`EMITTER_LOOP`] and
    /// clears `life_ms`, whose bits then hold the loop's period: it cycles
    /// every [`Self::with_ambient_period_s`] (default
    /// [`DEFAULT_AMBIENT_PERIOD_S`]), a [`EmitterKind::Burst`]'s particles
    /// each at its own phase.
    ///
    /// This is the only way to loop: `life_ms == 0` without the bit has
    /// already expired, so a life computed as `(secs * 1000.0) as u16` that
    /// rounds to 0 draws nothing instead of keeping the window awake.
    #[must_use]
    pub const fn looping(mut self) -> Self {
        self.timing = (self.timing & !0xFFFF) | EMITTER_LOOP;
        self
    }

    /// Whether this is an ambient loop ([`Self::looping`]): [`EMITTER_LOOP`]
    /// set. The bit alone decides: a loop's low 16 `timing` bits are its
    /// period, never a life.
    pub const fn is_looping(&self) -> bool {
        self.timing & EMITTER_LOOP != 0
    }

    /// Set the cycle period (seconds) of a loop made with [`Self::looping`]
    /// (call it after [`Self::looping`]; a one-shot has no period and is
    /// left as it is). Stored in whole milliseconds, clamped to
    /// [`MIN_AMBIENT_PERIOD_S`] (`0.05 s`) .. 65.535 s; `INFINITY` keeps the
    /// default [`DEFAULT_AMBIENT_PERIOD_S`].
    #[must_use]
    pub const fn with_ambient_period_s(mut self, period_s: f32) -> Self {
        if !self.is_looping() {
            return self;
        }
        let ms = if period_s == f32::INFINITY {
            0
        } else if period_s >= 65.535 {
            u16::MAX
        } else if period_s >= MIN_AMBIENT_PERIOD_S {
            let ms = (period_s * 1000.0 + 0.5) as u16;
            if ms < MIN_AMBIENT_PERIOD_MS {
                MIN_AMBIENT_PERIOD_MS
            } else {
                ms
            }
        } else {
            MIN_AMBIENT_PERIOD_MS
        };
        self.timing = (self.timing & !0xFFFF) | ms as u32;
        self
    }

    /// Set the common flags in [`flags::SETTABLE`] (`LIT0`/`LIT1` are never set).
    pub const fn with_common_flags(mut self, common: u32) -> Self {
        self.flags = (self.flags & !flags::SETTABLE) | (common & flags::SETTABLE);
        self
    }

    /// The emitter kind, if valid.
    pub const fn kind(&self) -> Option<EmitterKind> {
        EmitterKind::from_bits((self.flags & flags::EMITTER_KIND_MASK) >> flags::EMITTER_KIND_SHIFT)
    }

    /// The blending mode (`Over` or `Add`).
    pub const fn blend(&self) -> EmitterBlend {
        if self.flags & flags::EMITTER_ADD != 0 {
            EmitterBlend::Add
        } else {
            EmitterBlend::Over
        }
    }

    /// The particle silhouette (`Burst` only).
    pub const fn shape(&self) -> EmitterShape {
        if self.flags & flags::EMITTER_SPARK != 0 {
            EmitterShape::Spark
        } else {
            EmitterShape::Disc
        }
    }

    /// The fade-out curve.
    pub const fn fade(&self) -> EmitterCurve {
        EmitterCurve::from_bits(
            (self.flags & flags::EMITTER_FADE_MASK) >> flags::EMITTER_FADE_SHIFT,
        )
    }

    /// The radius ease curve (`Ring` only).
    pub const fn ease(&self) -> EmitterCurve {
        EmitterCurve::from_bits(
            (self.flags & flags::EMITTER_EASE_MASK) >> flags::EMITTER_EASE_SHIFT,
        )
    }

    /// The palette slot index (emitters reference palette entries exclusively).
    pub const fn palette_slot(&self) -> u16 {
        ((self.flags & flags::EMITTER_PALETTE_MASK) >> flags::EMITTER_PALETTE_SHIFT) as u16
    }

    /// The palette alpha multiplier (`0..=255`).
    pub const fn alpha(&self) -> u8 {
        ((self.timing >> 24) & 0xFF) as u8
    }

    /// The full `u64` start timestamp in nanoseconds.
    pub const fn start_time_ns(&self) -> u64 {
        (self.start_ns[0] as u64) | ((self.start_ns[1] as u64) << 32)
    }

    /// Update the `u64` start timestamp (used by the renderer's 60 s ambient
    /// rebase without changing the app's recorded parameters).
    pub const fn set_start_time_ns(&mut self, start_ns: u64) {
        self.start_ns = [start_ns as u32, (start_ns >> 32) as u32];
    }

    /// Lifetime in milliseconds (`0` for a loop, or a record that has
    /// already expired).
    pub const fn life_ms(&self) -> u16 {
        if self.is_looping() {
            0
        } else {
            (self.timing & 0xFFFF) as u16
        }
    }

    /// Lifetime in nanoseconds: `None` for a loop ([`Self::is_looping`]),
    /// `Some(0)` for a zero life without [`EMITTER_LOOP`] (already expired).
    pub const fn life_ns(&self) -> Option<u64> {
        if self.is_looping() {
            None
        } else {
            Some(self.life_ms() as u64 * 1_000_000)
        }
    }

    /// Stored particle count (`0..=64` for `Burst`, `1` for `Ring`).
    pub const fn count(&self) -> u16 {
        ((self.timing >> 16) & COUNT_MASK) as u16
    }

    /// Number of GPU instances this emitter expands to (`0..=64` for `Burst`,
    /// `1` for `Ring`, `0` for an invalid kind).
    pub const fn draw_instances(&self) -> u32 {
        match self.kind() {
            Some(EmitterKind::Burst) => {
                let c = self.count();
                if c == 0 {
                    0
                } else if c > MAX_BURST_PARTICLES {
                    MAX_BURST_PARTICLES as u32
                } else {
                    c as u32
                }
            }
            Some(EmitterKind::Ring) => 1,
            None => 0,
        }
    }

    /// Loop period in seconds of a loop ([`Self::is_looping`]): its stored
    /// milliseconds, or [`DEFAULT_AMBIENT_PERIOD_S`] when none was set (and
    /// for a one-shot).
    pub const fn ambient_period_s(&self) -> f32 {
        let ms = self.timing & 0xFFFF;
        if self.is_looping() && ms >= MIN_AMBIENT_PERIOD_MS as u32 {
            ms as f32 / 1000.0
        } else {
            DEFAULT_AMBIENT_PERIOD_S
        }
    }

    /// Minimum perceptual-step wake interval (nanoseconds) for an ambient
    /// loop ([`Self::is_looping`]) at display `scale`, derived from the
    /// faster of a `0.25` device-pixel geometry change and a `1/255` alpha
    /// change.
    ///
    /// - Returns `u64::MAX` when the emitter draws nothing (`draw_instances() == 0`,
    ///   `alpha() == 0`, zero stroke/particle size, or non-finite parameters).
    /// - Returns `0` for one-shot emitters (not [`Self::is_looping`]), which
    ///   run at display vsync until expiry.
    pub fn loop_step_ns(&self, scale: f32) -> u64 {
        if self.draw_instances() == 0 || self.alpha() == 0 {
            return u64::MAX;
        }
        if !self.is_looping() {
            return 0;
        }
        let scale_dev = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let period = self.ambient_period_s();
        let finite_abs = |v: f32| if v.is_finite() { v.abs() } else { 0.0 };
        let geom_px_s = match self.kind() {
            Some(EmitterKind::Ring) => {
                let max_w = if self.p0[2].is_finite() && self.p0[3].is_finite() {
                    self.p0[2].max(self.p0[3])
                } else if self.p0[2].is_finite() {
                    self.p0[2]
                } else if self.p0[3].is_finite() {
                    self.p0[3]
                } else {
                    0.0
                };
                if max_w <= 0.0 {
                    return u64::MAX;
                }
                let r_rate =
                    finite_abs(self.p0[1] - self.p0[0]) * self.ease().max_derivative() / period;
                let hw_rate = finite_abs(self.p0[3] - self.p0[2]) * 0.5 / period;
                (r_rate + hw_rate) * scale_dev
            }
            Some(EmitterKind::Burst) => {
                let max_size = if self.p1[2].is_finite() && self.p1[3].is_finite() {
                    self.p1[2].max(self.p1[3])
                } else if self.p1[2].is_finite() {
                    self.p1[2]
                } else if self.p1[3].is_finite() {
                    self.p1[3]
                } else {
                    0.0
                };
                if max_size <= 0.0 {
                    return u64::MAX;
                }
                let v0_max = finite_abs(self.p0[0]).max(finite_abs(self.p0[1]));
                let g_max = finite_abs(self.p1[0]) * period;
                let rad_rate = finite_abs(self.p1[3] - self.p1[2]) * 0.5 / period;
                let spark_mult = if matches!(self.shape(), EmitterShape::Spark) {
                    5.0
                } else {
                    1.0
                };
                (v0_max + g_max + rad_rate * spark_mult) * scale_dev
            }
            None => return u64::MAX,
        };
        let alpha_rate = (f32::from(self.alpha()) / 255.0) * self.fade().max_derivative() / period;
        let geom_quanta_per_s = f64::from(geom_px_s) * 4.0;
        let alpha_quanta_per_s = f64::from(alpha_rate) * 255.0;
        let quanta_per_s = geom_quanta_per_s.max(alpha_quanta_per_s);
        if !quanta_per_s.is_finite() || quanta_per_s <= 0.0 {
            return u64::MAX;
        }
        let ns = (1_000_000_000.0 / quanta_per_s).floor();
        if !ns.is_finite() || ns >= u64::MAX as f64 {
            u64::MAX
        } else {
            (ns as u64).max(1)
        }
    }

    /// Whether this one-shot emitter has expired at `planned_ns`
    /// (`planned_ns >= start_ns + life_ns`). A zero life without
    /// [`EMITTER_LOOP`] has expired at any `planned_ns`; a loop
    /// ([`Self::looping`]) never expires on its own.
    pub const fn is_expired_at(&self, planned_ns: u64) -> bool {
        match self.life_ns() {
            Some(0) => true,
            Some(life) => planned_ns >= self.start_time_ns().saturating_add(life),
            None => false,
        }
    }

    /// Whether this emitter is alive (non-expired and non-empty) at `planned_ns`.
    pub const fn is_active_at(&self, planned_ns: u64) -> bool {
        self.draw_instances() > 0 && !self.is_expired_at(planned_ns)
    }

    /// Whether this emitter emits visible geometry at `planned_ns`
    /// (`start_ns <= planned_ns`, non-empty, and not expired).
    pub const fn is_drawing_at(&self, planned_ns: u64) -> bool {
        self.is_active_at(planned_ns) && planned_ns >= self.start_time_ns()
    }
}

const _: () = {
    assert!(size_of::<EmitterRec>() == 64);
    assert!(align_of::<EmitterRec>() == 16);
    assert!(std::mem::offset_of!(EmitterRec, anchor) == 0);
    assert!(std::mem::offset_of!(EmitterRec, start_ns) == 8);
    assert!(std::mem::offset_of!(EmitterRec, p0) == 16);
    assert!(std::mem::offset_of!(EmitterRec, p1) == 32);
    assert!(std::mem::offset_of!(EmitterRec, seed) == 48);
    assert!(std::mem::offset_of!(EmitterRec, timing) == 52);
    assert!(std::mem::offset_of!(EmitterRec, row) == 56);
    assert!(std::mem::offset_of!(EmitterRec, flags) == 60);
};

/// Per-frame planned-time uniform for overlay-band emitters (16 bytes,
/// alignment 16), uploaded at [`crate::bindings::emitter::TIME`].
///
/// Carries the exact `u64` planned time (`planned_ns = [lo, hi]`) evaluated by
/// `emitter_age_s` on the GPU. Ambient loops ([`EmitterRec::looping`]) are rebased
/// in `u64` every 60 s on the CPU so `planned_ns - start_ns` stays small and
/// never loses `f32` precision over arbitrary uptime.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Pod, Zeroable)]
pub struct EmitterGlobals {
    /// Current frame's planned presentation time in nanoseconds (`[lo, hi]`).
    pub planned_ns: [u32; 2],
    /// Alignment padding (`0`).
    pub pad: [u32; 2],
}

impl EmitterGlobals {
    /// Build the uniform for `planned_ns`.
    pub const fn for_planned_time_ns(planned_ns: u64) -> Self {
        Self {
            planned_ns: [planned_ns as u32, (planned_ns >> 32) as u32],
            pad: [0, 0],
        }
    }

    /// Reconstruct the `u64` planned timestamp in nanoseconds.
    pub const fn planned_time_ns(&self) -> u64 {
        (self.planned_ns[0] as u64) | ((self.planned_ns[1] as u64) << 32)
    }
}

const _: () = {
    assert!(size_of::<EmitterGlobals>() == 16);
    assert!(align_of::<EmitterGlobals>() == 16);
    assert!(std::mem::offset_of!(EmitterGlobals, planned_ns) == 0);
    assert!(std::mem::offset_of!(EmitterGlobals, pad) == 8);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Record;

    #[test]
    fn burst_round_trips_and_never_sets_literal_colour_flags() {
        let start = 0x0001_2345_6789_ABCD_u64;
        let rec = EmitterRec::burst(BurstSpec {
            anchor: [12.5, 34.0],
            count: 99,
            speed: [40.0, 120.0],
            cone: [1.5, 0.8],
            gravity: 220.0,
            drag: 2.5,
            size: [6.0, 1.0],
            fade: EmitterCurve::EaseOut,
            seed: 0xDEAD_BEEF,
            palette_slot: 421,
            blend: EmitterBlend::Add,
            shape: EmitterShape::Spark,
            start_ns: start,
            life_ms: 450,
            row: RowIndex::new(3).expect("row 3"),
        })
        .with_alpha(200)
        .with_common_flags(flags::LIT0 | flags::LIT1 | flags::SNAP);

        assert_eq!(rec.kind(), Some(EmitterKind::Burst));
        assert_eq!(rec.count(), MAX_BURST_PARTICLES, "clamped to 64");
        assert_eq!(rec.draw_instances(), 64);
        assert_eq!(rec.blend(), EmitterBlend::Add);
        assert_eq!(rec.shape(), EmitterShape::Spark);
        assert_eq!(rec.fade(), EmitterCurve::EaseOut);
        assert_eq!(rec.palette_slot(), 421);
        assert_eq!(rec.alpha(), 200);
        assert_eq!(rec.start_time_ns(), start);
        assert_eq!(rec.life_ms(), 450);
        assert_eq!(rec.life_ns(), Some(450_000_000));
        assert_eq!(rec.row(), 3);
        assert_eq!(
            rec.flags & (flags::LIT0 | flags::LIT1),
            0,
            "emitters never carry literal colour flags"
        );
        assert!(rec.is_active_at(start));
        assert!(rec.is_drawing_at(start));
        assert!(!rec.is_drawing_at(start - 1));
        assert!(rec.is_active_at(start + 449_999_999));
        assert!(rec.is_expired_at(start + 450_000_000));
        assert!(!rec.is_active_at(start + 450_000_000));

        // Zero-count burst emits 0 instances and is never active/drawing.
        let empty = EmitterRec::burst(BurstSpec {
            anchor: [0.0, 0.0],
            count: 0,
            speed: [10.0, 20.0],
            cone: [0.0, 1.0],
            gravity: 0.0,
            drag: 0.0,
            size: [4.0, 4.0],
            fade: EmitterCurve::Linear,
            seed: 1,
            palette_slot: 1,
            blend: EmitterBlend::Over,
            shape: EmitterShape::Disc,
            start_ns: start,
            life_ms: 200,
            row: RowIndex::ZERO,
        });
        assert_eq!(empty.count(), 0);
        assert_eq!(empty.draw_instances(), 0);
        assert!(!empty.is_active_at(start));
        assert!(!empty.is_drawing_at(start));
        assert_eq!(empty.loop_step_ns(1.0), u64::MAX);
    }

    #[test]
    fn ring_and_ambient_loop_semantics() {
        let start = 5_000_000_000_u64;
        let ring = EmitterRec::ring(RingSpec {
            anchor: [50.0, 60.0],
            from_r: 4.0,
            to_r: 36.0,
            width: [3.0, 0.5],
            ease: EmitterCurve::EaseInOut,
            fade: EmitterCurve::EaseIn,
            palette_slot: 65_535,
            blend: EmitterBlend::Over,
            start_ns: start,
            life_ms: 0,
            row: RowIndex::ZERO,
        })
        .looping()
        .with_ambient_period_s(1.5);

        assert_eq!(ring.kind(), Some(EmitterKind::Ring));
        assert_eq!(ring.draw_instances(), 1);
        assert_eq!(ring.ease(), EmitterCurve::EaseInOut);
        assert_eq!(ring.fade(), EmitterCurve::EaseIn);
        assert_eq!(ring.palette_slot(), 65_535);
        assert_eq!(ring.blend(), EmitterBlend::Over);
        assert_eq!(ring.life_ms(), 0);
        assert!(ring.is_looping());
        assert_eq!(ring.life_ns(), None);
        assert_eq!(ring.ambient_period_s(), 1.5);
        assert!(!ring.is_expired_at(u64::MAX));
        assert!(ring.is_active_at(u64::MAX));

        // Clamping to exact MIN_AMBIENT_PERIOD_S (0.05 s) must read back 0.05 s,
        // not fall back to 1.0 s.
        let fast = ring.with_ambient_period_s(0.01);
        assert_eq!(fast.ambient_period_s(), MIN_AMBIENT_PERIOD_S);
        let exact_min = ring.with_ambient_period_s(MIN_AMBIENT_PERIOD_S);
        assert_eq!(exact_min.ambient_period_s(), MIN_AMBIENT_PERIOD_S);
    }

    #[test]
    fn loop_step_ns_tracks_perceptual_motion_and_alpha_cadence() {
        // Slow breathing ring (fixed radius/width, dim linear fade over 6 s):
        // alpha changes by 64/255 over 6 s -> 1/255 every 93.75 ms.
        let slow = EmitterRec::ring(RingSpec {
            anchor: [64.0, 64.0],
            from_r: 16.0,
            to_r: 16.0,
            width: [4.0, 4.0],
            ease: EmitterCurve::Linear,
            fade: EmitterCurve::Linear,
            palette_slot: 1,
            blend: EmitterBlend::Over,
            start_ns: 0,
            life_ms: 0,
            row: RowIndex::ZERO,
        })
        .with_alpha(64)
        .looping()
        .with_ambient_period_s(6.0);
        let slow_step = slow.loop_step_ns(1.0);
        assert!(
            (93_000_000..=94_000_000).contains(&slow_step),
            "slow breathing ring wakes ~every 93.75 ms, got {slow_step} ns"
        );

        // Fast expanding ring (100 px over 0.5 s = 200 px/s -> 0.25 px every 1.25 ms at 1x,
        // 0.625 ms at 2x).
        let fast = EmitterRec::ring(RingSpec {
            anchor: [64.0, 64.0],
            from_r: 0.0,
            to_r: 100.0,
            width: [4.0, 4.0],
            ease: EmitterCurve::Linear,
            fade: EmitterCurve::Linear,
            palette_slot: 1,
            blend: EmitterBlend::Over,
            start_ns: 0,
            life_ms: 0,
            row: RowIndex::ZERO,
        })
        .looping()
        .with_ambient_period_s(0.5);
        assert_eq!(fast.loop_step_ns(1.0), 1_250_000);
        assert_eq!(fast.loop_step_ns(2.0), 625_000);

        // Invisible ring (zero width or zero alpha) never requests wakes.
        let zero_w = EmitterRec::ring(RingSpec {
            anchor: [64.0, 64.0],
            from_r: 0.0,
            to_r: 100.0,
            width: [0.0, 0.0],
            ease: EmitterCurve::Linear,
            fade: EmitterCurve::Linear,
            palette_slot: 1,
            blend: EmitterBlend::Over,
            start_ns: 0,
            life_ms: 0,
            row: RowIndex::ZERO,
        })
        .looping();
        assert_eq!(zero_w.loop_step_ns(1.0), u64::MAX);
        assert_eq!(slow.with_alpha(0).loop_step_ns(1.0), u64::MAX);
    }

    /// R4-4ab M2: only [`EmitterRec::looping`] loops. A zero life without
    /// the bit has expired at every planned time (a recipe's life that
    /// rounds to 0 ms draws nothing), the bit survives the other builders,
    /// and the count's byte keeps it out of the particle count.
    #[test]
    fn only_the_loop_bit_loops_and_a_zero_life_has_expired() {
        let start = 5_000_000_000_u64;
        let spec = BurstSpec {
            anchor: [10.0, 10.0],
            count: 64,
            speed: [10.0, 20.0],
            cone: [0.0, 1.0],
            gravity: 0.0,
            drag: 0.0,
            size: [4.0, 4.0],
            fade: EmitterCurve::Linear,
            seed: 1,
            palette_slot: 1,
            blend: EmitterBlend::Over,
            shape: EmitterShape::Disc,
            start_ns: start,
            life_ms: 0,
            row: RowIndex::ZERO,
        };
        let zero = EmitterRec::burst(spec);
        assert!(!zero.is_looping());
        assert_eq!(zero.life_ns(), Some(0));
        for t in [0, start - 1, start, start + 1, u64::MAX] {
            assert!(zero.is_expired_at(t), "a zero life has expired at {t}");
            assert!(!zero.is_active_at(t) && !zero.is_drawing_at(t));
        }
        assert_eq!(zero.loop_step_ns(1.0), 0, "a zero life is no loop");

        let looped = EmitterRec::burst(BurstSpec {
            life_ms: 450,
            ..spec
        })
        .looping()
        .with_alpha(90)
        .with_common_flags(flags::SNAP);
        assert!(looped.is_looping());
        assert_eq!(looped.life_ms(), 0, "looping clears the life");
        assert_eq!(looped.life_ns(), None);
        assert_eq!(looped.timing & EMITTER_LOOP, EMITTER_LOOP);
        assert_eq!(looped.count(), 64, "the loop bit is not counted");
        assert_eq!(looped.draw_instances(), 64);
        assert_eq!(looped.alpha(), 90);
        assert!(!looped.is_expired_at(u64::MAX));
        assert!(looped.is_drawing_at(start));
        assert!(looped.loop_step_ns(1.0) > 0 && looped.loop_step_ns(1.0) < u64::MAX);

        // The bit alone loops: a loop's low 16 bits are its period, never
        // a life, so a record with the bit set by hand over a life cycles
        // with that many milliseconds.
        let mut odd = EmitterRec::burst(BurstSpec {
            life_ms: 200,
            ..spec
        });
        odd.timing |= EMITTER_LOOP;
        assert!(odd.is_looping());
        assert_eq!(odd.life_ms(), 0);
        assert_eq!(odd.life_ns(), None);
        assert_eq!(odd.ambient_period_s(), 0.2);
        assert!(!odd.is_expired_at(u64::MAX));
        assert_eq!(odd.count(), 64);
    }

    /// Review S2 (WFX2): a burst loop carries its own period, in the bits a
    /// one-shot's life uses, so two drifts that differ only in period differ
    /// on the GPU and in their pacing.
    #[test]
    fn a_loop_carries_its_period_in_milliseconds_for_both_kinds() {
        let burst = EmitterRec::burst(BurstSpec {
            anchor: [10.0, 10.0],
            count: 16,
            speed: [10.0, 20.0],
            cone: [0.0, 1.0],
            gravity: 4.0,
            drag: 1.0,
            size: [4.0, 2.0],
            fade: EmitterCurve::Linear,
            seed: 7,
            palette_slot: 3,
            blend: EmitterBlend::Add,
            shape: EmitterShape::Disc,
            start_ns: 0,
            life_ms: 0,
            row: RowIndex::ZERO,
        })
        .looping();
        assert_eq!(burst.ambient_period_s(), DEFAULT_AMBIENT_PERIOD_S);
        let slow = burst.with_ambient_period_s(2.4);
        let fast = burst.with_ambient_period_s(1.6);
        assert_ne!(slow, fast, "two periods give two records");
        assert_eq!(slow.ambient_period_s(), 2.4);
        assert_eq!(fast.ambient_period_s(), 1.6);
        assert!(slow.is_looping() && slow.life_ms() == 0 && slow.life_ns().is_none());
        assert_eq!(slow.count(), 16, "the period leaves the count");
        assert_eq!(slow.alpha(), 255, "and the alpha");
        assert!(
            slow.loop_step_ns(1.0) > fast.loop_step_ns(1.0),
            "the slower loop wakes less often"
        );

        // Clamps: below the floor, past 16 bits, and the default.
        assert_eq!(
            burst.with_ambient_period_s(0.001).ambient_period_s(),
            MIN_AMBIENT_PERIOD_S
        );
        assert_eq!(
            burst.with_ambient_period_s(f32::NAN).ambient_period_s(),
            MIN_AMBIENT_PERIOD_S
        );
        assert_eq!(
            burst.with_ambient_period_s(1.0e6).ambient_period_s(),
            65.535
        );
        assert_eq!(
            slow.with_ambient_period_s(f32::INFINITY).ambient_period_s(),
            DEFAULT_AMBIENT_PERIOD_S
        );

        // A one-shot has no period: the call leaves its life.
        let shot = EmitterRec::burst(BurstSpec {
            life_ms: 300,
            ..BurstSpec {
                anchor: [0.0, 0.0],
                count: 4,
                speed: [1.0, 2.0],
                cone: [0.0, 1.0],
                gravity: 0.0,
                drag: 0.0,
                size: [2.0, 2.0],
                fade: EmitterCurve::Linear,
                seed: 1,
                palette_slot: 1,
                blend: EmitterBlend::Over,
                shape: EmitterShape::Disc,
                start_ns: 0,
                life_ms: 0,
                row: RowIndex::ZERO,
            }
        });
        assert_eq!(shot.with_ambient_period_s(2.0), shot);
        assert_eq!(shot.life_ms(), 300);
    }

    #[test]
    fn emitter_globals_round_trips_full_u64_nanoseconds() {
        let t = 100u64 * 86_400 * 1_000_000_000 + 12_345_678_901;
        let g = EmitterGlobals::for_planned_time_ns(t);
        assert_eq!(size_of::<EmitterGlobals>(), 16);
        assert_eq!(g.planned_time_ns(), t);
        assert_eq!(g.pad, [0, 0]);
    }
}
