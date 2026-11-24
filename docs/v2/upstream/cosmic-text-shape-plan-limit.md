# Draft: let the font system's owner size the shape-plan cache

Target: cosmic-text (seen on 0.19.0). Status: draft for the owner to file,
after checking the tracker for an existing issue or PR.

## Summary

`ShapeBuffer` keeps harfrust shape plans in a first-in, first-out list of
`NUM_SHAPE_PLANS = 6` (`src/shape.rs`). A plan is keyed by face, script,
direction, features and language, so one face that draws both words of
letters and words of only figures and punctuation (prices, times) uses two
plans. An app that shapes in four faces each frame (a terminal's regular,
bold, italic and monospace, say) needs eight. They cycle through six slots,
so each plan is evicted before its next use, and every shape rebuilds the
plan it needs: `ShapePlan::new` runs on every word's first lookup, every
frame. The cache is private, so the app cannot size it or see it happen.

## Proposal

Two methods on `FontSystem`:

```rust
/// Keep up to `limit` shape plans (at least one) instead of 6. Past the
/// limit the earliest plan is dropped and rebuilt on its next use.
pub fn set_shape_plan_limit(&mut self, limit: usize);

/// The shape plans this font system has built, one per plan-cache miss.
pub fn shape_plans_built(&self) -> u64;
```

The default stays 6, so nothing changes for existing callers. The count lets
an app test that its steady frames build no plan. The cache holds only the
plans built, so a higher limit costs memory only for plans an app uses, and
the lookup scans those.

## Measured

Each frame shapes one new line of letters and figures (`AAPL 180.00 +1.0%`)
per style, after a sample was shaped in each. Instructions retired by the
shaping thread per frame, fewest of seven rounds of 2,000 frames, release
build, macOS on Apple Silicon:

| scene | plans | limit 6 | limit 64 |
|---|---|---|---|
| Tuffy, Tuffy with tabular figures, IBM Plex Sans, Plex italic | 8 | 8 built, 517,290 instructions | 0 built, 344,080 |
| SF and Menlo, each regular and bold | 6 | 0 built, 459,664 | 0 built, 459,766 |
| the same plus SF with tabular figures | 8 | 8 built, 763,929 | 0 built, 572,009 |

A rebuilt plan costs about 22,000-24,000 instructions, so a frame that
cycles eight plans through six slots pays 170,000-190,000 more (a third of
the first scene's text work). Variable weights of one face shared their plans
in these runs.

A patch of about 40 lines (two fields and two methods on `ShapeBuffer`, the
two `FontSystem` methods above, and `shape_fallback` evicting against the
field instead of the constant) is in KUI's tree at
`vendor/cosmic-text` (`KUI-PATCH.md`).
