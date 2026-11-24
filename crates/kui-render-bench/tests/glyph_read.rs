//! The glyph read's record math (`first_light::glyph_read`), on hand-built
//! frames: the classes, the paced miss events, the timeout path, the
//! echo's glass and the refusals. Each rule has a case that must differ.

use kui_render::{GlyphStats, LockWaits};
use kui_render_bench::first_light::glyph_read::{
    Class, Echo, EchoKind, GlyphFrame, GlyphSummary, wait_bucket,
};
use kui_render_bench::first_light::record::{FrameRecord, OPENING_FRAMES};

const MS: u64 = 1_000_000;
const WAIT: u64 = 250_000;

/// Frame `id`, presented at `id` ms, read by the pacer `late` refreshes
/// past its target with a floor of 0 (`None`: never read), with `glyph`.
fn frame(id: u64, late: Option<i64>, glyph: GlyphFrame) -> FrameRecord {
    let mut record = FrameRecord::started(id, id * MS, id * MS);
    record.land(Some(id * MS + MS / 2));
    record.pace_late = late;
    record.pace_floor = late.map(|_| 0);
    record.glyph = Some(glyph);
    record
}

fn timed_out(wait_ns: u64, lock_wait_ns: u64) -> GlyphFrame {
    GlyphFrame {
        assigned: 16,
        requested: 16,
        waited: 1,
        timed_out: 1,
        overflow: 4,
        wait_taken: 1,
        wait_ns,
        lock_wait_ns,
        ..GlyphFrame::default()
    }
}

fn resident_only() -> GlyphFrame {
    GlyphFrame {
        assigned: 16,
        resident: 16,
        ..GlyphFrame::default()
    }
}

/// The opening's frames, which no rule counts.
fn opening() -> Vec<FrameRecord> {
    (1..=OPENING_FRAMES as u64)
        .map(|id| frame(id, Some(0), GlyphFrame::default()))
        .collect()
}

/// The renderer's own timing of `waits` (ns), as `GlyphStats::wait_times`.
fn timed(waits: &[u64]) -> LockWaits {
    let mut run = LockWaits::default();
    for &ns in waits {
        run.taken += 1;
        run.waited += 1;
        run.wait_ns += ns;
        run.max_ns = run.max_ns.max(ns);
        run.buckets[wait_bucket(ns)] += 1;
    }
    run
}

#[test]
fn a_frames_class_is_its_first_match() {
    let landing = GlyphFrame {
        late_landed: 2,
        ..resident_only()
    };
    let unwaited = GlyphFrame {
        assigned: 16,
        resident: 12,
        requested: 4,
        ..GlyphFrame::default()
    };
    let woken = GlyphFrame {
        timed_out: 0,
        ..timed_out(90_000, 0)
    };
    for (frame, class) in [
        (timed_out(WAIT, 0), Class::TimedOut),
        (woken, Class::Woken),
        // A waiting frame that also lands late rasters pays the wait.
        (
            GlyphFrame {
                late_landed: 3,
                ..timed_out(WAIT, 0)
            },
            Class::TimedOut,
        ),
        (landing, Class::Landing),
        (unwaited, Class::Unwaited),
        (resident_only(), Class::ResidentOnly),
        (GlyphFrame::default(), Class::Rest),
    ] {
        assert_eq!(frame.class(), class, "{frame:?}");
    }
    // The summary indexes its classes by the enum's order.
    for (n, class) in Class::ALL.iter().enumerate() {
        assert_eq!(*class as usize, n, "{class:?}");
    }
}

#[test]
fn a_frame_is_the_difference_of_two_readings() {
    let mut before = GlyphStats {
        assigned: 10,
        resident: 4,
        requested: 6,
        waited: 2,
        timed_out: 1,
        overflow: 3,
        unplaced: 1,
        landed: 5,
        late_frames: [1, 0, 2, 0, 0, 0],
        ..GlyphStats::default()
    };
    before.wait_times.taken = 2;
    before.wait_times.wait_ns = 400_000;
    before.lock.wait_ns = 7_000;
    let mut after = GlyphStats {
        assigned: 26,
        resident: 4,
        requested: 22,
        waited: 3,
        timed_out: 2,
        overflow: 9,
        unplaced: 3,
        landed: 15,
        late_frames: [4, 1, 2, 0, 0, 1],
        ..GlyphStats::default()
    };
    after.wait_times.taken = 3;
    after.wait_times.wait_ns = 660_000;
    after.lock.wait_ns = 19_000;
    let frame = GlyphFrame::between(&before, &after);
    assert_eq!(
        frame,
        GlyphFrame {
            assigned: 16,
            resident: 0,
            requested: 16,
            waited: 1,
            timed_out: 1,
            overflow: 6,
            unplaced: 2,
            landed: 10,
            late_landed: 5,
            wait_taken: 1,
            wait_ns: 260_000,
            lock_wait_ns: 12_000,
            full: false,
            echo: None,
        }
    );
}

#[test]
fn a_wait_falls_in_the_renderers_bucket() {
    for (ns, bucket) in [
        (0, 0),
        (999, 0),
        (1_000, 1),
        (1_999, 1),
        (2_000, 2),
        (250_000, 8),
        (511_999, 9),
        (512_000, 10),
        (u64::MAX, 15),
    ] {
        assert_eq!(wait_bucket(ns), bucket, "{ns} ns");
    }
}

#[test]
fn a_miss_event_is_the_first_late_frame_counted_in_its_class() {
    let mut frames = opening();
    let mut next = OPENING_FRAMES as u64;
    let mut add = |late: Option<i64>, glyph: GlyphFrame| {
        next += 1;
        frames.push(frame(next, late, glyph));
    };
    // A timed-out frame misses, and the control frame behind it is late
    // because of it: one event, the timed-out frame's.
    add(Some(1), timed_out(WAIT, 0));
    add(Some(2), resident_only());
    add(Some(0), resident_only());
    // A control frame misses on its own.
    add(Some(1), resident_only());
    add(Some(0), resident_only());
    // A FULL frame is left out, but the control frame behind it is late
    // because of it: no event.
    add(
        Some(3),
        GlyphFrame {
            full: true,
            ..timed_out(WAIT, 0)
        },
    );
    add(Some(1), resident_only());
    // A frame the pacer never read ends the run: the late control frame
    // after it starts an event of its own.
    add(None, resident_only());
    add(Some(1), resident_only());
    // Late on the floor itself is on time.
    let mut floor = frame(99, Some(2), timed_out(WAIT, 0));
    floor.pace_floor = Some(2);
    frames.push(floor);
    let summary = GlyphSummary::of(&frames, WAIT, &timed(&[WAIT; 3]));
    let class = |class: Class| {
        *summary
            .classes
            .iter()
            .find(|c| c.class == Some(class))
            .expect("every class")
    };
    let timed_out_frames = class(Class::TimedOut);
    assert_eq!(
        (timed_out_frames.frames, timed_out_frames.miss_events),
        (2, 1)
    );
    assert_eq!(timed_out_frames.per_1000, Some(500.0));
    let control = class(Class::ResidentOnly);
    assert_eq!((control.frames, control.miss_events), (6, 2));
    assert_eq!(control.unread, 1);
    assert_eq!(class(Class::Rest).frames, 0, "the opening is left out");
    assert_eq!(class(Class::Woken).per_1000, None);
    // A late frame that ends the opening makes the first compared frame
    // late too: no event.
    let mut frames = opening();
    frames.last_mut().expect("the opening").pace_late = Some(1);
    frames.push(frame(10, Some(1), timed_out(WAIT, 0)));
    frames.push(frame(11, Some(0), timed_out(WAIT, 0)));
    let summary = GlyphSummary::of(&frames, WAIT, &timed(&[WAIT; 2]));
    let timed_out_frames = summary.classes[Class::TimedOut as usize];
    assert_eq!(
        (timed_out_frames.frames, timed_out_frames.miss_events),
        (2, 0)
    );
}

#[test]
fn the_timeout_path_reports_the_wait_its_overrun_and_the_lock_before_it() {
    let mut frames = opening();
    let waits: Vec<u64> = (0..100).map(|n| WAIT + 10_000 + n * 1_000).collect();
    for (n, wait) in waits.iter().enumerate() {
        let id = OPENING_FRAMES as u64 + 1 + n as u64;
        frames.push(frame(id, Some(0), timed_out(*wait, 2_000 * n as u64)));
    }
    // A woken wait is not on the timeout path.
    let woken = GlyphFrame {
        timed_out: 0,
        ..timed_out(80_000, 900_000)
    };
    frames.push(frame(200, Some(0), woken));
    // Waits on the opening and on a FULL frame are the renderer's, but not
    // compared: they stay out of the spreads.
    frames[0].glyph = Some(timed_out(9 * MS, 5 * MS));
    let full = GlyphFrame {
        full: true,
        ..timed_out(8 * MS, 0)
    };
    frames.push(frame(201, Some(0), full));
    let mut all = waits.clone();
    all.extend([80_000, 9 * MS, 8 * MS]);
    let summary = GlyphSummary::of(&frames, WAIT, &timed(&all));
    assert!(summary.refused.is_empty(), "{:?}", summary.refused);
    let wait = summary.timed_out_wait;
    assert_eq!(wait.n, 100);
    assert_eq!(wait.p50_us, Some(310.0));
    assert_eq!(wait.p99_us, Some(358.0));
    assert_eq!(wait.max_us, Some(359.0));
    let overrun = summary.timed_out_overrun;
    assert_eq!(
        (overrun.p50_us, overrun.max_us),
        (Some(60.0), Some(109.0)),
        "the wait past the configured 250 us"
    );
    let lock = summary.timed_out_lock_wait;
    assert_eq!((lock.p99_us, lock.max_us), (Some(196.0), Some(198.0)));
    assert_eq!(summary.woken_wait.n, 1);
    assert_eq!((summary.waited, summary.timed_out), (103, 102));
}

#[test]
fn per_frame_waits_that_disagree_with_the_renderer_void_the_read() {
    let mut frames = opening();
    frames.push(frame(10, Some(0), timed_out(WAIT, 0)));
    frames.push(frame(11, Some(0), timed_out(300_000, 0)));
    let agree = GlyphSummary::of(&frames, WAIT, &timed(&[WAIT, 300_000]));
    assert!(agree.refused.is_empty(), "{:?}", agree.refused);
    // The renderer timed a wait in another bucket, or one more wait.
    for run in [timed(&[WAIT, 600_000]), timed(&[WAIT, 300_000, WAIT])] {
        let summary = GlyphSummary::of(&frames, WAIT, &run);
        assert_eq!(summary.refused.len(), 1, "{:?}", summary.refused);
    }
    // A frame that waited with no timing (no `metrics`), or twice.
    for bad in [
        GlyphFrame {
            wait_taken: 0,
            wait_ns: 0,
            ..timed_out(WAIT, 0)
        },
        GlyphFrame {
            waited: 2,
            wait_taken: 2,
            ..timed_out(WAIT, 0)
        },
    ] {
        let mut frames = opening();
        frames.push(frame(10, Some(0), bad));
        let run = timed(&vec![WAIT; bad.wait_taken as usize]);
        let summary = GlyphSummary::of(&frames, WAIT, &run);
        assert!(
            summary.refused.iter().any(|r| r.starts_with("frame 10")),
            "{bad:?}: {:?}",
            summary.refused
        );
    }
}

#[test]
fn a_run_with_no_wait_or_unread_frames_is_void() {
    let mut frames = opening();
    for id in 10..20 {
        frames.push(frame(id, Some(0), resident_only()));
    }
    let run = timed(&[]);
    let none = GlyphSummary::of(&frames, WAIT, &run);
    assert_eq!(none.refused, ["no compared frame waited for a first use"]);
    // With a wait of 0, no frame waits by design.
    assert!(GlyphSummary::of(&frames, 0, &run).refused.is_empty());
    // Waits on the opening only, or on a FULL frame only, compare nothing.
    for at in [0, frames.len() - 1] {
        let mut frames = frames.clone();
        frames[at].glyph = Some(GlyphFrame {
            full: at > 0,
            ..timed_out(WAIT, 0)
        });
        let summary = GlyphSummary::of(&frames, WAIT, &timed(&[WAIT]));
        assert_eq!(
            summary.refused,
            ["no compared frame waited for a first use"],
            "a wait on frame {at}"
        );
    }
    // A slot never placed: the frames drew less than they asked for.
    let mut unplaced = frames.clone();
    unplaced[5].glyph = Some(GlyphFrame {
        unplaced: 1,
        ..resident_only()
    });
    let summary = GlyphSummary::of(&unplaced, 0, &run);
    assert_eq!(summary.refused.len(), 1, "{:?}", summary.refused);
    // One compared frame in ten the pacer never read: over 1 %, and Rest
    // frames, which are not compared, count on neither side.
    frames[5].pace_late = None;
    let unread = GlyphSummary::of(&frames, 0, &run);
    assert_eq!(unread.refused.len(), 1, "{:?}", unread.refused);
    let mut rest = opening();
    rest.extend((10..210).map(|id| frame(id, None, GlyphFrame::default())));
    rest.push(frame(300, None, resident_only()));
    rest.extend((301..401).map(|id| frame(id, Some(0), resident_only())));
    let summary = GlyphSummary::of(&rest, 0, &run);
    assert!(
        summary.refused.is_empty(),
        "1 unread in 101 compared: {:?}",
        summary.refused
    );
}

#[test]
fn the_echo_ends_at_the_frame_its_glyph_shows_on() {
    let echo = |kind, at_ms: u64| {
        Some(Echo {
            kind,
            stamp_ns: at_ms * MS,
        })
    };
    let mut frames = opening();
    // Echoes on the opening (two ASCII ones: the second is not the first
    // of its kind), the first fresh one, and one on a FULL frame (it draws
    // with everything) are left out of the spans.
    for at in [0, 1] {
        frames[at].glyph = Some(GlyphFrame {
            echo: echo(EchoKind::Ascii, 0),
            ..resident_only()
        });
    }
    frames.push(frame(
        6,
        Some(0),
        GlyphFrame {
            assigned: 1,
            requested: 1,
            landed: 1,
            echo: echo(EchoKind::Fresh, 2),
            ..GlyphFrame::default()
        },
    ));
    frames.push(frame(
        7,
        Some(0),
        GlyphFrame {
            full: true,
            echo: echo(EchoKind::Ascii, 3),
            ..resident_only()
        },
    ));
    // An ASCII echo, stamped 3.5 ms before its frame's presented time.
    frames.push(frame(
        10,
        Some(0),
        GlyphFrame {
            echo: echo(EchoKind::Ascii, 7),
            ..resident_only()
        },
    ));
    // A fresh one that landed inside its wait.
    frames.push(frame(
        20,
        Some(0),
        GlyphFrame {
            overflow: 0,
            timed_out: 0,
            landed: 16,
            echo: echo(EchoKind::Fresh, 18),
            ..timed_out(90_000, 0)
        },
    ));
    // A fresh one that timed out, and lands two frames later.
    frames.push(frame(
        30,
        Some(0),
        GlyphFrame {
            overflow: 1,
            echo: echo(EchoKind::Fresh, 29),
            ..timed_out(WAIT, 0)
        },
    ));
    frames.push(frame(31, Some(0), GlyphFrame::default()));
    frames.push(frame(
        32,
        Some(0),
        GlyphFrame {
            late_landed: 1,
            landed: 1,
            ..GlyphFrame::default()
        },
    ));
    // A fresh one that does not land before the next echo: the landing
    // after that echo's frame is the next echo's.
    frames.push(frame(
        40,
        Some(0),
        GlyphFrame {
            overflow: 1,
            echo: echo(EchoKind::Fresh, 39),
            ..timed_out(WAIT, 0)
        },
    ));
    frames.push(frame(
        41,
        Some(0),
        GlyphFrame {
            echo: echo(EchoKind::Ascii, 40),
            ..resident_only()
        },
    ));
    frames.push(frame(
        42,
        Some(0),
        GlyphFrame {
            late_landed: 1,
            landed: 1,
            ..GlyphFrame::default()
        },
    ));
    // A fresh one whose frame neither landed nor overflowed it: nothing
    // shows, so it has no glass.
    frames.push(frame(
        50,
        Some(0),
        GlyphFrame {
            timed_out: 0,
            overflow: 0,
            echo: echo(EchoKind::Fresh, 49),
            ..timed_out(90_000, 0)
        },
    ));
    let run = timed(&[90_000, WAIT, WAIT, 90_000]);
    let summary = GlyphSummary::of(&frames, WAIT, &run);
    assert!(summary.refused.is_empty(), "{:?}", summary.refused);
    let read = summary.echo.expect("an echo read");
    // 10.5 - 7 and 41.5 - 40 ms: the later one is the median.
    assert_eq!((read.ascii_ms.n, read.ascii_ms.p50), (2, Some(3.5)));
    assert_eq!(read.fresh_ms.n, 2);
    // 20.5 - 18 and 32.5 - 29 ms: the later one is the median by
    // nearest rank.
    assert_eq!(read.fresh_ms.p50, Some(3.5));
    assert_eq!((read.fresh_landed_late, read.no_glass), (2, 2));
    assert_eq!(read.left_out, 4);
}

#[test]
fn an_echo_of_the_wrong_kind_voids_the_read() {
    let echo = |kind| {
        Some(Echo {
            kind,
            stamp_ns: 9 * MS,
        })
    };
    // An ASCII echo that waited: its key was not resident.
    let mut frames = opening();
    frames.push(frame(
        10,
        Some(0),
        GlyphFrame {
            echo: echo(EchoKind::Ascii),
            ..timed_out(WAIT, 0)
        },
    ));
    let summary = GlyphSummary::of(&frames, WAIT, &timed(&[WAIT]));
    assert_eq!(summary.refused.len(), 1, "{:?}", summary.refused);
    // With a wait of 0 no frame waits: an ASCII echo that assigned a key
    // that was not resident.
    let mut frames = opening();
    frames.push(frame(
        10,
        Some(0),
        GlyphFrame {
            assigned: 1,
            requested: 1,
            overflow: 1,
            echo: echo(EchoKind::Ascii),
            ..GlyphFrame::default()
        },
    ));
    let summary = GlyphSummary::of(&frames, 0, &timed(&[]));
    assert_eq!(summary.refused.len(), 1, "{:?}", summary.refused);
    // A fresh echo with no first use: its key was shown before.
    let mut frames = opening();
    frames.push(frame(
        10,
        Some(0),
        GlyphFrame {
            echo: echo(EchoKind::Fresh),
            ..resident_only()
        },
    ));
    let summary = GlyphSummary::of(&frames, 0, &timed(&[]));
    assert_eq!(summary.refused.len(), 1, "{:?}", summary.refused);
}
