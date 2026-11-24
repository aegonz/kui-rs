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
  never reach it, and the floor's fmt step skips `vendor/`
  (`scripts/v2-floor-check.sh`).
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
  size or count them, so no upgrade replaces this patch yet.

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

The plain copy and the patch are separate commits, so `git show` of the
second one is exactly KUI's change. To check the tree against the registry:
`diff -r ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/cosmic-text-0.19.0 vendor/cosmic-text`
lists only `.cargo-ok`, the three folders left out, this file and the two
files above.

## When to remove it

Delete `vendor/cosmic-text` and its `[patch.crates-io]` entry when a
cosmic-text release ships an equivalent: the font system's owner can size the
plan cache (or it keeps enough plans) and count the plans it builds (issue
556; the request as filed is in
`docs/v2/upstream/cosmic-text-shape-plan-limit.md`). Then:
1. `cargo update -p cosmic-text` to that release;
2. point kui-text's `FontLibrary::font_system`, `TextEngine::shape_plans_built`,
   the tests in `src/engine.rs` that set a limit (`set_shape_plan_limit`) and
   `tests/shape_plan_memory.rs` at the released API, and delete
   `tests/vendored_cosmic_text.rs`;
3. run `a_four_face_frame_builds_no_shape_plan` and
   `the_plan_limit_is_kept_exactly`, which must still pass (the second's
   unsized case holds only while the release's default stays 6).
