//! Input through a kui-core window: the host's events translated and
//! coalesced, dispatched at the produce point, the paced park, the
//! occluded rules, the hover re-test after the present, the long press's
//! one frame, the cursor's host call, winit's wheel through the host's
//! translator, a menu's commands with the pasteboard's text and the beep,
//! the app's items' enabled and checked words, visible and covered, and
//! the allocation floors of steady move, gesture, typed-key, command
//! and copy frames.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness, KeyCode, KeyEdge, Modifiers as CoreModifiers};
use kui_app::{CoreWindow, Viewport};
use kui_core::cells::Local;
use kui_core::input::{
    CursorIcon, Event, Handled, ImeSnapshot, ImeSnapshotLocal, Input, Pass, PendingMutant, Point,
    Stamp, TextCommand, TextEvent, Utf16Range, WheelPhase,
};
use kui_core::layout::Size;
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeKind};
use kui_core::phase::lane::{self, Paint};
use kui_core::phase::{
    Body, Config, CursorCx, EventCx, MeasureCx, PAINT, PLACE, PROPS, PaintCx, PlaceCx, PropsCx, Rd,
    StateId, TextInputCx,
};
use kui_core::slots::At;
use kui_counters::alloc::Counting;
use kui_frame::timings::FrameTimings;
use kui_frame::{ControlFlow, FrameInfo, FrameKind, LatchPoint, Produce, SlotIndex, SlotOutcome};
use kui_host::app::event_clock::EventClock;
use kui_host::app::host_calls::HostCallCell;
use kui_host::app::ime_slot::{ImeSlotTx, ImeWake, ime_slot};
use kui_host::app::menu::ItemTag;
use kui_host::app::translate::InputTranslator;
use kui_host::app::wake::WakeSlot;
use kui_host::app::window_loop::{FrameContext, UiCore};
use kui_host::event::{
    PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind, WindowEvent,
};
use kui_host::input::{
    EventTimestamp, FocusLossCause, InputEvent, Key, KeyText, KeyboardEvent, Modifiers,
    MouseButton, NamedKey, PhysicalKey, PhysicalKeyCode, PointerGestureEvent, PointerSignalEvent,
    ScrollDelta, TextEntry, TextInputEvent,
};
use kui_host::window::WindowId;
use kui_records::Paint as Fill;
use kui_types::{ImeMode, Rect};
use winit::dpi::PhysicalPosition;
use winit::event::{DeviceId, MouseScrollDelta, TouchPhase, WindowEvent as WinitEvent};
use winit::window::CursorIcon as Icon;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

type Log = Arc<Mutex<Vec<String>>>;

kui_core::state! {
    /// What the board writes: the pointer's last position and the wheel's
    /// sum.
    struct Spot {
        at: Local<(f32, f32)>,
        wheel: Local<f32>,
    }
}

/// The root: it takes the pointer and keys. A move or a long press writes
/// the spot it reads in Paint, a wheel adds to the sum, and a key's text
/// adds its length to `typed`; it logs every event when it has a log,
/// captures on a down when asked, and allocates in every handler when
/// planted to. Its one child sits at `kid`, and its cursor is `cursor`. It
/// draws a dot at the spot and a pad under the child, so a frame that
/// moves either shows.
struct Board {
    st: Option<StateId<Spot>>,
    log: Option<Log>,
    captures: bool,
    allocates: bool,
    kid: [f32; 2],
    painted: (f32, f32),
    cursor: Option<CursorIcon>,
    typed: usize,
    /// Its edit count: one for each insert and each key with text
    /// ([`ImeSnapshotLocal::revision`]).
    edits: u32,
    /// It answers the text query with its typed length.
    answers: bool,
    /// The menu commands it heard, and the last one's stamps.
    commands: (u32, Option<Stamp>),
    /// What a Copy or a Cut puts on the pasteboard, when it copies.
    copies: Option<&'static str>,
    /// The bytes of text the Pastes it heard carried.
    pasted: usize,
}

impl Board {
    const fn new() -> Self {
        Self {
            st: None,
            log: None,
            captures: false,
            allocates: false,
            kid: [0.0; 2],
            painted: (0.0, 0.0),
            cursor: None,
            typed: 0,
            edits: 0,
            answers: false,
            commands: (0, None),
            copies: None,
            pasted: 0,
        }
    }
}

fn short(event: &Event<'_>) -> String {
    match *event {
        Event::Move { at } => format!("move {} {}", at.x, at.y),
        Event::Down { at, .. } => format!("down {} {}", at.x, at.y),
        Event::Up { at, .. } => format!("up {} {}", at.x, at.y),
        Event::Wheel { delta, phase, .. } => format!("wheel {} {phase:?}", delta.y),
        Event::Click { at, count, .. } => format!("click {} {} x{count}", at.x, at.y),
        Event::DragStart { from, at, .. } => {
            format!("drag {} {} to {} {}", from.x, from.y, at.x, at.y)
        }
        Event::LongPress { at, .. } => format!("long {} {}", at.x, at.y),
        Event::Enter => "enter".to_owned(),
        Event::Leave => "leave".to_owned(),
        Event::Cancel => "cancel".to_owned(),
        Event::FocusGained { by, visible } => {
            format!(
                "gained {by:?} {}",
                if visible { "visible" } else { "hidden" }
            )
        }
        Event::FocusLost => "lost".to_owned(),
        Event::Key {
            key,
            text,
            command: None,
            ..
        } => format!("key {key:?} {text:?}"),
        Event::Key {
            key,
            text,
            command: Some(command),
            ..
        } => format!("key {key:?} {text:?} {command:?}"),
        Event::Text(text) => format!("text {text:?}"),
        Event::Command {
            command,
            text: "",
            repeat: false,
        } => format!("command {command:?}"),
        Event::Command {
            command,
            text,
            repeat: false,
        } => format!("command {command:?} {text:?}"),
        Event::Command {
            command,
            text,
            repeat: true,
        } => format!("command {command:?} {text:?} repeat"),
        Event::Modifiers { modifiers } => format!("modifiers {modifiers:?}"),
        Event::Deadline { .. } => "deadline".to_owned(),
        Event::Dismiss { reason } => format!("dismiss {reason:?}"),
        Event::Reveal { at, size } => {
            format!("reveal {} {} {}x{}", at.x, at.y, size.width, size.height)
        }
    }
}

impl Body for Board {
    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, self.kid[0], self.kid[1]);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        if let Some(st) = self.st {
            self.painted = *rd.local(&rd.state(st).at);
        }
        let ((x, y), [left, top]) = (self.painted, self.kid);
        cx.fill_rect([x, y, x + 2.0, y + 2.0], Fill::slot(0));
        cx.fill_rect([left, top, left + 50.0, top + 50.0], Fill::slot(1));
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Some(log) = &self.log {
            log.lock().unwrap().push(format!("board {}", short(event)));
        }
        if self.allocates {
            drop(std::hint::black_box(Box::new(0_u64)));
        }
        let st = self.st.expect("the spot");
        match *event {
            Event::Move { at } | Event::LongPress { at, .. } => {
                cx.update(st, |spot, marks| spot.at.set(marks, (at.x, at.y)));
            }
            Event::Wheel { delta, .. } => {
                cx.update(st, |spot, marks| {
                    spot.wheel.edit(marks, |sum| *sum += delta.y)
                });
            }
            Event::Down { .. } if self.captures => cx.capture(),
            Event::Key { text, .. } | Event::Text(&TextEvent::Insert { text, .. }) => {
                self.typed += text.len();
                self.edits += u32::from(!text.is_empty());
            }
            Event::Command { command, text, .. } => {
                self.commands = (self.commands.0 + 1, Some(cx.stamp()));
                self.pasted += text.len();
                if let (kui_types::Command::Copy | kui_types::Command::Cut, Some(copied)) =
                    (command, self.copies)
                {
                    cx.lease().write_clipboard(copied);
                }
            }
            _ => {}
        }
        Handled::Yes
    }

    fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        let at = u32::try_from(self.typed).unwrap();
        let caret = Rect::new(Point::new(0.0, 0.0), Size::new(1.0, cx.size().height));
        self.answers.then_some(ImeSnapshotLocal {
            utf16_len: at,
            selected: Utf16Range::empty(at),
            revision: self.edits,
            ..ImeSnapshotLocal::empty(caret)
        })
    }

    fn cursor(&self, _cx: &CursorCx<'_>) -> Option<CursorIcon> {
        self.cursor
    }
}

/// A child that takes the pointer and logs its events. It takes every
/// wheel, still ones too, as a deliberate wheel consumer (a chart's zoom)
/// would, and nothing else.
struct Chip {
    log: Log,
}

impl Body for Chip {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(50.0, 50.0)
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        self.log
            .lock()
            .unwrap()
            .push(format!("chip {}", short(event)));
        if matches!(event, Event::Wheel { .. }) {
            Handled::Yes
        } else {
            Handled::No
        }
    }
}

const POINTER_KEYS: NodeFlags =
    NodeFlags::from_bits(NodeFlags::POINTER.bits() | NodeFlags::KEYS.bits());

/// Give `board` (the root) its spot and its flags, through `lease`.
fn setup(lease: &mut kui_core::phase::Lease<'_>, log: Option<&Log>) -> StateId<Spot> {
    let root = lease.root();
    let st = lease.insert_state(|cx| Spot {
        at: cx.local((0.0, 0.0)),
        wheel: cx.local(0.0),
    });
    let board = lease.body_mut::<Board>(root).expect("the board");
    board.st = Some(st);
    board.log = log.cloned();
    lease.set_flags(root, POINTER_KEYS).unwrap();
    lease.dirty(root, LaneBits::from_bits(0b1_1111));
    st
}

fn timestamp(at: Instant) -> EventTimestamp {
    EventTimestamp::new(at, at, 0)
}

fn moved(x: f32, y: f32, at: Instant) -> WindowEvent {
    WindowEvent::Input(InputEvent::MouseMoved {
        x,
        y,
        timestamp: timestamp(at),
    })
}

fn button(pressed: bool, x: f32, y: f32, at: Instant) -> WindowEvent {
    WindowEvent::Input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed,
        modifiers: Modifiers::default(),
        x,
        y,
        timestamp: timestamp(at),
    })
}

fn key(text: &str, at: Instant) -> WindowEvent {
    WindowEvent::Input(InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Enter),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
            repeat: false,
            text: Some(text.into()),
            command: None,
        },
        timestamp: timestamp(at),
    })
}

/// A window core driven by hand, as the loop drives it, with no display:
/// what the harness cannot show (it never parks between events).
struct Core {
    core: CoreWindow,
    now: Instant,
    frames: u64,
}

impl Core {
    fn new(log: Option<&Log>) -> Self {
        Self::with_calls(log, None)
    }

    /// A core that writes its host calls into `calls`, when given.
    fn with_calls(log: Option<&Log>, calls: Option<Arc<HostCallCell>>) -> Self {
        let viewport = Viewport {
            width: 800,
            height: 600,
            scale: 1.0,
        };
        let mut core = CoreWindow::new(
            viewport,
            &WakeSlot::new(),
            Config::default(),
            |_| Board::new(),
            None,
        );
        if let Some(calls) = calls {
            core = core.with_host_calls(calls);
        }
        setup(&mut core.lease(), log);
        let mut core = Self {
            core,
            now: Instant::now(),
            frames: 0,
        };
        core.build();
        core
    }

    fn with_ime_slot(self, slot: ImeSlotTx) -> Self {
        Self {
            core: self.core.with_ime_slot(slot),
            ..self
        }
    }

    fn event(&mut self, event: &WindowEvent) {
        self.now += Duration::from_millis(1);
        UiCore::<()>::event(&mut self.core, event, self.now);
    }

    fn next_wake(&mut self) -> ControlFlow {
        UiCore::<()>::next_wake(&mut self.core, self.now)
    }

    fn build(&mut self) -> bool {
        self.frames += 1;
        let period = Duration::from_nanos(8_333_333);
        let now = self.now;
        let frame = FrameContext {
            frame_id: self.frames,
            produce: Produce {
                info: FrameInfo {
                    slot: SlotIndex(self.frames),
                    begin: now,
                    now,
                    target: now + period,
                    deadline: now + period,
                    period,
                    native_period: period,
                    kind: FrameKind::Input,
                },
                budget: period,
                latch: LatchPoint {
                    at: now,
                    estimate: Duration::ZERO,
                    reserve: Duration::ZERO,
                },
            },
            pace: None,
        };
        UiCore::<()>::build(&mut self.core, &frame).present
    }

    fn dispatches(&self) -> u64 {
        self.core.visits().dispatches()
    }

    fn painted(&self) -> (f32, f32) {
        self.core.body::<Board>(self.core.root()).unwrap().painted
    }
}

/// Eight moves over three loop iterations (the host folds moves only
/// within one) give one dispatch at the frame, at the newest position.
/// Control: a queue that never coalesces dispatches all eight.
#[test]
fn eight_moves_over_three_iterations_give_one_dispatch() {
    for (planted, dispatches) in [(false, 1), (true, 8)] {
        let mut core = Core::new(None);
        if planted {
            core.core.pending_mut().plant(PendingMutant::NeverCoalesce);
        }
        let before = core.dispatches();
        for (iteration, moves) in [3, 3, 2].into_iter().enumerate() {
            for k in 0..moves {
                let x = (iteration * 3 + k) as f32 * 10.0;
                core.event(&moved(x, 5.0, core.now));
            }
            assert_eq!(core.next_wake(), ControlFlow::Break, "the input waits");
        }
        assert!(core.build(), "the moves' frame shows");
        assert_eq!(core.dispatches() - before, dispatches, "planted: {planted}");
        assert_eq!(core.painted(), (70.0, 5.0));
    }
}

/// The paced park: input that arrives while the loop waits for its
/// produce point asks for no frame of its own, and the frame dispatches
/// it all.
#[test]
fn the_paced_park_keeps_input_for_the_produce_point() {
    let mut core = Core::new(None);
    let before = core.dispatches();
    core.event(&moved(10.0, 10.0, core.now));
    core.event(&button(true, 10.0, 10.0, core.now));
    assert_eq!(core.next_wake(), ControlFlow::Break);
    core.event(&moved(30.0, 30.0, core.now));
    assert_eq!(
        core.dispatches(),
        before,
        "nothing before the produce point"
    );
    assert!(core.build());
    assert_eq!(core.dispatches() - before, 3, "move, down, move");
    assert_eq!(core.painted(), (30.0, 30.0));
}

/// A wheel and moves interleaved in one span give one move and one wheel
/// sum (pushed into the queue directly).
#[test]
fn an_interleaved_wheel_and_move_give_one_and_one() {
    let mut core = Core::new(None);
    let before = core.dispatches();
    let stamp = Stamp::at(core.now);
    for k in 0..4 {
        let pending = core.core.pending_mut();
        pending.push(Input::Move {
            at: Point::new(k as f32, 1.0),
            stamp,
        });
        pending.push(Input::Wheel {
            delta: Point::new(0.0, 2.0),
            phase: WheelPhase::None,
            stamp,
        });
    }
    core.build();
    assert_eq!(core.dispatches() - before, 2);
    let st = core
        .core
        .body::<Board>(core.core.root())
        .unwrap()
        .st
        .unwrap();
    let lease = core.core.lease();
    assert_eq!(*lease.state(st).unwrap().wheel.get(&lease), 8.0);
    assert_eq!(core.painted(), (3.0, 1.0));
}

fn signal(delta: ScrollDelta, at: Instant) -> PointerSignalEvent {
    PointerSignalEvent::Scroll {
        delta,
        x: 10.0,
        y: 10.0,
        timestamp: timestamp(at),
    }
}

fn sequence(kind: WheelSequenceKind) -> WindowEvent {
    in_sequence(7, kind)
}

fn in_sequence(id: u64, kind: WheelSequenceKind) -> WindowEvent {
    WindowEvent::WheelSequence(WheelSequenceEvent {
        id: WheelSequenceId(id),
        kind,
    })
}

/// Trackpad sequence `id`'s fingers at `at`: a touch, a pan of `dy` and
/// the lift.
fn touch_pan_lift(id: u64, dy: f32, at: Instant) -> [WindowEvent; 3] {
    let (x, y, timestamp) = (10.0, 10.0, timestamp(at));
    [
        PointerGestureEvent::PanZoomStart { x, y, timestamp },
        PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, dy),
            scale_delta: 0.0,
            x,
            y,
            timestamp,
        },
        PointerGestureEvent::PanZoomEnd { x, y, timestamp },
    ]
    .map(|gesture| in_sequence(id, WheelSequenceKind::Direct(gesture)))
}

/// Trackpad sequence `id`'s momentum at `at`: a start and an update of
/// `dy` each, and the end.
fn momentum_of(id: u64, dy: f64, at: Instant) -> [WindowEvent; 3] {
    [
        (PointerMomentumPhase::Start, dy),
        (PointerMomentumPhase::Update, dy),
        (PointerMomentumPhase::End, 0.0),
    ]
    .map(|(phase, y)| {
        let signal = signal(ScrollDelta::Pixels { x: 0.0, y }, at);
        in_sequence(
            id,
            WheelSequenceKind::Momentum(PointerMomentumEvent { signal, phase }),
        )
    })
}

/// A hand-driven core whose board logs into `log`, with a `POINTER` chip
/// at its origin (50 × 50 points).
fn core_with_chip(log: &Log) -> Core {
    let mut core = Core::new(Some(log));
    let root = core.core.root();
    let spec = MountSpec {
        flags: NodeFlags::POINTER,
        ..MountSpec::new(NodeKind::new(1))
    };
    let chip = Chip {
        log: Arc::clone(log),
    };
    core.core
        .lease()
        .mount(Some(root), At::End, spec, chip)
        .unwrap();
    core.build();
    core
}

/// F-232: a lift with no momentum is its sequence's last event, so when
/// momentum then opens a sequence of its own, kui-app first ends the last
/// one with a `Cancelled` wheel. The chip that took the lifted scroll
/// hears that cancel, and the momentum is hit-tested afresh: it reaches
/// the board under the pointer, not the chip. So too in a covered window,
/// which dispatches each event as it arrives.
#[test]
fn momentum_after_a_lift_with_no_momentum_is_hit_tested_afresh() {
    for covered in [false, true] {
        let log = Log::default();
        let mut core = core_with_chip(&log);
        if covered {
            core.event(&WindowEvent::Occluded { occluded: true });
        }
        let frame = |core: &mut Core| {
            if !covered {
                core.build();
            }
        };
        core.event(&moved(10.0, 10.0, core.now));
        for event in &touch_pan_lift(7, 3.0, core.now) {
            core.event(event);
        }
        frame(&mut core);
        log.lock().unwrap().clear();
        core.event(&moved(300.0, 300.0, core.now));
        for event in &momentum_of(8, 1.0, core.now) {
            core.event(event);
        }
        frame(&mut core);
        assert_eq!(
            *log.lock().unwrap(),
            [
                "chip leave",
                "board move 300 300",
                "chip wheel 0 Cancelled",
                "board wheel 1 MomentumBegan",
                "board wheel 1 Momentum",
                "board wheel 0 MomentumEnded"
            ],
            "covered: {covered}"
        );
    }
}

/// A lift, a move and the momentum that opens the next sequence, all in
/// one frame: the queue keeps kui-app's cancel between the two sequences,
/// the lift and the cancel reach the chip that held the lifted scroll
/// though the move came first, and the momentum is hit-tested at the
/// newest position.
#[test]
fn a_lift_a_move_and_new_momentum_in_one_frame() {
    let log = Log::default();
    let mut core = core_with_chip(&log);
    core.event(&moved(10.0, 10.0, core.now));
    core.build();
    log.lock().unwrap().clear();
    let at = core.now;
    let events = [
        touch_pan_lift(7, 3.0, at).to_vec(),
        vec![moved(300.0, 300.0, at)],
        momentum_of(8, 1.0, at).to_vec(),
    ]
    .concat();
    for event in &events {
        core.event(event);
    }
    core.build();
    assert_eq!(
        *log.lock().unwrap(),
        [
            "chip wheel 0 Began",
            "chip wheel 3 Changed",
            "chip leave",
            "board move 300 300",
            "chip wheel 0 Ended",
            "chip wheel 0 Cancelled",
            "board wheel 1 MomentumBegan",
            "board wheel 1 Momentum",
            "board wheel 0 MomentumEnded"
        ]
    );
}

/// kui-app ends the last sequence only while kui-core holds it open, once:
/// a sequence lifted with no momentum hears one `Cancelled` when the next
/// one starts; a sequence that ended, with its momentum or with the
/// host's cancel (a rest and lift), hears none, and the next one costs no
/// extra dispatch. A sequence the OS cancelled
/// heard kui-core's cancel, from its latch, and hears no second one; the
/// cancel kui-app still sends for it is what lets momentum that opens the
/// next sequence be hit-tested (kui-core's dropped latch would take it).
#[test]
fn a_new_sequence_ends_the_last_one_only_while_it_is_open() {
    let log = Log::default();
    let mut core = core_with_chip(&log);
    core.event(&moved(10.0, 10.0, core.now));
    let take = |log: &Log| std::mem::take(&mut *log.lock().unwrap());
    let cancels = |log: &Log| {
        take(log)
            .iter()
            .filter(|line| *line == "chip wheel 0 Cancelled")
            .count()
    };
    let frame = |core: &mut Core, events: &[WindowEvent]| {
        for event in events {
            core.event(event);
        }
        let before = core.dispatches();
        core.build();
        core.dispatches() - before
    };
    let at = core.now;
    frame(&mut core, &touch_pan_lift(7, 3.0, at));
    cancels(&log);
    let ended = [touch_pan_lift(8, 3.0, at), momentum_of(8, 1.0, at)].concat();
    assert_eq!(frame(&mut core, &ended), 7, "the cancel, then six");
    assert_eq!(cancels(&log), 1, "the lifted sequence's");
    let (x, y, stamp) = (10.0, 10.0, timestamp(at));
    let rest = [
        PointerGestureEvent::PanZoomStart {
            x,
            y,
            timestamp: stamp,
        },
        PointerGestureEvent::PanZoomCancel {
            x,
            y,
            timestamp: stamp,
        },
    ]
    .map(|gesture| in_sequence(9, WheelSequenceKind::Direct(gesture)));
    assert_eq!(frame(&mut core, &rest), 2, "a rest and lift");
    assert_eq!(cancels(&log), 1, "its own");
    assert_eq!(frame(&mut core, &touch_pan_lift(10, 3.0, at)), 3);
    assert_eq!(cancels(&log), 0, "the last sequence ended");
    let lost = WindowEvent::Input(InputEvent::PointerCaptureLost {
        timestamp: timestamp(at),
    });
    frame(&mut core, &[lost]);
    assert_eq!(cancels(&log), 1, "kui-core's, to its latch");
    let momentum = [
        vec![moved(300.0, 300.0, at)],
        momentum_of(11, 1.0, at).to_vec(),
    ]
    .concat();
    assert_eq!(
        frame(&mut core, &momentum),
        5,
        "the move, the cancel, three"
    );
    let wheels: Vec<String> = take(&log)
        .into_iter()
        .filter(|line| line.contains("wheel"))
        .collect();
    assert_eq!(
        wheels,
        [
            "board wheel 1 MomentumBegan",
            "board wheel 1 Momentum",
            "board wheel 0 MomentumEnded"
        ],
        "no node hears the cancel, and the momentum is hit-tested"
    );
}

/// The host's wheel events reach the board as points: a wheel's lines at
/// 40 points each, its pixels as they are, a trackpad's direct pan and its
/// momentum, each sequence on the node that took its first move.
#[test]
fn the_host_wheels_reach_the_board() {
    let mut core = Core::new(None);
    core.event(&moved(10.0, 10.0, core.now));
    let at = core.now;
    let direct = |gesture| sequence(WheelSequenceKind::Direct(gesture));
    let momentum = |phase, y| {
        sequence(WheelSequenceKind::Momentum(PointerMomentumEvent {
            signal: signal(ScrollDelta::Pixels { x: 0.0, y }, at),
            phase,
        }))
    };
    let events = [
        WindowEvent::PointerSignal(signal(ScrollDelta::Lines { x: 0.0, y: 1.0 }, at)),
        WindowEvent::PointerSignal(signal(ScrollDelta::Pixels { x: 0.0, y: 2.5 }, at)),
        direct(PointerGestureEvent::PanZoomStart {
            x: 10.0,
            y: 10.0,
            timestamp: timestamp(at),
        }),
        direct(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, 3.0),
            scale_delta: 0.5,
            x: 10.0,
            y: 10.0,
            timestamp: timestamp(at),
        }),
        direct(PointerGestureEvent::PanZoomEnd {
            x: 10.0,
            y: 10.0,
            timestamp: timestamp(at),
        }),
        momentum(PointerMomentumPhase::Start, 1.0),
        momentum(PointerMomentumPhase::Update, 1.0),
        momentum(PointerMomentumPhase::End, 0.0),
    ];
    for event in &events {
        core.event(event);
    }
    let before = core.dispatches();
    core.build();
    assert_eq!(
        core.dispatches() - before,
        8,
        "the move, then one wheel a phase"
    );
    let st = core
        .core
        .body::<Board>(core.core.root())
        .unwrap()
        .st
        .unwrap();
    let lease = core.core.lease();
    assert_eq!(*lease.state(st).unwrap().wheel.get(&lease), 47.5);
}

/// The wheel lines of the log since the last call.
fn wheels(log: &Log) -> Vec<String> {
    let mut log = log.lock().unwrap();
    let wheels = log.iter().filter(|line| line.contains("wheel")).cloned();
    let wheels = wheels.collect();
    log.clear();
    wheels
}

/// A mouse wheel's clicks: a line each, with no phase. Slow ones, a frame
/// apart, are each their own dispatch, hit-tested afresh where the pointer
/// is: the chip takes one over it, the board one after the pointer moves
/// off it, and the chip again once it is back (each click carries
/// `signal`'s fixed 10,10, which the core does not read: a wheel goes
/// where the pointer's last move put it). Fast ones, in one
/// span, are one dispatch of their sum, at 40 points a line. Controls: a
/// queue that never coalesces gives each fast click a dispatch of its own,
/// and one whose wheel replaces the sum keeps one click's 40 points.
#[test]
fn slow_wheel_clicks_are_hit_tested_each_and_fast_ones_sum() {
    let click = |at| WindowEvent::PointerSignal(signal(ScrollDelta::Lines { x: 0.0, y: 1.0 }, at));
    let (chip, board) = (["chip wheel 40 None"], ["board wheel 40 None"]);
    let log = Log::default();
    let mut core = core_with_chip(&log);
    for (x, y, heard) in [
        (10.0, 10.0, chip),
        (300.0, 300.0, board),
        (20.0, 20.0, chip),
    ] {
        core.event(&moved(x, y, core.now));
        core.event(&click(core.now));
        let before = core.dispatches();
        core.build();
        assert_eq!(core.dispatches() - before, 2, "the move, then the click");
        assert_eq!(wheels(&log), heard, "at {x} {y}");
        core.event(&click(core.now));
        core.build();
        assert_eq!(core.dispatches() - before, 3, "the next one, alone");
        assert_eq!(wheels(&log), heard, "again at {x} {y}");
    }
    for (planted, dispatches, sum) in [
        (None, 1, 200),
        (Some(PendingMutant::NeverCoalesce), 5, 40),
        (Some(PendingMutant::WheelReplaces), 1, 40),
    ] {
        let log = Log::default();
        let mut core = core_with_chip(&log);
        if let Some(mutant) = planted {
            core.core.pending_mut().plant(mutant);
        }
        core.event(&moved(10.0, 10.0, core.now));
        core.build();
        wheels(&log);
        for _ in 0..5 {
            core.event(&click(core.now));
        }
        let before = core.dispatches();
        core.build();
        let heard = wheels(&log);
        assert_eq!(core.dispatches() - before, dispatches, "{planted:?}");
        assert_eq!(heard.len(), dispatches as usize, "{planted:?}");
        assert_eq!(heard[0], format!("chip wheel {sum} None"), "{planted:?}");
    }
}

/// winit's wheel, through the host's translator as the runner sends it: a
/// click of 40 points and a trackpad scroll's pan reach the board. (A test
/// has no current AppKit event, so winit's phase decides.)
#[test]
fn the_translated_wheels_reach_the_board() {
    let mut core = Core::new(None);
    let mut clock = EventClock::new();
    let mut translator = InputTranslator::new(2.0);
    let wheel = |delta, phase| WinitEvent::MouseWheel {
        device_id: DeviceId::dummy(),
        delta,
        phase,
    };
    let pixels = |y| MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, y));
    let events = [
        WinitEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(20.0, 20.0),
        },
        wheel(MouseScrollDelta::LineDelta(0.0, 1.0), TouchPhase::Moved),
        wheel(pixels(6.0), TouchPhase::Started),
        wheel(pixels(8.0), TouchPhase::Moved),
        wheel(pixels(0.0), TouchPhase::Ended),
    ];
    let mut sent = 0;
    for event in &events {
        for host in translator.translate(event, &mut clock) {
            core.event(&host);
            sent += 1;
        }
    }
    assert_eq!(
        sent, 6,
        "a move, a click, a start with its update, an update, an end"
    );
    core.build();
    let st = core
        .core
        .body::<Board>(core.core.root())
        .unwrap()
        .st
        .unwrap();
    let lease = core.core.lease();
    assert_eq!(*lease.state(st).unwrap().wheel.get(&lease), 47.0);
}

/// While covered the loop builds no frame, so input is dispatched as it
/// arrives: a key, the cover, a key, and both reached the board before any
/// frame; the cover cancels a held capture. A window made covered
/// dispatches at once too.
#[test]
fn occluded_input_is_dispatched_as_it_arrives() {
    let log = Log::default();
    let mut core = Core::new(Some(&log));
    let root = core.core.root();
    core.core.lease().body_mut::<Board>(root).unwrap().captures = true;
    let builds = core.core.builds();
    log.lock().unwrap().clear();
    core.event(&button(true, 10.0, 10.0, core.now));
    core.event(&key("a", core.now));
    assert!(log.lock().unwrap().is_empty(), "waits for the frame");
    core.event(&WindowEvent::Occluded { occluded: true });
    core.event(&key("b", core.now));
    assert_eq!(
        *log.lock().unwrap(),
        [
            "board enter",
            "board down 10 10",
            r#"board key Named(Enter) "a""#,
            "board cancel",
            r#"board key Named(Enter) "b""#,
        ]
    );
    assert_eq!(core.core.builds(), builds, "no frame was built");
    assert_eq!(core.core.phases().captor(), None);

    let covered = Log::default();
    let viewport = core.core.viewport();
    let mut window = CoreWindow::new(
        viewport,
        &WakeSlot::new(),
        Config::default(),
        |_| Board::new(),
        None,
    )
    .with_occluded(true);
    setup(&mut window.lease(), Some(&covered));
    UiCore::<()>::event(&mut window, &key("c", core.now), core.now);
    assert_eq!(*covered.lock().unwrap(), [r#"board key Named(Enter) "c""#]);
}

/// The host's pointer, key and focus events reach the bodies through the
/// loop: translated, then dispatched at the frame.
#[test]
fn the_host_events_reach_the_board() {
    let log = Log::default();
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| setup(lease, Some(&log)));
    harness.steps(4);
    let now = harness.now();
    harness.pointer_move(100.0, 50.0);
    harness.pointer_button(true, 100.0, 50.0);
    harness.send(WindowEvent::Input(InputEvent::PointerCaptureLost {
        timestamp: timestamp(now),
    }));
    harness.pointer_button(false, 100.0, 50.0);
    harness.send(key("x", now));
    harness.send(WindowEvent::Input(InputEvent::MouseLeft {
        timestamp: timestamp(now),
    }));
    harness.send(WindowEvent::Input(InputEvent::WindowFocusLost {
        cause: FocusLossCause::Elsewhere,
        timestamp: timestamp(now),
    }));
    let step = harness.steps(2);
    assert_eq!(
        *log.lock().unwrap(),
        [
            "board enter",
            "board move 100 50",
            "board down 100 50",
            "board cancel",
            r#"board key Named(Enter) "x""#,
            "board leave",
            "board cancel",
        ],
        "the up after the cancel is swallowed, and the focus loss cancels the key the board holds"
    );
    assert_eq!(step.visits.dispatches(), 7);
    assert_eq!(
        harness.body::<Board>(harness.root()).unwrap().painted,
        (100.0, 50.0)
    );
}

/// A key's place on the keyboard reaches the core: Shift+A goes down as
/// 'A' and comes up as 'a' on the same physical key, so the focus loss
/// after it cancels nothing. With no physical key the board's hold of 'A'
/// outlives the 'a', and the focus loss cancels it.
#[test]
fn a_key_let_go_under_another_name_holds_nothing_at_the_focus_loss() {
    let run = |physical_key: PhysicalKey| {
        let log = Log::default();
        let mut harness = Harness::new(Env::PANEL, Board::new());
        harness.edit(|lease| setup(lease, Some(&log)));
        harness.steps(4);
        let now = harness.now();
        harness.send(WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Character('A'),
                physical_key,
                modifiers: Modifiers::default(),
                repeat: false,
                text: Some("A".into()),
                command: None,
            },
            timestamp: timestamp(now),
        }));
        harness.send(WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Released {
                key: Key::Character('a'),
                physical_key,
                modifiers: Modifiers::default(),
            },
            timestamp: timestamp(now),
        }));
        harness.send(WindowEvent::Input(InputEvent::WindowFocusLost {
            cause: FocusLossCause::Elsewhere,
            timestamp: timestamp(now),
        }));
        harness.steps(2);
        log.lock().unwrap().clone()
    };
    let (down, up) = (
        r#"board key Character('A') "A""#,
        r#"board key Character('a') """#,
    );
    assert_eq!(run(PhysicalKey::Code(PhysicalKeyCode::KeyA)), [down, up]);
    assert_eq!(
        run(PhysicalKey::Unidentified),
        [down, "board cancel"],
        "the control: paired by the logical key, so unrecorded 'a' release reaches no node"
    );
}

/// A lease's focus ask lands with no input, at the window's next build or
/// wake: the board hears `FocusGained` and no input is dispatched. With no
/// focus before it and no input yet, the program's focus is not visible.
#[test]
fn a_lease_focus_lands_with_no_input() {
    let log = Log::default();
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| {
        setup(lease, Some(&log));
        let root = lease.root();
        lease
            .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
            .unwrap();
    });
    harness.steps(4);
    let root = harness.root();
    harness.edit(|lease| lease.focus(Some(root)));
    let step = harness.steps(2);
    assert_eq!(*log.lock().unwrap(), ["board gained Program hidden"]);
    assert_eq!(harness.core().phases().focused(), Some(root));
    assert_eq!(step.visits.dispatches(), 0, "no input");
}

/// After a frame that only moved the node under the pointer (Place
/// marks no Paint, so the frame is clean and has no present), the hover
/// is re-tested at the loop's next `next_wake`: the chip hears Leave with
/// no input.
#[test]
fn a_clean_layout_frame_re_tests_the_hover_at_next_wake() {
    let log = Log::default();
    let mut harness = Harness::new(Env::PANEL, Board::new());
    let chip = harness.edit(|lease| {
        setup(lease, None);
        let spec = MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(1))
        };
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                spec,
                Chip {
                    log: Arc::clone(&log),
                },
            )
            .unwrap()
    });
    harness.steps(4);
    harness.pointer_move(10.0, 10.0);
    harness.steps(2);
    assert_eq!(*log.lock().unwrap(), ["chip enter", "chip move 10 10"]);
    let root = harness.root();
    harness.edit_body::<Board, _>(root, LaneBits::from_bits(1 << PLACE), |board| {
        board.kid = [200.0, 200.0];
    });
    let step = harness.steps(3);
    assert_eq!(
        *log.lock().unwrap(),
        ["chip enter", "chip move 10 10", "chip leave"]
    );
    assert_eq!(step.visits.dispatches(), 0, "no input");
    assert_eq!(step.visits.hit_tests(), 1, "one re-test");
    assert_eq!(harness.core().phases().rect(chip).unwrap()[0], 200.0);
}

/// After a shown frame that moved the node under the pointer, the hover
/// is re-tested in `presented_call`, before any `next_wake`: the build
/// alone re-tests nothing.
#[test]
fn a_shown_layout_frame_re_tests_the_hover_after_its_present() {
    let log = Log::default();
    let mut core = Core::new(None);
    let root = core.core.root();
    let spec = MountSpec {
        flags: NodeFlags::POINTER,
        ..MountSpec::new(NodeKind::new(1))
    };
    core.core
        .lease()
        .mount(
            Some(root),
            At::End,
            spec,
            Chip {
                log: Arc::clone(&log),
            },
        )
        .unwrap();
    core.build();
    core.event(&moved(10.0, 10.0, core.now));
    core.build();
    assert_eq!(*log.lock().unwrap(), ["chip enter", "chip move 10 10"]);
    {
        let mut lease = core.core.lease();
        lease.body_mut::<Board>(root).unwrap().kid = [200.0, 200.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE | 1 << PAINT));
    }
    assert!(core.build(), "the frame shows");
    assert_eq!(log.lock().unwrap().len(), 2, "the build re-tests nothing");
    let tests = core.core.visits().hit_tests();
    UiCore::<()>::presented_call(&mut core.core, &FrameTimings::new(core.frames));
    assert_eq!(
        *log.lock().unwrap(),
        ["chip enter", "chip move 10 10", "chip leave"]
    );
    assert_eq!(core.core.visits().hit_tests(), tests + 1);
    assert_eq!(core.next_wake(), ControlFlow::Break, "kept once");
    assert_eq!(core.core.visits().hit_tests(), tests + 1);
}

/// F-35: a press held under a `GESTURES` node asks, through `next_wake`,
/// for the frame at its long press's deadline; that frame fires it and
/// draws once, and leaves no wake. Control: without `GESTURES` the held
/// press asks for nothing.
#[test]
fn a_long_press_draws_once_and_leaves_no_wake() {
    for gestures in [true, false] {
        let mut core = Core::new(None);
        let root = core.core.root();
        if gestures {
            let flags = NodeFlags::from_bits(POINTER_KEYS.bits() | NodeFlags::GESTURES.bits());
            core.core.lease().set_flags(root, flags).unwrap();
        }
        let down = core.now;
        core.event(&button(true, 10.0, 10.0, down));
        core.build();
        if !gestures {
            assert_eq!(core.next_wake(), ControlFlow::Break, "a plain held press");
            continue;
        }
        let deadline = down + Duration::from_millis(500);
        assert_eq!(core.next_wake(), ControlFlow::WaitUntil(deadline));
        core.now = deadline;
        assert!(core.build(), "the long press's frame draws");
        assert_eq!(core.painted(), (10.0, 10.0));
        assert_eq!(core.next_wake(), ControlFlow::Break, "no wake after it");
        assert!(!core.build(), "and once");
    }
}

/// A child that takes the pointer and shows the I-beam over itself.
struct Tip;

impl Body for Tip {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(50.0, 50.0)
    }

    fn cursor(&self, _cx: &CursorCx<'_>) -> Option<CursorIcon> {
        Some(CursorIcon::Text)
    }
}

/// The cursor reaches the host once per change, through the window's
/// host-call cell and in winit's names: after the frame's dispatch, and
/// after the hover re-test that follows a present. A move that keeps it
/// writes nothing.
#[test]
fn the_cursor_reaches_the_host_once_per_change() {
    let (calls, sink) = HostCallCell::counting(WindowId::next());
    let mut core = Core::with_calls(None, Some(Arc::clone(&calls)));
    let root = core.core.root();
    let spec = MountSpec {
        flags: NodeFlags::POINTER | NodeFlags::CURSOR,
        ..MountSpec::new(NodeKind::new(1))
    };
    {
        let mut lease = core.core.lease();
        lease
            .set_flags(root, POINTER_KEYS | NodeFlags::CURSOR)
            .unwrap();
        lease.body_mut::<Board>(root).unwrap().cursor = Some(CursorIcon::Pointer);
        lease.mount(Some(root), At::End, spec, Tip).unwrap();
    }
    core.build();
    core.event(&moved(10.0, 10.0, core.now));
    core.build();
    assert_eq!((sink.wakes(), calls.take().cursor), (1, Some(Icon::Text)));
    core.event(&moved(20.0, 20.0, core.now));
    core.build();
    assert_eq!(sink.wakes(), 1, "the same cursor writes nothing");
    {
        let mut lease = core.core.lease();
        lease.body_mut::<Board>(root).unwrap().kid = [200.0, 200.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE | 1 << PAINT));
    }
    assert!(core.build(), "the frame shows");
    assert_eq!(sink.wakes(), 1, "the build re-tests nothing");
    UiCore::<()>::presented_call(&mut core.core, &FrameTimings::new(core.frames));
    assert_eq!(
        (sink.wakes(), calls.take().cursor),
        (2, Some(Icon::Pointer)),
        "the board's, once the tip moved away"
    );
}

/// A menu's command reaches the core in order with the keys around it,
/// and one no node handles owes the host one beep through the window's
/// host-call cell, taken after the dispatch; one the root handles owes
/// none.
#[test]
fn a_command_nothing_handles_beeps_once() {
    let log = Log::default();
    let (calls, sink) = HostCallCell::counting(WindowId::next());
    let mut core = Core::with_calls(Some(&log), Some(Arc::clone(&calls)));
    core.build();
    log.lock().unwrap().clear();
    let command = |command, at| {
        WindowEvent::Input(InputEvent::Command {
            command,
            text: String::new(),
            seen: 0,
            repeat: false,
            timestamp: timestamp(at),
        })
    };
    core.event(&command(kui_types::Command::Undo, core.now));
    core.event(&key("x", core.now));
    core.build();
    assert_eq!(
        *log.lock().unwrap(),
        ["board command Undo", "board key Named(Enter) \"x\""],
        "in the order sent"
    );
    assert_eq!(sink.wakes(), 0, "the root handled it: no beep");
    let root = core.core.root();
    core.core
        .lease()
        .set_flags(root, NodeFlags::POINTER)
        .unwrap();
    core.event(&command(kui_types::Command::Copy, core.now));
    core.event(&command(kui_types::Command::Paste, core.now));
    core.build();
    assert_eq!(
        (sink.wakes(), calls.take().beep),
        (1, true),
        "one beep for both"
    );
    core.build();
    assert!(!calls.take().beep, "none owed after the take");
}

/// A menu's command reaches its handler with the OS's time for it, not
/// the time the main thread received it, as a key does.
#[test]
fn a_command_keeps_its_os_time() {
    let mut core = Core::new(None);
    let os = core.now;
    let received = os + Duration::from_millis(3);
    core.event(&WindowEvent::Input(InputEvent::Command {
        command: kui_types::Command::Undo,
        text: String::new(),
        seen: 0,
        repeat: false,
        timestamp: EventTimestamp::new(os, received, 0),
    }));
    core.build();
    let root = core.core.root();
    let mut lease = core.core.lease();
    assert_eq!(
        lease.body_mut::<Board>(root).unwrap().commands,
        (1, Some(Stamp { os, received }))
    );
}

/// The harness sends a menu's command as the host's view does, so a test
/// drives one with no menu.
#[test]
fn the_harness_sends_a_command() {
    let log = Log::default();
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| setup(lease, Some(&log)));
    harness.steps(2);
    log.lock().unwrap().clear();
    harness.command(kui_types::Command::Redo);
    harness.steps(1);
    assert_eq!(*log.lock().unwrap(), ["board command Redo"]);
}

/// A Paste reaches the focus with the text the host read from the
/// pasteboard, line breaks and all, through the window's channel and the
/// pending arena; any other command carries none. A paste longer than the
/// arena's room arrives whole.
#[test]
fn a_paste_reaches_the_focus_with_its_text() {
    let log = Log::default();
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| setup(lease, Some(&log)));
    harness.steps(2);
    log.lock().unwrap().clear();
    harness.paste("a\nb");
    harness.command(kui_types::Command::Undo);
    harness.steps(1);
    assert_eq!(
        *log.lock().unwrap(),
        ["board command Paste \"a\\nb\"", "board command Undo"]
    );
    log.lock().unwrap().clear();
    let oversize = "y".repeat(kui_core::input::Pending::TEXT + 1);
    harness.paste(&oversize);
    harness.steps(1);
    assert_eq!(
        *log.lock().unwrap(),
        [format!("board command Paste {oversize:?}")],
        "the whole text"
    );
}

/// The harness sees what the host would be asked (F-543): a command
/// nothing answers owes one beep, however many there were, and one the
/// root answers owes none; a node's Copy owes the pasteboard its text,
/// the newest of two, once.
#[test]
fn the_harness_sees_the_beep_and_the_copy() {
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| setup(lease, None));
    harness.steps(2);
    let _ = harness.take_host_calls();
    harness.command(kui_types::Command::Undo);
    harness.steps(1);
    assert!(
        !harness.take_host_calls().beep,
        "the root answered: no beep"
    );
    harness.edit(|lease| {
        let root = lease.root();
        lease.set_flags(root, NodeFlags::POINTER).unwrap();
    });
    harness.command(kui_types::Command::Copy);
    harness.command(kui_types::Command::Paste);
    harness.steps(1);
    let calls = harness.take_host_calls();
    assert!(calls.beep, "nothing answered");
    assert_eq!(calls.clipboard, None, "nothing copied");
    harness.steps(1);
    assert!(!harness.take_host_calls().beep, "one beep for both");
    harness.edit(|lease| {
        let root = lease.root();
        lease
            .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
            .unwrap();
        lease.focus(Some(root));
        lease.body_mut::<Board>(root).unwrap().copies = Some("first");
    });
    harness.steps(1);
    harness.command(kui_types::Command::Copy);
    harness.steps(1);
    harness.edit(|lease| {
        let root = lease.root();
        lease.body_mut::<Board>(root).unwrap().copies = Some("last");
    });
    harness.command(kui_types::Command::Copy);
    harness.steps(1);
    let calls = harness.take_host_calls();
    assert_eq!(
        calls.clipboard,
        Some((2, Arc::from("last"))),
        "the newer copy, the window's second write"
    );
    assert!(!calls.beep, "answered");
    assert!(harness.take_host_calls().is_empty(), "taken once");
}

/// The app's items a window enables and checks: Bold is gated, Show Grid
/// checkable, Live both.
const BOLD: kui_types::CommandId = kui_types::CommandId(1);
const GRID: kui_types::CommandId = kui_types::CommandId(2);
const LIVE: kui_types::CommandId = kui_types::CommandId(3);

const FORMAT_BAR: kui_types::CheckedBar = kui_types::assert_bar(&[
    kui_types::Menu::app(&[]),
    kui_types::Menu::new(
        "Format",
        &[
            kui_types::Item::new("Bold", BOLD).gated(),
            kui_types::Item::new("Show Grid", GRID).checkable(),
            kui_types::Item::new("Live", LIVE).gated().checkable(),
        ],
    ),
]);

/// A root whose `Props` writes Bold's and Show Grid's bits from its
/// fields, as a menu bridge does.
struct MenuBridge {
    bold: bool,
    grid: bool,
}

impl Body for MenuBridge {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_command_enabled(BOLD, self.bold);
        cx.set_command_checked(GRID, self.grid);
    }
}

/// Item `id` as the host's menu reads it: enabled, and its check mark.
fn menu_item(harness: &Harness, id: kui_types::CommandId) -> (bool, Option<bool>) {
    harness
        .menu_words()
        .item(ItemTag::of(id, FORMAT_BAR.index()))
}

/// The words a window writes reach the host's menu with no further input
/// (foundation audit A6): a `Props` body's at the end of its frame, an
/// ingest's apply's at the end of the frame that drains it, and covered,
/// where no frame runs, an ingest's and a lease's at the end of their
/// step.
#[test]
fn the_menu_words_reach_the_host_visible_and_covered() {
    let config = Config {
        menu_bar: &FORMAT_BAR,
        ..Config::default()
    };
    let mut harness = Harness::with_config(
        Env::PANEL,
        config,
        MenuBridge {
            bold: false,
            grid: true,
        },
    );
    assert_eq!(
        menu_item(&harness, BOLD),
        (false, None),
        "Props greyed Bold"
    );
    assert_eq!(
        menu_item(&harness, GRID),
        (true, Some(true)),
        "and checked Grid"
    );
    assert_eq!(
        menu_item(&harness, LIVE),
        (true, Some(false)),
        "as it starts"
    );
    let root = harness.root();
    harness.edit_body::<MenuBridge, _>(root, LaneBits::from_bits(1 << PROPS), |bridge| {
        bridge.bold = true;
    });
    harness.steps(1);
    assert_eq!(menu_item(&harness, BOLD), (true, None), "the next Props");
    let (inbox, live) =
        kui_core::inbox::Inbox::new(harness.core().changes(), 8, kui_core::inbox::Never);
    harness.edit(|lease| {
        let st = lease.insert_state(|_| 0_u8);
        lease.own_inbox(inbox, st, |_: &mut u8, marks, on: &mut bool| {
            marks.set_command_enabled(LIVE, *on);
            marks.set_command_checked(LIVE, *on);
        });
    });
    harness.steps(1);
    live.try_push(false).expect("room");
    harness.steps(1);
    assert_eq!(
        menu_item(&harness, LIVE),
        (false, Some(false)),
        "a frame's ingest"
    );
    live.try_push(true).expect("room");
    harness.steps(1);
    assert_eq!(menu_item(&harness, LIVE), (true, Some(true)));
    harness.send(WindowEvent::Occluded { occluded: true });
    let covered = harness.now();
    harness.run_until(covered);
    let presents = harness.presents();
    let ingests = harness.core().ingests();
    live.try_push(false).expect("room");
    harness.run_until(covered + Duration::from_secs(1));
    assert_eq!(harness.core().ingests(), ingests + 1, "one covered ingest");
    assert_eq!(
        menu_item(&harness, LIVE),
        (false, Some(false)),
        "the covered ingest's apply"
    );
    harness.edit(|lease| lease.set_command_enabled(BOLD, false));
    harness.run_until(covered + Duration::from_secs(2));
    assert_eq!(
        menu_item(&harness, BOLD),
        (false, None),
        "a covered lease's"
    );
    assert_eq!(harness.presents(), presents, "no frame while covered");
}

/// A host's cell takes the window's menu words as it is attached, before
/// the window's first step (a runner attaches its cell after the app's
/// setup and before the UI thread starts): a setup's grey shows at once.
/// The control: the cell, before it is attached, holds the defaults.
#[test]
fn a_cell_takes_the_menu_words_as_it_is_attached() {
    let config = Config {
        menu_bar: &FORMAT_BAR,
        ..Config::default()
    };
    let (calls, _sink) = HostCallCell::counting(WindowId::next());
    let held = Arc::clone(&calls);
    let item = move |id| held.commands().item(ItemTag::of(id, FORMAT_BAR.index()));
    let harness = Harness::with_attached(Env::PANEL, config, (), |mut core: CoreWindow| {
        let mut lease = core.phases_mut().lease();
        lease.set_command_enabled(BOLD, false);
        lease.set_command_checked(LIVE, true);
        assert_eq!(item(BOLD), (true, None), "a new cell's defaults");
        let core = core.with_host_calls(calls);
        assert_eq!(item(BOLD), (false, None), "the setup's grey, attached");
        assert_eq!(item(LIVE), (true, Some(true)), "and its check");
        core
    });
    assert_eq!(item(BOLD), (false, None), "after the first step");
    assert_eq!(
        menu_item(&harness, BOLD),
        (true, None),
        "not the harness's cell"
    );
}

/// A background change reaches the host once, when the loop takes it
/// (after the frame's present call): through the window's host-call cell
/// (the native window's colour) and the take's answer (the surface
/// layer's); the colour held writes nothing.
#[test]
fn the_background_reaches_the_host_once_per_change() {
    let (calls, sink) = HostCallCell::counting(WindowId::next());
    let mut core = Core::with_calls(None, Some(Arc::clone(&calls)));
    let color = kui_types::Color::rgb(242, 245, 250);
    core.core.set_background(color);
    assert_eq!(sink.wakes(), 0, "nothing reaches the host before the take");
    assert_eq!(UiCore::<()>::take_background(&mut core.core), Some(color));
    assert_eq!((sink.wakes(), calls.take().background), (1, Some(color)));
    core.core.set_background(color);
    assert_eq!(UiCore::<()>::take_background(&mut core.core), None);
    assert_eq!(sink.wakes(), 1, "the colour held writes nothing");
}

/// A steady stream of moves, one a frame, allocates nothing: the queue,
/// the hit test, the chain and the handler's write all reuse what they
/// hold.
#[test]
fn a_steady_move_frame_allocates_nothing() {
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| setup(lease, None));
    harness.steps(4);
    let mut x = 0.0;
    harness.assert_no_allocs(64, |harness| {
        x += 1.0;
        harness.pointer_move(x, 7.0);
    });
    assert_eq!(
        harness.body::<Board>(harness.root()).unwrap().painted,
        (x, 7.0)
    );
}

/// A cursor change wakes the main thread with no allocation on either
/// side: the window's cell signals a wake source (an atomic latch and a
/// run-loop source) through a sink like the runner's once the text view is
/// installed, and the source's callback takes the calls, as the view's
/// does. The run loop turns after each write, outside the counted spans,
/// and its callback clears the latch, so every write signals. winit's
/// proxy, which it replaces, sends on a channel that allocates a block
/// every few dozen sends: the control below counts those.
#[cfg(target_os = "macos")]
#[test]
fn a_cursor_change_wakes_the_main_thread_without_allocating() {
    use std::cell::{Cell, OnceCell};
    use std::rc::Rc;

    use kui_counters::alloc::Snapshot;
    use kui_host::app::host_calls::{HostCallSink, HostCalls};
    use kui_host::window::main_wake::MainWakeSource;
    use objc2_core_foundation_03::{CFRunLoop, kCFRunLoopDefaultMode};

    /// The runner's sink once its view is installed: the view's wake.
    struct ViewSink(Arc<dyn ImeWake>);
    impl HostCallSink for ViewSink {
        fn queue(&self, _id: WindowId) {
            self.0.wake();
        }
    }
    // The callback's takes and their allocations.
    let taken = Rc::new(Cell::new((0_u32, 0_u64)));
    let cell: Rc<OnceCell<Arc<HostCallCell>>> = Rc::default();
    let (seen, held) = (Rc::clone(&taken), Rc::clone(&cell));
    let source = MainWakeSource::new(move || {
        let before = Snapshot::now();
        let calls = held.get().expect("made").take();
        let allocs = Snapshot::now().since(before).allocs();
        std::hint::black_box(calls);
        let (count, total) = seen.get();
        seen.set((count + 1, total + allocs));
    });
    let sink = Arc::new(ViewSink(source.wake()));
    let cell = Arc::clone(cell.get_or_init(|| Arc::new(HostCallCell::new(WindowId::next(), sink))));
    let icons = [Icon::Text, Icon::Pointer];
    let write = |i: usize| {
        cell.write(HostCalls {
            cursor: Some(icons[i % 2]),
            ..HostCalls::default()
        });
    };
    // The main thread's turn: runs the source's callback once.
    // SAFETY: CoreFoundation's constant, set before any code runs.
    let turn = || CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.0, true);
    write(0);
    turn();
    assert_eq!(taken.get().0, 1, "the turn ran the take");
    let before = Snapshot::now();
    drop(std::hint::black_box(Box::new(0_u64)));
    assert_eq!(
        Snapshot::now().since(before).allocs(),
        1,
        "the counter counts"
    );
    let mut writes = 0;
    for i in 1..=1_000 {
        let before = Snapshot::now();
        write(i);
        writes += Snapshot::now().since(before).allocs();
        turn();
    }
    assert_eq!(
        (writes, taken.get()),
        (0, (1_001, 0)),
        "a thousand writes, each signalled and taken"
    );
    drop(source);
    // The control: the proxy's channel send, a thousand times.
    let (tx, rx) = std::sync::mpsc::channel::<u8>();
    let before = Snapshot::now();
    for _ in 0..1_000 {
        tx.send(0).unwrap();
    }
    assert!(
        Snapshot::now().since(before).allocs() > 0,
        "the channel allocates its blocks"
    );
    drop(rx);
}

/// Each frame's click, drag, key to the focused board and scroll allocate
/// nothing either: the focus and gesture paths, the long press's arming,
/// the wheel's hit test and the cursor query reuse what they hold.
#[test]
fn a_steady_gesture_and_key_frame_allocates_nothing() {
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| {
        setup(lease, None);
        let flags = NodeFlags::FOCUSABLE | NodeFlags::GESTURES | NodeFlags::CURSOR;
        lease.set_flags(lease.root(), POINTER_KEYS | flags).unwrap();
    });
    harness.steps(4);
    let mut x = 0.0;
    harness.assert_no_allocs(64, |harness| {
        x += 1.0;
        let now = harness.now();
        harness.pointer_move(x, 7.0);
        for (pressed, to) in [(true, x), (false, x), (true, x), (false, x + 10.0)] {
            harness.pointer_move(to, 7.0);
            harness.pointer_button(pressed, to, 7.0);
        }
        harness.send(WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Named(NamedKey::Enter),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: None,
                command: None,
            },
            timestamp: timestamp(now),
        }));
        let delta = ScrollDelta::Pixels { x: 0.0, y: 1.0 };
        harness.send(WindowEvent::PointerSignal(signal(delta, now)));
    });
}

/// A frame of typed keys to the focused board allocates nothing: the
/// host's key text rides inline, or shared when it is long, into the
/// core's text arena (F-205a).
#[test]
fn a_typed_key_frame_allocates_nothing() {
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| {
        setup(lease, None);
        let root = lease.root();
        lease
            .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
            .unwrap();
        lease.focus(Some(root));
    });
    harness.steps(4);
    let texts = [
        KeyText::new("a"),
        KeyText::new("a key's text longer than 23 bytes"),
    ];
    assert!(!texts[0].is_heap_allocated() && texts[1].is_heap_allocated());
    let mut x = 0.0;
    harness.assert_no_allocs(64, |harness| {
        x += 1.0;
        let now = harness.now();
        // The move's write gives each tick its frame.
        harness.pointer_move(x, 7.0);
        for text in &texts {
            harness.send(WindowEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Character('a'),
                    physical_key: PhysicalKey::Unidentified,
                    modifiers: Modifiers::default(),
                    repeat: false,
                    text: Some(KeyText::clone(text)),
                    command: None,
                },
                timestamp: timestamp(now),
            }));
        }
    });
    let typed = harness.body::<Board>(harness.root()).unwrap().typed;
    assert_eq!(typed % 34, 0, "{typed}");
    assert!(
        typed >= 64 * 34,
        "every frame's keys reached the board: {typed}"
    );
}

/// A frame of menu commands to the focused board allocates nothing: a
/// command is a copy along the key route's buffers, which it reuses. So
/// is a Paste whose text the host already read (its event is made before
/// the count): the text goes into the pending arena's kept room.
#[test]
fn a_command_frame_allocates_nothing() {
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| {
        setup(lease, None);
        let root = lease.root();
        lease
            .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
            .unwrap();
        lease.focus(Some(root));
    });
    harness.steps(4);
    let mut x = 0.0;
    let mut pastes: Vec<WindowEvent> = (0..128).map(|_| paste("pasted\ntext")).collect();
    harness.assert_no_allocs(64, |harness| {
        x += 1.0;
        // The move's write gives each tick its frame.
        harness.pointer_move(x, 7.0);
        harness.command(kui_types::Command::Undo);
        harness.command(kui_types::Command::App(kui_types::CommandId(1)));
        harness.send(pastes.pop().expect("one paste a tick"));
    });
    let board = harness.body::<Board>(harness.root()).unwrap();
    assert!(
        board.commands.0 >= 3 * 64,
        "every frame's commands reached the board: {}",
        board.commands.0
    );
    assert!(
        board.pasted >= 64 * 11,
        "the pastes' text: {}",
        board.pasted
    );
}

/// A Paste of `text`, as the host sends one after reading the pasteboard,
/// with no clipboard write of the window's taken.
fn paste(text: &str) -> WindowEvent {
    paste_event(text, 0, false)
}

/// A Paste of `text` read when the host had taken the window's clipboard
/// writes up to `seen`, from a held chord's key repeat when `repeat`.
fn paste_event(text: &str, seen: u32, repeat: bool) -> WindowEvent {
    WindowEvent::Input(InputEvent::Command {
        command: kui_types::Command::Paste,
        text: text.to_owned(),
        seen,
        repeat,
        timestamp: timestamp(Instant::now()),
    })
}

kui_core::state! {
    /// A form of one field, for the paste bound through the window.
    struct Note {
        text: kui_widgets::FieldState,
    }
}

/// One text field of the default paste bound.
#[derive(PartialEq)]
struct NoteView {
    st: StateId<Note>,
    style: kui_text::StyleId,
}

impl kui_widgets::Component for NoteView {
    fn view(&self, ui: &mut kui_widgets::Ui<'_>) {
        ui.add(kui_widgets::TextField::of(Note::text(self.st), self.style).width(180.0));
    }
}

/// A paste over a text field's bound but under the host's ceiling, sent
/// through the window's translate as the host sends it: refused, with one
/// beep and no change; a small paste after it lands. The pending arena,
/// which copied the refused text (longer than its first room), grew once
/// for it and kept that room for a second paste as long.
#[test]
fn a_paste_past_the_fields_bound_is_refused_through_the_window() {
    type NoteField =
        kui_widgets::TextFieldBody<kui_core::phase::Lens<Note, kui_widgets::FieldState>>;
    let mut declared = kui_text::DeclaredStyles::new();
    let style = declared.declare(
        &kui_text::TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(kui_text::TextOverflow::Visible),
    );
    let fonts = Arc::new(kui_text::testing::plex_sans_with(
        kui_theme_rubber::RUBBER_GLYPHS.sets(),
    ));
    let cfg = Config::default().with_text(kui_core::phase::TextConfig::new(fonts, declared));
    let mut made = None;
    let mut harness = Harness::with_root(Env::PANEL, cfg, |cx| {
        let themes = kui_theme_rubber::THEME.install(cx);
        let st = cx.insert_state(|c| Note {
            text: kui_widgets::FieldState::new(c),
        });
        made = Some(st);
        themes.root(NoteView { st, style })
    });
    let st = made.expect("the form");
    harness.steps(2);
    let field = {
        let phases = harness.core().phases();
        let mut stack = vec![phases.root()];
        let mut found = None;
        while let Some(node) = stack.pop() {
            if phases.body::<NoteField>(node).is_some() {
                found = Some(node);
            }
            stack.extend(phases.nodes().children(node).expect("mounted").iter());
        }
        found.expect("the field")
    };
    harness.edit(|lease| lease.focus(Some(field)));
    harness.steps(1);
    let text = |harness: &mut Harness| {
        harness.edit(|lease| {
            let lease = &*lease;
            lease.state(st).unwrap().text.text(lease).to_owned()
        })
    };
    let _ = harness.take_host_calls();
    let growths = harness.core_mut().pending_mut().growths();
    // Past the field's bound and the arena's first room, so the copy grows
    // the arena once.
    let over =
        "o".repeat(kui_widgets::DEFAULT_FIELD_MAX_BYTES.max(kui_core::input::Pending::TEXT) + 1);
    assert!(
        over.len() < kui_types::PASTE_CEILING,
        "under the host's ceiling"
    );
    harness.paste(&over);
    harness.steps(1);
    assert!(harness.take_host_calls().beep, "refused, with a beep");
    assert_eq!(text(&mut harness), "", "no change");
    let grew = |harness: &mut Harness| harness.core_mut().pending_mut().growths() - growths;
    assert_eq!(grew(&mut harness), 1, "the arena grew once for it");
    harness.paste(&over);
    harness.steps(1);
    assert!(harness.take_host_calls().beep, "refused again");
    assert_eq!(grew(&mut harness), 1, "and kept its room");
    harness.paste("small");
    harness.steps(1);
    assert!(!harness.take_host_calls().beep, "the control lands");
    assert_eq!(text(&mut harness), "small");
}

/// A Paste's mark survives the window's translate. Through the window
/// core, with one frame: a Cut, then a Paste read before the cut reached
/// the pasteboard (mark 0), delivers the cut text, so a field that cut
/// its text gets it back as it began; the host calls taken after carry
/// the cut with its write's number. A Paste that saw it (mark 1) delivers
/// its own read.
#[test]
fn seen_survives_the_window_translate() {
    let log = Log::default();
    let (calls, _sink) = HostCallCell::counting(WindowId::next());
    let mut core = Core::with_calls(Some(&log), Some(Arc::clone(&calls)));
    {
        let mut lease = core.core.lease();
        let root = lease.root();
        lease.body_mut::<Board>(root).unwrap().copies = Some("cut text");
    }
    core.build();
    let _ = calls.take();
    log.lock().unwrap().clear();
    core.event(&WindowEvent::Input(InputEvent::Command {
        command: kui_types::Command::Cut,
        text: String::new(),
        seen: 0,
        repeat: false,
        timestamp: timestamp(core.now),
    }));
    core.event(&paste_event("old text", 0, false));
    core.build();
    assert_eq!(
        *log.lock().unwrap(),
        ["board command Cut", "board command Paste \"cut text\""]
    );
    assert_eq!(calls.take().clipboard, Some((1, Arc::from("cut text"))));
    log.lock().unwrap().clear();
    core.event(&paste_event("other", 1, false));
    core.build();
    assert_eq!(*log.lock().unwrap(), ["board command Paste \"other\""]);
}

/// The harness stamps a Paste as a host that took every write the window
/// had dispatched: a Copy stepped before it is behind its read, so the
/// read lands; a Cut sent in the same step is not, so the cut text comes
/// back.
#[test]
fn the_harness_stamps_a_paste_with_the_writes_dispatched() {
    let log = Log::default();
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| {
        setup(lease, Some(&log));
        let root = lease.root();
        lease.body_mut::<Board>(root).unwrap().copies = Some("y");
    });
    harness.steps(2);
    log.lock().unwrap().clear();
    harness.command(kui_types::Command::Copy);
    harness.steps(1);
    harness.paste("x");
    harness.steps(1);
    assert_eq!(
        *log.lock().unwrap(),
        ["board command Copy", "board command Paste \"x\""]
    );
    log.lock().unwrap().clear();
    harness.command(kui_types::Command::Cut);
    harness.paste("stale");
    harness.steps(1);
    assert_eq!(
        *log.lock().unwrap(),
        ["board command Cut", "board command Paste \"y\""],
        "the cut text comes back"
    );
}

/// A held chord's Paste reaches the focus as a repeat, and a menu click's
/// as none, through the window's translate.
#[test]
fn a_held_paste_arrives_as_a_repeat() {
    let log = Log::default();
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| setup(lease, Some(&log)));
    harness.steps(2);
    log.lock().unwrap().clear();
    harness.send(paste_event("t", 0, true));
    harness.send(paste_event("t", 0, false));
    harness.steps(1);
    assert_eq!(
        *log.lock().unwrap(),
        [
            "board command Paste \"t\" repeat",
            "board command Paste \"t\""
        ]
    );
}

/// A frame with a node's Copy allocates the copied text once, and nothing
/// more: the lease makes it shared (the window keeps it for a Paste read
/// before it reached the host), the frame hands the host-call cell a
/// second reference, and the cell's take hands that over. The other frames
/// allocate nothing.
#[test]
fn a_copy_frame_allocates_only_its_text() {
    use kui_counters::alloc::Snapshot;
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| {
        setup(lease, None);
        let root = lease.root();
        lease
            .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
            .unwrap();
        lease.focus(Some(root));
        lease.body_mut::<Board>(root).unwrap().copies = Some("copied");
    });
    harness.steps(4);
    let mut x = 0.0;
    let mut frame = |harness: &mut Harness, copy: bool| {
        x += 1.0;
        harness.pointer_move(x, 7.0);
        if copy {
            harness.command(kui_types::Command::Copy);
        }
        let step = harness.step();
        assert_eq!(step.builds, 1, "each tick builds");
        // The host's take, inside the count: it allocates nothing (the
        // window keeps the text it shares).
        drop(harness.take_host_calls());
    };
    for _ in 0..8 {
        frame(&mut harness, true);
    }
    let planted = Snapshot::now();
    drop(std::hint::black_box(Box::new(0_u64)));
    assert_eq!(
        Snapshot::now().since(planted).allocs(),
        1,
        "the counter counts"
    );
    let mut allocs = Vec::new();
    for copy in [true, false].repeat(32) {
        let before = Snapshot::now();
        frame(&mut harness, copy);
        allocs.push((copy, Snapshot::now().since(before).allocs()));
    }
    for (copy, made) in allocs {
        assert_eq!(made, u64::from(copy), "a frame with copy {copy}");
    }
}

/// A text input from the host, numbered as the runner numbers them: in
/// the order sent, each one part of no composition.
fn text_input(input: TextInputEvent, at: Instant) -> WindowEvent {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    WindowEvent::Input(InputEvent::Text {
        input,
        entry: TextEntry {
            seq,
            comp_start: seq,
        },
        typed: None,
        timestamp: timestamp(at),
    })
}

/// `event`'s number, when it is a text input.
fn seq_of(event: &WindowEvent) -> u64 {
    match event {
        WindowEvent::Input(InputEvent::Text { entry, .. }) => entry.seq,
        _ => 0,
    }
}

/// The text client's slot gets what the core read of the focused text:
/// after a frame that dispatched a text input or changed it, and at once
/// for a text input dispatched while the window is covered, with its rects
/// marked unmeasured, which the exposure frame stores again measured. A
/// covered window does no other work: a lease's change waits for the
/// uncover.
#[test]
fn the_text_clients_slot_follows_the_frames_and_the_cover() {
    let (slot, tx) = ime_slot(ImeSnapshot::NONE);
    let mut core = Core::with_calls(None, None).with_ime_slot(tx);
    let root = core.core.root();
    {
        let mut lease = core.core.lease();
        let flags = POINTER_KEYS | NodeFlags::FOCUSABLE | NodeFlags::TEXT_INPUT;
        lease.set_flags(root, flags).unwrap();
        lease.focus(Some(root));
    }
    core.event(&moved(1.0, 1.0, core.now));
    core.build();
    let first = slot.load();
    assert_ne!(first.owner, 0, "the focus takes text");
    assert_eq!(
        (first.seq, first.text),
        (0, None),
        "the board answers nothing"
    );
    let typed = text_input(
        TextInputEvent::Insert {
            text: "a".into(),
            replace: None,
        },
        core.now,
    );
    core.event(&typed);
    assert_eq!(slot.load(), first, "nothing before the frame");
    core.build();
    let read = slot.load();
    assert_eq!((read.seq, read.geometry_ok), (seq_of(&typed), true));
    core.event(&WindowEvent::Occluded { occluded: true });
    let typed = text_input(
        TextInputEvent::Insert {
            text: "b".into(),
            replace: None,
        },
        core.now,
    );
    core.event(&typed);
    let read = slot.load();
    assert_eq!(
        (read.seq, read.geometry_ok),
        (seq_of(&typed), false),
        "covered: stored at the dispatch, with no measured rects"
    );
    core.event(&WindowEvent::Occluded { occluded: false });
    core.next_wake();
    let read = slot.load();
    assert_eq!(
        (read.seq, read.geometry_ok),
        (seq_of(&typed), true),
        "uncovered with no work waiting: the last frame's rects are current, stored at the wake"
    );
    core.build();
    assert_eq!(slot.load(), read, "the exposure frame has nothing new");
    core.core
        .lease()
        .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
        .unwrap();
    core.next_wake();
    let read = slot.load();
    assert_eq!(
        (read.owner, read.barrier),
        (0, seq_of(&typed)),
        "a flag cleared with no input and no frame: stored at the loop's next wake"
    );
    core.event(&WindowEvent::Occluded { occluded: true });
    let flags = POINTER_KEYS | NodeFlags::FOCUSABLE | NodeFlags::TEXT_INPUT;
    core.core.lease().set_flags(root, flags).unwrap();
    assert!(
        matches!(core.next_wake(), ControlFlow::Break),
        "a covered window does no work"
    );
    assert_eq!(slot.load().owner, 0, "covered: the lease's change waits");
    core.event(&WindowEvent::Occluded { occluded: false });
    core.next_wake();
    core.build();
    let read = slot.load();
    assert_eq!(
        (read.owner != 0, read.geometry_ok),
        (true, true),
        "uncovered: stored with measured rects"
    );
}

/// A covered window does no work, so the text client catches up at the
/// uncover: a text input dispatched while covered is stored at its
/// dispatch with no measured rects, and a lease's focus change while
/// covered waits, its IME mode with it; the first frame after the uncover
/// stores both, measured, with the new mode in that store.
#[test]
fn the_text_client_catches_up_on_the_first_frame_after_an_uncover() {
    let (slot, tx) = ime_slot(ImeSnapshot::NONE);
    let mut core = Core::new(None).with_ime_slot(tx);
    let load = || slot.load();
    let root = core.core.root();
    {
        let mut lease = core.core.lease();
        let flags = POINTER_KEYS | NodeFlags::FOCUSABLE | NodeFlags::TEXT_INPUT;
        lease.set_flags(root, flags).unwrap();
        lease.focus(Some(root));
    }
    core.event(&moved(1.0, 1.0, core.now));
    core.build();
    let owner = load().owner;
    assert_ne!(owner, 0, "the focus takes text");
    assert_eq!(load().mode(), ImeMode::Text);
    core.event(&WindowEvent::Occluded { occluded: true });
    let typed = text_input(
        TextInputEvent::Insert {
            text: "a".into(),
            replace: None,
        },
        core.now,
    );
    core.event(&typed);
    let read = load();
    assert_eq!(
        (read.owner, read.seq, read.geometry_ok),
        (owner, seq_of(&typed), false),
        "covered: the text input is stored at its dispatch, unmeasured"
    );
    core.core.lease().focus(None);
    assert!(matches!(core.next_wake(), ControlFlow::Break));
    assert_eq!(
        (load().owner, load().mode()),
        (owner, ImeMode::Text),
        "covered: the focus change waits, and its mode with it"
    );
    core.event(&WindowEvent::Occluded { occluded: false });
    core.next_wake();
    core.build();
    let read = load();
    assert_eq!(
        (read.owner, read.barrier, read.geometry_ok, read.mode()),
        (0, seq_of(&typed), true, ImeMode::Disabled),
        "the first frame after the uncover stores both, measured, with the mode"
    );
}

/// Counts the wakes the UI side sends the text client.
#[derive(Default)]
struct Wakes(AtomicU64);

impl ImeWake for Wakes {
    fn wake(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

impl Wakes {
    fn take(&self) -> u64 {
        self.0.swap(0, Ordering::Relaxed)
    }
}

/// The text client is woken after a store it acts on: one with a text
/// focus, and the one that ends it; after a frame that presents, once its
/// present call returned. A store with no text focus before or after it,
/// and the same barrier, wakes nothing.
#[test]
fn the_text_client_is_woken_for_a_store_it_acts_on() {
    let (slot, tx) = ime_slot(ImeSnapshot::NONE);
    let wakes = Arc::new(Wakes::default());
    let tx = tx.with_wake(Arc::clone(&wakes) as Arc<dyn ImeWake>);
    let mut core = Core::with_calls(None, None).with_ime_slot(tx);
    let root = core.core.root();
    {
        let mut lease = core.core.lease();
        lease
            .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
            .unwrap();
        lease.focus(Some(root));
    }
    core.event(&moved(1.0, 1.0, core.now));
    core.build();
    let _ = slot.take();
    let dropped = text_input(
        TextInputEvent::Insert {
            text: "a".into(),
            replace: None,
        },
        core.now,
    );
    core.event(&dropped);
    core.build();
    let read = slot.take().expect("the input's number");
    assert_eq!((read.seq, read.text), (seq_of(&dropped), None));
    assert_eq!(wakes.take(), 0, "no text focus, the same barrier");
    let flags = POINTER_KEYS | NodeFlags::FOCUSABLE | NodeFlags::TEXT_INPUT;
    core.core.lease().set_flags(root, flags).unwrap();
    core.next_wake();
    assert_ne!(slot.take().expect("text focus").owner, 0);
    assert_eq!(wakes.take(), 1, "a text focus");
    let typed = text_input(
        TextInputEvent::Insert {
            text: "a".into(),
            replace: None,
        },
        core.now,
    );
    core.event(&typed);
    assert!(!core.build(), "nothing to draw");
    assert_eq!(slot.take().expect("typed").seq, seq_of(&typed));
    assert_eq!(
        wakes.take(),
        1,
        "an input applied, with no present to wait for"
    );
    let typed = text_input(
        TextInputEvent::Insert {
            text: "b".into(),
            replace: None,
        },
        core.now,
    );
    core.event(&typed);
    {
        let mut lease = core.core.lease();
        lease.body_mut::<Board>(root).unwrap().kid = [10.0, 10.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE | 1 << PAINT));
    }
    assert!(core.build(), "the frame presents");
    assert_eq!(slot.take().expect("typed").seq, seq_of(&typed));
    assert_eq!(wakes.take(), 0, "the wake waits for the present call");
    UiCore::<()>::presented_call(&mut core.core, &FrameTimings::new(core.frames));
    assert_eq!(wakes.take(), 1, "then goes");
    let typed = text_input(
        TextInputEvent::Insert {
            text: "c".into(),
            replace: None,
        },
        core.now,
    );
    core.event(&typed);
    {
        let mut lease = core.core.lease();
        lease.body_mut::<Board>(root).unwrap().kid = [20.0, 20.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE | 1 << PAINT));
    }
    assert!(core.build(), "the frame presents");
    assert_eq!(wakes.take(), 0, "the wake waits");
    UiCore::<()>::skipped(&mut core.core, core.frames, SlotOutcome::SurfaceLost);
    assert_eq!(
        wakes.take(),
        1,
        "and goes when the frame never reaches the glass"
    );
    core.core
        .lease()
        .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
        .unwrap();
    core.next_wake();
    assert_eq!(slot.take().expect("ended").owner, 0);
    assert_eq!(wakes.take(), 1, "the text focus ended");
}

/// The IME mode reaches the host inside the text client's store it goes
/// with: the new owner's answer with `Text` when the focus starts taking
/// text, none with `Disabled` when it stops, so a host never routes by one
/// owner while it answers from another's. Uncovered, the frame stores it;
/// at a wake with a frame waiting, it waits for that frame.
#[test]
fn the_ime_mode_rides_in_the_store_it_goes_with() {
    let (slot, tx) = ime_slot(ImeSnapshot::NONE);
    let mut core = Core::new(None).with_ime_slot(tx);
    let taken = || {
        slot.take()
            .map(|snapshot| (snapshot.mode(), snapshot.owner))
    };
    let root = core.core.root();
    let text_flags = POINTER_KEYS | NodeFlags::FOCUSABLE | NodeFlags::TEXT_INPUT;
    {
        let mut lease = core.core.lease();
        lease.set_flags(root, text_flags).unwrap();
        lease.focus(Some(root));
    }
    core.event(&moved(1.0, 1.0, core.now));
    core.build();
    let (mode, owner) = taken().expect("the owner changed");
    assert_eq!(mode, ImeMode::Text);
    assert_ne!(owner, 0, "the focus takes text");
    core.core
        .lease()
        .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
        .unwrap();
    core.event(&moved(2.0, 2.0, core.now));
    core.build();
    assert_eq!(taken(), Some((ImeMode::Disabled, 0)), "the flag cleared");
    {
        let mut lease = core.core.lease();
        lease.set_flags(root, text_flags).unwrap();
        lease.dirty(root, LaneBits::from_bits(1 << PAINT));
    }
    assert!(matches!(core.next_wake(), ControlFlow::Continue));
    assert_eq!(taken(), None, "a frame waits: the store waits for it");
    core.build();
    assert_eq!(taken(), Some((ImeMode::Text, owner)));
}

/// The host's text input reaches a focused board that takes text, as text
/// events with their text, and a key's command rides on its key; the host
/// reads the IME mode in each store of the text client's slot.
#[test]
fn text_input_and_the_ime_mode_go_through_the_window() {
    let log: Log = Arc::default();
    let (slot, tx) = ime_slot(ImeSnapshot::NONE);
    let mut core = Core::new(Some(&log)).with_ime_slot(tx);
    let mode = || slot.take().map(|snapshot| snapshot.mode());
    let root = core.core.root();
    let text_flags = POINTER_KEYS | NodeFlags::FOCUSABLE | NodeFlags::TEXT_INPUT;
    {
        let mut lease = core.core.lease();
        lease.set_flags(root, text_flags).unwrap();
        lease.focus(Some(root));
    }
    core.event(&moved(1.0, 1.0, core.now));
    core.build();
    assert_eq!(mode(), Some(ImeMode::Text));
    log.lock().unwrap().clear();
    let selected = Utf16Range::new(1, 1);
    for input in [
        TextInputEvent::Insert {
            text: "é".into(),
            replace: None,
        },
        TextInputEvent::Mark {
            text: "か".into(),
            selected,
            replace: None,
        },
        TextInputEvent::Unmark,
        TextInputEvent::Command(TextCommand::SelectAll),
    ] {
        core.event(&text_input(input, core.now));
    }
    core.event(&WindowEvent::Input(InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Home),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
            repeat: false,
            text: None,
            command: Some(TextCommand::SelectAll),
        },
        timestamp: timestamp(core.now),
    }));
    core.build();
    let texts: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("text") || line.contains("key"))
        .cloned()
        .collect();
    assert_eq!(
        texts,
        [
            "board text Insert { text: \"é\", replace: None }".to_owned(),
            format!("board text Mark {{ text: \"か\", selected: {selected:?}, replace: None }}"),
            "board text Unmark".to_owned(),
            "board text Command(SelectAll)".to_owned(),
            "board key Named(Home) \"\" SelectAll".to_owned(),
        ]
    );
    assert_eq!(
        mode(),
        Some(ImeMode::Text),
        "the inputs read, the mode kept"
    );
    core.core
        .lease()
        .set_flags(root, POINTER_KEYS | NodeFlags::FOCUSABLE)
        .unwrap();
    core.event(&moved(2.0, 2.0, core.now));
    core.build();
    assert_eq!(
        mode(),
        Some(ImeMode::Disabled),
        "the flag cleared on the focus"
    );
    // A key the host routed as text before it heard the mode change
    // reaches the focus as that key, pressed and released.
    log.lock().unwrap().clear();
    let mut typed = text_input(
        TextInputEvent::Insert {
            text: "A".into(),
            replace: None,
        },
        core.now,
    );
    if let WindowEvent::Input(InputEvent::Text { typed: by_key, .. }) = &mut typed {
        *by_key = Some(Modifiers::default());
    }
    core.event(&typed);
    core.build();
    let keys: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("key"))
        .cloned()
        .collect();
    assert_eq!(
        keys,
        [
            "board key Character('A') \"A\"",
            "board key Character('A') \"\""
        ]
    );
    core.core.lease().set_flags(root, text_flags).unwrap();
    core.next_wake();
    assert_eq!(
        mode(),
        Some(ImeMode::Text),
        "a flag set with no input, at the loop's next wake (its hover re-test)"
    );
}

/// A frame of inserted text to the focused board allocates nothing: the
/// host's text rides inline, or shared when it is long, into the core's
/// arena, as a key's does, and the board's answer, predicted, moved to
/// window coordinates and stored in the text client's slot, is copied.
/// The test keeps its texts, so it does not see the free of a long text
/// whose last reference the frame drops (a text past 23 bytes, made on the
/// main thread).
#[test]
fn a_text_input_frame_allocates_nothing() {
    let (slot, tx) = ime_slot(ImeSnapshot::NONE);
    let board = Board {
        answers: true,
        ..Board::new()
    };
    let mut harness = Harness::with_attached(Env::PANEL, Config::default(), board, |core| {
        core.with_ime_slot(tx)
    });
    harness.edit(|lease| {
        setup(lease, None);
        let root = lease.root();
        let flags = NodeFlags::FOCUSABLE | NodeFlags::TEXT_INPUT;
        lease.set_flags(root, POINTER_KEYS | flags).unwrap();
        lease.focus(Some(root));
    });
    harness.steps(4);
    let texts = [
        KeyText::new("é"),
        KeyText::new("an inserted text longer than 23 bytes"),
    ];
    assert!(!texts[0].is_heap_allocated() && texts[1].is_heap_allocated());
    let mut x = 0.0;
    harness.assert_no_allocs(64, |harness| {
        x += 1.0;
        let now = harness.now();
        harness.pointer_move(x, 7.0);
        for text in &texts {
            harness.send(text_input(
                TextInputEvent::Insert {
                    text: KeyText::clone(text),
                    replace: None,
                },
                now,
            ));
        }
    });
    let typed = harness.body::<Board>(harness.root()).unwrap().typed;
    let per_tick = texts.iter().map(|text| text.len()).sum::<usize>();
    assert!(
        typed >= 64 * per_tick && typed.is_multiple_of(per_tick),
        "every frame's text reached the board: {typed}"
    );
    let stored = slot.load().text.expect("the board's answer");
    assert_eq!(stored.utf16_len as usize, typed, "the last frame's answer");
}

/// Control: a handler that allocates fails the floor.
#[test]
#[should_panic(expected = "times on the app side")]
fn an_allocating_handler_fails_the_floor() {
    let mut harness = Harness::new(Env::PANEL, Board::new());
    harness.edit(|lease| {
        setup(lease, None);
        let root = lease.root();
        lease.body_mut::<Board>(root).unwrap().allocates = true;
    });
    harness.steps(4);
    let mut x = 0.0;
    harness.assert_no_allocs(16, |harness| {
        x += 1.0;
        harness.pointer_move(x, 7.0);
    });
}

/// MT-24 (§6.4): end-to-end Harness seam (`key`, `modifiers`, `blur`,
/// `command_repeat`, `command_at`, `menu_took`), `Event::Modifiers` with `H`
/// declining builds the parent commit's frame count (0 extra frames), and
/// `KeyCode` translation + `fresh_modifiers` / `last_key_up` flow through
/// `CoreWindow` cleanly.
#[test]
#[allow(clippy::too_many_lines)]
fn harness_mt24_seam_key_code_modifiers_zero_frame_decline_and_freshness() {
    #[derive(Debug, Clone)]
    struct Hit {
        pass: Pass,
        code: Option<KeyCode>,
        fresh: CoreModifiers,
        last_up: bool,
        focus_takes_text: bool,
        modal: bool,
        kind: &'static str,
    }
    struct HotkeyProbe {
        hits: Arc<Mutex<Vec<Hit>>>,
    }
    impl Body for HotkeyProbe {
        fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
            let kind = match event {
                Event::Key {
                    pressed: true,
                    repeat: false,
                    ..
                } => "key_down",
                Event::Key {
                    pressed: true,
                    repeat: true,
                    ..
                } => "key_repeat",
                Event::Key { pressed: false, .. } => "key_up",
                Event::Modifiers { .. } => "mods",
                Event::Command { repeat: true, .. } => "cmd_repeat",
                Event::Command { repeat: false, .. } => "cmd",
                Event::Cancel => "cancel",
                _ => "other",
            };
            self.hits.lock().unwrap().push(Hit {
                pass: cx.pass(),
                code: cx.key_code(),
                fresh: cx.fresh_modifiers(),
                last_up: cx.last_key_up().is_some(),
                focus_takes_text: cx.focus_takes_text(),
                modal: cx.modal(),
                kind,
            });
            match *event {
                Event::Modifiers { .. } => Handled::No,
                Event::Command {
                    command: kui_types::Command::App(kui_types::CommandId(1)),
                    ..
                } if cx.pass() == Pass::LastStop => Handled::Yes,
                Event::Key { .. } if cx.pass() == Pass::Preempt => {
                    if cx.key_code() == Some(KeyCode::F13) {
                        Handled::Yes
                    } else {
                        Handled::No
                    }
                }
                Event::Key { .. } if cx.pass() == Pass::LastStop => {
                    if cx.key_code() == Some(KeyCode::KEY_B) {
                        Handled::Yes
                    } else {
                        Handled::No
                    }
                }
                _ => Handled::No,
            }
        }
    }

    struct DummyField;
    impl Body for DummyField {
        fn event(&mut self, _cx: &mut EventCx<'_>, _event: &Event<'_>) -> Handled {
            Handled::Yes
        }
    }

    let hits = Arc::new(Mutex::new(Vec::<Hit>::new()));
    let mut harness = Harness::new(Env::PANEL, Board::new());
    let text_field = harness.edit(|lease| {
        setup(lease, None);
        let root = lease.root();
        lease.set_flags(root, NodeFlags::POINTER).unwrap();
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec {
                    flags: NodeFlags::HOTKEYS,
                    hotkeys_preempt: true,
                    ..MountSpec::new(NodeKind::new(2))
                },
                HotkeyProbe {
                    hits: Arc::clone(&hits),
                },
            )
            .unwrap();
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec {
                    flags: NodeFlags::FOCUSABLE
                        | NodeFlags::CLICK_FOCUS
                        | NodeFlags::TEXT_ENTRY
                        | NodeFlags::POINTER,
                    ..MountSpec::new(NodeKind::new(3))
                },
                DummyField,
            )
            .unwrap()
    });
    harness.steps(4);
    hits.lock().unwrap().clear();

    // 1. Shift tap via Harness::modifiers: reaches H as Event::Modifiers (Direct)
    //    and with H declining builds 0 frames!
    harness.modifiers(CoreModifiers::SHIFT, Duration::from_millis(5));
    let s1 = harness.step();
    harness.modifiers(CoreModifiers::NONE, Duration::from_millis(1));
    let s2 = harness.step();
    assert_eq!(s1.frames, 0, "declining Event::Modifiers builds 0 frames");
    assert_eq!(
        s2.frames, 0,
        "declining Event::Modifiers release builds 0 frames"
    );
    {
        let log = hits.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!((log[0].pass, log[0].kind), (Pass::Direct, "mods"));
        assert_eq!((log[1].pass, log[1].kind), (Pass::Direct, "mods"));
    }
    hits.lock().unwrap().clear();

    // 2. Focus TEXT_ENTRY node; preempt F13 beats it and sees focus_takes_text() == true!
    harness.edit(|lease| lease.focus(Some(text_field)));
    harness.steps(4);
    hits.lock().unwrap().clear();
    harness.key(
        KeyCode::F13,
        CoreModifiers::NONE,
        KeyEdge::PRESS,
        Duration::from_millis(2),
    );
    harness.key(
        KeyCode::F13,
        CoreModifiers::NONE,
        KeyEdge::RELEASE,
        Duration::from_millis(1),
    );
    harness.step();
    {
        let log = hits.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(
            (
                log[0].pass,
                log[0].code,
                log[0].focus_takes_text,
                log[0].kind
            ),
            (Pass::Preempt, Some(KeyCode::F13), true, "key_down")
        );
        assert_eq!(
            (log[1].pass, log[1].code, log[1].kind),
            (Pass::Direct, Some(KeyCode::F13), "key_up")
        );
    }

    // 3. Shift down -> MenuTook -> B press sees Shift stale; blur sends Cancel for held B.
    harness.edit(|lease| lease.focus(None));
    harness.steps(4);
    hits.lock().unwrap().clear();
    harness.modifiers(CoreModifiers::SHIFT, Duration::from_millis(10));
    harness.menu_took(Duration::from_millis(5));
    harness.key(
        KeyCode::KEY_B,
        CoreModifiers::SHIFT,
        KeyEdge::PRESS,
        Duration::from_millis(1),
    );
    harness.step();
    {
        let log = hits.lock().unwrap();
        let last_stop = log
            .iter()
            .find(|h| h.pass == Pass::LastStop && h.code == Some(KeyCode::KEY_B))
            .expect("B reached H at LastStop");
        assert_eq!(
            last_stop.fresh,
            CoreModifiers::NONE,
            "MenuTook staled Shift"
        );
        assert!(last_stop.last_up, "earlier F13 release set last_key_up");
        assert!(!last_stop.modal);
    }
    hits.lock().unwrap().clear();
    harness.blur();
    harness.step();
    {
        let log = hits.lock().unwrap();
        assert!(
            log.iter()
                .any(|h| h.pass == Pass::Direct && h.kind == "cancel"),
            "blur cancelled held B on H: {log:?}"
        );
    }

    // 4. Command::App(1) with repeat=true answers Yes with no beep.
    let _ = harness.take_host_calls();
    hits.lock().unwrap().clear();
    harness.command_repeat(kui_types::Command::App(kui_types::CommandId(1)), true);
    harness.command_at(
        kui_types::Command::App(kui_types::CommandId(1)),
        false,
        Duration::from_millis(1),
    );
    harness.step();
    assert!(
        !harness.take_host_calls().beep,
        "handled App command + repeat must not beep"
    );
    {
        let log = hits.lock().unwrap();
        assert!(
            log.iter()
                .any(|h| h.pass == Pass::LastStop && h.kind == "cmd_repeat")
        );
        assert!(
            log.iter()
                .any(|h| h.pass == Pass::LastStop && h.kind == "cmd")
        );
    }
}
