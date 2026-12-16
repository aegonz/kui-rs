//! The locale settings probe (roadmap 1.9): prints the current locale's
//! facts, then each locale, time-zone, day, clock, sleep and wake
//! notification as it arrives, with what a re-read of the facts changed, so
//! a person toggling Language & Region settings sees which toggles post
//! which notification and what each one changes.
//!
//! ```text
//! cargo run -p kui-host --example locale_probe [-- <seconds> | --once | --time-cold | --time-cold-check]
//! ```
//!
//! It runs the main run loop for `<seconds>` by the wall clock (150 by
//! default), then prints how many of each notification came; `--once`
//! prints the facts and the warm read times and exits; `--time-cold` times
//! a fresh process's first raw read, and `--time-cold-check` its first
//! checked read (`read_locale`: the raw facts, the OS's sample output and
//! the self-check), as a reader thread's start read does. Each line starts with the wall-clock
//! time in UTC and the seconds since the process started; that count stops
//! while the Mac sleeps, the wall clock does not.
//!
//! Opens no window and changes no setting. It prints the main bundle's
//! preferred and development localizations beside the locale, since an
//! app's locale may take its language from them: run unbundled, the binary
//! has none of its own; copied into a bundle with only an English
//! localization, it reads as such an app does. macOS reads `-Key value`
//! arguments as settings for that one process only, so a German user of
//! such an app is one run, with no setting changed:
//!
//! ```text
//! locale_probe --once -AppleLanguages '(de-DE)' -AppleLocale de_DE
//! ```
//!
//! `id = de_DE` there is the user's locale as it is; `id = en_DE`, the
//! app's language with the user's region.
//!
//! Overnight, for the day change after a sleep across midnight: run
//! `locale_probe 43200 >> overnight.log` before bed and close the lid past
//! midnight. A wake keeps the probe listening 10 s more, and so does a
//! deadline that passed while the Mac slept, so a day-change notification
//! that follows the wake is still logged; the stamps show the sleep and
//! the midnight it crossed.

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("locale_probe reads macOS's formatters: macOS only");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::fmt::Display;
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    use block2_06::RcBlock;
    use kui_host::app::locale_source::{
        os_version, read_goldens, read_locale, read_probes, read_raw,
    };
    use kui_locale::NumberStyle;
    use objc2_app_kit_03::{
        NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
    };
    use objc2_foundation_03::{
        NSArray, NSBundle, NSCalendarDayChangedNotification, NSCurrentLocaleDidChangeNotification,
        NSDate, NSLocale, NSNotification, NSNotificationCenter, NSNotificationName,
        NSOperationQueue, NSRunLoop, NSString, NSSystemClockDidChangeNotification,
        NSSystemTimeZoneDidChangeNotification, NSTimeZone,
    };

    /// How long the probe keeps listening after a wake, or after a deadline
    /// that passed during a sleep: long enough for the day-change post that
    /// follows a wake past midnight.
    const AFTER_WAKE: f64 = 10.0;

    /// Seconds since 1970 by the wall clock, which runs on through a sleep.
    fn wall() -> f64 {
        (SystemTime::now().duration_since(UNIX_EPOCH)).map_or(0.0, |d| d.as_secs_f64())
    }

    /// A wall-clock time in UTC, `2026-12-10 05:12:33Z`.
    fn utc(seconds: f64) -> String {
        let whole = seconds.floor() as i64;
        let (days, time) = (whole.div_euclid(86_400), whole.rem_euclid(86_400));
        // Civil from days (H. Hinnant): years from March.
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let day_of_era = shifted - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_from_march = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
        let month = if month_from_march < 10 {
            month_from_march + 3
        } else {
            month_from_march - 9
        };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        format!(
            "{year}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
            time / 3_600,
            time / 60 % 60,
            time % 60
        )
    }

    /// `text` from its UTF-16 units, each lone surrogate as U+FFFD: objc2's
    /// conversion (`to_string`) slices the NULL `UTF8String` of a string with
    /// no UTF-8 form, an abort in a dev build (kui-host reads its own through
    /// `ns_string::utf8_of`, which an example cannot call; F-767). The strings
    /// here are short: one message a unit is cheap.
    fn lossy(text: &NSString) -> String {
        let units: Vec<u16> = (0..text.length())
            .map(|at| text.characterAtIndex(at))
            .collect();
        String::from_utf16_lossy(&units)
    }

    /// One line of the log: the wall-clock time, the seconds since `start`,
    /// then `text`.
    fn say(start: Instant, text: impl Display) {
        println!(
            "{}  {:8.3}  {text}",
            utc(wall()),
            start.elapsed().as_secs_f64()
        );
    }

    /// The facts a settings change may move, by name: the raw facts' marks,
    /// patterns and words, a few of the OS's outputs and its answers.
    fn summary() -> BTreeMap<String, String> {
        let raw = read_raw(None);
        let mut out = BTreeMap::new();
        let mut put = |key: &str, value: String| {
            out.insert(key.to_owned(), value);
        };
        // The cached system zone, read again: a change notification may
        // have come.
        NSTimeZone::resetSystemTimeZone();
        let zone = NSTimeZone::localTimeZone();
        put(
            "time_zone",
            format!("{} {}", lossy(&zone.name()), zone.secondsFromGMT()),
        );
        put("id", raw.id.clone());
        put("language", raw.language.clone());
        put("region", raw.region.clone());
        put("calendar", raw.calendar.clone());
        put("currency", raw.currency.clone());
        put("decimal", format!("{:?}", raw.decimal));
        put("grouping", format!("{:?}", raw.grouping));
        put("currency_decimal", format!("{:?}", raw.currency_decimal));
        put("currency_grouping", format!("{:?}", raw.currency_grouping));
        put("minimum_grouping", raw.minimum_grouping_digits.to_string());
        put("digits", raw.digits.concat());
        put("minus", format!("{:?}", raw.minus));
        put("first_weekday", raw.first_weekday.to_string());
        put(
            "min_days_in_first_week",
            raw.min_days_in_first_week.to_string(),
        );
        for (style, facts) in NumberStyle::ALL.iter().zip(&raw.styles) {
            put(
                &format!("format.{}", style.key()),
                format!(
                    "{:?} ; {:?} ; groups {} {}",
                    facts.positive_format,
                    facts.negative_format,
                    facts.grouping_size,
                    facts.secondary_grouping_size
                ),
            );
        }
        for (form, pattern) in &raw.patterns {
            put(&format!("pattern.{form}"), format!("{pattern:?}"));
        }
        put("am_pm", format!("{:?} {:?}", raw.am, raw.pm));
        put("month.1", raw.months.first().cloned().unwrap_or_default());
        for (days, words) in &raw.relative_named {
            put(&format!("relative.{days}"), words.clone());
        }
        for (skeleton, outputs) in &raw.ranges {
            put(&format!("range.{skeleton}"), format!("{outputs:?}"));
        }
        let goldens: BTreeMap<String, String> = read_goldens(None).into_iter().collect();
        for key in [
            "decimal.5",
            "decimal.6",
            "percent.1",
            "accounting.USD.2",
            "date.short.0",
            "date.medium.0",
            "time.short.1",
            "tpl.jm.1",
        ] {
            put(
                &format!("os.{key}"),
                format!("{:?}", goldens.get(key).cloned().unwrap_or_default()),
            );
        }
        for (key, value) in read_probes(None) {
            if key.starts_with("template_api.j")
                || key.starts_with("rounded_zero")
                || key.starts_with("currency_default.positive")
            {
                put(&format!("probe.{key}"), format!("{value:?}"));
            }
        }
        out
    }

    /// Each read's time, for the reader thread's budget: the first
    /// `read_raw` in this process was inside `summary`, so these are warm
    /// reads; a cold one is the first line of a fresh process
    /// (`--time-cold`).
    fn timings(start: Instant) {
        let ms = |f: &dyn Fn()| {
            let at = Instant::now();
            f();
            at.elapsed().as_secs_f64() * 1e3
        };
        let raw = ms(&|| drop(read_raw(None)));
        let goldens = ms(&|| drop(read_goldens(None)));
        let probes = ms(&|| drop(read_probes(None)));
        say(
            start,
            format_args!(
                "time.warm read_raw {raw:.2} ms, read_goldens {goldens:.2} ms, read_probes {probes:.2} ms"
            ),
        );
    }

    fn print_all(start: Instant, facts: &BTreeMap<String, String>) {
        for (key, value) in facts {
            say(start, format_args!("{key} = {value}"));
        }
    }

    /// What the process's locale is read from: the OS, the time zone, the
    /// languages and the main bundle's localizations.
    fn print_context(start: Instant) {
        say(start, format_args!("os = {}", os_version()));
        let zone = NSTimeZone::localTimeZone();
        let offset = zone.secondsFromGMT();
        let (sign, offset) = (if offset < 0 { '-' } else { '+' }, offset.unsigned_abs());
        say(
            start,
            format_args!(
                "time_zone = {} (UTC{sign}{:02}:{:02})",
                lossy(&zone.name()),
                offset / 3_600,
                offset / 60 % 60
            ),
        );
        let auto = lossy(&NSLocale::autoupdatingCurrentLocale().localeIdentifier());
        say(start, format_args!("autoupdating_locale = {auto}"));
        let words =
            |list: &NSArray<NSString>| list.iter().map(|l| lossy(&l)).collect::<Vec<_>>().join(" ");
        say(
            start,
            format_args!(
                "preferred_languages = {}",
                words(&NSLocale::preferredLanguages())
            ),
        );
        let bundle = NSBundle::mainBundle();
        say(
            start,
            format_args!(
                "bundle.preferred_localizations = {}",
                words(&bundle.preferredLocalizations())
            ),
        );
        say(
            start,
            format_args!(
                "bundle.development_localization = {}",
                bundle
                    .developmentLocalization()
                    .map_or_else(|| "(none)".to_owned(), |l| lossy(&l))
            ),
        );
    }

    /// `--time-cold` and `--time-cold-check`: a fresh process's first read
    /// and the same read again, printed; whether `mode` was one of them.
    fn time_cold(start: Instant, mode: &str) -> bool {
        if mode == "--time-cold" {
            // The process's first read, then the same read again.
            let cold = Instant::now();
            drop(read_raw(None));
            let cold = cold.elapsed().as_secs_f64() * 1e3;
            let warm = Instant::now();
            drop(read_raw(None));
            let warm = warm.elapsed().as_secs_f64() * 1e3;
            say(
                start,
                format_args!("time.cold read_raw {cold:.2} ms, then {warm:.2} ms"),
            );
            return true;
        }
        if mode == "--time-cold-check" {
            let cold = Instant::now();
            let read = read_locale(None);
            let cold = cold.elapsed().as_secs_f64() * 1e3;
            let warm = Instant::now();
            drop(read_locale(None));
            let warm = warm.elapsed().as_secs_f64() * 1e3;
            let fallbacks: Vec<&str> = read.fallbacks.names().collect();
            say(
                start,
                format_args!(
                    "time.cold read_locale {cold:.2} ms, then {warm:.2} ms (id {}, calendar {}, fallbacks [{}])",
                    read.locale.id(),
                    read.calendar,
                    fallbacks.join(", ")
                ),
            );
            return true;
        }
        false
    }

    pub fn main() {
        let start = Instant::now();
        if time_cold(start, &std::env::args().nth(1).unwrap_or_default()) {
            return;
        }
        let once = std::env::args().nth(1).is_some_and(|a| a == "--once");
        let seconds: f64 = (std::env::args().nth(1))
            .filter(|_| !once)
            .and_then(|a| a.parse().ok())
            .unwrap_or(150.0);
        print_context(start);
        let facts = Rc::new(RefCell::new(summary()));
        print_all(start, &facts.borrow());
        if once {
            timings(start);
            return;
        }

        let counts: Rc<RefCell<BTreeMap<String, u32>>> = Rc::default();
        let queue = NSOperationQueue::mainQueue();
        let mut observers = Vec::new();
        // The run's end by the wall clock; a wake may move it later.
        let deadline = Rc::new(Cell::new(wall() + seconds));
        // SAFETY: each name is an immutable Foundation or AppKit static.
        // Each is (name, on the workspace's center, re-read, a wake).
        let names: [(&NSNotificationName, bool, bool, bool); 6] = unsafe {
            [
                (NSCurrentLocaleDidChangeNotification, false, true, false),
                (NSSystemTimeZoneDidChangeNotification, false, true, false),
                (NSCalendarDayChangedNotification, false, true, false),
                (NSSystemClockDidChangeNotification, false, true, false),
                (NSWorkspaceWillSleepNotification, true, false, false),
                (NSWorkspaceDidWakeNotification, true, true, true),
            ]
        };
        for (name, workspace, reread, wake) in names {
            let label = lossy(name);
            let facts = Rc::clone(&facts);
            let counts = Rc::clone(&counts);
            let deadline = Rc::clone(&deadline);
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                *counts.borrow_mut().entry(label.clone()).or_default() += 1;
                say(start, format_args!("NOTIFICATION {label}"));
                if wake {
                    deadline.set(deadline.get().max(wall() + AFTER_WAKE));
                }
                if reread {
                    let now = summary();
                    let mut old = facts.borrow_mut();
                    let mut changed = 0;
                    for (key, value) in &now {
                        let before = old.get(key).map_or("(none)", String::as_str);
                        if before != value {
                            say(start, format_args!("  {key}: {before} -> {value}"));
                            changed += 1;
                        }
                    }
                    say(start, format_args!("  re-read: {changed} changed"));
                    *old = now;
                }
            });
            let center = if workspace {
                NSWorkspace::sharedWorkspace().notificationCenter()
            } else {
                NSNotificationCenter::defaultCenter()
            };
            // SAFETY: the block runs on the main queue, which this thread's
            // run loop serves; the center copies it, and the observer is
            // removed below before the block's captures go away.
            let observer = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(name),
                    None,
                    Some(&queue),
                    &block,
                )
            };
            observers.push((center, observer));
        }
        say(start, format_args!("listening for {seconds} s"));
        let mut slept_past = false;
        loop {
            let until = deadline.get();
            NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSince1970(until));
            let now = wall();
            if now < deadline.get() {
                // A wake moved the end.
                continue;
            }
            // The run loop's wait counts no sleep: an end far past the
            // deadline means it passed while the Mac slept.
            if !slept_past && now - until > 2.0 {
                slept_past = true;
                deadline.set(now + AFTER_WAKE);
                say(
                    start,
                    format_args!(
                        "the deadline passed during a sleep: listening {AFTER_WAKE} s more"
                    ),
                );
                continue;
            }
            break;
        }
        for (center, observer) in observers {
            // SAFETY: `observer` is the token this center returned.
            unsafe { center.removeObserver(observer.as_ref()) };
        }
        say(
            start,
            format_args!("done; notifications: {:?}", counts.borrow()),
        );
    }
}
