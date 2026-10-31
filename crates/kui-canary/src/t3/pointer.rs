//! T3 pointer schedules and sub-millisecond pacing.

use std::time::{Duration, Instant};

use kui::layout::Rect;

/// A horizontal back-and-forth sweep across `region` at `hz` injections/s.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerSweep {
    /// Logical region to sweep.
    pub region: Rect,
    /// Injections per second (120 or 1000 for AT-02).
    pub hz: u32,
}

impl PointerSweep {
    /// Time between injections.
    pub fn interval(&self) -> Duration {
        Duration::from_secs(1) / self.hz.max(1)
    }

    /// Position of injection `step`: one crossing per second each way.
    pub fn position(&self, step: u64) -> (f32, f32) {
        let per_leg = u64::from(self.hz.max(1));
        let phase = step % (per_leg * 2);
        let leg = if phase < per_leg {
            phase
        } else {
            per_leg * 2 - phase
        };
        let fraction = leg as f32 / per_leg as f32;
        (
            self.region.origin.x + 8.0 + fraction * (self.region.size.width - 16.0).max(1.0),
            self.region.origin.y + self.region.size.height * 0.5,
        )
    }
}

/// A crosshair sweep over a grid of charts: one row per back-and-forth
/// (one crossing per second each way), then the next row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridSweep {
    /// Logical region of the whole grid.
    pub region: Rect,
    /// Rows of charts in it.
    pub rows: u32,
    /// Injections per second.
    pub hz: u32,
}

impl GridSweep {
    /// Time between injections.
    pub fn interval(&self) -> Duration {
        Duration::from_secs(1) / self.hz.max(1)
    }

    /// Position of injection `step`.
    pub fn position(&self, step: u64) -> (f32, f32) {
        let (x, _) = PointerSweep {
            region: self.region,
            hz: self.hz,
        }
        .position(step);
        let rows = self.rows.max(1);
        let row = (step / (u64::from(self.hz.max(1)) * 2)) % u64::from(rows);
        let height = self.region.size.height / rows as f32;
        (x, height.mul_add(row as f32 + 0.5, self.region.origin.y))
    }
}

/// Sleep, then spin, until `deadline` (a 1000 Hz pointer needs sub-ms pacing).
pub fn pace_until(deadline: Instant) {
    let now = Instant::now();
    if deadline <= now {
        return;
    }
    let remaining = deadline - now;
    if remaining > Duration::from_micros(1_500) {
        std::thread::sleep(remaining - Duration::from_millis(1));
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweep_crosses_the_region_once_per_second_each_way() {
        let sweep = PointerSweep {
            region: Rect::from_xywh(100.0, 50.0, 416.0, 300.0),
            hz: 120,
        };
        assert_eq!(sweep.interval(), Duration::from_secs(1) / 120);
        assert_eq!(sweep.position(0), (108.0, 200.0));
        assert_eq!(sweep.position(120), (508.0, 200.0));
        assert_eq!(sweep.position(240), (108.0, 200.0));
    }

    #[test]
    fn a_grid_sweep_takes_one_row_per_back_and_forth() {
        let sweep = GridSweep {
            region: Rect::from_xywh(0.0, 0.0, 600.0, 400.0),
            rows: 2,
            hz: 120,
        };
        assert_eq!(sweep.interval(), Duration::from_secs(1) / 120);
        assert_eq!(sweep.position(0), (8.0, 100.0));
        assert_eq!(sweep.position(120), (592.0, 100.0));
        assert_eq!(sweep.position(240), (8.0, 300.0));
        assert_eq!(sweep.position(480), (8.0, 100.0));
    }

    #[test]
    fn pacing_waits_for_the_deadline() {
        let start = Instant::now();
        pace_until(start + Duration::from_millis(3));
        assert!(start.elapsed() >= Duration::from_millis(3));
    }
}
