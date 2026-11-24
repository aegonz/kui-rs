# Shape-plan cache: let the FontSystem's owner set its size

Target: cosmic-text (seen on 0.19.0 and on main as of 2026-11-23). Status: filed as https://github.com/pop-os/cosmic-text/issues/556 on 2026-11-23, after a search of the tracker found no request about the plan cache's size. The body as filed follows. KUI carries the patch in `vendor/cosmic-text` (`KUI-PATCH.md`) until upstream ships an equivalent.

## Summary

`ShapeBuffer` keeps harfrust shape plans in a first-in, first-out list of `NUM_SHAPE_PLANS = 6` (`src/shape.rs`). A plan is keyed by face, script, direction, features and language, so one face that draws both words of letters and words of only figures and punctuation (prices, times) uses two plans. An app that shapes in four such faces or feature sets every frame needs eight.

With 7-8 plans used in rotation, first-in, first-out eviction drops each plan just before it is needed again, so every lookup misses and `ShapePlan::new` runs on every word's first lookup, every frame. The cache is private to `FontSystem`, so an app can neither size it nor see the rebuilds.

## Proposal

Two methods on `FontSystem`:

```rust
/// Keep up to `limit` shape plans (at least one) instead of 6. Past the
/// limit the earliest plan is dropped and rebuilt on its next use.
pub fn set_shape_plan_limit(&mut self, limit: usize);

/// The shape plans this font system has built, one per plan-cache miss.
pub fn shape_plans_built(&self) -> u64;
```

The default stays 6, so existing callers see no change. The count lets an app test that its steady frames build no plan. The cache holds only the plans that were built, so a higher limit costs memory only for plans an app actually uses, and lookups scan only those.

A configurable limit fixes the rotation case. Least-recently-used order would soften it at the default size when some styles are used more often than others, though a strict rotation through more plans than slots misses under LRU too.

## Measured

Each frame shapes one new line of letters and figures (`AAPL 180.00 +1.0%`) per style, after a sample was shaped in each. The table counts instructions retired by the shaping thread per frame: the fewest of seven rounds of 2,000 frames, release build, macOS on Apple Silicon.

| scene | plans | limit 6 | limit 64 |
|---|---|---|---|
| Tuffy, Tuffy with tabular figures, IBM Plex Sans, Plex italic | 8 | 8 built, 517,290 instructions | 0 built, 344,080 |
| SF and Menlo, each regular and bold | 6 | 0 built, 459,664 | 0 built, 459,766 |
| the same plus SF with tabular figures | 8 | 8 built, 763,929 | 0 built, 572,009 |

- **Cost of a rebuild:** a rebuilt plan costs about 22,000-24,000 instructions. A frame that cycles eight plans through six slots pays 170,000-190,000 more, a third of the first scene's text work.
- **Variable weights:** the weights of one variable face shared their plans in these runs.
- **Memory:** a kept plan holds about 0.8-1 KB (809 B in the bundled faces above, 969 B in SF and Menlo, measured with a counting allocator). 64 plans are about 50-60 KiB per font system.

## Patch

We carry a patch of about 40 lines that does this. It adds the two fields and two accessors on `ShapeBuffer`, plus the two `FontSystem` methods above, and makes `shape_fallback` count each plan it builds and evict against the field instead of the constant. Happy to open it as a PR if that suits you better.
