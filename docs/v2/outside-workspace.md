# Depending on KUI from an Outside Workspace (F-214)

Until KUI publishes its crates on crates.io, every workspace crate in this
repository is `publish = false`, and KUI carries two patched third-party
crates under `vendor/`:

- **`vendor/wgpu-core` (`31.0.1`)** — KUI's Metal frame-end capture (`F-249`,
  `wgpu::wgc::kui`), the present's skipped submit (`gfx-rs/wgpu` PR 11101,
  `F-448`) and a one-buffer submit's lists kept off the heap. See
  [`vendor/wgpu-core/KUI-PATCH.md`](../../vendor/wgpu-core/KUI-PATCH.md).
- **`vendor/cosmic-text` (`0.19.0`)** — configurable shape-plan cache size and
  build counter (`F-321`, `pop-os/cosmic-text#556`), and a family asked at a
  weight it lacks drawn in its nearest face instead of a fallback family
  (`F-688`, `pop-os/cosmic-text#241`), and Basic shaping's missing
  characters looked up down Advanced shaping's fallback list (`F-713`, KUI's
  own), and its own rasterizer asking swash for no colour bitmap (`F-772`,
  KUI's own: KUI reads and decodes colour bitmaps itself), and Basic
  shaping's advances read at the face's instance, with harfrust's stand-ins
  for a missing space character and U+2011 (`F-740`, KUI's own), and a line
  with no right-to-left or explicit bidi character shaped as one
  left-to-right span without the bidi algorithm (`F-788`, KUI's own). See
  [`vendor/cosmic-text/KUI-PATCH.md`](../../vendor/cosmic-text/KUI-PATCH.md).

Cargo reads `[patch.crates-io]` **and `[profile.*]` only from the root manifest
of the workspace being built** — both tables in KUI's own `Cargo.toml` are
ignored when Cargo runs in an external application workspace.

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

# Cargo applies `[profile.*]` only from the root workspace manifest too.
# Match KUI's root profiles so cross-crate inlining, aborting panics, and
# dev responsiveness match KUI's own builds and benchmarks.
[profile.release]
lto = true
codegen-units = 1
panic = "abort"
opt-level = 3

[profile.dev]
opt-level = 1
```

Profiles, like `[patch.crates-io]`, come only from the root manifest: omitting
`[profile.release]` gives Cargo's defaults (no LTO, 16 codegen units,
unwinding), which stops cross-crate non-generic inlining across KUI's crates
and differs from the configuration KUI's frame budgets and benchmarks measure.

### Using a Git Dependency Instead of a Sibling Path

> **Note:** The revision recipe below has been used in practice: a private app
> workspace that pins KUI by git revision (at `2242dbcf8`, 2026-11-28) built
> cleanly, and its `Cargo.lock` resolved `wgpu-core` 30.0.2 (KUI vendors
> 31.0.1 since) and `cosmic-text` 0.19.0 from the KUI git source, with no
> registry entries for either. KUI's automated tests still check only the
> sibling path recipe (offline, in
> `crates/kui-render/tests/vendored_wgpu_core.rs`), so check your resolved
> `Cargo.lock` after you adopt either git recipe.

A standalone workspace can also depend on KUI through git, by release tag or
by revision. Point both `[dependencies]` and `[patch.crates-io]` at the
**same** tag or revision (Cargo searches the git source for `wgpu-core` and
`cosmic-text` under `vendor/`).

#### By Release Tag

Each KUI release is a git tag, `v` followed by its version, listed on the
repository's Releases page. Take the newest tag from that page and put it in
place of `v<version>` in all three lines. The tag is the pin:

```toml
[dependencies]
kui = { git = "https://github.com/aegonz/kui-rs", tag = "v<version>" }

[patch.crates-io]
wgpu-core = { git = "https://github.com/aegonz/kui-rs", tag = "v<version>" }
cosmic-text = { git = "https://github.com/aegonz/kui-rs", tag = "v<version>" }
```

- **No `version` key.** The tag already picks the code. Cargo's version
  requirements skip pre-releases unless the requirement itself names one, so
  a plain `version` next to a pre-release tag makes Cargo refuse the
  dependency.
- **One line per KUI crate, each with the same tag.** Cargo has no single
  line for a whole workspace. Most apps name only `kui` (rule 1 below), but a
  `[dev-dependencies]` entry that turns on `testing`, or any other KUI crate
  you name, needs its own line with the same `git` and `tag`.
- **Copy the patch block and the profiles.** A git dependency does not bring
  KUI's `[patch.crates-io]` entries or `[profile.*]` tables with it: Cargo
  reads both only from your own root manifest. Copy the `[patch.crates-io]`
  block above, at the same tag, and the `[profile.release]` and
  `[profile.dev]` blocks from the copy-paste manifest above.
- **Pre-releases may change APIs.** A tag with `-alpha`, `-beta` or `-rc` is
  a pre-release, and an API may change from one alpha to the next. Read the
  release notes before you move the tag.

#### By Revision

To pin a commit that is not a release:

```toml
[dependencies]
kui = { git = "https://github.com/aegonz/kui-rs", rev = "<commit-sha>" }

[patch.crates-io]
wgpu-core = { git = "https://github.com/aegonz/kui-rs", rev = "<commit-sha>" }
cosmic-text = { git = "https://github.com/aegonz/kui-rs", rev = "<commit-sha>" }
```

Include the same `[profile.release]` and `[profile.dev]` blocks in your root
workspace manifest.

**A private mirror.** If you pin KUI from a private mirror, use its SSH URL
in all three entries (`git = "ssh://git@<host>/<owner>/<repo>.git"`), and let
Cargo fetch through the `git` command line, which uses your SSH agent and
credentials, by adding this to the workspace's `.cargo/config.toml`:

```toml
[net]
git-fetch-with-cli = true
```

**Moving to a newer KUI release or revision.** Change all three `tag`s (or
`rev`s) together, in one commit. A change under `vendor/wgpu-core` bumps
`KUI_WGPU_CORE_PATCH`. For example, F-448's present fix took it from 2 to 3,
the move to `wgpu-core` 31.0.1 took it to 4, and the one-buffer submit's
lists (change 4) to 5. If the `wgpu-core` patch entry stays at the older tag
or revision while `kui` moves, the compile-time guard below fails the build.
Bumping the three together keeps them in step.

## Compile-Time Guards (Fail-Closed)

Omitting either `[patch.crates-io]` entry — or letting a patched crate drift in
version or patch revision from the KUI revision you depend on — fails at compile
time instead of silently linking an unpatched or stale crate:

- **Missing or stale `wgpu-core` patch:** `kui-render`
  (`crates/kui-render/src/device.rs`) checks
  `const _: () = assert!(wgpu::wgc::KUI_WGPU_CORE_PATCH == 5);` unconditionally
  on every platform and feature combination, even off macOS or when
  `kui-host/wgpu-frame-end` is disabled. `KUI_WGPU_CORE_PATCH` in
  `vendor/wgpu-core/src/lib.rs` is bumped on every change under
  `vendor/wgpu-core`, so both an unpatched registry copy and a stale vendor
  revision fail to compile.
- **Missing `cosmic-text` patch:** `kui-text` (`crates/kui-text/src/library.rs`)
  unconditionally calls `FontSystem::set_shape_plan_limit` in non-test builds,
  which does not exist on unpatched `cosmic-text 0.19.0` (tests also read
  `FontSystem::shape_plans_built` under `#[cfg(test)]`).

KUI's integration tests cover these invariants as follows:

- `crates/kui-render/tests/vendored_wgpu_core.rs`: enforces KUI's in-repo
  `wgpu-core` `Cargo.lock` entry (and `KUI-PATCH.md` marker revision), AND
  builds an outside workspace offline with sibling-path `[patch.crates-io]`
  entries (positive check) plus negative offline checks for missing
  `KUI_WGPU_CORE_PATCH`, wrong `KUI_WGPU_CORE_PATCH` revision (`4 != 5`), and
  unpatched `cosmic-text` (missing `set_shape_plan_limit`).
- `crates/kui-text/tests/vendored_cosmic_text.rs`: enforces KUI's in-repo
  `cosmic-text` `Cargo.lock` entry and `vendor/cosmic-text/KUI-PATCH.md`
  version match.

## Rules for Standalone KUI Workspaces

1. **Depend only on the `kui` facade crate.** Import `use kui::prelude::*;` in
   app code and `use kui::body::*;` when authoring custom widgets. Never write
   `use kui::*;` (`kui::core` shadows Rust's `core` crate).
2. **Match KUI's Rust toolchain (`1.96.0`, edition `2024`, `resolver = "3"`)
   and root `[profile.*]` tables.**
3. **Keep `[patch.crates-io]` pinned to the exact KUI checkout, `tag` or
   `rev`** used by your `kui` dependency so Cargo never silently skips a
   mismatched patch version or compiles against a stale `vendor/wgpu-core`
   revision.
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
  `gfx-rs/wgpu` PR 11101 (or another fix for issue 9937) and
  upstream raw Metal command-buffer accessors for frame-end timing
  (`vendor/wgpu-core/KUI-PATCH.md`).
- **`cosmic-text`:** remove when KUI upgrades to a `cosmic-text` release
  shipping configurable shape-plan cache sizing (`pop-os/cosmic-text#556`)
  and the nearest-weight match (`pop-os/cosmic-text#241`), and walking
  the fallback list under Basic shaping, or when KUI stops using Basic
  shaping (`vendor/cosmic-text/KUI-PATCH.md`).
