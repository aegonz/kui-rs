//! The shipped looks, pinned: a hash of the Debug output of every
//! `(part, finish)` recipe and every part's layout of Soft Rubber, CNC
//! Trough and the probe feel, in `Part::ALL` order and then the dashboard
//! catalog's, with their scroll metrics, schemes and palettes (FNV-1a, 64
//! bits). A changed value anywhere is a reviewed edit of [`PIN`], as a
//! changed part fact is of `kui-widgets`' facts list.

use std::fmt::Write as _;

use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON as RUBBER_PERSIMMON, RUBBER};
use kui_theme_trough::{
    CERAMIC_FIELD, CLOUD, CYAN, GLACIER, MACHINED_DARK, PERSIMMON, PLUM, TROUGH,
};
use kui_widgets::{Feel, Finish, Part, dashboard, probe};

/// The hash of [`dump`]'s text.
const PIN: u64 = 0x806C_CC29_0274_08A6;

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

/// Every pinned value's Debug output, one per line.
fn dump() -> String {
    let parts: Vec<Part> = Part::ALL
        .iter()
        .copied()
        .chain(dashboard::CATALOG.parts().iter().map(Part::of))
        .collect();
    let feels: [(&str, &Feel); 3] = [
        ("RUBBER", &RUBBER),
        ("TROUGH", &TROUGH),
        ("PROBE", &probe::FEEL),
    ];
    let mut out = String::new();
    for (name, feel) in feels {
        for &part in &parts {
            for finish in Finish::ALL {
                writeln!(
                    out,
                    "{name} {part:?} {finish:?} {:?}",
                    feel.recipe(part, finish)
                )
                .expect("a String takes every write");
            }
            writeln!(out, "{name} {part:?} layout {:?}", feel.layout(part))
                .expect("a String takes every write");
        }
        writeln!(out, "{name} scroll {:?}", feel.scroll_metrics())
            .expect("a String takes every write");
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
    assert_eq!(dump.lines().count(), 3 * (26 * 6 + 1) + 4 + 7);
    let hash = fnv1a(dump.as_bytes());
    assert!(
        hash == PIN,
        "a shipped look changed (hash 0x{hash:016X}): review the change, then re-pin"
    );
}
