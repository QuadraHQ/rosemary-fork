//! Waiting for a word to change without keeping the core at full power.
//!
//! `pause` in a loop holds a core awake and busy. AMD's `mwaitx` and Intel's
//! `umwait` rest it until the cache line holding the word is written or a
//! timer runs out, and wake it in about a tenth of a microsecond. That matters
//! most where the processor and the graphics share one power budget.

/// How this processor can rest until a cache line is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Monitor {
    /// AMD's `monitorx` and `mwaitx`.
    Mwaitx,
    /// Intel's `umonitor` and `umwait`.
    Umwait,
}

/// The longest single rest, in time-stamp counter cycles. Linux caps `umwait`
/// at this by default, and a wake-up in between costs next to nothing.
#[cfg(target_arch = "x86_64")]
const LONGEST_REST: u64 = 100_000;

#[cfg(target_arch = "x86_64")]
impl Monitor {
    pub fn of_this_processor() -> Option<Self> {
        use core::arch::x86_64::{__cpuid, __cpuid_count};
        const FEATURES: u32 = 7;
        const WAITPKG: u32 = 1 << 5;
        const EXTENDED_FEATURES: u32 = 0x8000_0001;
        const MWAITX: u32 = 1 << 29;
        if __cpuid(0x8000_0000).eax >= EXTENDED_FEATURES
            && __cpuid(EXTENDED_FEATURES).ecx & MWAITX != 0
        {
            return Some(Monitor::Mwaitx);
        }
        let umwait = __cpuid(0).eax >= FEATURES && __cpuid_count(FEATURES, 0).ecx & WAITPKG != 0;
        umwait.then_some(Monitor::Umwait)
    }

    /// Whether `changed` holds within `cycles` of the time-stamp counter,
    /// resting while the cache line at `word` is not written.
    ///
    /// # Safety
    ///
    /// The processor supports `self`, and `word` is readable.
    pub unsafe fn wait_for(self, word: *const u8, cycles: u64, changed: impl Fn() -> bool) -> bool {
        // SAFETY: reads a counter every x86-64 processor has.
        let now = || unsafe { core::arch::x86_64::_rdtsc() };
        let end = now().saturating_add(cycles);
        loop {
            // SAFETY: the caller's guarantee.
            unsafe { self.watch(word) };
            // Read after the watch is armed: a write before it would not end
            // the rest, and a write since then does.
            if changed() {
                return true;
            }
            let at = now();
            if at >= end {
                return false;
            }
            // SAFETY: as above.
            unsafe { self.rest(at, (end - at).min(LONGEST_REST)) };
        }
    }

    /// Arm the monitor on the cache line at `word`.
    ///
    /// # Safety
    ///
    /// As [`Self::wait_for`].
    unsafe fn watch(self, word: *const u8) {
        use core::arch::asm;
        // SAFETY: the caller's guarantee; neither instruction writes memory.
        unsafe {
            match self {
                Monitor::Mwaitx => asm!(
                    "monitorx",
                    in("rax") word,
                    in("ecx") 0,
                    in("edx") 0,
                    options(nostack, preserves_flags, readonly),
                ),
                Monitor::Umwait => asm!(
                    "umonitor {word}",
                    word = in(reg) word,
                    options(nostack, preserves_flags, readonly),
                ),
            }
        }
    }

    /// Rest until the watched line is written, an interrupt arrives, or
    /// `cycles` have passed since `at`.
    ///
    /// # Safety
    ///
    /// As [`Self::wait_for`].
    unsafe fn rest(self, at: u64, cycles: u64) {
        use core::arch::asm;
        /// The lightest state, C1: resting any deeper wakes more slowly.
        const HINT: u32 = 0;
        /// Use `ebx` as a timeout.
        const TIMED: u32 = 1 << 1;
        let until = at.saturating_add(cycles);
        // SAFETY: the caller's guarantee. LLVM keeps `rbx` for itself, so it
        // is swapped in around the one instruction which reads it.
        unsafe {
            match self {
                Monitor::Mwaitx => asm!(
                    "xchg {timeout:r}, rbx",
                    "mwaitx",
                    "xchg {timeout:r}, rbx",
                    timeout = inout(reg) cycles => _,
                    in("eax") HINT,
                    in("ecx") TIMED,
                    options(nostack, preserves_flags),
                ),
                Monitor::Umwait => asm!(
                    "umwait {state:e}",
                    state = in(reg) 1u32,
                    in("eax") until as u32,
                    in("edx") (until >> 32) as u32,
                    options(nostack),
                ),
            }
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
impl Monitor {
    pub fn of_this_processor() -> Option<Self> {
        None
    }

    /// # Safety
    ///
    /// Never called: no processor here answers [`Self::of_this_processor`].
    pub unsafe fn wait_for(
        self,
        _word: *const u8,
        _cycles: u64,
        changed: impl Fn() -> bool,
    ) -> bool {
        changed()
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn a_write_ends_the_wait_and_silence_runs_it_out() {
        let Some(monitor) = Monitor::of_this_processor() else {
            return;
        };
        let word = AtomicU32::new(0);
        let changed = || word.load(Ordering::Acquire) != 0;
        let address = word.as_ptr().cast::<u8>().cast_const();
        // SAFETY: the processor answered for the monitor, and the word lives here.
        assert!(!unsafe { monitor.wait_for(address, 300_000, changed) });
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(5));
                word.store(1, Ordering::Release);
            });
            let start = Instant::now();
            // SAFETY: as above.
            assert!(unsafe { monitor.wait_for(address, u64::MAX, changed) });
            assert!(start.elapsed() < Duration::from_secs(2));
        });
        // SAFETY: as above.
        assert!(unsafe { monitor.wait_for(address, 0, changed) });
    }
}
