use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor, WebAssembly};
use j8framework::{Error, HeapRoomCallback, ScriptKind, Source, Value};
use j8lockfree::Chain;
use j8platform::DefaultPlatform;

const MIB: usize = 1 << 20;
const LIMIT: usize = 256 * MIB;
const GIB: usize = 1 << 30;

fn with_loop<R>(jit: bool, limit: Option<usize>, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let js = set.spawn(executor, &WebAssembly::from(Builtins));
        js.set_heap_limit(limit.and_then(NonZeroUsize::new), None);
        f(&js)
    })
}

fn run(js: &EventLoop<'_>, text: &str) -> Result<(), Error> {
    js.eval(&Source { text, file: "main.js" }, ScriptKind::Classic).and_then(|_| js.run())
}

fn read(js: &EventLoop<'_>, name: &str) -> String {
    let v = js.eval(&Source { text: name, file: "check.js" }, ScriptKind::Classic).expect("the value is there");
    js.enter(|a| {
        let v = a.local(&v);
        String::from(&**a.to_string(v).expect("the value is a string"))
    })
}

fn collections(js: &EventLoop<'_>) -> u64 {
    js.enter(|a| a.mc.generation())
}

/// What the heap uses after a collection. Everything counts to the byte, so what starting up left behind must be gone before a difference is taken.
fn settled(js: &EventLoop<'_>) -> usize {
    let before = collections(js);
    js.reclaimer().collect(|| ());
    assert!(run(js, "0").is_ok());
    assert!(collections(js) > before, "a collection was asked for");
    js.heap_used()
}

#[test]
fn a_live_buffer_counts_in_the_heap() {
    with_loop(false, None, |js| {
        let before = settled(js);
        assert!(run(js, "globalThis.keep = new ArrayBuffer(64 * 2 ** 20)").is_ok());
        assert!(js.heap_used() >= before + 64 * MIB, "the buffer's bytes count: {} after {before}", js.heap_used());
        assert!(run(js, "globalThis.keep = new Uint8Array(32 * 2 ** 20)").is_ok());
        assert!(run(js, "for (let i = 0; i < 100; i++) new Array(1000).fill(0)").is_ok());
        assert!(js.heap_used() >= before + 32 * MIB, "the view's buffer counts: {}", js.heap_used());
    });
}

#[test]
fn discarded_buffers_are_collected_and_given_back() {
    for jit in [false, true] {
        with_loop(jit, None, |js| {
            let before = collections(js);
            assert!(run(js, "for (let i = 0; i < 40; i++) { const b = new ArrayBuffer(32 * 2 ** 20); new Uint8Array(b)[i] = 1 }").is_ok());
            assert!(run(js, "globalThis.after = 1").is_ok());
            assert!(collections(js) > before, "jit {jit}: 1.25 GiB of buffers made a collection due");
            assert!(js.heap_used() < 128 * MIB, "jit {jit}: the dropped buffers were given back: {}", js.heap_used());
        });
    }
}

#[test]
fn buffers_past_the_limit_throw_a_range_error() {
    for jit in [false, true] {
        with_loop(jit, Some(LIMIT), |js| {
            let r = run(
                js,
                "globalThis.keep = []; try { for (let i = 0; i < 30; i++) keep.push(new ArrayBuffer(120 * 2 ** 20)); globalThis.result = 'ok' } catch (e) { globalThis.result = e.name + ': ' + e.message }",
            );
            assert!(r.is_ok(), "jit {jit}: the script goes on: {:?}", r.err());
            assert_eq!(read(js, "result"), "RangeError: Array buffer allocation failed", "jit {jit}");
            let kept: usize = read(js, "keep.length").parse().expect("a count");
            assert!((1..=4).contains(&kept), "jit {jit}: {kept} buffers of 120 MiB under a 256 MiB limit");
            assert!(js.heap_used() <= 2 * LIMIT, "jit {jit}: {}", js.heap_used());
            assert!(run(js, "globalThis.keep = undefined; globalThis.small = new ArrayBuffer(2 ** 20).byteLength").is_ok(), "jit {jit}: the isolate goes on");
        });
    }
}

#[test]
fn live_buffers_made_where_no_collection_runs_throw_and_the_isolate_goes_on() {
    for jit in [false, true] {
        for text in [
            "keep.push(new ArrayBuffer(120 * 2 ** 20), new ArrayBuffer(120 * 2 ** 20), new ArrayBuffer(120 * 2 ** 20))",
            "'aaa'.replace(/a/g, () => { keep.push(new ArrayBuffer(120 * 2 ** 20)); return 'b' })",
            "[5, 4, 3, 2, 1].sort((x, y) => { keep.push(new ArrayBuffer(120 * 2 ** 20)); return x - y })",
        ] {
            with_loop(jit, Some(LIMIT), |js| {
                let r = run(js, &format!("globalThis.keep = []; try {{ {text}; globalThis.result = 'ok' }} catch (e) {{ globalThis.result = e.name + ': ' + e.message }}"));
                assert!(r.is_ok(), "jit {jit}: {text}: the isolate goes on: {:?}", r.err());
                assert_eq!(read(js, "result"), "RangeError: Array buffer allocation failed", "jit {jit}: {text}");
                assert!(js.heap_used() <= LIMIT, "jit {jit}: {text}: {}", js.heap_used());
                assert!(run(js, "globalThis.keep = undefined; globalThis.small = new ArrayBuffer(2 ** 20).byteLength").is_ok(), "jit {jit}: {text}");
            });
        }
    }
}

#[test]
fn a_drop_loop_under_the_limit_does_not_throw() {
    for jit in [false, true] {
        for text in [
            "for (let i = 0; i < 12; i++) { const b = new ArrayBuffer(100e6); new Uint8Array(b)[0] = i }",
            "function make(i) { const b = new ArrayBuffer(100e6); new Uint8Array(b)[0] = i; return b.byteLength } let n = 0; for (let i = 0; i < 12; i++) n += make(i)",
            "[...Array(12).keys()].forEach(i => { const b = new ArrayBuffer(100e6); new Uint8Array(b)[0] = i })",
        ] {
            with_loop(jit, Some(LIMIT), |js| {
                let r = run(js, &format!("try {{ {text}; globalThis.result = 'ok' }} catch (e) {{ globalThis.result = e.name + ': ' + e.message }}"));
                assert!(r.is_ok(), "jit {jit}: {text}: {:?}", r.err());
                assert_eq!(read(js, "result"), "ok", "jit {jit}: {text}");
            });
        }
    }
}

#[test]
fn the_room_callback_grants_room_for_buffers() {
    let calls = Arc::new(Chain::default());
    let seen = Arc::clone(&calls);
    let rooms: HeapRoomCallback<'static> = Box::new(move |room, want| {
        seen.push((room, want));
        if want <= 512 * MIB { want } else { room }
    });
    with_loop(false, Some(64 * MIB), |js| {
        js.set_heap_room(Some(rooms));
        let r = run(js, "globalThis.keep = []; try { for (let i = 0; i < 12; i++) keep.push(new ArrayBuffer(50 * 2 ** 20)); globalThis.result = 'ok' } catch (e) { globalThis.result = e.name }");
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(read(js, "result"), "RangeError", "the callback grants no more than 512 MiB");
        let kept: usize = read(js, "keep.length").parse().expect("a count");
        assert_eq!(kept, 10, "ten buffers of 50 MiB in 512 MiB of room, beside the 64 MiB limit");
    });
    let calls: Vec<_> = calls.iter().copied().collect();
    assert!(calls.len() >= 10, "{calls:?}");
    let (back, asked) = calls.split_first().expect("calls");
    assert!(asked.iter().all(|&(room, want)| want > room), "{calls:?}");
    assert_eq!(*back, (500 * MIB, 0), "dropping the isolate gives the room back");
}

/// A host's budget for buffer room: it grants room while the budget lasts and takes back what an isolate returns.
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

#[test]
fn objects_keep_their_limit_beside_room_for_buffers() {
    for jit in [false, true] {
        let pool = Arc::new(AtomicUsize::new(GIB));
        with_loop(jit, Some(64 * MIB), |js| {
            js.set_heap_room(Some(from_pool(&pool)));
            let r = run(
                js,
                "globalThis.big = new ArrayBuffer(300 * 2 ** 20); new Uint8Array(big).fill(1); globalThis.objects = []; for (let i = 0; i < 200; i++) objects.push(new Array(10000).fill(i)); globalThis.done = 'yes'",
            );
            assert!(r.is_ok(), "jit {jit}: 32 MB of objects fit the 64 MiB limit beside a 300 MiB buffer: {:?}", r.err());
            assert_eq!(read(js, "done + ' ' + big.byteLength + ' ' + objects.length"), "yes 314572800 200", "jit {jit}");
            assert!(pool.load(Ordering::SeqCst) <= GIB - 300 * MIB, "jit {jit}: the buffer's room came from the pool");
        });
    }
}

#[test]
fn room_goes_back_to_the_host_after_a_collection() {
    for jit in [false, true] {
        let pool = Arc::new(AtomicUsize::new(GIB));
        with_loop(jit, Some(64 * MIB), |js| {
            js.set_heap_room(Some(from_pool(&pool)));
            for turn in 0..2 {
                let r = run(js, "for (let i = 0; i < 12; i++) { const b = new ArrayBuffer(100 * 2 ** 20); new Uint8Array(b)[i] = 1 }");
                assert!(r.is_ok(), "jit {jit} turn {turn}: {:?}", r.err());
                assert!(run(js, "for (let i = 0; i < 4; i++) new Array(100000).fill(i)").is_ok());
                let left = pool.load(Ordering::SeqCst);
                assert!(left >= GIB - 32 * MIB, "jit {jit} turn {turn}: the dropped buffers' room went back to the pool: {} MiB left", left / MIB);
            }
        });
    }
}

#[test]
fn detaching_moves_the_bytes_and_their_count() {
    with_loop(false, None, |js| {
        let base = settled(js);
        assert!(run(js, "globalThis.a = new ArrayBuffer(64 * 2 ** 20); globalThis.b = a.transfer()").is_ok());
        let moved = js.heap_used() - base;
        assert!((64 * MIB..96 * MIB).contains(&moved), "counted once after transfer: {moved}");
        assert!(run(js, "globalThis.c = b.transfer(128 * 2 ** 20)").is_ok());
        let grown = js.heap_used() - base;
        assert!((128 * MIB..160 * MIB).contains(&grown), "counted at the new length: {grown}");
        assert!(run(js, "globalThis.d = c.transfer(2 ** 20)").is_ok());
        assert!(js.heap_used() - base < 32 * MIB, "a shrunk transfer gives bytes back: {}", js.heap_used() - base);
        assert!(run(js, "globalThis.r = new ArrayBuffer(1, { maxByteLength: 256 * 2 ** 20 }); r.resize(200 * 2 ** 20)").is_ok());
        assert!(js.heap_used() - base >= 200 * MIB, "a resized buffer counts its new length: {}", js.heap_used() - base);
        assert!(run(js, "r.resize(1)").is_ok());
        assert!(js.heap_used() - base < 32 * MIB, "shrinking gives bytes back: {}", js.heap_used() - base);
    });
}

#[test]
fn growing_wasm_memory_counts() {
    with_loop(false, None, |js| {
        let base = settled(js);
        assert!(run(js, "globalThis.m = new WebAssembly.Memory({ initial: 256, maximum: 4096 })").is_ok());
        assert!(js.heap_used() - base >= 16 * MIB, "256 pages count: {}", js.heap_used() - base);
        assert!(run(js, "m.grow(1024)").is_ok());
        assert!(js.heap_used() - base >= 80 * MIB, "1280 pages count: {}", js.heap_used() - base);
    });
}

/// (module (memory (export "mem") 1) (func (export "grow") (param i32) (result i32) local.get 0 memory.grow))
const GROWS: &str = "new Uint8Array([0,97,115,109,1,0,0,0, 1,6,1,96,1,127,1,127, 3,2,1,0, 5,3,1,0,1, 7,14,2,3,109,101,109,2,0,4,103,114,111,119,0,0, 10,8,1,6,0,32,0,64,0,11])";

/// (module (memory 8192)): 512 MiB when it is instantiated
const BIG_MEMORY: &str = "new Uint8Array([0,97,115,109,1,0,0,0, 5,4,1,0,128,64])";

#[test]
fn wasm_memory_past_the_limit_is_refused_and_the_isolate_goes_on() {
    for jit in [false, true] {
        with_loop(jit, Some(LIMIT), |js| {
            let cases = [
                ("new WebAssembly.Memory({ initial: 8192 })", "RangeError"),
                ("globalThis.m = new WebAssembly.Memory({ initial: 16, maximum: 65536 }); m.grow(8192)", "RangeError"),
                (&*format!("new WebAssembly.Instance(new WebAssembly.Module({BIG_MEMORY}))"), "RangeError"),
                (&*format!("globalThis.g = new WebAssembly.Instance(new WebAssembly.Module({GROWS})).exports; return g.grow(8192)"), "-1"),
            ];
            for (text, want) in cases {
                let r = run(js, &format!("globalThis.result = (() => {{ try {{ {text}; return 'ok' }} catch (e) {{ return e.name }} }})()"));
                assert!(r.is_ok(), "jit {jit}: {text}: the isolate goes on: {:?}", r.err());
                assert_eq!(read(js, "result"), want, "jit {jit}: {text}");
                assert!(js.heap_used() <= LIMIT, "jit {jit}: {text}: {}", js.heap_used());
            }
            assert_eq!(read(js, "m.buffer.byteLength + ' ' + g.mem.buffer.byteLength + ' ' + g.grow(1)"), "1048576 65536 1", "jit {jit}: what was refused did not change");
        });
    }
}

#[test]
fn a_steady_set_of_buffers_is_not_collected_every_turn() {
    with_loop(false, Some(LIMIT), |js| {
        assert!(run(js, "globalThis.keep = []; for (let i = 0; i < 4; i++) keep.push(new ArrayBuffer(40 * 2 ** 20))").is_ok());
        for _ in 0..5 {
            assert!(run(js, "globalThis.n = new Array(1000).fill(0).length").is_ok());
        }
        let before = collections(js);
        for _ in 0..50 {
            assert!(run(js, "globalThis.n = new Array(1000).fill(0).length").is_ok());
        }
        let collected = collections(js) - before;
        assert!(collected < 10, "{collected} collections in 50 small turns");
    });
}

#[test]
fn small_buffers_in_a_heap_of_many_holes_are_not_collected_for_every_block() {
    with_loop(false, Some(80 * MIB), |js| {
        let holes = "globalThis.keep = []; for (let i = 0; i < 60000; i++) { const a = [i, i, i, i]; if (i % 8 === 0) keep.push(a, new Array(150).fill(i)) }";
        assert!(run(js, holes).is_ok());
        settled(js);
        let before = collections(js);
        let r = run(js, "for (let i = 0; i < 200000; i++) globalThis.n = new ArrayBuffer(64).byteLength");
        assert!(r.is_ok(), "{:?}", r.err());
        let collected = collections(js) - before;
        assert!(collected < 10, "{collected} collections");
    });
}

const FILL: &str = "(() => { const o = []; for (;;) { o.push(new Array(1000).fill(o.length)); globalThis.made = o.length } })()";

/// Fill the heap with objects until the limit stops it, after `before` in the same script, and return how many it made.
fn objects_until_stopped_after(js: &EventLoop<'_>, before: &str) -> usize {
    let r = run(js, &format!("{before}; {FILL}"));
    assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
    read(js, "String(made)").parse().expect("a count")
}

/// Fill the heap with objects until the limit stops it, and return how many it made.
fn objects_until_stopped(js: &EventLoop<'_>) -> usize {
    let r = run(js, FILL);
    assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
    read(js, "String(made)").parse().expect("a count")
}

#[test]
fn room_granted_for_buffers_is_not_room_for_objects() {
    for jit in [false, true] {
        let plain = with_loop(jit, Some(32 * MIB), |js| {
            assert!(run(js, "globalThis.small = new ArrayBuffer(2 ** 20)").is_ok());
            objects_until_stopped(js)
        });
        let generous: HeapRoomCallback<'static> = Box::new(|room, want| if want > 512 * MIB { room } else { want.max(256 * MIB) });
        let beside = with_loop(jit, Some(32 * MIB), |js| {
            js.set_heap_room(Some(generous));
            assert!(run(js, "let held = []; for (let i = 0; i < 8; i++) held.push(new ArrayBuffer(16 * 2 ** 20)); held = null; globalThis.small = new ArrayBuffer(2 ** 20)").is_ok());
            objects_until_stopped(js)
        });
        assert!(beside < plain * 3 / 2, "jit {jit}: objects stop at the 32 MiB limit beside 256 MiB of buffer room: {beside} made, {plain} without room");
    }
}

#[test]
fn room_goes_back_when_the_isolate_is_dropped() {
    let pool = Arc::new(AtomicUsize::new(GIB));
    for turn in 0..8 {
        with_loop(false, Some(64 * MIB), |js| {
            js.set_heap_room(Some(from_pool(&pool)));
            assert!(run(js, "globalThis.keep = new ArrayBuffer(100 * 2 ** 20)").is_ok(), "turn {turn}");
            assert!(pool.load(Ordering::SeqCst) <= GIB - 100 * MIB, "turn {turn}: the room came from the pool");
        });
        assert_eq!(pool.load(Ordering::SeqCst), GIB, "turn {turn}: all room went back");
    }
}

#[test]
fn room_goes_back_when_the_callback_or_the_limit_goes() {
    let first = Arc::new(AtomicUsize::new(GIB));
    let second = Arc::new(AtomicUsize::new(GIB));
    with_loop(false, Some(64 * MIB), |js| {
        js.set_heap_room(Some(from_pool(&first)));
        assert!(run(js, "globalThis.keep = new ArrayBuffer(100 * 2 ** 20)").is_ok());
        assert!(first.load(Ordering::SeqCst) <= GIB - 100 * MIB);
        js.set_heap_room(Some(from_pool(&second)));
        assert_eq!(first.load(Ordering::SeqCst), GIB, "a replaced callback gets its room back");
        assert!(second.load(Ordering::SeqCst) <= GIB - 100 * MIB, "the new callback grants room for the held buffer");
        assert!(run(js, "globalThis.more = new ArrayBuffer(2 ** 20).byteLength").is_ok(), "the isolate goes on");
        js.set_heap_room(None);
        assert_eq!(second.load(Ordering::SeqCst), GIB, "a removed callback gets its room back");
        js.set_heap_room(Some(from_pool(&first)));
        assert!(first.load(Ordering::SeqCst) <= GIB - 100 * MIB);
        js.set_heap_limit(None, None);
        assert_eq!(first.load(Ordering::SeqCst), GIB, "removing the limit gives the room back");
        js.set_heap_limit(NonZeroUsize::new(64 * MIB), None);
        assert!(run(js, "globalThis.again = new ArrayBuffer(2 ** 20).byteLength").is_ok());
        assert!(first.load(Ordering::SeqCst) <= GIB - 100 * MIB, "under a limit again, the kept callback grants room for the held buffers");
    });
}

#[test]
fn buffer_room_freed_in_the_same_script_is_not_room_for_objects() {
    for jit in [false, true] {
        let plain = with_loop(jit, Some(32 * MIB), |js| objects_until_stopped_after(js, "globalThis.small = new ArrayBuffer(2 ** 20)"));
        for before in [
            "const r = new ArrayBuffer(1, { maxByteLength: 256 * 2 ** 20 }); r.resize(200 * 2 ** 20); r.resize(1)",
            "let t = new ArrayBuffer(200 * 2 ** 20); t = t.transfer(1)",
            "let held = []; for (let i = 0; i < 12; i++) held.push(new ArrayBuffer(16 * 2 ** 20)); held = null",
        ] {
            let pool = Arc::new(AtomicUsize::new(GIB));
            let beside = with_loop(jit, Some(32 * MIB), |js| {
                js.set_heap_room(Some(from_pool(&pool)));
                objects_until_stopped_after(js, before)
            });
            assert!(beside < plain * 3 / 2, "jit {jit}: {before}: {beside} made, {plain} without room");
        }
    }
}

#[test]
fn a_refused_buffer_asks_for_a_collection_that_frees_dropped_ones() {
    for jit in [false, true] {
        let pool = Arc::new(AtomicUsize::new(256 * MIB));
        with_loop(jit, Some(64 * MIB), |js| {
            js.set_heap_room(Some(from_pool(&pool)));
            assert!(run(js, "globalThis.keep = [new ArrayBuffer(100 * 2 ** 20), new ArrayBuffer(100 * 2 ** 20)]").is_ok());
            let r = run(js, "globalThis.keep = null; globalThis.made = 0; for (let i = 0; i < 3; i++) { try { new Uint8Array(new ArrayBuffer(100 * 2 ** 20))[0] = i; made++ } catch {} }");
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            let made: usize = read(js, "String(made)").parse().expect("a count");
            assert!(made >= 2, "jit {jit}: after a refusal the dropped buffers are collected and their room reused: {made} of 3 made");
        });
    }
}

#[test]
fn a_buffer_refused_for_dropped_ones_collects_at_once_and_is_made() {
    for jit in [false, true] {
        for make in ["new ArrayBuffer(100 * 2 ** 20)", "new Uint8Array(100 * 2 ** 20)", "new Float64Array(100 * 2 ** 17)"] {
            let pool = Arc::new(AtomicUsize::new(256 * MIB));
            with_loop(jit, Some(64 * MIB), |js| {
                js.set_heap_room(Some(from_pool(&pool)));
                assert!(run(js, "globalThis.keep = [new ArrayBuffer(100 * 2 ** 20), new ArrayBuffer(100 * 2 ** 20)]").is_ok());
                assert!(run(js, "keep = null").is_ok());
                let first = format!("try {{ globalThis.made = {make}.byteLength }} catch (e) {{ globalThis.made = e.name }}");
                assert!(run(js, &first).is_ok());
                assert_eq!(read(js, "String(made)"), "104857600", "jit {jit}: {make}: the first buffer after the drop is made");
                assert!(run(js, "globalThis.keep = [new ArrayBuffer(100 * 2 ** 20)]").is_ok());
                let same = format!("keep = null; try {{ globalThis.made = {make}.byteLength }} catch (e) {{ globalThis.made = e.name }}");
                assert!(run(js, &same).is_ok());
                assert_eq!(read(js, "String(made)"), "104857600", "jit {jit}: {make}: also when dropped in the same script");
            });
        }
    }
}

#[test]
fn values_live_across_a_collection_in_a_constructor_are_kept() {
    for jit in [false, true] {
        let pool = Arc::new(AtomicUsize::new(256 * MIB));
        with_loop(jit, Some(64 * MIB), |js| {
            js.set_heap_room(Some(from_pool(&pool)));
            let text = "
                const objects = [];
                let made = 0, sum = 0;
                let keep = [new ArrayBuffer(100 * 2 ** 20), new ArrayBuffer(100 * 2 ** 20)];
                for (let i = 0; i < 12; i++) {
                    const o = { i, s: 'x' + i, a: [i, i * 2] };
                    objects.push(o);
                    class Mine extends Uint8Array { tag = 'mine' + i }
                    const proto = Object.create(Mine.prototype);
                    const ctor = function () {}.bind();
                    keep = null;
                    const b = new Mine(100 * 2 ** 20);
                    keep = [b, new ArrayBuffer(100 * 2 ** 20)];
                    b[1] = i;
                    sum += b[1] + o.a[1] + objects.length;
                    if (Object.getPrototypeOf(b) === Mine.prototype && b.tag === 'mine' + i && b.length === 100 * 2 ** 20 && o.s === 'x' + i && proto instanceof Mine && typeof ctor === 'function') made++;
                }
                globalThis.result = made + ' ' + sum + ' ' + objects.map((o) => o.s + o.a.join()).join('|').length;
            ";
            let r = run(js, text);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert_eq!(read(js, "result"), "12 276 82", "jit {jit}: every buffer was made, each after collecting the last, and nothing live moved under the code");
        });
    }
}

#[test]
fn a_buffer_made_by_the_host_does_not_collect_under_it() {
    let pool = Arc::new(AtomicUsize::new(256 * MIB));
    with_loop(false, Some(64 * MIB), |js| {
        js.set_heap_room(Some(from_pool(&pool)));
        assert!(run(js, "globalThis.keep = [new ArrayBuffer(100 * 2 ** 20), new ArrayBuffer(100 * 2 ** 20)]").is_ok());
        let (made, before, after) = js.enter(|a| {
            let before = a.mc.generation();
            let ctor = a.eval_code("keep = null; ArrayBuffer", j8framework::CodeKind::Eval).expect("the constructor");
            let held = a.string("still here");
            let r = a.construct(ctor, &[Value::Number(f64::from(100 * (1 << 20)))], ctor);
            if r.is_err() {
                _ = a.take_exception();
            }
            let text = String::from(&**a.to_string(held.into()).expect("a string"));
            (r.is_ok() && text == "still here", before, a.mc.generation())
        });
        assert!(!made, "the host's call keeps values the collector cannot see, so the buffer is refused as before");
        assert_eq!(before, after, "and nothing was collected under the host");
    });
}

/// What runs while the bytes under it move goes on in the new ones, and the old view reads and writes nothing. Expected values from Node.
const MOVING: &[(&str, &str, &str)] = &[
    (
        "a wasm loop whose import grows its memory",
        r"let mem, old, was; const { run, mem: m } = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0,1,9,2,96,0,0,96,1,127,1,127,2,8,1,1,109,2,99,98,0,0,3,2,1,1,5,4,1,1,1,4,7,13,2,3,114,117,110,0,1,3,109,101,109,2,0,10,65,1,63,1,2,127,3,64,32,1,65,2,116,65,252,1,113,32,1,54,2,0,32,1,65,244,3,70,4,64,16,0,11,32,2,32,1,65,2,116,65,252,1,113,40,2,0,106,33,2,32,1,65,1,106,34,1,32,0,72,13,0,11,32,2,11])), { m: { cb() { old = new Int32Array(mem.buffer); was = old[500 & 63]; mem.grow(1); } } }).exports; mem = m; const out = []; for (let k = 0; k < 3; k++) { const sum = run(1000); const now = new Int32Array(mem.buffer); out.push(sum, was, old.length, String(old[0]), now[999 & 63], now.length); } globalThis.result = out.join()",
        "499500,500,0,undefined,999,32768,499500,500,0,undefined,999,49152,499500,500,0,undefined,999,65536",
    ),
    (
        "a loop over a view of a memory its callback grows",
        r"const m = new WebAssembly.Memory({ initial: 1, maximum: 8 }); function f(v, cb) { let s = 0; for (let i = 0; i < 4000; i++) { v[i & 15] = i; if (i === 2000) cb(); const x = v[i & 15]; s += x === undefined ? 1 : 0; } return s; } const out = []; for (let k = 0; k < 4; k++) { const v = new Int32Array(m.buffer); const s = f(v, () => m.grow(1)); const n = new Int32Array(m.buffer); out.push(s, v.length, v.byteLength, n[2000 & 15], n[2001 & 15], n.length); n[0] = -1; out.push(v[0] === undefined, n[0]); } globalThis.result = out.join()",
        "2000,0,0,2000,1985,32768,true,-1,2000,0,0,2000,1985,49152,true,-1,2000,0,0,2000,1985,65536,true,-1,2000,0,0,2000,1985,81920,true,-1",
    ),
    (
        "a loop over a view of a buffer its callback transfers",
        r"function f(v, cb) { let s = 0; for (let i = 0; i < 4000; i++) { v[i & 15] = i; if (i === 2000) cb(); s += v[i & 15] === undefined ? 1 : 0; } return s; } const out = []; for (let k = 0; k < 4; k++) { const b = new ArrayBuffer(64); let to; const v = new Int32Array(b); const s = f(v, () => { to = b.transfer(k % 2 ? 128 : 64); }); const n = new Int32Array(to); out.push(s, v.length, b.byteLength, b.detached, n[2000 & 15], n[2001 & 15], n.length); } globalThis.result = out.join()",
        "2000,0,0,true,2000,1985,16,2000,0,0,true,2000,1985,32,2000,0,0,true,2000,1985,16,2000,0,0,true,2000,1985,32",
    ),
];

#[test]
fn bytes_that_move_under_running_code_are_not_used_any_more() {
    for jit in [false, true] {
        for (what, text, want) in MOVING {
            with_loop(jit, None, |js| {
                assert!(run(js, text).is_ok(), "jit {jit}: {what}");
                assert_eq!(read(js, "result"), *want, "jit {jit}: {what}");
            });
        }
    }
}

/// The bytes of a module as JavaScript.
fn wasm(wat: &str) -> String {
    let buf = wast::parser::ParseBuffer::new(wat).expect("lexes");
    let bytes = wast::parser::parse::<wast::Wat>(&buf).expect("parses").encode().expect("encodes");
    format!("new Uint8Array({bytes:?})")
}

fn throws(expr: &str) -> String {
    format!("(() => {{ try {{ {expr}; return 'no error' }} catch (e) {{ return e.constructor.name }} }})()")
}

#[test]
fn the_room_callback_grants_room_for_wasm_memory() {
    for jit in [false, true] {
        with_loop(jit, Some(64 * MIB), |js| {
            js.set_heap_room(Some(Box::new(|room, want| if want <= 512 * MIB { want } else { room })));
            let r = run(js, "globalThis.m = new WebAssembly.Memory({ initial: 1 }); m.grow(6399); globalThis.result = 'granted'; try { m.grow(3200) } catch (e) { result = e.name }");
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert_eq!(read(js, "result + ' ' + m.buffer.byteLength / 65536"), "RangeError 6400", "jit {jit}: 400 MiB of the 512, and not 200 more");
        });
        with_loop(jit, Some(64 * MIB), |js| {
            js.set_heap_room(Some(Box::new(|room, want| if want <= 512 * MIB { want } else { room })));
            let fill = wasm(
                r#"(module (memory 1) (func (export "fill") (result i32)
                    (loop $more (br_if $more (i32.and (i32.lt_u (memory.size) (i32.const 9600)) (i32.ne (memory.grow (i32.const 100)) (i32.const -1)))))
                    (memory.size)))"#,
            );
            let text = format!("globalThis.pages = new WebAssembly.Instance(new WebAssembly.Module({fill})).exports.fill()");
            assert!(run(js, &text).is_ok(), "jit {jit}");
            let pages: usize = read(js, "String(pages)").parse().expect("a number");
            assert!((400 * MIB..=512 * MIB).contains(&(pages << 16)), "jit {jit}: a module that grows its own memory gets the room too, and no more: {pages}");
        });
    }
}

/// A guest that asks for more than there may be, or than there is, gets an error it can catch; the process goes on. The JavaScript interface has memories of 65,536 pages at
/// most with 32-bit addresses and 262,144 with 64-bit ones, though a descriptor or a module may name a larger maximum.
#[test]
fn wasm_memory_too_large_is_refused() {
    let grows = wasm(
        r#"(module (memory (export "m") i64 1)
            (func (export "grow") (param i64) (result i64) (memory.grow (local.get 0)))
            (func (export "size") (result i64) (memory.size)))"#,
    );
    let mut cases = vec![
        (
            format!(
                "(() => {{ const {{ grow, size }} = new WebAssembly.Instance(new WebAssembly.Module({grows})).exports; return [grow(2n ** 36n), grow(262_144n), grow(2n ** 63n), grow(1n), size()].join() }})()"
            ),
            "-1,-1,-1,1,2",
        ),
        ("String(new WebAssembly.Memory({ initial: 1n, maximum: 2n ** 37n - 1n, address: 'i64' }).buffer.byteLength)".into(), "65536"),
    ];
    for expr in [
        "new WebAssembly.Memory({ initial: 2n ** 36n, address: 'i64' })",
        "new WebAssembly.Memory({ initial: 2n ** 36n, maximum: 2n ** 37n - 1n, address: 'i64' })",
        "new WebAssembly.Memory({ initial: 262_145n, address: 'i64' })",
        "new WebAssembly.Memory({ initial: 1n, maximum: 2n ** 37n, address: 'i64' })",
        "new WebAssembly.Memory({ initial: 65_537 })",
        "new WebAssembly.Memory({ initial: 1n, address: 'i64' }).grow(262_144n)",
        "new WebAssembly.Memory({ initial: 1n, address: 'i64' }).grow(2n ** 48n)",
        "new WebAssembly.Memory({ initial: 1 }).grow(65_536)",
    ] {
        cases.push((throws(expr), "RangeError"));
    }
    for declared in ["i64 68719476736", "i64 262145"] {
        cases.push((throws(&format!("new WebAssembly.Instance(new WebAssembly.Module({}))", wasm(&format!("(module (memory {declared}))")))), "RangeError"));
    }
    for jit in [false, true] {
        with_loop(jit, None, |js| {
            for (text, want) in &cases {
                assert_eq!(read(js, text), *want, "jit {jit}: {text}");
            }
        });
    }
}

/// Bytes of memory this process has now.
fn resident() -> usize {
    let ps = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().expect("ps");
    String::from_utf8_lossy(&ps.stdout).trim().parse::<usize>().expect("KiB") << 10
}

/// With 64-bit addresses a memory grows past 4 GiB, and the system backs only the pages that were touched. The other tests here hold much less than half of it.
#[test]
fn a_memory_of_gigabytes_takes_what_is_touched() {
    const GROWN: usize = 5 << 30;
    for jit in [false, true] {
        with_loop(jit, None, |js| {
            let before = resident();
            let text = "globalThis.m = new WebAssembly.Memory({ initial: 1n, address: 'i64' }); new Uint8Array(m.buffer)[7] = 9; const was = m.grow(81_919n); \
                        [was, m.buffer.byteLength, new Uint8Array(m.buffer, 0, 8)[7], new Uint8Array(m.buffer, 2 ** 32 + 5, 1)[0]].join()";
            assert_eq!(read(js, text), format!("1,{GROWN},9,0"), "jit {jit}");
            let more = resident().saturating_sub(before);
            assert!(more < GROWN / 2, "jit {jit}: {} MiB for a page or two", more >> 20);
            assert_eq!(read(js, "m.buffer.byteLength"), GROWN.to_string(), "jit {jit}: it was there all the while");
        });
    }
}

/// A memory for which there is no room has the heap collected first, so that those that were let go of are not in its way.
#[test]
fn memories_let_go_of_make_room_for_others() {
    for jit in [false, true] {
        with_loop(jit, Some(128 * MIB), |js| {
            let text = "const kept = []; const made = () => { try { kept.push(new WebAssembly.Memory({ initial: 256 })); return true } catch { return false } };
                let first = 0; while (made()) first++;
                kept.length = 0; const again = made();
                kept.length = 0; let small = 0; for (; small < 100; small++) if (!made()) break; else kept.length = 0;
                globalThis.seen = [first > 4 && first < 17, again, small].join()";
            assert!(run(js, text).is_ok());
            assert_eq!(read(js, "seen"), "true,true,100", "{jit}");
        });
    }
}
