use alloc::sync::Arc;
use core::time::Duration;

/// The CPU time one thread has run, readable from any thread while that thread lives.
pub(crate) struct ThreadClock(Inner);

std::thread_local! {
    static CLOCK: Option<Arc<ThreadClock>> = ThreadClock::current().map(Arc::new);
}

impl ThreadClock {
    /// The clock of the calling thread, made once per thread.
    pub(crate) fn here() -> Option<Arc<Self>> {
        CLOCK.with(Clone::clone)
    }

    pub(crate) fn now(&self) -> Option<Duration> {
        self.0.now()
    }

    fn current() -> Option<Self> {
        Inner::current().map(Self)
    }
}

#[cfg(all(unix, not(target_vendor = "apple")))]
struct Inner(libc::clockid_t);

#[cfg(all(unix, not(target_vendor = "apple")))]
impl Inner {
    fn current() -> Option<Self> {
        let mut clock: libc::clockid_t = 0;
        (unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), &raw mut clock) } == 0).then_some(Self(clock))
    }

    fn now(&self) -> Option<Duration> {
        let mut at = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        if unsafe { libc::clock_gettime(self.0, &raw mut at) } != 0 {
            return None;
        }
        Some(Duration::new(u64::try_from(at.tv_sec).ok()?, u32::try_from(at.tv_nsec).ok()?))
    }
}

#[cfg(target_vendor = "apple")]
struct Inner(libc::mach_port_t);

#[cfg(target_vendor = "apple")]
impl Inner {
    fn current() -> Option<Self> {
        let port = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
        (port != 0).then_some(Self(port))
    }

    fn now(&self) -> Option<Duration> {
        let mut info: libc::thread_basic_info = unsafe { core::mem::zeroed() };
        let mut count = libc::THREAD_BASIC_INFO_COUNT;
        let read = unsafe { libc::thread_info(self.0, libc::THREAD_BASIC_INFO as libc::thread_flavor_t, (&raw mut info).cast(), &raw mut count) };
        if read != libc::KERN_SUCCESS {
            return None;
        }
        let time = |t: libc::time_value_t| Duration::new(u64::try_from(t.seconds).unwrap_or(0), u32::try_from(t.microseconds).unwrap_or(0) * 1000);
        Some(time(info.user_time) + time(info.system_time))
    }
}

#[cfg(windows)]
struct Inner(*mut core::ffi::c_void);

#[cfg(windows)]
unsafe impl Send for Inner {}

#[cfg(windows)]
unsafe impl Sync for Inner {}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct FileTime {
    low: u32,
    high: u32,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> *mut core::ffi::c_void;
    fn GetCurrentProcess() -> *mut core::ffi::c_void;
    fn DuplicateHandle(
        source_process: *mut core::ffi::c_void,
        source: *mut core::ffi::c_void,
        target_process: *mut core::ffi::c_void,
        target: *mut *mut core::ffi::c_void,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn GetThreadTimes(thread: *mut core::ffi::c_void, creation: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
}

#[cfg(windows)]
const DUPLICATE_SAME_ACCESS: u32 = 2;

#[cfg(windows)]
impl Inner {
    fn current() -> Option<Self> {
        let mut thread = core::ptr::null_mut();
        let process = unsafe { GetCurrentProcess() };
        let made = unsafe { DuplicateHandle(process, GetCurrentThread(), process, &raw mut thread, 0, 0, DUPLICATE_SAME_ACCESS) };
        if made != 0 && !thread.is_null() { Some(Self(thread)) } else { None }
    }

    fn now(&self) -> Option<Duration> {
        let (mut creation, mut exit, mut kernel, mut user) = (FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
        if unsafe { GetThreadTimes(self.0, &raw mut creation, &raw mut exit, &raw mut kernel, &raw mut user) } == 0 {
            return None;
        }
        let ticks = |t: &FileTime| (u64::from(t.high) << 32) | u64::from(t.low);
        Some(Duration::from_nanos((ticks(&kernel) + ticks(&user)).saturating_mul(100)))
    }
}

#[cfg(windows)]
impl Drop for Inner {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(not(any(unix, windows)))]
enum Inner {}

#[cfg(not(any(unix, windows)))]
impl Inner {
    fn current() -> Option<Self> {
        None
    }

    fn now(&self) -> Option<Duration> {
        match *self {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spin(for_at_least: Duration) {
        let start = std::time::Instant::now();
        let mut n = 0u64;
        while start.elapsed() < for_at_least {
            n = core::hint::black_box(n.wrapping_add(1));
        }
    }

    #[test]
    fn a_thread_clock_counts_what_its_thread_runs_and_not_what_it_sleeps() {
        let clock = ThreadClock::here().expect("a clock of this thread");
        let before = clock.now().expect("read");
        spin(Duration::from_millis(60));
        let spun = clock.now().expect("read").saturating_sub(before);
        assert!(spun >= Duration::from_millis(30), "spun {spun:?}");
        let before = clock.now().expect("read");
        std::thread::sleep(Duration::from_millis(60));
        let slept = clock.now().expect("read").saturating_sub(before);
        assert!(slept < Duration::from_millis(20), "slept {slept:?}");
        assert!(Arc::ptr_eq(&clock, &ThreadClock::here().expect("the same clock")));
    }

    #[test]
    fn another_thread_reads_a_thread_clock_while_that_thread_runs() {
        let (sent, got) = std::sync::mpsc::channel();
        let stop = Arc::new(core::sync::atomic::AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let worker = std::thread::spawn(move || {
            sent.send(ThreadClock::here().expect("a clock")).unwrap();
            let mut n = 0u64;
            while !stopping.load(core::sync::atomic::Ordering::Relaxed) {
                n = core::hint::black_box(n.wrapping_add(1));
            }
        });
        let clock = got.recv().unwrap();
        let first = clock.now().expect("read from another thread");
        std::thread::sleep(Duration::from_millis(100));
        let later = clock.now().expect("read again");
        stop.store(true, core::sync::atomic::Ordering::Relaxed);
        worker.join().unwrap();
        assert!(later > first, "{first:?} then {later:?}");
        let mine = ThreadClock::here().expect("this thread's clock");
        assert!(!Arc::ptr_eq(&clock, &mine), "each thread has its own");
    }
}
