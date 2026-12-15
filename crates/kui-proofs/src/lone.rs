//! The motion gallery's lone frames (`--lone`, F-759 row 18; F-807's
//! reading with `--lone-leg`).
//!
//! A lone frame is the only frame for a while: a clock that ticks once a
//! second, a caret that blinks. The pacer reads such a frame on its own,
//! after idle, and F-775 keeps the burst floor across them. With `--lone`
//! the gallery opens still and a tick thread changes one lane at set
//! instants ([`Leg`]): each tick is one small frame, windowed, with no
//! present deadline. The gallery tours its window itself ([`plan`]): each
//! display holds [`CONTROL`] (a 3 s warm-up, then 20 s at 1 Hz), home
//! first, then the others fastest first, then it closes. With `--lone-leg`
//! the fastest display whose rate is fixed holds [`LEG`] instead: the
//! warm-up, then about 15 minutes in five parts: 1 Hz locked to the
//! gallery's clock, 1 Hz with each tick moved up to 150 ms either way, 4 Hz,
//! 10 Hz, and 200 bursts of 400 ms with 600 ms rests. A burst's ticks (and
//! the warm-up's, [`WARMUP`]) come every [`BURST_TICK`], faster than any
//! refresh, so its frames follow each other at the display's rate. With no
//! such display there is no tour, and the run fails.
//!
//! The ticks run on the readout's clock from 550 ms past the second after
//! the tour holds an arm ([`first_tick`]): the hold is the arm's legs and
//! [`TAIL`]. Each tick's word
//! ([`Tick`]) reaches the frame that applied it, so the trace names the
//! tick, its leg and the instant it was due on each frame's row. The jitter
//! comes from a fixed seed: two runs tick at the same instants.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::tour::{self, Arm, Display, Edge, Mode, TourStatus, Watch};

/// How often a burst ticks: faster than a 240 Hz refresh, so each of the
/// burst's refreshes has a change to show.
pub const BURST_TICK: Duration = Duration::from_millis(2);
/// What an arm holds past its last tick, for that tick's frame to land,
/// with the wait for the arm's first tick ([`first_tick`]) taken out of it:
/// 1.45 s at least.
pub const TAIL: Duration = Duration::from_secs(3);

/// One part of an arm's ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leg {
    /// A tick every `period`, from the leg's start, for `span`.
    Locked {
        /// The time between ticks.
        period: Duration,
        /// How long the leg lasts.
        span: Duration,
    },
    /// [`Leg::Locked`], each tick but the first moved by up to `jitter`
    /// either way (a fixed seed).
    Jittered {
        /// The time between the ticks' places.
        period: Duration,
        /// The most a tick moves from its place.
        jitter: Duration,
        /// How long the leg lasts.
        span: Duration,
    },
    /// A tick every [`BURST_TICK`] for `on`, then nothing for `rest`: a
    /// steady stream before an arm's lone ticks, so the path's lowest is a
    /// stream's, as an app's would be ([`WARMUP`]).
    Warmup {
        /// The stream's length.
        on: Duration,
        /// The rest after it.
        rest: Duration,
    },
    /// `count` bursts, each a tick every [`BURST_TICK`] for `on`, then
    /// nothing for `off`.
    Bursts {
        /// A burst's length.
        on: Duration,
        /// The rest after it.
        off: Duration,
        /// How many.
        count: u32,
    },
}

impl Leg {
    /// How long the leg lasts.
    pub const fn span(self) -> Duration {
        match self {
            Self::Locked { span, .. } | Self::Jittered { span, .. } => span,
            Self::Warmup { on, rest } => {
                Duration::from_nanos((on.as_nanos() + rest.as_nanos()) as u64)
            }
            Self::Bursts { on, off, count } => {
                Duration::from_nanos((on.as_nanos() + off.as_nanos()) as u64 * count as u64)
            }
        }
    }

    /// The leg's name in the trace and the plan line.
    pub fn name(self) -> String {
        let hz = |period: Duration| 1.0 / period.as_secs_f64();
        match self {
            Self::Locked { period, .. } => format!("{}hz", hz(period)),
            Self::Jittered { period, jitter, .. } => {
                format!("{}hz-j{}", hz(period), jitter.as_millis())
            }
            Self::Warmup { .. } => "warmup".to_owned(),
            Self::Bursts { on, off, .. } => {
                format!("burst{}-{}", on.as_millis(), off.as_millis())
            }
        }
    }
}

/// Every arm's first leg: 2 s of a tick every [`BURST_TICK`], then a 1 s
/// rest. A display the window has just reached has no lowest floor yet: the
/// pacer's startup probes set it from the first readings, which without
/// this would be lone frames' (the K3 review, finding 1). The reading skips
/// it by name.
pub const WARMUP: Leg = Leg::Warmup {
    on: Duration::from_secs(2),
    rest: Duration::from_secs(1),
};

/// A control arm's ticks: [`WARMUP`], then 1 Hz for 20 s (Q6). Its legs
/// name [`LEG`]'s first two, so a tick's leg number names it on either.
pub const CONTROL: &[Leg] = &[
    WARMUP,
    Leg::Locked {
        period: Duration::from_secs(1),
        span: Duration::from_secs(20),
    },
];

/// F-807's leg, on the fastest display whose rate is fixed: [`WARMUP`],
/// then the reading's five arms (the lone-count reconciliation, "the
/// real-window reading").
pub const LEG: &[Leg] = &[
    WARMUP,
    Leg::Locked {
        period: Duration::from_secs(1),
        span: Duration::from_mins(4),
    },
    Leg::Jittered {
        period: Duration::from_secs(1),
        jitter: Duration::from_millis(150),
        span: Duration::from_mins(4),
    },
    Leg::Locked {
        period: Duration::from_millis(250),
        span: Duration::from_secs(150),
    },
    Leg::Locked {
        period: Duration::from_millis(100),
        span: Duration::from_mins(1),
    },
    Leg::Bursts {
        on: Duration::from_millis(400),
        off: Duration::from_millis(600),
        count: 200,
    },
];

/// How long `legs` last together.
pub fn span(legs: &[Leg]) -> Duration {
    legs.iter().map(|leg| leg.span()).sum()
}

/// One tick: its number in the arm (from 1), its leg's place in the arm's
/// legs, and when it is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    /// Its number in the arm, from 1.
    pub seq: u32,
    /// Its leg's place in the arm's legs.
    pub leg: u8,
    /// When it is due: after the hold began ([`Ticks`]), or on the
    /// readout's clock (what the tick thread sends).
    pub at: Duration,
}

/// The bits of a tick's word below its leg: its time, in microseconds.
const AT_BITS: u32 = 40;
/// The bits of a tick's word below its number: its time and its leg.
const SEQ_SHIFT: u32 = AT_BITS + 4;

impl Tick {
    /// One word for an atomic, never 0 (a tick's number starts at 1): its
    /// number (20 bits), its leg (4) and its time in whole microseconds
    /// (40, about 12 days).
    pub const fn pack(self) -> u64 {
        let micros = self.at.as_micros() as u64 & ((1 << AT_BITS) - 1);
        ((self.seq as u64) << SEQ_SHIFT) | ((self.leg as u64 & 0xf) << AT_BITS) | micros
    }

    /// The tick `word` packs; `None` for 0.
    pub const fn unpack(word: u64) -> Option<Self> {
        if word == 0 {
            return None;
        }
        Some(Self {
            seq: (word >> SEQ_SHIFT) as u32,
            leg: ((word >> AT_BITS) & 0xf) as u8,
            at: Duration::from_micros(word & ((1 << AT_BITS) - 1)),
        })
    }
}

/// The ticks of `legs`, in order: each leg's from its own start.
pub struct Ticks {
    legs: &'static [Leg],
    /// The leg the next tick is in.
    leg: usize,
    /// The leg's start, after the hold began.
    start: Duration,
    /// The next tick's place in its leg.
    k: u64,
    seq: u32,
    /// The jitter's generator (SplitMix64).
    seed: u64,
}

/// The jitter's seed: the same instants on every run.
const SEED: u64 = 0x6b75_695f_6c6f_6e65;

impl Ticks {
    /// The ticks of `legs`.
    pub const fn new(legs: &'static [Leg]) -> Self {
        Self {
            legs,
            leg: 0,
            start: Duration::ZERO,
            k: 0,
            seq: 0,
            seed: SEED,
        }
    }

    /// A share in [0, 1) from the generator.
    fn share(&mut self) -> f64 {
        self.seed = self.seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 11) as f64 / (1_u64 << 53) as f64
    }

    /// The next tick's offset in leg `leg`, or `None` past its end.
    fn in_leg(&mut self, leg: Leg) -> Option<Duration> {
        let k = self.k;
        let at = match leg {
            Leg::Locked { period, .. } => period.checked_mul(u32::try_from(k).ok()?)?,
            Leg::Jittered { period, jitter, .. } => {
                let place = period.checked_mul(u32::try_from(k).ok()?)?;
                // The leg's ticks are its places' (the first not moved): a
                // place past its span ends it, wherever a move would put it.
                if k == 0 || place >= leg.span() {
                    place
                } else {
                    let moved = (2.0 * self.share() - 1.0) * jitter.as_secs_f64();
                    Duration::from_secs_f64((place.as_secs_f64() + moved).max(0.0))
                }
            }
            Leg::Warmup { on, .. } => {
                let at = BURST_TICK.checked_mul(u32::try_from(k).ok()?)?;
                if at >= on {
                    return None;
                }
                at
            }
            Leg::Bursts { on, off, count } => {
                let per = u64::try_from(on.as_nanos() / BURST_TICK.as_nanos()).ok()?;
                let (burst, i) = (k / per, k % per);
                if burst >= u64::from(count) {
                    return None;
                }
                let cycle = on + off;
                cycle.checked_mul(u32::try_from(burst).ok()?)?
                    + BURST_TICK.checked_mul(u32::try_from(i).ok()?)?
            }
        };
        (at < leg.span()).then_some(at)
    }
}

impl Iterator for Ticks {
    type Item = Tick;

    fn next(&mut self) -> Option<Tick> {
        loop {
            let leg = *self.legs.get(self.leg)?;
            if let Some(at) = self.in_leg(leg) {
                self.k += 1;
                self.seq += 1;
                return Some(Tick {
                    seq: self.seq,
                    leg: self.leg as u8,
                    at: self.start + at,
                });
            }
            self.start += leg.span();
            self.leg += 1;
            self.k = 0;
        }
    }
}

/// The lone tour over `screens` (`NSScreen.screens`' displays, as
/// [`tour::plan`] reads them): home, then the other displays fastest first,
/// each windowed once, holding its legs ([`legs`]) and [`TAIL`]. `_edge` is
/// not used: the lone tour has no part-off arm. Empty when no display's
/// refresh is known.
pub fn plan(screens: &[Option<Display>], _edge: &dyn Fn(u8) -> Option<Edge>) -> Vec<Arm> {
    arms(screens, false)
}

/// [`plan`] with F-807's leg ([`LEG`]) on the fastest display whose rate
/// is fixed. Empty when there is none: the run has nothing to read.
pub fn plan_leg(screens: &[Option<Display>], _edge: &dyn Fn(u8) -> Option<Edge>) -> Vec<Arm> {
    arms(screens, true)
}

/// The lone tour's arms, with `leg` or not.
fn arms(screens: &[Option<Display>], leg: bool) -> Vec<Arm> {
    let Some((home, others)) = tour::home_and_others(screens) else {
        return Vec::new();
    };
    let order: Vec<(u8, Display)> = std::iter::once(home).chain(others).collect();
    let mut arms: Vec<Arm> = order
        .iter()
        .zip(b'A'..)
        .map(|(&(screen, display), label)| Arm {
            label: char::from(label),
            screen,
            display,
            mode: Mode::Windowed,
            hold: span(CONTROL) + TAIL,
        })
        .collect();
    if leg {
        let Some(at) = leg_arm(&arms) else {
            return Vec::new();
        };
        arms[at].hold = span(LEG) + TAIL;
    }
    arms
}

/// The arm that holds [`LEG`]: the fastest display whose rate is fixed,
/// the first such arm on a tie.
fn leg_arm(arms: &[Arm]) -> Option<usize> {
    arms.iter()
        .enumerate()
        .filter(|(_, arm)| !arm.display.adaptive)
        .min_by_key(|&(at, arm)| (arm.display.period_ns, at))
        .map(|(at, _)| at)
}

/// The legs of each of `arms` ([`plan`]'s or [`plan_leg`]'s): [`LEG`] for
/// the arm that holds it, [`CONTROL`] for the rest. Read from the holds, so
/// the tick thread needs only the arms.
pub fn legs(arms: &[Arm]) -> Vec<&'static [Leg]> {
    let long = span(LEG) + TAIL;
    arms.iter()
        .map(|arm| if arm.hold == long { LEG } else { CONTROL })
        .collect()
}

/// The plan line's tail: each arm's legs.
pub fn describe(arms: &[Arm]) -> String {
    let mut out = String::from("lone ticks:");
    for (arm, legs) in arms.iter().zip(legs(arms)) {
        let names: Vec<String> = legs.iter().map(|leg| leg.name()).collect();
        let _ = write!(out, " {} {}", arm.label, names.join("+"));
    }
    out
}

/// The tick thread: once the tour sends its arms on `arms_rx`, each arm's
/// ticks ([`Ticks`]) while the tour holds it, from its first tick
/// ([`first_tick`]) on the readout's clock (`opened` is its 0). `deliver`
/// takes each tick's word ([`Tick::pack`], its time on the readout's clock)
/// and says whether the window took it; one refused ends the thread. An arm
/// the window leaves, or that ends, stops its ticks. On the readout's clock
/// it prints the arms' legs, then a line as each arm's ticks end
/// ([`arm_line`]), which an offline reading splits the trace's ticks by. A
/// tour with no arm sets `failed`: the run has nothing to read.
pub fn spawn_ticks(
    watch: Arc<Watch>,
    stop: Arc<AtomicBool>,
    opened: Instant,
    arms_rx: mpsc::Receiver<Vec<Arm>>,
    failed: Arc<AtomicBool>,
    mut deliver: impl FnMut(u64) -> bool + Send + 'static,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("motion-gallery-ticks".to_owned())
        .spawn(move || {
            let say = |note: &str| {
                println!(
                    "motion_gallery: {:.1} s | {note}",
                    opened.elapsed().as_secs_f64()
                );
            };
            let arms = loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                match arms_rx.recv_timeout(tour::TOUR_EVERY) {
                    Ok(arms) => break arms,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            };
            if arms.is_empty() {
                failed.store(true, Ordering::Release);
                say("lone ticks: no arm (no display with a known refresh, or none fixed for the leg)");
                return;
            }
            say(&describe(&arms));
            let legs = legs(&arms);
            let mut done = None;
            while !stop.load(Ordering::Acquire) {
                let held = match watch.tour() {
                    Some(TourStatus::Hold(label)) if done != Some(label) => label,
                    Some(TourStatus::Done) => return,
                    _ => {
                        thread::park_timeout(POLL);
                        continue;
                    }
                };
                done = Some(held);
                let Some(at) = arms.iter().position(|arm| arm.label == held) else {
                    continue;
                };
                let start = first_tick(opened.elapsed());
                let ran = run_arm(legs[at], start, &stop, &watch, held, &mut deliver, opened);
                say(&arm_line(held, arms[at].display, start, ran));
                if ran.stopped == Stopped::Refused {
                    return;
                }
            }
        })
}

/// How often the tick thread looks for the next hold.
const POLL: Duration = Duration::from_millis(5);

/// A tick sent this much after it was due counts as late ([`Ran::late`]).
const SENT_LATE: Duration = Duration::from_millis(1);

/// An arm's first tick, for a hold seen at `now` on the readout's clock:
/// 550 ms past the next whole second, more than half a second on. The
/// readout wakes at each whole second of that clock; from x.550 the 1 Hz,
/// 4 Hz and 10 Hz legs' ticks all sit 50 ms or more from it (the K3
/// review, finding 7 and its confirm read).
pub fn first_tick(now: Duration) -> Duration {
    Duration::from_secs(now.as_secs() + 1) + Duration::from_millis(550)
}

/// Why an arm's ticks stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// All were sent.
    Ended,
    /// The tour left the arm, or the gallery stops.
    Left,
    /// The window refused one.
    Refused,
}

/// What an arm's ticks did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ran {
    /// The ticks sent.
    pub sent: u32,
    /// Of those, sent more than [`SENT_LATE`] after they were due.
    pub late: u32,
    /// Why they stopped.
    pub stopped: Stopped,
}

/// The line as arm `label`'s ticks end: its display and period, the ticks
/// sent and when the first was due on the readout's clock, to the
/// microsecond (a tick's `tick_ms` in the trace is), and how many were sent
/// late. An offline reading splits the trace by it.
pub fn arm_line(label: char, display: Display, start: Duration, ran: Ran) -> String {
    format!(
        "lone {label} ({display}, period {} ns): {} ticks from {:.6} s, {} sent late{}",
        display.period_ns,
        ran.sent,
        start.as_secs_f64(),
        ran.late,
        match ran.stopped {
            Stopped::Ended => "",
            Stopped::Left => "; the arm ended before its ticks",
            Stopped::Refused => "; the window took no more",
        }
    )
}

/// Send `legs`' ticks from `start` on the readout's clock (`opened` is its
/// 0) while the tour holds arm `label`.
pub fn run_arm(
    legs: &'static [Leg],
    start: Duration,
    stop: &AtomicBool,
    watch: &Watch,
    label: char,
    deliver: &mut impl FnMut(u64) -> bool,
    opened: Instant,
) -> Ran {
    let mut ran = Ran {
        sent: 0,
        late: 0,
        stopped: Stopped::Ended,
    };
    for tick in Ticks::new(legs) {
        let due = start + tick.at;
        let mut now = opened.elapsed();
        loop {
            if stop.load(Ordering::Acquire) || watch.tour() != Some(TourStatus::Hold(label)) {
                ran.stopped = Stopped::Left;
                return ran;
            }
            if now >= due {
                break;
            }
            thread::park_timeout((due - now).min(Duration::from_millis(100)));
            now = opened.elapsed();
        }
        if !deliver(Tick { at: due, ..tick }.pack()) {
            ran.stopped = Stopped::Refused;
            return ran;
        }
        ran.sent += 1;
        ran.late += u32::from(now - due > SENT_LATE);
    }
    ran
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui_frame::vsync::rate::ScreenRates;

    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    use super::{
        BURST_TICK, CONTROL, LEG, Leg, Ran, Stopped, TAIL, Tick, Ticks, WARMUP, arm_line, describe,
        first_tick, legs, plan, plan_leg, run_arm, span,
    };
    use crate::tour::{Display, Edge, Mode, TourStatus, Watch};

    fn display(hz: f64, adaptive: bool) -> Option<Display> {
        Display::of(ScreenRates {
            maximum_frames_per_second: hz.round() as isize,
            minimum_refresh_interval_s: 1.0 / hz,
            maximum_refresh_interval_s: if adaptive { 1.0 / 24.0 } else { 1.0 / hz },
        })
    }

    /// Three displays, in a list order that is not the tour's: a fixed
    /// 75 Hz display, an adaptive 120 Hz panel, a fixed 165 Hz display.
    fn rig() -> Vec<Option<Display>> {
        vec![
            display(74.97, false),
            display(120.0, true),
            display(165.1, false),
        ]
    }

    const fn walled(_: u8) -> Option<Edge> {
        None
    }

    /// The warm-up's ticks: 2 s of one every 2 ms, then a 1 s rest.
    const WARM: usize = 1_000;

    /// A control arm: the warm-up, then 1 Hz for 20 s from 3 s.
    #[test]
    fn a_control_arm_warms_up_then_ticks_once_a_second_for_20_s() {
        let ticks: Vec<Tick> = Ticks::new(CONTROL).collect();
        assert_eq!(ticks.len(), WARM + 20);
        for (k, tick) in ticks[..WARM].iter().enumerate() {
            assert_eq!((tick.leg, tick.at), (0, BURST_TICK * k as u32));
        }
        for (k, tick) in ticks[WARM..].iter().enumerate() {
            assert_eq!(tick.seq as usize, WARM + k + 1);
            assert_eq!(tick.leg, 1);
            assert_eq!(tick.at, Duration::from_secs(3 + k as u64));
        }
        assert_eq!(span(CONTROL), Duration::from_secs(23));
    }

    /// A tick's leg number names it whichever arm it is in: the control's
    /// legs are the leg's first two, by name.
    #[test]
    fn the_controls_legs_name_the_legs_first() {
        assert!(CONTROL.len() <= LEG.len());
        for (control, leg) in CONTROL.iter().zip(LEG) {
            assert_eq!(control.name(), leg.name());
        }
        assert_eq!(CONTROL[0], WARMUP);
    }

    /// F-807's five arms after the warm-up, in order, each from its own
    /// start: 240 ticks at 1 Hz, 240 at 1 Hz moved up to 150 ms either way
    /// (the first not), 600 at 4 Hz, 600 at 10 Hz, then 200 bursts of 200
    /// ticks 2 ms apart, a second apart. About 14.9 minutes in all.
    #[test]
    fn the_leg_runs_its_five_arms_in_order() {
        let ticks: Vec<Tick> = Ticks::new(LEG).collect();
        let count = |leg| ticks.iter().filter(|t| t.leg == leg).count();
        let per_burst = (400 / BURST_TICK.as_millis()) as usize;
        assert_eq!(
            (0..6).map(count).collect::<Vec<_>>(),
            [WARM, 240, 240, 600, 600, 200 * per_burst]
        );
        assert!(
            ticks
                .windows(2)
                .all(|w| w[0].at < w[1].at && w[1].seq == w[0].seq + 1)
        );
        let starts: Vec<Duration> = (0..6)
            .map(|leg| ticks.iter().find(|t| t.leg == leg).expect("ticks").at)
            .collect();
        let secs = Duration::from_secs;
        assert_eq!(
            starts,
            [secs(0), secs(3), secs(243), secs(483), secs(633), secs(693)]
        );
        assert_eq!(span(LEG), secs(893));
        let locked = |leg: u8, period: Duration| {
            let first = starts[usize::from(leg)];
            ticks
                .iter()
                .filter(|t| t.leg == leg)
                .enumerate()
                .all(|(k, t)| t.at == first + period * k as u32)
        };
        assert!(locked(0, BURST_TICK));
        assert!(locked(1, secs(1)));
        assert!(locked(3, Duration::from_millis(250)));
        assert!(locked(4, Duration::from_millis(100)));
        let jittered: Vec<Duration> = ticks.iter().filter(|t| t.leg == 2).map(|t| t.at).collect();
        assert_eq!(jittered[0], secs(243));
        let mut moved = 0;
        for (k, &at) in jittered.iter().enumerate() {
            let place = secs(243 + k as u64);
            let off = at.abs_diff(place);
            assert!(off <= Duration::from_millis(150), "tick {k} {off:?} off");
            moved += usize::from(off > Duration::from_millis(1));
        }
        assert!(moved > 200, "{moved} of 240 moved");
        let again: Vec<Tick> = Ticks::new(LEG).collect();
        assert_eq!(again, ticks, "the same instants on every run");
        let bursts: Vec<Duration> = ticks.iter().filter(|t| t.leg == 5).map(|t| t.at).collect();
        for (b, burst) in bursts.chunks(per_burst).enumerate() {
            let start = secs(693 + b as u64);
            assert_eq!(burst[0], start, "burst {b}");
            assert_eq!(burst[per_burst - 1], start + Duration::from_millis(398));
        }
    }

    #[test]
    fn a_legs_name_says_its_rate() {
        let names: Vec<String> = LEG.iter().map(|leg| leg.name()).collect();
        assert_eq!(
            names,
            ["warmup", "1hz", "1hz-j150", "4hz", "10hz", "burst400-600"]
        );
        let empty = Leg::Bursts {
            on: Duration::from_millis(400),
            off: Duration::from_millis(600),
            count: 0,
        };
        assert_eq!(empty.span(), Duration::ZERO);
        assert_eq!(Ticks::new(&[]).next(), None);
    }

    /// A tick's word: its number (20 bits), its leg (4) and its time in
    /// whole microseconds (40); never 0, so 0 is no tick.
    #[test]
    fn a_tick_packs_into_one_word() {
        assert_eq!(Tick::unpack(0), None);
        for tick in [
            Tick {
                seq: 1,
                leg: 0,
                at: Duration::ZERO,
            },
            Tick {
                seq: 41_680,
                leg: 4,
                at: Duration::from_micros(3_600_000_123),
            },
            Tick {
                seq: (1 << 20) - 1,
                leg: 15,
                at: Duration::from_micros((1 << 40) - 1),
            },
        ] {
            assert_ne!(tick.pack(), 0);
            assert_eq!(Tick::unpack(tick.pack()), Some(tick));
        }
        let sub_micro = Tick {
            seq: 2,
            leg: 1,
            at: Duration::from_nanos(1_999),
        };
        assert_eq!(
            Tick::unpack(sub_micro.pack()).map(|t| t.at),
            Some(Duration::from_micros(1))
        );
    }

    /// The lone tour: home (the adaptive panel), then the others fastest
    /// first, each windowed and holding 20 s of ticks and the tail; with
    /// the leg, the fastest fixed-rate display holds the leg instead.
    #[test]
    fn the_lone_tour_visits_each_display_once_and_the_leg_goes_to_the_fastest_fixed_one() {
        let shape = |arms: &[crate::tour::Arm]| {
            arms.iter()
                .map(|arm| (arm.label, arm.screen, arm.display.hz, arm.mode, arm.hold))
                .collect::<Vec<_>>()
        };
        let short = span(CONTROL) + TAIL;
        let arms = plan(&rig(), &walled);
        assert_eq!(
            shape(&arms),
            [
                ('A', 1, 120, Mode::Windowed, short),
                ('B', 2, 165, Mode::Windowed, short),
                ('C', 0, 75, Mode::Windowed, short),
            ]
        );
        assert_eq!(legs(&arms), [CONTROL, CONTROL, CONTROL]);
        let long = plan_leg(&rig(), &walled);
        assert_eq!(long[1].hold, span(LEG) + TAIL);
        assert_eq!(legs(&long), [CONTROL, LEG, CONTROL]);
        assert_eq!(
            describe(&long),
            "lone ticks: A warmup+1hz B warmup+1hz+1hz-j150+4hz+10hz+burst400-600 C warmup+1hz"
        );
        // Only adaptive displays: no arm for the leg, so no tour (the tick
        // thread says so and the run fails); without the leg, a tour. No
        // display known: no tour.
        let panels = [display(120.0, true), display(60.0, true)];
        assert!(plan_leg(&panels, &walled).is_empty());
        assert_eq!(legs(&plan(&panels, &walled)), [CONTROL, CONTROL]);
        assert!(plan_leg(&[None, None], &walled).is_empty());
        assert!(plan(&[None, None], &walled).is_empty());
    }

    /// An arm's first tick is 550 ms past the readout's next whole second,
    /// more than half a second on.
    #[test]
    fn an_arm_starts_550_ms_past_a_second() {
        let ms = Duration::from_millis;
        for (now, first) in [(0, 1_550), (999, 1_550), (1_000, 2_550), (10_600, 11_550)] {
            assert_eq!(first_tick(ms(now)), ms(first), "{now} ms");
            assert!(first_tick(ms(now)) > ms(now) + ms(550));
        }
    }

    /// The line an offline reading splits the trace by: exactly this text.
    #[test]
    fn an_arms_line_names_its_display_its_ticks_and_its_start() {
        let fast = display(165.1, false).expect("a display");
        let ran = Ran {
            sent: 41_680,
            late: 3,
            stopped: Stopped::Ended,
        };
        let start = Duration::from_millis(31_500);
        assert_eq!(
            arm_line('B', fast, start, ran),
            format!(
                "lone B (165 Hz fixed, period {} ns): 41680 ticks from 31.500000 s, 3 sent late",
                fast.period_ns
            )
        );
        let left = Ran {
            stopped: Stopped::Left,
            ..ran
        };
        assert!(arm_line('B', fast, start, left).ends_with("; the arm ended before its ticks"));
    }

    /// Short legs for [`run_arm`]'s tests: five ticks 2 ms apart.
    static FIVE: &[Leg] = &[Leg::Locked {
        period: Duration::from_millis(2),
        span: Duration::from_millis(10),
    }];

    /// An arm held to its end: each tick's word says when it was due, on
    /// the readout's clock from the arm's start, in order.
    #[test]
    fn an_arm_held_sends_each_tick_due_from_its_start() {
        let watch = Watch::default();
        watch.set_tour(TourStatus::Hold('B'));
        let stop = AtomicBool::new(false);
        let opened = Instant::now();
        let start = opened.elapsed() + Duration::from_millis(1);
        let mut words = Vec::new();
        let mut deliver = |word| {
            words.push(word);
            true
        };
        let ran = run_arm(FIVE, start, &stop, &watch, 'B', &mut deliver, opened);
        assert_eq!((ran.sent, ran.stopped), (5, Stopped::Ended));
        assert!(ran.late <= ran.sent);
        let ticks: Vec<Tick> = words
            .iter()
            .filter_map(|&word| Tick::unpack(word))
            .collect();
        assert_eq!(ticks.len(), 5);
        for (k, tick) in ticks.iter().enumerate() {
            assert_eq!(tick.seq as usize, k + 1);
            let due = start + Duration::from_millis(2 * k as u64);
            assert_eq!(tick.at, Duration::from_micros(due.as_micros() as u64));
        }
    }

    /// An arm the tour leaves stops its ticks; one the window refuses too.
    #[test]
    fn an_arm_stops_when_the_tour_leaves_it_or_the_window_refuses() {
        let watch = Arc::new(Watch::default());
        watch.set_tour(TourStatus::Hold('B'));
        let stop = AtomicBool::new(false);
        let opened = Instant::now();
        let moving = Arc::clone(&watch);
        let mut sent = 0;
        let mut deliver = |_| {
            sent += 1;
            if sent == 2 {
                moving.set_tour(TourStatus::Hold('C'));
            }
            true
        };
        let ran = run_arm(
            FIVE,
            opened.elapsed(),
            &stop,
            &watch,
            'B',
            &mut deliver,
            opened,
        );
        assert_eq!((ran.sent, ran.stopped), (2, Stopped::Left));
        watch.set_tour(TourStatus::Hold('B'));
        let mut refuse = |_| false;
        let ran = run_arm(
            FIVE,
            opened.elapsed(),
            &stop,
            &watch,
            'B',
            &mut refuse,
            opened,
        );
        assert_eq!((ran.sent, ran.stopped), (0, Stopped::Refused));
    }
}
