//! The shipped looks, pinned: a hash of the Debug output of every
//! `(part, finish)` recipe and effect set and every part's layout of Soft
//! Rubber, CNC Trough and the probe feel, in `Part::ALL` order and then the
//! panels catalog's, with their scroll and pop-up metrics, pop-up
//! shadow reach and stillness, schemes and palettes (FNV-1a, 64 bits). A
//! changed value anywhere is a reviewed edit of [`PIN`], as a changed part
//! fact is of `kui-widgets`' facts list; a failing run writes the text it
//! hashed beside the test's other output.

use std::fmt::Write as _;

use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON as RUBBER_PERSIMMON, RUBBER};
use kui_theme_trough::{
    CERAMIC_FIELD, CLOUD, CYAN, GLACIER, MACHINED_DARK, PERSIMMON, PLUM, TROUGH,
};
use kui_widgets::{Feel, Finish, Part, panels, probe};

/// The hash of [`dump`]'s text.
const PIN: u64 = 0x6BB5_33B9_573D_EBCD;

/// FNV-1a, 64 bits.
const fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    hash
}

/// Every pinned part: catalog 0's, then the panels catalog's.
fn parts() -> Vec<Part> {
    Part::ALL
        .iter()
        .copied()
        .chain(panels::CATALOG.iter())
        .collect()
}

/// Every pinned value's Debug output, one per line.
fn dump() -> String {
    let feels: [(&str, &Feel); 3] = [
        ("RUBBER", &RUBBER),
        ("TROUGH", &TROUGH),
        ("PROBE", &probe::FEEL),
    ];
    let mut out = String::new();
    for (name, feel) in feels {
        for part in parts() {
            for finish in Finish::ALL {
                let recipe = feel.recipe(part, finish);
                let fx = feel.effect_set(part, finish);
                writeln!(out, "{name} {part:?} {finish:?} {recipe:?}")
                    .expect("a String takes every write");
                writeln!(out, "{name} {part:?} {finish:?} fx {fx:?}")
                    .expect("a String takes every write");
            }
            writeln!(out, "{name} {part:?} layout {:?}", feel.layout(part))
                .expect("a String takes every write");
        }
        let (scroll, still) = (feel.scroll_metrics(), feel.is_still());
        writeln!(out, "{name} scroll {scroll:?} still {still}")
            .expect("a String takes every write");
        writeln!(out, "{name} bar {:?}", feel.bar_looks()).expect("a String takes every write");
        let (popup, reach) = (feel.popup_metrics(), feel.popup_shadow_reach());
        writeln!(out, "{name} popup {popup:?} reach {reach}").expect("a String takes every write");
    }
    for scheme in [DARK_TITANIUM, CERAMIC_FIELD, MACHINED_DARK, probe::SCHEME] {
        writeln!(out, "{scheme:?}").expect("a String takes every write");
    }
    for palette in [
        RUBBER_PERSIMMON,
        PERSIMMON,
        GLACIER,
        PLUM,
        CLOUD,
        CYAN,
        probe::PALETTE,
    ] {
        writeln!(out, "{palette:?}").expect("a String takes every write");
    }
    out
}

#[test]
fn shipped_looks_are_pinned() {
    let dump = dump();
    let per_part = 2 * Finish::ALL.len() + 1;
    assert_eq!(
        dump.lines().count(),
        3 * (parts().len() * per_part + 3) + 4 + 7,
        "every part, finish, scheme and palette is in the text"
    );
    let hash = fnv1a(dump.as_bytes());
    if hash != PIN {
        let at = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("shipped-looks.txt");
        std::fs::write(&at, &dump).expect("the test's output directory takes the text");
        panic!(
            "a shipped look changed (hash 0x{hash:016X}; its text is at {}): review the change, \
             then re-pin",
            at.display()
        );
    }
}
