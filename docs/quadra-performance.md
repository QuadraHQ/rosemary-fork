# Performance and compatibility plan (Quadra fork)

Work queued for the `quadra-vr` branch. None of it is upstream. Each item lists
the evidence behind it and whether it has been measured. Upstream's rules apply
throughout: no Roblox-specific hacks, and a deliberate inaccuracy is marked
`FIXME (ACCURACY)`.

## What the numbers say

Benchmarks from 2026-12-07 to 2026-12-09 (`~/Documents/QuadraHQ/bench-2026120*`,
Ryzen 5800X + RTX 3060 Ti, uncapped Roblox): about 250 fps with GPU utilisation
of only 61-69% (around 177 W). The limit was the game's **main thread**, one
core. On a 16-thread CPU that reads as roughly 6% total CPU, so the CPU *looks*
idle while it is the bottleneck. A main-thread profile (`bench-20261209/fp-stand.txt`)
splits it as: Roblox's own code 58%, Rosemary 21% (mostly Metal binding), NVIDIA
driver 8%.

Those runs predate `0d404b28` (2026-12-10, shipped in `v0.5.0-quadra.9`),
which moved descriptor, barrier and draw recording to a recorder thread (on by
default with 4+ processors; `ROSEMARY_METAL_RECORDER_THREAD=0` disables it). Its
commit measured 18-24% higher average fps than quadra.8, with the 1% low
unchanged. Rosemary's main-thread share is lower now than the profile shows.
**Re-measure before starting any item below.**

### Baseline, 2026-12-14

Harness in `~/Documents/QuadraHQ/bench-20261214` (the 2026-12-09 harness with
fixes). Roblox 0.751, 1920x1080 window maximized to the edges, `MAILBOX`,
`scx_lavd` in gaming mode, background services stopped (other load about 10%),
three alternating rounds per variant. `q9` is `v0.5.0-quadra.9`; `m14` is
`quadra-vr` after the 2026-12-14 upstream merge.

| phase | q9 avg / 1% low | m14 avg / 1% low | change |
| --- | --- | --- | --- |
| stand | 601 / 342 | 643 / 366 | +7.1% / +6.9% |
| turn | 415 / 154 | 459 / 160 | +10.4% / +4.4% |
| walk | 501 / 265 | 554 / 274 | +10.4% / +3.5% |

GPU was 68-84% busy and the main thread 78-84% busy, with no run-queue wait:
neither is maxed. The main thread blocks about 3 times a frame for about 20% of
its time. Finding out what it waits on is the next measurement.

Setup findings:

- A niri **fullscreen** window is scanned out directly, and Roblox is then held
  to the display's refresh (165 fps here) even under `MAILBOX`. A window
  maximized to the edges is composited and is not.
- `lsfg-vk` (`~/.local/share/vulkan/implicit_layer.d`) is an implicit layer with
  no opt-in variable, so it loads into every Vulkan program, Roblox included.
  It currently fails to start (its shader DLL is missing), and while it is
  loaded MangoHud writes no frame log. The harness sets `DISABLE_LSFGVK=1`.
- MangoHud 0.8.4 writes no frame log under `no_display`; the harness shows a
  small FPS-only HUD instead.

## GPU side

1. **Honour `CAMetalLayer.displaySyncEnabled` (done, opt-in).**
   `ROSEMARY_METAL_DISPLAY_SYNC=1` paces a layer with the flag set to its
   display (`f1f40860`). The default stays uncapped. Measured 2026-12-14:
   Roblox already holds itself to the refresh rate it is told (`NSScreen`'s
   `maximumFramesPerSecond`). With no `ROSEMARY_SCREEN_REFRESH_RATE` it ran at
   165 fps (the display's rate) and 35-50% GPU with or without pacing, against
   450-650 fps and about 80% GPU when told 1000-2000 Hz. Pacing follows the
   rate the guest is told, so under an override it paces to the override. For
   Roblox the refresh-rate override is the real cap control; pacing matters
   for programs that do not limit themselves.
2. **Narrower barriers (measured, not changed).** A cause probe (2026-12-14)
   found about 6,000 full barriers a second from render passes with a
   `visibilityResultBuffer`: each pass's occlusion results are summed into the
   buffer by a compute shader, and the pass is then treated as writing memory
   it does not track. Compute encoders add about 1,200 a second; blits into
   buffers and image hazards are negligible. Narrowing the barrier after the
   summation to compute and transfer stages measured +4.2% standing, +4.9%
   turning and -0.3% walking: inside noise, because Roblox is main-thread
   bound. A correct version must also order a later pass that reads the
   visibility buffer from a vertex or fragment shader; worth building only for
   a GPU-bound setup.
3. **Fewer full-screen copies per frame.** A frame can be copied from the
   drawable to an accumulator to the swapchain, sometimes with a compositing
   shader in between. `fast_direct_layer` (`crates/metal/src/swapchain/mod.rs`)
   already skips one copy for a single full-window layer under
   `IMMEDIATE`/`MAILBOX`. Rendering straight into the swapchain image where
   that's allowed would remove the rest.
4. **Shader quality (one change made).** `ROSEMARY_METAL_PROFILE` shows one
   pipeline (`air-e93e7b50...` + `air-9b0d5109...`, about 7 draws a frame) taking
   45% of device time. Its fragment shader carried 60 `NoContraction`
   decorations from 15 `mix()` calls. `mix` now lowers to
   `fma(a, y, fma(-a, x, x))` (`4d2f9957`): exact at both ends fused or not,
   two instructions instead of four, nothing forbidding contraction. A GPU test
   checks the ends bit for bit and fails under the driver's `FMix`.

## CPU side (not Metal)

5. **Thread QoS (mostly done).** `pthread_set_qos_class_self_np` already maps
   the classes at or below default to a nice value on Linux (background 10,
   utility 5, default 0; `crates/darwin/src/pthread/mod.rs`). Two gaps remain.
   A thread moved back up from background to default needs `RLIMIT_NICE` to
   lower its nice value, and without it stays at the lower priority.
   `thread_policy_set` keeps nothing (`crates/darwin/src/mach/thread.rs`), but
   Roblox does not import it. Low priority for Roblox.
6. **Main-thread Rosemary overhead.** Profiled 2026-12-14 (m14, frame
   pointers, walking): the main thread runs 84% of the time, Roblox's own code
   71% of that and Rosemary about 15%: `buffer::mark_modified` 5.1%,
   `CommandHandle::push` 2.9%, `memcpy` 2.1%, a retain-set insert 1.2%,
   `msg_send` 1.1%. Moving the stale-range count beside its lock (`b3c5938a`)
   made no difference measurable through server-to-server noise (about 5-8%).
   Off-CPU it sleeps 16%: 10.4% idle in the run loop between Roblox's frame
   stages (about 70 us per sleep), 3.3% on Roblox's own locks, 1.5% in
   `nextDrawable`. No single Rosemary-made stall.

   `mark_modified` in detail (2026-12-15): Roblox calls `-didModifyRange:`
   about 430,000 times a second, about 200 bytes each, almost all on one ring
   buffer a frame, and 99% of calls find the eight-range list full. Keeping
   the ranges sorted (a binary search instead of two or three scans) and
   giving the lock its own cache line both left its share unchanged at about
   5% and fps level; the patch is in `bench-20261214/stale-ranges-experiment.patch`.
   The time lands on the lock's `lock cmpxchg` and unlock `xchg`, about 100 ns
   a call, and the guest's copy is cached host memory, so it is neither the
   search, false sharing with the recorder's binds, nor write-combining.
   Untested next step: see what the lock instructions wait on (e.g. with
   `mem_load` events), or avoid a locked operation per call altogether.
7. **Case-insensitive lookups (measured, no change).** A probe build counted
   about 1,000-1,500 fallback lookups over a join and 90 s of play. None found
   a file, together they read about 76,000 directory entries, and they cost
   43 ms in all. Not worth a cache.

## Compatibility

Seen in `~/.local/share/quadra/logs/roblox.log` (2026-12-13) as unresolved
imports. Still missing after the 2026-12-14 upstream merge:

8. **Foundation classes.** `ROSEMARY_NAME_MISSING_CLASSES=1` makes every
   missing class abort on its first message. The first hit, 0.28 s after
   launch, was `+[NSKeyedArchiver archivedDataWithRootObject:requiringSecureCoding:error:]`:
   Roblox keeps the `.ROBLOSECURITY` cookie it shares with Studio in the
   Keychain as an archived dictionary. `NSKeyedArchiver` and
   `NSKeyedUnarchiver` now handle property-list graphs (`3e601750`). With
   them in place, startup, a join and 90 s of play touch none of the other
   13 missing classes (`NSAssertionHandler`, `NSBackgroundActivityScheduler`,
   `NSMutableOrderedSet`, CoreML, AVCapture, Contacts, `MTLCaptureManager`).
   Still unbound and untouched on that path: ImageIO (16 functions, likely
   screenshots), VideoToolbox and CoreMedia HEVC (video encoding),
   `CVMetalTextureCache`, two CoreText type IDs, `host_processor_info` and
   `audit_token_to_pid`.
9. **libresolv's `si_*` (not needed).** Only libresolv's `dns_async_*` calls
   them; Roblox imports `res_9_init` and `res_9_close` alone.

## Housekeeping

- Fixed (`a27cedca`): the log line for an unsupported presentation mode
  printed `LazyLock(Some(MAILBOX))`.
- `shims::openat` tests are flaky under parallel runs: their `umask()` helper
  sets the process-wide umask to `0o777` for a moment while sibling tests
  create files. This predates the 2026-12-14 merge.
- Release CI builds x86-64 only in this fork (`b3784e80`); revert that commit to
  restore upstream's aarch64 job.
