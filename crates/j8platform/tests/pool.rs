//! The platform's threads: started by the first work, by whichever thread brings it.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

use j8framework::{Pool, Task};
use j8platform::DefaultPlatform;

/// The threads of this process, where the system tells.
fn threads() -> Option<usize> {
    Some(std::fs::read_dir("/proc/self/task").ok()?.count())
}

#[test]
fn the_threads_start_with_the_first_work() {
    const THREADS: usize = 4;
    const TASKS: usize = 100;
    let before = threads();
    let platform = DefaultPlatform::from(NonZeroUsize::new(THREADS).unwrap());
    assert_eq!(platform.threads(), THREADS, "how many there will be is known at once");
    assert_eq!(threads(), before, "none runs before there is work");

    let done = AtomicUsize::new(0);
    let work = || {
        (0..TASKS)
            .map(|_| {
                Box::new(|| {
                    done.fetch_add(1, Ordering::Relaxed);
                }) as Task<'_>
            })
            .collect()
    };
    std::thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| platform.run(work()));
        }
    });
    assert_eq!(done.load(Ordering::Relaxed), THREADS * TASKS, "each task ran once, whoever came first");
    // At least: the system may still list some that have ended
    assert!(threads() >= before.map(|n| n + THREADS - 1), "they stay for the next work");
}
