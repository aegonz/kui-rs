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

## The changes

Two changes. The plain copy and each change are separate commits, so
`git show` of a change's commit is exactly that change.

### 1. The poll-race fix (upstream PR 9958)

`src/device/resource.rs`, in `Device::maintain`. It carries the
`wgpu-core/src/device/resource.rs` part of upstream's fix, **gfx-rs/wgpu PR 9958** (a spurious assertion failure in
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

### 2. The frame-end capture (KUI, F-249)

**What.** `Queue::submit` hands the submitting thread the Metal command
buffer that the submit's own commands ended in, if the thread asked for it.
All of it is `cfg(all(metal, feature = "std"))`; other backends and
platforms build as published.

- `src/kui.rs` (new): `arm_frame_end()`, `take_frame_end()` (public, as
  `wgpu::wgc::kui`), a thread-local slot, and `recording()`, which downcasts
  a hal encoder to Metal's and retains the command buffer it is recording
  into (wgpu-hal's public `CommandEncoder::raw_command_buffer`).
- `src/command/mod.rs`: `InnerCommandEncoder::kui_last`, the buffer last
  appended to `list`, noted before its encoder closes: in `close`,
  `close_if_open`, and `close_and_insert_at` when the index is the end of the
  list. A pass's transition buffer (`close_and_swap`) is inserted before the
  pass, so it never counts.
- `src/device/queue.rs`: `Queue::submit` takes each command buffer's
  `kui_last` after its deferred query resolves and before the transit buffer
  (pushed to the front) and the present barrier (pushed to the back) join,
  keeps the newest command buffer's that recorded one, and stores it in the
  thread's slot after `submission.submit` succeeds, only if the thread armed.
  A submit that noted none clears the slot, so a later submit's work is
  never read as ended by an earlier submit's buffer.
- `Cargo.toml`: the `metal` feature also enables `objc2` 0.6 and
  `objc2-metal` 0.3 (`MTLCommandBuffer`), which wgpu-hal already uses, so
  `Cargo.lock` gains two dependency edges and no package.

Cost per appended buffer: one downcast, one retain and one release; per
submit, two thread-local reads. No allocation.

**Why.** KUI reads each frame's GPU end from Metal's `GPUEndTime`
(`crates/kui-host/src/graphics/gpu_completion.rs`). A sentinel committed
after the frame either may end first (an empty one shares nothing with the
frame) or costs the frame thread a blit copy (the sync word, about 20 µs).
The frame's own last command buffer ends exactly when the frame's last
recorded work does, and costs nothing to commit. wgpu-hal 30 keeps a
finished command buffer's Metal handle private (`metal::CommandBuffer::raw`),
and the submit's last buffer is not the frame's: wgpu-core appends an empty
"(wgpu internal) Present" barrier buffer after a drawable's frame, which is
also where wgpu-hal hangs its fence, and which Metal stamps tens of µs after
the frame. So the handle is retained while its encoder is still open, and
taken before wgpu-core's own buffers join.

**Rules it relies on.** wgpu-core appends a command buffer's raw buffers in
submission order except for the inserts named above; a command buffer is
encoded (in `finish`) before it is submitted; the submit runs on the thread
that armed. KUI's tests pin the first two
(`crates/kui-host/src/graphics/gpu_completion/tests/stand_in.rs`: the
captured buffer is the raw stand-in's own buffer, and through the wgpu API
the buffer after the frame's last pass, never a pass's, the transit's or an
empty command buffer's after it; `surface.rs`: through a real drawable, the
frame's "kui-frame" buffer, not the present barrier).

**Upstream path.** Two small PRs would make this patch unnecessary (check
trunk and the issue tracker first):
1. wgpu-hal: a public raw accessor on `metal::CommandBuffer`, mirroring
   `CommandEncoder::raw_command_buffer` and `Buffer::raw_handle` (#10924).
2. wgpu / wgpu-core: `CommandBuffer::as_hal(|bufs: &[&A::CommandBuffer]| ..)`.
   wgpu-core 30 encodes in `finish`, so a frame's last buffer is
   `bufs.last()` before submit; the transit and present buffers only appear
   at submit.
With both, KUI reads the last buffer before its submit and needs no
thread-local; the thread-local itself is not upstreamable.

To check the tree against the registry:
`diff -r ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-core-30.0.2 vendor/wgpu-core`
lists only `.cargo-ok`, this file, the `resource.rs` hunks, `src/kui.rs` and
the hunks above.

## When to remove it

- Change 1: when KUI moves to a wgpu release whose wgpu-core contains PR
  9958, a 30.0.x backport (requested on the PR) or wgpu 31; run the ignored
  test above, which must still pass.
- Change 2: only when both upstream PRs above have shipped (not in wgpu 31 as
  of 2026-11-21) and kui-host reads the last buffer through them. Until then,
  re-apply it at every wgpu bump, 31 included; kui-host's `wgpu-frame-end`
  feature (on by default) is the only user, and without it the host falls
  back to a sentinel (copying the sync word when the ring has one).

Delete `vendor/wgpu-core` and the `[patch.crates-io]` entry (and the
`exclude` line, if nothing else is vendored) only when neither change is
needed. Then run `cargo update -p wgpu-core` (or the wgpu upgrade itself).
