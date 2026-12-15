//! What the everyday controls' Paints read of the frame, and the line
//! their figures are drawn with.

use kui_records::{LineCap, LineRec, Paint};

use super::PaintCx;
use crate::anim::MotionMode;

impl PaintCx<'_> {
    /// The window's effective [`MotionMode`]: what a Paint that moves by its
    /// own wakes ([`Self::repaint_next_frame`]) draws at rest for. A change
    /// of it marks no Paint: a body that stops asking under
    /// [`MotionMode::Off`] reads it in Props too.
    #[must_use]
    pub const fn motion_mode(&self) -> MotionMode {
        self.scratch.time.motion
    }

    /// Draw a line from `a` to `b` (local points), `width` points wide, each
    /// end a half disc past its point: for a figure made of lines, whose
    /// ends meet or stand in a ring.
    ///
    /// It is drawn where it is given. [`Self::draw_line`] snaps a level or
    /// an upright line to whole pixels and leaves the others, so in a
    /// figure with both some lines would move and the rest would not. A
    /// figure that wants crisp level lines picks whole pixels itself.
    #[inline]
    pub fn draw_line_round(&mut self, a: [f32; 2], b: [f32; 2], width: f32, paint: Paint) {
        let [x, y] = self.base;
        let [a, b] = [a, b].map(|at| [at[0] + x, at[1] + y]);
        let line = LineRec::new(a, b, width, paint, self.row);
        *self.scratch.slot() = line.with_cap(LineCap::Round);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::time::{Duration, Instant};

    use kui_records::{DeltaCapacity, FrameDelta};

    use super::super::{Body, Config, Phases, Rd, lane};
    use super::*;
    use crate::node::{MountSpec, NodeFlags, NodeKind, SegmentSpec};
    use crate::slots::At;

    /// Notes the mode of each Paint and asks for the next frame.
    #[derive(Default)]
    struct Mover(Vec<MotionMode>);

    impl Body for Mover {
        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            self.0.push(cx.motion_mode());
            cx.repaint_next_frame();
        }
    }

    /// Paint reads the mode in effect: the app's, no less strict than the
    /// system's.
    #[test]
    fn paint_reads_the_motion_mode_in_effect() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(320, 240, 1.0);
        let spec = MountSpec {
            flags: NodeFlags::WAKES,
            ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        };
        let root = phases.root();
        let node = phases
            .lease()
            .mount(Some(root), At::End, spec, Mover::default())
            .expect("mounts");
        let start = Instant::now();
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        let mut frames = 0;
        let mut frame = |phases: &mut Phases| {
            delta.reset();
            frames += 1;
            phases.frame_sampled(false, start + Duration::from_millis(8 * frames), &mut delta);
        };
        frame(&mut phases);
        phases.set_motion_mode(MotionMode::Calm);
        frame(&mut phases);
        phases.set_motion_cap(MotionMode::Off);
        frame(&mut phases);
        phases.set_motion_cap(MotionMode::Full);
        frame(&mut phases);
        let seen = &phases.body::<Mover>(node).expect("the mover").0;
        use MotionMode::{Calm, Full, Off};
        assert_eq!(seen[..], [Full, Calm, Off, Calm]);
    }

    /// Draws one slanted and one level round line.
    struct Figure;

    impl Body for Figure {
        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            cx.draw_line_round([1.25, 2.5], [7.75, 9.0], 1.5, Paint::slot(3));
            cx.draw_line_round([0.3, 4.3], [9.7, 4.3], 1.5, Paint::slot(3));
        }
    }

    /// A round line is drawn where it is given, level or not: round caps,
    /// no snap.
    #[test]
    fn a_round_line_keeps_its_ends_and_has_round_caps() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(320, 240, 2.0);
        let spec = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default());
        let root = phases.root();
        let _ = (phases.lease())
            .mount(Some(root), At::End, spec, Figure)
            .expect("mounts");
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        phases.frame(true, &mut delta);
        let lines: Vec<LineRec> = (delta.segments().iter())
            .flat_map(|segment| delta.runs_of(segment))
            .filter_map(|run| delta.run_records::<LineRec>(run))
            .flatten()
            .copied()
            .collect();
        let ends: Vec<[f32; 4]> = lines.iter().map(|line| line.ab).collect();
        assert_eq!(ends, [[1.25, 2.5, 7.75, 9.0], [0.3, 4.3, 9.7, 4.3]]);
        for line in &lines {
            assert_eq!((line.width, line.cap()), (1.5, Some(LineCap::Round)));
            assert_eq!(line.flags() & kui_records::flags::SNAP, 0, "not snapped");
        }
    }
}
