//! T3 live-resize schedule (RS-06, AT-09).
//!
//! RS-06 (`scenes::rs06_live_resize`) is not built in the slim canary, so the
//! sawtooth it owns in the plan is defined here with RS-06's bounds. When
//! RS-06 lands, it should share this schedule rather than define a second one.

use std::time::Duration;

/// Narrowest logical width of the RS-06 sawtooth.
const MIN_WIDTH: f32 = 1_200.0;
/// Widest logical width of the RS-06 sawtooth.
const MAX_WIDTH: f32 = 1_512.0;
/// Logical height during the RS-06 resize.
const HEIGHT: f32 = 982.0;

/// One resize step every refresh at 120 Hz.
pub const RESIZE_INTERVAL: Duration = Duration::from_micros(8_333);

/// Logical width at sawtooth `step` (1 px per step).
fn width_at(step: u64) -> f32 {
    let span = (MAX_WIDTH - MIN_WIDTH) as u64;
    let phase = step % (span * 2);
    let offset = if phase <= span {
        phase
    } else {
        span * 2 - phase
    };
    MIN_WIDTH + offset as f32
}

/// Logical window size at step `step`.
pub fn resize_size_at(step: u64) -> (u32, u32) {
    (width_at(step) as u32, HEIGHT as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_resize_schedule_is_the_rs06_sawtooth_at_120_hz() {
        assert_eq!(RESIZE_INTERVAL, Duration::from_micros(8_333));
        assert_eq!(resize_size_at(0), (1_200, 982));
        assert_eq!(resize_size_at(312), (1_512, 982));
    }
}
