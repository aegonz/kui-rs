# cosmic-text 0.19.0, patched for KUI

## What this is

- **Crate:** `cosmic-text`, version **0.19.0**, the package published on
  crates.io. It was unpacked from the published archive
  `cosmic-text-0.19.0.crate`, whose sha256
  (`be17b688510d934ce13f48a2beba700e11583e281e0fda99c22bb256a14eda73`) was the
  checksum in KUI's `Cargo.lock` before the patch.
- Left out of the copy: `fonts/`, `screenshots/` and `sample/`, test and demo
  data (4.8 MB) that no build of the library reads. Everything else is the
  published package (its own `Cargo.lock` included).
- The root `Cargo.toml` wires it in with
  `[patch.crates-io] cosmic-text = { path = "vendor/cosmic-text" }`. A
  `[patch]` path is not a workspace member, so workspace clippy and lints
  never reach it, and the floor's fmt step skips `vendor/`.
- Cargo reads `[patch]` only from the manifest at the root of a build. A
  build rooted in another workspace that depends on KUI's crates gets the
  registry cosmic-text, whose `FontSystem` lacks the two methods below, so
  kui-text does not compile there unless that workspace repeats the entry.
- A cosmic-text bump the copy does not follow makes cargo skip the `[patch]`
  entry with only a warning. kui-text's `tests/vendored_cosmic_text.rs` fails
  then: Cargo.lock's cosmic-text must come from no registry and carry this
  copy's version, the one named above.
- **Upstream:** https://github.com/pop-os/cosmic-text/issues/556 (filed
  2026-11-23; no earlier request about the plan cache's size was found).
  0.19.0 is the newest release, and main still keeps 6 plans with no way to
  size or count them, so no upgrade replaces this patch yet. The second
  change (F-688, below) is upstream's issue 241, open since 2024, with an
  open, unreviewed fix (PR 551, 2026-11-16). The third (F-713, below) is
  KUI's own: no upstream issue asks for it, and upstream chose one fallback
  face for Basic shaping on purpose, to keep it cheap (PR 498, merged
  2026-04-04, in 0.19.0).
- Six changes, each its own commit after the plain copy's, so `git show`
  of each is exactly that change: F-321, F-688, F-713, F-772, F-740 and
  F-788, below. The fifth (F-740) is KUI's own too: it gives Basic shaping
  Advanced shaping's advances and harfrust's stand-ins. The sixth (F-788),
  KUI's own as well and not filed upstream, skips the bidi algorithm on
  left-to-right lines.

## The change (F-321)

cosmic-text keeps the shape plans it builds (harfrust's per face, script,
direction, features and language) in a first-in, first-out list of 6
(`NUM_SHAPE_PLANS`, `src/shape.rs`). Each face and shaping a KUI style uses
takes two plans, one for words of letters and one for words of only figures
and punctuation, so four faces need eight. Shaping in all four each frame then
cycles eight plans through six slots: each is gone by its next use, and every
frame rebuilds all eight (kui-text's `a_four_face_frame_builds_no_shape_plan`).
A rebuild costs about 22,000-24,000 instructions, a third of that scene's text
work per frame (`scene_frame_costs`; the numbers are in
`docs/v2/upstream/cosmic-text-shape-plan-limit.md`).

Two files differ from the published package:

- `src/shape.rs`: `ShapeBuffer` gets two fields, `shape_plan_limit`
  (`None` keeps 6) and `shape_plans_built`, and two `pub(crate)` methods
  that read and set the limit. `shape_fallback` counts each plan it builds and
  evicts against the limit instead of the constant.
- `src/font/system.rs`: `FontSystem` gets
  `set_shape_plan_limit(&mut self, limit)` (at least one; past it the
  earliest plan is dropped) and `shape_plans_built(&self) -> u64`.

Nothing else changes: an unpatched caller keeps 6 plans as before, plans are
built, matched and evicted (first in, first out) exactly as before, and the
lookup still scans the plans held, which are only the ones built. kui-text
sets the limit to `SHAPE_PLAN_CACHE_LIMIT` (64) on every font system it shapes
with (`FontLibrary::font_system`), one per text engine. A kept plan holds
about 0.9-1.3 KB, its slot in the list included (kui-text's
`tests/shape_plan_memory.rs`), so 64 cost about 55-80 KiB per engine.
A lookup still scans the plans held from the earliest: each plan ahead costs
about 50 instructions in another face and 285 in the same face. With the cache
full and the bundled four-style frame's 8 plans behind 56 others in the same
faces, that frame costs 9 % more (371,341 instructions against 341,514;
`scene_frame_costs`), where rebuilding at 6 plans costs it 51 % more (514,812).

## The change (F-688): a family's nearest weight

cosmic-text picks a run's face in `FontFallbackIter`
(`src/font/fallback/mod.rs`). Its first pass, over the asked family, keeps
only a face at the asked weight or a variable face whose `wght` axis covers
it. A family with neither is skipped: Tuffy, whose one face is 500, asked at
400; IBM Plex Sans, bundled as Regular and Italic, asked at bold. The text
then draws in the first fallback family the library holds (`.SF NS` on
macOS), though the family is installed and kui-text reports it so. CSS
Fonts 4 §5.2 (font-weight, step 4) draws the family's nearest face, and
uses fallback families only for characters the family lacks. AppKit is
expected to draw the nearest face too, since it does not synthesize bold
(inferred, not measured here). A library with no
fallback family drew the family before, by the last pass over every face,
whose first key is that face.

`FontSystem::get_font_matches` already finds the nearest face: it runs
fontdb's CSS matcher (`Database::query`) for the family, stretch, style and
weight, and moves that face to the front of the match list. The first pass
ignored it. Two files differ for this change:

- `src/font/system.rs`: `FontMatchKey` gets a last field, `css_match`, set
  on the query's face. It follows the unique `id`, so the derived order of
  the keys is unchanged.
- `src/font/fallback/mod.rs`: `default_font_match_key` keeps its first
  pass. When it finds no key of the family, it takes the list's first key if
  that is the query's face and belongs to the family.

What does not change:

- The face is opened at the asked weight, as before: a static face ignores
  it, a variable face is instanced at it, clamped to its axis. Under
  cosmic-text's Advanced shaping (every `TextShaping` but `Basic`),
  characters the family lacks fall back as before, at the asked weight: a
  bold Plex label's `⌘` draws in `.SF NS` instanced at 700.
- A face at the asked weight, or a variable face whose axis covers it, wins
  first, as before. The patch's CSS order applies only when the family has
  no such face. The first pass ranks weight above style and stretch, where
  CSS checks stretch, then style, then weight: in a family of Regular,
  Italic and Bold (macOS's Didot), bold italic draws Bold with a synthetic
  slant, where CSS picks Italic; a condensed face at the asked weight also
  beats a normal-width face of the family. This predates the patch and stays
  until KUI synthesizes bold (F-306); F-714 holds the order question.
- A family no face names has no query face, so it falls back exactly as
  before.
- No scan is added. The query ran already, once per match list (cosmic-text
  caches the list per attrs), and the new step reads one key, only when the
  first pass found none. A shape-cache hit runs none of this.
- The generic monospace family takes the same key, so its nearest face is
  tried before another monospace family's face at the asked weight. KUI
  reached that path only through upstream's basic-shaping fallback, which
  F-713 (below) replaces, so KUI no longer reaches it.
- Not covered by a test, read only: that monospace path; a nearest face that
  is variable with an axis that misses the asked weight (instanced at the
  axis end); a family of two or more static weights, neither asked (fontdb's
  CSS order picks among them).

Under Basic shaping (`TextShaping::Basic`, which
`TextStyle::disable_ligatures()` sets), upstream's `shape_skip` took one
font for the run and tried one more only for a named family with a glyph
missing: the generic sans-serif (or monospace) family's face. With F-688
alone, a bold run in a family that lacks bold drew in that family's nearest
face, where the whole run drew in `.SF NS` before, so a character that face
lacked was a missing glyph (tofu) unless the one extra font had it. F-713
(below) gives Basic shaping the full fallback walk.

What KUI sees: `.bold()` on a family with no bold face and no covering axis
draws the family's nearest face, not `.SF NS` Bold, until KUI synthesizes
bold (F-306). Prewarm resolves a style's face the same way, so a numeric
table and decoration metrics are read from the family's face. Styles on the
curated host fonts with no app family are unaffected unless the host has
Open Sans installed: the generic sans-serif family (cosmic-text's "Open
Sans") names no kept face, so they fall back to `.SF NS` as before. With
Open Sans installed, they drew Open Sans at the weights it ships and now
draw its nearest face at the others. kui-text's `src/nearest_weight.rs` tests
the change (the cases with `.SF NS` or Didot run on macOS).

## The change (F-713): Basic shaping walks the fallback list

Upstream's Basic shaping (`shape_skip`, `src/shape.rs`) maps each character
to a glyph of the run's face and, for a named family only, looks the missing
characters up in one more face: the generic sans-serif or monospace family's
(PR 498). A generic family gets no second face, and when the app's default
family is the generic family, the second face is the run's own family again.
A character neither face has draws as the missing glyph (tofu): a
ligature-free IBM Plex Sans label's `⌘`, at 400 and, since F-688, at 700.
Advanced shaping (`shape_run`) walks a list instead: the family's face, the
run's scripts' fallback families, the common families, then every face, each
next face tried for the clusters still missing.

One file differs for this change, `src/shape.rs`:

- `shape_skip` builds the run's fallback iterator as `shape_run` does (the
  run's scripts, the run's text, `[&attrs.family]`) and, while a character
  is missing, takes the next face and looks the missing characters up in its
  character map. A face is opened at the asked weight; the glyph keeps the
  asked weight and the attrs' flags (a synthesized italic if the face is
  upright), as upstream's one extra face did.
- A tab and a hidden character start no walk. A tab maps as a space
  (`shape_skip_glyphs`), as Advanced shaping shapes it and the tab stops in
  `ShapeLine::build` assume. One of harfrust's default-ignorables (a subset
  of Unicode's `Default_Ignorable_Code_Point`: a direction mark, a word
  joiner, a variation selector; like HarfBuzz, harfrust keeps the Hangul
  fillers, U+180F and U+1BCA0-1BCA3 as glyphs) the run's face lacks takes
  the face's space glyph and no advance but the letter spacing
  (`is_default_ignorable`), as harfrust hides it. Other control characters
  walk, as under Advanced shaping.
- The generic-family step and its `get_font_matches` query are gone, and so
  is the `Family` import it used. The `Shaping::Basic` doc says the walk.

What changes: a character the run's face lacks draws from the face Advanced
shaping would draw it from, with the same flags (kui-text's
`src/basic_fallback.rs` compares the two, character by character, on
thirteen strings in four libraries, at 400 and 700, upright and italic),
except where harfrust's normalizer keeps a character the face lacks in the
run's face, which Basic shaping, one character at a time, cannot: a
precomposed letter Advanced shaping decomposes into a base and a mark the
face has draws whole from another face under Basic. (A missing space
character and U+2011 walked too, until F-740, below.) A cluster of several characters
(a variation selector, a ZWJ emoji sequence, a skin tone, a flag, a keycap)
draws one glyph per character under Basic shaping, where Advanced shaping
draws the cluster from the first face that has all of it. A
default-ignorable character the face has draws as that face's glyph under
Basic shaping (a soft hyphen draws as a hyphen); harfrust hides it. A named
monospaced family's missing character no longer tries the generic monospace
family's face first; it walks the lists Advanced shaping walks, as it does
under Advanced shaping. Basic shaping now looks up one match list per run,
the run's own, so kui-text's match ledger counts its scans exactly
(`src/match_ledger.rs`).

What it costs: shape time only, on a shape miss. A run with no missing
character pays one pass over its characters for their scripts (Advanced
shaping's own) and the fallback iterator's `Fallbacks::extend`: a `reserve`
on the family list and one hash lookup per script found, and the first time
a script is seen, an insert that can grow the map and the list. A
default-ignorable character the face lacks reads the face's character map
once for its space glyph. A run with a missing character opens and
reads the character map of each face down the list until every character is
found or the list ends; a character no face has walks every face, as under
Advanced shaping, and the walk's last stage (every face) reads again the
faces the earlier stages tried (upstream's own TODO in
`src/font/fallback/mod.rs`). A run asking for `Family::Monospace` pays more
on its first face: without cosmic-text's `monospace_fallback` feature, which
KUI's build leaves off, the iterator counts every character unsupported, so
it scans every match key and opens every monospaced face (Advanced shaping
pays the same; KUI never asks for `Family::Monospace`). KUI's product code
shapes nothing with Basic shaping today.

## The change (F-740): Basic shaping's advances and stand-ins

Upstream's Basic shaping reads each glyph's advance, and the run's ascent
and descent, from swash at the face's default instance
(`glyph_metrics(&[])`, `metrics(&[])`), while Advanced shaping shapes at the
instance the face was opened at: the asked `wght`, clamped to the axis, the
instance F-712's glyph keys draw. A bold ligature-free label in a variable
face (`.SF NS`) drew 700 outlines on 400 advances, in the run's face and in
every face the walk took. And a space character or U+2011 the face lacks,
which harfrust's normalizer draws in the face, walked (F-713, above).

Two files differ for this change, `src/font/mod.rs` and `src/shape.rs`:

- `Font::advances` (new, `pub(crate)`) reads a glyph's advance as harfrust
  does, through read-fonts: the `hmtx` advance, plus, when the instance is
  not the default one, the `HVAR` delta (read-fonts' reader, the one
  harfrust uses, computes it in whole units); Basic shaping divides it by
  the units per em, as Advanced shaping divides harfrust's. Ascent and
  descent come from `Font::metrics()`, the instance's, as Advanced shaping
  reads them. Swash's glyph metrics are no longer read: they walked
  `HVAR`'s item variation store for every glyph, even at the default
  instance.
- `font::stand_in` gives a character the face lacks harfrust's stand-in: a
  space character in harfrust's `space_fallback` set (U+00A0, U+2000-200A,
  U+202F, U+205F, U+3000) takes the face's space glyph at harfrust's width
  for it (`_hb_ot_shape_fallback_spaces`: a fraction of the em, a digit's
  or a full stop's advance, half the space's, or the space's own), EN QUAD
  and EM QUAD first try EN SPACE's and EM SPACE's glyph (their canonical
  decompositions), and U+2011 takes U+2010's glyph. Without the stand-in's
  glyph the character walks, as under Advanced shaping.
- `basic_glyph` maps a character alike for the run's face and for each face
  the walk takes (a tab as a space, then the face's glyph, then the
  stand-in), as a glyph and a `font::Width` rule, so a face the walk tries
  reads its advances only once it has a character the walk looks for.

What changes: on the strings kui-text's `src/basic_fallback.rs` compares,
Basic shaping draws the glyphs Advanced shaping draws, with their advances,
ascent and descent to the bit: every printable ASCII character alone and
two kern-free words, in Tuffy, IBM Plex Sans, `.SF NS` and Apple SD Gothic
Neo at eleven weights from 100 to 900; the stand-ins at 400 and 700; `⌘`
walked to `.SF NS` at 400 and 700; U+2011 walked to a face whose stand-in
draws it. A static face's advances move by at most one bit (Basic shaping
multiplied by the reciprocal of the units per em); its ascent and descent
now come from the reading Advanced shaping uses, which swash's
default-instance values already equal on the faces compared. At another
instance the two readings are the same code, so ascent and descent agree
by construction: no face compared varies them with weight, so no test
shows it. Not compared either: a stand-in whose width reads a glyph's
advance at a variable face's other instances, and a weight asked past an
axis end. Still different, besides kerning, every other GSUB or GPOS
feature and AAT `morx` and `kerx`: AAT `trak` tracking (harfrust adds a
face's track-0 value at its 12 pt fallback size to each grapheme's first
glyph when the face has `trak` and `STAT`: 0 in `.SF NS`, which is why it
compares equal, +92 units of 2048 in `.SF NS Rounded`), and the clusters
F-713 names: a singleton canonical decomposition other than the two quads'
(KELVIN SIGN to `K`, OHM SIGN to `Ω`, U+037E to `;`, U+0387 to `·`, a CJK
compatibility ideograph to its unified one) draws the face's glyph for it
under Advanced shaping and walks under Basic; a combining mark alone takes
no advance under Advanced shaping (harfrust zeroes a mark's width by its
`GDEF` class) and its `hmtx` advance under Basic; a mirrored character in
a right-to-left run (a parenthesis) is swapped for its mirror by harfrust
when the face has the mirror's glyph (else through `rtlm`), and drawn as
is under Basic; and a variable face with no `HVAR` table (on macOS, Skia
at every asked weight, and `.ThonburiUI`) varies its advances through
`gvar`'s phantom points, which harfrust reads and Basic shaping does not.

What it costs, per run and per face that draws (the run's, and each face
the walk takes a character from): one table directory read and the
`hhea` and `hmtx` lookups, and at an instance other than the default one
the `HVAR` header; per glyph, one `hmtx` read, and away from the default
instance one `HVAR` delta. Upstream built swash's metrics and glyph metrics
for the run's face and for every face the walk tried, and swash walked
`HVAR`'s store per glyph at every instance, so the default instance and
the walk cost less than before. A missing space character reads its
stand-in's glyphs from the character map (at most twelve lookups, for
FIGURE SPACE in a face with no digits). Nothing allocates. Measured
against the patch before it (the A/B timing check, 106 rows):
`core/layout_text_tofu_basic_resize_1k`, whose Basic shapes walk the host's
faces, fell from 19.7 M to 11.5 M instructions a frame (-41.7 %, 908 to
646 µs), the static-face resize rows -0.09 to -0.11 %, and every other row
moved under 0.01 %. That row's faces (IBM Plex Sans Regular, Apple
Symbols) are static, so it reads no `HVAR`: the gain is the lazy per-face
read and swash's metrics dropped, and the per-glyph `HVAR` delta at an
instance other than the default one is not priced yet.

## The change (F-772): no colour bitmap source

cosmic-text's own rasterizer (`swash_image`, `src/swash.rs`) asks swash for
a glyph's colour outline, then its colour bitmap (`Source::ColorBitmap`,
best-fit strike), then its outline. swash's colour bitmap reader trusts a
font's sbix, CBLC and CBDT data: a malformed table can make it allocate
what a PNG header names, panic, or search an index that never ends. KUI
reads and decodes colour bitmaps itself (kui-text's `color_glyph.rs` and
`color_png.rs`) and asks swash for none, so this copy does not either: the
`Source::ColorBitmap` entry, and the `StrikeWith` import only it used, are
gone. kui-text's product code never calls `swash_image`; only its tests
reach it, and a bitmap-only glyph there now draws its outline, or nothing.

One file differs for this change, `src/swash.rs`.

## The change (F-788): no bidi algorithm for a left-to-right line

`ShapeLine::build` (`src/shape.rs`) ran `unicode_bidi::BidiInfo::new` on
every line it shaped: a class lookup a character, class and level tables
the length of the line in bytes and the paragraph split, then
`adjust_levels`' own table and a walk of it, before cutting the line into
spans of equal level. (BidiInfo already skips the level rules for a
paragraph with no right-to-left or explicit character.) For such a line
all of that finds one paragraph at level 0, so the line is one span; a
profile of KUI's text resize rows put BidiInfo at 6.7-11.7 % of the
samples.

The copy adds `bidi_ltr_only(line)` (public, re-exported at the crate
root): true when no character is of class R, AL or AN, an explicit
embedding, override or isolate (LRE, LRO, RLE, RLO, PDF, LRI, RLI, FSI,
PDI) or a paragraph separator (B). ASCII is read byte by byte (its class-B
characters are LF, CR and U+001C-U+001E); other text a character at a time
through `unicode_bidi::bidi_class`. When it holds, `build` shapes the line
as one span over all of it, left-to-right at level 0, the arguments the bidi
path passed; an empty line still has no span. Otherwise the bidi path runs
as before, moved unchanged into `ShapeLine::build_bidi`. kui-text's
`tests/bidi_ltr_only.rs` holds the check to BidiInfo: every Unicode scalar
value it passes, alone and among letters, figures, spaces and punctuation,
and every sequence of up to four characters of the classes it passes, is
one left-to-right paragraph with every resolved level 0.

One file differs for this change, `src/shape.rs`.

## Checking the copy

To check the tree against the registry:
`diff -r ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/cosmic-text-0.19.0 vendor/cosmic-text`
lists only `.cargo-ok`, the three folders left out, this file and the five
files the changes name: `src/shape.rs`, `src/font/mod.rs`,
`src/font/system.rs`, `src/font/fallback/mod.rs` and `src/swash.rs`.

## When to remove it

Delete `vendor/cosmic-text` and its `[patch.crates-io]` entry when a
cosmic-text release ships an equivalent of F-321, F-688, F-713 and F-740,
or of the first two once KUI stops using Basic shaping. F-772's change needs no
release: it only keeps swash's colour bitmap reader out of a path kui-text
never takes outside its tests, and kui-text's source guard keeps that so
(its `no_crate_rasters_through_cosmic_text` scan). Nor does F-788's: it is a
speed-up only, so a release without it shapes the same spans at BidiInfo's
cost (read the text resize rows before and after), and
`tests/bidi_ltr_only.rs` goes with the copy (it names `bidi_ltr_only`).
For F-713: Basic shaping
walks the fallback list for a missing character; kui-text's
`basic_fallback` tests must still pass on the release. For F-740: Basic
shaping draws Advanced shaping's advances at the face's instance and
harfrust's stand-ins; the same tests cover it. For F-688: the
asked family's nearest face wins over a fallback family (issue 241, PR 551);
kui-text's `nearest_weight` tests must still pass on the release. For F-321:
the font system's owner can size the plan cache (or it keeps enough plans)
and count the plans it builds (issue 556; the request as filed is in
`docs/v2/upstream/cosmic-text-shape-plan-limit.md`). Then:
1. `cargo update -p cosmic-text` to that release;
2. point kui-text's `FontLibrary::font_system`, `TextEngine::shape_plans_built`,
   the tests in `src/engine.rs` that set a limit (`set_shape_plan_limit`) and
   `tests/shape_plan_memory.rs` at the released API, and delete
   `tests/vendored_cosmic_text.rs` and, in
   `tests/colour_bitmap_guard.rs`,
   `the_vendored_cosmic_text_asks_swash_for_no_colour_bitmap` and the
   vendored half of `the_scans_find_a_name_in_product_source` (both read
   `vendor/cosmic-text/src`);
3. run `a_four_face_frame_builds_no_shape_plan` and
   `the_plan_limit_is_kept_exactly`, which must still pass (the second's
   unsized case holds only while the release's default stays 6).
