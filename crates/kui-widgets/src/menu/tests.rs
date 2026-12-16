//! The menu's plain parts: the row layout, the steps of the keys, the masks
//! and the list's compare, cap and width cache.

use kui_text::StyleId;

use super::layout::{Layout, Step};
use super::{
    END_PADDING, HEADING_HEIGHT, ITEM_HEIGHT, MAX_ROWS, MenuItem, MenuItems, RowKind, RowMask,
    SEPARATOR_HEIGHT,
};

/// A small deterministic generator (xorshift), so the random lists are the
/// same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> usize {
        usize::try_from(self.next() % n).unwrap_or(0)
    }
}

fn kinds(rng: &mut Rng, len: usize) -> Box<[RowKind]> {
    (0..len)
        .map(|_| match rng.below(6) {
            0 => RowKind::Separator,
            1 => RowKind::Heading,
            _ => RowKind::Item,
        })
        .collect()
}

#[test]
fn rows_are_where_their_heights_put_them() {
    let layout = Layout::new(
        [
            RowKind::Heading,
            RowKind::Item,
            RowKind::Separator,
            RowKind::Item,
        ]
        .into(),
    );
    assert_eq!(
        layout.span(0),
        Some([END_PADDING, END_PADDING + HEADING_HEIGHT])
    );
    let item = END_PADDING + HEADING_HEIGHT;
    assert_eq!(layout.span(1), Some([item, item + ITEM_HEIGHT]));
    let line = item + ITEM_HEIGHT;
    assert_eq!(layout.span(2), Some([line, line + SEPARATOR_HEIGHT]));
    assert_eq!(layout.span(4), None);
    let end = line + SEPARATOR_HEIGHT + ITEM_HEIGHT;
    assert_eq!(layout.height(), end + END_PADDING);
    // The end paddings hold no row.
    assert_eq!(layout.row_at(END_PADDING - 0.01), None);
    assert_eq!(layout.row_at(end), None);
    assert_eq!(layout.row_at(end - 0.01), Some(3));
}

/// E2a-3: the row at a position and the position of a row agree, for
/// random lists with separators and headings.
#[test]
fn row_at_a_position_and_the_position_of_a_row_agree() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..200 {
        let len = rng.below(MAX_ROWS as u64 + 1);
        let layout = Layout::new(kinds(&mut rng, len));
        let mut top = END_PADDING;
        for row in 0..len {
            let [at, bottom] = layout.span(row).expect("a row in the list");
            assert_eq!(at, top, "row {row} of {len}");
            let kind = layout.kind(row).expect("a row in the list");
            assert_eq!(bottom - at, super::row_height(kind));
            assert_eq!(layout.row_at(at), Some(row));
            assert_eq!(layout.row_at(0.5 * (at + bottom)), Some(row));
            assert_eq!(layout.row_at(bottom - 0.001), Some(row));
            top = bottom;
        }
        assert_eq!(layout.height(), top + END_PADDING);
        assert_eq!(layout.row_at(top), None);
        assert_eq!(layout.row_at(-1.0), None);
        assert_eq!(layout.row_at(f32::NAN), None);
    }
}

/// E2a-4: the arrows pass headings, separators and rows that cannot be
/// picked, and stop at the ends; with no row, Down goes to the first and
/// Up to the last.
#[test]
fn arrows_pass_what_cannot_be_picked_and_stop_at_the_ends() {
    use RowKind::{Heading, Item, Separator};
    let layout = Layout::new([Heading, Item, Separator, Item, Item, Heading, Item].into());
    let enabled = RowMask::ALL.with(3, false);
    let step = |from, step| layout.step(from, step, enabled, 100.0);
    assert_eq!(step(None, Step::Next), Some(1));
    assert_eq!(step(None, Step::Back), Some(6));
    assert_eq!(
        step(Some(1), Step::Next),
        Some(4),
        "the separator and row 3 passed"
    );
    assert_eq!(step(Some(4), Step::Next), Some(6), "the heading passed");
    assert_eq!(step(Some(6), Step::Next), None, "no wrap");
    assert_eq!(step(Some(1), Step::Back), None, "no wrap");
    assert_eq!(step(Some(4), Step::Back), Some(1));
    assert_eq!(step(Some(4), Step::First), Some(1));
    assert_eq!(step(Some(1), Step::Last), Some(6));
    assert_eq!(step(Some(6), Step::Last), None);
    // A page is about one visible height.
    let long = Layout::new(vec![Item; 40].into_boxed_slice());
    let page = 5.0 * ITEM_HEIGHT;
    assert_eq!(
        long.step(Some(0), Step::PageDown, RowMask::ALL, page),
        Some(5)
    );
    assert_eq!(
        long.step(Some(10), Step::PageUp, RowMask::ALL, page),
        Some(5)
    );
    assert_eq!(
        long.step(Some(38), Step::PageDown, RowMask::ALL, page),
        Some(39)
    );
    assert_eq!(
        long.step(Some(39), Step::PageDown, RowMask::ALL, page),
        None
    );
    // Nothing that can be picked: the keys stay.
    assert_eq!(long.step(None, Step::Next, RowMask::NONE, page), None);
}

#[test]
fn masks_follow_values_and_leave_separators_off() {
    let items = MenuItems::new([
        MenuItem::new("A", 1_u8),
        MenuItem::separator(),
        MenuItem::heading("Group"),
        MenuItem::new("B", 2),
    ]);
    let odd = items.mask(|value| value % 2 == 1);
    assert!(odd.get(0) && !odd.get(1) && !odd.get(2) && !odd.get(3));
    let all = items.mask(|_| true);
    assert!(all.get(0) && !all.get(1) && !all.get(2) && all.get(3));
    assert!(!RowMask::ALL.get(MAX_ROWS));
    assert_eq!(items.value(3), Some(&2));
    assert_eq!(items.value(1), None);
    assert_eq!(items.position(&2), Some(3));
}

/// E2a-9's compare: a list made again with equal rows is equal; one row's
/// label, kind, tone or value makes it another.
#[test]
fn lists_compare_by_pointer_then_content() {
    let make = |second: &str, value: u8| {
        MenuItems::new([MenuItem::new("A", 1_u8), MenuItem::new(second, value)])
    };
    let a = make("B", 2);
    assert_eq!(a, a.clone());
    assert_eq!(a, make("B", 2));
    assert_ne!(a, make("C", 2));
    assert_ne!(a, make("B", 3));
    let toned = MenuItems::new([
        MenuItem::new("A", 1_u8),
        MenuItem::new("B", 2).tone(crate::Tone::Negative),
    ]);
    assert_ne!(a, toned);
}

/// The widest label is measured once per window's styles, style and scale,
/// and kept.
#[test]
fn the_widest_label_is_measured_once_per_style_and_scale() {
    let items = MenuItems::new([
        MenuItem::new("Short", 0_u8),
        MenuItem::separator(),
        MenuItem::new("A longer label", 1),
    ]);
    let measured = std::cell::Cell::new(0);
    let mut measure = |label: &str| {
        measured.set(measured.get() + 1);
        #[allow(clippy::cast_precision_loss, reason = "short labels")]
        let width = label.len() as f32;
        width
    };
    let style = StyleId::at(3);
    assert_eq!(items.rows.widest(1, style, 2.0, &mut measure).label, 14.0);
    assert_eq!(measured.get(), 2, "the separator is not measured");
    assert_eq!(
        items.clone().rows.widest(1, style, 2.0, &mut measure).label,
        14.0
    );
    assert_eq!(
        measured.get(),
        2,
        "kept for the window, style and scale, shared by clones"
    );
    let _ = items.rows.widest(1, style, 1.0, &mut measure);
    let _ = items.rows.widest(1, StyleId::at(4), 2.0, &mut measure);
    let _ = items.rows.widest(2, style, 2.0, &mut measure);
    assert_eq!(
        measured.get(),
        8,
        "another scale, style or window's styles measures again"
    );
    // A ninth key replaces the oldest; every answer stays right.
    for index in 5..12 {
        assert_eq!(
            items
                .rows
                .widest(1, StyleId::at(index), 2.0, &mut measure)
                .label,
            14.0
        );
    }
    let measured_before = measured.get();
    let _ = items.rows.widest(1, StyleId::at(11), 2.0, &mut measure);
    let _ = items.rows.widest(1, StyleId::at(10), 2.0, &mut measure);
    assert_eq!(measured.get(), measured_before, "the newest are kept");
    let _ = items.rows.widest(1, style, 2.0, &mut measure);
    assert_eq!(measured.get(), measured_before + 2, "the oldest went");
}

/// The shortcuts' texts are measured with the labels, as this platform
/// writes them, and kept with them; a list with none has no column.
#[test]
fn the_widest_shortcut_is_kept_beside_the_widest_label() {
    use kui_types::{Modifiers, Shortcut, ShortcutKey};

    use crate::menu::{KeyRules, shortcut_text};

    let copy = Shortcut::new(ShortcutKey::Char('c'), Modifiers::PRIMARY);
    let wide = Shortcut::new(
        ShortcutKey::Char('v'),
        Modifiers::PRIMARY | Modifiers::ALT | Modifiers::SHIFT,
    );
    let items = MenuItems::new([
        MenuItem::new("Copy", 0_u8).shortcut(copy),
        MenuItem::new("Paste and match", 1).shortcut(wide),
        MenuItem::new("Plain", 2),
    ]);
    let mut texts = Vec::new();
    #[allow(clippy::cast_precision_loss, reason = "short texts")]
    let widest = items.rows.widest(1, StyleId::at(0), 1.0, |text| {
        texts.push(text.to_owned());
        text.chars().count() as f32
    });
    let wide_text = shortcut_text(wide, KeyRules::HERE);
    #[allow(clippy::cast_precision_loss, reason = "short texts")]
    let wide_width = wide_text.as_str().chars().count() as f32;
    assert_eq!(widest.label, 15.0);
    assert_eq!(widest.shortcut, wide_width);
    assert_eq!(texts.len(), 5, "three labels and two shortcuts: {texts:?}");
    assert!(texts.iter().any(|text| text == wide_text.as_str()));
    let plain = MenuItems::new([MenuItem::new("Plain", 0_u8)]);
    assert_eq!(
        plain.rows.widest(1, StyleId::at(0), 1.0, |_| 3.0).shortcut,
        0.0
    );
}

/// Two threads (two windows' UI threads) measure one list at once, each in
/// its own window's styles: each gets its own width, and both are kept.
#[test]
#[allow(clippy::cast_precision_loss, reason = "short labels")]
fn two_threads_keep_their_own_widths() {
    let items = MenuItems::new([
        MenuItem::new("Short", 0_u8),
        MenuItem::new("A longer label", 1),
    ]);
    let style = StyleId::at(0);
    std::thread::scope(|scope| {
        for (styles, unit) in [(1_u64, 1.0_f32), (2, 2.0)] {
            let rows = &items.rows;
            scope.spawn(move || {
                for _ in 0..100 {
                    let width = rows
                        .widest(styles, style, 1.0, |label| label.len() as f32 * unit)
                        .label;
                    assert_eq!(width, 14.0 * unit, "styles {styles}");
                }
            });
        }
    });
    let mut measured = 0;
    for styles in [1, 2] {
        let _ = items.rows.widest(styles, style, 1.0, |_| {
            measured += 1;
            0.0
        });
    }
    assert_eq!(measured, 0, "both kept");
}

/// The cap: past it the rest is left out and counted (what a release
/// build does; the cut is tested in every build).
#[test]
fn a_list_past_the_cap_is_cut_and_counted() {
    let items = MenuItems::cut_at_cap((0..MAX_ROWS + 3).map(|i| MenuItem::new("Row", i)));
    assert_eq!(items.len(), MAX_ROWS);
    assert_eq!(items.cut(), 3);
    assert_eq!(items.value(MAX_ROWS - 1), Some(&(MAX_ROWS - 1)));
    let full = MenuItems::cut_at_cap((0..MAX_ROWS).map(|i| MenuItem::new("Row", i)));
    assert_eq!((full.len(), full.cut()), (MAX_ROWS, 0));
}

/// A debug build stops at a list past the cap.
#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "a menu of more than 256 items")
)]
fn a_debug_build_stops_past_the_cap() {
    let items = MenuItems::new((0..=MAX_ROWS).map(|i| MenuItem::new("Row", i)));
    assert_eq!(items.cut(), 1);
}

/// Every word of a mask: a row's bit is its own at 63, 64, 127, 128 and
/// 255, through `with`, `get` and a list's `mask`.
#[test]
fn a_masks_bits_past_the_first_word_are_their_rows() {
    for row in [0, 63, 64, 127, 128, 200, 255] {
        let one = RowMask::NONE.with(row, true);
        for other in [0, 1, 63, 64, 65, 127, 128, 191, 192, 255] {
            assert_eq!(one.get(other), other == row, "{row} set, {other} read");
        }
        let off = RowMask::ALL.with(row, false);
        assert!(!off.get(row) && off.get(if row == 0 { 1 } else { row - 1 }));
    }
    let list = MenuItems::new((0..MAX_ROWS).map(|i| MenuItem::new("Row", i)));
    let mask = list.mask(|value| *value % 64 == 63);
    for row in 0..MAX_ROWS {
        assert_eq!(mask.get(row), row % 64 == 63, "row {row}");
    }
}
