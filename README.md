<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo-light.svg" alt="KUI" width="300">
  </picture>
</p>

<h3 align="center">A strictly retained, zero-allocation GPU UI framework for Rust.</h3>

<p align="center">
  <b>O(change) frames at your display's full native refresh rate (no hardcoded cap).</b><br/>
  <b>0% CPU when idle. Multi-window architecture. Hardware-grade tactile themes.</b>
</p>

<p align="center">
  <a href="LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-1f222a?style=flat-square"></a>
  <img alt="Rust 1.96+" src="https://img.shields.io/badge/rust-1.96%2B-1f222a?style=flat-square">
  <img alt="Platform: macOS 14+ (Win/Linux/Web planned)" src="https://img.shields.io/badge/platform-macOS%2014%2B%20%C2%B7%20Win%2FLinux%2FWeb%20planned-1f222a?style=flat-square">
  <img alt="Status: pre-1.0" src="https://img.shields.io/badge/status-pre--1.0-ff551a?style=flat-square">
  <img alt="Verified: 8,700+ tests · 95 Loom models" src="https://img.shields.io/badge/verified-8%2C700%2B%20tests%20%C2%B7%2095%20loom%20models-1f222a?style=flat-square">
</p>

<p align="center">
  <img src="docs/assets/showcase.gif" width="800" alt="KUI's theme showcase: palette and scheme cross-fades across Soft Rubber and CNC Trough feels">
</p>
<p align="center"><sub>Live palette and scheme cross-fades (<code>theme_switch --showcase</code>). Recorded at 30 fps; the live window ran at 120 Hz with 0 steady-frame allocations.</sub></p>

---

**KUI** is a native Rust UI framework built for desktop apps that stay open all day and update relentlessly — live dashboards, consoles, monitoring tools, and data-heavy pro apps.

You describe the screen in plain Rust (typed state cells, declarative components, composable themes). KUI owns the entire pipeline down to the glass: fine-grained invalidation, layout, text shaping, GPU vertex pulling via [wgpu](https://wgpu.rs), display-link frame pacing, and never-tear vsync presentation.

## Measured performance (`cargo perfcheck`)

No synthetic cross-framework micro-benchmarks — just KUI's own committed regression gate ([`crates/kui-perfcheck/baseline.json`](crates/kui-perfcheck/baseline.json), 187 benchmarks), measured on Apple M4 Pro:

| Workload | KUI CPU Median | KUI Allocations | What it proves |
|---|---:|---:|---|
| Single reactive cell tick (`core/paint_tick`) | **4.9 µs** | **0** | Work is strictly O(change), never O(window) |
| 2,000-row list scroll (`render/list_2k_full_scroll`, own) | **19.0 µs** | **0** | Retained GPU target; only damaged regions repaint |
| 40-item popup menu (`render/band_menu_40`, own) | **13.6 µs** | **0** | Pop-ups render on the overlay band — 0 base-page redraws |
| 145,000 quads churn (`render/quads_churn/145k`, own) | **319.0 µs** | **0** | Vertex-pulled POD records in persistently mapped GPU slabs |
| 100,000-row table re-sort (`data/resort_100k`) | **590.0 µs** | **0** | Off-thread data worker; UI thread never blocks |
| 1,000,000-row exact 128-bit sum (`data/totals_only_1m`) | **11.5 µs** | **0** | Exact fixed-point totals, zero floating-point drift |
| Menu hover / table arrow step (`menu_hover_40` / `table/arrow`) | **230 ns / 215 ns** | **0** | Sub-microsecond input-to-state response |
| Idle visible window | **0 frames** | **0** | Display link stops after 2 idle refreshes; occluded windows pause |

<sub>`own` rows measure KUI's CPU work with a counting global allocator. `wgpu` submission/encoding adds ~130–200 µs and ~36–43 internal allocations per frame on Metal (~2% of an 8.33 ms 120 Hz budget) and is tracked on separate rows.</sub>

## The frame contract

Every rule below is enforced by tests in this repository, not aspiration:

| Guarantee | What it means | Enforced by |
|---|---|---|
| **Native refresh rate** | Every window paces dynamically to its display's maximum refresh (60, 120, 165, 240, 360 Hz+ — whatever the display supports) via per-window `NSView.displayLink`. A 165 Hz external and a 75 Hz monitor run independently. | `kui-frame` scheduler & display link |
| **Never tears** | Every present synchronizes to vsync (`Fifo`). Low latency comes from late-latching inside the refresh, never from tearing. | [`crates/kui-app/tests/never_tear.rs`](crates/kui-app/tests/never_tear.rs) |
| **Idle renders nothing** | With no fired demand, KUI produces 0 frames, wakes 0 threads, and parks the display link. Covered and minimized windows stop completely. | [`crates/kui-frame/tests/activity_policy.rs`](crates/kui-frame/tests/activity_policy.rs) |
| **Zero steady-frame allocations** | Hovering, scrolling, typing, sorting, and resizing allocate zero bytes in KUI or app code once warm. | [`crates/kui-reference/tests/allocations.rs`](crates/kui-reference/tests/allocations.rs) |

## How KUI compares architecturally

Every UI toolkit picks a different trade-off. KUI targets the intersection that mainstream toolkits leave open:

| | **KUI** | **GPUI** | **iced / egui** | **Flutter** | **Tauri / Electron** |
|---|---|---|---|---|---|
| **Update model** | **Strictly retained O(change) + O(damage)** | Hybrid immediate/retained (rebuilds dirty scenes) | Elm VDOM diff / Immediate O(window) | Retained widget/render tree | Browser DOM / WebView |
| **Steady-frame allocs** | **0 (test-gated)** | Per-frame scene rebuild | Per-frame rebuild / diff | Dart GC | JS GC + DOM |
| **Windowing (desktop)** | **Per-window thread & display link** *(full multi-window app APIs in progress for 1.0)* | First-class multi-window | Multi-window supported | Experimental native (`--enable-windowing`) or multi-engine | First-class multi-window |
| **GPU / Visual ceiling** | Modular `scheme × palette × feel`, analytical shadows/gradients, overlay-band VFX, planned blur & GPU islands | Fixed shader set (quads, shadows, text, paths); no per-element blur or particles | Custom canvas / shaders possible | Impeller canvas, custom shaders | HTML/CSS (WebView variance) |
| **Pro-app batteries** | 100k-row tables, charts, 128-bit locale/money, unified undo, crash-safe persistence, CoreAudio cues | Minimal built-in widgets (community crates) | Basic widgets | Large ecosystem | Web ecosystem |
| **Web strategy** | **Planned hybrid:** Wasm + semantic HTML/CSS from `Describe` lane, `<canvas>` only for charts | All-canvas Wasm/WebGPU | All-canvas Wasm | All-canvas Wasm/CanvasKit | Native HTML/CSS/JS |
| **Platforms today** | **macOS 14+ only** *(pre-1.0)* | macOS, Win, Linux, FreeBSD, Wasm | Desktop + Web | iOS, Android, Web, Desktop | Desktop (+ Mobile via Tauri 2) |

> **Honest status check:** KUI is **pre-1.0** and currently runs on **macOS 14+** (tuned on Apple Silicon; Intel Macs are not blocked). APIs still evolve before 1.0. If you need Windows, Linux, or mobile right now, choose one of the mature multi-platform frameworks above — and follow KUI as it moves from macOS 1.0 to Linux, Windows, and hybrid Web.

## What's in the box

KUI ships the pieces real desktop applications need, not just raw drawing primitives:

- **Reactive O(change) core (`kui-core`)** — Typed state cells (`Local`, `Latest`, `Shared`, `Inbox`, `LatestMap`, `RowTable`), 6 read-tracked invalidation lanes (`Build`, `Measure`, `Place`, `Paint`, `Props`, `Describe`), pull-validated memos, and zero-allocation frame deltas.
- **100k-row tables & off-thread data worker (`kui-table`, `kui-data`)** — Viewport-bounded row pool, fixed columns, sticky headers, resizable columns, keyboard navigation, and background sorting/filtering/exact 128-bit totals that never stall the UI thread.
- **Charts (`kui-chart`)** — Bar, stacked, grouped, and horizontal charts with exact whole-number axis ticks (never `$0.30000001`), locale currency formatting, colorblind-safe series palettes, and zero-redraw hover readouts.
- **Overlay-band pop-ups (`kui-widgets`)** — Menus with shortcuts & type-ahead, popovers, sheets, alerts, tooltips, and notices drawn on the overlay band without re-recording the page underneath.
- **3-axis Look & Feel system (`kui-theme-rubber`, `kui-theme-trough`)** — Independent **Scheme × Palette × Feel**, scoped per subtree. Scheme and palette changes take an instant GPU palette fast-path (~7 µs). Ships with *Soft Rubber* (Dark Titanium / Persimmon) and *CNC Trough* (Ceramic Field / Machined Dark + 5 accent palettes).
- **Unified Undo (`kui-core`, `kui-app`)** — App edits and focused text-field typing share one chronological undo/redo stack that drives the native macOS Edit menu.
- **Exact money, dates & locale (`kui-locale`, `kui-time`)** — 128-bit fixed-point amounts, OS-matched locale formatting and parsing (`1.234,56 €`), accent-blind search folding, and live updates when the user changes system locale or time zone.
- **Crash-safe persistence & session restore (`kui-persist`, `kui-session`)** — Atomic whole-file versioned JSON stores with backups and exit flushes; restores window placement, size, full-screen state, and view slots across launches.
- **Text, icons, dashboards, async & tactile sound** — Patched `cosmic-text` shaping & glyph atlas (`kui-text`), Phosphor icon weights (`kui-icons`), responsive snap-grid dashboards (`kui-dashboard`), tokio/gRPC bridge (`kui-tokio`), lock-free 32-voice CoreAudio cue mixer (`kui-audio`), and `cargo kui-bundle` for ad hoc signed macOS `.app` packaging.

<table>
  <tr>
    <td><img src="docs/assets/showcase-dark.png" width="420" alt="Dark Titanium scheme with Soft Rubber feel"></td>
    <td><img src="docs/assets/showcase-light.png" width="420" alt="Ceramic Field light scheme under Soft Rubber feel"></td>
  </tr>
  <tr>
    <td align="center"><sub>Dark Titanium · Soft Rubber (<code>kui-theme-rubber</code>)</sub></td>
    <td align="center"><sub>Ceramic Field · Soft Rubber (<code>kui-theme-trough</code>)</sub></td>
  </tr>
</table>

## A taste of the API

Excerpt from [`crates/kui-reference/src/basics.rs`](crates/kui-reference/src/basics.rs) (built strictly on the public `kui` crate). State lives in typed cells; a click mutates the cell and marks *only* the label that reads it — zero tree diffing, zero heap allocations on steady clicks:

```rust
use kui::prelude::*;

state! {
    pub struct AppState {
        pub count: Local<u32>,
        pub count_text: Local<InlineText<32>>, // stack-formatted: 0 heap allocs per click
    }
}

fn increment(app: &mut AppState, marks: &mut Marks) {
    let next = app.count.edit(marks, |n| { *n = n.wrapping_add(1); *n });
    app.count_text.set(marks, InlineText::format_truncating(format_args!("Count: {next}")));
}

impl Component for CounterPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let styles = self.styles;
        let inc = Action::on(self.app, increment);
        ui.surface(Elevation::Raised).padding(EdgeInsets::all(14.0)).show(|ui| {
            ui.row().gap(12.0).hug().center().show(|ui| {
                ui.add(Button::labeled("Increment", styles.body, inc));
                ui.sized(SizedBox::fixed(Size::new(160.0, 26.0))).show(|ui| {
                    ui.add(Label::of(AppState::count_text(self.app), styles.value));
                });
            });
        });
    }
}
```

## Quick start (macOS 14+)

Requires macOS 14+, Xcode Command Line Tools, and [rustup](https://rustup.rs) (the pinned Rust `1.96.0` toolchain installs automatically on first build).

```bash
git clone https://github.com/aegonz/kui-rs
cd kui-rs

# Fast to compile (dev profile already runs with opt-level = 1):
cargo run -p kui-reference                                 # counter, form, 1,000-row list, persistence
cargo run -p kui-reference --example dashboard             # responsive snap-grid system monitor
cargo run -p kui-proofs --bin table_gallery                # virtual table + off-thread sorting
cargo run -p kui-proofs --bin charts_gallery               # bar/stacked/grouped charts + hover readouts
cargo run -p kui-proofs --bin controls_gallery             # popovers, sheets, alerts, menus, notices
cargo run -p kui-proofs --bin theme_switch -- --showcase   # live Scheme × Palette × Feel cross-fades
cargo run -p kui-proofs --bin motion_gallery               # springs, curves, cue effects + live FPS/alloc HUD
```

> **Tip:** Add `--release` for full fat-LTO production speed (the first release build takes a few minutes). Dev builds already run at `opt-level = 1` so you can explore the galleries smoothly without waiting on LTO.

To build your own app against KUI, see [`docs/v2/outside-workspace.md`](docs/v2/outside-workspace.md) for the two `[patch.crates-io]` lines required until our upstream patches land.

## See it move

<sub>Screen recordings captured at 25–30 fps; the live windows ran at 120 Hz.</sub>

<p align="center">
  <img src="docs/assets/motion-curves.gif" width="680" alt="Curves, retargetable springs, and pointer-follow strip in motion_gallery">
</p>

<p align="center">
  <img src="docs/assets/motion-effects.gif" width="900" alt="Cue burst and ring effects, hover eases, and live palette cross-fade in motion_gallery">
</p>

## Architecture

```mermaid
flowchart TB
    app["your app"] --> kui["kui · single public facade crate"]
    subgraph ui_layer["Components & Views"]
        widgets["kui-widgets · views, controls, theme engine"]
        extras["kui-table · kui-chart · kui-dashboard · kui-icons"]
        themes["kui-theme-rubber · kui-theme-trough"]
    end
    subgraph core_layer["Platform-Free Core"]
        core["kui-core · state cells, 6 lanes, node table"]
        data["kui-data · off-thread sort, filter, 128-bit sums"]
        text["kui-text · shaping, layout, glyph atlas"]
        records["kui-records · GPU-layout POD records & FrameDelta"]
    end
    subgraph host_layer["Window, Pacing & GPU"]
        appc["kui-app · window phases, runner & headless harness"]
        host["kui-host · input, OS services, Metal layer"]
        frame["kui-frame · display-link scheduler & late latch"]
        render["kui-render · vertex-pulling wgpu renderer & retained target"]
    end
    services["kui-locale · kui-persist · kui-session · kui-tokio · kui-audio · kui-time"]
    kui --> ui_layer & appc & services
    ui_layer --> core_layer
    appc --> core & host & render
    host --> frame
    render --> records
```

**One frame, end to end:** An input event or cell write marks only dependent nodes in the relevant invalidation lane (`Build`, `Measure`, `Place`, `Paint`, `Props`, or `Describe`). On the window's own display-link thread, KUI updates only marked nodes, writes POD GPU records into persistently mapped slabs, repaints only damaged rects into the window's retained target (with pop-ups and crosshairs composited on the overlay band), and presents late on vsync — measuring exact GPU completion and presentation time.

See [`architecture.md`](architecture.md) for the crate map and threading model.

## Verification & quality gates

KUI treats frame timing, concurrency, and visual correctness as merge gates:

- **8,700+ automated tests** across the workspace, including deterministic headless window tests stepped one refresh at a time on a virtual clock.
- **95 [loom](https://github.com/tokio-rs/loom) concurrency models** exhaustively verifying thread handoffs across the main thread, per-window frame threads, display links, data workers, async tasks, and CoreAudio.
- **CPU pixel oracle (`kui-oracle`)** rasterizing draw records with `tiny-skia` to verify GPU shader output pixel-for-pixel.
- **Zero-allocation gate** via a counting global allocator that fails tests on any steady-frame heap allocation.
- **`cargo perfcheck`** comparing instructions retired, allocations, and timings across 187 benchmarks before changes merge.

## Patched dependencies (and the path to `crates.io`)

KUI carries small, audited upstream-bound patches for two crates under [`vendor/`](vendor) wired via `[patch.crates-io]` (each `KUI-PATCH.md` records the published checksum, exact diffs, benchmarks, and removal criteria):

| Crate | Patches carried | Removal condition |
|---|---|---|
| **`wgpu-core` 31.0.1** | 1) Frame-end Metal GPU timestamp hook; 2) Backport of [gfx-rs/wgpu#11101](https://github.com/gfx-rs/wgpu/pull/11101) skipping empty present submits (−15 allocs/frame); 3) Inline single-command-buffer submit list | Drops as fixes land in upstream `wgpu` releases (our 4th patch, [#9958](https://github.com/gfx-rs/wgpu/pull/9958), already shipped upstream in `wgpu 31.0.0`) |
| **`cosmic-text` 0.19.0** | Configurable shape-plan cache size ([#556](https://github.com/pop-os/cosmic-text/issues/556)), CSS nearest-weight fallback ([#241](https://github.com/pop-os/cosmic-text/issues/241) / [#551](https://github.com/pop-os/cosmic-text/pull/551)), Basic-shaper fallback & widths, and skipping bidi on left-to-right lines | Drops as fixes land in upstream `cosmic-text` releases |

Publishing `kui` on `crates.io` (`cargo add kui` with zero setup) waits on removing these `[patch]` entries so registry builds match workspace builds.

## Roadmap

- **1.0 (macOS — in progress):** Full multi-window app APIs (opening secondary windows by kind, cross-window shared undo and live theme sync), remaining controls (slider, stepper, date picker, tabs, sidebar, split view), full macOS IME/dictation, line/area/donut charts + GPU LOD min/max pyramids for dense series, GPU device-loss recovery, complete showcase app, and `crates.io` publication.
- **Desktop expansion:** **Linux** and **Windows** hosts (sharing platform-free `kui-core` and the `wgpu` renderer; OS code is already isolated behind `kui-host` and `kui-frame` and enforced by dependency tests).
- **Web (Hybrid HTML + GPU Canvas):** Compile KUI apps to WebAssembly and translate each node's `Describe` lane into **semantic HTML + build-time CSS** (preserving native text selection, browser Find, autofill, and zoom), rendering to WebGPU `<canvas>` *only* for custom-drawn widgets like charts.
- **Mobile & Accessibility:** VoiceOver and cross-platform screen-reader bridges (ready via the `Describe` lane), followed by thin native **iOS** and **Android** hosts with responsive layout tiers.

## How KUI is built

KUI is architected, directed, and maintained by [Leandro](https://github.com/aegonz). Every change goes through review plus the automated gates above (**8,700+ tests**, **95 Loom models**, pixel oracle, zero-alloc checks, and `cargo perfcheck`) before reaching `main`.

## Contributing

While KUI sprints toward 1.0, this public repository mirrors the active working repository so history stays clean and gated. **Issues, discussions, benchmarks, and pull requests are welcome** — accepted PRs are integrated through our gated queue and credited in the next sync. See [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Third-party attributions live in [THIRD-PARTY.md](THIRD-PARTY.md).
