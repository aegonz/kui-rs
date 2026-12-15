//! C9-1: every cell of both tables of design 1.7, section 7.1.

use std::fmt;

use kui_core::remote::{Failure, Reach, Remote, ReqId};

use super::status::{Line, Said};
use super::{Block, ENGLISH, failure_words};

type Shown = Remote<u32, &'static str>;

/// Every reach, in the tables' column order.
const REACHES: [Reach; 5] = [
    Reach::Live,
    Reach::Connecting,
    Reach::Stale,
    Reach::Offline,
    Reach::Stopped,
];

const FAILURE: Failure<&str> = Failure::TimedOut;

/// The four request states the tables' rows name, with the value `last`
/// kept through them.
fn rows(last: Option<u32>) -> [(&'static str, Shown); 4] {
    let settled = match last {
        Some(value) => Remote::Ready {
            req: ReqId::new(1),
            value,
        },
        None => Remote::Idle,
    };
    [
        ("settled", settled),
        (
            "pending, first try",
            Remote::Pending {
                req: ReqId::new(2),
                last,
                error: None,
            },
        ),
        (
            "pending, retrying a failure",
            Remote::Pending {
                req: ReqId::new(3),
                last,
                error: Some(FAILURE),
            },
        ),
        (
            "failed",
            Remote::Failed {
                req: ReqId::new(2),
                error: FAILURE,
                last,
            },
        ),
    ]
}

/// With no value: in the content's place, by request state and reach.
#[test]
fn with_no_value_each_state_and_reach_has_its_block() {
    use Block::{Failed, Idle, Loading, Offline, Stopped};
    let table = [
        [Idle, Idle, Idle, Idle, Idle],
        [Loading, Loading, Loading, Offline, Stopped],
        [Failed, Failed, Failed, Offline, Stopped],
        [Failed, Failed, Failed, Offline, Stopped],
    ];
    for ((name, remote), blocks) in rows(None).into_iter().zip(table) {
        for (reach, block) in REACHES.into_iter().zip(blocks) {
            assert_eq!(Block::of(&remote, reach), block, "{name}, {reach:?}");
        }
    }
}

/// With a value: the status line, by request state and reach (already
/// held for a second).
#[test]
fn with_a_value_each_state_and_reach_has_its_line() {
    let failed = Line::Failed(&FAILURE);
    let calm = [
        Line::Updated,
        Line::Reconnecting,
        Line::Reconnecting,
        Line::Offline,
        Line::Stopped,
    ];
    let failing = [failed, failed, failed, Line::Offline, Line::Stopped];
    let table = [calm, calm, failing, failing];
    for ((name, remote), lines) in rows(Some(7)).into_iter().zip(table) {
        for (reach, line) in REACHES.into_iter().zip(lines) {
            assert_eq!(Line::of(&remote, reach), line, "{name}, {reach:?}");
        }
    }
}

/// Each line's words, with the time the value was loaded and without it.
#[test]
fn each_line_says_its_words() {
    let said = |line, updated| {
        Said {
            line,
            updated,
            words: &ENGLISH,
            describe: failure_words::<&str>,
        }
        .to_string()
    };
    let lines = [
        (
            Line::Stopped,
            "The service has stopped. Loaded at 12:04.",
            "The service has stopped.",
        ),
        (Line::Offline, "Offline. Loaded at 12:04.", "Offline."),
        (
            Line::Failed(&FAILURE),
            "Could not refresh: the request timed out.",
            "Could not refresh: the request timed out.",
        ),
        (
            Line::Reconnecting,
            "Reconnecting. Loaded at 12:04.",
            "Reconnecting.",
        ),
        (Line::Updated, "Updated 12:04", ""),
    ];
    for (line, timed, untimed) in lines {
        assert_eq!(said(line, "12:04"), timed);
        assert_eq!(said(line, ""), untimed);
    }
    let app = Failure::App("the disk is full");
    assert_eq!(
        said(Line::Failed(&app), ""),
        "Could not refresh: the disk is full."
    );
    // A reason that ends in a full stop is not given a second one; one
    // inside it stays.
    let stopped = Failure::App("the disk is full. Free some space.");
    assert_eq!(
        said(Line::Failed(&stopped), ""),
        "Could not refresh: the disk is full. Free some space."
    );
    // A reason that is only a full stop keeps one.
    let only = Failure::App(".");
    assert_eq!(said(Line::Failed(&only), ""), "Could not refresh: .");
    // A reason written in pieces: its stop is held across them, and an
    // empty piece after it still holds it.
    fn in_pieces(_: &Failure<&str>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("full")?;
        f.write_str(".")?;
        f.write_str("")
    }
    let pieces = Said {
        line: Line::Failed(&app),
        updated: "",
        words: &ENGLISH,
        describe: in_pieces,
    };
    assert_eq!(pieces.to_string(), "Could not refresh: full.");
}

/// A line longer than its reserve is cut at a character, with an ellipsis,
/// within the reserve; a shorter one is kept whole.
#[test]
fn a_long_line_is_cut_within_its_reserve() {
    use super::status::{Capped, GLYPHS};
    let short = "Updated 12:04";
    assert_eq!(Capped(short, GLYPHS).to_string(), short);
    for long in ["x".repeat(300), "\u{e9}".repeat(100), "\u{20ac}".repeat(40)] {
        let cut = Capped(&long, GLYPHS).to_string();
        assert!(cut.len() <= 96, "{} bytes", cut.len());
        assert!(cut.ends_with('\u{2026}'), "{cut}");
        assert!(long.starts_with(cut.trim_end_matches('\u{2026}')), "{cut}");
    }
    // A `Display` that drops the cut's error and writes on gets nothing
    // more through.
    struct Stubborn;
    impl fmt::Display for Stubborn {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let _ = f.write_str(&"x".repeat(200));
            f.write_str("tail")
        }
    }
    let cut = Capped(Stubborn, GLYPHS).to_string();
    assert!(cut.len() <= GLYPHS as usize, "{} bytes", cut.len());
    assert!(cut.ends_with('\u{2026}'), "{cut}");
    // One that drops the error and ends well still ends with the ellipsis.
    struct Quiet;
    impl fmt::Display for Quiet {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let _ = f.write_str(&"x".repeat(200));
            Ok(())
        }
    }
    let cut = Capped(Quiet, GLYPHS).to_string();
    assert!(cut.len() <= GLYPHS as usize, "{} bytes", cut.len());
    assert!(cut.ends_with('\u{2026}'), "{cut}");
}
