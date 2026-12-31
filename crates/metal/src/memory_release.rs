//! Gives device memory back on a thread of its own.
//!
//! `vkFreeMemory` sleeps in the kernel, longer the larger the block, and a
//! game lets go of blocks in the middle of a frame while it streams.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Condvar, LazyLock, Mutex};

type Job = Box<dyn FnOnce() + Send>;

struct Releaser {
    /// `None` when the thread could not start; jobs then run in place.
    jobs: Option<Mutex<Sender<Job>>>,
    waiting: &'static (Mutex<usize>, Condvar),
}

static WAITING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

static RELEASER: LazyLock<Releaser> = LazyLock::new(|| {
    let (sender, jobs) = channel::<Job>();
    let started = std::thread::Builder::new()
        .name("metal-release".to_owned())
        .spawn(move || {
            for job in jobs {
                job();
                *WAITING.0.lock().expect("memory waiting to be released") -= 1;
                WAITING.1.notify_all();
            }
        });
    Releaser {
        jobs: started.is_ok().then(|| Mutex::new(sender)),
        waiting: &WAITING,
    }
});

/// Run `job`, which frees memory nothing refers to, off this thread.
pub(crate) fn later(job: impl FnOnce() + Send + 'static) {
    let Some(jobs) = &RELEASER.jobs else {
        return job();
    };
    *RELEASER
        .waiting
        .0
        .lock()
        .expect("memory waiting to be released") += 1;
    let sent = jobs
        .lock()
        .expect("memory release thread")
        .send(Box::new(job));
    debug_assert!(sent.is_ok(), "the release thread never ends");
}

/// Wait for every release asked for so far, and say whether there was any: an
/// allocation that failed may fit once they are done.
pub(crate) fn finish() -> bool {
    let waiting = RELEASER
        .waiting
        .0
        .lock()
        .expect("memory waiting to be released");
    let any = *waiting > 0;
    drop(
        RELEASER
            .waiting
            .1
            .wait_while(waiting, |waiting| *waiting > 0)
            .expect("memory waiting to be released"),
    );
    any
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn slow_releases_do_not_hold_the_caller_and_are_all_done_after_finish() {
        let done = Arc::new(AtomicU32::new(0));
        let asked = Instant::now();
        for _ in 0..5 {
            let done = done.clone();
            later(move || {
                std::thread::sleep(Duration::from_millis(20));
                done.fetch_add(1, Ordering::Relaxed);
            });
        }
        assert!(asked.elapsed() < Duration::from_millis(50));
        assert!(finish());
        assert_eq!(done.load(Ordering::Relaxed), 5);
        assert!(!finish());
    }
}
