# Depending on KUI from an Outside Workspace (F-214)

Until KUI publishes `1.0` crates on crates.io, all workspace crates in this
repository are `publish = false` at `0.32.1`, and KUI carries two patched
third-party crates under `vendor/`:

- **`vendor/wgpu-core` (`30.0.2`)** — upstream `Device::maintain` poll-race fix
  (`gfx-rs/wgpu` PR 9958) plus KUI's Metal frame-end capture (`F-249`,
  `wgpu::wgc::kui`). See [`vendor/wgpu-core/KUI-PATCH.md`](../../vendor/wgpu-core/KUI-PATCH.md).
- **`vendor/cosmic-text` (`0.19.0`)** — configurable shape-plan cache size and
  build counter (`F-321`, `pop-os/cosmic-text#556`). See
  [`vendor/cosmic-text/KUI-PATCH.md`](../../vendor/cosmic-text/KUI-PATCH.md).

Cargo reads `[patch.crates-io]` **only from the root manifest of the workspace
being built** — `[patch.crates-io]` in KUI's own `Cargo.toml` is ignored when
Cargo runs in an external application workspace (such as the app).

## Copy-Paste `Cargo.toml` (Local Checkout)

For a standalone workspace next to a KUI checkout at `../kui`:

```toml
[workspace]
resolver = "3"

[package]
name = "my-kui-app"
version = "0.1.0"
edition = "2024"
rust-version = "1.96"

[dependencies]
kui = { path = "../kui/crates/kui" }

[dev-dependencies]
# Optional headless test harness (`kui::testing`).
kui = { path = "../kui/crates/kui", features = ["testing"] }

# Required until upstream wgpu and cosmic-text releases land (F-214).
# Cargo applies `[patch.crates-io]` only from the root workspace manifest.
[patch.crates-io]
wgpu-core = { path = "../kui/vendor/wgpu-core" }
cosmic-text = { path = "../kui/vendor/cosmic-text" }
```

### Using a Git Dependency Instead of a Sibling Path

A standalone workspace can also pin KUI by git revision before `1.0` crates.io
publication, pointing both `[dependencies]` and `[patch.crates-io]` at the
**same** repository revision (Cargo locates `vendor/wgpu-core` and
`vendor/cosmic-text` inside the repo):

```toml
[dependencies]
kui = { git = "https://github.com/aegonz/kui-rs", rev = "<kui-v2-sha>" }

[patch.crates-io]
wgpu-core = { git = "https://github.com/aegonz/kui-rs", rev = "<kui-v2-sha>" }
cosmic-text = { git = "https://github.com/aegonz/kui-rs", rev = "<kui-v2-sha>" }
```

## Compile-Time Guards (Fail-Closed)

Omitting either `[patch.crates-io]` entry — or letting the patched crate's
version drift from the `wgpu` / `cosmic-text` version resolved by KUI — fails
at compile time instead of silently linking an unpatched registry crate:

- **Missing `wgpu-core` patch:** `kui-render` (`crates/kui-render/src/device.rs`)
  references `wgpu::wgc::KUI_WGPU_CORE_PATCH_9958` unconditionally on every
  platform and feature combination, even off macOS or when
  `kui-host/wgpu-frame-end` is disabled.
- **Missing `cosmic-text` patch:** `kui-text` calls
  `FontSystem::set_shape_plan_limit` and `FontSystem::shape_plans_built`, which
  do not exist on unpatched `cosmic-text 0.19.0`.

KUI's own integration tests enforce both the in-repo lockfile and an actual
outside-workspace build with and without patches:

- `crates/kui-render/tests/vendored_wgpu_core.rs`
- `crates/kui-text/tests/vendored_cosmic_text.rs`

## Rules for Standalone KUI Workspaces Before `1.0`

1. **Depend only on the `kui` facade crate.** Import `use kui::prelude::*;` in
   app code and `use kui::body::*;` when authoring custom widgets. Never write
   `use kui::*;` (`kui::core` shadows Rust's `core` crate).
2. **Match KUI's Rust toolchain (`1.96.0`, edition `2024`, `resolver = "3"`).**
3. **Keep `[patch.crates-io]` pinned to the exact KUI checkout or `rev`** used
   by your `kui` dependency so Cargo never silently skips a mismatched patch
   version.
4. **Register your own look in your workspace.** `kui-widgets` carries generic
   tokens and interpreters only — register app-specific schemes, palettes, and
   feels through `Themes` (or depend on a separate `kui-theme-*` crate), and
   keep app-specific widgets in your own workspace.
5. **Check your `Cargo.lock`:** after `cargo update` or bumping KUI, verify
   that the `wgpu-core` and `cosmic-text` `[[package]]` blocks in your
   workspace's `Cargo.lock` come from the patched path/git source (no
   `source = "registry+..."` line).

## When the `[patch.crates-io]` Entries Go Away

- **`wgpu-core`:** remove when KUI upgrades to a `wgpu` release shipping
  `gfx-rs/wgpu` PR 9958 and upstream raw Metal command-buffer accessors for
  frame-end timing (`vendor/wgpu-core/KUI-PATCH.md`).
- **`cosmic-text`:** remove when KUI upgrades to a `cosmic-text` release
  shipping configurable shape-plan cache sizing (`pop-os/cosmic-text#556`,
  `vendor/cosmic-text/KUI-PATCH.md`).
