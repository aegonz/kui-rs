# wgpu-core 30.0.2, patched for KUI

## What this is

- **Crate:** `wgpu-core`, version **30.0.2**, the package published on
  crates.io. It was copied from the cargo registry
  (`~/.cargo/registry/src/index.crates.io-*/wgpu-core-30.0.2/`, without
  cargo's `.cargo-ok` unpack marker). The copy is byte-identical to the
  published archive `wgpu-core-30.0.2.crate`, whose sha256
  (`ad661da2ee99f208c30090b585284b2ab5b8bf2358ddf2d2215592808ec62f1a`) was the
  checksum in KUI's `Cargo.lock` before the patch.
- It is the published package, not a git checkout, so its `Cargo.toml` names
  `wgpu-hal`, `wgpu-types` and `naga` by crates.io version: only `wgpu-core`
  is built from this tree, and there is still one copy of each of the others.
- The root `Cargo.toml` wires it in with
  `[patch.crates-io] wgpu-core = { path = "vendor/wgpu-core" }`. A `[patch]`
  path is not a workspace member, so workspace clippy and lints never reach
  it; `exclude = ["vendor"]` keeps it out of the workspace even if a path
  dependency ever names it. The floor's fmt step skips `vendor/` too
  (`scripts/v2-floor-check.sh`).
- Cargo reads `[patch]` only from the manifest at the root of a build. A
  build rooted in another workspace that depends on KUI's crates gets the
  unfixed registry wgpu-core unless it repeats the entry.

## The change

One file differs from the published package: `src/device/resource.rs`, in
`Device::maintain`. It carries the `wgpu-core/src/device/resource.rs` part of
upstream's fix, **gfx-rs/wgpu PR 9958** (a spurious assertion failure in
`Device::maintain` when threads race to poll one device), merged on
**2026-08-07**, applied unchanged. Its four hunks apply to 30.0.2 at
an offset of 130 lines with no fuzz. The PR's CHANGELOG hunk is not applied.

Without it, two threads that submit to and poll one device with
`PollType::Wait { timeout: Some(Duration::ZERO), .. }` panic on the
`QueueEmpty` assert in `Device::maintain` (line 948 of the published file):
a wait that timed out could still see the queue empty after another thread
retired the work. `crates/kui-render/tests/wgpu_poll_race.rs` reproduces it.
kui-render's device-wide maintain lock (`DeviceShared`), the workaround KUI
used before this patch, is still in place; removing it is a later, measured
change, and it is safe only for builds that get this copy (or a wgpu release
with the fix): see the note on `[patch]` above. This fix does not retire the
lock's other job (F-284): a surface configure waits for the device to go idle
and fails (`GpuWaitTimeout`) when another thread submits meanwhile
(`configure_surface` in `src/device/resource.rs`), so configures must still be
kept apart from submits, by this lock or a narrower one.

The plain copy and the fix are separate commits, so `git show` of the second
one is exactly upstream's change. To check the tree against the registry:
`diff -r ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-core-30.0.2 vendor/wgpu-core`
lists only `.cargo-ok`, this file and the `resource.rs` hunks.

## When to remove it

Delete `vendor/wgpu-core` and the `[patch.crates-io]` entry (and the
`exclude` line, if nothing else is vendored) when KUI moves to a wgpu release
whose wgpu-core contains PR 9958: a 30.0.x backport (requested on the PR) or
wgpu 31. Then run `cargo update -p wgpu-core` (or the wgpu upgrade itself)
and the ignored test above, which must still pass.
