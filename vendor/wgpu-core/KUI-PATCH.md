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
  build rooted in another workspace that depends on KUI's crates would get the
  unfixed registry wgpu-core unless it repeats the entry. To prevent silent
  misbuilds on any platform or feature set (F-214), `src/lib.rs` exports an
  unconditional `#[doc(hidden)] pub const KUI_WGPU_CORE_PATCH: u32 = 2;`
  (bumped on every change under `vendor/wgpu-core`) checked via
  `const _: () = assert!(wgpu::wgc::KUI_WGPU_CORE_PATCH == 2);` in
  `crates/kui-render/src/device.rs`, so an outside workspace that omits the
  `[patch.crates-io]` entry — or pins a stale vendor revision — fails to
  compile. See `docs/v2/outside-workspace.md` and
  `crates/kui-render/tests/vendored_wgpu_core.rs`.

## The changes

Two changes. The plain copy and change 1 are a commit each, so `git show`
of change 1's commit is exactly that change; change 2 is its first commit
and the ones after it that rework it (`git log -- vendor/wgpu-core`).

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

**What.** `Queue::submit` hands the submitting thread, if the thread asked
for them, the Metal command buffers that the submit's own commands were
recorded in. All of it is `cfg(all(metal, feature = "std"))`; other
backends and platforms build as published. The F-249 review reworked it
from the last recorded buffer to every one.

- `src/kui.rs` (new): `arm_frame_end()` and
  `take_frame_ends(&mut Vec<FrameEnd>)` (public, as `wgpu::wgc::kui`), a
  thread-local armed flag and set, `note()`, which downcasts a hal encoder
  to Metal's and retains the command buffer it is recording into (wgpu-hal's
  public `CommandEncoder::raw_command_buffer`), and `record()`.
- `src/command/mod.rs`: `InnerCommandEncoder::kui_notes`, every buffer
  added to `list`, noted before its encoder closes: in `close`,
  `close_if_open` and `close_and_insert_at` (each pass's buffer, each run
  of commands outside a pass, each deferred query resolve), but not in
  `close_and_swap`, a pass's "(wgpu internal) Pre Pass" buffer.
- `src/device/queue.rs`: `Queue::submit` takes each command buffer's notes
  after its deferred query resolves and before the transit buffer (pushed
  to the front) and the present barrier (pushed to the back) join, so the
  encoder notes neither; after `submission.submit` succeeds it adds them all
  to the thread's set, only if the thread armed (else drops them). A thread
  that armed and whose submits noted nothing takes an empty set: no sample,
  never an earlier submit's buffers. PendingWrites' encoder notes nothing.
- `Cargo.toml`: the `metal` feature also enables `objc2` 0.6 and
  `objc2-metal` 0.3 (`MTLCommandBuffer`), which wgpu-hal already uses, so
  `Cargo.lock` gains two dependency edges and no package.

**Not noted, and why that never reads early.** Each excluded buffer holds
only work that a noted buffer touching the same resource waits for through
Metal's hazard tracking (wgpu-hal 30 makes every buffer and texture
tracked; only bindless argument buffers are untracked, and they hold ids):
a "Pre Pass" buffer (discarded-texture zero-fills and indirect-draw
validation for its pass; Metal's transitions and query resets are no-ops),
the transit buffer (zero-fills of uninitialised memory the command buffer
uses) and pending writes (`write_buffer`/`write_texture` uploads). The
present barrier is empty. An empty buffer is stamped when Metal retires it,
measured up to about 300 µs after the frame's last work, so noting them
would only read late; KUI's surface test saw a pre-encoded sentinel ending
before a "Pre Pass" buffer's stamp on most runs until it was excluded. An
empty buffer that is noted (a debug group's pop after the last pass opens
one) still reads late, tens of µs, never early.

Cost: every Metal encoder pays it, armed or not (there is no runtime
switch, which would cost a check on every close instead): per noted buffer
one downcast, one retain and a push into a `SmallVec` held inline up to four
per command buffer (its room grows past that, and is kept), and one release
when the set or the dropped notes go; per encoder, a thread-local read for
its notes box; per submit, the notes' moves and a few thread-local reads.
The encoder holds the notes boxed: inline, they grew every structure an
encoder moves through (six copies a frame) by 48 bytes, 288 bytes a frame
on KUI's render rows, where the box costs 8 a copy. The box comes from the
creating thread's spares and goes back to the submitting thread's (at most
eight kept), and the caller hands back the previous `Vec` on
`take_frame_ends`, so a steady frame that creates and submits its encoders
on one thread allocates nothing on either side.

**Why.** KUI reads each frame's GPU end from Metal's `GPUEndTime`
(`crates/kui-host/src/graphics/gpu_completion.rs`). A sentinel committed
after the frame either may end first (an empty one shares nothing with the
frame) or costs the frame thread a blit copy (the sync word, about 4.5 µs).
Metal may overlap a queue's command buffers, so a frame's last buffer can
end before an earlier one (a trailing command after the last pass gets its
own buffer, and a light command buffer submitted after a heavy one ended
first on 38 to 40 of 40 frames in KUI's test): the latest end over every
buffer the frame recorded is its GPU end, and costs nothing to commit.
wgpu-hal 30 keeps a finished command buffer's Metal handle private
(`metal::CommandBuffer::raw`), and the submit's last buffer is not the
frame's: wgpu-core appends an empty "(wgpu internal) Present" barrier buffer
after a drawable's frame, which wgpu-hal relabels "(wgpu internal) Signal"
and hangs its fence on, and which Metal stamps tens of µs after the frame.
So each handle is retained while its encoder is still open, and taken
before wgpu-core's own buffers join.

**Rules it relies on.** wgpu-core adds a command buffer's raw buffers only
through the closes named above; a command buffer is encoded (in `finish`)
before it is submitted; the submit runs on the thread that armed; Metal's
hazard tracking orders the excluded buffers' work before the noted work
that uses it. KUI's tests pin the first three
(`crates/kui-host/src/graphics/gpu_completion/tests/gpu_end.rs`: the set is
the raw stand-in frame's own buffer; through the wgpu API, each pass's and
each run of commands outside a pass, a trailing one included, and no "Pre
Pass", transit or present buffer; every command buffer and every submit
since the arm; nothing for a submit on another thread or none at all; the
set's latest end bounded by a sync-word copy committed after the submit.
`surface.rs`: through a real drawable, the passes' and the "kui-frame"
buffer, not the present barrier).

**Upstream path.** Two small PRs would make this patch unnecessary (check
trunk and the issue tracker first):
1. wgpu-hal: a public raw accessor on `metal::CommandBuffer`, mirroring
   `CommandEncoder::raw_command_buffer` and `Buffer::raw_handle` (#10924).
2. wgpu / wgpu-core: `CommandBuffer::as_hal(|bufs: &[&A::CommandBuffer]| ..)`.
   wgpu-core 30 encodes in `finish`, so a frame's buffers are `bufs` before
   submit; the transit and present buffers only appear at submit. The
   "Pre Pass" buffers are among `bufs`, so the accessor would also have to
   mark them (or KUI accepts their late stamps).
With both, KUI retains the buffers before its submit and needs no
thread-local; the thread-local itself is not upstreamable.

To check the tree against the registry:
`diff -r ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-core-30.0.2 vendor/wgpu-core`
lists only `.cargo-ok`, this file, the `resource.rs` hunks, `src/kui.rs`,
the module and `KUI_WGPU_CORE_PATCH` marker lines in `src/lib.rs` and
the hunks above.

## When to remove it

- Change 1: when KUI moves to a wgpu release whose wgpu-core contains PR
  9958, a 30.0.x backport (requested on the PR) or wgpu 31; run the ignored
  test above, which must still pass.
- Change 2: only when both upstream PRs above have shipped (not in wgpu 31 as
  of 2026-11-21) and kui-host reads the last buffer through them. Until then,
  re-apply it at every wgpu bump, 31 included; kui-host's `wgpu-frame-end`
  feature (on by default) is the only user. With it, `GpuEndSource::FrameEnd`
  is every ring's default on macOS (F-253; `GpuEndSource::DEFAULT`); without
  it the default is the sentinel, and a ring set to `FrameEnd` measures
  nothing (no sample, each frame a miss); the sentinel sources need no
  patch.

Delete `vendor/wgpu-core` and the `[patch.crates-io]` entry (and the
`exclude` line, if nothing else is vendored) only when neither change is
needed. Then run `cargo update -p wgpu-core` (or the wgpu upgrade itself).
