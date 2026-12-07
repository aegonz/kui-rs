use std::time::Instant;

use super::*;

fn stamp() -> Stamp {
    Stamp::at(Instant::now())
}

fn mv(x: f32) -> Input {
    Input::Move {
        at: Point::new(x, 0.0),
        stamp: stamp(),
    }
}

fn wheel(dy: f32, phase: WheelPhase) -> Input {
    Input::Wheel {
        delta: Point::new(0.0, dy),
        phase,
        stamp: stamp(),
    }
}

fn down() -> Input {
    Input::Down {
        button: Button::Primary,
        at: Point::ZERO,
        modifiers: Modifiers::NONE,
        stamp: stamp(),
    }
}

/// What a drain hands out, in order: moves as `M(x)`, wheels as `W(dy)`,
/// downs as `D`, anything else as `O`.
fn drained(pending: &mut Pending) -> Vec<String> {
    let mut out = Vec::new();
    pending.drain(|input, _| {
        out.push(match *input {
            Input::Move { at, .. } => format!("M{}", at.x),
            Input::Wheel { delta, .. } => format!("W{}", delta.y),
            Input::Down { .. } => "D".to_owned(),
            _ => "O".to_owned(),
        });
    });
    out
}

/// Each rule, run on `pending` (fresh): whether it holds.
fn newest_move(pending: &mut Pending) -> bool {
    for x in 1..=8 {
        pending.push(mv(x as f32));
    }
    drained(pending) == ["M8"]
}

fn wheel_sums(pending: &mut Pending) -> bool {
    for dy in [1.0, 2.0, 3.0] {
        pending.push(wheel(dy, WheelPhase::Changed));
    }
    drained(pending) == ["W6"]
}

fn barrier_closes(pending: &mut Pending) -> bool {
    pending.push(mv(1.0));
    pending.push(down());
    pending.push(mv(2.0));
    drained(pending) == ["M1", "D", "M2"]
}

fn move_first(pending: &mut Pending) -> bool {
    pending.push(wheel(1.0, WheelPhase::None));
    pending.push(mv(1.0));
    pending.push(wheel(2.0, WheelPhase::None));
    pending.push(mv(2.0));
    drained(pending) == ["M2", "W3"]
}

fn phase_barrier(pending: &mut Pending) -> bool {
    pending.push(wheel(1.0, WheelPhase::Changed));
    pending.push(wheel(1.0, WheelPhase::Changed));
    pending.push(wheel(5.0, WheelPhase::Ended));
    drained(pending) == ["W2", "W5"]
}

/// A coalescing rule's check, run on a fresh queue.
type Rule = fn(&mut Pending) -> bool;

const RULES: [(&str, Rule); 5] = [
    ("newest move", newest_move),
    ("wheel sums", wheel_sums),
    ("barrier closes", barrier_closes),
    ("move first", move_first),
    ("phase barrier", phase_barrier),
];

#[test]
fn every_coalescing_rule_holds() {
    for (name, rule) in RULES {
        assert!(rule(&mut Pending::new()), "{name}");
    }
}

#[test]
fn a_drain_empties_the_queue_and_keeps_key_text() {
    let mut pending = Pending::new();
    assert!(pending.is_empty());
    pending.push(mv(1.0));
    let text = pending.text("é!");
    pending.push(Input::Key {
        key: Key::Character('é'),
        scancode: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::SHIFT,
        text,
        command: None,
        stamp: stamp(),
    });
    pending.push(wheel(1.0, WheelPhase::None));
    assert_eq!(pending.len(), 3);
    let mut texts = Vec::new();
    pending.drain(|_, text| texts.push(text.to_owned()));
    assert_eq!(texts, ["", "é!", ""]);
    assert!(pending.is_empty());
    assert_eq!(pending.len(), 0);
    pending.drain(|_, _| panic!("an empty queue hands out nothing"));
    assert_eq!(pending.growths(), 0);
}

/// Text input keeps its text in the arena, as a key does, and closes the
/// open span: the move before it goes first.
#[test]
fn text_input_keeps_its_text_and_is_a_barrier() {
    let mut pending = Pending::new();
    pending.push(mv(1.0));
    let text = pending.text("é");
    pending.push(Input::Text {
        input: TextInput::Insert {
            text,
            typed: None,
            replace: None,
        },
        entry: TextEntry::fresh(1),
        stamp: stamp(),
    });
    pending.push(mv(2.0));
    let text = pending.text("かな");
    let selected = Utf16Range::new(1, 2);
    pending.push(Input::Text {
        input: TextInput::Mark {
            text,
            selected,
            replace: None,
        },
        entry: TextEntry::fresh(2),
        stamp: stamp(),
    });
    for (seq, input) in [
        (3, TextInput::Unmark),
        (4, TextInput::Command(TextCommand::SelectAll)),
    ] {
        pending.push(Input::Text {
            input,
            entry: TextEntry::continues(seq, 2),
            stamp: stamp(),
        });
    }
    let mut seen = Vec::new();
    let mut active = Vec::new();
    pending.drain(|input, text| {
        let what = match *input {
            Input::Move { at, .. } => format!("move {}", at.x),
            Input::Text { input, .. } => format!("{input:?}").chars().take(4).collect(),
            _ => "other".to_owned(),
        };
        seen.push(format!("{what} {text:?}"));
        active.push(input.is_user_activity());
    });
    assert_eq!(
        seen,
        [
            "move 1 \"\"",
            "Inse \"é\"",
            "move 2 \"\"",
            "Mark \"かな\"",
            "Unma \"\"",
            "Comm \"\""
        ]
    );
    assert_eq!(
        active,
        [true, true, true, true, false, true],
        "the text system's input is the user's, but for an unmark"
    );
}

#[test]
fn growth_past_the_sizes_is_counted() {
    let mut pending = Pending::new();
    for _ in 0..Pending::ENTRIES {
        pending.push(down());
    }
    assert_eq!(pending.growths(), 0, "the entries' size holds");
    pending.push(down());
    assert_eq!(pending.growths(), 1);
    let text = "x".repeat(Pending::TEXT);
    pending.text(&text);
    assert_eq!(pending.growths(), 1, "the arena's size holds");
    pending.text("y");
    assert_eq!(pending.growths(), 2);
}

/// A text that would take the arena past its limit is not kept, and its
/// input arrives with no text, counted, with no panic; the texts kept
/// before it, up to the limit exactly, arrive whole (the 4 GB limit's
/// seam, at 32 bytes).
#[test]
fn a_text_past_the_arenas_limit_arrives_empty() {
    let mut pending = Pending::new();
    let paste = |text| Input::Command {
        command: Command::Paste,
        text,
        seen: 0,
        repeat: false,
        stamp: stamp(),
    };
    let ten = pending.text_within("0123456789", 32);
    pending.push(paste(ten));
    let rest = "r".repeat(22);
    let full = pending.text_within(&rest, 32);
    pending.push(paste(full));
    assert_eq!(pending.dropped(), 0, "32 bytes in all: at the limit");
    let over = pending.text_within("x", 32);
    assert_eq!(over, Text::EMPTY);
    assert_eq!(pending.dropped(), 1);
    assert_eq!(pending.text.len(), 32, "nothing pushed past the limit");
    pending.push(paste(over));
    let mut texts = Vec::new();
    pending.drain(|_, text| texts.push(text.to_owned()));
    assert_eq!(texts, ["0123456789", rest.as_str(), ""]);
    assert_eq!(pending.text("y").len, 1, "the limit's 4 GB in production");
}

#[test]
fn other_buttons_hold_apart_bits() {
    let bits = [0, 1, 2].map(|id| Button::Other(id).bit());
    assert_eq!(bits, [1 << 5, 1 << 6, 1 << 7]);
    assert_eq!(Button::Other(3).bit(), Button::Other(0).bit());
}

#[test]
fn an_event_moves_to_its_receivers_origin() {
    let origin = Point::new(10.0, 20.0);
    let event = Event::Down {
        button: Button::Primary,
        at: Point::new(15.0, 22.0),
        modifiers: Modifiers::NONE,
    };
    assert_eq!(
        event.relative_to(origin),
        Event::Down {
            button: Button::Primary,
            at: Point::new(5.0, 2.0),
            modifiers: Modifiers::NONE,
        }
    );
    assert_eq!(Event::Enter.relative_to(origin), Event::Enter);
    let drag = Event::DragStart {
        button: Button::Primary,
        from: Point::new(11.0, 21.0),
        at: Point::new(16.0, 23.0),
    };
    assert_eq!(
        drag.relative_to(origin),
        Event::DragStart {
            button: Button::Primary,
            from: Point::new(1.0, 1.0),
            at: Point::new(6.0, 3.0),
        }
    );
}

#[cfg(feature = "mutants")]
#[test]
fn each_broken_rule_fails_its_check() {
    let cases = [
        (PendingMutant::NeverCoalesce, "newest move"),
        (PendingMutant::OldestMove, "newest move"),
        (PendingMutant::WheelReplaces, "wheel sums"),
        (PendingMutant::NoBarrier, "barrier closes"),
        (PendingMutant::WheelFirst, "move first"),
        (PendingMutant::PhaseJoins, "phase barrier"),
    ];
    for (mutant, name) in cases {
        let (_, rule) = RULES.iter().find(|(rule, _)| *rule == name).unwrap();
        let mut pending = Pending::new();
        pending.plant(mutant);
        assert!(!rule(&mut pending), "{mutant:?} passed {name}");
    }
}

#[test]
fn modifiers_word_round_trips_all_combinations() {
    use crate::cells::Word;

    for bits in 0_u64..16 {
        let mut m = Modifiers::NONE;
        if (bits & 1) != 0 {
            m |= Modifiers::SHIFT;
        }
        if (bits & 2) != 0 {
            m |= Modifiers::CONTROL;
        }
        if (bits & 4) != 0 {
            m |= Modifiers::ALT;
        }
        if (bits & 8) != 0 {
            m |= Modifiers::SUPER;
        }
        assert_eq!(m.to_word(), bits);
        assert_eq!(Modifiers::from_word(bits), m);
        assert_eq!(Modifiers::from_word(bits | 0xff00), m);
    }
}
