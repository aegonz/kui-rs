//! Run conditions every performance run reports (frame budget §5.2).

use serde::{Deserialize, Serialize};

use crate::identity::command_stdout;
use crate::metric::{Metric, NotCapturedReason};

/// `wgpu::PresentMode`, by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentModeName {
    /// `Fifo`.
    Fifo,
    /// `FifoRelaxed`.
    FifoRelaxed,
    /// `Immediate`.
    Immediate,
    /// `Mailbox`.
    Mailbox,
    /// `AutoVsync`.
    AutoVsync,
    /// `AutoNoVsync`.
    AutoNoVsync,
}

/// Where the host drew power during the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerSource {
    /// Mains power.
    Ac,
    /// Battery.
    Battery,
}

/// The macOS power mode during the run.
///
/// High Power Mode raises sustained clocks and fan speed and Low Power Mode
/// lowers them, so the mode decides whether a run can hold the 120 Hz
/// timing budget. Automatic and High are distinct values for that reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerMode {
    /// The system chooses: `powermode 0` or `lowpowermode 0`.
    Automatic,
    /// Low Power Mode: `powermode 1` or `lowpowermode 1`.
    Low,
    /// High Power Mode: `powermode 2`.
    High,
}

/// Host and display conditions of one run.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunConditions {
    /// Scale factor times 1000 (2000 is 2.0x).
    pub scale_factor_milli: Metric<u32>,
    /// The surface present mode.
    pub present_mode: Metric<PresentModeName>,
    /// The display refresh period.
    pub refresh_period_ns: Metric<u64>,
    /// AC or battery.
    pub power_source: Metric<PowerSource>,
    /// The macOS power mode: automatic, Low Power or High Power.
    pub power_mode: Metric<PowerMode>,
    /// One-minute load average times 1000.
    pub load_average_1m_milli: Metric<u64>,
}

impl RunConditions {
    /// Probe the power source, the power mode and the load; the driver
    /// supplies the rest.
    pub fn detect(
        scale_factor_milli: Metric<u32>,
        present_mode: Metric<PresentModeName>,
        refresh_period_ns: Metric<u64>,
    ) -> Self {
        Self {
            scale_factor_milli,
            present_mode,
            refresh_period_ns,
            power_source: macos_probe(&["-g", "ps"], parse_pmset_power_source),
            power_mode: macos_probe(&["-g"], parse_pmset_power_mode),
            load_average_1m_milli: load_average(),
        }
    }
}

/// The power source from `pmset -g ps`.
pub fn parse_pmset_power_source(output: &str) -> Option<PowerSource> {
    let first = output.lines().next()?;
    if first.contains("'AC Power'") {
        Some(PowerSource::Ac)
    } else if first.contains("'Battery Power'") {
        Some(PowerSource::Battery)
    } else {
        None
    }
}

/// The power mode from `pmset -g`.
///
/// Newer macOS (27.0 on the M4 Pro calibration host) prints `powermode`:
/// 0 automatic, 1 Low Power Mode, 2 High Power Mode. Older macOS prints
/// `lowpowermode`: 0 or 1, with no High Power Mode. The first line with
/// either key decides, and any other value is `None`.
pub fn parse_pmset_power_mode(output: &str) -> Option<PowerMode> {
    for line in output.lines() {
        let mut words = line.split_whitespace();
        match (words.next(), words.next()) {
            (Some("powermode" | "lowpowermode"), Some("0")) => return Some(PowerMode::Automatic),
            (Some("powermode" | "lowpowermode"), Some("1")) => return Some(PowerMode::Low),
            (Some("powermode"), Some("2")) => return Some(PowerMode::High),
            (Some("powermode" | "lowpowermode"), _) => return None,
            _ => {}
        }
    }
    None
}

/// The one-minute load average, times 1000, from `sysctl -n vm.loadavg`
/// (`{ 2.10 1.95 1.80 }`) or `/proc/loadavg` (`0.52 0.58 0.59 1/123 45`).
pub fn parse_load_average_milli(output: &str) -> Option<u64> {
    let first = output
        .split_whitespace()
        .map(|word| word.trim_matches(['{', '}']))
        .find(|word| !word.is_empty())?;
    let value: f64 = first.parse().ok()?;
    (value.is_finite() && value >= 0.0).then(|| (value * 1000.0).round() as u64)
}

fn macos_probe<T>(pmset_args: &[&str], parse: fn(&str) -> Option<T>) -> Metric<T> {
    let output = if cfg!(target_os = "macos") {
        command_stdout("pmset", pmset_args)
    } else {
        None
    };
    Metric::from_option(
        output.as_deref().and_then(parse),
        NotCapturedReason::HostProbeUnavailable,
    )
}

fn load_average() -> Metric<u64> {
    let output = if cfg!(target_os = "macos") {
        command_stdout("sysctl", &["-n", "vm.loadavg"])
    } else {
        std::fs::read_to_string("/proc/loadavg").ok()
    };
    Metric::from_option(
        output.as_deref().and_then(parse_load_average_milli),
        NotCapturedReason::HostProbeUnavailable,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_pmset_power_source() {
        assert_eq!(
            parse_pmset_power_source(
                "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t100%; charged;\n"
            ),
            Some(PowerSource::Ac)
        );
        assert_eq!(
            parse_pmset_power_source("Now drawing from 'Battery Power'\n"),
            Some(PowerSource::Battery)
        );
        assert_eq!(parse_pmset_power_source("unexpected\n"), None);
    }

    #[test]
    fn parses_the_pmset_powermode_key() {
        // Newer macOS (27.0 on the owner's M4 Pro) prints `powermode`:
        // 0 automatic, 1 Low Power Mode, 2 High Power Mode.
        let current = "System-wide power settings:\nCurrently in use:\n standby              1\n powermode            0\n womp                 1\n";
        assert_eq!(parse_pmset_power_mode(current), Some(PowerMode::Automatic));
        assert_eq!(
            parse_pmset_power_mode(" powermode            1\n"),
            Some(PowerMode::Low)
        );
        assert_eq!(
            parse_pmset_power_mode(" powermode            2\n"),
            Some(PowerMode::High)
        );
    }

    #[test]
    fn parses_the_pmset_lowpowermode_key() {
        // Older macOS prints `lowpowermode` (0 or 1), with no High Power Mode.
        let legacy = "System-wide power settings:\nCurrently in use:\n standby              1\n lowpowermode         1\n";
        assert_eq!(parse_pmset_power_mode(legacy), Some(PowerMode::Low));
        assert_eq!(
            parse_pmset_power_mode(" lowpowermode         0\n"),
            Some(PowerMode::Automatic)
        );
    }

    #[test]
    fn unknown_power_mode_values_are_not_captured() {
        for output in [
            " powermode            3\n",
            " powermode            7\n",
            " powermode            -1\n",
            " powermode            high\n",
            " powermode\n",
            " lowpowermode         2\n",
            " lowpowermode         yes\n",
            " lowpowermode\n",
            " standby 1\n",
            "",
        ] {
            assert_eq!(parse_pmset_power_mode(output), None, "{output:?}");
        }
    }

    #[test]
    fn power_mode_round_trips_as_snake_case() {
        for (mode, name) in [
            (PowerMode::Automatic, "automatic"),
            (PowerMode::Low, "low"),
            (PowerMode::High, "high"),
        ] {
            let json = serde_json::to_value(mode).unwrap();
            assert_eq!(json, serde_json::json!(name));
            assert_eq!(serde_json::from_value::<PowerMode>(json).unwrap(), mode);
        }
        assert!(serde_json::from_str::<PowerMode>("\"High\"").is_err());
        assert!(serde_json::from_str::<PowerMode>("\"low_power\"").is_err());
    }

    #[test]
    fn parses_load_averages_from_macos_and_linux() {
        assert_eq!(
            parse_load_average_milli("{ 2.10 1.95 1.80 }\n"),
            Some(2_100)
        );
        assert_eq!(
            parse_load_average_milli("0.52 0.58 0.59 1/1234 5678\n"),
            Some(520)
        );
        assert_eq!(parse_load_average_milli("n/a"), None);
    }

    #[test]
    fn conditions_round_trip_with_explicit_absences() {
        let conditions = RunConditions {
            scale_factor_milli: Metric::Measured(2_000),
            present_mode: Metric::NotCaptured(NotCapturedReason::OffscreenDriver),
            refresh_period_ns: Metric::NotCaptured(NotCapturedReason::OffscreenDriver),
            power_source: Metric::Measured(PowerSource::Ac),
            power_mode: Metric::Measured(PowerMode::High),
            load_average_1m_milli: Metric::Measured(1_250),
        };
        let json = serde_json::to_value(&conditions).unwrap();
        assert_eq!(json["power_source"], serde_json::json!({"measured": "ac"}));
        assert_eq!(json["power_mode"], serde_json::json!({"measured": "high"}));
        let parsed: RunConditions = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, conditions);
    }

    #[test]
    fn conditions_reject_the_boolean_low_power_mode_key() {
        let mut value = serde_json::to_value(RunConditions {
            scale_factor_milli: Metric::Measured(2_000),
            present_mode: Metric::NotCaptured(NotCapturedReason::OffscreenDriver),
            refresh_period_ns: Metric::NotCaptured(NotCapturedReason::OffscreenDriver),
            power_source: Metric::Measured(PowerSource::Ac),
            power_mode: Metric::Measured(PowerMode::Automatic),
            load_average_1m_milli: Metric::Measured(1_250),
        })
        .unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("power_mode");
        object.insert(
            "low_power_mode".to_owned(),
            serde_json::json!({"measured": false}),
        );
        assert!(serde_json::from_value::<RunConditions>(value).is_err());
    }

    #[test]
    fn detect_keeps_the_callers_driver_fields() {
        let conditions = RunConditions::detect(
            Metric::Measured(1_000),
            Metric::Measured(PresentModeName::Immediate),
            Metric::Measured(8_333_333),
        );
        assert_eq!(conditions.scale_factor_milli, Metric::Measured(1_000));
        assert_eq!(
            conditions.present_mode,
            Metric::Measured(PresentModeName::Immediate)
        );
        assert_eq!(conditions.refresh_period_ns, Metric::Measured(8_333_333));
    }
}
