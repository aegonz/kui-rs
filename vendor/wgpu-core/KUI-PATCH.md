# wgpu-core 31.0.1, patched for KUI

## What this is

- **Crate:** `wgpu-core`, version **31.0.1**, the package published on
  crates.io. It was copied from the published archive
  `wgpu-core-31.0.1.crate` (unpacked, without cargo's `.cargo-ok` unpack
  marker), and is byte-identical to it: sha256
  `6db6d9be1e22e62742c9471baaa551f6a24accc60ae49deb1c57e43555072827`, the
  checksum cargo recorded for the registry package in KUI's `Cargo.lock`
  before the `[patch]` entry took it over. The archive's
  `.cargo_vcs_info.json` names the upstream commit it was cut from.
- It is the published package, not a git checkout, so its `Cargo.toml` names
  `wgpu-hal`, `wgpu-types`, `naga` and `wgpu-sync` by crates.io version: only
  `wgpu-core` is built from this tree, and there is still one copy of each of
  the others.
- The root `Cargo.toml` wires it in with
  `[patch.crates-io] wgpu-core = { path = "vendor/wgpu-core" }`. A `[patch]`
  path is not a workspace member, so workspace clippy and lints never reach
  it; `exclude = ["vendor"]` keeps it out of the workspace even if a path
  dependency ever names it. The floor's fmt step skips `vendor/` too
  (`scripts/v2-floor-check.sh`).
- Cargo reads `[patch]` only from the manifest at the root of a build. A
  build rooted in another workspace that depends on KUI's crates would get the
  unpatched registry wgpu-core unless it repeats the entry. To prevent silent
  misbuilds on any platform or feature set (F-214), `src/lib.rs` exports an
  unconditional `#[doc(hidden)] pub const KUI_WGPU_CORE_PATCH: u32 = 5;`
  (bumped on every change under `vendor/wgpu-core`; 4 on the move to
  31.0.1, 5 with change 4) checked via
  `const _: () = assert!(wgpu::wgc::KUI_WGPU_CORE_PATCH == 5);` in
  `crates/kui-render/src/device.rs`, so an outside workspace that omits the
  `[patch.crates-io]` entry — or pins a stale vendor revision — fails to
  compile. See `docs/v2/outside-workspace.md` and
  `crates/kui-render/tests/vendored_wgpu_core.rs`.

## The changes

Three changes, numbered as before the move to 31.0.1 (change 1 shipped
upstream). The plain copy is one commit, change 2 is one commit, change 3
is one commit with the `KUI_WGPU_CORE_PATCH` bump to 4, and change 4 is one
commit with the bump to 5 (`git log -- vendor/wgpu-core`), so `git show` of
each change's commit is exactly that change, with its test and docs.

### 1. The poll-race fix (upstream PR 9958): retired

**gfx-rs/wgpu PR 9958** (a spurious assertion failure in `Device::maintain`
when threads race to poll one device) ships in wgpu-core 31.0.0, so this copy
no longer carries it: `Device::maintain` in `src/device/resource.rs` is
published 31.0.1 code. `crates/kui-render/tests/wgpu_poll_race.rs` now
guards the fix: two threads poll one device with no lock of KUI's. It is
ignored by default (it runs for seconds); run it with `--ignored` on every
wgpu move, as it was on the move to 31.0.1.

kui-render's device-wide maintain lock (`DeviceShared`), the workaround KUI
used before the fix, is still in place; removing it is a later, measured
change. Its other job (F-284) also changes in 31: wgpu-core 30's surface
configure waited for the device to go idle and failed (`GpuWaitTimeout`)
when another thread submitted meanwhile; 31's `Surface::configure`
(`src/instance.rs`) waits for the work submitted before it, takes no error
from a newer submit, and holds `command_indices` across the hal unconfigure
and configure. The lock still keeps KUI's own submission ring and epochs
in step with the queue.

### 2. The frame-end capture (KUI, F-249)

**What.** `Queue::submit` hands the submitting thread, if the thread asked
for them, the Metal command buffers that the submit's own commands were
recorded in. All of it is `cfg(all(metal, feature = "std"))`; other
backends and platforms build as published.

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
  `close_and_push_front` (`close_and_insert_at(0)`) is used only for the
  submit's own "(wgpu internal) Transit" buffer and the pending writes'
  "(wgpu internal) PendingWrites Transit" buffer (new in 31); neither
  encoder takes notes by then.
- `src/device/queue.rs`: `Queue::submit_inner` takes each command buffer's
  notes after its deferred query resolves and before the transit buffer
  (pushed to the front) and the "(wgpu internal) Finalize" buffer (pushed
  to the back; 30's "(wgpu internal) Present") join, so the encoder notes
  neither; after `submission.submit` succeeds it adds them all to the
  thread's set, only if the thread armed (else drops them). A thread that
  armed and whose submits noted nothing takes an empty set: no sample,
  never an earlier submit's buffers. PendingWrites' encoder notes nothing.
- `Cargo.toml`: the `metal` feature also enables `objc2` 0.6 and
  `objc2-metal` 0.3 (`MTLCommandBuffer`), which wgpu-hal already uses, so
  `Cargo.lock` gains two dependency edges and no package.

**Not noted, and why that never reads early** (while KUI discards no 3D
depth slice: see the Finalize buffer below). Each excluded buffer holds
only work that a noted buffer touching the same resource waits for through
Metal's hazard tracking (wgpu-hal 31, like 30, makes every buffer and
texture tracked: `HazardTrackingModeUntracked` is still a TODO in its
`metal/device.rs`; only bindless argument buffers are untracked, and they
hold ids):
- a "Pre Pass" buffer: discarded-texture zero-fills and indirect-draw
  validation for its pass, and in 31 Metal's indirect-command-buffer
  generation for indirect multi-draws, which KUI does not use (re-check this
  rule before it does); Metal's transitions and query resets are no-ops;
- the transit buffer: zero-fills of uninitialised memory the command buffer
  uses;
- the Finalize buffer: the transition to PRESENT (a no-op on Metal) and the
  clears of discarded depth slices (new in 31; KUI renders to no 3D
  texture), made only when the frame used a drawable or discarded a slice.
  Those clears run after the frame's passes and nothing of the frame waits
  for them, so a frame that discarded a slice would read early: re-check
  this rule before KUI renders to a 3D texture;
- pending writes (`write_buffer`/`write_texture` uploads and, new in 31,
  their batch's hoisted barriers in a "PendingWrites Transit" buffer).

An empty buffer is stamped when Metal retires it, measured up to about 300
µs after the frame's last work, so noting them would only read late; KUI's
surface test saw a pre-encoded sentinel ending before a "Pre Pass" buffer's
stamp on most runs until it was excluded. An empty buffer that is noted (a
debug group's pop after the last pass opens one) still reads late, tens of
µs, never early.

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
wgpu-hal 31 keeps a finished command buffer's Metal handle private
(`metal::CommandBuffer::raw`), and the submit's last buffer is not the
frame's: wgpu-core appends the "(wgpu internal) Finalize" buffer after a
drawable's frame, which wgpu-hal relabels "(wgpu internal) Signal" and
hangs its fence on (since upstream PR 10570, a completion handler that
raises the fence's value), and which Metal stamps tens of µs after the
frame. So each handle is retained while its encoder is still open, and taken
before wgpu-core's own buffers join.

**Rules it relies on.** wgpu-core adds a command buffer's raw buffers only
through the closes named above; a command buffer is encoded (in `finish`)
before it is submitted; the submit runs on the thread that armed; Metal's
hazard tracking orders the excluded buffers' work before the noted work
that uses it. KUI's tests pin the first three
(`crates/kui-host/src/graphics/gpu_completion/tests/gpu_end.rs`: the set is
the raw stand-in frame's own buffer; through the wgpu API, each pass's and
each run of commands outside a pass, a trailing one included, and no "Pre
Pass", transit or Finalize buffer; every command buffer and every submit
since the arm; nothing for a submit on another thread or none at all; the
set's latest end bounded by a sync-word copy committed after the submit.
`surface.rs`: through a real drawable, the passes' and the "kui-frame"
buffer, not the Finalize buffer).

**Upstream path.** Two small PRs would make this patch unnecessary (check
trunk and the issue tracker first):
1. wgpu-hal: a public raw accessor on `metal::CommandBuffer`, mirroring
   `CommandEncoder::raw_command_buffer` and `Buffer::raw_handle` (#10924,
   which shipped in 31.0.0; the command buffer's accessor did not).
2. wgpu / wgpu-core: `CommandBuffer::as_hal(|bufs: &[&A::CommandBuffer]| ..)`.
   wgpu-core 31 encodes in `finish`, so a frame's buffers are `bufs` before
   submit; the transit and Finalize buffers only appear at submit. The
   "Pre Pass" buffers are among `bufs`, so the accessor would also have to
   mark them (or KUI accepts their late stamps).
With both, KUI retains the buffers before its submit and needs no
thread-local; the thread-local itself is not upstreamable.

### 3. The present's own submit (F-448, upstream PR 11101)

**What.** `src/present.rs`, in `Queue::present_with_damage` (31 renamed
`Queue::present`'s body; `present` calls it with no damage rects): call
`prepare_surface_texture_for_present` only for a drawable that was never
initialised, or one that `pending_writes` holds. It is **gfx-rs/wgpu PR
11101** as of its commit `ca23c2a` (open, not merged, head unchanged as of
2026-12-08): its one hunk applies to 31.0.1's `present.rs` at the line it
names on trunk, with no fuzz, and KUI adds only two comment lines marking it.
The other path, the clear of a drawable never drawn and the transition and
submit of a drawable `write_texture` wrote, runs as published.

**Damage rects.** 31's present takes damage rects (upstream PR 10152): it
clips them to the surface before the hunk and hands them to
`hal::Queue::present` after it. The hunk does not read them, and wgpu-hal
31's Metal present ignores them (`_damage_rects`). KUI presents with none.

**Why.** The frame's own `Queue::submit` already moves the drawable to
PRESENT in the device tracker (its Finalize buffer's transition,
`src/device/queue.rs`; for a submit of one command buffer, the first rule
below). `prepare_surface_texture_for_present` then sets it
to PRESENT again and returns early when that yields no transition, but the
tracker skips a same-state transition only for a backend's ordered usages
(`skip_barrier`, `src/track/mod.rs`), and no backend orders PRESENT
(Metal's are `INCLUSIVE | COLOR_TARGET | DEPTH_WRITE | STENCIL_WRITE` in
wgpu-hal 31). So the early return never fires: every present encodes an
empty barrier into the pending writes' encoder and submits it, inside the
present call, the frame's latency-critical step. That is a Metal command
buffer more a frame, with its fence signal and completion handler, and 15
allocations (counted on 30.0.2). The submit also runs outside kui-render's
device maintain lock (`DeviceShared`); on 30 it could fail another window's
surface configure (`GpuWaitTimeout`, the note on change 1), which 31's
configure no longer does. Upstream tracks
it as **gfx-rs/wgpu#9937** (present's wall time regressed in wgpu 30, from
#9361, the fix for #6748); 31.0.1's `prepare_surface_texture_for_present`
still allocates a submission and submits the barrier.

**Numbers (measured on 30.0.2, 2026-11-28).** KUI's probe, a scratch test
kept outside the tree, draws one triangle a frame into a bare
`CAMetalLayer` with no window, through the window surface's own device,
queue and submit. On the frame thread it reads each wgpu site's
allocations and the wall time of `queue.present`, and it counts every
Metal `commit` in the process. The figures below come from three
interleaved runs of each shape, 4,000 frames per run. Every other frame was
held 300 µs before its present, as a paced frame is. The machine was shared
and loaded (load average 6 to 25, other builds running):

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
fastest frame repeat exactly or nearly so. On 31.0.1 the change is the same
skip of the same submit; KUI's allocation rows and timing check measure it
there.

**The other shape.** The council proposed dropping transitions whose
`from == to` before `pending.is_empty()` in
`prepare_surface_texture_for_present` (closed PR #10689's change). It was
measured beside this one on 30.0.2. It also allocates nothing at the
present, and with either shape a frame commits 5 Metal command buffers
instead of 6, one of them at the present. But every present of the other
shape still runs `prepare_surface_texture_for_present`: it takes the snatch
lock to read, takes `command_indices` and claims a submission number it
never submits, and takes the device tracker's lock. Both shapes read the
drawable's initialisation status and take the pending writes' lock once a
present, and both take `command_indices` once for the hal present call.
The other shape's fastest frame is 1.50 µs, its median and p90 9.2 / 17.9
µs unpaced and 19.2 / 43.4 µs paced. This shape is as fast or faster,
handles the `write_texture`-only present, and is the one upstream is
reviewing.

**Rules it relies on.**
- A submit of **one** command buffer that uses a drawable leaves it in
  PRESENT in the device tracker, and only pending writes move it out again
  before the present. wgpu-core 31 splits `Queue::submit` into two loops:
  the first validates every command buffer and gathers the surface textures
  they all used, the second bakes them in order, and the **first** baked
  buffer's Finalize moves every gathered texture to PRESENT and resets the
  set. A later command buffer of the same submit that draws the drawable
  moves it out of PRESENT in its transit and gets no Finalize, so the
  tracker ends in its draw state, and the patched present skips the only
  call that would repair it (wgpu-core 30 validated and baked each command
  buffer in one loop, each with its own "(wgpu internal) Present" buffer,
  31's Finalize). KUI keeps the rule by submitting one command buffer a
  submit (`DeviceShared::submit`, kui-host's `Submit`). On Metal the missed
  transition would encode nothing; on Vulkan or DX12 it would present from
  the wrong layout. Re-check this rule before any multi-buffer submit or any
  non-Metal backend. Upstream PR 11101's hunk is this one, so it rests on
  the same rule.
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
On the unpatched copy it fails on the rendered frames (submissions 1, 3,
5).

**Upstream path.** Drop this change when KUI moves to a wgpu release with
PR 11101 or another fix for #9937 (not in 31.0.1 or trunk as of
2026-12-08). Closed PR gfx-rs/wgpu#10689 made the other shape's change, and
was closed under the project's policy on LLM-written descriptions, not on
its merits. Any comment KUI posts upstream must be the owner's own words.

### 4. A one-buffer submit's lists (KUI, DEP-2)

**What.** `src/device/queue.rs`, in `Queue::submit_inner`, two lines of
published code changed and comments marking them:
- the baked command buffers are a `SmallVec<[BakedCommands; 1]>` (published:
  `Vec::with_capacity(command_buffers.len())`), so one command buffer's
  stays inline;
- once every command buffer has validated, and only when the submit has
  any, `submission.executions.reserve_exact(command_buffers.len() + 1)`:
  room for each command buffer's encoder and for the pending writes'
  encoder, which `submit_pending_submission` inserts in front when
  `write_buffer` or `write_texture` recorded anything (published: the list
  starts empty and its first push grows it to four slots).

**Why.** wgpu-core 31 bakes every command buffer of a submit before
encoding any (30 did both in one loop), into a list allocated each submit:
928 bytes for KUI's one buffer, a cost on the frame thread that 30 did not
have. The in-flight list's four slots of 920 bytes (872 on 30) are three
more than KUI's submit uses, or two with pending writes. Measured on the
render bench's scene frames: one allocation and 2,768 bytes fewer a submit,
which puts wgpu 31's bytes a frame below 30's (the move to 31 had added
1,072 to 1,080). The frame thread does one malloc and free fewer and moves
the baked commands within its stack instead of through the heap.

**Rules it relies on.** None new: the same values in the same order; a
submit of several command buffers spills the list to the heap as
published; an error before the reserve allocates nothing more, and one after
it drops the reserved room with the submission; a submit with no command
buffer reserves nothing, so its pending writes' encoder grows the list as
published. KUI's test `crates/kui-render-bench/tests/submit_alloc.rs`
bounds a steady submit's allocations and bytes for one command buffer,
for one after a `write_buffer`, and for none; each way of losing the
change exceeds one bound.

**Upstream path.** It is a general win for single-buffer submits, the
common case. If the owner chooses to propose it, it is these two lines in
`submit_inner`, in the owner's words; until then, re-apply it at every wgpu
bump, and drop it when a release makes the lists cheaper another way.

## Checking the tree

`diff -r ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-core-31.0.1 vendor/wgpu-core`
lists only `.cargo-ok`, this file, `src/kui.rs`, change 2's `Cargo.toml`,
`src/command/mod.rs` and `src/device/queue.rs` hunks, the module and
`KUI_WGPU_CORE_PATCH` marker lines in `src/lib.rs`, change 3's
`present.rs` hunk, and change 4's two lines (and their comments) in
`src/device/queue.rs`.

## When to remove it

- Change 1: gone (shipped in wgpu 31.0.0).
- Change 2: only when both upstream PRs above have shipped (not in wgpu
  31.0.1) and kui-host reads the frame's buffers through them. Until then,
  re-apply it at every wgpu bump; kui-host's `wgpu-frame-end` feature (on
  by default) is the only user. With it, `GpuEndSource::FrameEnd` is every
  ring's default on macOS (F-253; `GpuEndSource::DEFAULT`); without it the
  default is the sentinel, and a ring set to `FrameEnd` measures nothing (no
  sample, each frame a miss); the sentinel sources need no patch.
- Change 3: when KUI moves to a wgpu release with PR 11101 or another fix
  for #9937 (none as of 2026-12-08); KUI's test above must still pass. Until
  then, re-apply it at every wgpu bump.
- Change 4: when a wgpu release allocates neither list for a one-buffer
  submit; `submit_alloc.rs` re-measures it at every bump.

Delete `vendor/wgpu-core` and the `[patch.crates-io]` entry (and the
`exclude` line, if nothing else is vendored) only when no change is
needed. Then run `cargo update -p wgpu-core` (or the wgpu upgrade itself).
