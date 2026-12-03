//! [`Zone::Local`] is the system's zone, read from `TZ` in a child process
//! (this binary run again on one test, with `TZ` set or removed: only the
//! child's environment changes): a build whose Jiff lacks `tz-system` reads
//! `Etc/Unknown`, shown as UTC, and fails here. With `TZ` unset it is the
//! zone `/etc/localtime` names. A cache made before [`prewarm`] resolves
//! the zone itself and keeps it for later caches. [`refresh_local`] reads a
//! changed zone at once, where Jiff alone keeps the old one for five
//! minutes, and [`prewarm`] never overwrites it.

use std::process::Command;

use kui_time::{OffsetCache, TIME_BYTES, TimeFmt, Zone, prewarm, refresh_local};

/// Set in a child: run the child's half.
const CHILD: &str = "KUI_TIME_CHILD";
const NS: i64 = 1_000_000_000;
/// 2026-07-15T20:24:59.250Z.
const JULY: i64 = 1_784_147_099 * NS + 250_000_000;

/// Run this binary's test `name` alone in a child with `TZ=tz` (or with no
/// `TZ` for `None`), and return what it printed from each `zone ` on (the
/// harness writes the test's name at the start of the first such line).
fn child(name: &str, tz: Option<&str>) -> Vec<String> {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1");
    match tz {
        Some(tz) => command.env("TZ", tz),
        None => command.env_remove("TZ"),
    };
    let out = command.output().expect("run the child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "child {name} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<String> = stdout
        .lines()
        .filter_map(|l| l.find("zone ").map(|at| l[at..].to_owned()))
        .collect();
    assert!(!lines.is_empty(), "child {name} printed no zone:\n{stdout}");
    lines
}

/// One line: the zone's name, its offset at [`JULY`] and that instant's
/// local time, and ` (unknown)` for Jiff's unknown zone.
fn describe(cache: &mut OffsetCache) -> String {
    let offset = cache.offset_at(JULY);
    let unknown = if cache.is_unknown() { " (unknown)" } else { "" };
    format!(
        "zone {} {offset} {}{unknown}",
        cache.iana_name().unwrap_or("-"),
        july_at(offset)
    )
}

/// [`JULY`]'s local time at `offset` seconds east of UTC.
fn july_at(offset: i32) -> String {
    let mut out = [0; TIME_BYTES];
    let (len, _) = TimeFmt::COLUMN.write(JULY + i64::from(offset) * NS, &mut out);
    std::str::from_utf8(&out[..len]).expect("ASCII").to_owned()
}

/// The zone `/etc/localtime` names, when it is a link into a `zoneinfo`
/// folder: the link's target after `zoneinfo/`.
fn linked_zone() -> Option<String> {
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let target = target.to_str()?;
    let at = target.rfind("zoneinfo/")? + "zoneinfo/".len();
    Some(target[at..].to_owned())
}

/// Run the child's half only in a child.
fn in_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

#[test]
fn child_local() {
    if !in_child() {
        return;
    }
    prewarm();
    println!("{}", describe(&mut OffsetCache::new(Zone::Local)));
}

/// A cache made before any prewarm: it resolves the zone and stores it, so
/// a prewarm after the zone changed keeps the first.
#[test]
fn child_early() {
    if !in_child() {
        return;
    }
    println!("{}", describe(&mut OffsetCache::new(Zone::Local)));
    // SAFETY: this child runs this one test on one thread, and nothing
    // else reads the environment meanwhile.
    unsafe { std::env::set_var("TZ", "Asia/Kolkata") };
    jiff::tz::reset_system_time_zone_cache();
    prewarm();
    println!("{}", describe(&mut OffsetCache::new(Zone::Local)));
}

#[test]
fn child_refresh() {
    if !in_child() {
        return;
    }
    prewarm();
    println!("{}", describe(&mut OffsetCache::new(Zone::Local)));
    // SAFETY: this child runs this one test on one thread, and nothing
    // else reads the environment meanwhile.
    unsafe { std::env::set_var("TZ", "Asia/Kolkata") };
    refresh_local();
    println!("{}", describe(&mut OffsetCache::new(Zone::Local)));
    // Back to the first zone, with Jiff's own cache dropped, so a prewarm
    // would read it: it does not overwrite the refresh.
    // SAFETY: as above.
    unsafe { std::env::set_var("TZ", "America/Los_Angeles") };
    jiff::tz::reset_system_time_zone_cache();
    prewarm();
    println!("{}", describe(&mut OffsetCache::new(Zone::Local)));
}

/// `TZ` names the zone; the local time is byte-exact. The control: New
/// York in the same child format differs.
#[test]
fn local_follows_tz() {
    if in_child() {
        return;
    }
    assert_eq!(
        child("child_local", Some("America/Los_Angeles")),
        ["zone America/Los_Angeles -25200 13:24:59.250"]
    );
    assert_eq!(
        child("child_local", Some("Asia/Kolkata")),
        ["zone Asia/Kolkata 19800 01:54:59.250"]
    );
    assert_eq!(
        describe(&mut OffsetCache::new(Zone::NewYork)),
        "zone America/New_York -14400 16:24:59.250"
    );
}

/// Jiff names the system zone through its global database, which is the
/// bundle only while Jiff's `tzdb-zoneinfo` feature is off (the workspace
/// entry): with it, `Zone::Local` would read the machine's files while
/// `Zone::NewYork` reads the bundle.
#[test]
fn the_system_zone_is_named_through_the_bundle() {
    let db = format!("{:?}", jiff::tz::db());
    assert!(db.contains("Bundled"), "{db}");
}

/// After the zone changes, `refresh_local` gives the next cache the new
/// zone at once; a later `prewarm` leaves it.
#[test]
fn refresh_reads_a_changed_zone() {
    if in_child() {
        return;
    }
    assert_eq!(
        child("child_refresh", Some("America/Los_Angeles")),
        [
            "zone America/Los_Angeles -25200 13:24:59.250",
            "zone Asia/Kolkata 19800 01:54:59.250",
            "zone Asia/Kolkata 19800 01:54:59.250",
        ]
    );
}

/// With `TZ` unset (an app launched from the Finder), the zone is the one
/// `/etc/localtime` names, read through the bundle: the name, its offset
/// at [`JULY`] and the local time all match. A name the bundle lacks is
/// read from the file itself, with no name. On macOS `/etc/localtime` is
/// always such a link, so a missing one fails; elsewhere a machine whose
/// `/etc/localtime` is no link into a `zoneinfo` folder cannot say which
/// zone is right, and the run passes with an `INCONCLUSIVE: ` line. A
/// machine linked to UTC ([`reads_as_utc`]) prints that line too, then
/// compares: a run that ignored the link and read UTC (as an empty `TZ`
/// does) prints the same line there, so the run cannot tell the two apart.
#[test]
fn an_unset_tz_reads_the_zone_etc_localtime_names() {
    if in_child() {
        return;
    }
    let Some(name) = linked_zone() else {
        no_link();
        return;
    };
    if let Some(note) = utc_note(&name) {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), "{note}");
    }
    let july = jiff::Timestamp::from_nanosecond(i128::from(JULY)).expect("in range");
    let expected = match jiff::tz::TimeZoneDatabase::bundled().get(&name) {
        Ok(tz) => {
            let offset = tz.to_offset(july).seconds();
            // The bundle's spelling, as the child prints it (`utc` reads
            // as `UTC`).
            let shown = tz.iana_name().unwrap_or(name.as_str());
            format!("zone {shown} {offset} {}", july_at(offset))
        }
        Err(_) => {
            let file = std::fs::read("/etc/localtime").expect("read /etc/localtime");
            let tz = jiff::tz::TimeZone::tzif(&name, &file).expect("a TZif file");
            let offset = tz.to_offset(july).seconds();
            format!("zone - {offset} {}", july_at(offset))
        }
    };
    assert_eq!(child("child_local", None), [expected]);
}

/// Whether the zone `name` reads as UTC: its name is UTC in any case, or
/// the bundle gives `TimeZone::UTC` for it. A run that ignores the link
/// and reads UTC (as an empty `TZ` does) prints the same line, name and
/// offset.
fn reads_as_utc(name: &str) -> bool {
    name.eq_ignore_ascii_case("UTC")
        || (jiff::tz::TimeZoneDatabase::bundled().get(name))
            .is_ok_and(|tz| tz == jiff::tz::TimeZone::UTC)
}

/// The `INCONCLUSIVE: ` line [`an_unset_tz_reads_the_zone_etc_localtime_names`]
/// prints when `/etc/localtime` names `name` and it reads as UTC; `None`
/// otherwise.
fn utc_note(name: &str) -> Option<String> {
    reads_as_utc(name).then(|| {
        format!(
            "INCONCLUSIVE: an_unset_tz_reads_the_zone_etc_localtime_names: /etc/localtime \
             names {name}, which reads as UTC, as a run that ignored it and read UTC would, \
             so this run cannot tell the two apart"
        )
    })
}

/// A link to UTC, in any case, reads as UTC, so the test above prints its
/// `INCONCLUSIVE: ` line on it. Any other name does not: a zone with an
/// offset of its own, and `Etc/UTC`, whose line names it where a run that
/// read UTC names `UTC`.
#[test]
fn a_utc_link_reads_as_utc() {
    for name in ["UTC", "utc", "Utc"] {
        assert!(reads_as_utc(name), "{name}");
        let note = utc_note(name).expect("a note");
        assert!(
            note.starts_with("INCONCLUSIVE: an_unset_tz_reads_the_zone_etc_localtime_names: "),
            "{note}"
        );
    }
    for name in ["America/New_York", "Asia/Kolkata", "Etc/GMT+5", "Etc/UTC"] {
        assert!(!reads_as_utc(name), "{name}");
        assert_eq!(utc_note(name), None, "{name}");
    }
}

/// `/etc/localtime` is no link into a `zoneinfo` folder: a failure on
/// macOS, where it always is one; elsewhere an `INCONCLUSIVE: ` line.
fn no_link() {
    #[cfg(target_os = "macos")]
    panic!("/etc/localtime is no link into a zoneinfo folder");
    #[cfg(not(target_os = "macos"))]
    {
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr().lock(),
            "INCONCLUSIVE: an_unset_tz_reads_the_zone_etc_localtime_names: /etc/localtime is \
             no link into a zoneinfo folder, so the zone it names is not known"
        );
    }
}

/// A cache made before the prewarm reads the zone itself: Los Angeles, not
/// UTC. It stores what it read: after `TZ` changes (and Jiff's own cache is
/// dropped), a prewarm leaves it, and the next cache reads it too.
#[test]
fn a_cache_before_the_prewarm_resolves_and_keeps_the_zone() {
    if in_child() {
        return;
    }
    assert_eq!(
        child("child_early", Some("America/Los_Angeles")),
        [
            "zone America/Los_Angeles -25200 13:24:59.250",
            "zone America/Los_Angeles -25200 13:24:59.250",
        ]
    );
}

/// A `TZ` that Jiff cannot resolve gives the unknown zone, read as UTC,
/// and the cache says so.
#[test]
fn an_unresolvable_tz_reads_as_utc_and_says_so() {
    if in_child() {
        return;
    }
    assert_eq!(
        child("child_local", Some("Not/A_Zone")),
        ["zone - 0 20:24:59.250 (unknown)"]
    );
}
