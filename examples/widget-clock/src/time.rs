use std::sync::LazyLock;
use std::time::Duration;

use jiff::{
    Timestamp,
    fmt::strtime::BrokenDownTime,
    tz::{TimeZone, TimeZoneDatabase},
};

static TIME_ZONE_DATABASE: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

pub(crate) fn bundled_time_zone(name: &str) -> Result<TimeZone, jiff::Error> {
    TIME_ZONE_DATABASE.get(name)
}

pub(crate) fn format_time_at(
    timestamp: Timestamp,
    timezone: &TimeZone,
    pattern: &str,
) -> Result<String, jiff::Error> {
    const SECOND: i128 = 1_000_000_000;

    // Jiff's TZif lookup drops subseconds by truncating toward zero. Derive
    // timezone fields at the Euclidean-floored second, then restore the
    // instant's original within-second fraction for civil directives.
    let seconds = timestamp.as_nanosecond().div_euclid(SECOND);
    let seconds = i64::try_from(seconds).expect("Jiff timestamp seconds fit i64");
    let floored = Timestamp::from_second(seconds)?;
    let zoned = floored.to_zoned(timezone.clone());
    let mut broken_down = BrokenDownTime::from(&zoned);
    let subsecond = timestamp.as_nanosecond().rem_euclid(SECOND);
    let subsecond = i32::try_from(subsecond).expect("Jiff timestamp subsecond fits i32");
    broken_down
        .set_subsec_nanosecond(Some(subsecond))
        .expect("Euclidean nanosecond remainder is a valid Jiff subsecond");
    jiff::fmt::strtime::format(pattern, broken_down)
}

pub(crate) fn duration_until_next_second(timestamp: Timestamp) -> Duration {
    const SECOND: i128 = 1_000_000_000;

    let elapsed = timestamp.as_nanosecond().rem_euclid(SECOND);
    let remaining = if elapsed == 0 {
        SECOND
    } else {
        SECOND - elapsed
    };
    Duration::from_nanos(u64::try_from(remaining).unwrap())
}

pub(crate) fn next_second_deadline(
    timestamp: Timestamp,
    captured_at: tokio::time::Instant,
) -> tokio::time::Instant {
    captured_at + duration_until_next_second(timestamp)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::{Timestamp, tz::TimeZone};

    use super::{
        bundled_time_zone, duration_until_next_second, format_time_at, next_second_deadline,
    };

    #[test]
    fn bundled_database_and_fixed_instants_drive_formatting() {
        let zone = bundled_time_zone("america/NEW_YORK").unwrap();
        assert_eq!(zone.iana_name(), Some("America/New_York"));
        let summer: Timestamp = "2024-07-15T20:24:59Z".parse().unwrap();
        assert_eq!(
            format_time_at(summer, &zone, "%I:%M:%S %p").unwrap(),
            "04:24:59 PM"
        );
        assert_eq!(format_time_at(summer, &zone, "%H:%M").unwrap(), "16:24");
    }

    #[test]
    fn fold_instants_display_their_known_offsets() {
        let zone = bundled_time_zone("America/New_York").unwrap();
        let edt: Timestamp = "2024-11-03T05:30:00Z".parse().unwrap();
        let est: Timestamp = "2024-11-03T06:30:00Z".parse().unwrap();
        assert_eq!(format_time_at(edt, &zone, "%H:%M %Z").unwrap(), "01:30 EDT");
        assert_eq!(format_time_at(est, &zone, "%H:%M %Z").unwrap(), "01:30 EST");
    }

    #[test]
    fn zoned_formatting_floors_pre_epoch_fractional_transition_lookups() {
        let transition = "1883-11-18T17:00:00Z".parse::<Timestamp>().unwrap();
        let before = Timestamp::from_nanosecond(transition.as_nanosecond() - 1).unwrap();
        let new_york = bundled_time_zone("America/New_York").unwrap();

        assert_eq!(
            format_time_at(before, &new_york, "%Y-%m-%d %H:%M:%S%.9f").unwrap(),
            "1883-11-18 12:03:57.999999999"
        );
        assert_eq!(
            format_time_at(before, &new_york, "%z %:z %Z %Q %s").unwrap(),
            "-045602 -04:56:02 LMT America/New_York -2717650801"
        );
        assert_eq!(
            format_time_at(
                transition,
                &new_york,
                "%Y-%m-%d %H:%M:%S%.9f %z %:z %Z %Q %s"
            )
            .unwrap(),
            "1883-11-18 12:00:00.000000000 -0500 -05:00 EST America/New_York -2717650800"
        );
    }

    #[test]
    fn invalid_pattern_and_second_boundaries_are_explicit() {
        assert!(format_time_at(Timestamp::UNIX_EPOCH, &TimeZone::UTC, "%").is_err());
        assert_eq!(
            duration_until_next_second(Timestamp::new(1, 250_000_000).unwrap()),
            Duration::from_millis(750),
        );
        assert_eq!(
            duration_until_next_second(Timestamp::new(1, 999_999_999).unwrap()),
            Duration::from_nanos(1),
        );
        assert_eq!(
            duration_until_next_second(Timestamp::new(-1, 250_000_000).unwrap()),
            Duration::from_millis(750),
        );
    }

    #[test]
    fn work_after_capture_does_not_shift_next_second_deadline() {
        let timestamp = Timestamp::new(1, 250_000_000).unwrap();
        let captured_at = tokio::time::Instant::now();

        let deadline = next_second_deadline(timestamp, captured_at);
        let after_format_publish_and_redraw = captured_at + Duration::from_millis(900);

        assert_eq!(deadline, captured_at + Duration::from_millis(750));
        assert!(deadline < after_format_publish_and_redraw);
    }
}
