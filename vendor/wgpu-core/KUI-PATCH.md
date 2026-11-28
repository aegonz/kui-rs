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
  unconditional `#[doc(hidden)] pub const KUI_WGPU_CORE_PATCH: u32 = 3;`
  (bumped on every change under `vendor/wgpu-core`) checked via
  `const _: () = assert!(wgpu::wgc::KUI_WGPU_CORE_PATCH == 3);` in
  `crates/kui-render/src/device.rs`, so an outside workspace that omits the
  `[patch.crates-io]` entry — or pins a stale vendor revision — fails to
  compile. See `docs/v2/outside-workspace.md` and
  `crates/kui-render/tests/vendored_wgpu_core.rs`.

## The changes

Three changes. The plain copy and change 1 are a commit each, so `git show`
of change 1's commit is exactly that change; change 2 is its first commit
and the ones after it that rework it; change 3 is one commit, with the
`KUI_WGPU_CORE_PATCH` bump (`git log -- vendor/wgpu-core`).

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

### 3. The present's own submit (F-448, upstream PR 11101)

**What.** `src/present.rs`, in `Queue::present`: call
`prepare_surface_texture_for_present` only for a drawable that was never
initialised, or one that `pending_writes` holds. It is **gfx-rs/wgpu PR
11101** as of its commit `ca23c2a` (open, not merged as of 2026-11-27):
its one hunk applies to 30.0.2's `present.rs` 58 lines earlier than on
trunk, with no fuzz, and KUI adds only a comment line marking it. The
other path, the clear of a drawable never drawn and the transition and
submit of a drawable `write_texture` wrote, runs as published.

**Why.** The frame's own `Queue::submit` already moves the drawable to
PRESENT in the device tracker (its "(wgpu internal) Present" barrier,
`src/device/queue.rs`). `prepare_surface_texture_for_present` then sets it
to PRESENT again and returns early when that yields no transition, but the
tracker skips a same-state transition only for a backend's ordered usages
(`skip_barrier`, `src/track/mod.rs`), and no backend orders PRESENT
(Metal's are `INCLUSIVE | COLOR_TARGET | DEPTH_STENCIL_WRITE`). So the early
return never fired: every present encoded an empty barrier into the pending
writes' encoder and submitted it, inside the present call, the frame's
latency-critical step. That is a Metal command buffer more a frame, with its
fence signal and completion handler, and 15 allocations. The submit also
ran outside kui-render's device maintain lock (`DeviceShared`), so it could
fail another window's surface configure (`GpuWaitTimeout`, the note on
change 1). Upstream tracks it as **gfx-rs/wgpu#9937** (present's wall time
regressed in wgpu 30, from #9361, the fix for #6748).

**Numbers.** KUI's probe, a scratch test kept as a diff
(`target/f448/probe.patch` in F-448's lane), draws one triangle a frame
into a bare `CAMetalLayer` with no window, through the window surface's
own device, queue and submit. On the frame thread it reads each wgpu
site's allocations and the wall time of `queue.present`, and it counts
every Metal `commit` in the process. The figures below come from three
interleaved runs of each shape, 4,000 frames per run. Every other frame was
held 300 µs before its present, as a paced frame is. The machine was shared
and loaded (2026-11-28, load average 6 to 25, other lanes building):

| | Unpatched | This change |
| --- | --- | --- |
| Allocations at `queue.present` | 15 | 0 |
| Allocations a frame, every site | 60 | 45 |
| Metal command buffers a frame | 6 | 5 |
| `queue.present`, median / p90, unpaced | 11.0 / 31.0 µs | 5.4 / 16.8 µs |
| The same, paced | 17.9 / 49.3 µs | 11.1 / 27.2 µs |
| Fastest frame | 2.75 µs | 1.25 µs |

The wall times move with the load: single runs' medians range from 3.8 to
13 µs. Read them as "about half". The allocations, the buffers and the
fastest frame repeat exactly or nearly so.

**The other shape.** The council proposed dropping transitions whose
`from == to` before `pending.is_empty()` in
`prepare_surface_texture_for_present` (closed PR #10689's change). It was
measured beside this one. It also allocates nothing at the present, and
with either shape a frame commits 5 Metal command buffers instead of 6, one
of them at the present. But every present of the other shape still runs
`prepare_surface_texture_for_present`: it takes the snatch lock to read,
takes `command_indices` and claims a submission number it never submits,
and takes the device tracker's lock. Both shapes read the drawable's
initialisation status and take the pending writes' lock once a present, and
both take `command_indices` once for the hal present call. The other
shape's fastest frame is 1.50 µs, its median and p90 9.2 / 17.9 µs
unpaced and 19.2 / 43.4 µs paced. This shape is as fast or faster, handles
the `write_texture`-only present, and is the one upstream is reviewing.

**Rules it relies on.**
- A submit that uses a drawable leaves it in PRESENT in the device tracker
  (`Queue::submit` transitions every surface texture its command buffers
  used), and only pending writes move it out again before the present.
- `pending_writes` holds a drawable from a `write_texture` (and its
  zero-fill) until the next submit takes it.
- A drawable's initialisation status is what the clear checks: a drawable
  that no submit or write initialised still takes the clear.
- The frame's own submission keeps the drawable alive until its GPU work is
  done (its trackers hold it), so the skipped path's `insert_texture` is
  not needed for that.
- On Metal the skipped PRESENT → PRESENT barrier encoded nothing
  (`transition_textures` is a no-op).

KUI's test, `a_drawable_written_only_by_write_texture_still_presents_its_copy`
(`crates/kui-host/src/graphics/surface.rs`), pins the first three: three
rendered frames' submissions are consecutive numbers, so no present between
them submitted; then a drawable written only by `write_texture` is
presented with no submit between, its present makes exactly one
submission, and the drawable read back on wgpu's Metal queue after the
device goes idle holds the written texels; then a drawable nothing wrote is
presented, its present makes exactly one submission, and it reads back all
zero (the #6748 clear). Without the `pending_writes` check (#11101 before
`ca23c2a`) that copy is still unsubmitted then, and the test fails on the
texels. Without the initialisation check it fails on the undrawn drawable.
On the unpatched copy and on the other shape it fails on the rendered
frames (submissions 1, 3, 5).

**Upstream path.** Drop this change when KUI moves to a wgpu release with
PR 11101 or another fix for #9937 (not in 30.0.2 or trunk as of
2026-11-27). Closed PR gfx-rs/wgpu#10689 made the other shape's change, and
was closed under the project's policy on LLM-written descriptions, not on
its merits. Any comment KUI posts upstream must be the owner's own words.

## Checking the tree

`diff -r ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-core-30.0.2 vendor/wgpu-core`
lists only `.cargo-ok`, this file, change 1's `resource.rs` hunks,
`src/kui.rs`, the module and `KUI_WGPU_CORE_PATCH` marker lines in
`src/lib.rs`, change 2's hunks and change 3's `present.rs` hunk.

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
- Change 3: when KUI moves to a wgpu release with PR 11101 or another fix
  for #9937 (none as of 2026-11-27); KUI's test above must still pass. Until
  then, re-apply it at every wgpu bump.

Delete `vendor/wgpu-core` and the `[patch.crates-io]` entry (and the
`exclude` line, if nothing else is vendored) only when no change is
needed. Then run `cargo update -p wgpu-core` (or the wgpu upgrade itself).
