//! Flat compiled animation timelines.
//!
//! [`CompiledTimeline`] is the single bridge from a policy-resolved,
//! validated animation specification to the [`Simulation`] contract. The
//! compiler lowers authored composition into an indexed arena. Sampling then
//! follows child indices iteratively and allocates nothing, regardless of
//! sequence depth or repeat count.

use std::time::Duration;

use super::{KeyframeSimulation, Simulation, SimulationSample, SpringSimulation, TweenSimulation};
use crate::animation::definition::{
    AnimationDuration, AnimationNode, AnimationRepetition, AnimationSpecData,
};
use crate::animation::{AnimationStatus, DecaySolver, ResolvedAnimationSpec};

type NodeId = usize;

/// A policy-resolved animation compiled into a flat simulation arena.
///
/// Compilation is iterative and proportional to authored node count. Repeat
/// counts are retained as arithmetic metadata, so `u32::MAX` repetition is no
/// larger than a single repeat. Sampling performs no allocation and never
/// recurses.
pub struct CompiledTimeline {
    nodes: Vec<CompiledNode>,
    root: NodeId,
    initial_status: AnimationStatus,
    terminal_status: Option<AnimationStatus>,
}

struct CompiledNode {
    kind: TimelineNode,
    duration: Option<Duration>,
    start: SimulationSample,
    terminal: Option<SimulationSample>,
}

enum TimelineNode {
    Tween(TweenSimulation),
    Spring(SpringSimulation),
    Decay(DecayTimeline),
    Keyframes {
        simulation: KeyframeSimulation,
        start: f64,
        target: f64,
    },
    Delay {
        child: NodeId,
        delay: Duration,
    },
    Repeat {
        child: NodeId,
        iteration_duration: Duration,
        additional_iterations: u32,
        autoreverses: bool,
        forever: bool,
    },
    Sequence {
        children: Box<[NodeId]>,
        /// Finite child end-times. An infinite final child has no end entry.
        cumulative_ends: Box<[Duration]>,
    },
}

#[derive(Clone, Copy)]
struct CompiledResult {
    node: NodeId,
    duration: Option<Duration>,
    start: SimulationSample,
    terminal: Option<SimulationSample>,
    initial_direction: AnimationStatus,
    terminal_direction: Option<AnimationStatus>,
}

struct CompileRequest<'a> {
    data: &'a AnimationSpecData,
    start: f64,
    target: f64,
    initial_velocity: f64,
}

struct SequenceWork<'a> {
    data: &'a AnimationSpecData,
    outer_start: f64,
    outer_target: f64,
    next_index: usize,
    next_start: f64,
    next_velocity: f64,
    children: Vec<NodeId>,
    cumulative_ends: Vec<Duration>,
    elapsed: Duration,
    first: Option<CompiledResult>,
    last: Option<CompiledResult>,
}

enum CompileWork<'a> {
    Compile(CompileRequest<'a>),
    ContinueSequence(usize),
}

impl CompiledTimeline {
    /// Compile a resolved specification across the controller's absolute
    /// `start → target` range, carrying its latest velocity into physical
    /// springs. A delay deliberately resets that inherited velocity to zero.
    ///
    /// # Panics
    ///
    /// Panics if controller-provided values are non-finite. Authored animation
    /// data is already validated by [`crate::animation::AnimationSpec`].
    #[must_use]
    #[allow(
        clippy::too_many_lines,
        reason = "the explicit-stack compiler keeps one auditable state machine and never recurses"
    )]
    pub fn compile(
        spec: &ResolvedAnimationSpec,
        start: f64,
        target: f64,
        initial_velocity: f64,
    ) -> Self {
        assert!(start.is_finite(), "compiled timeline start must be finite");
        assert!(
            target.is_finite(),
            "compiled timeline target must be finite"
        );
        assert!(
            initial_velocity.is_finite(),
            "compiled timeline initial velocity must be finite"
        );

        let mut nodes = Vec::new();
        let mut outputs = Vec::new();
        let mut sequences = Vec::new();
        let mut work = vec![CompileWork::Compile(CompileRequest {
            data: spec.0.as_ref(),
            start,
            target,
            initial_velocity,
        })];

        while let Some(item) = work.pop() {
            match item {
                CompileWork::Compile(request) => {
                    let inherited_velocity = if request.data.delay.is_zero() {
                        request.initial_velocity
                    } else {
                        0.0
                    };
                    match &request.data.animation {
                        AnimationNode::Sequence(_) => {
                            let sequence_id = sequences.len();
                            let step_count = sequence_step_count(request.data);
                            sequences.push(SequenceWork {
                                data: request.data,
                                outer_start: request.start,
                                outer_target: request.target,
                                next_index: 0,
                                next_start: request.start,
                                next_velocity: inherited_velocity,
                                children: Vec::with_capacity(step_count),
                                cumulative_ends: Vec::with_capacity(step_count),
                                elapsed: Duration::ZERO,
                                first: None,
                                last: None,
                            });
                            work.push(CompileWork::ContinueSequence(sequence_id));
                        }
                        _ => {
                            let leaf = compile_leaf(
                                &mut nodes,
                                request.data,
                                request.start,
                                request.target,
                                inherited_velocity,
                            );
                            outputs.push(apply_composition(&mut nodes, request.data, leaf));
                        }
                    }
                }
                CompileWork::ContinueSequence(sequence_id) => {
                    let sequence = &mut sequences[sequence_id];
                    if sequence.next_index > 0 {
                        let child = outputs
                            .pop()
                            .expect("compiled sequence child must produce one result");
                        if sequence.first.is_none() {
                            sequence.first = Some(child);
                        }
                        if let Some(terminal) = child.terminal {
                            sequence.next_start = terminal.value;
                            sequence.next_velocity = terminal.velocity;
                        } else {
                            debug_assert_eq!(
                                sequence.next_index,
                                sequence_step_count(sequence.data),
                                "only a final sequence child may be infinite"
                            );
                        }
                        sequence.children.push(child.node);
                        if let Some(duration) = child.duration {
                            sequence.elapsed = sequence
                                .elapsed
                                .checked_add(duration)
                                .expect("validated sequence duration cannot overflow");
                            sequence.cumulative_ends.push(sequence.elapsed);
                        }
                        sequence.last = Some(child);
                    }

                    let AnimationNode::Sequence(steps) = &sequence.data.animation else {
                        unreachable!("sequence work always references a sequence node")
                    };
                    if sequence.next_index < steps.len() {
                        let step = &steps[sequence.next_index];
                        let child_target =
                            interpolate(sequence.outer_start, sequence.outer_target, step.to);
                        let request = CompileRequest {
                            data: step.animation.0.as_ref(),
                            start: sequence.next_start,
                            target: child_target,
                            initial_velocity: sequence.next_velocity,
                        };
                        sequence.next_index += 1;
                        work.push(CompileWork::ContinueSequence(sequence_id));
                        work.push(CompileWork::Compile(request));
                    } else {
                        debug_assert_eq!(sequence_id + 1, sequences.len());
                        let sequence = sequences
                            .pop()
                            .expect("active sequence work must be stack ordered");
                        let first = sequence.first.expect("validated sequence is non-empty");
                        let last = sequence.last.expect("validated sequence is non-empty");
                        let duration = if last.duration.is_some() {
                            Some(sequence.elapsed)
                        } else {
                            None
                        };
                        let terminal = last.terminal;
                        let node = push_node(
                            &mut nodes,
                            TimelineNode::Sequence {
                                children: sequence.children.into_boxed_slice(),
                                cumulative_ends: sequence.cumulative_ends.into_boxed_slice(),
                            },
                            duration,
                            first.start,
                            terminal,
                        );
                        let base = CompiledResult {
                            node,
                            duration,
                            start: first.start,
                            terminal,
                            initial_direction: first.initial_direction,
                            terminal_direction: last.terminal_direction,
                        };
                        outputs.push(apply_composition(&mut nodes, sequence.data, base));
                    }
                }
            }
        }

        let root = outputs
            .pop()
            .expect("resolved animation must compile one root");
        debug_assert!(outputs.is_empty());
        let terminal_status = root.terminal_direction.map(terminal_status);
        Self {
            nodes,
            root: root.node,
            initial_status: root.initial_direction,
            terminal_status,
        }
    }

    /// Status emitted when the compiled run begins.
    #[inline]
    #[must_use]
    pub const fn initial_status(&self) -> AnimationStatus {
        self.initial_status
    }

    /// Terminal status for a finite run, or `None` for a continuous run.
    #[inline]
    #[must_use]
    pub const fn terminal_status(&self) -> Option<AnimationStatus> {
        self.terminal_status
    }

    /// Exact terminal value for a finite run, or `None` for a continuous run.
    #[inline]
    #[must_use]
    pub fn terminal_value(&self) -> Option<f64> {
        self.nodes[self.root].terminal.map(|sample| sample.value)
    }

    /// Total duration for a finite run, or `None` for a continuous run.
    #[inline]
    #[must_use]
    pub fn total_duration(&self) -> Option<Duration> {
        self.nodes[self.root].duration
    }
}

impl Simulation for CompiledTimeline {
    fn sample(&self, elapsed: Duration) -> SimulationSample {
        let root_finished = self.nodes[self.root]
            .duration
            .is_some_and(|duration| elapsed >= duration);
        let mut node_id = self.root;
        let mut local_elapsed = elapsed;
        let mut velocity_sign = 1.0;
        let mut time_reversed = false;

        loop {
            let node = &self.nodes[node_id];
            if node
                .duration
                .is_some_and(|duration| local_elapsed >= duration)
            {
                let mut terminal = node
                    .terminal
                    .expect("finite compiled nodes have terminal metadata");
                terminal.velocity *= velocity_sign;
                terminal.finished = root_finished;
                return terminal;
            }

            match &node.kind {
                TimelineNode::Tween(simulation) => {
                    return finish_sample(
                        simulation.sample(local_elapsed),
                        velocity_sign,
                        root_finished,
                    );
                }
                TimelineNode::Spring(simulation) => {
                    return finish_sample(
                        simulation.sample(local_elapsed),
                        velocity_sign,
                        root_finished,
                    );
                }
                TimelineNode::Decay(simulation) => {
                    return finish_sample(
                        simulation.sample(local_elapsed),
                        velocity_sign,
                        root_finished,
                    );
                }
                TimelineNode::Keyframes {
                    simulation,
                    start,
                    target,
                } => {
                    let sample =
                        simulation.sample_with_time_direction(local_elapsed, time_reversed);
                    return SimulationSample {
                        value: interpolate(*start, *target, sample.value),
                        velocity: scale_delta(*start, *target, sample.velocity) * velocity_sign,
                        finished: root_finished,
                    };
                }
                TimelineNode::Delay { child, delay } => {
                    if local_elapsed < *delay || (time_reversed && local_elapsed == *delay) {
                        return SimulationSample {
                            value: node.start.value,
                            velocity: 0.0,
                            finished: root_finished,
                        };
                    }
                    local_elapsed -= *delay;
                    node_id = *child;
                }
                TimelineNode::Repeat {
                    child,
                    iteration_duration,
                    additional_iterations,
                    autoreverses,
                    forever,
                } => {
                    debug_assert!(!iteration_duration.is_zero());
                    let iteration_nanos = iteration_duration.as_nanos();
                    let mut iteration = local_elapsed.as_nanos() / iteration_nanos;
                    debug_assert!(*forever || iteration <= u128::from(*additional_iterations));
                    let remainder = local_elapsed.as_nanos() % iteration_nanos;
                    // Decreasing playback time has entered the preceding
                    // iteration at an exact boundary, so sample its terminal.
                    if time_reversed && !local_elapsed.is_zero() && remainder == 0 {
                        iteration -= 1;
                        local_elapsed = *iteration_duration;
                    } else {
                        local_elapsed = duration_from_nanos(remainder);
                    }
                    if *autoreverses && iteration % 2 == 1 {
                        local_elapsed = *iteration_duration - local_elapsed;
                        velocity_sign = -velocity_sign;
                        time_reversed = !time_reversed;
                    }
                    node_id = *child;
                }
                TimelineNode::Sequence {
                    children,
                    cumulative_ends,
                } => {
                    let index = cumulative_ends.partition_point(|end| {
                        if time_reversed {
                            *end < local_elapsed
                        } else {
                            *end <= local_elapsed
                        }
                    });
                    debug_assert!(index < children.len());
                    if index > 0 {
                        local_elapsed -= cumulative_ends[index - 1];
                    }
                    node_id = children[index];
                }
            }
        }
    }

    #[inline]
    fn is_continuous(&self) -> bool {
        self.nodes[self.root].duration.is_none()
    }
}

#[derive(Clone, Copy)]
struct DecayTimeline {
    solver: DecaySolver,
    start: f64,
    target: f64,
    velocity: f64,
    duration: Duration,
}

impl DecayTimeline {
    fn sample(self, elapsed: Duration) -> SimulationSample {
        let finished = elapsed >= self.duration;
        let sample_time = if finished { self.duration } else { elapsed };
        let seconds = sample_time.as_secs_f64();
        SimulationSample {
            value: if finished {
                self.target
            } else {
                self.start + self.solver.position(seconds, self.velocity)
            },
            velocity: self.solver.velocity(seconds, self.velocity),
            finished,
        }
    }
}

fn compile_leaf(
    nodes: &mut Vec<CompiledNode>,
    data: &AnimationSpecData,
    start: f64,
    target: f64,
    initial_velocity: f64,
) -> CompiledResult {
    let direction = direction(start, target);
    let (kind, duration, start_sample, terminal) = match &data.animation {
        AnimationNode::Tween { duration, curve } => {
            let simulation = TweenSimulation::new(start, target, *duration, curve.clone());
            let start_sample = SimulationSample {
                value: start,
                velocity: simulation.sample(Duration::ZERO).velocity,
                finished: false,
            };
            let terminal = simulation.sample(*duration);
            (
                TimelineNode::Tween(simulation),
                Some(*duration),
                start_sample,
                Some(terminal),
            )
        }
        AnimationNode::Spring(spring) => {
            let simulation = SpringSimulation::new(*spring, start, target, initial_velocity);
            let duration = simulation.settling_duration();
            let start_sample = SimulationSample {
                value: start,
                velocity: initial_velocity,
                finished: false,
            };
            let terminal = duration.map(|duration| simulation.sample(duration));
            (
                TimelineNode::Spring(simulation),
                duration,
                start_sample,
                terminal,
            )
        }
        AnimationNode::Decay { friction } => {
            let solver = DecaySolver::new(*friction)
                .expect("resolved decay friction has already been validated");
            let velocity = (target - start) * friction;
            let duration = animation_duration(data.iteration_duration)
                .expect("validated decay has finite duration");
            let simulation = DecayTimeline {
                solver,
                start,
                target,
                velocity,
                duration,
            };
            let start_sample = SimulationSample {
                value: start,
                velocity,
                finished: false,
            };
            let terminal = simulation.sample(duration);
            (
                TimelineNode::Decay(simulation),
                Some(duration),
                start_sample,
                Some(terminal),
            )
        }
        AnimationNode::Keyframes(track) => {
            let simulation = KeyframeSimulation::new(track.clone());
            let normalized = simulation.sample(Duration::ZERO);
            let start_sample = SimulationSample {
                value: start,
                velocity: scale_delta(start, target, normalized.velocity),
                finished: false,
            };
            let normalized_terminal = simulation.sample(track.total_duration());
            let terminal = SimulationSample {
                value: target,
                velocity: scale_delta(start, target, normalized_terminal.velocity),
                finished: true,
            };
            (
                TimelineNode::Keyframes {
                    simulation,
                    start,
                    target,
                },
                Some(track.total_duration()),
                start_sample,
                Some(terminal),
            )
        }
        AnimationNode::Sequence(_) => unreachable!("sequences compile through explicit work"),
    };
    let node = push_node(nodes, kind, duration, start_sample, terminal);
    CompiledResult {
        node,
        duration,
        start: start_sample,
        terminal,
        initial_direction: direction,
        terminal_direction: terminal.map(|_| direction),
    }
}

fn apply_composition(
    nodes: &mut Vec<CompiledNode>,
    data: &AnimationSpecData,
    mut result: CompiledResult,
) -> CompiledResult {
    match data.repetition {
        AnimationRepetition::Once => {}
        AnimationRepetition::Finite {
            additional_iterations,
            autoreverses,
        } => {
            let forward_terminal = result
                .terminal
                .expect("finite repetition requires a finite child");
            let ends_reversed = autoreverses && additional_iterations % 2 == 1;
            let terminal = if ends_reversed {
                SimulationSample {
                    value: result.start.value,
                    velocity: -result.start.velocity,
                    finished: true,
                }
            } else {
                SimulationSample {
                    finished: true,
                    ..forward_terminal
                }
            };
            let terminal_direction = if ends_reversed {
                Some(reverse_direction(result.initial_direction))
            } else {
                result.terminal_direction
            };
            let duration = checked_duration_mul(
                result
                    .duration
                    .expect("finite repetition requires a finite child"),
                u64::from(additional_iterations) + 1,
            );
            let node = push_node(
                nodes,
                TimelineNode::Repeat {
                    child: result.node,
                    iteration_duration: result
                        .duration
                        .expect("finite repetition requires a finite child"),
                    additional_iterations,
                    autoreverses,
                    forever: false,
                },
                Some(duration),
                result.start,
                Some(terminal),
            );
            result = CompiledResult {
                node,
                duration: Some(duration),
                terminal: Some(terminal),
                terminal_direction,
                ..result
            };
        }
        AnimationRepetition::Forever { autoreverses } => {
            let node = push_node(
                nodes,
                TimelineNode::Repeat {
                    child: result.node,
                    iteration_duration: result
                        .duration
                        .expect("forever repetition rejects infinite children"),
                    additional_iterations: 0,
                    autoreverses,
                    forever: true,
                },
                None,
                result.start,
                None,
            );
            result = CompiledResult {
                node,
                duration: None,
                terminal: None,
                terminal_direction: None,
                ..result
            };
        }
    }

    if !data.delay.is_zero() {
        let duration = result.duration.map(|duration| {
            duration
                .checked_add(data.delay)
                .expect("validated compiled delay cannot overflow")
        });
        let start = SimulationSample {
            value: result.start.value,
            velocity: 0.0,
            finished: false,
        };
        let node = push_node(
            nodes,
            TimelineNode::Delay {
                child: result.node,
                delay: data.delay,
            },
            duration,
            start,
            result.terminal,
        );
        result = CompiledResult {
            node,
            duration,
            start,
            ..result
        };
    }
    result
}

fn push_node(
    nodes: &mut Vec<CompiledNode>,
    kind: TimelineNode,
    duration: Option<Duration>,
    start: SimulationSample,
    terminal: Option<SimulationSample>,
) -> NodeId {
    debug_assert_eq!(duration.is_some(), terminal.is_some());
    let id = nodes.len();
    nodes.push(CompiledNode {
        kind,
        duration,
        start,
        terminal,
    });
    id
}

fn animation_duration(duration: AnimationDuration) -> Option<Duration> {
    match duration {
        AnimationDuration::Finite(duration) => Some(duration),
        AnimationDuration::Infinite => None,
    }
}

fn sequence_step_count(data: &AnimationSpecData) -> usize {
    let AnimationNode::Sequence(steps) = &data.animation else {
        unreachable!("sequence metadata must reference a sequence")
    };
    steps.len()
}

fn checked_duration_mul(duration: Duration, multiplier: u64) -> Duration {
    let nanos = duration
        .as_nanos()
        .checked_mul(u128::from(multiplier))
        .expect("validated compiled repetition duration cannot overflow");
    duration_from_nanos(nanos)
}

fn direction(start: f64, target: f64) -> AnimationStatus {
    if target >= start {
        AnimationStatus::Forward
    } else {
        AnimationStatus::Reverse
    }
}

fn reverse_direction(direction: AnimationStatus) -> AnimationStatus {
    match direction {
        AnimationStatus::Forward => AnimationStatus::Reverse,
        AnimationStatus::Reverse => AnimationStatus::Forward,
        AnimationStatus::Dismissed | AnimationStatus::Completed => {
            unreachable!("compiled directions are always animating statuses")
        }
    }
}

fn terminal_status(direction: AnimationStatus) -> AnimationStatus {
    match direction {
        AnimationStatus::Forward => AnimationStatus::Completed,
        AnimationStatus::Reverse => AnimationStatus::Dismissed,
        AnimationStatus::Dismissed | AnimationStatus::Completed => {
            unreachable!("compiled directions are always animating statuses")
        }
    }
}

fn finish_sample(
    mut sample: SimulationSample,
    velocity_sign: f64,
    root_finished: bool,
) -> SimulationSample {
    sample.velocity *= velocity_sign;
    sample.finished = root_finished;
    sample
}

fn duration_from_nanos(nanos: u128) -> Duration {
    const NANOS_PER_SECOND: u128 = 1_000_000_000;
    Duration::new(
        u64::try_from(nanos / NANOS_PER_SECOND).expect("duration remainder seconds fit in u64"),
        u32::try_from(nanos % NANOS_PER_SECOND).expect("duration remainder nanoseconds fit in u32"),
    )
}

fn interpolate(start: f64, target: f64, progress: f64) -> f64 {
    let via_delta = start + (target - start) * progress;
    if via_delta.is_finite() {
        return via_delta;
    }
    let weighted = start * (1.0 - progress) + target * progress;
    if weighted.is_finite() {
        return weighted;
    }
    let scale = start.abs().max(target.abs());
    let delta = target - start;
    let scaled_delta = if delta.is_finite() {
        delta / scale
    } else {
        target / scale - start / scale
    };
    scaled_delta.mul_add(progress, start / scale) * scale
}

fn scale_delta(start: f64, target: f64, multiplier: f64) -> f64 {
    if start == target || multiplier == 0.0 {
        return 0.0;
    }
    let delta = target - start;
    if delta.is_finite() {
        return delta * multiplier;
    }
    target * multiplier - start * multiplier
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{CompiledTimeline, SpringSimulation};
    use crate::animation::{
        AnimationChannel, AnimationPolicy, AnimationSpec, AnimationStatus, AnimationStep, Keyframe,
        Keyframes, Simulation, Spring,
    };

    fn compile(
        spec: &AnimationSpec,
        start: f64,
        target: f64,
        initial_velocity: f64,
    ) -> CompiledTimeline {
        let resolved = spec
            .resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
            .expect("normal policy resolves every validated animation");
        CompiledTimeline::compile(&resolved, start, target, initial_velocity)
    }

    #[test]
    fn delay_holds_start_and_zero_velocity_until_boundary() {
        let timeline = compile(
            &AnimationSpec::linear(Duration::from_millis(100))
                .delay(Duration::from_millis(50))
                .unwrap(),
            10.0,
            20.0,
            37.0,
        );

        for elapsed in [Duration::ZERO, Duration::from_millis(49)] {
            let sample = timeline.sample(elapsed);
            assert_eq!(sample.value, 10.0);
            assert_eq!(sample.velocity, 0.0);
            assert!(!sample.finished);
        }
        let boundary = timeline.sample(Duration::from_millis(50));
        assert_eq!(boundary.value, 10.0);
        assert_eq!(boundary.velocity, 100.0);
        assert!(!boundary.finished);
    }

    #[test]
    fn zero_duration_animation_with_delay_snaps_only_after_delay() {
        let timeline = compile(
            &AnimationSpec::linear(Duration::ZERO)
                .delay(Duration::from_millis(50))
                .unwrap(),
            -2.0,
            8.0,
            0.0,
        );

        assert_eq!(timeline.sample(Duration::from_millis(49)).value, -2.0);
        let boundary = timeline.sample(Duration::from_millis(50));
        assert_eq!(boundary.value, 8.0);
        assert_eq!(boundary.velocity, 0.0);
        assert!(boundary.finished);
    }

    #[test]
    fn repeat_without_autoreverse_restarts_right_continuously() {
        let timeline = compile(
            &AnimationSpec::linear(Duration::from_millis(100))
                .repeat(1, false)
                .unwrap(),
            0.0,
            1.0,
            0.0,
        );

        assert_eq!(timeline.sample(Duration::from_millis(99)).value, 0.99);
        let boundary = timeline.sample(Duration::from_millis(100));
        assert_eq!(boundary.value, 0.0);
        assert!(!boundary.finished);
        let terminal = timeline.sample(Duration::from_millis(200));
        assert_eq!(terminal.value, 1.0);
        assert!(terminal.finished);
    }

    #[test]
    fn autoreverse_replays_identical_path_backwards() {
        let timeline = compile(
            &AnimationSpec::ease_in_out(Duration::from_millis(100))
                .repeat(1, true)
                .unwrap(),
            10.0,
            30.0,
            0.0,
        );

        let forward = timeline.sample(Duration::from_millis(25));
        let reverse = timeline.sample(Duration::from_millis(175));
        assert_eq!(forward.value, reverse.value);
        assert_eq!(forward.velocity, -reverse.velocity);
    }

    #[test]
    fn finite_repeat_finishes_at_parity_correct_endpoint() {
        let reverse_terminal = compile(
            &AnimationSpec::linear(Duration::from_millis(10))
                .repeat(1, true)
                .unwrap(),
            4.0,
            9.0,
            0.0,
        );
        assert_eq!(reverse_terminal.initial_status(), AnimationStatus::Forward);
        assert_eq!(
            reverse_terminal.sample(Duration::from_millis(20)).value,
            4.0
        );
        assert_eq!(reverse_terminal.terminal_value(), Some(4.0));
        assert_eq!(
            reverse_terminal.terminal_status(),
            Some(AnimationStatus::Dismissed)
        );

        let forward_terminal = compile(
            &AnimationSpec::linear(Duration::from_millis(10))
                .repeat(2, true)
                .unwrap(),
            4.0,
            9.0,
            0.0,
        );
        assert_eq!(
            forward_terminal.sample(Duration::from_millis(30)).value,
            9.0
        );
        assert_eq!(forward_terminal.terminal_value(), Some(9.0));
        assert_eq!(
            forward_terminal.terminal_status(),
            Some(AnimationStatus::Completed)
        );

        let descending_reverse_terminal = compile(
            &AnimationSpec::linear(Duration::from_millis(10))
                .repeat(1, true)
                .unwrap(),
            9.0,
            4.0,
            0.0,
        );
        assert_eq!(
            descending_reverse_terminal.initial_status(),
            AnimationStatus::Reverse
        );
        assert_eq!(
            descending_reverse_terminal.terminal_status(),
            Some(AnimationStatus::Completed)
        );
    }

    #[test]
    fn forever_repeat_never_finishes_at_large_elapsed_values() {
        let timeline = compile(
            &AnimationSpec::linear(Duration::from_nanos(3))
                .repeat_forever(true)
                .unwrap(),
            -1.0,
            1.0,
            0.0,
        );

        assert!(timeline.is_continuous());
        assert_eq!(timeline.total_duration(), None);
        assert_eq!(timeline.terminal_status(), None);
        assert!(!timeline.sample(Duration::MAX).finished);
        assert!(timeline.sample(Duration::MAX).value.is_finite());
    }

    #[test]
    fn repeat_u32_max_does_not_expand_compiled_node_count() {
        let timeline = compile(
            &AnimationSpec::linear(Duration::from_nanos(1))
                .repeat(u32::MAX, true)
                .unwrap(),
            0.0,
            1.0,
            0.0,
        );

        assert_eq!(timeline.nodes.len(), 2);
        assert_eq!(
            timeline.total_duration(),
            Some(Duration::from_nanos(u64::from(u32::MAX) + 1))
        );
    }

    #[test]
    fn sequence_hits_explicit_step_destinations() {
        let timeline = compile(
            &AnimationSpec::sequence([
                AnimationStep::new(0.25, AnimationSpec::linear(Duration::from_millis(100)))
                    .unwrap(),
                AnimationStep::new(1.0, AnimationSpec::linear(Duration::from_millis(100))).unwrap(),
            ])
            .unwrap(),
            10.0,
            30.0,
            0.0,
        );

        assert_eq!(timeline.sample(Duration::from_millis(100)).value, 15.0);
        assert_eq!(timeline.sample(Duration::from_millis(200)).value, 30.0);
    }

    #[test]
    fn sequence_has_no_boundary_value_discontinuity() {
        let timeline = compile(
            &AnimationSpec::sequence([
                AnimationStep::new(
                    0.5,
                    AnimationSpec::linear(Duration::from_millis(50))
                        .repeat(1, true)
                        .unwrap(),
                )
                .unwrap(),
                AnimationStep::new(1.0, AnimationSpec::linear(Duration::from_millis(100))).unwrap(),
            ])
            .unwrap(),
            0.0,
            1.0,
            0.0,
        );

        let before = timeline.sample(Duration::from_millis(100) - Duration::from_nanos(1));
        let boundary = timeline.sample(Duration::from_millis(100));
        assert!(before.value.abs() < 2e-8, "before={before:?}");
        assert_eq!(boundary.value, 0.0);
    }

    #[test]
    fn sequence_propagates_terminal_velocity_to_next_spring() {
        let spring = Spring::from_response_damping_ratio(0.4, 0.7).unwrap();
        let timeline = compile(
            &AnimationSpec::sequence([
                AnimationStep::new(0.5, AnimationSpec::linear(Duration::from_millis(100))).unwrap(),
                AnimationStep::new(1.0, AnimationSpec::spring(spring)).unwrap(),
            ])
            .unwrap(),
            0.0,
            1.0,
            0.0,
        );

        let boundary = timeline.sample(Duration::from_millis(100));
        assert_eq!(boundary.value, 0.5);
        assert_eq!(boundary.velocity, 5.0);
    }

    #[test]
    fn sequence_maps_keyframes_across_absolute_step_range() {
        let keyframes = Keyframes::linear([
            (Duration::ZERO, 0.0),
            (Duration::from_millis(50), 0.25),
            (Duration::from_millis(100), 1.0),
        ])
        .unwrap();
        let timeline = compile(
            &AnimationSpec::sequence([
                AnimationStep::new(0.5, AnimationSpec::keyframes(keyframes)).unwrap(),
                AnimationStep::new(1.0, AnimationSpec::linear(Duration::from_millis(100))).unwrap(),
            ])
            .unwrap(),
            10.0,
            30.0,
            0.0,
        );

        assert_eq!(timeline.sample(Duration::from_millis(50)).value, 12.5);
    }

    #[test]
    fn keyframe_overshoot_maps_beyond_absolute_target() {
        let keyframes = Keyframes::new(vec![
            Keyframe::new(Duration::ZERO, 0.0),
            Keyframe::new(Duration::from_millis(50), 1.5),
            Keyframe::new(Duration::from_millis(100), 1.0),
        ])
        .unwrap();
        let timeline = compile(&AnimationSpec::keyframes(keyframes), 10.0, 20.0, 0.0);

        assert_eq!(timeline.sample(Duration::from_millis(50)).value, 25.0);
    }

    #[test]
    fn spring_compilation_uses_supplied_controller_velocity() {
        let spring = Spring::from_response_damping_ratio(0.4, 0.7).unwrap();
        let timeline = compile(&AnimationSpec::spring(spring), 10.0, 20.0, -3.25);

        let initial = timeline.sample(Duration::ZERO);
        assert_eq!(initial.value, 10.0);
        assert_eq!(initial.velocity, -3.25);
    }

    #[test]
    fn spring_timeline_duration_matches_the_velocity_seeded_simulation() {
        let spring = Spring::from_response_damping_ratio(0.4, 0.7).unwrap();
        let expected = SpringSimulation::new(spring, 0.0, 1.0, 100.0)
            .settling_duration()
            .unwrap();
        let timeline = compile(&AnimationSpec::spring(spring), 0.0, 1.0, 100.0);

        assert_eq!(timeline.total_duration(), Some(expected));
        assert!(!timeline.sample(expected - Duration::from_nanos(1)).finished);
        assert!(timeline.sample(expected).finished);
    }

    #[test]
    fn autoreversed_sequence_boundary_is_right_continuous_in_playback_time() {
        let timeline = compile(
            &AnimationSpec::sequence([
                AnimationStep::new(0.5, AnimationSpec::linear(Duration::from_millis(100))).unwrap(),
                AnimationStep::new(1.0, AnimationSpec::linear(Duration::from_millis(200))).unwrap(),
            ])
            .unwrap()
            .repeat(1, true)
            .unwrap(),
            0.0,
            1.0,
            0.0,
        );

        let boundary = timeline.sample(Duration::from_millis(500));
        let after = timeline.sample(Duration::from_millis(500) + Duration::from_nanos(1));

        assert_eq!(boundary.value, 0.5);
        assert_eq!(boundary.velocity, -5.0);
        assert_eq!(after.velocity, -5.0);
    }

    #[test]
    fn autoreversed_delay_boundary_is_right_continuous_in_playback_time() {
        let delayed = AnimationSpec::linear(Duration::from_millis(100))
            .delay(Duration::from_millis(50))
            .unwrap();
        let timeline = compile(
            &AnimationSpec::sequence([AnimationStep::new(1.0, delayed).unwrap()])
                .unwrap()
                .repeat(1, true)
                .unwrap(),
            0.0,
            1.0,
            0.0,
        );

        let before = timeline.sample(Duration::from_millis(250) - Duration::from_nanos(1));
        let boundary = timeline.sample(Duration::from_millis(250));
        let after = timeline.sample(Duration::from_millis(250) + Duration::from_nanos(1));

        assert_eq!(before.velocity, -10.0);
        assert_eq!(boundary.value, 0.0);
        assert_eq!(boundary.velocity, 0.0);
        assert_eq!(after.velocity, 0.0);
    }

    #[test]
    fn autoreversed_keyframe_boundaries_use_the_entered_segment_velocity() {
        let keyframes = Keyframes::linear([
            (Duration::ZERO, 0.0),
            (Duration::from_millis(100), 0.5),
            (Duration::from_millis(300), 0.75),
            (Duration::from_millis(600), 1.0),
        ])
        .unwrap();
        let timeline = compile(
            &AnimationSpec::keyframes(keyframes).repeat(1, true).unwrap(),
            0.0,
            1.0,
            0.0,
        );

        for (elapsed, value, entered_velocity) in [
            (Duration::from_millis(900), 0.75, -1.25),
            (Duration::from_millis(1_100), 0.5, -5.0),
        ] {
            let boundary = timeline.sample(elapsed);
            let after = timeline.sample(elapsed + Duration::from_nanos(1));
            assert_eq!(boundary.value, value);
            assert_eq!(boundary.velocity, entered_velocity);
            assert_eq!(after.velocity, entered_velocity);
        }
    }

    #[test]
    fn outer_autoreverse_uses_prior_iteration_terminal_at_nested_repeat_boundary() {
        let inner = AnimationSpec::linear(Duration::from_millis(100))
            .repeat(1, false)
            .unwrap();
        let timeline = compile(
            &AnimationSpec::sequence([AnimationStep::new(1.0, inner).unwrap()])
                .unwrap()
                .repeat(1, true)
                .unwrap(),
            0.0,
            1.0,
            0.0,
        );

        let boundary = Duration::from_millis(300);
        let before = timeline.sample(boundary - Duration::from_nanos(1));
        let exact = timeline.sample(boundary);
        let after = timeline.sample(boundary + Duration::from_nanos(1));

        assert!(before.value < 1e-7, "before={before:?}");
        assert_eq!(exact.value, 1.0);
        assert_eq!(exact.velocity, -10.0);
        assert!((after.value - 1.0).abs() < 1e-7, "after={after:?}");
        assert_eq!(after.velocity, -10.0);
    }

    #[test]
    fn nested_repeat_reverse_boundaries_use_entered_iteration_value_and_velocity() {
        let iteration_duration = Duration::from_millis(100);
        for (inner_autoreverses, expected) in [
            (false, [(1.0, -10.0), (1.0, -10.0), (1.0, -10.0)]),
            (true, [(1.0, -10.0), (0.0, 10.0), (1.0, -10.0)]),
        ] {
            let inner = AnimationSpec::linear(iteration_duration)
                .repeat(3, inner_autoreverses)
                .unwrap();
            let timeline = compile(
                &AnimationSpec::sequence([AnimationStep::new(1.0, inner).unwrap()])
                    .unwrap()
                    .repeat(1, true)
                    .unwrap(),
                0.0,
                1.0,
                0.0,
            );
            let total = Duration::from_millis(400);

            for (boundary_index, (expected_value, expected_velocity)) in (1_u32..=3).zip(expected) {
                let child_boundary = iteration_duration * boundary_index;
                let playback_boundary = total * 2 - child_boundary;
                let exact = timeline.sample(playback_boundary);
                let after = timeline.sample(playback_boundary + Duration::from_nanos(1));

                assert_eq!(
                    exact.value, expected_value,
                    "autoreverses={inner_autoreverses}, boundary={boundary_index}, exact={exact:?}"
                );
                assert_eq!(
                    exact.velocity, expected_velocity,
                    "autoreverses={inner_autoreverses}, boundary={boundary_index}, exact={exact:?}"
                );
                assert!(
                    (after.value - expected_value).abs() < 1e-7,
                    "autoreverses={inner_autoreverses}, boundary={boundary_index}, after={after:?}"
                );
                assert_eq!(
                    after.velocity, expected_velocity,
                    "autoreverses={inner_autoreverses}, boundary={boundary_index}, after={after:?}"
                );
            }
        }
    }

    #[test]
    fn nested_repeat_sampling_one_hundred_thousand_times_allocates_nothing() {
        let inner = AnimationSpec::linear(Duration::from_nanos(1))
            .repeat(u32::MAX, false)
            .unwrap();
        let timeline = compile(
            &AnimationSpec::sequence([AnimationStep::new(1.0, inner).unwrap()])
                .unwrap()
                .repeat(1, true)
                .unwrap(),
            0.0,
            1.0,
            0.0,
        );
        let reverse_start = Duration::from_nanos(u64::from(u32::MAX) + 1);
        std::hint::black_box(timeline.sample(reverse_start));

        let before = crate::alloc_counter::thread_snapshot();
        for offset in 0..100_000_u64 {
            std::hint::black_box(timeline.sample(reverse_start + Duration::from_nanos(offset)));
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);

        assert_eq!(delta.allocs, 0, "sampling allocated: {delta:?}");
        assert_eq!(delta.deallocs, 0, "sampling deallocated: {delta:?}");
    }

    #[test]
    fn delay_discards_inherited_velocity() {
        let spring = Spring::from_response_damping_ratio(0.4, 0.7).unwrap();
        let timeline = compile(
            &AnimationSpec::spring(spring)
                .delay(Duration::from_millis(20))
                .unwrap(),
            10.0,
            20.0,
            -3.25,
        );

        assert_eq!(timeline.sample(Duration::ZERO).velocity, 0.0);
        assert_eq!(timeline.sample(Duration::from_millis(20)).velocity, 0.0);
    }

    #[test]
    fn continuous_child_must_be_last_sequence_step() {
        let continuous = AnimationSpec::spring(Spring::new(1.0, 100.0, 0.0).unwrap());
        let first = AnimationStep::new(0.5, continuous).unwrap();
        let second =
            AnimationStep::new(1.0, AnimationSpec::linear(Duration::from_millis(100))).unwrap();

        assert!(AnimationSpec::sequence([first, second]).is_err());
    }

    #[test]
    fn deeply_nested_sequences_compile_sample_and_drop_without_recursion_or_caps() {
        const PROBE_ENV: &str = "KUI_DEEP_COMPILED_TIMELINE_STACK_PROBE";
        if std::env::var_os(PROBE_ENV).is_some() {
            let mut animation = AnimationSpec::linear(Duration::ZERO);
            for _ in 0..100_000 {
                animation =
                    AnimationSpec::sequence([AnimationStep::new(1.0, animation).unwrap()]).unwrap();
            }
            let timeline = compile(&animation, -10.0, 42.0, 0.0);
            assert_eq!(timeline.nodes.len(), 100_001);
            assert_eq!(timeline.sample(Duration::ZERO).value, 42.0);
            assert!(timeline.sample(Duration::ZERO).finished);
            drop(timeline);
            return;
        }

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::simulation::timeline::tests::deeply_nested_sequences_compile_sample_and_drop_without_recursion_or_caps",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .status()
            .unwrap();
        assert!(status.success(), "deep timeline probe failed: {status}");
    }
}
