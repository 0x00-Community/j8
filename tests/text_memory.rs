//! Text a builtin would make past the string length limit is refused before it is made: the bytes built outside the heap on the way stay small. Alone in its
//! test binary, as it counts every allocation the process makes.

use std::alloc::{GlobalAlloc, Layout, System};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{ScriptKind, Source};
use j8platform::DefaultPlatform;

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, layout, size) };
        if !q.is_null() {
            let live = LIVE.fetch_add(size, Ordering::Relaxed) + size - layout.size();
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        q
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

const MIB: usize = 1 << 20;
const TOO_LONG: &str = "RangeError: Invalid string length";

fn eval(js: &EventLoop<'_>, text: &str) -> String {
    let wrapped = format!("globalThis.result = (() => {{ try {{ return String((() => {{ {text} }})()) }} catch (e) {{ return e.name + ': ' + e.message }} }})()");
    if let Err(e) = js.eval(&Source { text: &wrapped, file: "main.js" }, ScriptKind::Classic) { panic!("{text}: {e:?}") }
    let v = js.eval(&Source { text: "var r = globalThis.result; globalThis.result = undefined; r", file: "check.js" }, ScriptKind::Classic).expect("the result is there");
    js.enter(|a| {
        let v = a.local(&v);
        String::from(&**a.to_string(v).expect("the result is a string"))
    })
}

/// What `make` gives for the input `setup` left in `globalThis.s`, and the most bytes allocated outside the heap on the way.
fn measured(js: &EventLoop<'_>, setup: &str, make: &str) -> (String, usize) {
    assert_eq!(eval(js, &format!("globalThis.s = {setup}; return 'ready'")), "ready", "{setup}");
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let result = eval(js, make);
    let grown = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    assert_eq!(eval(js, "globalThis.s = undefined; return 'gone'"), "gone");
    (result, grown)
}

fn with_loop<R>(limit: usize, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default(), &Builtins);
        js.set_heap_limit(NonZeroUsize::new(limit), None);
        f(&js)
    })
}

#[test]
fn text_past_the_limit_is_refused_before_it_is_built() {
    let cases = [
        (256 * MIB, "new Array(1e6).fill('x'.repeat(1024))", "return JSON.stringify(s)"),
        (1024 * MIB, "'a'.repeat(2 ** 28)", "return JSON.stringify([s, s, s])"),
        (1024 * MIB, "'a'.repeat(2 ** 28)", "return JSON.stringify(new Array(20000).fill(s))"),
        (2048 * MIB, "'\\u00df'.repeat(2 ** 28)", "return s.toUpperCase()"),
        (2048 * MIB, "'\\u00df'.repeat(2 ** 28)", "return s.toLocaleUpperCase('de')"),
        (2048 * MIB, "'\\ufdfa'.repeat(2 ** 25)", "return s.normalize('NFKD')"),
    ];
    for (limit, setup, make) in cases {
        with_loop(limit, |js| {
            let (result, grown) = measured(js, setup, make);
            assert_eq!(result, TOO_LONG, "{make} on {setup}");
            assert!(grown < 64 * MIB, "{make} on {setup}: {} MiB built outside the heap before it was refused", grown / MIB);
        });
    }
    with_loop(1024 * MIB, |js| {
        assert_eq!(eval(js, "return new Intl.ListFormat('en').format(new Array(64).fill('a'.repeat(2 ** 24)))"), TOO_LONG);
        assert_eq!(eval(js, "return JSON.stringify(new Array(1e5).fill('ab')).length"), "500001");
        assert_eq!(eval(js, "return JSON.stringify(new Array(2e4).fill(1.5)).length"), "80001");
        assert_eq!(eval(js, "return '\\u00df'.repeat(1000).toUpperCase().length"), "2000");
        assert_eq!(eval(js, "return '\\ufdfa'.normalize('NFKD').length"), "18");
    });
}
