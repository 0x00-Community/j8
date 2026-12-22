//! Isolates that share a memory budget ask one another for full collections (`Reclaimer`), so that garbage one of them holds goes back to the budget
//! for the others, also while it sits idle.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor, WebAssembly};
use j8framework::{CodeKind, Error, HeapRoomCallback, ScriptKind, Source};
use j8platform::DefaultPlatform;

const MIB: usize = 1 << 20;
const GIB: usize = 1 << 30;

fn with_loop<R>(jit: bool, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let js = set.spawn(executor, &WebAssembly::from(Builtins));
        js.set_heap_limit(NonZeroUsize::new(64 * MIB), None);
        f(&js)
    })
}

fn run(js: &EventLoop<'_>, text: &str) -> Result<(), Error> {
    js.eval(&Source { text, file: "main.js" }, ScriptKind::Classic).and_then(|_| js.run())
}

fn collections(js: &EventLoop<'_>) -> u64 {
    js.enter(|a| a.mc.generation())
}

fn from_pool(pool: &Arc<AtomicUsize>) -> HeapRoomCallback<'static> {
    let pool = Arc::clone(pool);
    Box::new(move |room, want| {
        if want <= room {
            pool.fetch_add(room - want, Ordering::SeqCst);
            return want;
        }
        match pool.try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(want - room)) {
            Ok(_) => want,
            Err(_) => room,
        }
    })
}

/// Sends when dropped, so that an answer dropped unrun is seen as well as one that ran.
struct Answered(std::sync::mpsc::Sender<Instant>);

impl Drop for Answered {
    fn drop(&mut self) {
        let _ = self.0.send(Instant::now());
    }
}

fn ask(js: &EventLoop<'_>) -> Receiver<Instant> {
    let (tx, rx) = channel();
    let answered = Answered(tx);
    js.reclaimer().collect(move || drop(answered));
    rx
}

#[test]
fn an_idle_isolate_collects_when_asked_and_gives_its_buffer_room_back() {
    for jit in [false, true] {
        let pool = Arc::new(AtomicUsize::new(GIB));
        with_loop(jit, |js| {
            js.set_heap_room(Some(from_pool(&pool)));
            assert!(run(js, "globalThis.keep = []; for (let i = 0; i < 6; i++) keep.push(new ArrayBuffer(100 * 2 ** 20))").is_ok());
            assert!(run(js, "keep.length = 0").is_ok());
            std::thread::sleep(Duration::from_millis(300));
            assert!(pool.load(Ordering::SeqCst) <= GIB - 600 * MIB, "jit {jit}: idle, the dropped buffers still hold their room");
            let before = collections(js);
            let answered = ask(js).recv_timeout(Duration::from_secs(10));
            assert!(answered.is_ok(), "jit {jit}: the idle isolate answered");
            assert!(pool.load(Ordering::SeqCst) >= GIB - 32 * MIB, "jit {jit}: the room is back before the answer: {} MiB left", pool.load(Ordering::SeqCst) / MIB);
            assert!(collections(js) > before, "jit {jit}: it collected");
        });
    }
}

#[test]
fn running_code_collects_at_its_next_safe_point_when_asked() {
    for jit in [false, true] {
        let pool = Arc::new(AtomicUsize::new(GIB));
        with_loop(jit, |js| {
            js.set_heap_room(Some(from_pool(&pool)));
            // Machine code has held them, and must not any more once the running script drops them. It drops them, not the function: what that holds is
            // no garbage before it returns, and compiling it may take as long as the wait below
            assert!(run(js, "(function () { const held = []; for (let i = 0; i < 6; i++) held.push(new ArrayBuffer(100 * 2 ** 20)); globalThis.keep = held })()").is_ok());
            assert!(pool.load(Ordering::SeqCst) <= GIB - 600 * MIB, "jit {jit}: the buffers hold their room");
            let ticket = js.submit(&Source { text: "keep.length = 0; const end = Date.now() + 3000; let n = 0; while (Date.now() < end) n++", file: "main.js" }, ScriptKind::Classic);
            std::thread::sleep(Duration::from_millis(500));
            let asked = Instant::now();
            let answered = ask(js).recv_timeout(Duration::from_secs(10)).expect("the running isolate answered");
            assert!(answered - asked < Duration::from_secs(2), "jit {jit}: answered at a safe point, not when the script ended: {:?}", answered - asked);
            assert!(pool.load(Ordering::SeqCst) >= GIB - 32 * MIB, "jit {jit}: the room went back while the script runs: {} MiB left", pool.load(Ordering::SeqCst) / MIB);
            assert!(js.wait(ticket).is_ok());
        });
    }
}

#[test]
fn code_that_cannot_collect_yet_answers_once_it_can() {
    let pool = Arc::new(AtomicUsize::new(GIB));
    with_loop(false, |js| {
        js.set_heap_room(Some(from_pool(&pool)));
        std::thread::scope(|threads| {
            let inside = threads.spawn(|| {
                js.enter(|a| {
                    let r = a.eval_code(
                        "let held = []; for (let i = 0; i < 6; i++) held.push(new ArrayBuffer(100 * 2 ** 20)); held = null; const end = Date.now() + 1500; while (Date.now() < end); 1",
                        CodeKind::Eval,
                    );
                    assert!(r.is_ok());
                    Instant::now()
                })
            });
            std::thread::sleep(Duration::from_millis(500));
            let answered = ask(js).recv_timeout(Duration::from_secs(10)).expect("the isolate answered");
            let left = inside.join().expect("the host's script ran");
            assert!(answered >= left, "no collection runs under the host's frame, so the answer waits for it to return");
            assert!(pool.load(Ordering::SeqCst) >= GIB - 32 * MIB, "the room is back: {} MiB left", pool.load(Ordering::SeqCst) / MIB);
        });
    });
}

#[test]
fn an_isolate_that_ran_nothing_since_answers_without_collecting_again() {
    with_loop(false, |js| {
        assert!(run(js, "globalThis.x = new Array(1000).fill(1)").is_ok());
        let before = collections(js);
        for turn in 0..3 {
            assert!(ask(js).recv_timeout(Duration::from_secs(10)).is_ok(), "turn {turn}");
        }
        assert_eq!(collections(js), before + 1, "the first answer collected, the others found nothing run since");
    });
}

#[test]
fn a_gone_isolate_drops_the_answers() {
    let (tx, rx) = channel();
    let reclaimer = with_loop(false, |js| {
        assert!(run(js, "globalThis.x = 1").is_ok());
        js.reclaimer()
    });
    let answered = Answered(tx);
    reclaimer.collect(move || drop(answered));
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok(), "an answer asked of a dropped isolate is dropped at once");
}

#[test]
fn a_host_wait_in_a_heap_callback_ends_when_the_isolate_is_terminated() {
    let started = Arc::new(AtomicUsize::new(0));
    with_loop(false, |js| {
        let handle = js.handle();
        let (s, h) = (Arc::clone(&started), handle.clone());
        js.set_heap_room(Some(Box::new(move |room, want| {
            if want <= room {
                return want;
            }
            s.fetch_add(1, Ordering::SeqCst);
            let sleeper = std::thread::current();
            let wake: j8framework::Wake = Arc::new(move || sleeper.unpark());
            h.waiting(wake, || {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !h.is_terminating() && Instant::now() < deadline {
                    std::thread::park_timeout(Duration::from_secs(20));
                }
            });
            room
        })));
        let ticket = js.submit(&Source { text: "try { new ArrayBuffer(32 * 2 ** 20) } catch {} for (;;);", file: "main.js" }, ScriptKind::Classic);
        while started.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        let asked = Instant::now();
        handle.terminate();
        let r = js.wait(ticket);
        assert!(asked.elapsed() < Duration::from_secs(5), "the wait was cut short: {:?}", asked.elapsed());
        assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.err());
    });
}
