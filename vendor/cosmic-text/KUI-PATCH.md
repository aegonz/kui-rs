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
built and matched exactly as before, and the lookup still scans the plans
held, which are only the ones built. kui-text sets the limit to
`SHAPE_PLAN_CACHE_LIMIT` on every font system it shapes with
(`FontLibrary::font_system`).

The plain copy and the patch are separate commits, so `git show` of the
second one is exactly KUI's change. To check the tree against the registry:
`diff -r ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/cosmic-text-0.19.0 vendor/cosmic-text`
lists only `.cargo-ok`, the three folders left out, this file and the two
files above.

## When to remove it

Delete `vendor/cosmic-text` and its `[patch.crates-io]` entry when a
cosmic-text release lets the font system's owner size the plan cache (or keeps
enough plans) and counts the plans it builds. The upstream request is drafted
in `docs/v2/upstream/cosmic-text-shape-plan-limit.md`. Then point kui-text's
`FontLibrary::font_system` and `TextEngine::shape_plans_built` at the
released API and run `a_four_face_frame_builds_no_shape_plan`, which must
still pass.
