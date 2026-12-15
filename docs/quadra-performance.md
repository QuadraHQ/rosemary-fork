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

## GPU side

1. **Honour `CAMetalLayer.displaySyncEnabled`.** `nextDrawable` hands a drawable
   back as soon as its copy to the swapchain finishes, and a separate compositor
   thread presents once per refresh, so an uncapped game renders frames that are
   never shown. On macOS, `displaySyncEnabled = YES` (the default) paces
   `nextDrawable` to the display. The flag is stored (`crates/appkit/src/layer.rs`)
   but never read on the Vulkan path. A game that clears it keeps unlimited
   frames. Expected effect: GPU load and power drop by the share of discarded
   frames, with lower latency. Unmeasured.
2. **Narrower barriers.** Every compute pass, and every render pass that writes
   untracked resources, ends with an `ALL_COMMANDS` barrier
   (`crates/metal/src/encoder/bind.rs`, `Encoder::barrier`). Upstream now tracks
   blit copies by byte range (`encoder/hazards.rs`); extend that to compute and
   render passes so independent work overlaps.
3. **Fewer full-screen copies per frame.** A frame can be copied from the
   drawable to an accumulator to the swapchain, sometimes with a compositing
   shader in between. `fast_direct_layer` (`crates/metal/src/swapchain/mod.rs`)
   already skips one copy for a single full-window layer under
   `IMMEDIATE`/`MAILBOX`. Rendering straight into the swapchain image where
   that's allowed would remove the rest.
4. **Shader quality.** Profile Roblox's hottest translated shaders. The
   2026-12-08 runs measured `ROSEMARY_METAL_MAP_MIX_TO_FMIX=1` at +7.5% average
   fps (267 vs 249), but that toggle is inaccurate by design.

## CPU side (not Metal)

5. **Apply thread QoS and scheduling policy.** `pthread_set_qos_class_self_np`
   only records the class (`crates/darwin/src/pthread/mod.rs`), and
   `thread_policy_set` keeps nothing (`crates/darwin/src/mach/thread.rs`). On a
   Mac, background threads (streaming, logging, telemetry) run below the main
   and render threads, and audio gets time-constraint (real-time) scheduling.
   Here every thread is equal, so background work competes with the frame.
   Lowering priority via per-thread `nice` is unprivileged on Linux, and
   raising it needs rtkit or `CAP_SYS_NICE`. Host-specific parts go in
   `starnix`. Expected effect: better 1% lows and fewer stutters while loading.
   Unmeasured.
6. **Main-thread Rosemary overhead.** From the 12-09 profile:
   `Encoder::bind_resources_inner` 5.0%, `buffer::mark_modified` 4.2%, `memcpy`
   3.2%, `CommandBuffer::retain` 1.1%, `objc::class::is_known` 1.1% (per
   retain/release; already constant-time). The recorder thread has since taken
   binding and recording. What stays on the calling thread by design is what the
   game can observe at the call (status, retained references, `mark_modified`
   on managed buffers), plus parallel render encoders and events. Re-profile to
   see which of these is still significant.
7. **Case-insensitive lookups.** Every lookup that fails with `ENOENT`
   repeats the path case-insensitively (`crates/prefix/src/ns/case.rs`): an
   `lstat` per component plus a full, uncached `readdir` of the directory.
   Games probe for many files that don't exist, so this may cost time during
   joins and loading. Measure with `strace -c` during a join; if it shows up,
   cache listings per directory keyed by its mtime.

## Compatibility

Seen in `~/.local/share/quadra/logs/roblox.log` (2026-12-13) as unresolved
imports. Still missing after the 2026-12-14 upstream merge:

8. **Foundation classes:** `NSOrderedSet`/`NSMutableOrderedSet`,
   `NSKeyedUnarchiver` (only nib loading has one, `crates/appkit/src/nib.rs`),
   `NSKeyedArchiver`, `NSAssertionHandler`, `NSBackgroundActivityScheduler`.
   Generic Foundation, worth implementing.
9. **libresolv's `si_*` async lookups** (`si_async_call`, `si_module_with_name`,
   ...), which libinfo uses for async DNS.
10. Expected to stay absent: `AVCapture*` (camera), `CoreML`, `CNContact*`,
    `MTLCaptureManager`. Check that each fails the way macOS does when it is
    unavailable, rather than crashing.

## Housekeeping

- The log line for an unsupported presentation mode prints
  `LazyLock(Some(MAILBOX))` (`crates/metal/src/swapchain/present.rs`); print
  the mode itself. The same log shows that this machine's compositor doesn't
  offer `MAILBOX` and falls back to `FIFO`.
- `shims::openat` tests are flaky under parallel runs: their `umask()` helper
  sets the process-wide umask to `0o777` for a moment while sibling tests
  create files. This predates the 2026-12-14 merge.
- Release CI builds x86-64 only in this fork (`b3784e80`); revert that commit to
  restore upstream's aarch64 job.
