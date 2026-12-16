//! [`MenuItem`] and [`MenuItems`]: a menu's rows, plain data made once and
//! shared (design 1.4 §5.1).

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kui_core::node::RecordReserve;
use kui_records::KindId;
use kui_text::StyleId;
use kui_types::{MenuText, Shortcut};

use super::layout::Layout;
use super::shortcut::{KeyRules, shortcut_text};
use super::{MAX_ROWS, RowMask};
use crate::theme::Tone;

/// What a menu row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowKind {
    /// A row that can be picked: a label and a value.
    Item,
    /// A thin line between groups of rows.
    Separator,
    /// A group's title: drawn muted, never picked.
    Heading,
}

/// One row of a menu: an item with its label and value, a separator or a
/// heading.
///
/// ```
/// use kui_widgets::Tone;
/// use kui_widgets::menu::{MenuItem, RowKind};
///
/// let delete = MenuItem::new("Delete", 3_u8).tone(Tone::Negative);
/// assert_eq!(delete.label(), "Delete");
/// assert_eq!(delete.value(), Some(&3));
/// assert_eq!(MenuItem::<u8>::separator().kind(), RowKind::Separator);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuItem<T> {
    label: MenuText,
    value: Option<T>,
    kind: RowKind,
    tone: Tone,
    shortcut: Option<Shortcut>,
}

impl<T: Copy> MenuItem<T> {
    /// An item showing `label` that picks `value`. A label longer than
    /// [`MenuText::CAPACITY`] bytes is cut, ending in "…".
    #[must_use]
    pub const fn new(label: &str, value: T) -> Self {
        Self {
            label: MenuText::new(label),
            value: Some(value),
            kind: RowKind::Item,
            tone: Tone::Plain,
            shortcut: None,
        }
    }

    /// A group's title, `label`: drawn muted and never picked.
    #[must_use]
    pub const fn heading(label: &str) -> Self {
        Self {
            label: MenuText::new(label),
            value: None,
            kind: RowKind::Heading,
            tone: Tone::Muted,
            shortcut: None,
        }
    }

    /// A thin line between groups of rows.
    #[must_use]
    pub const fn separator() -> Self {
        Self {
            label: MenuText::EMPTY,
            value: None,
            kind: RowKind::Separator,
            tone: Tone::Plain,
            shortcut: None,
        }
    }

    /// This item drawn in `tone`: [`Tone::Negative`] for one that destroys
    /// something.
    #[must_use]
    pub const fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// The key that runs this item's command elsewhere, shown beside the
    /// label: the menu bar or a hotkey owns it, the menu only shows it.
    /// Kept, not drawn yet (the menu button's PR draws it).
    #[must_use]
    pub const fn shortcut(mut self, shortcut: Shortcut) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    /// Its label.
    #[must_use]
    pub const fn label(&self) -> &str {
        self.label.as_str()
    }

    /// The value it picks: none for a separator or a heading.
    #[must_use]
    pub const fn value(&self) -> Option<&T> {
        self.value.as_ref()
    }

    /// What it is.
    #[must_use]
    pub const fn kind(&self) -> RowKind {
        self.kind
    }
}

/// The part of a list that does not depend on its values: the rows'
/// labels, kinds and places, the record reserve of their drawing, and the
/// widest label measured. One per list, so the nodes that draw it are
/// not generic.
pub(crate) struct MenuRows {
    pub(crate) layout: Layout,
    pub(crate) labels: Box<[MenuText]>,
    pub(crate) tones: Box<[Tone]>,
    pub(crate) shortcuts: Box<[Option<Shortcut>]>,
    /// The records [`super::rows`] draws for the whole list.
    pub(crate) reserve: RecordReserve,
    /// Items past [`MAX_ROWS`] left out.
    cut: usize,
    /// The widest label's width, kept per window's styles, text style and
    /// scale ([`Self::widest`]).
    widest: Mutex<KeptWidths>,
}

impl PartialEq for MenuRows {
    fn eq(&self, other: &Self) -> bool {
        self.layout == other.layout
            && self.labels == other.labels
            && self.tones == other.tones
            && self.shortcuts == other.shortcuts
    }
}

impl fmt::Debug for MenuRows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MenuRows")
            .field("rows", &self.layout.len())
            .field("cut", &self.cut)
            .finish_non_exhaustive()
    }
}

impl MenuRows {
    /// The widest of the labels and of the shortcuts' texts (this
    /// platform's, [`KeyRules::HERE`]), as `measure` gives a text's width
    /// in `style` at `scale` in the window whose styles are `styles`
    /// ([`kui_core::phase::MeasureCx::styles_id`]): measured at the first
    /// call for that key, then kept (up to eight keys; a ninth replaces the
    /// oldest). Locked only around the look-up and the keep, never around
    /// the measure: two windows' threads may measure one list, and both
    /// keep one width.
    pub(crate) fn widest(
        &self,
        styles: u64,
        style: StyleId,
        scale: f32,
        measure: impl FnMut(&str) -> f32,
    ) -> Widest {
        let key = WidestKey {
            styles,
            style,
            scale: scale.to_bits(),
        };
        // The lock is let go before the measure, and taken again to keep.
        let kept = self.kept().find(key);
        if let Some(width) = kept {
            return width;
        }
        let width = self.measure_widest(measure);
        self.kept().keep(key, width);
        width
    }

    fn kept(&self) -> MutexGuard<'_, KeptWidths> {
        self.widest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn measure_widest(&self, mut measure: impl FnMut(&str) -> f32) -> Widest {
        let mut widest = Widest::default();
        for (row, label) in self.labels.iter().enumerate() {
            let kind = self.layout.kind(row);
            if kind != Some(RowKind::Separator) && !label.as_str().is_empty() {
                widest.label = widest.label.max(measure(label.as_str()));
            }
            if kind == Some(RowKind::Item)
                && let Some(&Some(shortcut)) = self.shortcuts.get(row)
            {
                let text = shortcut_text(shortcut, KeyRules::HERE);
                widest.shortcut = widest.shortcut.max(measure(text.as_str()));
            }
        }
        widest
    }
}

/// The widest label's width and the widest shortcut's, 0 with none.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Widest {
    pub(crate) label: f32,
    pub(crate) shortcut: f32,
}

/// What a kept width was measured under: a window's styles, a style of
/// them and a scale (its bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WidestKey {
    styles: u64,
    style: StyleId,
    scale: u32,
}

/// The widest label's and shortcut's widths a list keeps, by
/// [`WidestKey`].
#[derive(Debug, Default)]
struct KeptWidths {
    entries: [Option<(WidestKey, Widest)>; 8],
    /// The entry the next new key replaces, when all are taken: the oldest.
    next: usize,
}

impl KeptWidths {
    fn find(&self, key: WidestKey) -> Option<Widest> {
        self.entries
            .iter()
            .flatten()
            .find_map(|&(at, width)| (at == key).then_some(width))
    }

    fn keep(&mut self, key: WidestKey, width: Widest) {
        let at = if let Some(at) = self
            .entries
            .iter()
            .position(|entry| entry.is_none_or(|(at, _)| at == key))
        {
            at
        } else {
            let at = self.next;
            self.next = (at + 1) % self.entries.len();
            at
        };
        self.entries[at] = Some((key, width));
    }
}

/// A menu's rows, at most [`MAX_ROWS`]: plain data made once and shared.
///
/// A clone shares the rows. Two lists compare equal when they share them,
/// or else when their rows are equal, so a list made again inline in a
/// Build with the same rows changes nothing on screen; it costs the
/// allocation and the compare. Lists that come from data belong in a state
/// cell or a memo.
///
/// The widest label is measured once per window, text style and scale and
/// kept in the list, for every menu and button that shows it there.
///
/// Past [`MAX_ROWS`] rows a debug build stops; a release build leaves the
/// rest out and counts them ([`Self::cut`]). Above that many choices a
/// menu wants a search field.
///
/// ```
/// use kui_widgets::menu::{MenuItem, MenuItems, RowMask};
///
/// #[derive(Debug, Clone, Copy, PartialEq)]
/// enum Size { Small, Medium, Custom }
///
/// let sizes = MenuItems::new([
///     MenuItem::new("Small", Size::Small),
///     MenuItem::new("Medium", Size::Medium),
///     MenuItem::separator(),
///     MenuItem::new("Custom…", Size::Custom),
/// ]);
/// assert_eq!(sizes.len(), 4);
/// let custom = sizes.mask(|size| *size == Size::Custom);
/// assert!(custom.get(3) && !custom.get(0));
/// assert_eq!(sizes.clone(), sizes);
/// ```
pub struct MenuItems<T> {
    pub(crate) rows: Arc<MenuRows>,
    values: Arc<[Option<T>]>,
}

impl<T: Copy> MenuItems<T> {
    /// A list of `items`.
    ///
    /// # Panics
    ///
    /// In a debug build, at more than [`MAX_ROWS`] items.
    pub fn new(items: impl IntoIterator<Item = MenuItem<T>>) -> Self {
        let list = Self::cut_at_cap(items);
        debug_assert!(
            list.cut() == 0,
            "a menu of more than {MAX_ROWS} items ({} past it): a long list wants a search field",
            list.cut()
        );
        list
    }

    /// A list of `items`, the ones past [`MAX_ROWS`] left out and counted:
    /// what [`Self::new`] does in a release build.
    pub(crate) fn cut_at_cap(items: impl IntoIterator<Item = MenuItem<T>>) -> Self {
        let mut kinds = Vec::new();
        let mut labels = Vec::new();
        let mut tones = Vec::new();
        let mut shortcuts = Vec::new();
        let mut values = Vec::new();
        let mut cut = 0;
        for item in items {
            if kinds.len() == MAX_ROWS {
                cut += 1;
                continue;
            }
            kinds.push(item.kind);
            labels.push(item.label);
            tones.push(item.tone);
            shortcuts.push(item.shortcut);
            values.push(item.value);
        }
        let reserve = reserve(&kinds, &labels, &shortcuts);
        Self {
            rows: Arc::new(MenuRows {
                layout: Layout::new(kinds.into_boxed_slice()),
                labels: labels.into_boxed_slice(),
                tones: tones.into_boxed_slice(),
                shortcuts: shortcuts.into_boxed_slice(),
                reserve,
                cut,
                widest: Default::default(),
            }),
            values: values.into(),
        }
    }
}

impl<T> MenuItems<T> {
    /// How many rows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether it has no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// How many items past [`MAX_ROWS`] it left out (a release build; a
    /// debug build stops there).
    #[must_use]
    pub fn cut(&self) -> usize {
        self.rows.cut
    }

    /// The value row `row` picks: none for a separator, a heading or a row
    /// past the end.
    #[must_use]
    pub fn value(&self, row: usize) -> Option<&T> {
        self.values.get(row).and_then(Option::as_ref)
    }

    /// The row of the first item whose value is `value`.
    #[must_use]
    pub fn position(&self, value: &T) -> Option<usize>
    where
        T: PartialEq,
    {
        self.values.iter().position(|v| v.as_ref() == Some(value))
    }

    /// Whether a row can be picked with `enabled`: an item (no heading or
    /// separator) that `enabled` has on.
    pub(crate) fn can_pick(&self, enabled: RowMask) -> bool {
        (0..self.len()).any(|row| self.rows.layout.selectable(row, enabled))
    }

    /// A mask with every item on whose value `on` accepts: which rows can
    /// be picked now, or which carry a check. Separators and headings are
    /// off.
    #[must_use]
    pub fn mask(&self, mut on: impl FnMut(&T) -> bool) -> RowMask {
        self.values
            .iter()
            .enumerate()
            .fold(RowMask::NONE, |mask, (row, value)| {
                mask.with(row, value.as_ref().is_some_and(&mut on))
            })
    }
}

impl<T> Clone for MenuItems<T> {
    fn clone(&self) -> Self {
        Self {
            rows: Arc::clone(&self.rows),
            values: Arc::clone(&self.values),
        }
    }
}

impl<T: PartialEq> PartialEq for MenuItems<T> {
    fn eq(&self, other: &Self) -> bool {
        (Arc::ptr_eq(&self.rows, &other.rows) || *self.rows == *other.rows)
            && (Arc::ptr_eq(&self.values, &other.values) || *self.values == *other.values)
    }
}

impl<T> fmt::Debug for MenuItems<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.rows.fmt(f)
    }
}

/// The records the rows of `kinds` with `labels` and `shortcuts` draw: one
/// glyph run per label and per item's shortcut, at most a glyph per byte,
/// and one run of quads for the separators.
fn reserve(
    kinds: &[RowKind],
    labels: &[MenuText],
    shortcuts: &[Option<Shortcut>],
) -> RecordReserve {
    let mut reserve = RecordReserve::NONE;
    let mut lines = 0;
    for ((kind, label), shortcut) in kinds.iter().zip(labels).zip(shortcuts) {
        match kind {
            RowKind::Separator => lines += 1,
            RowKind::Item | RowKind::Heading => {
                #[allow(clippy::cast_possible_truncation, reason = "at most 63 bytes")]
                let bytes = label.as_str().len() as u32;
                reserve = reserve.glyph_run(bytes);
            }
        }
        if *kind == RowKind::Item
            && let Some(shortcut) = *shortcut
        {
            let text = shortcut_text(shortcut, KeyRules::HERE);
            #[allow(clippy::cast_possible_truncation, reason = "at most 40 bytes")]
            let bytes = text.as_str().len() as u32;
            reserve = reserve.glyph_run(bytes);
        }
    }
    reserve.records(KindId::Quad, lines)
}
