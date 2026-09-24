use std::fmt;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use super::definition::{AnimationSpecError, duration_from_secs_ceil};

/// Validated animation timing curve.
///
/// Nested curves are owned, so authored values do not require `'static`
/// references. Parametric variants are available only through validating
/// constructors.
pub struct Curve(CurveKind);

enum CurveKind {
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    EaseInBack,
    EaseOutBack,
    EaseInOutBack,
    Bounce,
    BounceIn,
    BounceInOut,
    ElasticIn,
    ElasticOut,
    ElasticInOut,
    Steps(u32),
    CubicBezier(CubicBezier),
    Flipped(Box<Curve>),
    Interval {
        begin: f32,
        end: f32,
        inner: Box<Curve>,
    },
    Threshold(f32),
    SawTooth(u32),
}

enum CurveWrapper {
    Flipped,
    Interval { begin: f32, end: f32 },
}

impl Clone for Curve {
    fn clone(&self) -> Self {
        let mut wrappers = Vec::new();
        let mut current = self;
        let leaf = loop {
            match &current.0 {
                CurveKind::Flipped(inner) => {
                    wrappers.push(CurveWrapper::Flipped);
                    current = inner;
                }
                CurveKind::Interval { begin, end, inner } => {
                    wrappers.push(CurveWrapper::Interval {
                        begin: *begin,
                        end: *end,
                    });
                    current = inner;
                }
                kind => break clone_curve_leaf(kind),
            }
        };

        let mut cloned = Self(leaf);
        while let Some(wrapper) = wrappers.pop() {
            cloned = match wrapper {
                CurveWrapper::Flipped => Self(CurveKind::Flipped(Box::new(cloned))),
                CurveWrapper::Interval { begin, end } => Self(CurveKind::Interval {
                    begin,
                    end,
                    inner: Box::new(cloned),
                }),
            };
        }
        cloned
    }
}

impl PartialEq for Curve {
    fn eq(&self, other: &Self) -> bool {
        let mut left = self;
        let mut right = other;
        loop {
            match (&left.0, &right.0) {
                (CurveKind::Flipped(left_inner), CurveKind::Flipped(right_inner)) => {
                    left = left_inner;
                    right = right_inner;
                }
                (
                    CurveKind::Interval {
                        begin: left_begin,
                        end: left_end,
                        inner: left_inner,
                    },
                    CurveKind::Interval {
                        begin: right_begin,
                        end: right_end,
                        inner: right_inner,
                    },
                ) if left_begin == right_begin && left_end == right_end => {
                    left = left_inner;
                    right = right_inner;
                }
                (left_kind, right_kind) => return curve_leaves_equal(left_kind, right_kind),
            }
        }
    }
}

impl fmt::Debug for Curve {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut current = self;
        let mut wrapper_depth = 0_usize;
        let mut flipped_count = 0_usize;
        let mut interval_count = 0_usize;
        loop {
            match &current.0 {
                CurveKind::Flipped(inner) => {
                    wrapper_depth += 1;
                    flipped_count += 1;
                    current = inner;
                }
                CurveKind::Interval { inner, .. } => {
                    wrapper_depth += 1;
                    interval_count += 1;
                    current = inner;
                }
                leaf => {
                    return formatter
                        .debug_struct("Curve")
                        .field("wrapper_depth", &wrapper_depth)
                        .field("flipped_count", &flipped_count)
                        .field("interval_count", &interval_count)
                        .field("leaf", &CurveLeafDebug(leaf))
                        .finish();
                }
            }
        }
    }
}

struct CurveLeafDebug<'a>(&'a CurveKind);

impl fmt::Debug for CurveLeafDebug<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            CurveKind::Linear => formatter.write_str("Linear"),
            CurveKind::EaseIn => formatter.write_str("EaseIn"),
            CurveKind::EaseOut => formatter.write_str("EaseOut"),
            CurveKind::EaseInOut => formatter.write_str("EaseInOut"),
            CurveKind::EaseInBack => formatter.write_str("EaseInBack"),
            CurveKind::EaseOutBack => formatter.write_str("EaseOutBack"),
            CurveKind::EaseInOutBack => formatter.write_str("EaseInOutBack"),
            CurveKind::Bounce => formatter.write_str("Bounce"),
            CurveKind::BounceIn => formatter.write_str("BounceIn"),
            CurveKind::BounceInOut => formatter.write_str("BounceInOut"),
            CurveKind::ElasticIn => formatter.write_str("ElasticIn"),
            CurveKind::ElasticOut => formatter.write_str("ElasticOut"),
            CurveKind::ElasticInOut => formatter.write_str("ElasticInOut"),
            CurveKind::Steps(steps) => formatter.debug_tuple("Steps").field(steps).finish(),
            CurveKind::CubicBezier(bezier) => {
                formatter.debug_tuple("CubicBezier").field(bezier).finish()
            }
            CurveKind::Threshold(at) => formatter.debug_tuple("Threshold").field(at).finish(),
            CurveKind::SawTooth(count) => formatter.debug_tuple("SawTooth").field(count).finish(),
            CurveKind::Flipped(_) | CurveKind::Interval { .. } => formatter.write_str("<non-leaf>"),
        }
    }
}

fn clone_curve_leaf(kind: &CurveKind) -> CurveKind {
    match kind {
        CurveKind::Linear => CurveKind::Linear,
        CurveKind::EaseIn => CurveKind::EaseIn,
        CurveKind::EaseOut => CurveKind::EaseOut,
        CurveKind::EaseInOut => CurveKind::EaseInOut,
        CurveKind::EaseInBack => CurveKind::EaseInBack,
        CurveKind::EaseOutBack => CurveKind::EaseOutBack,
        CurveKind::EaseInOutBack => CurveKind::EaseInOutBack,
        CurveKind::Bounce => CurveKind::Bounce,
        CurveKind::BounceIn => CurveKind::BounceIn,
        CurveKind::BounceInOut => CurveKind::BounceInOut,
        CurveKind::ElasticIn => CurveKind::ElasticIn,
        CurveKind::ElasticOut => CurveKind::ElasticOut,
        CurveKind::ElasticInOut => CurveKind::ElasticInOut,
        CurveKind::Steps(steps) => CurveKind::Steps(*steps),
        CurveKind::CubicBezier(bezier) => CurveKind::CubicBezier(*bezier),
        CurveKind::Threshold(at) => CurveKind::Threshold(*at),
        CurveKind::SawTooth(count) => CurveKind::SawTooth(*count),
        CurveKind::Flipped(_) | CurveKind::Interval { .. } => {
            unreachable!("curve wrapper must be peeled before cloning its leaf")
        }
    }
}

fn curve_leaves_equal(left: &CurveKind, right: &CurveKind) -> bool {
    match (left, right) {
        (CurveKind::Linear, CurveKind::Linear)
        | (CurveKind::EaseIn, CurveKind::EaseIn)
        | (CurveKind::EaseOut, CurveKind::EaseOut)
        | (CurveKind::EaseInOut, CurveKind::EaseInOut)
        | (CurveKind::EaseInBack, CurveKind::EaseInBack)
        | (CurveKind::EaseOutBack, CurveKind::EaseOutBack)
        | (CurveKind::EaseInOutBack, CurveKind::EaseInOutBack)
        | (CurveKind::Bounce, CurveKind::Bounce)
        | (CurveKind::BounceIn, CurveKind::BounceIn)
        | (CurveKind::BounceInOut, CurveKind::BounceInOut)
        | (CurveKind::ElasticIn, CurveKind::ElasticIn)
        | (CurveKind::ElasticOut, CurveKind::ElasticOut)
        | (CurveKind::ElasticInOut, CurveKind::ElasticInOut) => true,
        (CurveKind::Steps(left), CurveKind::Steps(right)) => left == right,
        (CurveKind::CubicBezier(left), CurveKind::CubicBezier(right)) => left == right,
        (CurveKind::Threshold(left), CurveKind::Threshold(right)) => left == right,
        (CurveKind::SawTooth(left), CurveKind::SawTooth(right)) => left == right,
        _ => false,
    }
}

#[allow(non_upper_case_globals)]
impl Curve {
    pub const Linear: Self = Self(CurveKind::Linear);
    pub const EaseIn: Self = Self(CurveKind::EaseIn);
    pub const EaseOut: Self = Self(CurveKind::EaseOut);
    pub const EaseInOut: Self = Self(CurveKind::EaseInOut);
    pub const EaseInBack: Self = Self(CurveKind::EaseInBack);
    pub const EaseOutBack: Self = Self(CurveKind::EaseOutBack);
    pub const EaseInOutBack: Self = Self(CurveKind::EaseInOutBack);
    pub const Bounce: Self = Self(CurveKind::Bounce);
    pub const BounceIn: Self = Self(CurveKind::BounceIn);
    pub const BounceInOut: Self = Self(CurveKind::BounceInOut);
    pub const ElasticIn: Self = Self(CurveKind::ElasticIn);
    pub const ElasticOut: Self = Self(CurveKind::ElasticOut);
    pub const ElasticInOut: Self = Self(CurveKind::ElasticInOut);

    /// Create a curve with a positive number of discrete steps.
    pub fn steps(steps: u32) -> Result<Self, AnimationSpecError> {
        if steps == 0 {
            return Err(AnimationSpecError::NonPositiveParameter("curve steps"));
        }
        Ok(Self(CurveKind::Steps(steps)))
    }

    /// Wrap a validated CSS-style cubic Bezier timing curve.
    #[must_use]
    pub fn cubic_bezier(curve: CubicBezier) -> Self {
        Self(CurveKind::CubicBezier(curve))
    }

    /// Own and reverse another curve.
    #[must_use]
    pub fn flipped(inner: Self) -> Self {
        Self(CurveKind::Flipped(Box::new(inner)))
    }

    /// Run an owned curve within a strict subinterval of normalized time.
    pub fn interval(begin: f32, end: f32, inner: Self) -> Result<Self, AnimationSpecError> {
        require_finite(begin, "curve interval begin")?;
        require_finite(end, "curve interval end")?;
        if !(0.0..=1.0).contains(&begin) || !(0.0..=1.0).contains(&end) || begin >= end {
            return Err(AnimationSpecError::ParameterOutOfRange("curve interval"));
        }
        Ok(Self(CurveKind::Interval {
            begin,
            end,
            inner: Box::new(inner),
        }))
    }

    /// Create a normalized step threshold.
    pub fn threshold(at: f32) -> Result<Self, AnimationSpecError> {
        require_finite(at, "curve threshold")?;
        if !(0.0..=1.0).contains(&at) {
            return Err(AnimationSpecError::ParameterOutOfRange("curve threshold"));
        }
        Ok(Self(CurveKind::Threshold(at)))
    }

    /// Create a positive-count repeating sawtooth.
    pub fn saw_tooth(count: u32) -> Result<Self, AnimationSpecError> {
        if count == 0 {
            return Err(AnimationSpecError::NonPositiveParameter("sawtooth count"));
        }
        Ok(Self(CurveKind::SawTooth(count)))
    }

    /// Sample with input time clamped to `[0, 1]`. Curve output is never
    /// clamped, preserving authored overshoot.
    pub fn sample(&self, t: f64) -> f64 {
        let mut curve = self;
        let mut t = t.clamp(0.0, 1.0);
        let mut output_is_flipped = false;
        let value = loop {
            break match &curve.0 {
                CurveKind::Linear => t,
                CurveKind::EaseIn => EASE_IN.sample(t),
                CurveKind::EaseOut => EASE_OUT.sample(t),
                CurveKind::EaseInOut => EASE_IN_OUT.sample(t),
                CurveKind::EaseInBack => ease_in_back(t),
                CurveKind::EaseOutBack => ease_out_back(t),
                CurveKind::EaseInOutBack => ease_in_out_back(t),
                CurveKind::Bounce => bounce_out(t),
                CurveKind::BounceIn => 1.0 - bounce_out(1.0 - t),
                CurveKind::BounceInOut => {
                    if t < 0.5 {
                        0.5 * (1.0 - bounce_out(1.0 - t * 2.0))
                    } else {
                        0.5 * bounce_out(t * 2.0 - 1.0) + 0.5
                    }
                }
                CurveKind::ElasticIn => elastic_in(t),
                CurveKind::ElasticOut => elastic_out(t),
                CurveKind::ElasticInOut => elastic_in_out(t),
                CurveKind::Steps(steps) => steps_sample(t, *steps),
                CurveKind::CubicBezier(bezier) => bezier.sample(t),
                CurveKind::Flipped(inner) => {
                    t = 1.0 - t;
                    output_is_flipped = !output_is_flipped;
                    curve = inner;
                    continue;
                }
                CurveKind::Interval { begin, end, inner } => {
                    let begin = f64::from(*begin);
                    let end = f64::from(*end);
                    if t <= begin {
                        0.0
                    } else if t >= end {
                        1.0
                    } else {
                        t = (t - begin) / (end - begin);
                        curve = inner;
                        continue;
                    }
                }
                CurveKind::Threshold(at) => {
                    if t >= f64::from(*at) {
                        1.0
                    } else {
                        0.0
                    }
                }
                CurveKind::SawTooth(count) => {
                    if t >= 1.0 {
                        1.0
                    } else {
                        (t * f64::from(*count)).fract()
                    }
                }
            };
        };
        if output_is_flipped {
            1.0 - value
        } else {
            value
        }
    }

    /// Approximate normalized derivative at `t`.
    pub fn velocity(&self, t: f64) -> f64 {
        let epsilon = 0.001_f64;
        let before = (t - epsilon).max(0.0);
        let after = (t + epsilon).min(1.0);
        if (after - before).abs() <= f64::EPSILON {
            return 0.0;
        }
        (self.sample(after) - self.sample(before)) / (after - before)
    }

    pub(crate) fn hash_structural<H: Hasher>(&self, state: &mut H) {
        let mut current = self;
        loop {
            match &current.0 {
                CurveKind::Linear => 0_u8.hash(state),
                CurveKind::EaseIn => 1_u8.hash(state),
                CurveKind::EaseOut => 2_u8.hash(state),
                CurveKind::EaseInOut => 3_u8.hash(state),
                CurveKind::EaseInBack => 4_u8.hash(state),
                CurveKind::EaseOutBack => 5_u8.hash(state),
                CurveKind::EaseInOutBack => 6_u8.hash(state),
                CurveKind::Bounce => 7_u8.hash(state),
                CurveKind::BounceIn => 8_u8.hash(state),
                CurveKind::BounceInOut => 9_u8.hash(state),
                CurveKind::ElasticIn => 10_u8.hash(state),
                CurveKind::ElasticOut => 11_u8.hash(state),
                CurveKind::ElasticInOut => 12_u8.hash(state),
                CurveKind::Steps(steps) => {
                    13_u8.hash(state);
                    steps.hash(state);
                }
                CurveKind::CubicBezier(bezier) => {
                    14_u8.hash(state);
                    hash_f32(bezier.x1, state);
                    hash_f32(bezier.y1, state);
                    hash_f32(bezier.x2, state);
                    hash_f32(bezier.y2, state);
                }
                CurveKind::Flipped(inner) => {
                    15_u8.hash(state);
                    current = inner;
                    continue;
                }
                CurveKind::Interval { begin, end, inner } => {
                    16_u8.hash(state);
                    hash_f32(*begin, state);
                    hash_f32(*end, state);
                    current = inner;
                    continue;
                }
                CurveKind::Threshold(at) => {
                    17_u8.hash(state);
                    hash_f32(*at, state);
                }
                CurveKind::SawTooth(count) => {
                    18_u8.hash(state);
                    count.hash(state);
                }
            }
            return;
        }
    }
}

fn hash_f32<H: Hasher>(value: f32, state: &mut H) {
    if value == 0.0 {
        0_u32.hash(state);
    } else {
        value.to_bits().hash(state);
    }
}

impl Drop for Curve {
    fn drop(&mut self) {
        let mut current = std::mem::replace(&mut self.0, CurveKind::Linear);
        loop {
            let next = match current {
                CurveKind::Flipped(mut inner) => {
                    Some(std::mem::replace(&mut inner.0, CurveKind::Linear))
                }
                CurveKind::Interval { mut inner, .. } => {
                    Some(std::mem::replace(&mut inner.0, CurveKind::Linear))
                }
                _ => None,
            };
            let Some(next) = next else {
                break;
            };
            current = next;
        }
    }
}

impl From<CubicBezier> for Curve {
    fn from(curve: CubicBezier) -> Self {
        Self::cubic_bezier(curve)
    }
}

impl Default for Curve {
    fn default() -> Self {
        Self::EaseInOut
    }
}

fn require_finite(value: f32, parameter: &'static str) -> Result<(), AnimationSpecError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(AnimationSpecError::NonFiniteParameter(parameter))
    }
}

const BACK_OVERSHOOT: f64 = 1.701_585;

#[inline]
fn ease_in_back(t: f64) -> f64 {
    let s = BACK_OVERSHOOT;
    t * t * ((s + 1.0) * t - s)
}

#[inline]
fn ease_out_back(t: f64) -> f64 {
    let s = BACK_OVERSHOOT;
    let p = t - 1.0;
    p * p * ((s + 1.0) * p + s) + 1.0
}

#[inline]
fn ease_in_out_back(t: f64) -> f64 {
    let s = BACK_OVERSHOOT * 1.525;
    if t < 0.5 {
        let p = 2.0 * t;
        0.5 * (p * p * ((s + 1.0) * p - s))
    } else {
        let p = 2.0 * t - 2.0;
        0.5 * (p * p * ((s + 1.0) * p + s) + 2.0)
    }
}

#[inline]
fn bounce_out(t: f64) -> f64 {
    let n1 = 7.5625_f64;
    let d1 = 2.75_f64;
    if t < 1.0 / d1 {
        n1 * t * t
    } else if t < 2.0 / d1 {
        let p = t - 1.5 / d1;
        n1 * p * p + 0.75
    } else if t < 2.5 / d1 {
        let p = t - 2.25 / d1;
        n1 * p * p + 0.9375
    } else {
        let p = t - 2.625 / d1;
        n1 * p * p + 0.984_375
    }
}

#[inline]
fn elastic_in(t: f64) -> f64 {
    if t == 0.0 {
        return 0.0;
    }
    if t == 1.0 {
        return 1.0;
    }
    let period = 0.4_f64;
    let t = t - 1.0;
    -(2.0_f64.powf(10.0 * t)) * ((t - period / 4.0) * std::f64::consts::TAU / period).sin()
}

#[inline]
fn elastic_out(t: f64) -> f64 {
    if t == 0.0 {
        return 0.0;
    }
    if t == 1.0 {
        return 1.0;
    }
    let period = 0.4_f64;
    2.0_f64.powf(-10.0 * t) * ((t - period / 4.0) * std::f64::consts::TAU / period).sin() + 1.0
}

#[inline]
fn elastic_in_out(t: f64) -> f64 {
    if t == 0.0 {
        return 0.0;
    }
    if t == 1.0 {
        return 1.0;
    }
    let period = 0.6_f64;
    let t = 2.0 * t - 1.0;
    if t < 0.0 {
        -0.5 * 2.0_f64.powf(10.0 * t) * ((t - period / 4.0) * std::f64::consts::TAU / period).sin()
    } else {
        2.0_f64.powf(-10.0 * t) * ((t - period / 4.0) * std::f64::consts::TAU / period).sin() * 0.5
            + 1.0
    }
}

#[inline]
fn steps_sample(t: f64, steps: u32) -> f64 {
    if t >= 1.0 {
        return 1.0;
    }
    let count = f64::from(steps);
    (t * count).floor() / count
}

/// Validated cubic Bezier timing curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

impl CubicBezier {
    const fn unchecked(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    /// Construct a timing curve. X controls must be in `[0, 1]`; finite Y
    /// controls may leave that interval to author overshoot.
    pub fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Result<Self, AnimationSpecError> {
        require_finite(x1, "cubic Bezier x1")?;
        require_finite(y1, "cubic Bezier y1")?;
        require_finite(x2, "cubic Bezier x2")?;
        require_finite(y2, "cubic Bezier y2")?;
        if !(0.0..=1.0).contains(&x1) || !(0.0..=1.0).contains(&x2) {
            return Err(AnimationSpecError::ParameterOutOfRange(
                "cubic Bezier x controls",
            ));
        }
        Ok(Self::unchecked(x1, y1, x2, y2))
    }

    /// Sample Y for normalized X without clamping the authored output.
    pub fn sample(self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        if x == 0.0 || x == 1.0 {
            return x;
        }
        if self.x1 == self.y1 && self.x2 == self.y2 {
            return x;
        }
        let parameter = if x <= 0.5 {
            solve_cubic_parameter(x, f64::from(self.x1), f64::from(self.x2))
        } else {
            1.0 - solve_cubic_parameter(1.0 - x, 1.0 - f64::from(self.x2), 1.0 - f64::from(self.x1))
        };
        cubic_axis(parameter, f64::from(self.y1), f64::from(self.y2))
    }
}

fn solve_cubic_parameter(target: f64, p1: f64, p2: f64) -> f64 {
    let mut low = 0.0;
    let mut high = 1.0;
    let mut parameter = if p1 > 0.0 {
        (target / (3.0 * p1)).clamp(0.0, 1.0)
    } else if p2 > 0.0 {
        (target / (3.0 * p2)).sqrt().clamp(0.0, 1.0)
    } else {
        target.cbrt()
    };
    let tolerance = (target * 8.0 * f64::EPSILON).max(f64::MIN_POSITIVE);
    let mut best_parameter = parameter;
    let mut best_error = (cubic_axis(parameter, p1, p2) - target).abs();

    for _ in 0..12 {
        let sampled = cubic_axis(parameter, p1, p2);
        let error = sampled - target;
        if error.abs() < best_error {
            best_parameter = parameter;
            best_error = error.abs();
        }
        if error.abs() <= tolerance {
            return parameter;
        }
        if error < 0.0 {
            low = parameter;
        } else {
            high = parameter;
        }

        let derivative = cubic_axis_derivative(parameter, p1, p2);
        let newton = parameter - error / derivative;
        parameter = if derivative > f64::MIN_POSITIVE && (low..high).contains(&newton) {
            newton
        } else {
            (low + high) * 0.5
        };
    }

    for _ in 0..64 {
        parameter = (low + high) * 0.5;
        let sampled = cubic_axis(parameter, p1, p2);
        let error = sampled - target;
        if error.abs() < best_error {
            best_parameter = parameter;
            best_error = error.abs();
        }
        if error.abs() <= tolerance {
            break;
        }
        if sampled < target {
            low = parameter;
        } else {
            high = parameter;
        }
    }
    best_parameter
}

#[inline]
fn cubic_axis(t: f64, p1: f64, p2: f64) -> f64 {
    let inverse = 1.0 - t;
    3.0 * inverse * inverse * t * p1 + 3.0 * inverse * t * t * p2 + t * t * t
}

#[inline]
fn cubic_axis_derivative(t: f64, p1: f64, p2: f64) -> f64 {
    let inverse = 1.0 - t;
    3.0 * inverse * inverse * p1 + 6.0 * inverse * t * (p2 - p1) + 3.0 * t * t * (1.0 - p2)
}

const EASE_IN: CubicBezier = CubicBezier::unchecked(0.42, 0.0, 1.0, 1.0);
const EASE_OUT: CubicBezier = CubicBezier::unchecked(0.0, 0.0, 0.58, 1.0);
const EASE_IN_OUT: CubicBezier = CubicBezier::unchecked(0.42, 0.0, 0.58, 1.0);

/// Validated physical spring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    mass: f32,
    stiffness: f32,
    damping: f32,
    epsilon: f32,
    response: f32,
    unit_settling_duration: Option<Duration>,
}

impl Spring {
    const DEFAULT_EPSILON: f32 = 0.005;

    /// Construct a spring from direct mass, stiffness, and damping values.
    /// Zero damping is valid and produces a continuous spring.
    pub fn new(mass: f32, stiffness: f32, damping: f32) -> Result<Self, AnimationSpecError> {
        require_positive(mass, "spring mass")?;
        require_positive(stiffness, "spring stiffness")?;
        require_non_negative(damping, "spring damping")?;
        let natural_frequency = (f64::from(stiffness) / f64::from(mass)).sqrt();
        let response = finite_positive_f32(
            std::f64::consts::TAU / natural_frequency,
            "spring physical response",
        )?;
        Self::build(mass, stiffness, damping, Self::DEFAULT_EPSILON, response)
    }

    /// Construct a SwiftUI-style response/damping-ratio spring.
    pub fn from_response_damping_ratio(
        response: f32,
        damping_ratio: f32,
    ) -> Result<Self, AnimationSpecError> {
        require_positive(response, "spring response")?;
        require_non_negative(damping_ratio, "spring damping ratio")?;
        let mass = 1.0_f32;
        let omega = std::f64::consts::TAU / f64::from(response);
        let stiffness = finite_positive_f32(
            f64::from(mass) * omega * omega,
            "spring stiffness derived from response",
        )?;
        let damping = finite_non_negative_f32(
            2.0 * f64::from(damping_ratio) * (f64::from(mass) * f64::from(stiffness)).sqrt(),
            "spring damping derived from response",
        )?;
        Self::build(mass, stiffness, damping, Self::DEFAULT_EPSILON, response)
    }

    /// Construct a duration/bounce spring. Bounce must be in `[-1, 1]`.
    pub fn from_duration_bounce(
        duration: Duration,
        bounce: f32,
    ) -> Result<Self, AnimationSpecError> {
        let response = duration.as_secs_f32();
        require_positive(response, "spring duration")?;
        require_finite(bounce, "spring bounce")?;
        if !(-1.0..=1.0).contains(&bounce) {
            return Err(AnimationSpecError::ParameterOutOfRange("spring bounce"));
        }
        Self::from_response_damping_ratio(response, 1.0 - bounce)
    }

    fn build(
        mass: f32,
        stiffness: f32,
        damping: f32,
        epsilon: f32,
        response: f32,
    ) -> Result<Self, AnimationSpecError> {
        let damping_ratio =
            f64::from(damping) / (2.0 * (f64::from(mass) * f64::from(stiffness)).sqrt());
        if !damping_ratio.is_finite() || damping_ratio > f64::from(f32::MAX) {
            return Err(AnimationSpecError::ParameterOutOfRange(
                "spring damping ratio derived from physical parameters",
            ));
        }
        let mut spring = Self {
            mass,
            stiffness,
            damping,
            epsilon,
            response,
            unit_settling_duration: None,
        };
        spring.unit_settling_duration = spring.settling_duration(1.0, 0.0)?;
        Ok(spring)
    }

    /// Override the positive settle threshold and revalidate duration.
    pub fn with_epsilon(mut self, epsilon: f32) -> Result<Self, AnimationSpecError> {
        require_positive(epsilon, "spring epsilon")?;
        self.epsilon = epsilon;
        self.unit_settling_duration = self.settling_duration(1.0, 0.0)?;
        Ok(self)
    }

    pub(crate) const fn unit_settling_duration(self) -> Option<Duration> {
        self.unit_settling_duration
    }

    pub(crate) fn hash_structural<H: Hasher>(self, state: &mut H) {
        hash_f32(self.mass, state);
        hash_f32(self.stiffness, state);
        hash_f32(self.damping, state);
        hash_f32(self.epsilon, state);
        hash_f32(self.response, state);
        self.unit_settling_duration.hash(state);
    }

    /// Damping ratio derived from the validated physical parameters.
    pub fn damping_ratio(self) -> f32 {
        (f64::from(self.damping)
            / (2.0 * (f64::from(self.mass) * f64::from(self.stiffness)).sqrt())) as f32
    }

    /// Natural angular frequency in radians per second.
    pub fn natural_frequency(self) -> f32 {
        (f64::from(self.stiffness) / f64::from(self.mass)).sqrt() as f32
    }

    /// Solve displacement and velocity at `t` seconds.
    pub fn solve(self, t: f64, x0: f64, v0: f64) -> (f64, f64) {
        let omega = (f64::from(self.stiffness) / f64::from(self.mass)).sqrt();
        let zeta = f64::from(self.damping)
            / (2.0 * (f64::from(self.mass) * f64::from(self.stiffness)).sqrt());
        if zeta < 1.0 - 1e-4 {
            let omega_d = omega * (1.0 - zeta * zeta).sqrt();
            let decay = (-zeta * omega * t).exp();
            let cosine = (omega_d * t).cos();
            let sine = (omega_d * t).sin();
            let a = x0;
            let b = (v0 + zeta * omega * x0) / omega_d;
            let position = decay * (a * cosine + b * sine);
            let velocity = decay
                * ((-zeta * omega) * (a * cosine + b * sine) + omega_d * (-a * sine + b * cosine));
            (position, velocity)
        } else if zeta > 1.0 + 1e-4 {
            let root = (zeta * zeta - 1.0).sqrt();
            let r1 = -omega / (zeta + root);
            let r2 = -omega * (zeta + root);
            let a = (v0 - r2 * x0) / (r1 - r2);
            let b = x0 - a;
            let position = a * (r1 * t).exp() + b * (r2 * t).exp();
            let velocity = a * r1 * (r1 * t).exp() + b * r2 * (r2 * t).exp();
            (position, velocity)
        } else {
            let decay = (-omega * t).exp();
            let position = decay * (x0 + (v0 + omega * x0) * t);
            let velocity = decay * (v0 - omega * (v0 + omega * x0) * t);
            (position, velocity)
        }
    }

    /// Return the finite settling duration, or `None` for a non-settling
    /// undamped spring. No arbitrary time cap is applied.
    pub fn settling_duration(
        self,
        x0: f64,
        v0: f64,
    ) -> Result<Option<Duration>, AnimationSpecError> {
        require_finite_f64(x0, "spring initial displacement")?;
        require_finite_f64(v0, "spring initial velocity")?;
        let epsilon = f64::from(self.epsilon);
        if x0 == 0.0 && v0 == 0.0 {
            return Ok(Some(Duration::ZERO));
        }
        let omega = (f64::from(self.stiffness) / f64::from(self.mass)).sqrt();
        let zeta = f64::from(self.damping)
            / (2.0 * (f64::from(self.mass) * f64::from(self.stiffness)).sqrt());
        if zeta == 0.0 {
            return Ok(None);
        }
        let envelope_epsilon = epsilon * (1.0 - 1e-6);
        let seconds = if zeta < 1.0 - 1e-4 {
            let decay = zeta * omega;
            let omega_d = omega * (1.0 - zeta * zeta).sqrt();
            let a = x0;
            let b = (v0 + decay * x0) / omega_d;
            let position_amplitude = a.hypot(b);
            let velocity_cosine = -decay * a + omega_d * b;
            let velocity_sine = -decay * b - omega_d * a;
            let velocity_amplitude = velocity_cosine.hypot(velocity_sine);
            exponential_envelope_time(position_amplitude, decay, envelope_epsilon)?.max(
                exponential_envelope_time(velocity_amplitude, decay, envelope_epsilon)?,
            )
        } else if zeta > 1.0 + 1e-4 {
            let root = (zeta * zeta - 1.0).sqrt();
            let r1 = -omega / (zeta + root);
            let r2 = -omega * (zeta + root);
            let a = (v0 - r2 * x0) / (r1 - r2);
            let b = x0 - a;
            let position_amplitude = a.abs() + b.abs();
            let velocity_amplitude = (a * r1).abs() + (b * r2).abs();
            exponential_envelope_time(position_amplitude, -r1, envelope_epsilon)?.max(
                exponential_envelope_time(velocity_amplitude, -r1, envelope_epsilon)?,
            )
        } else {
            let linear_position = v0 + omega * x0;
            let constant_velocity = v0;
            let linear_velocity = -omega * linear_position;
            linear_exponential_envelope_time(
                x0.abs(),
                linear_position.abs(),
                omega,
                envelope_epsilon,
            )?
            .max(linear_exponential_envelope_time(
                constant_velocity.abs(),
                linear_velocity.abs(),
                omega,
                envelope_epsilon,
            )?)
        };
        let mut duration = duration_from_secs_ceil(seconds)?;
        loop {
            let (position, velocity) = self.solve(duration.as_secs_f64(), x0, v0);
            if position.abs() <= epsilon && velocity.abs() <= epsilon {
                return Ok(Some(duration));
            }
            duration = next_f64_sample_duration(duration)?;
        }
    }

    /// Perceptual response derived from the validated physics.
    pub fn response(self) -> f32 {
        self.response
    }
}

impl Default for Spring {
    fn default() -> Self {
        Self::from_response_damping_ratio(0.5, 0.825).expect("default spring parameters are valid")
    }
}

fn require_positive(value: f32, parameter: &'static str) -> Result<(), AnimationSpecError> {
    require_finite(value, parameter)?;
    if value <= 0.0 {
        Err(AnimationSpecError::NonPositiveParameter(parameter))
    } else {
        Ok(())
    }
}

fn require_non_negative(value: f32, parameter: &'static str) -> Result<(), AnimationSpecError> {
    require_finite(value, parameter)?;
    if value < 0.0 {
        Err(AnimationSpecError::NegativeParameter(parameter))
    } else {
        Ok(())
    }
}

fn require_finite_f64(value: f64, parameter: &'static str) -> Result<(), AnimationSpecError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(AnimationSpecError::NonFiniteParameter(parameter))
    }
}

fn finite_positive_f32(value: f64, parameter: &'static str) -> Result<f32, AnimationSpecError> {
    if !value.is_finite() || value <= 0.0 || value > f64::from(f32::MAX) {
        return Err(AnimationSpecError::ParameterOutOfRange(parameter));
    }
    let value = value as f32;
    if value == 0.0 {
        Err(AnimationSpecError::ParameterOutOfRange(parameter))
    } else {
        Ok(value)
    }
}

fn finite_non_negative_f32(value: f64, parameter: &'static str) -> Result<f32, AnimationSpecError> {
    if !value.is_finite() || value < 0.0 || value > f64::from(f32::MAX) {
        return Err(AnimationSpecError::ParameterOutOfRange(parameter));
    }
    let narrowed = value as f32;
    if value > 0.0 && narrowed == 0.0 {
        Err(AnimationSpecError::ParameterOutOfRange(parameter))
    } else {
        Ok(narrowed)
    }
}

fn exponential_envelope_time(
    amplitude: f64,
    decay: f64,
    epsilon: f64,
) -> Result<f64, AnimationSpecError> {
    if amplitude <= epsilon {
        return Ok(0.0);
    }
    let seconds = (amplitude.ln() - epsilon.ln()) / decay;
    if seconds.is_finite() && seconds >= 0.0 {
        Ok(seconds)
    } else {
        Err(AnimationSpecError::DurationOverflow)
    }
}

fn linear_exponential_envelope_time(
    constant: f64,
    linear: f64,
    decay: f64,
    epsilon: f64,
) -> Result<f64, AnimationSpecError> {
    let peak = if linear == 0.0 {
        0.0
    } else {
        (decay.recip() - constant / linear).max(0.0)
    };
    let envelope = |time: f64| (constant + linear * time) * (-decay * time).exp();
    if envelope(peak) <= epsilon {
        return Ok(0.0);
    }

    let mut high = peak.max(decay.recip());
    let mut found_upper_bound = false;
    for _ in 0..256 {
        if envelope(high) <= epsilon {
            found_upper_bound = true;
            break;
        }
        high *= 2.0;
        if !high.is_finite() {
            return Err(AnimationSpecError::DurationOverflow);
        }
    }
    if !found_upper_bound {
        return Err(AnimationSpecError::DurationOverflow);
    }

    let mut low = peak;
    for _ in 0..64 {
        let middle = (low + high) * 0.5;
        if envelope(middle) > epsilon {
            low = middle;
        } else {
            high = middle;
        }
    }
    Ok(high)
}

fn next_f64_sample_duration(duration: Duration) -> Result<Duration, AnimationSpecError> {
    let one_nanosecond_later = duration
        .checked_add(Duration::from_nanos(1))
        .ok_or(AnimationSpecError::DurationOverflow)?;
    let sampled_seconds = duration.as_secs_f64();
    let next_sample = f64::from_bits(sampled_seconds.to_bits() + 1);
    Ok(one_nanosecond_later.max(duration_from_secs_ceil(next_sample)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_rejects_non_finite_parameters() {
        assert!(Curve::interval(f32::NAN, 1.0, Curve::Linear).is_err());
        assert!(Curve::interval(0.0, f32::INFINITY, Curve::Linear).is_err());
        assert!(Curve::threshold(f32::NEG_INFINITY).is_err());
        assert!(Curve::steps(0).is_err());
        assert!(Curve::saw_tooth(0).is_err());
    }

    #[test]
    fn cubic_bezier_rejects_x_controls_outside_unit_interval() {
        assert!(CubicBezier::new(-0.01, 0.0, 0.5, 1.0).is_err());
        assert!(CubicBezier::new(0.5, 0.0, 1.01, 1.0).is_err());
        assert!(CubicBezier::new(f32::NAN, 0.0, 0.5, 1.0).is_err());
    }

    #[test]
    fn cubic_bezier_preserves_finite_y_overshoot() {
        let curve = CubicBezier::new(0.25, 2.0, 0.75, 2.0).unwrap();
        assert!(curve.sample(0.5) > 1.0);
    }

    #[test]
    fn cubic_bezier_inverts_accurately_near_both_endpoints() {
        let diagonal = CubicBezier::new(0.0, 0.0, 1.0, 1.0).unwrap();
        for input in [f32::from_bits(1), 1e-8, 1e-6, 1.0 - 1e-6] {
            assert_eq!(
                diagonal.sample(f64::from(input)),
                f64::from(input),
                "input {input:e}"
            );
        }

        let flat_start = CubicBezier::new(0.0, 1.0, 0.0, 1.0).unwrap();
        for input in [f32::from_bits(1), 1e-30, 1e-12] {
            let parameter = f64::from(input).cbrt();
            let expected = cubic_axis(parameter, 1.0, 1.0);
            let sampled = flat_start.sample(f64::from(input));
            assert!(
                (sampled - expected).abs() <= expected * 1e-5,
                "input {input:e}: expected {expected:e}, got {sampled:e}"
            );
        }

        let flat_end = CubicBezier::new(1.0, 0.0, 1.0, 0.0).unwrap();
        let input = 1.0 - 1e-6_f32;
        let parameter = 1.0 - (1.0 - f64::from(input)).cbrt();
        let expected = parameter.powi(3);
        let sampled = flat_end.sample(f64::from(input));
        assert!(
            (sampled - expected).abs() <= (1.0 - expected) * 1e-5,
            "expected {expected:e}, got {sampled:e}"
        );
    }

    #[test]
    fn spring_rejects_non_finite_or_non_positive_physics() {
        assert!(Spring::new(0.0, 100.0, 10.0).is_err());
        assert!(Spring::new(1.0, -1.0, 10.0).is_err());
        assert!(Spring::new(1.0, 100.0, -0.01).is_err());
        assert!(Spring::new(f32::NAN, 100.0, 10.0).is_err());
        assert!(Spring::from_response_damping_ratio(0.0, 0.8).is_err());
        assert!(Spring::from_response_damping_ratio(0.4, f32::INFINITY).is_err());
        assert!(
            Spring::from_response_damping_ratio(1e15, f32::from_bits(1)).is_err(),
            "a positive authored damping ratio must not silently underflow to undamped"
        );
    }

    #[test]
    fn undamped_spring_is_continuous_instead_of_artificially_capped() {
        let spring = Spring::new(1.0, 100.0, 0.0).unwrap();
        assert_eq!(spring.settling_duration(1.0, 0.0).unwrap(), None);
    }

    #[test]
    fn cubic_bezier_respects_endpoints() {
        let curve = CubicBezier::new(0.42, 0.0, 0.58, 1.0).unwrap();
        assert_eq!(curve.sample(0.0), 0.0);
        assert_eq!(curve.sample(1.0), 1.0);
        assert!((curve.sample(0.5) - 0.5).abs() < 0.02);
    }

    #[test]
    fn named_curves_preserve_expected_shapes() {
        for curve in [
            Curve::Linear,
            Curve::EaseIn,
            Curve::EaseOut,
            Curve::EaseInOut,
        ] {
            assert!(curve.sample(0.25) <= curve.sample(0.75));
        }
        assert!(Curve::EaseOutBack.sample(0.85) > 1.0);
        assert_eq!(Curve::EaseOutBack.sample(1.0), 1.0);
    }

    #[test]
    fn elastic_curves_preserve_exact_endpoints() {
        for curve in [Curve::ElasticIn, Curve::ElasticOut, Curve::ElasticInOut] {
            assert_eq!(curve.sample(0.0), 0.0);
            assert_eq!(curve.sample(1.0), 1.0);
        }
    }

    #[test]
    fn parametric_curves_sample_validated_parameters() {
        let steps = Curve::steps(4).unwrap();
        assert_eq!(steps.sample(0.24), 0.0);
        assert_eq!(steps.sample(0.26), 0.25);
        let interval = Curve::interval(0.25, 0.75, Curve::EaseIn).unwrap();
        assert_eq!(interval.sample(0.0), 0.0);
        assert_eq!(interval.sample(1.0), 1.0);
    }

    #[test]
    fn spring_solves_all_damping_regimes() {
        for damping_ratio in [0.7, 1.0, 1.5] {
            let spring = Spring::from_response_damping_ratio(0.4, damping_ratio).unwrap();
            let (position, velocity) = spring.solve(2.0, 1.0, 0.0);
            assert!(position.is_finite());
            assert!(velocity.is_finite());
        }
    }

    #[test]
    fn spring_preserves_finite_transients_beyond_f32_range() {
        let spring = Spring::from_response_damping_ratio(1_000.0, 0.7).unwrap();
        let (position, velocity) = spring.solve(10.0, 0.0, f64::from(f32::MAX));

        assert!(position.is_finite(), "position overflowed: {position}");
        assert!(velocity.is_finite(), "velocity overflowed: {velocity}");
        assert!(
            position.abs() > f64::from(f32::MAX),
            "expected a finite transient beyond f32 range, got {position}"
        );
    }

    #[test]
    fn finite_spring_duration_is_not_artificially_capped() {
        let spring = Spring::new(1.0, 1.0, 0.01).unwrap();
        let duration = spring.settling_duration(1.0, 0.0).unwrap().unwrap();
        assert!(duration > Duration::from_secs(30), "got {duration:?}");
    }

    #[test]
    fn finite_spring_duration_does_not_precede_actual_settling() {
        for damping_ratio in [0.7, 1.0, 10.0] {
            let spring = Spring::from_response_damping_ratio(0.4, damping_ratio).unwrap();
            let duration = spring.settling_duration(1.0, 0.0).unwrap().unwrap();
            let (position, velocity) = spring.solve(duration.as_secs_f64(), 1.0, 0.0);
            let epsilon = f64::from(spring.epsilon);
            assert!(
                position.abs() <= epsilon,
                "ratio {damping_ratio} ended at position {position} after {duration:?}"
            );
            assert!(
                velocity.abs() <= epsilon,
                "ratio {damping_ratio} ended at velocity {velocity} after {duration:?}"
            );
        }
    }

    #[test]
    fn spring_duration_is_conservative_for_public_f64_sampling() {
        let spring = Spring::from_response_damping_ratio(1_000.0, 0.999_95).unwrap();
        let x0 = 1e-20;
        let v0 = 1e20;
        let duration = spring.settling_duration(x0, v0).unwrap().unwrap();
        let (position, velocity) = spring.solve(duration.as_secs_f64(), x0, v0);
        let epsilon = f64::from(spring.epsilon);

        assert!(
            position.abs() <= epsilon,
            "position {position} exceeded epsilon {} at {duration:?} (sampled as {})",
            spring.epsilon,
            duration.as_secs_f64()
        );
        assert!(
            velocity.abs() <= epsilon,
            "velocity {velocity} exceeded epsilon {} at {duration:?} (sampled as {})",
            spring.epsilon,
            duration.as_secs_f64()
        );
    }

    #[test]
    fn spring_duration_is_never_early_across_f64_time_boundaries() {
        for response in [0.001, 0.4, 1_000.0] {
            for damping_ratio in [0.000_1, 0.7, 0.999_95, 1.0, 1.000_05, 10.0] {
                let spring = Spring::from_response_damping_ratio(response, damping_ratio).unwrap();
                for (x0, v0) in [
                    (1e-20, 1e20),
                    (1.0, -1e20),
                    (-1e20, 1e-20),
                    (f64::from(f32::MAX), 0.0),
                ] {
                    let duration = spring.settling_duration(x0, v0).unwrap().unwrap();
                    let (position, velocity) = spring.solve(duration.as_secs_f64(), x0, v0);
                    let epsilon = f64::from(spring.epsilon);
                    assert!(
                        position.abs() <= epsilon,
                        "response {response}, ratio {damping_ratio}, x0 {x0:e}, v0 {v0:e}, \
                         duration {duration:?}: position {position:e}"
                    );
                    assert!(
                        velocity.abs() <= epsilon,
                        "response {response}, ratio {damping_ratio}, x0 {x0:e}, v0 {v0:e}, \
                         duration {duration:?}: velocity {velocity:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn positive_sub_nanosecond_spring_duration_rounds_up() {
        let stiffness = 1e38_f32;
        let critical_damping = 2.0 * stiffness.sqrt();
        let spring = Spring::new(1.0, stiffness, critical_damping).unwrap();
        let duration = spring.settling_duration(1.0, 0.0).unwrap().unwrap();
        assert_eq!(duration, Duration::from_nanos(1));
        let (position, velocity) = spring.solve(duration.as_secs_f64(), 1.0, 0.0);
        let epsilon = f64::from(spring.epsilon);
        assert!(position.abs() <= epsilon, "position {position}");
        assert!(velocity.abs() <= epsilon, "velocity {velocity}");
    }

    #[test]
    fn deeply_owned_curve_samples_and_drops_without_recursing() {
        const PROBE_ENV: &str = "KUI_DEEP_CURVE_STACK_PROBE";
        if std::env::var_os(PROBE_ENV).is_some() {
            let mut curve = Curve::Linear;
            for index in 0..100_000 {
                curve = if index % 2 == 0 {
                    Curve::flipped(curve)
                } else {
                    Curve::interval(0.0, 1.0, curve).unwrap()
                };
            }
            assert_eq!(curve.sample(0.25), 0.25);
            drop(curve);
            return;
        }

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::curve::tests::deeply_owned_curve_samples_and_drops_without_recursing",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .status()
            .unwrap();
        assert!(status.success(), "deep curve probe failed: {status}");
    }

    #[test]
    fn deeply_owned_curve_clone_equality_and_debug_are_stack_safe() {
        const PROBE_ENV: &str = "KUI_DEEP_CURVE_TRAITS_PROBE";
        if std::env::var_os(PROBE_ENV).is_some() {
            let mut curve = Curve::Linear;
            for index in 0..100_000 {
                curve = if index % 2 == 0 {
                    Curve::flipped(curve)
                } else {
                    Curve::interval(0.0, 1.0, curve).unwrap()
                };
            }
            let cloned = curve.clone();
            assert_eq!(curve, cloned);
            assert_eq!(curve.sample(0.37), cloned.sample(0.37));
            let debug = format!("{curve:?}");
            assert!(!debug.is_empty());
            drop(curve);
            drop(cloned);
            return;
        }

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::curve::tests::deeply_owned_curve_clone_equality_and_debug_are_stack_safe",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .status()
            .unwrap();
        assert!(status.success(), "deep curve traits probe failed: {status}");
    }

    #[test]
    fn owned_nested_curves_do_not_require_static_references() {
        let curve = Curve::flipped(Curve::interval(0.2, 0.8, Curve::EaseInOut).unwrap());
        assert!(curve.sample(0.5).is_finite());
    }
}
