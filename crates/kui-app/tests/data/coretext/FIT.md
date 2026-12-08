# How macOS places underlines and strikethroughs (the native rule)

What TextKit 1 draws for `NSUnderlineStyle.single` and
`NSStrikethroughStyle.single`, measured on macOS 27.2 (build 26B123) with
`tools/coretext-ref/render.swift` in this crate. The rule below is in
points. A window draws decorations on the point grid at any backing scale,
so the native 2x picture is the 1x geometry times two.

## Where the numbers come from

- `fit.json`, from `render fit`: the line `Ag gy fjord quay 1,234.56`
  underlined and struck in IBM Plex Sans, Tuffy, the system UI font
  (`sfns`), Verdana and Futura Medium, at every whole size from 5 to 48
  pt. It also has Tuffy from 13.1 to 15.9 pt in tenths, and the baseline
  moved off the point grid in eighths of a point at 9, 13, 16, 20, 32 and
  48 pt. That makes 457 rows, one per line of the file. Each row carries
  CoreText's metrics (`metrics_pt`) and TextKit's line (`textkit_line_pt`).
  The file opens with the conditions it was drawn under, the same as
  `reference.json`'s (the git blob id of the tool's source among them); the test refuses it
  without them, or from another macOS build than `reference.json`'s.
  The test `fit_md_rule_holds_on_fit_json` recomputes the rule below on
  it and expects exactly the misses listed here.
- `reference.json`, from `render render`. The decorated rows of both
  drawings are under `readings.decoration_geometry`, with every underline
  piece's start and end. The second drawing adds Plex and Tuffy at 20, 32
  and 48 pt, Verdana and Futura at 13, 20 and 32 pt, an underlined
  `a😀gy`, and a marked-text row.
- How the geometry is read: the tool draws the view into a PDF, where
  TextKit strokes each underline piece and each strikethrough as one
  horizontal line, and reads the strokes from the page. These are
  numbers in points, to about 0.0005 pt (the PDF keeps four decimals).
  Every row's strokes are then checked against the 1x bitmap, and the tool
  fails above 0.03 of a pixel's ink. Over all 953 strokes:
  - each pixel row of the stroke is within 0.0071 of the ink the geometry
    predicts (952 strokes: the marked row's two weights are not one
    stroke);
  - at each piece's ends, the end column and its neighbours on both sides
    are within 0.0111. A pixel where the undecorated picture has glyph
    ink is skipped.
- Why the PDF is native: TextKit snaps a stroke to the device pixels of the
  context it draws into. An offscreen 2x bitmap snaps to half points,
  which no window does. A PDF snaps to points, as a window does.
  Rasterized at 2x, the PDF reproduced the window captures of 2026-12-07
  (the 2x captures; at 1x the bitmap is native, and the PDF raster differs
  from the 1x captures in about 6,400 glyph pixels) except:
  - 80 pixels of one glyph in the Tuffy 13 pt row (61 on the light side),
    about 0.01 of the row's ink;
  - on the light side, the translucent row: 2,598 pixels, each one or two
    levels off, about 0.003 of the row's ink.

  So:
  - `second-dark-2x.png` is that PDF raster, native for decorations
    only: its emoji and text rows are the PDF's raster, not validated in
    a window. Every emoji reading is drawn by the bitmap
    (`"drawn_by": "bitmap"`), so at 2x the readings do not describe this
    picture. Which side is native for emoji is F-706's to settle;
  - the first drawing's eight 2x pictures stay offscreen bitmaps, and
    their `readings.decorations` entries say `"native": false`;
  - `validate` now compares a window against the native picture.
- A phase sweep in 64ths of a point at 13, 16, 20 and 32 pt
  (`render fit --phase-sweep`, 1,280 rows, not kept in the repository)
  agreed with the rule and its listed misses: 1,247 of 1,280 underlines.
  It also located the one half-point step (Futura 13 pt).

## The rule

The inputs:
- `b` is the baseline's y in points, with down positive.
- `B = ceil(b)` is the first point-grid line at or below the baseline.
- `S` is the font size.
- From CoreText: `T` = `CTFontGetUnderlineThickness`, `A` =
  `CTFontGetAscent`, `D` = `CTFontGetDescent`, `L` = `CTFontGetLeading`
  (the line gap), `xh` = `CTFontGetXHeight`.
- `d` is TextKit's line descent: the line fragment's height minus the
  baseline offset. On all 457 rows it equals `round(D) + L`, and the
  baseline offset equals `round(A)`. Only Futura has a line gap.

**Underline.**

1. **Hairline.** If `T < 0.35 pt` or `d < 2 pt`, the underline is not
   snapped. It is `T` thick, with its centre at `b + 0.4723 × floor(D)`,
   and it moves with the baseline.
   - The threshold lies between 0.3491 pt (Tuffy 14.3 pt, a hairline) and
     0.3516 pt (Tuffy 14.4 pt, snapped).
   - Between 9 and 48 pt, only Tuffy below 14.4 pt is a hairline.
   - Below 9 pt, the `d < 2` arm adds the system font and Verdana at 6
     and 7 pt and Futura at 5 pt, whose `T` is 0.35 pt or more.
2. **Snapped.** Otherwise, the thickness is `t = ceil(T)` and the top is
   `B + max(1, floor(D/2 − t/2 + e))`, with `e = 0` for a face without a
   line gap (`L = 0`) and `e = 0.5` for a face with one.
   - `e = 0.5` is fitted on one face, Futura, the only one here with a
     line gap: Futura gets 78 of its 82 rows with it, and 51 with
     `e = 0`. It is provisional until a second face with a line gap is
     measured (F-704). We did not find why Futura needs the half point.
   - The design note's `max(1, round(T))` gets the thickness of 296 of the
     413 snapped rows in `fit.json`; `ceil` gets all 413. For example,
     Plex at 17 pt has `T` = 1.02 pt, and the native underline is 2 pt
     thick.

**Strikethrough.**

1. **Position.** The top is `B − round(xh/2 + t/2)`: the stroke is centred
   on half the x-height and rounded to the point grid. This is exact on
   every snapped strikethrough (449 of 449 rows from 5 to 48 pt).
2. **Thickness.** It follows TextKit's line height `h`, which is
   `round(A) + round(D) + L` on all 457 rows, with `L` CoreText's leading:
   `r = 0.04403 × floor(h)`. If `r < 0.35 pt` the strikethrough is a
   hairline (item 3); otherwise it is `t = ceil(r)` thick.
   - It fits all 457 rows, and all 1,280 rows of the phase sweep.
   - The snapped rows bound the constant to (0.04348, 0.04444]. The eight
     hairline strikes pin it at 0.04403: each is that times `floor(h)`
     thick.
   - The floor matters only when `L` is fractional: without it, Futura at
     5 pt misses.
   - It does not follow the font's underline or OS/2 strikeout thickness.
     The system font and Verdana share both, and step from 1 to 2 pt at
     different sizes (20 and 19 pt), where each line height reaches 23 pt.
3. **Hairline.** If `r < 0.35 pt`, the strikethrough is not snapped. It is
   `r` thick, with its centre `xh/2` above the baseline, and it moves with
   the baseline. All 8 hairline strikes are below 7 pt:
   - at 5 pt in every face (`floor(h)` = 6), 0.2642 pt thick;
   - at 6 pt in Tuffy, the system font and Verdana (`floor(h)` = 7),
     0.3082 pt thick.

   The data put the strike's threshold between 0.3082 and 0.3522 pt; the
   underline's 0.35 pt lies inside.

**Phase.** A snapped stroke hangs off `B`. When the baseline moves 1/64 pt
down from the grid, every snapped stroke moves down a whole point. The
exceptions are listed below.

**Rounding.** `round(x)` is `floor(x + 0.5)`. CoreText's values sit a hair
under the exact table values: Plex at 40 pt has `D` = 10.9998 where its
hhea descender gives 11, and at 20 pt `A` = 20.4999 and `D` = 5.4999 where
the tables give 20.5 and 5.5. The rule needs that side of each step.
Computed exactly from the tables, Plex at 40 pt gets an underline top of
4 pt where native draws 3, and Plex at 20 pt a baseline offset of 21 pt
where TextKit's is 20, unless each input is first lowered by a relative
1e-5.

## Rows the rule misses

Of the 437 rows from 9 to 48 pt, the underline rule gets the hairline
decision and the thickness of all 437, and the whole geometry of 431. The
misses:

| Row | Native | Rule |
|---|---|---|
| tuffy 20 pt, baseline on the grid (the second drawing's `tuffy-20-decorated`) | top 2 | top 1 |
| tuffy 19 pt, baseline on the grid | top 2 | top 1 |
| futura 13 pt, baseline 1/8 to 1/2 pt off the grid | top `B` | top `B + 1` |

Notes on the misses:
- Tuffy 20 pt off the grid follows the rule. Its native top stays at the
  same absolute place for every phase from 0 to 63/64. The cause is
  unexplained. It is not rounding noise in the inputs: Tuffy's metrics are
  exact binary fractions at whole sizes (2048 units per em), and the
  floor's arguments at 19 and 20 pt (1.84 and 1.97) are not near a step.
  F-704 bounds the effect with a sweep in tenths of a point.
- Futura 13 pt steps at a phase of 33/64, not 1/64: its stroke hangs off
  the baseline plus half a point.

The strikethrough rule misses no row: the hairline decision, the
thickness and the position are right on all 457. The first fit of its
thickness, `ceil(0.054 × S)`, missed 11 of the 437 rows from 9 to 48 pt,
each by one point at a step: Plex 18 and 35 to 37 pt, Futura 18 and 35
to 37 pt, the system font 19 and 38 pt, and Tuffy 38 pt.

The candidates first proposed for the underline's top, scored on the
snapped rows from 9 to 48 pt (whole sizes with the baseline on the grid,
then all 405):

| Top of the underline | Whole sizes (194) | All (405) |
|---|---|---|
| `round(post position)` | 67 | 176 |
| `max(1, floor(post position))` | 104 | 248 |
| `round(post position − t/2)` | 61 | 149 |
| `max(1, floor(D/2 − t/2 + e))` (the rule) | 192 | 399 |

- Plex 16 pt shows why the post position fails. Its post position is
  1.52 pt below the baseline, which rounds to 2; the native top is 1.
- The system font and Verdana land on the same pixels at every size even
  though their post positions differ (0.151 em and 0.088 em). Their
  descents are the same (0.211 em and 0.210 em), and their underline
  thicknesses are the same.

## What this changes in the design note's rulings

The note's decoration rulings (decisions 11 and 13, and the
strikethrough ruling of 2026-12-07) were fitted on 13 and 16 pt only.
Against `fit.json`:

- **Snapping grid.** The note snaps decorations to device pixels at the
  window's scale. Natively they snap to points at any scale, so at 2x
  every snapped edge is on an even device row and every snapped thickness
  is even.
- **Underline thickness.** `t_u = max(1, round(T))` gets 296 of the 413
  snapped rows in `fit.json`; `ceil(T)` gets all 413.
- **Underline top.** The note puts it at the post position, rounded.
  Natively it follows the descent: of the 194 whole sizes from 9 to 48 pt
  with the baseline on the grid, `round(post position)` gets 67, and the
  rule above gets 192.
- **Strikethrough thickness.** The note makes it the underline's snapped
  thickness with a one-point floor. Natively the strike is as thick as
  the underline on 290 of the 405 rows from 9 to 48 pt where both snap.
  It follows the line height instead: `ceil(0.04403 × floor(h))`, a
  hairline below 0.35 pt, gets all 457 rows. Of the 437 rows from 9 to 48
  pt, `ceil(0.054 × S)` gets 426 and the one-point floor 306.
- **Strikethrough position.** The note centres it on half the x-height,
  and that holds. Its rounding does not: `round(b − xh/2 − t/2)` gets 361
  of 449 snapped rows, and 122 of the 210 with the baseline off the grid.
  Natively the stroke hangs from `B`, as above (449 of 449).
- **Tuffy at 19 and 20 pt** with the baseline on the grid miss the rule.
  Tuffy is a bundled face, so what KUI draws there needs a decision.

## Colour glyphs and marked text

**Underlined colour glyph** (`a😀gy`, Plex at 16 and 32 pt).
- The emoji does not cut the underline. The pieces meet at the emoji's
  pen: at 16 pt, 0 to 8.544 pt and 8.544 to 29.544 pt.
- Each piece is stroked on its own. The pixel where two pieces meet
  composites one over the other: 0.544 and 0.456 of a pixel read 0.75,
  a faint seam.
- The emoji changes the whole line's underline:

  | Size | Plex alone | With the emoji |
  |---|---|---|
  | 16 pt | centre 1.5 pt, 1 pt thick | centre 3 pt, 2 pt thick |
  | 32 pt | centre 4 pt, 2 pt thick | centre 4.5 pt, 3 pt thick |

- The `gy` that follows is skipped as ink, against that lower underline:
  - at 16 pt, no underline is left under `gy`;
  - at 32 pt, a 3.6 pt piece is left between the `g` and the `y`.

**Marked text** (Plex 20 pt), an emulation.
- An offscreen `NSTextView` draws no marked-text decorations, with either
  text system. So the row draws the clause attributes through the layout
  manager:
  - a thick underline (`NSUnderlineStyle.thick`) on the selected clause,
    its first five characters;
  - a single underline on the rest.

  The row and its geometry in `reference.json` carry a `native_note` that
  says so.
- The thick clause underline is centred 2.5 pt below the baseline and is
  3 pt thick; the single one is centred at 2 pt and is 2 pt thick.
- Drawn this way, both skip descender ink: the thick piece ends at
  10.68 pt, and the next piece starts at the clause boundary, 48.74 pt.
  That is TextKit's thick underline, not an input method's marked text.
- So the C1 rulings' §7 row 5 (does an input method's underline skip
  ink?) is unanswered here. F-706 reads a real input method in a window.
