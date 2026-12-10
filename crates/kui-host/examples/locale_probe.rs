//! The locale settings probe (roadmap 1.9): prints the current locale's
//! facts, then each locale, time-zone, day, clock, sleep and wake
//! notification as it arrives, with what a re-read of the facts changed, so
//! a person toggling Language & Region settings sees which toggles post
//! which notification and what each one changes.
//!
//! ```text
//! cargo run -p kui-host --example locale_probe [-- <seconds> | --once | --time-cold]
//! ```
//!
//! It runs the main run loop for `<seconds>` (150 by default), then prints
//! how many of each notification came; `--once` prints the facts and the
//! warm read times and exits; `--time-cold` times a fresh process's first
//! raw read.
//! Opens no window: an unbundled binary, so `currentLocale` is the one an
//! app with no localization of its own gets. Each line starts with the
//! seconds since it started.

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
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::time::Instant;

    use block2_06::RcBlock;
    use kui_host::app::locale_source::{os_version, read_goldens, read_probes, read_raw};
    use kui_locale::NumberStyle;
    use objc2_app_kit_03::{
        NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
    };
    use objc2_foundation_03::{
        NSCalendarDayChangedNotification, NSCurrentLocaleDidChangeNotification, NSDate, NSLocale,
        NSNotification, NSNotificationCenter, NSNotificationName, NSOperationQueue, NSRunLoop,
        NSSystemClockDidChangeNotification, NSSystemTimeZoneDidChangeNotification,
    };

    /// The facts a settings change may move, by name: the raw facts' marks,
    /// patterns and words, a few of the OS's outputs and its answers.
    fn summary() -> BTreeMap<String, String> {
        let raw = read_raw(None);
        let mut out = BTreeMap::new();
        let mut put = |key: &str, value: String| {
            out.insert(key.to_owned(), value);
        };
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
    fn timings() {
        let ms = |f: &dyn Fn()| {
            let at = Instant::now();
            f();
            at.elapsed().as_secs_f64() * 1e3
        };
        let raw = ms(&|| drop(read_raw(None)));
        let goldens = ms(&|| drop(read_goldens(None)));
        let probes = ms(&|| drop(read_probes(None)));
        println!(
            "time.warm read_raw {raw:.2} ms, read_goldens {goldens:.2} ms, read_probes {probes:.2} ms"
        );
    }

    fn print_all(at: f64, facts: &BTreeMap<String, String>) {
        for (key, value) in facts {
            println!("{at:8.3}  {key} = {value}");
        }
    }

    pub fn main() {
        let start = Instant::now();
        if std::env::args().nth(1).is_some_and(|a| a == "--time-cold") {
            // The process's first read, then the same read again.
            let cold = Instant::now();
            drop(read_raw(None));
            let cold = cold.elapsed().as_secs_f64() * 1e3;
            let warm = Instant::now();
            drop(read_raw(None));
            let warm = warm.elapsed().as_secs_f64() * 1e3;
            println!("time.cold read_raw {cold:.2} ms, then {warm:.2} ms");
            return;
        }
        let once = std::env::args().nth(1).is_some_and(|a| a == "--once");
        let seconds: f64 = (std::env::args().nth(1))
            .filter(|_| !once)
            .and_then(|a| a.parse().ok())
            .unwrap_or(150.0);
        println!("{:8.3}  os = {}", 0.0, os_version());
        let auto = NSLocale::autoupdatingCurrentLocale().localeIdentifier();
        println!("{:8.3}  autoupdating_locale = {auto}", 0.0);
        let languages: Vec<String> = NSLocale::preferredLanguages()
            .iter()
            .map(|l| l.to_string())
            .collect();
        println!("{:8.3}  preferred_languages = {}", 0.0, languages.join(" "));
        let facts = Rc::new(RefCell::new(summary()));
        print_all(start.elapsed().as_secs_f64(), &facts.borrow());
        if once {
            timings();
            return;
        }

        let counts: Rc<RefCell<BTreeMap<String, u32>>> = Rc::default();
        let queue = NSOperationQueue::mainQueue();
        let mut observers = Vec::new();
        // SAFETY: each name is an immutable Foundation or AppKit static.
        let names: [(&NSNotificationName, bool, bool); 6] = unsafe {
            [
                (NSCurrentLocaleDidChangeNotification, false, true),
                (NSSystemTimeZoneDidChangeNotification, false, true),
                (NSCalendarDayChangedNotification, false, true),
                (NSSystemClockDidChangeNotification, false, true),
                (NSWorkspaceWillSleepNotification, true, false),
                (NSWorkspaceDidWakeNotification, true, true),
            ]
        };
        for (name, workspace, reread) in names {
            let label = name.to_string();
            let facts = Rc::clone(&facts);
            let counts = Rc::clone(&counts);
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                let at = start.elapsed().as_secs_f64();
                *counts.borrow_mut().entry(label.clone()).or_default() += 1;
                println!("{at:8.3}  NOTIFICATION {label}");
                if reread {
                    let now = summary();
                    let mut old = facts.borrow_mut();
                    let mut changed = 0;
                    for (key, value) in &now {
                        let before = old.get(key).map_or("(none)", String::as_str);
                        if before != value {
                            println!("{at:8.3}    {key}: {before} -> {value}");
                            changed += 1;
                        }
                    }
                    println!(
                        "{:8.3}    re-read: {changed} changed",
                        start.elapsed().as_secs_f64()
                    );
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
        println!(
            "{:8.3}  listening for {seconds} s",
            start.elapsed().as_secs_f64()
        );
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
        for (center, observer) in observers {
            // SAFETY: `observer` is the token this center returned.
            unsafe { center.removeObserver(observer.as_ref()) };
        }
        println!(
            "{:8.3}  done; notifications: {:?}",
            start.elapsed().as_secs_f64(),
            counts.borrow()
        );
    }
}
