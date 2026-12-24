//! A collection that comes due in a function machine code calls is for the code that called it to serve: the function cannot, as its caller holds
//! values in registers. Until then a heap limit and a termination still stop it.

use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{CreateParams, Error, Isolate, Quota, ScriptKind, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

const MIB: usize = 1 << 20;
const LIMIT: usize = 32 * MIB;
/// Less than the garbage each script makes, and more than starting up leaves.
const SMALL: usize = 4 * MIB;

/// Each calls a function with a loop of its own, which is called rather than inlined, and makes megabytes of garbage.
const GARBAGE: [(&str, &str); 5] = [
    (
        "machine code calls machine code",
        "function each(a, i) { let last; for (let k = 0; k < 4; k++) { a[k] = i; last = [i, { k }]; } return last[0]; }
         function all(n) { const a = new Uint8Array(8); let sum = 0; for (let i = 0; i < n; i++) sum += each(a, i) & 1; return sum; }
         if (all(12000) !== 6000) throw new Error('wrong sum');",
    ),
    (
        "the interpreter calls machine code",
        "function each(a, i, n) { let last; for (let k = 0; k < n; k++) { a[k & 7] = i; last = [i, { k }]; } return last[0]; }
         const a = new Uint8Array(8); let sum = 0;
         for (let i = 0; i < 40; i++) sum += each(a, i, 1200) & 1;
         if (sum !== 20) throw new Error('wrong sum');",
    ),
    (
        "machine code runs a generator",
        "function* each(a, i) { let last; for (let k = 0; k < 4; k++) { a[k] = i; last = [i, { k }]; } return last[0]; }
         function all(n) { const a = new Uint8Array(8); let sum = 0; for (let i = 0; i < n; i++) sum += each(a, i).next().value & 1; return sum; }
         if (all(12000) !== 6000) throw new Error('wrong sum');",
    ),
    (
        "machine code in a generator calls what is never compiled",
        "function slow(i, n) { let last; try { for (let k = 0; k < n; k++) last = [i, { k }]; } catch {} return last[0]; }
         function* each(n) { const kept = [{ n }]; let sum = 0; for (let i = 0; i < n; i++) sum += slow(i, i < 200 ? 4 : 4000) & 1; yield sum + kept[0].n; }
         if (each(212).next().value !== 318) throw new Error('wrong sum');",
    ),
    (
        "three functions deep",
        "function inner(i) { let last; for (let k = 0; k < 4; k++) last = [i, { k }]; return last[0]; }
         function each(i) { let last; for (let k = 0; k < 2; k++) last = inner(i); return last; }
         function all(n) { let sum = 0; for (let i = 0; i < n; i++) sum += each(i) & 1; return sum; }
         if (all(6000) !== 3000) throw new Error('wrong sum');",
    ),
];
const NO_GARBAGE: &str = "function each(a, i) { let last; for (let k = 0; k < 4; k++) { a[k] = i; last = a[k]; } return last; }
    function all(n) { const a = new Uint8Array(8); let sum = 0; for (let i = 0; i < n; i++) sum += each(a, i) & 1; return sum; }
    if (all(12000) !== 6000) throw new Error('wrong sum');";

/// `down` never comes back to the loop that called it.
const KEEP_BELOW: &str = "function fill(keep) { for (let k = 0; k < 4; k++) keep.push([k, { k }]); return keep.length; }
    function down(n, keep) { if (n > 0) return down(n - 1, keep) + 1; for (;;) fill(keep); }
    for (let i = 0; i < 200; i++) fill([]);
    function all() { let sum = 0; for (let i = 0; i < 9; i++) sum += down(200, []); return sum; }
    all();";
const SPIN_BELOW: &str = "function each(a, i) { let last; for (let k = 0; k < 4; k++) { a[k] = i; last = [i, { k }]; } return last[0]; }
    function down(n, a) { if (n > 0) return down(n - 1, a) + 1; let sum = 0; for (;;) sum += each(a, 1); }
    function all() { let sum = 0; for (let i = 0; i < 9; i++) sum += down(20, new Uint8Array(8)); return sum; }
    all();";

/// `section` runs in a callback of one loop, and a collection comes due in `put`, below the loop of that callback.
const SECTION: &str = "class Bytes {
      constructor() { this.length = 0; this.buffer = new Uint8Array(8192); }
      room(n) { if (this.buffer.length - this.length >= n) return; const more = new Uint8Array(this.buffer.length * 2); more.set(this.buffer); this.buffer = more; }
      put(v) { this.room(5); for (let i = 0; i < 5; i++) { const low = v & 0xff; v >>>= 7; if (v === 0) { this.buffer[this.length++] = low; return; } this.buffer[this.length++] = low | 0x80; } }
      text(s) { this.put(s.length); for (let i = 0; i < s.length; i++) this.put(s.charCodeAt(i)); }
    }
    const names = []; for (let i = 0; i < 30000; i++) names.push({ name: 'f' + i, index: i });
    function section(f) { const s = new Bytes; f(s); return s.length; }
    const length = section(s => { for (const e of names) { s.text(e.name); s.put(e.index); } });
    if (length !== 272378) throw new Error('wrong length ' + length);";
const SECTION_ENV: &str = "J8_TEST_SECTION";
const BUILDER: &str = include_str!("wasm-jsapi/wasm-module-builder.js");
const NUMBERS: &str = "var out = new Binary; for (let i = 0; i < 150000; i++) out.emit_u32v(i);";
/// A hot loop, and then a function that runs long at its first call.
const TAIL: &str = "function one(i) { return i & 1; }
    function tail(n) { let sum = 0; for (let i = 0; i < n; i++) sum += i % 3; return sum; }
    var odd = 0; for (let i = 0; i < 100000; i++) odd += one(i);
    if (odd !== 50000 || tail(1200000) !== 1200000) throw new Error('wrong sum');";
/// A function that is never compiled, as it catches; it returns `n`.
const SLOW: &str = "function slow(n) { let sum = 0; try { for (let i = 0; i < n; i++) sum += i % 3; } catch {} return sum; }
    function same(got, want) { if (got !== want) throw new Error('got ' + got + ', not ' + want); }
    const long = []; for (let i = 0; i < 103; i++) long.push(i < 100 ? 3 : 999999);";
/// Once it is hot, the code of each makes three calls that run for many slices.
const HANDED: [(&str, &str); 10] = [
    ("one call deep", "function all(k) { let sum = 0; for (let i = 0; i < k; i++) sum += slow(long[i]); return sum; } same(all(103), 300 + 3 * 999999);"),
    (
        "three calls deep",
        "function low(n) { let sum = 0; for (let i = 0; i < 2; i++) sum += slow(n); return sum + 1; }
         function mid(n) { let sum = 0; for (let i = 0; i < 2; i++) sum += low(n); return sum + 1; }
         function all(k) { let sum = 0; for (let i = 0; i < k; i++) sum += mid(long[i]); return sum; }
         same(all(103), 1500 + 3 * (4 * 999999 + 3));",
    ),
    (
        "a function that is not always the same",
        "const three = [n => slow(n) + 1, n => slow(n) + 2, slow];
         function all(k) { let sum = 0; for (let i = 0; i < k; i++) sum += three[i % 3](long[i]); return sum; }
         same(all(103), 300 + 3 * 999999 + 35 + 2 * 34);",
    ),
    (
        "both change what they close over",
        "function both() {
           let seen = 0;
           function low(n) { try { for (let i = 0; i < n; i++) seen++; } catch {} return seen; }
           return k => { let sum = 0; for (let i = 0; i < k; i++) { seen += 5; const got = low(long[i]); if (got !== seen) throw new Error('two of them'); seen -= 5; sum += seen; } return sum; };
         }
         same(both()(103), 15150 + 900 + 6 * 999999);",
    ),
    (
        "an exception goes through",
        "function fail(n) { const sum = slow(n); if (sum > 3) throw sum; return 0; }
         function mid(n) { let sum = 0; for (let i = 0; i < 2; i++) sum += fail(n); return sum; }
         function all(k) { let sum = 0; for (let i = 0; i < k; i++) sum += mid(long[i]); return sum; }
         let caught = 0; for (let i = 0; i < 3; i++) { try { all(101); } catch (e) { caught += e; } }
         same(caught, 3 * 999999);",
    ),
    (
        "methods, with objects that are on no heap yet",
        "const o = { slow(p, n) { const got = slow(n); return p.x + got; } };
         function all(k) { let sum = 0; for (let i = 0; i < k; i++) { const p = { x: i, y: { z: i } }; const got = slow(long[i]); sum += p.x + p.y.z + got; sum += o.slow(p, long[i]); } return sum; }
         same(all(103), 3 * 5253 + 2 * (300 + 3 * 999999));",
    ),
    (
        "what is only read after it",
        "function mid(n, x, y) { const twice = x * 2, half = y / 2; let got = 0; for (let i = 0; i < 2; i++) got += slow(n); return got + twice + half + x + y; }
         function all(k) {
           let sum = 0;
           for (let i = 0; i < k; i++) { const text = 't' + i, part = i * 2.5, odd = i % 2 === 1, o = { i }; const got = mid(long[i], i, i + 1); sum += got + text.length + part + (odd ? 1 : 0) + o.i; }
           return sum;
         }
         same(all(103), 6043125.5);",
    ),
    (
        "more arguments than machine code takes",
        "function five(n, a, b, c, d) { const got = slow(n); return got + a + b * 2 + c * 3 + d * 4 + arguments.length; }
         function six(n, a, b, c, d, e) { let got = 0; for (let i = 0; i < 2; i++) got += slow(n); return got + a + b + c + d + e; }
         function all(k) { let sum = 0; for (let i = 0; i < k; i++) sum += five(long[i], 1, i, 0.5, i + 1) + six(long[i], i, 2, 3, i / 2, 5) + six(long[i], 1, 2, 3, 4, 5, 6); return sum; }
         same(all(103), 15044642);",
    ),
    (
        "too deep after it",
        "function deep(n) { return n < 0 ? 0 : deep(n + 1) + 1; }
         function mid(n) { let sum = 0; for (let i = 0; i < 2; i++) sum += slow(n); return n > 3 ? deep(sum) : sum; }
         function all(k) { let sum = 0; for (let i = 0; i < k; i++) sum += mid(long[i]); return sum; }
         same(all(100), 600);
         let caught = 0; for (let i = 0; i < 3; i++) { try { all(101); } catch (e) { caught += e instanceof RangeError ? 1 : 0; } }
         same(caught, 3);",
    ),
    (
        "deep in a recursion",
        "function down(n, m) { let sum = 0; for (let i = 0; i < 2; i++) sum += i; return n > 0 ? down(n - 1, m) + sum : slow(m); }
         for (let i = 0; i < 103; i++) same(down(1000, long[i]), 1000 + long[i]);",
    ),
];
/// A native is in between: the call waits, and what it gives is right.
const BENEATH_NATIVES: &str =
    "function all(k) { let sum = 0; for (let i = 0; i < k; i++) sum += [3, 1, 2].map(x => slow(x * 9000))[1] + [2, 1].sort((a, b) => slow(9000) - 9000 + a - b)[0]; return sum; }
    same(all(40), 40 * 9001);";

fn with_loop<R>(jit: bool, limit: usize, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = if jit { Executor::default().with_tier(Jit::from(64)) } else { Executor::default() };
        let js = set.spawn(executor, &Builtins);
        js.set_heap_limit(NonZeroUsize::new(limit), None);
        f(&js)
    })
}

fn run(js: &EventLoop<'_>, text: &str) -> Result<(), Error> {
    js.eval(&Source { text, file: "collect.js" }, ScriptKind::Classic).and_then(|_| js.run())
}

/// A collection is due after every 256 KiB.
fn often() -> CreateParams {
    CreateParams { collect_threshold: NonZeroUsize::new(MIB / 4), ..CreateParams::default() }
}

/// How many collections ran while `text` did.
fn collections(what: &str, text: &str, jit: bool) -> u64 {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, often());
    let executor = Executor::default();
    let executor = if jit { executor.with_tier(Jit::from(64)) } else { executor };
    let context = isolate.create_context(&Builtins);
    let before = isolate.gc_cycles();
    let done = executor.eval(&mut isolate, &context, &Source { text, file: "collect.js" });
    assert!(done.is_ok(), "{what}, jit {jit}: {:?}", done.err());
    isolate.gc_cycles() - before
}

#[test]
fn a_collection_due_in_a_callee_is_served() {
    for (what, text) in GARBAGE {
        let (interpreted, compiled) = (collections(what, text, false), collections(what, text, true));
        assert!(interpreted > 4, "{what}: too little garbage to tell: {interpreted} collections");
        assert!(compiled * 2 >= interpreted, "{what}: {compiled} collections with machine code, {interpreted} without");
    }
}

/// Run again in a process of its own, whose log says when machine code is left.
#[test]
fn a_collection_that_waits_does_not_stop_every_call() {
    const NAME: &str = "a_collection_that_waits_does_not_stop_every_call";
    if std::env::var_os(SECTION_ENV).is_some() {
        turns(SECTION, Some(64));
        return;
    }
    let exe = std::env::current_exe().expect("this test's program");
    let out = std::process::Command::new(exe).args([NAME, "--exact", "--nocapture"]).env(SECTION_ENV, "1").env("J8_JIT_LOG", "1").output().expect("it runs");
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    assert!(log.contains("j8jit: compile"), "nothing was compiled");
    let left = log.lines().filter(|l| l.starts_with("j8jit: deopt")).count();
    assert!(left < 1000, "machine code was left {left} times");
}

/// How often the host had its turn while `text` ran.
fn turns(text: &str, jit: Option<u32>) -> usize {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, often());
    let executor = Executor::default();
    let executor = if let Some(threshold) = jit { executor.with_tier(Jit::from(threshold)) } else { executor };
    let context = isolate.create_context(&Builtins);
    let mut job = executor.start(&Source { text, file: "turns.js" }, ScriptKind::Classic).expect("it compiles");
    let mut turns = 1;
    while executor.resume(&mut isolate, &context, &mut job, &mut Quota::from(Executor::SLICE)).expect("it runs").is_none() {
        turns += 1;
    }
    turns
}

#[test]
fn a_loop_of_calls_gives_the_host_its_turn() {
    let text = format!("{BUILDER}\n{NUMBERS}");
    let (interpreted, compiled) = (turns(&text, None), turns(&text, Some(64)));
    assert!(interpreted > 50, "the script is too short to tell: {interpreted} turns");
    assert!(compiled * 2 >= interpreted, "{compiled} turns with machine code, {interpreted} without");
}

#[test]
fn what_comes_after_a_hot_loop_gives_the_host_its_turn() {
    let (interpreted, compiled) = (turns(TAIL, None), turns(TAIL, Some(64)));
    assert!(interpreted > 50, "the script is too short to tell: {interpreted} turns");
    assert!(compiled * 4 >= interpreted, "{compiled} turns with machine code, {interpreted} without");
}

#[test]
fn a_call_that_runs_long_gives_the_host_its_turn() {
    let counted = HANDED.map(|(what, text)| {
        let text = format!("{SLOW}\n{text}");
        (what, turns(&text, None), turns(&text, Some(64)))
    });
    for (what, interpreted, _) in counted {
        assert!(interpreted > 50, "{what}: too short to tell: {interpreted} turns");
    }
    let without: Vec<_> = counted.iter().filter(|(_, interpreted, compiled)| compiled * 4 < *interpreted).collect();
    assert!(without.is_empty(), "turns without and with machine code: {without:?}");
}

/// Each frame of a recursion goes to the interpreter once, and not again for every one of its callers.
#[test]
fn a_deep_recursion_is_handed_over_in_time_that_grows_with_its_depth() {
    let rest = "if (globalThis.never) { globalThis.never++; }".repeat(12);
    let time = |depth: usize| {
        let text = format!(
            "{SLOW} function down(n, m) {{ {rest} return n > 0 ? down(n - 1, m) + 1 : slow(m); }}
             for (let i = 0; i < 300; i++) same(down(10, 3), 13);
             for (let i = 0; i < 20; i++) same(down({depth}, 30000), {depth} + 30000);"
        );
        let runs = [(); 3].map(|()| {
            let start = Instant::now();
            let handed = turns(&text, Some(64));
            assert!(handed > 20, "too few to tell: {handed} turns");
            start.elapsed()
        });
        runs.into_iter().min().expect("three runs")
    };
    let [shallow, deep] = [1000, 8000].map(time);
    assert!(deep < shallow * 10, "{shallow:?}, and {deep:?} when it is eight times as deep");
}

/// Every caller of a recursion has objects in registers when what it called has to collect.
#[test]
fn what_the_callers_of_a_recursion_hold_is_kept_when_it_is_handed_over() {
    for (what, bottom, want) in [("it returns", "return sum", "n * (n + 1) + 299"), ("it throws", "throw { sum, o }", "'thrown 299 1'")] {
        let text = format!(
            "function litter(o) {{ let sum = 0; for (let i = 0; i < 300; i++) sum = [{{ i }}, new Array(20)][0].i; {bottom}; }}
             function down(n, o) {{ const p = {{ x: n }}, q = [n]; const got = n > 1 ? down(n - 1, p) : litter(p); if (o.x !== n + 1) throw new Error('not its own'); return got + p.x + q[0]; }}
             for (let i = 0; i < 940; i++) {{
               const n = i < 900 ? 2 : 1000; let got;
               try {{ got = down(n, {{ x: n + 1 }}); }} catch (e) {{ if (e instanceof Error) throw e; got = 'thrown ' + e.sum + ' ' + e.o.x; }}
               if (got !== ({want})) throw new Error('got ' + got);
             }}"
        );
        for jit in [false, true] {
            assert!(collections(what, &text, jit) > 20, "{what}, jit {jit}: too little garbage to tell");
        }
    }
}

#[test]
fn a_call_beneath_a_native_waits() {
    let text = format!("{SLOW}\n{BENEATH_NATIVES}");
    assert!(turns(&text, Some(64)) > 0, "it has turns at all");
}

#[test]
fn a_callee_that_makes_no_garbage_is_not_stopped_for_a_collection() {
    let compiled = collections("no garbage", NO_GARBAGE, true);
    assert!(compiled <= 2, "{compiled} collections without garbage");
}

#[test]
fn garbage_in_a_callee_stays_under_the_heap_limit() {
    for (what, text) in GARBAGE {
        for jit in [false, true] {
            let done = with_loop(jit, SMALL, |js| run(js, text));
            assert!(done.is_ok(), "{what}, jit {jit}: {:?}", done.err());
        }
    }
}

#[test]
fn a_callee_that_never_returns_is_stopped_at_the_heap_limit() {
    for jit in [false, true] {
        with_loop(jit, LIMIT, |js| {
            let done = run(js, KEEP_BELOW);
            assert!(matches!(done, Err(Error::Terminated)), "jit {jit}: {:?}", done.err());
            assert!(js.heap_used() < LIMIT, "jit {jit}: what it kept is collected: {}", js.heap_used());
        });
    }
}

#[test]
fn a_callee_that_never_returns_is_terminated() {
    for jit in [false, true] {
        with_loop(jit, 0, |js| {
            let handle = js.handle();
            let (done, late) = std::thread::scope(|s| {
                let asked = s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    handle.terminate();
                    Instant::now()
                });
                let done = run(js, SPIN_BELOW);
                (done, asked.join().map(|at| at.elapsed()))
            });
            assert!(matches!(done, Err(Error::Terminated)), "jit {jit}: {:?}", done.err());
            assert!(late.is_ok_and(|t| t < Duration::from_secs(5)), "jit {jit}: it went on after it was terminated");
        });
    }
}
