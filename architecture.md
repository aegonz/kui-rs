# KUI Architecture

A map of the workspace's crates. Each crate's `lib.rs` doc comment says what
it holds and why. Where this page and the code disagree, the code is right.

## Crates

From the bottom up. "Uses" names the KUI crates each one depends on.

| Crate | What it holds | Uses |
|---|---|---|
| `kui-types` | Plain values: geometry, colour and the frame-path thread mark. | nothing |
| `kui-locale` | Numbers in the user's locale: `Fixed`, the exact decimal every amount is held in. std only. | nothing |
| `kui-sync` | Locks for data a UI thread shares with lower-priority threads: on Apple targets an `os_unfair_lock`, whose blocked waiter lends the holder its priority; elsewhere std's `Mutex`, which lends none yet. No dependency. | nothing |
| `kui-records` | The data between the UI core and the renderer: draw records in the GPU's byte layout, colour words, handles, property rows and the frame delta. | types |
| `kui-icons` | The icon set: a subset of Phosphor Icons (MIT, see `THIRD-PARTY.md`) in three weights, with a constant per icon. Theme crates and apps name icons by these constants; the widgets do not use it. | types |
| `kui-text` | The text engine: the font library, shaping and line layout through cosmic-text, a per-thread engine with its shape cache, the icon tables, and glyph rasterization. | types |
| `kui-frame` | When a window makes a frame: the frame scheduler, the demand vocabulary, the activity policy and the vsync sources. | nothing |
| `kui-host` | The window host, which names nothing of a UI core: input vocabulary, OS services, the Metal layer, GPU completion and frame-timing records. | frame, types |
| `kui-render` | The renderer: records drawn by vertex pulling from persistently mapped GPU slabs into a retained target. | records, types |
| `kui-core` | The UI core: state cells, the inbox, the node table and handles, with each frame's work in proportion to what changed. | locale, records, sync, text, types |
| `kui-data` | The data worker: sorts, filters and totals a large row set on its own thread, and hands the UI an order and its inverse. Off by default in `kui` (feature `data`). | core, sync |
| `kui-widgets` | The component layer: the view builder and its containers, then the widgets, the theme and the elements. | core, records, text, types |
| `kui-dashboard` | A snap grid of tiles: the grid model, its whole-pixel geometry and the tiles' state. | core, records, widgets |
| `kui-theme-rubber` | Soft Rubber feel, Dark Titanium scheme and Persimmon palette. | core, widgets |
| `kui-theme-trough` | CNC Trough feel, Ceramic Field light scheme and multi-accent palettes. | core, widgets |
| `kui-app` | The core in a window: the window's phases on the host's loop, the runner that opens it on screen, and the headless harness (feature `testing`). | core, frame, host, records, render, text, time, types, counters |
| `kui-tokio` | Async work beside the UI: tokio tasks that feed a window's inboxes, and an outbox the UI sends to them through without waiting. | core, types |
| `kui-audio` | Platform-free audio cues: a lock-free command ring, a state machine and a 32-voice mixer, with CoreAudio output. | frame, types |
| `kui-time` | Clock time: a zone's UTC offset cached between its transitions (Jiff's bundled tz database). | nothing |
| `kui` | The one crate an app imports: a curated prelude and the surface a body is written in. | app, core, dashboard, records, text, types, widgets; audio, data, theme-rubber, time, tokio by feature |
| `kui-reference` | The reference app: what an app built on `kui` alone looks like. | kui |
| `kui-proofs` | Self-driving on-screen window proofs and galleries (`motion_gallery`, `theme_switch`). | app and most crates above |
| `kui-bundle` | `cargo kui-bundle`: packages a program as an ad hoc signed macOS `.app` for development and tests. | nothing |

Measurement and checks:

| Crate | What it holds |
|---|---|
| `kui-counters` | Instructions retired, and allocations by thread, region and process. Uses nothing. |
| `kui-oracle` | The pixel oracle: draw records rasterized on the CPU by tiny-skia, to judge the renderer's frames against. |
| `kui-render-bench` | Fixed headless scenes, with timing and allocation counts, for the renderer. |
| `kui-perf-schema` | The versioned documents of the timing check: its committed baseline and the allocation totals the benches print. |
| `kui-perfcheck` | `cargo perfcheck`, the local performance regression gate. |

`vendor/` holds patched third-party packages (see `THIRD-PARTY.md`). They are
not workspace members.

## Threads and one frame

- **The main thread** runs the AppKit event loop: windows, menus, input
  method and OS services. It hands each window's events to that window's
  frame thread.
- **Each window's frame thread** (`kui-ui-<window id>`) runs the window's
  phases: input, the cells' writes, the rebuild of the nodes those writes
  reach, layout, and the frame delta in `kui-records`' byte layout. It then
  applies the delta to persistently mapped GPU slabs, encodes the damaged
  parts of a retained target by vertex pulling, and presents. Between frames
  it parks.
- **The display link** (`NSView.displayLink`, macOS 14) wakes the frame
  thread for the refresh a frame must land on. Every present waits for
  vsync. When nothing changes, no frame is built and the link stops.
- **Helpers:** a glyph rasterization worker (`kui-raster`), the host worker
  (`kui-host-worker`) for OS requests that may block, started by the first
  one, the tokio runtime behind `kui-tokio`, and CoreAudio's IO thread for
  `kui-audio`.

## Where the design is written

The design log (the charter, the ADRs and the plan) is kept privately. Code
comments cite it by ID, for example `ADR-048` (the core's work in proportion
to change), `ADR-047` (the native-rate frame contract) or `F-205` (a tracked
finding). The code and its tests are the public record of each decision.

The v1 framework that v2 replaces is the first commit of this repository's
history.
