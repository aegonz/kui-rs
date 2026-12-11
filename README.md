<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo-light.svg" alt="KUI" width="300">
  </picture>
</p>

<p align="center"><b>A native GPU UI framework for Rust, built around one rule: every frame on time, and no frame without a reason.</b></p>

<p align="center">
  <img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-1f222a?style=flat-square">
  <img alt="Rust 1.96" src="https://img.shields.io/badge/rust-1.96-1f222a?style=flat-square">
  <img alt="macOS 14+ on Apple Silicon" src="https://img.shields.io/badge/macOS-14%2B%20Apple%20Silicon-1f222a?style=flat-square">
  <img alt="Status: pre-1.0, v2 rewrite in progress" src="https://img.shields.io/badge/status-pre--1.0-ff551a?style=flat-square">
</p>

<p align="center">
  <img src="docs/assets/showcase.gif" width="800" alt="KUI's theme showcase: the accent cross-fades from persimmon through glacier, plum and cyan, then the whole window fades to the light Ceramic Field scheme and back to Dark Titanium">
</p>
<p align="center"><sub>The theme showcase (<code>theme_switch --showcase</code>): palette and scheme cross-fades. Recorded at 30 fps; the window itself ran at the display's 120 Hz.</sub></p>

**Status:** pre-release toward 1.0. See [Releases](https://github.com/aegonz/kui-rs/releases) and [CHANGELOG.md](CHANGELOG.md).

KUI draws native desktop apps on the GPU with [wgpu](https://wgpu.rs) on Metal.
You describe the screen in plain Rust: state cells, a view builder, widgets.
KUI does the rest: layout, text, motion, input and the frame loop, down to
when each frame reaches the glass.

It targets apps that stay open all day and update constantly, such as
dashboards, consoles and monitoring tools. Those apps need frames that are
always on time, and they should cost nothing while nothing changes.

## The frame contract

These four rules are what KUI is for. Each one is checked by code in this
repository, not just promised.

| Rule | What it means | Where it is enforced |
|---|---|---|
| **Native refresh rate** | Frames follow the display's own refresh: 120 Hz on a ProMotion panel, 165 Hz on a fast external monitor. Every display has its own clock. | `kui-frame`'s vsync sources, driven by `NSView.displayLink` |
| **Frames never tear** | Every present is synchronized to vsync. Latency comes from presenting later in the frame, never from tearing. | [`kui-app/tests/never_tear.rs`](crates/kui-app/tests/never_tear.rs) rejects any non-vsync present mode in the code |
| **Idle renders nothing** | With nothing to animate and no input, KUI builds no frames and wakes no threads. Occluded windows pause. | [`kui-frame/tests/activity_policy.rs`](crates/kui-frame/tests/activity_policy.rs) and the scheduler's demand vocabulary |
| **Zero allocations on steady frames** | Hovering, scrolling a 1,000-row list, typing and resizing allocate nothing once warm. | [`kui-reference/tests/allocations.rs`](crates/kui-reference/tests/allocations.rs), using a counting global allocator |

The work for each frame is proportional to what changed. KUI does not diff
the whole tree: state cells mark exactly the nodes they feed.

## How KUI compares

Every UI toolkit picks what to optimise. Most pick portability, a simple
programming model or a large ecosystem, and for most apps those are the
right choices. KUI picks frame timing for apps that stay open all day and
update constantly, and it pays for that elsewhere. This compares designs,
not speed: the repository holds no benchmarks against other frameworks.

### Frame timing is owned end to end

**The usual approach.** A typical winit and wgpu loop redraws when the
window asks and presents into a vsync'd queue a few frames deep. Web-stack
apps (Electron, Tauri) hand timing to the browser engine. Both are portable
and simple, but a finished frame can wait in the queue before it is shown.

**What KUI does.** Each window runs its frames on its own thread, paced by
the display link. The swapchain holds one frame in flight, a missed refresh
is skipped rather than queued, and the present is placed late in the
refresh, planned from the times earlier frames reached the glass. Every
present still waits for vsync.

**What it costs.** The pacer is built on macOS and Metal, with a
[small patch to wgpu](#patched-dependencies-and-upstream-work), so each new platform needs its own. There is no tearing mode for
people who want one.

### Work follows what changed

**The usual approach.** Immediate-mode GUIs (egui, Dear ImGui) run the whole
UI code on every repaint. Elm-style toolkits (iced) rebuild a description of
the view after an update and diff it. Both keep app code short and make
stale UI hard to write.

**What KUI does.** State lives in typed cells. A read records which node
depends on which cell, so a write marks only those nodes, and writing an
equal value marks nothing. The renderer keeps the last picture and redraws
only the damaged rectangles.

**What it costs.** More machinery and more ceremony: you declare state up
front and pass a marks handle to each write. Each window also keeps a
retained texture and composites it onto the screen for every frame.

### Idle costs nothing

**The usual approach.** Game-style loops draw every refresh, which is the
simplest way to stay smooth. Reactive toolkits sleep until an event arrives.

**What KUI does.** The scheduler produces a frame only when something asked
for one, and after two idle refreshes it stops the display link. Animations
stop when they settle, and a covered or minimised window draws no frames.

**What it costs.** Everything that moves must register its demand with the
scheduler. A plain "redraw every frame" loop is not on offer.

### Steady frames do not allocate

**The usual approach.** Garbage-collected runtimes (Flutter on Dart,
JavaScript in a webview) make allocation cheap and productive and collect
later. Most pauses are short, but their timing belongs to the collector.

**What KUI does.** There is no collector. Draw records are written in the
GPU's byte layout into buffers that stay mapped, so a warm frame has nothing
to allocate. A test with a counting allocator fails if hovering, scrolling,
typing known text or resizing allocates in KUI's code or the app's.

**What it costs.** Buffers are reserved ahead, and fixed-capacity types such
as `InlineText<32>` show up in the API. The first frame that shows new text
still allocates. wgpu's own allocations are counted separately, not held to
zero. The mapped-buffer path exists only on Metal.

### The overall price

KUI runs only on macOS 14+ on Apple Silicon today, its APIs change without
notice before 1.0, and it has a small widget set and no accessibility
support yet. If you need a cross-platform app this year, or a tool that
redraws rarely, one of the frameworks above is the better choice.

## A taste of the API

This is an excerpt from the [reference app](crates/kui-reference/src/lib.rs),
which is built on the public `kui` crate alone:

```rust
use kui::prelude::*;

state! {
    pub struct AppState {
        pub count: Local<u32>,
        pub count_text: Local<InlineText<32>>,
        // … the form's two fields and its readouts
    }
}

fn increment(app: &mut AppState, marks: &mut Marks) {
    let next = app.count.edit(marks, |n| {
        *n = n.wrapping_add(1);
        *n
    });
    app.count_text.set(marks, format_count(next));
}

impl Component for CounterPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let styles = self.styles;
        let inc = Action::on(self.app, increment);
        ui.surface(Elevation::Raised)
            .padding(EdgeInsets::all(14.0))
            .show(|ui| {
                ui.column().gap(10.0).hug().stretch().show(|ui| {
                    ui.add(Label::text("Counter", styles.caption).ink(Token::Muted));
                    ui.row().gap(12.0).hug().center().show(|ui| {
                        ui.add(Button::labeled("Increment", styles.body, inc));
                        ui.sized(SizedBox::fixed(Size::new(160.0, 26.0)))
                            .show(|ui| {
                                ui.add(
                                    Label::of(AppState::count_text(self.app), styles.value)
                                        .align(Align2::LEFT_CENTER),
                                );
                            });
                    });
                });
            });
    }
}

pub const THEME: Theme = kui::theme_rubber::THEME;

pub fn app() -> App {
    App::new(THEME)
        .title("KUI reference")
        .size(WINDOW_SIZE.width, WINDOW_SIZE.height)
        .resizable(true)
        .styles(&AppStyles::styles())
}

fn main() -> Result<(), RunError> {
    app().run(Reference::new)
}
```

The label is bound to the `count_text` cell, not to a copy of its value. A
click writes the cell, and only the nodes that read it are rebuilt.

## Quick start

You need macOS 14 or later on Apple Silicon, the Xcode command line tools and
[rustup](https://rustup.rs). The pinned toolchain (Rust 1.96) installs itself
on the first build. KUI is not on crates.io yet, so clone the repository:

```bash
git clone https://github.com/aegonz/kui-rs
cd kui-rs
cargo run --release -p kui-reference                                 # a counter, a form and a 1,000-row list
cargo run --release -p kui-reference --example dashboard             # a system monitor; resize it
cargo run --release -p kui-proofs --bin motion_gallery               # every kind of motion
cargo run --release -p kui-proofs --bin theme_switch -- --showcase   # two looks, live switching
```

The first release build takes a few minutes, because the release profile uses
fat LTO. `kui-reference` is written the way your own app would be, against
the `kui` crate alone. Its `dashboard` example is a grid of system-monitor
tiles that change tier as the window resizes. `motion_gallery` prints a live
readout of the display's refresh period, late frames and allocations every
second.

To build your own app on KUI, follow
[`docs/v2/outside-workspace.md`](docs/v2/outside-workspace.md). Your workspace
repeats KUI's two `[patch.crates-io]` entries until the
[patched dependencies](#patched-dependencies-and-upstream-work) ship upstream.

## See it move

Both galleries ship in `kui-proofs`. The GIFs are screen recordings at 25 to
30 fps; the windows themselves ran at the display's 120 Hz.

<p align="center">
  <img src="docs/assets/motion-curves.gif" width="680" alt="The motion gallery: six dots run along different curves and are sent back mid-flight, three springs reverse without a jump, and a dot follows the pointer along a strip">
</p>

**Curves, springs and pointer follow** (`motion_gallery`). Play sends six dots
along different curves, and pressing it again mid-flight sends each one back
from where it is. The springs turn around without a jump and keep their
speed. The follow strip retargets a spring on every pointer move.

<p align="center">
  <img src="docs/assets/motion-effects.gif" width="900" alt="The full motion gallery window: keys fire burst and ring effects, a key eases on hover, and a palette key cross-fades the window to blue and back">
</p>

**Cue effects, hover eases and a palette fade.** Each key can carry its own
effect, such as a burst or a ring. Hover and press ease in and out, and a
palette key cross-fades the whole window. Once everything settles, the window
draws nothing until the next input.

## What's in the box

- **State and views.** Typed state cells, an inbox for work from other
  threads, and a view builder with rows, columns, grids, scrolling and keyed
  lists.
- **Widgets.** Buttons, toggles, segmented controls, chips, readouts, text
  fields, scroll views and keyed lists, all styled by the theme rather than
  one by one.
- **Text.** Shaping and line layout through a patched
  [cosmic-text](https://github.com/pop-os/cosmic-text), a shape cache, a
  glyph atlas, IME composition and bidirectional text.
- **Themes.** A look is a *scheme* × *palette* × *feel*, and looks ship as
  their own crates. `kui-theme-rubber` brings the Soft Rubber feel, the Dark
  Titanium scheme and the Persimmon accent. `kui-theme-trough` brings the CNC
  Trough feel, the light Ceramic Field and Machined Dark schemes, and five
  accent palettes. The parts mix freely across crates.
- **Motion.** Springs and timelines driven by the display clock. They stop
  when they settle, so an app with nothing moving draws nothing.
- **Dashboards.** `kui-dashboard` is a snap grid of tiles that change tier
  as the window resizes.
- **Async beside the UI.** `kui-tokio` runs tokio tasks that feed a window
  without blocking it, with gRPC streaming through `tonic` (both behind
  feature flags).
- **Audio cues.** `kui-audio` is a lock-free, 32-voice mixer with a NEON
  path, played through CoreAudio and started on the frame clock.
- **Native shell.** The menu bar, the clipboard, time zones (via Jiff), and
  `cargo kui-bundle`, which packages a program as a signed `.app` for
  development.

<table>
  <tr>
    <td><img src="docs/assets/showcase-dark.png" width="420" alt="The showcase in the Dark Titanium scheme with the Soft Rubber feel"></td>
    <td><img src="docs/assets/showcase-light.png" width="420" alt="The same window in the light Ceramic Field scheme, still with the Soft Rubber feel"></td>
  </tr>
  <tr>
    <td align="center"><sub>Dark Titanium scheme, Soft Rubber feel (<code>kui-theme-rubber</code>)</sub></td>
    <td align="center"><sub>Ceramic Field scheme (<code>kui-theme-trough</code>) under the same feel</sub></td>
  </tr>
</table>

## Architecture

```mermaid
flowchart TB
    app["your app"] --> kui["kui · one crate to import"]
    subgraph components["Components"]
        widgets["kui-widgets<br/>view builder, widgets, theme"]
        dashboard["kui-dashboard"]
        themes["kui-theme-rubber<br/>kui-theme-trough"]
    end
    subgraph core_layer["UI core"]
        core["kui-core<br/>state cells, inbox, node table"]
        text["kui-text<br/>shaping, layout, glyphs"]
        records["kui-records<br/>draw records, frame delta"]
    end
    subgraph window["Window and GPU"]
        appc["kui-app<br/>window phases, runner"]
        host["kui-host<br/>input, OS services, Metal layer"]
        frame["kui-frame<br/>frame scheduler, vsync"]
        render["kui-render<br/>vertex pulling, retained target"]
    end
    services["kui-tokio · kui-audio · kui-time"]
    kui --> components & appc & services
    components --> core
    core --> text & records
    appc --> core & host & render
    host --> frame
    render --> records
```

One frame works like this. Input or a cell write marks the nodes that changed.
Each window has its own frame thread, woken by the display link. On it, KUI
rebuilds only the marked nodes, lays them out and writes the result as compact
draw records in the GPU's byte layout. The GPU reads them by vertex pulling
from persistently mapped buffers and redraws only the damaged parts of a
retained target. The frame is presented on vsync, late in the refresh, and
timed against the moment it reached the glass.

| Crate | What it holds |
|---|---|
| `kui` | The one crate an app imports: a curated prelude, the app builder and the crates below. |
| `kui-core` | The UI core: state cells, the inbox, the node table and handles, with work in proportion to change. |
| `kui-widgets` | The view builder, its containers, the widgets, the theme and the elements. |
| `kui-text` | The text engine: font library, shaping, line layout, shape cache and glyph rasterization. |
| `kui-records` | Draw records in the GPU's layout, colour words, handles, property rows and the frame delta. |
| `kui-render` | The renderer: records drawn by vertex pulling from persistently mapped GPU slabs into a retained target. |
| `kui-app` | The core in a window: the window's phases, the runner, and a headless harness (feature `testing`). |
| `kui-host` | The window host: input vocabulary, OS services, the Metal layer, GPU completion and frame-timing records. |
| `kui-frame` | When a window makes a frame: the frame scheduler, demand vocabulary, activity policy and vsync sources. |
| `kui-types` | Plain values: geometry, colour and the frame-path thread mark. |
| `kui-dashboard` | A snap grid of tiles: the grid model, whole-pixel geometry and tile state. |
| `kui-theme-rubber`, `kui-theme-trough` | Two complete looks, each a scheme, palette and feel. |
| `kui-tokio`, `kui-audio`, `kui-time` | Async tasks beside the UI, audio cues, and clock time. |
| `kui-reference` | The reference app: what an app built on `kui` alone looks like. |
| `kui-proofs` | Self-driving on-screen window proofs and galleries. |
| `kui-bundle` | `cargo kui-bundle`: packages a program as an ad hoc signed macOS `.app`. |
| `kui-oracle` | The pixel oracle: draw records rasterized on the CPU by tiny-skia to judge the renderer's frames. |
| `kui-counters`, `kui-perf-schema`, `kui-perfcheck`, `kui-render-bench` | Measurement: instructions retired, allocation counts by thread and region, and `cargo perfcheck`, the local performance regression gate. |

See [architecture.md](architecture.md) for each crate's dependencies.

## How it is verified

- **5,000+ tests** across the workspace, including headless window tests that
  step a real window one refresh at a time on a scripted clock.
- **83 [loom](https://github.com/tokio-rs/loom) models** of the handoffs
  between threads: the main thread, each window's frame thread, the display
  link, the host worker, async tasks and the audio thread.
- **A pixel oracle.** Frames from the GPU renderer are compared against a CPU
  rasterization of the same draw records.
- **Allocation gates.** A counting global allocator fails a test if a steady
  frame allocates.
- **`cargo perfcheck`.** A local benchmark gate that compares timings against
  a committed baseline before a change merges.
- **Planned:** an extensive testing framework for apps built on KUI, which
  will drive and assert on a real app end to end. It is designed but not yet
  public.

## Patched dependencies and upstream work

KUI carries two crates with small patches, under [`vendor/`](vendor). Each is
the package published on crates.io with KUI's changes on top, wired in
through `[patch.crates-io]` in the root `Cargo.toml`, so a clone builds with
no extra steps. Each folder's `KUI-PATCH.md` records the published archive's
checksum, every change and why, the measurements, the tests that pin it and
when to remove it. The plain copy and each change are separate commits, so
`git log -- vendor/wgpu-core` shows the exact diffs.

| Crate | Change | Where it comes from | What it gives KUI |
|---|---|---|---|
| `wgpu-core` 31.0.1 | Re-read the fence before an assert in `Device::maintain` | Upstream fix [gfx-rs/wgpu#9958](https://github.com/gfx-rs/wgpu/pull/9958), applied unchanged until it shipped in wgpu 31.0.0; 31.0.1 no longer carries it | Two threads polling one device no longer panic. |
| | Hand the submitting thread its frame's Metal command buffers | KUI's own, Metal only | Each frame's real GPU end time, read from Metal without committing an extra buffer. |
| | Skip the redundant surface transition at present | Upstream pull request [gfx-rs/wgpu#11101](https://github.com/gfx-rs/wgpu/pull/11101), in review, for [#9937](https://github.com/gfx-rs/wgpu/issues/9937) | `present` stops submitting an empty command buffer: 15 allocations become 0, and its time roughly halves in KUI's probe. |
| | Keep a one-command-buffer submit's lists off the heap | KUI's own; not yet proposed upstream | wgpu-core 31 bakes a submit's command buffers into a list allocated every submit. Holding one buffer's inline and reserving the in-flight list's exact room saves one allocation and 2,768 bytes a submit, which puts wgpu 31's bytes a frame below 30's. |
| `cosmic-text` 0.19.0 | Let the font system's owner size the shape-plan cache, and count plan builds | KUI's own, requested upstream in [pop-os/cosmic-text#556](https://github.com/pop-os/cosmic-text/issues/556) | With the fixed 6 slots, a frame that shapes text in four font faces rebuilt all 8 of its plans every frame, about 51 % more work. KUI keeps 64. |
| | Draw a family's nearest weight before falling back to another family | KUI's own, for [pop-os/cosmic-text#241](https://github.com/pop-os/cosmic-text/issues/241), open since 2024; an outside fix, [#551](https://github.com/pop-os/cosmic-text/pull/551), awaits review | A family with no face at the asked weight draws its nearest face, as CSS does, instead of the system font: a one-weight family asked at 400, or a family without bold asked for bold. |

An app outside this repository must repeat both `[patch.crates-io]` entries:
[`docs/v2/outside-workspace.md`](docs/v2/outside-workspace.md) shows how, for
a local path or a git revision. If an entry is missing or stale, the build
fails at compile time instead of quietly linking an unpatched crate.

Each patch goes away once its fix ships in a release KUI moves to. crates.io
does not apply `[patch]`, so publishing KUI there also waits on these fixes
being released upstream.

## Status and roadmap

KUI is **pre-1.0**. The v2 rewrite of the core is in progress on this branch,
so APIs change without notice. Today it runs on **macOS 14+ on Apple
Silicon** only.

- **Now:** finishing the v2 core, widget completeness and the reference app.
- **Planned:** the public testing framework; Linux and Windows hosts (the
  platform code already sits behind the host and frame seam); accessibility
  with VoiceOver; a 1.0 release on crates.io, once the
  [patched dependencies](#patched-dependencies-and-upstream-work) are released
  upstream.

Comments and commit messages cite IDs such as `F-205`, `ADR-048` or `MT-8`.
They point into the project's private design log and issue tracker. The code
and tests here are the public record.

## How it is built

KUI is designed, directed and managed by [Leandro](https://github.com/aegonz).
Most of the code was written by AI coding agents, mainly Anthropic's
**Claude** (through Claude Code) and Google's **Antigravity**. They worked in
parallel lanes under Leandro's plan, architecture decisions and reviews. Every
change goes through review and the measured gates above before it merges, and
the commit trailers record which agent wrote what.

The result is a fast-moving codebase with long, careful comments, because the
agents write down the reasoning behind each decision next to the code.

## Contributing

KUI is developed in a private working repository and mirrored here. Issues and
discussion are welcome. Pull requests can't be merged directly while v2 is in
flux, but good ideas will be carried over.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option. Third-party code and fonts keep
their own licenses: see [THIRD-PARTY.md](THIRD-PARTY.md).

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in KUI by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
