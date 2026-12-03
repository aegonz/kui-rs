//! [`Zone::Local`] is the system's zone, read from `TZ` in a child process
//! (this binary run again on one test, with `TZ` set): a build whose Jiff
//! lacks `tz-system` reads `Etc/Unknown`, shown as UTC, and fails here.
//! [`refresh_local`] reads a changed zone at once, where Jiff alone keeps
//! the old one for five minutes, and [`prewarm`] never overwrites it.

use std::process::Command;

use kui_time::{OffsetCache, TIME_BYTES, TimeFmt, Zone, prewarm, refresh_local};

/// Set in a child: run the child's half.
const CHILD: &str = "KUI_TIME_CHILD";
const NS: i64 = 1_000_000_000;
/// 2026-07-15T20:24:59.250Z.
const JULY: i64 = 1_784_147_099 * NS + 250_000_000;

/// Run this binary's test `name` alone in a child with `TZ=tz`, and return
/// what it printed from each `zone ` on (the harness writes the test's name
/// at the start of the first such line).
fn child(name: &str, tz: &str) -> Vec<String> {
    let out = Command::new(std::env::current_exe().expect("the test binary"))
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env("TZ", tz)
        .output()
        .expect("run the child");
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
/// local time.
fn describe(cache: &mut OffsetCache) -> String {
    let mut out = [0; TIME_BYTES];
    let (len, _) = TimeFmt::COLUMN.write(cache.local_ns(JULY), &mut out);
    let offset = cache.offset_at(JULY);
    format!(
        "zone {} {offset} {}",
        cache.iana_name().unwrap_or("-"),
        std::str::from_utf8(&out[..len]).expect("ASCII")
    )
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
        child("child_local", "America/Los_Angeles"),
        ["zone America/Los_Angeles -25200 13:24:59.250"]
    );
    assert_eq!(
        child("child_local", "Asia/Kolkata"),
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
        child("child_refresh", "America/Los_Angeles"),
        [
            "zone America/Los_Angeles -25200 13:24:59.250",
            "zone Asia/Kolkata 19800 01:54:59.250",
            "zone Asia/Kolkata 19800 01:54:59.250",
        ]
    );
}
