# KUI Architecture

A map of the workspace's crates. Each crate's `lib.rs` doc says what it
holds; the design, its decisions and the plan are in the wiki (below).
Where the two disagree, the code is right.

## Crates

From the bottom up. "Uses" names the KUI crates each one depends on.

| Crate | What it holds | Uses |
|---|---|---|
| `kui-types` | Plain values: geometry, colour and the frame-path thread mark. | nothing |
| `kui-locale` | Numbers in the user's locale: `Fixed`, the exact decimal every amount is held in. std only. | nothing |
| `kui-records` | The data between the app thread and the drawing thread: draw records in the GPU's byte layout, colour words, handles, property rows and the frame delta. | types |
| `kui-text` | The text engine: the font library, shaping and line layout through cosmic-text, a per-thread engine with its shape cache, and glyph rasterization. | types |
| `kui-frame` | When a window makes a frame: the frame scheduler, the demand vocabulary, the activity policy and the vsync sources. | nothing |
| `kui-host` | The window host, which names nothing of a UI core: input vocabulary, OS services, the Metal layer, GPU completion and frame-timing records. | frame, types |
| `kui-render` | The renderer: records drawn by vertex pulling from persistently mapped GPU slabs into a retained target. | records |
| `kui-core` | The UI core: state cells, the inbox, the node table and handles, with each frame's work in proportion to what changed. | locale, records, text, types |
| `kui-app` | The core in a window: the window's phases on the host's loop, the runner that opens it on screen, and the headless harness (feature `testing`). | core, frame, host, records, render, text, types, counters |
| `kui` | The one crate an app imports: a curated prelude and the surface a body is written in. | app, core, records, text, types |
| `kui-reference` | The reference app: what an app built on `kui` alone looks like. | kui |

Measurement and checks:

| Crate | What it holds |
|---|---|
| `kui-counters` | Instructions retired, and allocations by thread, region and process. Uses nothing. |
| `kui-oracle` | The pixel oracle: draw records rasterized on the CPU by tiny-skia, to judge the renderer's frames against. |
| `kui-render-bench` | Fixed headless scenes, with timing and allocation counts, for the renderer. |
| `kui-perf-schema` | The versioned documents of the timing check: its committed baseline and the allocation totals the benches print. |
| `kui-perfcheck` | `cargo perfcheck`, the local performance regression gate. |

`vendor/` holds patched third-party packages. They are not workspace
members.

## Where the design is written

In the project's private design wiki:

- `kui-v2-charter.md`: the target architecture and its principles.
- `adr/adr-048-kui-v2-core-work-proportional-to-change.md`: the core's
  design.
- `adr/adr-049-kui-core-rewrite-new-crates-plan-of-record.md`: why the core
  is these crates, and the plan of record.
- `adr/adr-047-120hz-frame-contract.md` and `kui-120hz-frame-budget.md`: the
  native-rate frame contract and its budget.
- ADR-050 to ADR-055 in `adr/`: the frame planned from the GPU's end, the
  platform floor, rendering reservations, the live-chart data path and the
  theme.
- `v2-app-live-data-pattern.md` and `v2-chart-rendering-and-effects.md`: how
  an app on this core handles live data and charts.

Most other pages there describe the old core (`View`, `Element`,
`ViewContainer`, `DirtyRegistry`), deleted on 2026-11-19. Read them as
history: the tag `old-core-last` keeps the last tree that held it.
