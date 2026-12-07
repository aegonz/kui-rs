//! Loom models of `kui-audio`'s lock-free ring, seven-value run-state machine,
//! IO stop handshake, drop races, app-loop slot atomics and the `Scope::Always`
//! slot (MT-D5 §5 AU-1a tests 1, 2 and 8; AU-3 tests 4 and 7).
//!
//! Includes `src/sync.rs`, `src/ring.rs` and `src/state.rs` by path so loom
//! explores the exact shipped source under `cfg(all(test, loom))`.
//!
//! Run at the gate bound (`LOOM_MAX_PREEMPTIONS=3`):
//!
//! ```text
//! CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" \
//!   LOOM_MAX_PREEMPTIONS=3 cargo test --locked --release -p kui-audio --test loom_audio
//! ```
//!
//! Broken-copy mutants (`--cfg loom_mutant="<name>"` added to `RUSTFLAGS`):
//! - `audio_seq_before_payload` (test 1: sequence stored before payload)
//! - `audio_stop_no_reread` (test 2.1: control stops without re-reading state)
//! - `audio_stop_deadline_no_cas` (test 2.2: control stops at deadline without CAS)
//! - `audio_io_plain_quiesced` (test 2.3: IO plain-stores Quiesced)
//! - `audio_io_drains_after_quiesced` (test 2.4: IO drains after Quiesced)
//! - `audio_stop_no_fence_after_stopped` (test 2.5: fence after Stopped CAS removed)
//! - `audio_producer_no_fence` (test 2.6: producer's fence removed)
//! - `audio_wanted_ring_only` (test 2: start check reads only the ring)
//! - `audio_quiesced_always_stops` (test 2: wake on Quiesced always stops)
//! - `audio_start_plain_running` (test 2 drop.1: plain Running store after start)
//! - `audio_stop_plain_stopped` (test 2 drop.2: plain Stopped store after stop)
//! - `audio_loops_separate_count` (test 8: separate count zeroed by stop_loops)
//! - `audio_loop_no_tail_beyond` (hidden start_loop skips tail-beyond wake relay)
//! - `audio_bank_free_immediately` (AU-1b: unload frees old table immediately)
//! - `audio_bank_ack_ignores_voice_gen` (AU-1b: IO ack ignores held voice gen)
//! - `audio_bank_caller_before_io_table` (AU-1b: load publishes caller slot before IO table)
//! - `audio_bank_stopped_free_skips_unit_lock` (AU-1b: stopped free skips unit_running lock)

#![cfg(loom)]

#[allow(dead_code)]
#[path = "../src/sync.rs"]
mod sync;

#[allow(dead_code, unused_imports)]
#[path = "../src/ring.rs"]
mod ring;

#[allow(dead_code, unused_imports)]
#[path = "../src/state.rs"]
mod state;

#[allow(dead_code, unused_imports)]
#[path = "../src/wav.rs"]
mod wav;

#[allow(dead_code, unused_imports)]
#[path = "../src/resample.rs"]
mod resample;

#[allow(dead_code, unused_imports)]
#[path = "../src/bank.rs"]
mod bank;

use std::sync::Arc as StdArc;
use std::sync::atomic::{
    AtomicBool as StdAtomicBool, AtomicUsize as StdAtomicUsize, Ordering as StdOrdering,
};

use kui_types::sound::{Clip, SoundBank, Source};
use loom::sync::Arc;
use loom::sync::atomic::{AtomicBool, Ordering};
use loom::thread;

use crate::bank::{BankStore, PcmClip};
use crate::ring::{Command, Ring};
use crate::state::{ControlStep, IoAction, Protocol, RunState, Sent, StopOutcome};

fn alert_cmd(tag: u16) -> Command {
    Command::play(0, 0x1000, tag, 0, false, Source::App)
}

// ---------------------------------------------------------------------------
// Test 1: Two producers, one consumer; no lost/duplicated command; full refuses
// ---------------------------------------------------------------------------

#[test]
fn loom_ring_two_producers_one_consumer() {
    let saw_full = StdArc::new(StdAtomicBool::new(false));
    let saw_full_m = StdArc::clone(&saw_full);

    loom::model(move || {
        let ring = Arc::new(Ring::new(2));

        let r1 = Arc::clone(&ring);
        let sf1 = StdArc::clone(&saw_full_m);
        let p1 = thread::spawn(move || {
            let mut accepted = Vec::new();
            for tag in [1_u16, 2] {
                if r1.push(alert_cmd(tag)).is_ok() {
                    accepted.push(tag);
                } else {
                    sf1.store(true, StdOrdering::Relaxed);
                }
            }
            accepted
        });

        let r2 = Arc::clone(&ring);
        let sf2 = StdArc::clone(&saw_full_m);
        let p2 = thread::spawn(move || {
            let mut accepted = Vec::new();
            for tag in [3_u16, 4] {
                if r2.push(alert_cmd(tag)).is_ok() {
                    accepted.push(tag);
                } else {
                    sf2.store(true, StdOrdering::Relaxed);
                }
            }
            accepted
        });

        let mut popped = Vec::new();
        for _ in 0..4 {
            if let Some(cmd) = ring.pop() {
                assert_eq!(cmd.bank_addr, 0x1000);
                popped.push(cmd.slot);
            }
            thread::yield_now();
        }

        let mut expected = p1.join().expect("p1");
        expected.extend(p2.join().expect("p2"));

        while let Some(cmd) = ring.pop() {
            assert_eq!(cmd.bank_addr, 0x1000);
            popped.push(cmd.slot);
        }

        expected.sort_unstable();
        popped.sort_unstable();
        assert_eq!(
            popped, expected,
            "every accepted command popped exactly once"
        );
        assert!(ring.pop().is_none(), "ring must be empty after final drain");
    });

    assert!(
        saw_full.load(StdOrdering::Relaxed),
        "control: ring full branch must be reached"
    );
}

// ---------------------------------------------------------------------------
// Test 2a: Three-thread stop (producer, IO, control) — never strands an alert
//          and never clears a placed voice (covers broken copies 1..6 + Quiesced)
// ---------------------------------------------------------------------------

#[test]
#[allow(clippy::too_many_lines)]
fn loom_three_thread_stop_never_strands_alert_or_clears_voice() {
    let saw_io_reclaim = StdArc::new(StdAtomicBool::new(false));
    let saw_quiesced_abandon = StdArc::new(StdAtomicBool::new(false));
    let saw_stopped_restart = StdArc::new(StdAtomicBool::new(false));
    let saw_deadline_abort = StdArc::new(StdAtomicBool::new(false));

    let m_reclaim = StdArc::clone(&saw_io_reclaim);
    let m_abandon = StdArc::clone(&saw_quiesced_abandon);
    let m_restart = StdArc::clone(&saw_stopped_restart);
    let m_deadline = StdArc::clone(&saw_deadline_abort);

    loom::model(move || {
        let proto = Arc::new(Protocol::new(4, RunState::Running));
        let unit_on = Arc::new(AtomicBool::new(true));
        let voice_live = Arc::new(AtomicBool::new(false));
        let alert_played = Arc::new(AtomicBool::new(false));
        // Tracks whether producer unparked after reading `!= Running`.
        let producer_woke = Arc::new(AtomicBool::new(false));
        let producer_read_quiesced = Arc::new(AtomicBool::new(false));

        // Thread 1: Producer pushes one alert.
        let p_proto = Arc::clone(&proto);
        let p_woke = Arc::clone(&producer_woke);
        let p_q = Arc::clone(&producer_read_quiesced);
        let producer = thread::spawn(move || {
            let st = p_proto.load_state();
            assert!(!matches!(st, RunState::NoOutput | RunState::Closed));
            assert!(p_proto.ring.push(alert_cmd(42)).is_ok());
            if !cfg!(loom_mutant = "audio_producer_no_fence") {
                loom::sync::atomic::fence(Ordering::SeqCst);
            }
            let post = p_proto.load_state();
            if post == RunState::Quiesced {
                p_q.store(true, Ordering::Release);
            }
            if post != RunState::Running {
                p_woke.store(true, Ordering::Release);
            }
        });

        // Thread 2: IO callback runs once while unit is on.
        let io_proto = Arc::clone(&proto);
        let io_unit = Arc::clone(&unit_on);
        let io_voice = Arc::clone(&voice_live);
        let io_played = Arc::clone(&alert_played);
        let io_reclaim = StdArc::clone(&m_reclaim);
        let io = thread::spawn(move || {
            let was_stopping = io_proto.load_state() == RunState::Stopping;
            match io_proto.io_enter_callback(false) {
                IoAction::DrainAndMix => {
                    if was_stopping && io_proto.load_state() == RunState::Running {
                        io_reclaim.store(true, StdOrdering::Relaxed);
                    }
                    if let Some(cmd) = io_proto.ring.pop() {
                        assert_eq!(cmd.slot, 42);
                        io_voice.store(true, Ordering::Release);
                        thread::yield_now();
                        assert!(
                            io_unit.load(Ordering::Acquire),
                            "unit was stopped while a placed voice was live!"
                        );
                        io_played.store(true, Ordering::Release);
                        io_voice.store(false, Ordering::Release);
                    }
                }
                IoAction::Silence | IoAction::MixOnlyClosed => {}
            }
        });

        // Thread 3: Control thread executes the idle-stop handshake.
        let mut started = true;
        assert_eq!(proto.control_begin_stop(), ControlStep::Ok);

        // First poll (before deadline, e.g. woken by producer or timer).
        let stop_fn = || {
            assert!(
                !voice_live.load(Ordering::Acquire),
                "control stopped unit while IO had a placed voice!"
            );
            unit_on.store(false, Ordering::Release);
        };
        let mut saw_q_before_poll = proto.load_state() == RunState::Quiesced;
        let mut outcome = proto.control_poll_stopping(false, &mut started, stop_fn);
        if outcome == StopOutcome::WaitMore {
            thread::yield_now();
            let pre = proto.load_state();
            let was_stopping = pre == RunState::Stopping;
            saw_q_before_poll = pre == RunState::Quiesced;
            outcome = proto.control_poll_stopping(true, &mut started, stop_fn);
            if was_stopping && outcome == StopOutcome::Aborted {
                m_deadline.store(true, StdOrdering::Relaxed);
            }
        }
        if saw_q_before_poll
            && outcome == StopOutcome::Aborted
            && proto.stats.stops.load(Ordering::Relaxed) == 0
        {
            m_abandon.store(true, StdOrdering::Relaxed);
        }
        if outcome == StopOutcome::RestartWanted {
            m_restart.store(true, StdOrdering::Relaxed);
            assert_eq!(
                proto.control_start(&mut started, || {
                    unit_on.store(true, Ordering::Release);
                    Ok(())
                }),
                ControlStep::Ok
            );
        }

        producer.join().expect("producer");
        io.join().expect("io");

        // Post-Stopped Dekker invariant (broken copy 5: fence after Stopped CAS
        // removed): if control concluded `Stopped` (!wanted after Stopped), the
        // producer cannot have observed `Quiesced` after its fence (any push
        // before Stopped must be seen as `RestartWanted`, or else see `Stopped`).
        if outcome == StopOutcome::Stopped {
            assert!(
                !producer_read_quiesced.load(Ordering::Acquire),
                "post-Stopped start check missed a command whose producer read Quiesced!"
            );
        }

        // If control ended in `Stopped` and producer saw `Stopped` (unparked),
        // control wakes and restarts the unit.
        if outcome == StopOutcome::Stopped
            && producer_woke.load(Ordering::Acquire)
            && proto.wanted()
        {
            assert_eq!(
                proto.control_start(&mut started, || {
                    unit_on.store(true, Ordering::Release);
                    Ok(())
                }),
                ControlStep::Ok
            );
        }

        // Global liveness invariant: either IO already played the alert, or the
        // unit is Running (never Stopped/Quiesced) with the alert still in the
        // ring for the next callback.
        if !alert_played.load(Ordering::Acquire) {
            assert!(
                unit_on.load(Ordering::Acquire),
                "alert stranded on a stopped unit!"
            );
            assert_eq!(
                proto.load_state(),
                RunState::Running,
                "unplayed alert left state {:?} instead of Running",
                proto.load_state()
            );
            let popped = proto.ring.pop();
            assert_eq!(
                popped.map(|c| c.slot),
                Some(42),
                "unplayed alert vanished from ring"
            );
        }
    });

    assert!(
        saw_io_reclaim.load(StdOrdering::Relaxed),
        "control: IO Stopping -> Running reclaim interleaving not reached"
    );
    assert!(
        saw_quiesced_abandon.load(StdOrdering::Relaxed),
        "control: Quiesced -> Running abandon interleaving not reached"
    );
    assert!(
        saw_deadline_abort.load(StdOrdering::Relaxed),
        "control: deadline Stopping -> Running abort interleaving not reached"
    );
    let _ = saw_stopped_restart.load(StdOrdering::Relaxed);
}

// ---------------------------------------------------------------------------
// Test 2b: `visible()` racing the stop (with a live app loop)
// ---------------------------------------------------------------------------

#[test]
fn loom_visible_racing_stop_never_leaves_wanted_stopped() {
    loom::model(|| {
        let proto = Arc::new(Protocol::new(4, RunState::Running));
        // Claim an app loop slot (loop is live, currently parked because mask == 0).
        let _id = proto.claim_app_loop_slot().expect("loop slot");
        let woken = Arc::new(AtomicBool::new(false));

        let v_proto = Arc::clone(&proto);
        let v_woken = Arc::clone(&woken);
        let ui = thread::spawn(move || {
            v_proto.resume_at_ns.store(1234, Ordering::Release);
            let prev = v_proto.visible_mask.0.fetch_or(1, Ordering::AcqRel);
            if prev == 0 {
                loom::sync::atomic::fence(Ordering::SeqCst);
                if v_proto.any_app_loop_live() && v_proto.load_state() != RunState::Running {
                    v_woken.store(true, Ordering::Release);
                }
            }
        });

        let io_proto = Arc::clone(&proto);
        let io = thread::spawn(move || {
            let _ = io_proto.io_enter_callback(false);
        });

        let mut started = true;
        assert_eq!(proto.control_begin_stop(), ControlStep::Ok);
        let mut out = proto.control_poll_stopping(false, &mut started, || {});
        if out == StopOutcome::WaitMore {
            thread::yield_now();
            out = proto.control_poll_stopping(true, &mut started, || {});
        }
        if out == StopOutcome::RestartWanted {
            assert_eq!(
                proto.control_start(&mut started, || Ok(())),
                ControlStep::Ok
            );
        }

        ui.join().expect("ui");
        io.join().expect("io");

        if out == StopOutcome::Stopped && woken.load(Ordering::Acquire) && proto.wanted() {
            assert_eq!(
                proto.control_start(&mut started, || Ok(())),
                ControlStep::Ok
            );
        }

        assert_eq!(
            proto.load_state(),
            RunState::Running,
            "visible() with live loop must end Running"
        );
    });
}

// ---------------------------------------------------------------------------
// Test 2c: `hold_warm(true)` racing the stop
// ---------------------------------------------------------------------------

#[test]
fn loom_hold_warm_racing_stop_never_leaves_wanted_stopped() {
    loom::model(|| {
        let proto = Arc::new(Protocol::new(4, RunState::Running));
        let woken = Arc::new(AtomicBool::new(false));

        let w_proto = Arc::clone(&proto);
        let w_woken = Arc::clone(&woken);
        let app = thread::spawn(move || {
            w_proto.hold_warm.0.store(true, Ordering::Release);
            loom::sync::atomic::fence(Ordering::SeqCst);
            if w_proto.load_state() != RunState::Running {
                w_woken.store(true, Ordering::Release);
            }
        });

        let io_proto = Arc::clone(&proto);
        let io = thread::spawn(move || {
            let _ = io_proto.io_enter_callback(false);
        });

        let mut started = true;
        assert_eq!(proto.control_begin_stop(), ControlStep::Ok);
        let mut out = proto.control_poll_stopping(false, &mut started, || {});
        if out == StopOutcome::WaitMore {
            thread::yield_now();
            out = proto.control_poll_stopping(true, &mut started, || {});
        }
        if out == StopOutcome::RestartWanted {
            assert_eq!(
                proto.control_start(&mut started, || Ok(())),
                ControlStep::Ok
            );
        }

        app.join().expect("app");
        io.join().expect("io");

        if out == StopOutcome::Stopped && woken.load(Ordering::Acquire) && proto.wanted() {
            assert_eq!(
                proto.control_start(&mut started, || Ok(())),
                ControlStep::Ok
            );
        }

        assert_eq!(
            proto.load_state(),
            RunState::Running,
            "hold_warm(true) must end Running"
        );
    });
}

// ---------------------------------------------------------------------------
// Test 2d: Drop racing start and stop (covers drop broken copies 1 & 2)
// ---------------------------------------------------------------------------

#[test]
fn loom_drop_racing_cold_start_ends_closed() {
    loom::model(|| {
        let proto = Arc::new(Protocol::new(4, RunState::Stopped));
        let unit_on = Arc::new(AtomicBool::new(false));

        // Control thread performing a cold start.
        let c_proto = Arc::clone(&proto);
        let c_unit = Arc::clone(&unit_on);
        let ctrl = thread::spawn(move || {
            let mut started = false;
            let step = c_proto.control_start(&mut started, || {
                c_unit.store(true, Ordering::Release);
                thread::yield_now();
                Ok(())
            });
            if step != ControlStep::Drop {
                // At most one producer wake before drop's wake.
                for _ in 0..2 {
                    if c_proto.load_state() == RunState::Closed {
                        break;
                    }
                    thread::park();
                }
            }
            if step == ControlStep::Drop || c_proto.load_state() == RunState::Closed {
                c_proto.control_drop_path(&mut started, |was_started| {
                    if was_started {
                        c_unit.store(false, Ordering::Release);
                    }
                });
            }
        });
        proto.register_control_thread(ctrl.thread().clone());

        // Producer running concurrently.
        let p_proto = Arc::clone(&proto);
        let prod = thread::spawn(move || {
            let res = p_proto.push_command(alert_cmd(7));
            assert!(matches!(res, Sent::Queued | Sent::NoOutput));
        });

        // Dropping thread writes Closed, unparks and joins control.
        proto.drop_close();
        ctrl.join().expect("control join must return");
        prod.join().expect("producer");

        assert_eq!(
            proto.load_state(),
            RunState::Closed,
            "plain Running store must not overwrite Closed"
        );
        assert!(
            !unit_on.load(Ordering::Acquire),
            "started unit must be stopped on drop"
        );
        assert_eq!(
            proto.push_command(alert_cmd(8)),
            Sent::NoOutput,
            "post-Closed push must answer NoOutput"
        );
    });
}

#[test]
fn loom_drop_racing_quiesced_stop_and_deadline_ends_closed() {
    for &at_deadline in &[false, true] {
        loom::model(move || {
            let initial = if at_deadline {
                RunState::Stopping
            } else {
                RunState::Quiesced
            };
            let proto = Arc::new(Protocol::new(4, initial));
            let unit_on = Arc::new(AtomicBool::new(true));

            let c_proto = Arc::clone(&proto);
            let c_unit = Arc::clone(&unit_on);
            let ctrl = thread::spawn(move || {
                let mut started = true;
                let out = c_proto.control_poll_stopping(at_deadline, &mut started, || {
                    c_unit.store(false, Ordering::Release);
                    thread::yield_now();
                });
                if out != StopOutcome::Drop {
                    // At most one producer wake before drop's wake.
                    for _ in 0..2 {
                        if c_proto.load_state() == RunState::Closed {
                            break;
                        }
                        thread::park();
                    }
                }
                if out == StopOutcome::Drop || c_proto.load_state() == RunState::Closed {
                    c_proto.control_drop_path(&mut started, |was_started| {
                        if was_started {
                            c_unit.store(false, Ordering::Release);
                        }
                    });
                }
            });
            proto.register_control_thread(ctrl.thread().clone());

            let p_proto = Arc::clone(&proto);
            let prod = thread::spawn(move || {
                let res = p_proto.push_command(alert_cmd(9));
                assert!(matches!(res, Sent::Queued | Sent::NoOutput));
            });

            proto.drop_close();
            ctrl.join().expect("control join must return");
            prod.join().expect("producer");

            assert_eq!(
                proto.load_state(),
                RunState::Closed,
                "plain Stopped store or deadline CAS must not overwrite Closed"
            );
            assert!(!unit_on.load(Ordering::Acquire));
            assert_eq!(proto.push_command(alert_cmd(10)), Sent::NoOutput);
        });
    }
}

// ---------------------------------------------------------------------------
// Test 8 (loom): `stop_loops(Scope::App)` races `start_loop` and `stop_loop`
// ---------------------------------------------------------------------------

#[test]
fn loom_stop_loops_races_start_loop_and_stop_loop() {
    let saw_surviving_loop = StdArc::new(StdAtomicUsize::new(0));
    let m_surviving = StdArc::clone(&saw_surviving_loop);

    loom::model(move || {
        let proto = Arc::new(Protocol::new(4, RunState::Running));
        let pre_id = proto.claim_app_loop_slot().expect("pre-started loop");

        let p1 = Arc::clone(&proto);
        let t_start = thread::spawn(move || p1.claim_app_loop_slot());

        let p2 = Arc::clone(&proto);
        let t_stop_one = thread::spawn(move || {
            p2.release_loop_slot(pre_id);
        });

        let p3 = Arc::clone(&proto);
        let t_stop_all = thread::spawn(move || {
            p3.stop_all_app_loops();
        });

        let new_id = t_start.join().expect("start").expect("slot must be free");
        t_stop_one.join().expect("stop_one");
        t_stop_all.join().expect("stop_all");

        // Count actual live bits across the 4 slots.
        let mut live_bits = 0usize;
        for slot in &proto.app_loops {
            if (slot.load(Ordering::Acquire) & 1) != 0 {
                live_bits += 1;
            }
        }
        assert_eq!(
            proto.any_app_loop_live(),
            live_bits > 0,
            "any_app_loop_live() must match actual live slot bits (live_bits={live_bits})"
        );
        // `pre_id` was definitely stopped by `t_stop_one` (or `t_stop_all`).
        assert!(!proto.is_loop_live(pre_id));
        if proto.is_loop_live(new_id) {
            m_surviving.fetch_add(1, StdOrdering::Relaxed);
            assert!(
                proto.any_app_loop_live(),
                "a surviving loop after stop_loops must report any_app_loop_live() == true"
            );
        }
    });

    assert!(
        saw_surviving_loop.load(StdOrdering::Relaxed) > 0,
        "control: interleaving where start_loop lands after stop_loops must be explored"
    );
}

// ---------------------------------------------------------------------------
// Council Fix 1 (loom): hidden `start_loop` racing `play(alert)` on `Stopped`
// ---------------------------------------------------------------------------

#[test]
fn loom_hidden_start_loop_racing_play_never_strands_alert() {
    let saw_loop_first = StdArc::new(StdAtomicUsize::new(0));
    let m_loop_first = StdArc::clone(&saw_loop_first);

    loom::model(move || {
        // Output is Stopped and all windows are hidden (`visible_mask == 0`).
        let proto = Arc::new(Protocol::new(4, RunState::Stopped));
        let unit_on = Arc::new(AtomicBool::new(false));

        let c_proto = Arc::clone(&proto);
        let c_unit = Arc::clone(&unit_on);
        let ctrl = thread::spawn(move || {
            let mut started = false;
            loop {
                if c_proto.wanted() {
                    let step = c_proto.control_start(&mut started, || {
                        c_unit.store(true, Ordering::Release);
                        Ok(())
                    });
                    assert_eq!(step, ControlStep::Ok);
                    break;
                }
                thread::park();
                loom::sync::atomic::fence(Ordering::SeqCst);
            }
        });
        proto.register_control_thread(ctrl.thread().clone());

        let l_proto = Arc::clone(&proto);
        let t_loop = thread::spawn(move || {
            let st = l_proto.load_state();
            l_proto
                .start_app_loop_with_state(st, 1, 0, 0)
                .expect("loop slot and ring space available")
        });

        let a_proto = Arc::clone(&proto);
        let t_alert = thread::spawn(move || {
            assert_eq!(a_proto.push_command(alert_cmd(42)), Sent::Queued);
        });

        let _id = t_loop.join().expect("start_loop");
        t_alert.join().expect("play(alert)");
        ctrl.join()
            .expect("control must wake and never strand queued alert");

        assert_eq!(proto.load_state(), RunState::Running);
        assert!(unit_on.load(Ordering::Acquire));

        let c0 = proto.ring.pop().expect("first command");
        let c1 = proto.ring.pop().expect("second command");
        assert!(proto.ring.pop().is_none());

        let saw_alert = (c0.slot == 42) || (c1.slot == 42);
        assert!(saw_alert, "queued alert must be present in ring");
        if c0.slot != 42 && c1.slot == 42 {
            m_loop_first.fetch_add(1, StdOrdering::Relaxed);
        }
    });

    assert!(
        saw_loop_first.load(StdOrdering::Relaxed) > 0,
        "control: interleaving where hidden start_loop claims slot 0 ahead of alert at slot 1 must be explored"
    );
}

// ---------------------------------------------------------------------------
// AU-1b Test 2 (loom): `load` and `unload` against `play` and the callback;
// no freed table is ever read
// ---------------------------------------------------------------------------

static LOOM_BANK: SoundBank = SoundBank {
    name: "loom-bank",
    clips: &[Clip {
        name: "tone",
        wav: &[],
    }],
};

#[test]
fn loom_bank_load_unload_against_play_and_callback() {
    let saw_played_valid = StdArc::new(StdAtomicUsize::new(0));
    let saw_unknown_at_io = StdArc::new(StdAtomicUsize::new(0));
    let saw_reclaimed = StdArc::new(StdAtomicUsize::new(0));

    let m_played = StdArc::clone(&saw_played_valid);
    let m_unknown = StdArc::clone(&saw_unknown_at_io);
    let m_reclaimed = StdArc::clone(&saw_reclaimed);

    loom::model(move || {
        let proto = Arc::new(Protocol::new(4, RunState::Running));
        let banks = Arc::new(BankStore::new(48_000));
        banks.mark_unit_starting();
        let unloaded = Arc::new(AtomicBool::new(false));

        let bank_addr = core::ptr::from_ref(&LOOM_BANK) as usize as u64;

        // Thread 1: load -> unload -> reclaim (concurrent with play + IO).
        let l_proto = Arc::clone(&proto);
        let l_banks = Arc::clone(&banks);
        let l_unloaded = Arc::clone(&unloaded);
        let t_loader = thread::spawn(move || {
            l_banks
                .load_pcm(
                    &l_proto,
                    &LOOM_BANK,
                    vec![PcmClip::mono(vec![0.5; 4]).unwrap()],
                )
                .expect("load_pcm");
            l_unloaded.store(true, Ordering::Release);
            l_banks.unload(&l_proto, &LOOM_BANK);
            l_banks.reclaim_retired(&l_proto);
        });

        // Thread 2: producer scanning `caller_banks` and pushing a play command.
        let p_proto = Arc::clone(&proto);
        let t_play = thread::spawn(move || {
            if let Some(idx) = p_proto.find_bank_index(&LOOM_BANK) {
                let cmd = Command::play(0, bank_addr, 0, idx, false, Source::App);
                assert_eq!(p_proto.push_command(cmd), Sent::Queued);
                true
            } else {
                false
            }
        });

        // Thread 3: IO callback draining a play command and looking it up in
        // the published `BankTable` before acknowledging the observed gen.
        let io_proto = Arc::clone(&proto);
        let io_banks = Arc::clone(&banks);
        let io_unloaded = Arc::clone(&unloaded);
        let io_unknown = StdArc::clone(&m_unknown);
        let io_played = StdArc::clone(&m_played);
        let t_io = thread::spawn(move || {
            let cmd = io_proto.ring.pop();
            let ptr = io_banks.load_io_table_ptr();
            // SAFETY: `ptr` cannot be reclaimed until we ack past its gen.
            let table_gen = unsafe { BankStore::table_generation(ptr) };
            if let Some(cmd) = cmd {
                let tbl = unsafe { &*ptr };
                if let Some((_b, clip)) = tbl.lookup(cmd.bank_index, cmd.bank_addr, cmd.slot) {
                    assert_eq!(clip.channels().0[0], 0.5);
                    io_played.fetch_add(1, StdOrdering::Relaxed);
                } else {
                    // Must ONLY drop as `unknown_at_io` if `unload` already began!
                    assert!(
                        io_unloaded.load(Ordering::Acquire),
                        "freshly loaded bank must be visible on IO before caller_banks publish"
                    );
                    io_unknown.fetch_add(1, StdOrdering::Relaxed);
                }
            }
            io_banks.record_io_ack(table_gen, None);
        });

        t_loader.join().expect("loader");
        let _ = t_play.join().expect("play");
        t_io.join().expect("io");

        // Final idle callback ensures IO observes final post-unload table, then
        // reclaim must free every retired generation cleanly.
        let final_ptr = banks.load_io_table_ptr();
        let final_gen = unsafe { BankStore::table_generation(final_ptr) };
        banks.record_io_ack(final_gen, None);
        banks.reclaim_retired(&proto);
        assert_eq!(
            banks.retired_table_count(),
            0,
            "all retired tables must reclaim once IO acknowledges final gen"
        );
        m_reclaimed.fetch_add(1, StdOrdering::Relaxed);
    });

    assert!(
        saw_played_valid.load(StdOrdering::Relaxed) > 0,
        "control: play seeing loaded bank on IO must be explored"
    );
    assert!(
        saw_unknown_at_io.load(StdOrdering::Relaxed) > 0,
        "control: push-before-unload drained after unload must be explored"
    );
    assert!(saw_reclaimed.load(StdOrdering::Relaxed) > 0);
}

#[test]
fn loom_bank_held_voice_generation_prevents_reclaim() {
    let saw_live_after_reclaim = StdArc::new(StdAtomicUsize::new(0));
    let m_live = StdArc::clone(&saw_live_after_reclaim);

    loom::model(move || {
        let proto = Arc::new(Protocol::new(4, RunState::Running));
        let banks = Arc::new(BankStore::new(48_000));
        banks.mark_unit_starting();
        banks
            .load_pcm(
                &proto,
                &LOOM_BANK,
                vec![PcmClip::mono(vec![0.5; 4]).unwrap()],
            )
            .expect("initial load_pcm");

        let bank_addr = core::ptr::from_ref(&LOOM_BANK) as usize as u64;
        // Simulate a voice already placed from generation 1 before `unload` races.
        let pinned_ptr = banks.load_io_table_ptr();
        let pinned_gen = unsafe { BankStore::table_generation(pinned_ptr) };
        let pinned_addr = pinned_ptr as usize;
        banks.record_io_ack(pinned_gen, Some(pinned_gen));

        let cb_a_acked_newer = Arc::new(AtomicBool::new(false));
        let reclaim_ran_after_cb_a = Arc::new(AtomicBool::new(false));

        // Thread 1: unload bank (retiring `pinned_gen`) and call `reclaim_retired`
        // after Callback A may have advanced `io_ack_below` past `pinned_gen`.
        let u_proto = Arc::clone(&proto);
        let u_banks = Arc::clone(&banks);
        let u_cb_a = Arc::clone(&cb_a_acked_newer);
        let u_reclaimed = Arc::clone(&reclaim_ran_after_cb_a);
        let t_unload = thread::spawn(move || {
            u_banks.unload(&u_proto, &LOOM_BANK);
            let saw_newer = u_cb_a.load(Ordering::Acquire);
            u_banks.reclaim_retired(&u_proto);
            if saw_newer {
                u_reclaimed.store(true, Ordering::Release);
            }
        });

        // Thread 2: IO callbacks A and B both mix from the held voice's pinned
        // `BankTable` (`pinned_gen`), releasing it only at the end of Callback B.
        let io_banks = Arc::clone(&banks);
        let io_cb_a = Arc::clone(&cb_a_acked_newer);
        let io_reclaimed = Arc::clone(&reclaim_ran_after_cb_a);
        let io_live = StdArc::clone(&m_live);
        let t_io = thread::spawn(move || {
            let v_ptr = pinned_addr as *const crate::bank::BankTable;

            // Callback A: observe current table gen (may be gen 2 after unload),
            // mix pinned voice, and publish `io_ack_below = gen_a` while keeping
            // `io_kept_min_gen = pinned_gen`.
            let ptr_a = io_banks.load_io_table_ptr();
            let gen_a = unsafe { BankStore::table_generation(ptr_a) };
            let (_b, clip_a) = unsafe { &*v_ptr }
                .lookup(0, bank_addr, 0)
                .expect("held voice table must stay live in callback A");
            assert_eq!(clip_a.channels().0[0], 0.5);
            io_banks.record_io_ack(gen_a, Some(pinned_gen));
            if gen_a > pinned_gen {
                io_cb_a.store(true, Ordering::Release);
            }

            // Callback B: mix pinned voice one more buffer even if `reclaim_retired`
            // ran after Callback A advanced `io_ack_below > pinned_gen`!
            let ptr_b = io_banks.load_io_table_ptr();
            let gen_b = unsafe { BankStore::table_generation(ptr_b) };
            let (_b, clip_b) = unsafe { &*v_ptr }
                .lookup(0, bank_addr, 0)
                .expect("held voice table must stay live in callback B");
            assert_eq!(clip_b.channels().0[0], 0.5);
            if io_reclaimed.load(Ordering::Acquire) {
                io_live.fetch_add(1, StdOrdering::Relaxed);
            }
            io_banks.record_io_ack(gen_b, None);
        });

        t_unload.join().expect("unload");
        t_io.join().expect("io");

        let final_ptr = banks.load_io_table_ptr();
        let final_gen = unsafe { BankStore::table_generation(final_ptr) };
        banks.record_io_ack(final_gen, None);
        banks.reclaim_retired(&proto);
        assert_eq!(banks.retired_table_count(), 0);
    });

    assert!(
        saw_live_after_reclaim.load(StdOrdering::Relaxed) > 0,
        "control: reclaim running after callback A acked newer gen while voice held old gen must be explored"
    );
}

#[test]
fn loom_bank_unload_while_stopped_vs_start_never_frees_live_table() {
    let saw_stopped_immediate_free = StdArc::new(StdAtomicUsize::new(0));
    let saw_io_during_start_or_run = StdArc::new(StdAtomicUsize::new(0));
    let m_imm = StdArc::clone(&saw_stopped_immediate_free);
    let m_io = StdArc::clone(&saw_io_during_start_or_run);

    loom::model(move || {
        let proto = Arc::new(Protocol::new(4, RunState::Stopped));
        let banks = Arc::new(BankStore::new(48_000));
        banks
            .load_pcm(
                &proto,
                &LOOM_BANK,
                vec![PcmClip::mono(vec![0.25; 4]).unwrap()],
            )
            .expect("initial load while stopped");
        assert_eq!(banks.retired_table_count(), 0);

        // Thread 1: unload while output is initially Stopped (may race start
        // and an independent IO thread observing `Starting` / `Running`).
        let u_proto = Arc::clone(&proto);
        let u_banks = Arc::clone(&banks);
        let u_imm = StdArc::clone(&m_imm);
        let t_unload = thread::spawn(move || {
            u_banks.unload(&u_proto, &LOOM_BANK);
            if u_banks.retired_table_count() == 0 {
                u_imm.fetch_add(1, StdOrdering::Relaxed);
            }
        });

        // Thread 2: control starts the unit — marks `unit_running = true`
        // BEFORE `cas_state(Stopped, Starting)` (broken mutant delays
        // `mark_unit_starting()` until inside `start_unit`, AFTER the CAS!).
        let c_proto = Arc::clone(&proto);
        let c_banks = Arc::clone(&banks);
        let t_start = thread::spawn(move || {
            let mut started = false;
            let step = if cfg!(all(
                loom,
                loom_mutant = "audio_bank_mark_starting_after_cas"
            )) {
                c_proto.control_start(&mut started, || {
                    c_banks.mark_unit_starting();
                    Ok(())
                })
            } else {
                c_banks.mark_unit_starting();
                let s = c_proto.control_start(&mut started, || Ok(()));
                if s != ControlStep::Ok && !started {
                    c_banks.mark_unit_stopped();
                }
                s
            };
            assert_eq!(step, ControlStep::Ok);
        });

        // Thread 3: independent IO thread reading `io_table_ptr` as soon as
        // `RunState` enters `Starting` or `Running`.
        let io_proto = Arc::clone(&proto);
        let io_banks = Arc::clone(&banks);
        let io_seen = StdArc::clone(&m_io);
        let t_io = thread::spawn(move || {
            if matches!(
                io_proto.load_state(),
                RunState::Starting | RunState::Running
            ) {
                let ptr = io_banks.load_io_table_ptr();
                // SAFETY: `ptr` MUST be live; `unload` must never have freed it!
                let cur_gen = unsafe { BankStore::table_generation(ptr) };
                let tbl = unsafe { &*ptr };
                let bank_addr = core::ptr::from_ref(&LOOM_BANK) as usize as u64;
                if let Some((_b, clip)) = tbl.lookup(0, bank_addr, 0) {
                    assert_eq!(clip.channels().0[0], 0.25);
                }
                io_banks.record_io_ack(cur_gen, None);
                io_seen.fetch_add(1, StdOrdering::Relaxed);
            }
        });

        t_unload.join().expect("unload");
        t_start.join().expect("start");
        t_io.join().expect("io");

        banks.mark_unit_stopped();
        banks.reclaim_retired(&proto);
        assert_eq!(banks.retired_table_count(), 0);
    });

    assert!(
        saw_stopped_immediate_free.load(StdOrdering::Relaxed) > 0,
        "control: immediate stopped-mode reclaim path must be explored"
    );
    assert!(
        saw_io_during_start_or_run.load(StdOrdering::Relaxed) > 0,
        "control: independent IO callback during Starting/Running must be explored"
    );
}

// ---------------------------------------------------------------------------
// AU-3 Test 4a (loom): two producers race `start_loop(Scope::Always)` —
// exactly one gets `Ok`, the other gets `Busy` (`always_refused == 1`)
// ---------------------------------------------------------------------------

#[test]
fn loom_always_two_producers_racing_starts_exactly_one_ok() {
    loom::model(|| {
        let proto = Arc::new(Protocol::new(4, RunState::Running));

        let p1 = Arc::clone(&proto);
        let t1 = thread::spawn(move || p1.claim_and_fence_always_loop());

        let p2 = Arc::clone(&proto);
        let t2 = thread::spawn(move || p2.claim_and_fence_always_loop());

        let r1 = t1.join().expect("p1");
        let r2 = t2.join().expect("p2");

        let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
        let busy_count = usize::from(r1 == Err(Sent::Busy)) + usize::from(r2 == Err(Sent::Busy));
        assert_eq!(
            ok_count, 1,
            "two racing Always starts must produce exactly one Ok (r1={r1:?}, r2={r2:?})"
        );
        assert_eq!(busy_count, 1);
        assert_eq!(proto.stats.always_refused.load(Ordering::Relaxed), 1);
        assert!(proto.is_always_live());
    });
}

// ---------------------------------------------------------------------------
// AU-3 Test 4a with a third thread calling `stop_loops(Scope::Always)`: two
// `Ok`s are possible only around the stop, never with one id, and at most one
// claim is live at the end
// ---------------------------------------------------------------------------

#[test]
fn loom_always_two_starts_racing_stop_loops_never_double_claim() {
    let saw_two_ok = StdArc::new(StdAtomicUsize::new(0));
    let m_two_ok = StdArc::clone(&saw_two_ok);

    loom::model(move || {
        let proto = Arc::new(Protocol::new(4, RunState::Running));

        let p1 = Arc::clone(&proto);
        let t1 = thread::spawn(move || p1.claim_and_fence_always_loop());
        let p2 = Arc::clone(&proto);
        let t2 = thread::spawn(move || p2.claim_and_fence_always_loop());
        let p3 = Arc::clone(&proto);
        let t3 = thread::spawn(move || p3.stop_all_always_loops());

        let r1 = t1.join().expect("p1");
        let r2 = t2.join().expect("p2");
        t3.join().expect("stopper");

        let oks: Vec<_> = [r1, r2].into_iter().filter_map(Result::ok).collect();
        let busy = usize::from(r1 == Err(Sent::Busy)) + usize::from(r2 == Err(Sent::Busy));
        assert_eq!(oks.len() + busy, 2, "r1={r1:?}, r2={r2:?}");
        assert_eq!(
            proto.stats.always_refused.load(Ordering::Relaxed),
            busy as u64
        );
        assert!(!oks.is_empty(), "the first claim always succeeds");
        if let [a, b] = oks.as_slice() {
            m_two_ok.fetch_add(1, StdOrdering::Relaxed);
            assert_ne!(a, b, "two Ok starts must hold different generations");
        }
        let live = oks.iter().filter(|id| proto.is_loop_live(**id)).count();
        assert!(live <= 1, "at most one Always claim is live");
        assert_eq!(proto.is_always_live(), live == 1);
    });

    assert!(
        saw_two_ok.load(StdOrdering::Relaxed) > 0,
        "control: a stop between the two claims (two Ok) must be explored"
    );
}

// ---------------------------------------------------------------------------
// AU-3 Test 4b (loom): producer whose push answers `Full` releases its claim
// via CAS while racing `stop_loops(Scope::Always)` and a second producer's
// `start_loop(Scope::Always)` — stale `Full` release must never wipe a newer
// generation's live claim
// ---------------------------------------------------------------------------

#[test]
fn loom_always_start_stop_loops_and_full_release_preserves_live_claim() {
    let saw_full_after_new_claim = StdArc::new(StdAtomicUsize::new(0));
    let m_race = StdArc::clone(&saw_full_after_new_claim);

    loom::model(move || {
        // Capacity 2 ring pre-filled with 2 items so producer 1's push answers `Full`.
        let proto = Arc::new(Protocol::new(2, RunState::Running));
        assert!(proto.ring.push(alert_cmd(1)).is_ok());
        assert!(proto.ring.push(alert_cmd(2)).is_ok());

        // Producer 1 claims gen 0 before racing `stop_loops` + Producer 2.
        let id1 = proto.claim_and_fence_always_loop().expect("initial claim");

        // Thread 1 (Producer 1): tries to push into the full ring, gets `Full`,
        // and releases `id1` via `release_loop_slot` (CAS from `(0, live)` to `(1, clear)`).
        let p1 = Arc::clone(&proto);
        let t_full = thread::spawn(move || p1.push_always_loop_claimed(id1, 0x1000, 0, 0));

        // Thread 2: calls `stop_loops(Scope::Always)`, then frees one ring slot
        // and launches a fresh `Always` claim + push (gen 1 or 2).
        let p2 = Arc::clone(&proto);
        let t_stop_and_restart = thread::spawn(move || {
            p2.stop_all_always_loops();
            let _ = p2.ring.pop();
            let id2 = p2
                .claim_and_fence_always_loop()
                .expect("slot must be free after stop_loops");
            let res = p2.push_always_loop_claimed(id2, 0x1000, 1, 0);
            (id2, res)
        });

        let r1 = t_full.join().expect("t_full");
        let (id2, r2) = t_stop_and_restart.join().expect("t_stop_and_restart");

        assert!(matches!(r1, Err(Sent::Full) | Ok(_)));
        assert!(matches!(r2, Ok(_) | Err(Sent::Full)));

        if r1 == Err(Sent::Full) && r2 == Ok(id2) {
            m_race.fetch_add(1, StdOrdering::Relaxed);
            // Producer 2's live claim MUST remain live — Producer 1's stale
            // `Full` release for `id1` must never clear `id2`!
            assert!(
                proto.is_loop_live(id2),
                "stale Full release wiped newer live Always claim id2={id2:?}!"
            );
            assert!(proto.is_always_live());
        }
    });

    assert!(
        saw_full_after_new_claim.load(StdOrdering::Relaxed) > 0,
        "control: Full release racing stop_loops + new Always claim must be explored"
    );
}

// ---------------------------------------------------------------------------
// AU-3 Test 7a (loom): three-thread stop with `visible_mask == 0` throughout
// and a split `Always` producer (claim + fence, yield for bank scan/tail CAS,
// ring push + fence + post-load) racing `Stopping` / `Quiesced`.
//
// Invariants (MT-D5 §5 AU-3 test 7):
// - No start check whose fence follows the claim's stops the unit (`stops == 0`).
// - The loop is placed by the first callback reading `Running`/`Starting` after
//   its command is published.
// - The state ends `Running`.
// ---------------------------------------------------------------------------

#[test]
fn loom_always_three_thread_stop_never_stops_after_claim() {
    let saw_claim_before_quiesced_check = StdArc::new(StdAtomicUsize::new(0));
    let m_claim_before = StdArc::clone(&saw_claim_before_quiesced_check);

    loom::model(move || {
        // Mask is empty (`visible_mask == 0`) throughout!
        let proto = Arc::new(Protocol::new(4, RunState::Running));
        // The producer's wake goes to a thread that only parks: an unpark of a
        // thread blocked in `join` is not a park wake under loom.
        let waker = thread::spawn(thread::park);
        proto.register_control_thread(waker.thread().clone());
        let unit_on = Arc::new(AtomicBool::new(true));
        let claim_fenced = Arc::new(AtomicBool::new(false));
        let placed_id = Arc::new(loom::sync::atomic::AtomicU32::new(0));

        // Thread 1: split `Always` producer:
        // (1) claim + SeqCst fence -> (2) yield (bank scan / unpublished window)
        // -> (3) the shipped push: ring push, SeqCst fence, post-load wake check.
        let p_proto = Arc::clone(&proto);
        let p_fenced = Arc::clone(&claim_fenced);
        let producer = thread::spawn(move || {
            let id = p_proto.claim_and_fence_always_loop().expect("claim Always");
            p_fenced.store(true, Ordering::Relaxed);
            // Expose the window where slot 4 is claimed and fenced while the
            // command is not yet published in the ring.
            thread::yield_now();
            p_proto
                .push_always_loop_claimed(id, 0x2000, 0, 0)
                .expect("push Always")
        });

        // Thread 2: IO callback runs once while unit is on.
        let io_proto = Arc::clone(&proto);
        let io_placed = Arc::clone(&placed_id);
        let io = thread::spawn(move || {
            if io_proto.io_enter_callback(false) == IoAction::DrainAndMix
                && let Some(cmd) = io_proto.ring.pop()
            {
                io_placed.store(cmd.loop_id, Ordering::Release);
            }
        });

        // Thread 3: Control thread executes the idle-stop handshake with mask == 0.
        let mut started = true;
        assert_eq!(proto.control_begin_stop(), ControlStep::Ok);

        let stop_fn = || {
            unit_on.store(false, Ordering::Release);
        };
        // Sample before each poll whether the producer's claim and fence are
        // done: a poll that finds `Quiesced` runs `fence(SeqCst)` then
        // `wanted()`, and must not stop the unit after a fenced claim. The
        // first poll can already find `Quiesced` and stop.
        let mut claim_was_fenced_before_poll = claim_fenced.load(Ordering::Relaxed);
        let mut outcome = proto.control_poll_stopping(false, &mut started, stop_fn);
        if outcome == StopOutcome::WaitMore {
            thread::yield_now();
            claim_was_fenced_before_poll = claim_fenced.load(Ordering::Relaxed);
            outcome = proto.control_poll_stopping(true, &mut started, stop_fn);
        }
        if claim_was_fenced_before_poll {
            m_claim_before.fetch_add(1, StdOrdering::Relaxed);
            assert_eq!(
                proto.stats.stops.load(Ordering::Relaxed),
                0,
                "control stopped the unit after Always claim+fence! (outcome={outcome:?})"
            );
        }
        if outcome == StopOutcome::RestartWanted {
            assert_eq!(
                proto.control_start(&mut started, || {
                    unit_on.store(true, Ordering::Release);
                    Ok(())
                }),
                ControlStep::Ok
            );
        }

        let id = producer.join().expect("producer");
        io.join().expect("io");

        if outcome == StopOutcome::Stopped {
            // The unit stopped before the claim was visible, so the producer's
            // post-push check read a stopping or stopped unit and unparked the
            // control thread. A lost wake leaves the waker parked for ever,
            // which loom reports as a deadlock at this join.
            waker.join().expect("waker");
            assert!(proto.wanted());
            assert_eq!(
                proto.control_start(&mut started, || {
                    unit_on.store(true, Ordering::Release);
                    Ok(())
                }),
                ControlStep::Ok
            );
        } else {
            // No wake is owed: release the waker here.
            waker.thread().unpark();
            waker.join().expect("waker");
        }

        // Invariant: state ends Running, unit is on, and if IO didn't already
        // place the Always loop, the very next callback on Running places it!
        assert_eq!(proto.load_state(), RunState::Running);
        assert!(unit_on.load(Ordering::Acquire));
        if placed_id.load(Ordering::Acquire) == 0 {
            assert_eq!(proto.io_enter_callback(false), IoAction::DrainAndMix);
            let cmd = proto
                .ring
                .pop()
                .expect("unplaced Always command must be in ring");
            assert_eq!(cmd.loop_id, id.to_raw());
            assert!(proto.is_loop_live(id));
        } else {
            assert_eq!(placed_id.load(Ordering::Acquire), id.to_raw());
        }
    });

    assert!(
        saw_claim_before_quiesced_check.load(StdOrdering::Relaxed) > 0,
        "control: interleaving where Always claim+fence precedes control's stop poll must be explored"
    );
}

// ---------------------------------------------------------------------------
// AU-3 Test 7b (loom): drop racing an `Always` start — answers `Ok` or
// `NoOutput`, `NoOutput` releases its claim, state ends `Closed`, join returns
// ---------------------------------------------------------------------------

#[test]
fn loom_drop_racing_always_start_ends_closed_and_releases_on_no_output() {
    let saw_no_output = StdArc::new(StdAtomicUsize::new(0));
    let m_no_output = StdArc::clone(&saw_no_output);

    loom::model(move || {
        let proto = Arc::new(Protocol::new(4, RunState::Stopped));
        let unit_on = Arc::new(AtomicBool::new(false));

        let c_proto = Arc::clone(&proto);
        let c_unit = Arc::clone(&unit_on);
        let ctrl = thread::spawn(move || {
            let mut started = false;
            let step = c_proto.control_start(&mut started, || {
                c_unit.store(true, Ordering::Release);
                thread::yield_now();
                Ok(())
            });
            if step != ControlStep::Drop {
                for _ in 0..2 {
                    if c_proto.load_state() == RunState::Closed {
                        break;
                    }
                    thread::park();
                }
            }
            if step == ControlStep::Drop || c_proto.load_state() == RunState::Closed {
                c_proto.control_drop_path(&mut started, |was_started| {
                    if was_started {
                        c_unit.store(false, Ordering::Release);
                    }
                });
            }
        });
        proto.register_control_thread(ctrl.thread().clone());

        let p_proto = Arc::clone(&proto);
        let prod = thread::spawn(move || {
            if p_proto.load_state() == RunState::Closed {
                return Err(Sent::NoOutput);
            }
            let id = p_proto.claim_and_fence_always_loop()?;
            p_proto.push_always_loop_claimed(id, 0x3000, 0, 0)
        });

        proto.drop_close();
        ctrl.join().expect("control join must return");
        let res = prod.join().expect("producer");

        assert!(matches!(res, Ok(_) | Err(Sent::NoOutput)));
        if res == Err(Sent::NoOutput) {
            m_no_output.fetch_add(1, StdOrdering::Relaxed);
            assert!(
                !proto.is_always_live(),
                "NoOutput from Always start racing drop must release its slot claim"
            );
        }
        assert_eq!(proto.load_state(), RunState::Closed);
        assert!(!unit_on.load(Ordering::Acquire));
    });

    assert!(
        saw_no_output.load(StdOrdering::Relaxed) > 0,
        "control: Always start returning NoOutput against drop must be explored"
    );
}
