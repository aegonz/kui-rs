//! Status [`Chip`] and [`Led`] widgets backed by [`Part::CHIP`] and
//! [`Part::LED`] (`RD §1.6`, `MT-D6 §2, §7`).
//!
//! - [`Chip`] pre-shapes every word in its static word slice during `Measure`
//!   and sizes its slot strictly to the widest word (plus optional LED chrome
//!   and the part's layout insets), so writing a live [`ChipValue`] runs `0`
//!   Build, `0` Measure, and `0` Place — repainting only that chip in `Paint`.
//! - Face recipes come from `Part::CHIP` and `Part::LED` in `tone.finish()`
//!   (`Positive` → `Positive`, `Negative` → `Negative`, `Warning` → `Warning`,
//!   `Accent` → `Primary`, `Plain`/`Muted` → `Neutral`). A toned chip face
//!   draws the ink token returned by [`paint_part`]; a neutral face draws
//!   `tone.ink()` (`MT-D6 §7`).
//! - At the narrow tier (explicit [`Chip::narrow`], [`Chip::narrow_below`], or
//!   a constrained parent narrower than the full slot when [`Chip::led`] is on)
//!   only the [`Part::LED`] light shows (`0` glyphs drawn).
//! - [`Led`] is steady in shipped feels (no ambient timer, `0` idle renders).

mod sources;

use std::cell::Cell;
use std::marker::PhantomData;

use kui_core::layout::{Align2, Size, device_px};
use kui_core::node::{MountSpec, NodeFlags};
use kui_core::phase::{Body, MeasureCx, PaintCx, Rd, lane};
use kui_text::StyleId;

use crate::control::chrome_px;
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::{Look, WidgetProps};
use crate::non_negative;
use crate::theme::{Token, Tone};
use crate::widget::Widget;

pub use sources::{ChipCell, ChipSource, ChipValue, ToneCell, ToneSource};

/// Logical gap between the status LED pip and the word label inside a [`Chip`]
/// with `.led(true)`.
const LED_GAP: f32 = 4.0;

/// Resolve a status chip's word ink token from its semantic [`Tone`] and the
/// `face_ink` token returned by [`paint_part`] (`MT-D6 §7`, `RD:666`).
///
/// On a toned face (`Finish::{Primary, Positive, Negative, Warning}`), the
/// face recipe's tuned ink token is used; on a neutral face (`Tone::Plain`,
/// `Tone::Muted`), the word ink comes from [`Tone::ink`].
#[must_use]
pub const fn chip_word_ink(tone: Tone, face_ink: Token) -> Token {
    if matches!(tone.finish(), Finish::Neutral) {
        tone.ink()
    } else {
        face_ink
    }
}

/// Compute the maximum byte length across a static word table (used as the
/// default glyph reserve for [`Chip`]).
const fn max_word_bytes(words: &'static [&'static str]) -> u32 {
    let mut i = 0;
    let mut best = 0;
    while i < words.len() {
        let len = words[i].len();
        if len > best {
            best = len;
        }
        i += 1;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped to u32::MAX right above"
    )]
    if best > u32::MAX as usize {
        u32::MAX
    } else {
        best as u32
    }
}

/// A steady status light drawn through [`Part::LED`] in `tone.finish()`.
///
/// Reads its [`ToneSource`] strictly in `Paint` (`0` Build, `0` Measure, `0`
/// Place per tone change) and schedules no timer or ambient wake on its own.
///
/// ```
/// use kui_widgets::{Led, Tone};
///
/// let led = Led::new(Tone::Positive);
/// assert_eq!(led.source, Tone::Positive);
/// ```
///
/// Made with [`Led::new`] or [`Led::of`]: more fields will come.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Led<Src = Tone> {
    /// Static [`Tone`] / [`ChipValue`] or reactive cell lens read in `Paint`.
    pub source: Src,
}

impl Led<Tone> {
    /// A status light with a static [`Tone`].
    #[must_use]
    pub const fn new(tone: Tone) -> Self {
        Self { source: tone }
    }

    /// A status light reading its [`Tone`] from `source` (`Tone`,
    /// [`ChipValue`], or a `Lens`/`LensAt` over `Local`/`Shared` of [`Tone`]
    /// or [`ChipValue`]) in `Paint` only.
    #[must_use]
    pub const fn of<Src: ToneSource>(source: Src) -> Led<Src> {
        Led { source }
    }
}

impl<Src: ToneSource> Widget for Led<Src> {
    type Body = LedBody<Src>;

    fn spec(&self) -> MountSpec {
        let chassis = Part::LED.chassis();
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: chassis.reserve,
            rows: chassis.rows,
            ..MountSpec::new(kinds::LED).segment(chassis.segment)
        }
    }

    fn make() -> LedBody<Src> {
        LedBody(PhantomData)
    }
}

/// [`Led`]'s body: Measure and Paint only (steady, non-interactive).
pub struct LedBody<Src = Tone>(PhantomData<fn() -> Src>);

impl<Src: ToneSource> Body for LedBody<Src> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let led = rd.widget::<Led<Src>>();
        let layout = led.look.layout(rd, Part::LED);
        cx.constraints().constrain(layout.min)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let led = rd.widget::<Led<Src>>();
        let look = led.look;
        let finish = led.source.read_tone(rd).finish();
        let recipe = look.recipe(rd, Part::LED, finish);
        let _ink = paint_part(
            cx,
            look,
            PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]),
        );
    }
}

/// A fixed-slot status chip drawn through [`Part::CHIP`] (and optional
/// [`Part::LED`]).
///
/// Pre-shapes every string in `words` during `Measure` and sizes its slot to
/// the widest word, so writing the bound [`ChipValue`] cell runs `0` Build,
/// `0` Measure, and `0` Place — repainting only this chip in `Paint`.
///
/// ```
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::{Chip, ChipValue, Tone};
///
/// let mut styles = DeclaredStyles::new();
/// let style = styles.declare(&TextStyle::default().font_size(11.0));
/// let chip = Chip::of(
///     ChipValue::new(0, Tone::Positive),
///     &["LIVE", "STALE", "RECONNECTING", "DOWN"],
///     style,
/// )
/// .led(true);
/// assert!(chip.led);
/// assert_eq!(chip.words.len(), 4);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chip<Src = ChipValue> {
    /// Static [`ChipValue`] or reactive cell lens read strictly in `Paint`.
    pub source: Src,
    /// Static word table indexed by [`ChipValue::word`]; pre-shaped at mount.
    pub words: &'static [&'static str],
    /// Declared text style for the chip's word.
    pub style: StyleId,
    /// Show a leading [`Part::LED`] pip beside the word (`false` by default).
    pub led: bool,
    /// Force narrow-tier presentation: show only [`Part::LED`] (`0` glyphs).
    pub narrow: bool,
    /// Optional available-width threshold (in logical points) below which the
    /// chip switches to narrow-tier LED-only presentation (`0.0` = disabled).
    pub narrow_below: f32,
    /// Segment glyph reserve count (`RecordReserve::glyph_run`).
    pub reserve_glyphs: u32,
}

impl Chip<ChipValue> {
    /// A status chip reading its [`ChipValue`] from `source` (a static
    /// [`ChipValue`] or a `Lens`/`LensAt` over `Local<ChipValue>` or
    /// `Shared<ChipValue>`) and displaying `words[value.word]` in `style`.
    #[must_use]
    pub const fn of<Src: ChipSource>(
        source: Src,
        words: &'static [&'static str],
        style: StyleId,
    ) -> Chip<Src> {
        Chip {
            source,
            words,
            style,
            led: false,
            narrow: false,
            narrow_below: 0.0,
            reserve_glyphs: max_word_bytes(words),
        }
    }
}

impl<Src> Chip<Src> {
    /// Show or hide the leading status [`Part::LED`] pip beside the word.
    #[must_use]
    pub const fn led(mut self, show: bool) -> Self {
        self.led = show;
        self
    }

    /// Put the chip in narrow-tier mode (`true`: show only the [`Part::LED`]
    /// light and hide the word).
    #[must_use]
    pub const fn narrow(mut self, narrow: bool) -> Self {
        self.narrow = narrow;
        self
    }

    /// Collapse to narrow-tier LED-only presentation whenever the parent's
    /// maximum width is strictly below `width` logical points.
    #[must_use]
    pub const fn narrow_below(mut self, width: f32) -> Self {
        self.narrow_below = non_negative(width);
        self
    }

    /// Override the segment's glyph reserve count (`RecordReserve::glyph_run`).
    #[must_use]
    pub const fn reserve(mut self, glyphs: u32) -> Self {
        self.reserve_glyphs = glyphs;
        self
    }
}

impl<Src: ChipSource> Widget for Chip<Src> {
    type Body = ChipBody<Src>;

    fn spec(&self) -> MountSpec {
        // Reserve `Part::CHIP` + `Part::LED` quads unconditionally so toggling
        // `.led()` or narrow-tier collapse in place never over-reserves or
        // moves a chunk.
        let chassis = Part::CHIP.chassis();
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: chassis
                .with_extra_quads(Part::LED.cap())
                .glyph_run(self.reserve_glyphs),
            rows: chassis.rows,
            ..MountSpec::new(kinds::CHIP).segment(chassis.segment)
        }
    }

    fn make() -> ChipBody<Src> {
        ChipBody {
            marker: PhantomData,
            full_width_px: Cell::new(0),
            last_scale: Cell::new(1.0),
        }
    }
}

/// [`Chip`]'s body: pre-shapes all static words in Measure and paints the
/// active word and tone in Paint with `0` Build/Measure/Place per change.
pub struct ChipBody<Src = ChipValue> {
    marker: PhantomData<fn() -> Src>,
    /// Natural full-slot width in whole device pixels (widest word + chrome +
    /// insets) computed in `Measure`, paired with `last_scale` so automatic
    /// narrow-tier collapse uses the exact same `device_px` check in Measure
    /// and Paint.
    full_width_px: Cell<u64>,
    /// Device scale factor observed during the last `Measure`.
    last_scale: Cell<f32>,
}

impl<Src: ChipSource> ChipBody<Src> {
    pub(crate) fn measure_chip(
        &self,
        chip: &Chip<Src>,
        look: Look,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
    ) -> Size {
        let max_w = cx.constraints().max.width;

        // Explicit narrow tier (flag or width threshold): show LED only and
        // skip word shaping so narrow containers never report text overflow.
        let explicit_narrow = chip.narrow
            || (chip.narrow_below > 0.0 && max_w.is_finite() && max_w < chip.narrow_below);
        if explicit_narrow {
            let led_layout = look.layout(rd, Part::LED);
            return cx.constraints().constrain(led_layout.min);
        }

        let chip_layout = look.layout(rd, Part::CHIP);
        let led_min = if chip.led {
            look.layout(rd, Part::LED).min
        } else {
            Size::ZERO
        };
        let scale = cx.scale();
        self.last_scale.set(scale);
        let insets = chip_layout.insets;
        let led_extra_w = if chip.led {
            led_min.width + LED_GAP
        } else {
            0.0
        };
        let chrome_w = insets.left + insets.right + led_extra_w;

        // Ultra-narrow automatic collapse when `.led(true)` leaves no room for
        // text at all: skip word shaping to avoid spurious text overflow.
        if chip.led && max_w.is_finite() && max_w <= chrome_w {
            self.full_width_px
                .set(device_px(chrome_w, scale).saturating_add(1));
            return cx.constraints().constrain(led_min);
        }

        let text_max_w = (max_w - chrome_w).max(0.0);

        // Pre-shape every static word at mount and size the slot to the widest
        // word (never reading `chip.source`), so changing `ChipValue` never
        // re-measures or re-shapes.
        let mut max_text_w: f32 = 0.0;
        let mut max_text_h: f32 = 0.0;
        let mut first_baseline: Option<f32> = None;
        for &word in chip.words {
            let m = cx.text_within(word, chip.style, text_max_w);
            if m.size.width > max_text_w {
                max_text_w = m.size.width;
            }
            if m.size.height > max_text_h {
                max_text_h = m.size.height;
            }
            if first_baseline.is_none() {
                first_baseline = m.first_baseline;
            }
        }

        let content_w_px = device_px(max_text_w, scale) + chrome_px(insets, led_extra_w, scale);
        let raw_w = (content_w_px as f32 / scale).max(chip_layout.min.width);
        let content_h = max_text_h.max(led_min.height);
        let raw_h = (content_h + insets.top + insets.bottom).max(chip_layout.min.height);
        let full_w_px = device_px(raw_w, scale);
        self.full_width_px.set(full_w_px);

        // Automatic narrow-tier collapse when `.led(true)` is constrained
        // narrower than the full word slot: show only the LED pip.
        if chip.led && max_w.is_finite() && device_px(max_w, scale) < full_w_px {
            return cx.constraints().constrain(led_min);
        }

        let size = cx.constraints().constrain(Size::new(raw_w, raw_h));
        if let Some(baseline) = first_baseline {
            let center_y = insets.top + 0.5 * (size.height - insets.top - insets.bottom);
            cx.set_baseline((center_y - 0.5 * max_text_h + baseline).max(0.0));
        }
        size
    }

    pub(crate) fn paint_chip(
        &self,
        chip: &Chip<Src>,
        look: Look,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
    ) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let val = chip.source.read_chip(rd);
        let finish = val.tone.finish();
        let max_w = cx.committed_max_width();

        let scale = self.last_scale.get();
        let full_w_px = self.full_width_px.get();
        let led_only = chip.narrow
            || (chip.narrow_below > 0.0 && max_w.is_finite() && max_w < chip.narrow_below)
            || (chip.led
                && full_w_px > 0
                && max_w.is_finite()
                && device_px(max_w, scale) < full_w_px);

        if led_only {
            let led_recipe = look.recipe(rd, Part::LED, finish);
            let led_w = led_recipe.layout.min.width.min(size.width);
            let led_h = led_recipe.layout.min.height.min(size.height);
            let lx = (0.5 * (size.width - led_w)).max(0.0);
            let ly = (0.5 * (size.height - led_h)).max(0.0);
            let _ = paint_part(
                cx,
                look,
                PartDraw::new(led_recipe, State::Idle, [lx, ly, lx + led_w, ly + led_h]),
            );
            return;
        }

        let chip_recipe = look.recipe(rd, Part::CHIP, finish);
        let face_ink = paint_part(
            cx,
            look,
            PartDraw::new(
                chip_recipe,
                State::Idle,
                [0.0, 0.0, size.width, size.height],
            ),
        );
        let insets = chip_recipe.layout.insets;
        let inner_w = (size.width - insets.left - insets.right).max(0.0);
        let inner_h = (size.height - insets.top - insets.bottom).max(0.0);

        let led_extra_w = if chip.led {
            let led_recipe = look.recipe(rd, Part::LED, finish);
            let led_w = led_recipe.layout.min.width.min(inner_w);
            let led_h = led_recipe.layout.min.height.min(inner_h);
            let lx = insets.left;
            let ly = insets.top + 0.5 * (inner_h - led_h).max(0.0);
            let _ = paint_part(
                cx,
                look,
                PartDraw::new(led_recipe, State::Idle, [lx, ly, lx + led_w, ly + led_h]),
            );
            led_recipe.layout.min.width + LED_GAP
        } else {
            0.0
        };

        let word_ink = chip_word_ink(val.tone, face_ink);
        let word = chip.words.get(usize::from(val.word)).copied().unwrap_or("");
        if word.is_empty() || word_ink == Token::Clear {
            return;
        }

        let text_left = insets.left + led_extra_w;
        let text_w = (size.width - text_left - insets.right).max(0.0);
        let center_x = text_left + 0.5 * text_w;
        let center_y = insets.top + 0.5 * inner_h;
        let chrome_w = insets.left + insets.right + led_extra_w;
        let text_max_w = (max_w - chrome_w).max(0.0);
        cx.text_str_within(
            [center_x, center_y],
            word,
            chip.style,
            text_max_w,
            Align2::CENTER_CENTER,
            look.paint(word_ink),
        );
    }
}

impl<Src: ChipSource> Body for ChipBody<Src> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let chip = rd.widget::<Chip<Src>>();
        self.measure_chip(&chip.widget, chip.look, rd, cx)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let chip = rd.widget::<Chip<Src>>();
        self.paint_chip(&chip.widget, chip.look, rd, cx);
    }
}
