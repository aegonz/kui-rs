//! The glyph read's per-frame record and its summary (F-351), headless.
//!
//! Each frame of a glyph scene differences the window's glyph counters
//! around its one apply ([`GlyphFrame::between`]): one apply per frame and
//! one first-use wait at most per apply make the deltas exactly that
//! frame's. The wait's length is the renderer's own `metrics` timing
//! (`GlyphStats::wait_times`), so a glyph run needs `metrics`, and the
//! summary refuses a run whose per-frame waits disagree with the run's
//! histogram of them ([`GlyphSummary::of`]).
//!
//! The rules, each with its source:
//! - **Classes** ([`Class`]), first match: the frame waited and timed out;
//!   waited and was woken; landed rasters of an earlier frame's slots (a
//!   whole redraw: `slots.rs`, a late landing damages everything); made
//!   first uses with no wait (a wait of 0); assigned only resident keys
//!   (the control: the same records and lock take, no wait); the rest.
//! - **Misses**: by the pacer's readings only (`late - floor`, as
//!   [`super::record::Summary`]'s paced rule): the unpaced rule takes the
//!   target from the present call, which forgives a frame its build. A
//!   miss event is the first late frame of a run of late frames, counted
//!   in that frame's class; a late frame makes the ones behind it late,
//!   the opening's ([`OPENING_FRAMES`]) and FULL ones too, which are left
//!   out themselves. A frame the pacer never read ends a run.
//! - **Compared frames**: presented, after the opening, not FULL. The
//!   classes, the spreads and the check that some frame waited count
//!   those; the cross-check against the renderer's waits counts every
//!   frame, as the renderer does.
//! - **The timeout path**: for timed-out frames, the wait (`wait_ns`), its
//!   overrun past the configured wait (timer slack, the wake and the lock's
//!   re-take after the condvar, together), and the atlas lock's waits
//!   before it (`lock_wait_ns`). The frame pays `lock_wait_ns + wait_ns`.
//! - **The echo's glass**: an ASCII echo's frame, or a fresh one's frame
//!   when its raster landed in that apply; when it overflowed, the first
//!   later frame that landed late rasters, up to the next echo's frame (one
//!   echo is in flight at a time). A raster never placed shows nothing: a
//!   run with one is void (it drew less than it asked for). Echoes on the
//!   opening's or a FULL frame, and the first of each kind (the glyph
//!   path's first draw, the worker's first raster for a frame), are left
//!   out of the spans; their checks still hold.

use kui_render::{GlyphStats, LockWaits};
use serde::Serialize;

use super::record::{Dist, FrameRecord, OPENING_FRAMES, percentile};

/// An echo edit's glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EchoKind {
    /// A prewarmed ASCII glyph: resident.
    Ascii,
    /// A glyph never shown before: a first use.
    Fresh,
}

/// A frame's echo edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Echo {
    pub kind: EchoKind,
    /// The edit's time, ns: its due time (scripted), or the key press's
    /// post (injected).
    pub stamp_ns: u64,
}

/// A frame's class ([module doc](self)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    TimedOut,
    Woken,
    Landing,
    Unwaited,
    ResidentOnly,
    Rest,
}

impl Class {
    /// Every class, in the summary's order.
    pub const ALL: [Self; 6] = [
        Self::TimedOut,
        Self::Woken,
        Self::Landing,
        Self::Unwaited,
        Self::ResidentOnly,
        Self::Rest,
    ];
}

/// One frame's glyph work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GlyphFrame {
    /// The window's counter deltas over the frame's apply
    /// ([`GlyphStats`]'s fields of the same names).
    pub assigned: u64,
    pub resident: u64,
    pub requested: u64,
    pub waited: u64,
    pub timed_out: u64,
    pub overflow: u64,
    pub unplaced: u64,
    pub landed: u64,
    /// Landings of slots an earlier apply assigned (`late_frames`, summed).
    pub late_landed: u64,
    /// First-use waits timed (`wait_times.taken`), and their length.
    pub wait_taken: u64,
    pub wait_ns: u64,
    /// The atlas lock's waits, all before the first-use wait.
    pub lock_wait_ns: u64,
    /// The frame applied a FULL delta.
    pub full: bool,
    pub echo: Option<Echo>,
}

impl GlyphFrame {
    /// The deltas from `before` to `after`, two readings of one window.
    pub fn between(before: &GlyphStats, after: &GlyphStats) -> Self {
        Self {
            assigned: after.assigned - before.assigned,
            resident: after.resident - before.resident,
            requested: after.requested - before.requested,
            waited: after.waited - before.waited,
            timed_out: after.timed_out - before.timed_out,
            overflow: after.overflow - before.overflow,
            unplaced: after.unplaced - before.unplaced,
            landed: after.landed - before.landed,
            late_landed: (after.late_frames.iter())
                .zip(&before.late_frames)
                .map(|(now, then)| now - then)
                .sum(),
            wait_taken: after.wait_times.taken - before.wait_times.taken,
            wait_ns: after.wait_times.wait_ns - before.wait_times.wait_ns,
            lock_wait_ns: after.lock.wait_ns - before.lock.wait_ns,
            full: false,
            echo: None,
        }
    }

    /// Its class.
    pub const fn class(&self) -> Class {
        if self.waited > 0 {
            if self.timed_out > 0 {
                Class::TimedOut
            } else {
                Class::Woken
            }
        } else if self.late_landed > 0 {
            Class::Landing
        } else if self.assigned > self.resident {
            Class::Unwaited
        } else if self.assigned > 0 {
            Class::ResidentOnly
        } else {
            Class::Rest
        }
    }
}

/// [`LockWaits`]' bucket for a wait of `ns`: 0 under 1 µs, `b` from
/// 2^(b-1) to 2^b µs, the last everything longer.
pub fn wait_bucket(ns: u64) -> usize {
    let us = ns / 1000;
    if us == 0 {
        0
    } else {
        (64 - us.leading_zeros() as usize).min(LockWaits::BUCKETS - 1)
    }
}

/// A class's frames and miss events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct ClassMisses {
    pub class: Option<Class>,
    /// Compared frames: presented, after the opening, not FULL, read by
    /// the pacer.
    pub frames: u64,
    pub miss_events: u64,
    pub per_1000: Option<f64>,
    /// Presented frames the pacer never read (left out).
    pub unread: u64,
}

/// n, p50, p99 and max of a set of spans, in µs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Spread {
    pub n: usize,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    pub max_us: Option<f64>,
}

impl Spread {
    fn of(ns: impl IntoIterator<Item = i128>) -> Self {
        let mut us: Vec<f64> = ns.into_iter().map(|ns| ns as f64 / 1e3).collect();
        Self {
            n: us.len(),
            p50_us: percentile(&mut us, 0.50),
            p99_us: percentile(&mut us, 0.99),
            max_us: us.last().copied(),
        }
    }
}

/// The echo's input-to-glass, by kind, and its checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct EchoRead {
    pub ascii_ms: Dist,
    pub fresh_ms: Dist,
    /// Fresh echoes whose raster landed on a later frame.
    pub fresh_landed_late: u64,
    /// Echoes with no exact presented time for their glass.
    pub no_glass: u64,
    /// ASCII echoes whose frame waited or assigned a key that was not
    /// resident (each must assign only resident keys), and fresh ones
    /// whose frame made no first use (each must).
    pub ascii_not_resident: u64,
    pub fresh_without_first_use: u64,
    /// Echoes left out of the spans: on the opening's or a FULL frame, or
    /// the first of their kind.
    pub left_out: u64,
}

/// A glyph run's summary.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct GlyphSummary {
    pub first_use_wait_ns: u64,
    pub frames: u64,
    pub requested: u64,
    pub waited: u64,
    pub timed_out: u64,
    pub overflow: u64,
    pub unplaced: u64,
    pub late_landed: u64,
    /// Per class, in [`Class::ALL`]'s order.
    pub classes: Vec<ClassMisses>,
    pub timed_out_wait: Spread,
    pub timed_out_overrun: Spread,
    pub timed_out_lock_wait: Spread,
    pub woken_wait: Spread,
    pub echo: Option<EchoRead>,
    /// Why the read is void; empty when it stands.
    pub refused: Vec<String>,
}

impl GlyphSummary {
    /// The summary of `frames` (in order), a run with a first-use wait of
    /// `first_use_wait_ns`, whose renderer timed `run_waits` (its
    /// `wait_times` since the first frame's start).
    pub fn of(frames: &[FrameRecord], first_use_wait_ns: u64, run_waits: &LockWaits) -> Self {
        let glyph: Vec<(usize, &FrameRecord, GlyphFrame)> = (frames.iter().enumerate())
            .filter_map(|(at, f)| Some((at, f, f.glyph?)))
            .collect();
        let mut summary = Self {
            first_use_wait_ns,
            frames: glyph.len() as u64,
            ..Self::default()
        };
        let mut buckets = [0_u64; LockWaits::BUCKETS];
        for (_, f, g) in &glyph {
            summary.requested += g.requested;
            summary.waited += g.waited;
            summary.timed_out += g.timed_out;
            summary.overflow += g.overflow;
            summary.unplaced += g.unplaced;
            summary.late_landed += g.late_landed;
            if g.waited > 1 || g.wait_taken != g.waited {
                summary.refused.push(format!(
                    "frame {}: {} waits, {} timed (one wait a frame, each timed)",
                    f.frame_id, g.waited, g.wait_taken
                ));
            }
            if g.wait_taken == 1 {
                buckets[wait_bucket(g.wait_ns)] += 1;
            }
        }
        if buckets != run_waits.buckets || summary.waited != run_waits.taken {
            summary.refused.push(format!(
                "the frames' waits {buckets:?} ({} in all) are not the renderer's {:?} ({})",
                summary.waited, run_waits.buckets, run_waits.taken
            ));
        }
        if summary.unplaced > 0 {
            summary.refused.push(format!(
                "{} slots never placed (heap full, too large, colour, unknown face): \
                 the frames drew less than they asked for",
                summary.unplaced
            ));
        }
        summary.classes = Self::misses(frames);
        let read = |class: Class| summary.classes[class as usize].frames;
        if first_use_wait_ns > 0 && read(Class::TimedOut) + read(Class::Woken) == 0 {
            summary
                .refused
                .push("no compared frame waited for a first use".to_owned());
        }
        let (compared, unread) = (summary.classes.iter())
            .filter(|c| c.class != Some(Class::Rest))
            .fold((0, 0), |(all, unread), c| {
                (all + c.frames + c.unread, unread + c.unread)
            });
        if unread * 100 > compared {
            summary.refused.push(format!(
                "{unread} of {compared} compared frames have no pacer reading"
            ));
        }
        let compared: Vec<GlyphFrame> = Self::compared(frames).map(|(_, g)| g).collect();
        let of = |class: Class, span: fn(&GlyphFrame, u64) -> i128| {
            Spread::of(
                (compared.iter())
                    .filter(|g| g.class() == class)
                    .map(|g| span(g, first_use_wait_ns)),
            )
        };
        summary.timed_out_wait = of(Class::TimedOut, |g, _| i128::from(g.wait_ns));
        summary.timed_out_overrun = of(Class::TimedOut, |g, wait| {
            i128::from(g.wait_ns) - i128::from(wait)
        });
        summary.timed_out_lock_wait = of(Class::TimedOut, |g, _| i128::from(g.lock_wait_ns));
        summary.woken_wait = of(Class::Woken, |g, _| i128::from(g.wait_ns));
        if glyph.iter().any(|(_, _, g)| g.echo.is_some()) {
            let echo = Self::echo(frames, &glyph);
            if echo.ascii_not_resident > 0 || echo.fresh_without_first_use > 0 {
                summary.refused.push(format!(
                    "{} ASCII echoes were not resident and {} fresh ones made no first use",
                    echo.ascii_not_resident, echo.fresh_without_first_use
                ));
            }
            summary.echo = Some(echo);
        }
        summary
    }

    /// The compared frames ([module doc](self)), with their glyph work.
    fn compared(frames: &[FrameRecord]) -> impl Iterator<Item = (&FrameRecord, GlyphFrame)> {
        (frames.iter())
            .filter(|f| f.presented())
            .skip(OPENING_FRAMES)
            .filter_map(|f| Some((f, f.glyph.filter(|g| !g.full)?)))
    }

    /// Miss events by class ([module doc](self)).
    fn misses(frames: &[FrameRecord]) -> Vec<ClassMisses> {
        let mut classes: Vec<ClassMisses> = (Class::ALL.iter())
            .map(|&class| ClassMisses {
                class: Some(class),
                ..ClassMisses::default()
            })
            .collect();
        let mut behind_late = false;
        for (n, f) in frames.iter().filter(|f| f.presented()).enumerate() {
            let missed = f
                .pace_late
                .zip(f.pace_floor)
                .map(|(late, floor)| late > floor);
            let counted = f.glyph.filter(|g| n >= OPENING_FRAMES && !g.full);
            if let Some(g) = counted {
                let class = &mut classes[g.class() as usize];
                match missed {
                    Some(missed) => {
                        class.frames += 1;
                        class.miss_events += u64::from(missed && !behind_late);
                    }
                    None => class.unread += 1,
                }
            }
            behind_late = missed.unwrap_or(false);
        }
        for class in &mut classes {
            class.per_1000 =
                (class.frames > 0).then(|| 1000.0 * class.miss_events as f64 / class.frames as f64);
        }
        classes
    }

    /// The echo's input-to-glass ([module doc](self)).
    fn echo(frames: &[FrameRecord], glyph: &[(usize, &FrameRecord, GlyphFrame)]) -> EchoRead {
        let mut read = EchoRead::default();
        let (mut ascii, mut fresh) = (Vec::new(), Vec::new());
        let opening: Vec<usize> = (frames.iter().enumerate())
            .filter(|(_, f)| f.presented())
            .take(OPENING_FRAMES)
            .map(|(at, _)| at)
            .collect();
        // Whether an echo of each kind came before: the first is left out.
        let (mut ascii_seen, mut fresh_seen) = (false, false);
        for (at, f, g) in glyph {
            let Some(echo) = g.echo else { continue };
            let glass = match echo.kind {
                EchoKind::Ascii => {
                    read.ascii_not_resident +=
                        u64::from(g.waited > 0 || g.assigned == 0 || g.assigned != g.resident);
                    f.presented_ns
                }
                EchoKind::Fresh => {
                    read.fresh_without_first_use += u64::from(g.requested == 0 && g.waited == 0);
                    if g.overflow > 0 {
                        read.fresh_landed_late += 1;
                        Self::late_glass(&frames[at + 1..])
                    } else if g.unplaced == 0 && g.landed > g.late_landed {
                        f.presented_ns
                    } else {
                        None
                    }
                }
            };
            let seen = match echo.kind {
                EchoKind::Ascii => std::mem::replace(&mut ascii_seen, true),
                EchoKind::Fresh => std::mem::replace(&mut fresh_seen, true),
            };
            if !seen || g.full || opening.contains(at) {
                read.left_out += 1;
                continue;
            }
            let Some(glass) = glass else {
                read.no_glass += 1;
                continue;
            };
            let span = i128::from(glass) - i128::from(echo.stamp_ns);
            match echo.kind {
                EchoKind::Ascii => ascii.push(span),
                EchoKind::Fresh => fresh.push(span),
            }
        }
        read.ascii_ms = Dist::of(ascii);
        read.fresh_ms = Dist::of(fresh);
        read
    }

    /// The presented time of the first of `later` frames that landed late
    /// rasters, up to the next echo's frame, inclusive.
    fn late_glass(later: &[FrameRecord]) -> Option<u64> {
        for f in later {
            let Some(g) = f.glyph else { continue };
            if g.late_landed > 0 {
                return f.presented_ns;
            }
            if g.echo.is_some() {
                return None;
            }
        }
        None
    }

    /// One line for the terminal.
    pub fn line(&self) -> String {
        let us = |v: Option<f64>| v.map_or("-".to_owned(), |v| format!("{v:.1}"));
        let spread = |s: &Spread| {
            format!(
                "{}/{}/{} (n {})",
                us(s.p50_us),
                us(s.p99_us),
                us(s.max_us),
                s.n
            )
        };
        let classes: Vec<String> = (self.classes.iter())
            .map(|c| {
                format!(
                    "{:?} {}/{}",
                    c.class.unwrap_or(Class::Rest),
                    c.miss_events,
                    c.frames
                )
            })
            .collect();
        format!(
            "glyphs: waited {} (timed out {}), timed-out wait p50/p99/max us {}, overrun {}, \
             lock before {}; woken wait {}; miss events/frames {}; refused {:?}",
            self.waited,
            self.timed_out,
            spread(&self.timed_out_wait),
            spread(&self.timed_out_overrun),
            spread(&self.timed_out_lock_wait),
            spread(&self.woken_wait),
            classes.join(", "),
            self.refused,
        )
    }
}
