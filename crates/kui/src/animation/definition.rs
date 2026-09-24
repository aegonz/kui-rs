use std::collections::{HashMap, HashSet, hash_map::RandomState};
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::curve::{Curve, Spring};
use super::decay::DecaySolver;
use super::keyframes::Keyframes;
use super::policy::AnimationPolicy;

const REDUCED_MOTION_MAX_DURATION: Duration = Duration::from_millis(100);
const DECAY_SETTLE_VELOCITY: f64 = 0.002_478_752_176_666_358_5; // e^-6

/// Kind of visual change an animation drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationChannel {
    /// Opacity-only animation.
    Opacity,
    /// Motion transform such as offset, scale, rotation, or matched geometry.
    Motion,
    /// Layout-affecting animation such as frame size.
    Layout,
    /// Color interpolation.
    Color,
}

/// Validation failure while authoring an animation value object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnimationSpecError {
    /// A numeric parameter was NaN or infinite.
    NonFiniteParameter(&'static str),
    /// A parameter that must be strictly positive was zero or negative.
    NonPositiveParameter(&'static str),
    /// A parameter that permits zero was negative.
    NegativeParameter(&'static str),
    /// A finite parameter was outside its documented range.
    ParameterOutOfRange(&'static str),
    /// A keyframe track contained fewer than two frames.
    TooFewKeyframes,
    /// Keyframe times were not strictly increasing.
    KeyframeTimesNotStrictlyIncreasing { index: usize },
    /// A keyframe track did not begin at time zero with value zero.
    KeyframeMustStartAtZero,
    /// A keyframe track did not terminate at value one.
    KeyframeMustEndAtOne,
    /// A sequence had no explicit steps.
    EmptySequence,
    /// A sequence's final explicit destination was not exactly one.
    SequenceTerminalDestinationMustBeOne,
    /// An infinite step made a later sequence step unreachable.
    InfiniteSequenceStepMustBeLast { index: usize },
    /// Repetition was applied more than once to the same authored spec.
    RepeatAlreadyConfigured,
    /// Repetition cannot make progress because its child is already infinite.
    CannotRepeatInfiniteAnimation,
    /// A forever repeat would continuously resample an immediate animation.
    ForeverRepeatOfImmediateAnimation,
    /// A naturally terminating operation received an infinite specification.
    InfiniteAnimationNotAllowed,
    /// Finite duration arithmetic exceeded [`Duration::MAX`].
    DurationOverflow,
}

impl fmt::Display for AnimationSpecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteParameter(parameter) => {
                write!(formatter, "{parameter} must be finite")
            }
            Self::NonPositiveParameter(parameter) => {
                write!(formatter, "{parameter} must be greater than zero")
            }
            Self::NegativeParameter(parameter) => {
                write!(formatter, "{parameter} must not be negative")
            }
            Self::ParameterOutOfRange(parameter) => {
                write!(formatter, "{parameter} is outside its valid range")
            }
            Self::TooFewKeyframes => formatter.write_str("keyframes require at least two frames"),
            Self::KeyframeTimesNotStrictlyIncreasing { index } => write!(
                formatter,
                "keyframe time at index {index} must be greater than its predecessor"
            ),
            Self::KeyframeMustStartAtZero => {
                formatter.write_str("keyframes must begin at time zero with value zero")
            }
            Self::KeyframeMustEndAtOne => {
                formatter.write_str("keyframes must terminate at value one")
            }
            Self::EmptySequence => formatter.write_str("animation sequences require a step"),
            Self::SequenceTerminalDestinationMustBeOne => {
                formatter.write_str("the final sequence destination must be exactly one")
            }
            Self::InfiniteSequenceStepMustBeLast { index } => write!(
                formatter,
                "infinite sequence step at index {index} must be the final step"
            ),
            Self::RepeatAlreadyConfigured => {
                formatter.write_str("animation repetition is already configured")
            }
            Self::CannotRepeatInfiniteAnimation => {
                formatter.write_str("an already-infinite animation cannot be repeated")
            }
            Self::ForeverRepeatOfImmediateAnimation => {
                formatter.write_str("an immediate animation cannot repeat forever")
            }
            Self::InfiniteAnimationNotAllowed => {
                formatter.write_str("this operation requires a finite animation")
            }
            Self::DurationOverflow => formatter.write_str("animation duration overflowed"),
        }
    }
}

impl std::error::Error for AnimationSpecError {}

/// One explicit destination inside an [`AnimationSpec::sequence`].
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationStep {
    pub(crate) to: f64,
    pub(crate) animation: AnimationSpec,
}

impl AnimationStep {
    /// Construct a step whose destination is normalized relative to the outer
    /// animation's start and target. Backtracking and overshoot are allowed.
    pub fn new(to: f64, animation: AnimationSpec) -> Result<Self, AnimationSpecError> {
        if !to.is_finite() {
            return Err(AnimationSpecError::NonFiniteParameter(
                "animation step destination",
            ));
        }
        Ok(Self { to, animation })
    }
}

/// Validated authored animation. Cloning shares the immutable authored tree.
#[derive(Clone)]
pub struct AnimationSpec(pub(crate) Arc<AnimationSpecData>);

/// Policy-resolved animation ready for the timeline compiler.
#[derive(Clone)]
pub struct ResolvedAnimationSpec(pub(crate) Arc<AnimationSpecData>);

impl PartialEq for AnimationSpec {
    fn eq(&self, other: &Self) -> bool {
        animation_arcs_equal(&self.0, &other.0)
    }
}

impl PartialEq for ResolvedAnimationSpec {
    fn eq(&self, other: &Self) -> bool {
        animation_arcs_equal(&self.0, &other.0)
    }
}

impl fmt::Debug for AnimationSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        format_animation_graph("AnimationSpec", &self.0, formatter)
    }
}

impl fmt::Debug for ResolvedAnimationSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        format_animation_graph("ResolvedAnimationSpec", &self.0, formatter)
    }
}

impl Drop for AnimationSpec {
    fn drop(&mut self) {
        let root = std::mem::replace(&mut self.0, animation_drop_sentinel());
        drop_animation_tree(root);
    }
}

impl Drop for ResolvedAnimationSpec {
    fn drop(&mut self) {
        let root = std::mem::replace(&mut self.0, animation_drop_sentinel());
        drop_animation_tree(root);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AnimationSpecData {
    pub(crate) animation: AnimationNode,
    pub(crate) iteration_duration: AnimationDuration,
    pub(crate) total_duration: AnimationDuration,
    pub(crate) delay: Duration,
    pub(crate) repetition: AnimationRepetition,
    pub(crate) essential: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AnimationNode {
    Tween { duration: Duration, curve: Curve },
    Spring(Spring),
    Decay { friction: f64 },
    Keyframes(Keyframes),
    Sequence(Box<[AnimationStep]>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnimationDuration {
    Finite(Duration),
    Infinite,
}

impl AnimationDuration {
    fn checked_add(self, other: Self) -> Result<Self, AnimationSpecError> {
        match (self, other) {
            (Self::Infinite, _) | (_, Self::Infinite) => Ok(Self::Infinite),
            (Self::Finite(left), Self::Finite(right)) => left
                .checked_add(right)
                .map(Self::Finite)
                .ok_or(AnimationSpecError::DurationOverflow),
        }
    }

    fn checked_mul(self, multiplier: u64) -> Result<Self, AnimationSpecError> {
        match self {
            Self::Infinite => Ok(Self::Infinite),
            Self::Finite(duration) => checked_duration_mul(duration, multiplier).map(Self::Finite),
        }
    }

    pub(crate) const fn is_infinite(self) -> bool {
        matches!(self, Self::Infinite)
    }

    fn is_immediate(self) -> bool {
        matches!(self, Self::Finite(duration) if duration.is_zero())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnimationRepetition {
    Once,
    Finite {
        additional_iterations: u32,
        autoreverses: bool,
    },
    Forever {
        autoreverses: bool,
    },
}

fn animation_drop_sentinel() -> Arc<AnimationSpecData> {
    static SENTINEL: OnceLock<Arc<AnimationSpecData>> = OnceLock::new();
    Arc::clone(SENTINEL.get_or_init(|| {
        Arc::new(AnimationSpecData {
            animation: animation_drop_placeholder(),
            iteration_duration: AnimationDuration::Finite(Duration::ZERO),
            total_duration: AnimationDuration::Finite(Duration::ZERO),
            delay: Duration::ZERO,
            repetition: AnimationRepetition::Once,
            essential: false,
        })
    }))
}

fn animation_drop_placeholder() -> AnimationNode {
    AnimationNode::Tween {
        duration: Duration::ZERO,
        curve: Curve::Linear,
    }
}

fn drop_animation_tree(root: Arc<AnimationSpecData>) {
    let mut next = Some(root);
    let mut pending = Vec::new();
    loop {
        let arc = if let Some(arc) = next.take() {
            arc
        } else if let Some(arc) = pending.pop() {
            arc
        } else {
            break;
        };
        let Ok(mut data) = Arc::try_unwrap(arc) else {
            continue;
        };
        let node = std::mem::replace(&mut data.animation, animation_drop_placeholder());
        if let AnimationNode::Sequence(mut steps) = node {
            for step in &mut steps {
                let child = std::mem::replace(&mut step.animation.0, animation_drop_sentinel());
                if next.is_none() {
                    next = Some(child);
                } else {
                    pending.push(child);
                }
            }
        }
    }
}

fn animation_arcs_equal(left: &Arc<AnimationSpecData>, right: &Arc<AnimationSpecData>) -> bool {
    animation_arcs_equal_with_work(left, right, &mut AnimationEqualityWork::default())
}

#[derive(Default)]
struct AnimationEqualityWork {
    #[cfg(test)]
    node_visits: usize,
    #[cfg(test)]
    edge_visits: usize,
}

impl AnimationEqualityWork {
    #[inline]
    fn record_nodes(&mut self, count: usize) {
        #[cfg(test)]
        {
            self.node_visits += count;
        }
        #[cfg(not(test))]
        let _ = count;
    }

    #[inline]
    fn record_edges(&mut self, count: usize) {
        #[cfg(test)]
        {
            self.edge_visits += count;
        }
        #[cfg(not(test))]
        let _ = count;
    }
}

fn animation_arcs_equal_with_work(
    left: &Arc<AnimationSpecData>,
    right: &Arc<AnimationSpecData>,
    work: &mut AnimationEqualityWork,
) -> bool {
    if Arc::ptr_eq(left, right) {
        return true;
    }
    let mut canonicalizer = AnimationCanonicalizer::default();
    let left_id = canonicalizer.canonicalize(left.as_ref(), work);
    let right_id = canonicalizer.canonicalize(right.as_ref(), work);
    left_id == right_id
}

type AnimationCanonicalId = usize;

#[derive(Default)]
struct AnimationCanonicalizer<'a> {
    pointer_ids: HashMap<*const AnimationSpecData, AnimationCanonicalId>,
    buckets: HashMap<u64, Vec<AnimationCanonicalId>>,
    entries: Vec<AnimationCanonicalEntry<'a>>,
    hash_builder: RandomState,
}

struct AnimationCanonicalEntry<'a> {
    data: &'a AnimationSpecData,
    child_ids: Box<[AnimationCanonicalId]>,
}

enum AnimationCanonicalVisit<'a> {
    Enter(&'a AnimationSpecData),
    Exit(&'a AnimationSpecData),
}

impl<'a> AnimationCanonicalizer<'a> {
    fn canonicalize(
        &mut self,
        root: &'a AnimationSpecData,
        work: &mut AnimationEqualityWork,
    ) -> AnimationCanonicalId {
        if let Some(id) = self.pointer_ids.get(&std::ptr::from_ref(root)) {
            return *id;
        }

        let mut pending = vec![AnimationCanonicalVisit::Enter(root)];
        while let Some(visit) = pending.pop() {
            match visit {
                AnimationCanonicalVisit::Enter(data) => {
                    if self.pointer_ids.contains_key(&std::ptr::from_ref(data)) {
                        continue;
                    }
                    pending.push(AnimationCanonicalVisit::Exit(data));
                    if let AnimationNode::Sequence(steps) = &data.animation {
                        for step in steps.iter().rev() {
                            let child = step.animation.0.as_ref();
                            if !self.pointer_ids.contains_key(&std::ptr::from_ref(child)) {
                                pending.push(AnimationCanonicalVisit::Enter(child));
                            }
                        }
                    }
                }
                AnimationCanonicalVisit::Exit(data) => {
                    let pointer = std::ptr::from_ref(data);
                    if self.pointer_ids.contains_key(&pointer) {
                        continue;
                    }
                    let child_ids = match &data.animation {
                        AnimationNode::Sequence(steps) => steps
                            .iter()
                            .map(|step| {
                                self.pointer_ids[&std::ptr::from_ref(step.animation.0.as_ref())]
                            })
                            .collect::<Vec<_>>()
                            .into_boxed_slice(),
                        _ => Box::default(),
                    };
                    work.record_nodes(1);
                    work.record_edges(child_ids.len());
                    let id = self.intern(data, child_ids);
                    self.pointer_ids.insert(pointer, id);
                }
            }
        }

        self.pointer_ids[&std::ptr::from_ref(root)]
    }

    fn intern(
        &mut self,
        data: &'a AnimationSpecData,
        child_ids: Box<[AnimationCanonicalId]>,
    ) -> AnimationCanonicalId {
        let mut hasher = self.hash_builder.build_hasher();
        hash_animation_data(data, &child_ids, &mut hasher);
        let digest = hasher.finish();
        self.intern_with_digest(data, child_ids, digest)
    }

    fn intern_with_digest(
        &mut self,
        data: &'a AnimationSpecData,
        child_ids: Box<[AnimationCanonicalId]>,
        digest: u64,
    ) -> AnimationCanonicalId {
        if let Some(candidates) = self.buckets.get(&digest) {
            for candidate in candidates {
                let entry = &self.entries[*candidate];
                if animation_data_matches_entry(data, &child_ids, entry) {
                    return *candidate;
                }
            }
        }

        let id = self.entries.len();
        self.entries
            .push(AnimationCanonicalEntry { data, child_ids });
        self.buckets.entry(digest).or_default().push(id);
        id
    }
}

fn animation_data_matches_entry(
    data: &AnimationSpecData,
    child_ids: &[AnimationCanonicalId],
    entry: &AnimationCanonicalEntry<'_>,
) -> bool {
    let other = entry.data;
    if data.iteration_duration != other.iteration_duration
        || data.total_duration != other.total_duration
        || data.delay != other.delay
        || data.repetition != other.repetition
        || data.essential != other.essential
    {
        return false;
    }

    match (&data.animation, &other.animation) {
        (
            AnimationNode::Tween { duration, curve },
            AnimationNode::Tween {
                duration: other_duration,
                curve: other_curve,
            },
        ) => duration == other_duration && curve == other_curve,
        (AnimationNode::Spring(spring), AnimationNode::Spring(other_spring)) => {
            spring == other_spring
        }
        (
            AnimationNode::Decay { friction },
            AnimationNode::Decay {
                friction: other_friction,
            },
        ) => friction == other_friction,
        (AnimationNode::Keyframes(keyframes), AnimationNode::Keyframes(other_keyframes)) => {
            keyframes == other_keyframes
        }
        (AnimationNode::Sequence(steps), AnimationNode::Sequence(other_steps)) => {
            child_ids == entry.child_ids.as_ref()
                && steps.len() == other_steps.len()
                && steps
                    .iter()
                    .zip(other_steps)
                    .all(|(step, other_step)| step.to == other_step.to)
        }
        _ => false,
    }
}

fn hash_animation_data<H: Hasher>(
    data: &AnimationSpecData,
    child_ids: &[AnimationCanonicalId],
    state: &mut H,
) {
    hash_animation_duration(data.iteration_duration, state);
    hash_animation_duration(data.total_duration, state);
    data.delay.hash(state);
    hash_animation_repetition(data.repetition, state);
    data.essential.hash(state);

    match &data.animation {
        AnimationNode::Tween { duration, curve } => {
            0_u8.hash(state);
            duration.hash(state);
            curve.hash_structural(state);
        }
        AnimationNode::Spring(spring) => {
            1_u8.hash(state);
            spring.hash_structural(state);
        }
        AnimationNode::Decay { friction } => {
            2_u8.hash(state);
            hash_f64(*friction, state);
        }
        AnimationNode::Keyframes(keyframes) => {
            3_u8.hash(state);
            keyframes.hash_structural(state);
        }
        AnimationNode::Sequence(steps) => {
            4_u8.hash(state);
            steps.len().hash(state);
            for (step, child_id) in steps.iter().zip(child_ids) {
                hash_f64(step.to, state);
                child_id.hash(state);
            }
        }
    }
}

fn hash_animation_duration<H: Hasher>(duration: AnimationDuration, state: &mut H) {
    match duration {
        AnimationDuration::Finite(duration) => {
            0_u8.hash(state);
            duration.hash(state);
        }
        AnimationDuration::Infinite => 1_u8.hash(state),
    }
}

fn hash_animation_repetition<H: Hasher>(repetition: AnimationRepetition, state: &mut H) {
    match repetition {
        AnimationRepetition::Once => 0_u8.hash(state),
        AnimationRepetition::Finite {
            additional_iterations,
            autoreverses,
        } => {
            1_u8.hash(state);
            additional_iterations.hash(state);
            autoreverses.hash(state);
        }
        AnimationRepetition::Forever { autoreverses } => {
            2_u8.hash(state);
            autoreverses.hash(state);
        }
    }
}

fn hash_f64<H: Hasher>(value: f64, state: &mut H) {
    if value == 0.0 {
        0_u64.hash(state);
    } else {
        value.to_bits().hash(state);
    }
}

fn format_animation_graph(
    name: &str,
    root: &Arc<AnimationSpecData>,
    formatter: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    let mut node_count = 0_usize;
    let mut edge_count = 0_usize;
    let mut shared_reference_count = 0_usize;
    let mut next = Some(root.as_ref());
    let mut pending = Vec::new();
    let mut visited = HashSet::new();
    loop {
        let data = if let Some(data) = next.take() {
            data
        } else if let Some(data) = pending.pop() {
            data
        } else {
            break;
        };
        if !visited.insert(std::ptr::from_ref(data)) {
            shared_reference_count += 1;
            continue;
        }
        node_count += 1;
        if let AnimationNode::Sequence(steps) = &data.animation {
            edge_count += steps.len();
            for step in steps {
                let child = step.animation.0.as_ref();
                if next.is_none() {
                    next = Some(child);
                } else {
                    pending.push(child);
                }
            }
        }
    }

    formatter
        .debug_struct(name)
        .field("node_count", &node_count)
        .field("edge_count", &edge_count)
        .field("shared_reference_count", &shared_reference_count)
        .field("root_kind", &AnimationNodeName(&root.animation))
        .field("iteration_duration", &root.iteration_duration)
        .field("total_duration", &root.total_duration)
        .field("delay", &root.delay)
        .field("repetition", &root.repetition)
        .field("essential", &root.essential)
        .finish()
}

struct AnimationNodeName<'a>(&'a AnimationNode);

impl fmt::Debug for AnimationNodeName<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self.0 {
            AnimationNode::Tween { .. } => "Tween",
            AnimationNode::Spring(_) => "Spring",
            AnimationNode::Decay { .. } => "Decay",
            AnimationNode::Keyframes(_) => "Keyframes",
            AnimationNode::Sequence(_) => "Sequence",
        })
    }
}

impl AnimationSpecData {
    fn repeated_duration(
        &self,
        repetition: AnimationRepetition,
    ) -> Result<AnimationDuration, AnimationSpecError> {
        match repetition {
            AnimationRepetition::Once => Ok(self.iteration_duration),
            AnimationRepetition::Finite {
                additional_iterations,
                ..
            } => self
                .iteration_duration
                .checked_mul(u64::from(additional_iterations) + 1),
            AnimationRepetition::Forever { .. } => Ok(AnimationDuration::Infinite),
        }
    }

    fn total_with(
        &self,
        delay: Duration,
        repetition: AnimationRepetition,
    ) -> Result<AnimationDuration, AnimationSpecError> {
        self.repeated_duration(repetition)?
            .checked_add(AnimationDuration::Finite(delay))
    }

    fn reduced_motion_duration(&self) -> Duration {
        match self.iteration_duration {
            AnimationDuration::Finite(duration) => duration.min(REDUCED_MOTION_MAX_DURATION),
            AnimationDuration::Infinite => REDUCED_MOTION_MAX_DURATION,
        }
    }

    fn validate_delay(&self, delay: Duration) -> Result<AnimationDuration, AnimationSpecError> {
        let total = self.total_with(delay, self.repetition)?;
        delay
            .checked_add(self.reduced_motion_duration())
            .ok_or(AnimationSpecError::DurationOverflow)?;
        Ok(total)
    }
}

impl AnimationSpec {
    fn from_node(animation: AnimationNode, duration: AnimationDuration) -> Self {
        Self(Arc::new(AnimationSpecData {
            animation,
            iteration_duration: duration,
            total_duration: duration,
            delay: Duration::ZERO,
            repetition: AnimationRepetition::Once,
            essential: false,
        }))
    }

    /// Create a tween animation with an explicit duration and validated curve.
    pub fn tween(duration: Duration, curve: Curve) -> Self {
        Self::from_node(
            AnimationNode::Tween { duration, curve },
            AnimationDuration::Finite(duration),
        )
    }

    /// Create a linear tween animation.
    pub fn linear(duration: Duration) -> Self {
        Self::tween(duration, Curve::Linear)
    }

    /// Create an ease-in tween animation.
    pub fn ease_in(duration: Duration) -> Self {
        Self::tween(duration, Curve::EaseIn)
    }

    /// Create an ease-out tween animation.
    pub fn ease_out(duration: Duration) -> Self {
        Self::tween(duration, Curve::EaseOut)
    }

    /// Create an ease-in-out tween animation.
    pub fn ease_in_out(duration: Duration) -> Self {
        Self::tween(duration, Curve::EaseInOut)
    }

    /// Short ease-out animation for responsive feedback.
    pub fn snappy() -> Self {
        Self::ease_out(Duration::from_millis(140))
    }

    /// Default smooth UI animation.
    pub fn smooth() -> Self {
        Self::ease_in_out(Duration::from_millis(220))
    }

    /// Create a physical spring animation.
    pub fn spring(spring: Spring) -> Self {
        let duration = spring.unit_settling_duration();
        Self::from_node(
            AnimationNode::Spring(spring),
            duration.map_or(AnimationDuration::Infinite, AnimationDuration::Finite),
        )
    }

    /// Create a normalized exponential decay animation.
    pub fn decay(friction: f64) -> Result<Self, AnimationSpecError> {
        let solver = DecaySolver::new(friction)?;
        let duration = solver.settling_duration(1.0, DECAY_SETTLE_VELOCITY)?;
        Ok(Self::from_node(
            AnimationNode::Decay { friction },
            AnimationDuration::Finite(duration),
        ))
    }

    /// Create a validated keyframe animation.
    pub fn keyframes(track: Keyframes) -> Self {
        let duration = track.total_duration();
        Self::from_node(
            AnimationNode::Keyframes(track),
            AnimationDuration::Finite(duration),
        )
    }

    /// Create a serial animation with explicit normalized destinations.
    pub fn sequence(
        steps: impl IntoIterator<Item = AnimationStep>,
    ) -> Result<Self, AnimationSpecError> {
        let steps: Box<[AnimationStep]> = steps.into_iter().collect();
        if steps.is_empty() {
            return Err(AnimationSpecError::EmptySequence);
        }
        if steps.last().expect("non-empty").to != 1.0 {
            return Err(AnimationSpecError::SequenceTerminalDestinationMustBeOne);
        }

        let mut duration = AnimationDuration::Finite(Duration::ZERO);
        for (index, step) in steps.iter().enumerate() {
            if step.animation.0.total_duration.is_infinite() && index + 1 != steps.len() {
                return Err(AnimationSpecError::InfiniteSequenceStepMustBeLast { index });
            }
            duration = duration.checked_add(step.animation.0.total_duration)?;
        }

        Ok(Self::from_node(AnimationNode::Sequence(steps), duration))
    }

    /// Apply one delay outside the complete animation, including repetition.
    pub fn delay(mut self, delay: Duration) -> Result<Self, AnimationSpecError> {
        let total = self.0.validate_delay(delay)?;
        let data = Arc::make_mut(&mut self.0);
        data.delay = delay;
        data.total_duration = total;
        Ok(self)
    }

    /// Add a finite number of iterations without expanding the authored tree.
    pub fn repeat(
        mut self,
        additional_iterations: u32,
        autoreverses: bool,
    ) -> Result<Self, AnimationSpecError> {
        if self.0.repetition != AnimationRepetition::Once {
            return Err(AnimationSpecError::RepeatAlreadyConfigured);
        }
        if self.0.iteration_duration.is_infinite() {
            return Err(AnimationSpecError::CannotRepeatInfiniteAnimation);
        }
        let repetition = AnimationRepetition::Finite {
            additional_iterations,
            autoreverses,
        };
        let total = self.0.total_with(self.0.delay, repetition)?;
        let data = Arc::make_mut(&mut self.0);
        data.repetition = repetition;
        data.total_duration = total;
        Ok(self)
    }

    /// Repeat indefinitely without expanding the authored tree.
    pub fn repeat_forever(mut self, autoreverses: bool) -> Result<Self, AnimationSpecError> {
        if self.0.repetition != AnimationRepetition::Once {
            return Err(AnimationSpecError::RepeatAlreadyConfigured);
        }
        if self.0.iteration_duration.is_infinite() {
            return Err(AnimationSpecError::CannotRepeatInfiniteAnimation);
        }
        if self.0.iteration_duration.is_immediate() {
            return Err(AnimationSpecError::ForeverRepeatOfImmediateAnimation);
        }
        let repetition = AnimationRepetition::Forever { autoreverses };
        let data = Arc::make_mut(&mut self.0);
        data.repetition = repetition;
        data.total_duration = AnimationDuration::Infinite;
        Ok(self)
    }

    /// Mark the animation as essential so accessibility policy preserves it.
    #[must_use]
    pub fn essential(mut self) -> Self {
        Arc::make_mut(&mut self.0).essential = true;
        self
    }

    /// Whether this authored animation has no natural terminal time.
    #[must_use]
    pub fn is_infinite(&self) -> bool {
        self.0.total_duration.is_infinite()
    }

    /// Resolve policy without manufacturing a fake zero-duration tween.
    pub fn resolve(
        &self,
        policy: AnimationPolicy,
        channel: AnimationChannel,
    ) -> Option<ResolvedAnimationSpec> {
        if self.0.essential || policy == AnimationPolicy::Normal {
            return Some(ResolvedAnimationSpec(Arc::clone(&self.0)));
        }
        if policy == AnimationPolicy::Disabled {
            return None;
        }
        match channel {
            AnimationChannel::Motion | AnimationChannel::Layout => None,
            AnimationChannel::Opacity | AnimationChannel::Color => {
                let courtesy = Self::linear(self.0.reduced_motion_duration())
                    .delay(self.0.delay)
                    .expect("validated authored delay must fit its courtesy animation");
                Some(ResolvedAnimationSpec(Arc::clone(&courtesy.0)))
            }
        }
    }

    /// Resolve for an operation that must settle naturally.
    ///
    /// # Errors
    ///
    /// Returns [`AnimationSpecError::InfiniteAnimationNotAllowed`] when this
    /// specification has no natural terminal time.
    pub fn resolve_finite(
        &self,
        policy: AnimationPolicy,
        channel: AnimationChannel,
    ) -> Result<Option<ResolvedAnimationSpec>, AnimationSpecError> {
        if self.0.total_duration.is_infinite() {
            return Err(AnimationSpecError::InfiniteAnimationNotAllowed);
        }
        Ok(self.resolve(policy, channel))
    }
}

impl ResolvedAnimationSpec {
    /// Whether this policy-resolved animation has no natural terminal time.
    #[must_use]
    pub fn is_infinite(&self) -> bool {
        self.0.total_duration.is_infinite()
    }
}

impl Default for AnimationSpec {
    fn default() -> Self {
        Self::ease_in_out(Duration::from_millis(180))
    }
}

fn checked_duration_mul(
    duration: Duration,
    multiplier: u64,
) -> Result<Duration, AnimationSpecError> {
    let nanoseconds = duration
        .as_nanos()
        .checked_mul(u128::from(multiplier))
        .ok_or(AnimationSpecError::DurationOverflow)?;
    let seconds = nanoseconds / 1_000_000_000;
    if seconds > u128::from(u64::MAX) {
        return Err(AnimationSpecError::DurationOverflow);
    }
    let subsec_nanos = u32::try_from(nanoseconds % 1_000_000_000)
        .map_err(|_| AnimationSpecError::DurationOverflow)?;
    let seconds = u64::try_from(seconds).map_err(|_| AnimationSpecError::DurationOverflow)?;
    Ok(Duration::new(seconds, subsec_nanos))
}

pub(crate) fn duration_from_secs_ceil(seconds: f64) -> Result<Duration, AnimationSpecError> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(AnimationSpecError::DurationOverflow);
    }
    if seconds == 0.0 {
        return Ok(Duration::ZERO);
    }

    const FRACTION_MASK: u64 = (1_u64 << 52) - 1;
    const NANOS_PER_SECOND: u128 = 1_000_000_000;

    let bits = seconds.to_bits();
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & FRACTION_MASK;
    let (significand, binary_exponent) = if exponent_bits == 0 {
        (fraction, -1074)
    } else {
        ((1_u64 << 52) | fraction, exponent_bits - 1023 - 52)
    };
    let numerator = u128::from(significand)
        .checked_mul(NANOS_PER_SECOND)
        .ok_or(AnimationSpecError::DurationOverflow)?;
    let total_nanos = if binary_exponent >= 0 {
        let shift =
            u32::try_from(binary_exponent).map_err(|_| AnimationSpecError::DurationOverflow)?;
        if shift >= u128::BITS {
            return Err(AnimationSpecError::DurationOverflow);
        }
        numerator
            .checked_mul(1_u128 << shift)
            .ok_or(AnimationSpecError::DurationOverflow)?
    } else {
        let shift = binary_exponent.unsigned_abs();
        if shift >= u128::BITS {
            1
        } else {
            let denominator = 1_u128 << shift;
            let quotient = numerator / denominator;
            quotient + u128::from(numerator % denominator != 0)
        }
    };

    let whole_seconds = total_nanos / NANOS_PER_SECOND;
    let whole_seconds =
        u64::try_from(whole_seconds).map_err(|_| AnimationSpecError::DurationOverflow)?;
    let subsec_nanos = u32::try_from(total_nanos % NANOS_PER_SECOND)
        .map_err(|_| AnimationSpecError::DurationOverflow)?;
    Ok(Duration::new(whole_seconds, subsec_nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_rejects_empty_steps() {
        assert!(AnimationSpec::sequence(Vec::<AnimationStep>::new()).is_err());
    }

    #[test]
    fn sequence_rejects_non_finite_destination() {
        assert!(
            AnimationStep::new(f64::NAN, AnimationSpec::linear(Duration::from_millis(10))).is_err()
        );
    }

    #[test]
    fn sequence_requires_unit_terminal_destination() {
        let step =
            AnimationStep::new(0.75, AnimationSpec::linear(Duration::from_millis(10))).unwrap();
        assert!(AnimationSpec::sequence([step]).is_err());
    }

    #[test]
    fn sequence_rejects_unreachable_step_after_infinite_step() {
        let forever = AnimationSpec::linear(Duration::from_millis(10))
            .repeat_forever(false)
            .unwrap();
        let first = AnimationStep::new(0.5, forever).unwrap();
        let second =
            AnimationStep::new(1.0, AnimationSpec::linear(Duration::from_millis(10))).unwrap();
        assert!(AnimationSpec::sequence([first, second]).is_err());
    }

    #[test]
    fn forever_repeat_rejects_immediate_animation() {
        assert!(
            AnimationSpec::linear(Duration::ZERO)
                .repeat_forever(false)
                .is_err()
        );
    }

    #[test]
    fn finite_composition_rejects_duration_overflow() {
        assert!(
            AnimationSpec::linear(Duration::from_nanos(1))
                .delay(Duration::MAX)
                .is_err()
        );
        assert!(
            AnimationSpec::linear(Duration::MAX)
                .repeat(1, false)
                .is_err()
        );
    }

    #[test]
    fn duration_ceiling_is_exact_at_sub_nanosecond_and_extreme_boundaries() {
        assert_eq!(
            duration_from_secs_ceil(f64::from_bits(1)).unwrap(),
            Duration::from_nanos(1)
        );
        assert_eq!(
            duration_from_secs_ceil(0.1).unwrap(),
            Duration::from_nanos(100_000_001)
        );

        let two_to_sixty_four = 2.0_f64.powi(64);
        let largest_supported = f64::from_bits(two_to_sixty_four.to_bits() - 1);
        let duration = duration_from_secs_ceil(largest_supported).unwrap();
        assert_eq!(duration.as_secs(), largest_supported as u64);
        assert_eq!(duration.subsec_nanos(), 0);
        assert!(duration_from_secs_ceil(two_to_sixty_four).is_err());
    }

    #[test]
    fn repeat_u32_max_is_constant_size_and_checked_arithmetically() {
        let repeated = AnimationSpec::linear(Duration::from_nanos(1))
            .repeat(u32::MAX, true)
            .unwrap();
        assert_eq!(
            repeated.0.total_duration,
            AnimationDuration::Finite(Duration::from_nanos(u64::from(u32::MAX) + 1))
        );
    }

    #[test]
    fn resolve_returns_opaque_specs_and_never_fake_tweens_for_snap_policy() {
        let animation = AnimationSpec::ease_out(Duration::from_millis(180))
            .delay(Duration::from_millis(20))
            .unwrap();
        assert!(
            animation
                .resolve(AnimationPolicy::Disabled, AnimationChannel::Opacity)
                .is_none()
        );
        let resolved = animation
            .resolve(AnimationPolicy::ReducedMotion, AnimationChannel::Opacity)
            .unwrap();
        assert_eq!(resolved.0.delay, Duration::from_millis(20));
        assert_eq!(
            resolved.0.total_duration,
            AnimationDuration::Finite(Duration::from_millis(120))
        );
    }

    #[test]
    fn finite_resolution_rejects_repeat_forever() {
        let forever = AnimationSpec::linear(Duration::from_millis(10))
            .repeat_forever(false)
            .unwrap();
        assert_eq!(
            forever.resolve_finite(AnimationPolicy::Normal, AnimationChannel::Motion),
            Err(AnimationSpecError::InfiniteAnimationNotAllowed),
        );
    }

    #[test]
    fn essential_bypasses_reduced_motion() {
        let spring = Spring::from_response_damping_ratio(0.5, 0.7).unwrap();
        let animation = AnimationSpec::spring(spring).essential();
        let resolved = animation
            .resolve(AnimationPolicy::ReducedMotion, AnimationChannel::Motion)
            .unwrap();
        assert_eq!(resolved.0, animation.0);
    }

    #[test]
    fn deeply_nested_sequences_drop_without_recursing() {
        const PROBE_ENV: &str = "KUI_DEEP_ANIMATION_SPEC_STACK_PROBE";
        if std::env::var_os(PROBE_ENV).is_some() {
            let mut animation = AnimationSpec::linear(Duration::ZERO);
            for _ in 0..100_000 {
                let step = AnimationStep::new(1.0, animation).unwrap();
                animation = AnimationSpec::sequence([step]).unwrap();
            }
            drop(animation);

            let mut animation = AnimationSpec::linear(Duration::ZERO);
            for _ in 0..100_000 {
                let step = AnimationStep::new(1.0, animation).unwrap();
                animation = AnimationSpec::sequence([step]).unwrap();
            }
            let resolved = animation
                .resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
                .unwrap();
            drop(animation);
            drop(resolved);
            return;
        }

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::definition::tests::deeply_nested_sequences_drop_without_recursing",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .status()
            .unwrap();
        assert!(status.success(), "deep sequence probe failed: {status}");
    }

    #[test]
    fn deeply_nested_spec_traits_and_node_graph_are_stack_safe() {
        const PROBE_ENV: &str = "KUI_DEEP_ANIMATION_SPEC_TRAITS_PROBE";
        if std::env::var_os(PROBE_ENV).is_some() {
            fn nested_spec() -> AnimationSpec {
                let mut animation = AnimationSpec::linear(Duration::ZERO);
                for _ in 0..100_000 {
                    let step = AnimationStep::new(1.0, animation).unwrap();
                    animation = AnimationSpec::sequence([step]).unwrap();
                }
                animation
            }

            let left = nested_spec();
            let right = nested_spec();
            let cloned = left.clone();
            assert_eq!(left, cloned);
            assert_eq!(left, right);
            assert!(!format!("{left:?}").is_empty());

            let cloned_node = left.0.animation.clone();
            assert_eq!(left.0.animation, cloned_node);
            assert!(!format!("{:?}", left.0.animation).is_empty());

            let left_resolved = left
                .resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
                .unwrap();
            let right_resolved = right
                .resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
                .unwrap();
            assert_eq!(left_resolved, right_resolved);
            assert!(!format!("{left_resolved:?}").is_empty());
            drop(left);
            drop(right);
            drop(cloned);
            drop(cloned_node);
            drop(left_resolved);
            drop(right_resolved);
            return;
        }

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::definition::tests::deeply_nested_spec_traits_and_node_graph_are_stack_safe",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .status()
            .unwrap();
        assert!(status.success(), "deep spec traits probe failed: {status}");
    }

    #[test]
    fn compact_shared_sequence_dags_have_bounded_traits_and_alias_safe_drop() {
        const PROBE_ENV: &str = "KUI_SHARED_ANIMATION_DAG_PROBE";
        if std::env::var_os(PROBE_ENV).is_some() {
            fn shared_dag(leaf_curve: Curve) -> AnimationSpec {
                let mut animation = AnimationSpec::tween(Duration::ZERO, leaf_curve);
                for _ in 0..48 {
                    let first = AnimationStep::new(0.5, animation.clone()).unwrap();
                    let second = AnimationStep::new(1.0, animation).unwrap();
                    animation = AnimationSpec::sequence([first, second]).unwrap();
                }
                animation
            }

            let left = shared_dag(Curve::Linear);
            let right = shared_dag(Curve::Linear);
            let different = shared_dag(Curve::EaseIn);
            assert_eq!(left, right);
            assert_ne!(left, different);
            let debug = format!("{left:?}");
            assert!(debug.contains("node_count: 49"), "{debug}");
            assert!(debug.contains("edge_count: 96"), "{debug}");
            assert!(debug.contains("shared_reference_count: 48"), "{debug}");

            let cloned_spec = left.clone();
            assert!(Arc::ptr_eq(&left.0, &cloned_spec.0));

            let cloned_node = left.0.animation.clone();
            let AnimationNode::Sequence(steps) = &cloned_node else {
                panic!("expected sequence root");
            };
            assert!(Arc::ptr_eq(&steps[0].animation.0, &steps[1].animation.0));
            drop(left);
            drop(right);
            drop(different);
            drop(cloned_spec);
            drop(cloned_node);
            return;
        }

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::definition::tests::compact_shared_sequence_dags_have_bounded_traits_and_alias_safe_drop",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "shared DAG probe failed: {status}");
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("shared DAG probe did not terminate");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn structural_equality_is_linear_for_differently_shared_dags() {
        const PROBE_ENV: &str = "KUI_DIFFERENTLY_SHARED_ANIMATION_DAG_PROBE";
        const WIDTH: usize = 64;
        const DEPTH: usize = 192;

        if std::env::var_os(PROBE_ENV).is_some() {
            fn layered_dag(left_topology: bool, mutated_leaf: Option<usize>) -> AnimationSpec {
                let mut layer = (0..WIDTH)
                    .map(|index| {
                        let curve = if mutated_leaf == Some(index) {
                            Curve::EaseIn
                        } else {
                            Curve::Linear
                        };
                        AnimationSpec::tween(Duration::ZERO, curve)
                    })
                    .collect::<Vec<_>>();

                for _ in 0..DEPTH {
                    layer = (0..WIDTH)
                        .map(|index| {
                            let next = (index + 1) % WIDTH;
                            let child_indices = if left_topology {
                                [next, index, index]
                            } else {
                                [index, next, index]
                            };
                            AnimationSpec::sequence([
                                AnimationStep::new(0.25, layer[child_indices[0]].clone()).unwrap(),
                                AnimationStep::new(0.5, layer[child_indices[1]].clone()).unwrap(),
                                AnimationStep::new(1.0, layer[child_indices[2]].clone()).unwrap(),
                            ])
                            .unwrap()
                        })
                        .collect();
                }
                layer.swap_remove(0)
            }

            let left = layered_dag(true, None);
            let right = layered_dag(false, None);
            let mut work = AnimationEqualityWork::default();
            assert!(animation_arcs_equal_with_work(&left.0, &right.0, &mut work));

            let nodes_per_graph = WIDTH * (DEPTH + 1) - WIDTH * (WIDTH - 1) / 2;
            let edges_per_graph = 3 * (WIDTH * DEPTH - WIDTH * (WIDTH - 1) / 2);
            assert_eq!(work.node_visits, 2 * nodes_per_graph);
            assert_eq!(work.edge_visits, 2 * edges_per_graph);

            let different = layered_dag(false, Some(WIDTH / 2));
            assert!(!animation_arcs_equal(&left.0, &different.0));
            return;
        }

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::definition::tests::structural_equality_is_linear_for_differently_shared_dags",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "shared DAG probe failed: {status}");
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("differently shared DAG equality did not terminate");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn structural_interning_resolves_hash_collisions_with_full_equality() {
        let linear = AnimationSpec::linear(Duration::from_millis(10));
        let equal_linear = AnimationSpec::linear(Duration::from_millis(10));
        let ease_in = AnimationSpec::ease_in(Duration::from_millis(10));
        let mut canonicalizer = AnimationCanonicalizer::default();
        let forced_digest = 7;

        let linear_id =
            canonicalizer.intern_with_digest(linear.0.as_ref(), Box::default(), forced_digest);
        let ease_in_id =
            canonicalizer.intern_with_digest(ease_in.0.as_ref(), Box::default(), forced_digest);
        let equal_linear_id = canonicalizer.intern_with_digest(
            equal_linear.0.as_ref(),
            Box::default(),
            forced_digest,
        );

        assert_ne!(linear_id, ease_in_id);
        assert_eq!(linear_id, equal_linear_id);
    }
}
