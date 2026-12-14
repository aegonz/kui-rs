//! What the everyday controls' Paints read of the frame.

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
}
