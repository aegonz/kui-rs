//! A known delay planted in one stage (`kui-canary t3 --plant <stage>=<µs>`),
//! so a run can check that the stage breakdown puts it where it belongs.
//!
//! Four stages take a plant, each a spin that keeps its thread on its core
//! as real work would:
//! - `app_work`: the replica chart's render, on the app thread inside the
//!   frame step (every crosshair frame renders the chart);
//! - `receipt_to_dequeue`: the crosshair sweep stamps each move, spins, then
//!   sends it with that stamp (`WindowInjector::mouse_moved_at`), so the
//!   delay lands between the receipt and the window task's dequeue;
//! - `drawable_wait`: the drawing thread, after the frame's take and check,
//!   right before each drawable acquire (`kui::window::plant_drawable_wait`);
//! - `drawing_work`: the drawing thread, right after each drawable acquire
//!   (`kui::window::plant_drawing_work`).
//!
//! The two drawing-thread plants compile only with kui's `testing`.
//!
//! A spin anywhere keeps the processor's clock up, which speeds every other
//! stage: an unplanted run is no baseline for a planted one. The proof
//! compares planted runs with each other (`scripts/canary-stage-truth.py`).
//!
//! Only the crosshair scripts take a plant: they are the ones whose every
//! input frame renders the chart and whose input comes from the sweep.

use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::stages::InputStage;

/// A stage that takes a plant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlantedStage {
    /// The chart's render, on the app thread.
    AppWork,
    /// Between the sweep's stamp and its send.
    ReceiptToDequeue,
    /// The drawing thread before the acquire.
    DrawableWait,
    /// The drawing thread after the acquire.
    DrawingWork,
}

impl PlantedStage {
    /// The stage the breakdown reports it in.
    pub const fn stage(self) -> InputStage {
        match self {
            Self::AppWork => InputStage::AppWork,
            Self::ReceiptToDequeue => InputStage::ReceiptToDequeue,
            Self::DrawableWait => InputStage::DrawableWait,
            Self::DrawingWork => InputStage::DrawingWork,
        }
    }
}

/// A delay planted in one stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plant {
    /// The stage.
    pub stage: PlantedStage,
    /// The delay, in microseconds.
    pub delay_us: u64,
}

impl Plant {
    /// The delay.
    pub const fn delay(self) -> Duration {
        Duration::from_micros(self.delay_us)
    }
}

impl FromStr for Plant {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let (stage, micros) = text
            .split_once('=')
            .context("a plant reads <stage>=<microseconds>")?;
        let stage = match InputStage::from_name(stage) {
            Some(InputStage::AppWork) => PlantedStage::AppWork,
            Some(InputStage::ReceiptToDequeue) => PlantedStage::ReceiptToDequeue,
            Some(InputStage::DrawableWait) => PlantedStage::DrawableWait,
            Some(InputStage::DrawingWork) => PlantedStage::DrawingWork,
            _ => bail!(
                "stage `{stage}` takes no plant; app_work, receipt_to_dequeue, drawable_wait and \
                 drawing_work do"
            ),
        };
        let delay_us: u64 = micros
            .parse()
            .with_context(|| format!("`{micros}` is not a whole number of microseconds"))?;
        if delay_us == 0 || delay_us > 100_000 {
            bail!("a plant is 1 to 100000 µs, not {delay_us}");
        }
        Ok(Self { stage, delay_us })
    }
}

static PLANTED_APP_WORK_NS: AtomicU64 = AtomicU64::new(0);

/// Arm `plant` for a run; disarmed when the guard drops.
pub fn arm(plant: Option<Plant>) -> Armed {
    let delay = plant.map_or(Duration::ZERO, Plant::delay);
    match plant.map(|plant| plant.stage) {
        Some(PlantedStage::AppWork) => PLANTED_APP_WORK_NS.store(nanos(delay), Ordering::Relaxed),
        Some(PlantedStage::DrawingWork) => kui::window::plant_drawing_work(delay),
        Some(PlantedStage::DrawableWait) => kui::window::plant_drawable_wait(delay),
        Some(PlantedStage::ReceiptToDequeue) | None => {}
    }
    Armed(())
}

/// Disarms the plant on drop.
#[derive(Debug)]
pub struct Armed(());

impl Drop for Armed {
    fn drop(&mut self) {
        PLANTED_APP_WORK_NS.store(0, Ordering::Relaxed);
        kui::window::plant_drawing_work(Duration::ZERO);
        kui::window::plant_drawable_wait(Duration::ZERO);
    }
}

/// Spin for the planted app work, if any; the chart's render calls it.
#[inline]
pub fn spin_planted_app_work() {
    spin(Duration::from_nanos(
        PLANTED_APP_WORK_NS.load(Ordering::Relaxed),
    ));
}

/// Spin for `delay` (nothing for zero).
pub fn spin(delay: Duration) {
    if delay.is_zero() {
        return;
    }
    let until = Instant::now() + delay;
    while Instant::now() < until {
        std::hint::spin_loop();
    }
}

fn nanos(delay: Duration) -> u64 {
    u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plant_names_a_stage_that_takes_one() {
        assert_eq!(
            "app_work=2000".parse::<Plant>().unwrap(),
            Plant {
                stage: PlantedStage::AppWork,
                delay_us: 2_000
            }
        );
        assert_eq!(
            "drawing_work=2000".parse::<Plant>().unwrap().stage.stage(),
            InputStage::DrawingWork
        );
        assert_eq!(
            "drawable_wait=2000".parse::<Plant>().unwrap().stage.stage(),
            InputStage::DrawableWait
        );
        assert!("handoff=2000".parse::<Plant>().is_err(), "no plant there");
        assert!("app_work".parse::<Plant>().is_err());
        assert!("app_work=0".parse::<Plant>().is_err());
        assert!("app_work=2ms".parse::<Plant>().is_err());
    }

    /// Arming sets the spin, and the guard clears it.
    #[test]
    fn an_armed_app_work_plant_spins_until_disarmed() {
        let plant = "app_work=3000".parse::<Plant>().unwrap();
        let armed = arm(Some(plant));
        let started = Instant::now();
        spin_planted_app_work();
        assert!(started.elapsed() >= Duration::from_millis(3));
        drop(armed);
        let started = Instant::now();
        spin_planted_app_work();
        assert!(started.elapsed() < Duration::from_millis(3));
    }
}
