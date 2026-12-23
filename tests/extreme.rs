//! Hostile scripts: each runs in a process of its own, which must end in time, within its memory, and without crashing.
//!
//! The parent starts this same program again for one script (`CHILD`), watches how much memory it takes and kills it when it
//! runs too long, so a script that gets past a limit fails its test instead of taking the machine down.

use std::io::Read;
use std::num::NonZeroUsize;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor, WebAssembly};
use j8framework::{Error, ScriptKind, Source, Value};
use j8platform::DefaultPlatform;

const SETUP: &str = "J8_EXTREME_SETUP";
const TEXT: &str = "J8_EXTREME_TEXT";
const WAY: &str = "J8_EXTREME_WAY";
const LIMIT: &str = "J8_EXTREME_LIMIT";
const STOP: &str = "J8_EXTREME_STOP";

const HEAP: usize = 32 << 20;
/// What the process may take beyond an idle one under `HEAP`: garbage not collected yet, and one refused allocation.
const MEMORY: usize = 6 * HEAP;
const RUN: Duration = Duration::from_secs(20);
const SPIN: Duration = Duration::from_millis(100);
/// How long a termination may take to be seen.
const LAG: Duration = Duration::from_secs(1);
const WATCH: Duration = Duration::from_millis(2);

/// (func (export "f") (param i32) (if (local.get 0) (then (call 0 (n - 1)) (call 0 (n - 1)))))
const CALLS: &str = "const { f } = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 1,5,1,96,1,127,0, 3,2,1,0, 7,5,1,1,102,0,0, 10,23,1,21,0, 32,0,4,64, 32,0,65,1,107,16,0, 32,0,65,1,107,16,0, 11,11]))).exports; globalThis.f = f;";

/// How a script runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Way {
    #[default]
    Interpreted,
    /// Everything is compiled before it first runs.
    Compiled,
    /// As shipped: interpreted while the types it sees are recorded, and compiled in the background once it is hot.
    Shipped,
}

impl Way {
    const ALL: [Self; 3] = [Self::Interpreted, Self::Compiled, Self::Shipped];

    fn executor<'p>(self) -> Executor<'p> {
        match self {
            Self::Interpreted => Executor::default(),
            Self::Compiled => Executor::default().with_tier(j8jit::Jit::from(0)),
            Self::Shipped => Executor::default().with_tier(j8jit::Jit::default()),
        }
    }
}

#[derive(Default)]
struct Run<'a> {
    setup: &'a str,
    text: &'a str,
    way: Way,
    limit: Option<usize>,
    stop: bool,
}

#[derive(Debug)]
struct Ended {
    /// What the child reported: `ok`, `terminated` or `threw …`; `None` when it crashed or was killed.
    outcome: Option<String>,
    late: Duration,
    steps: u64,
    peak: usize,
    status: String,
}

impl Run<'_> {
    fn go(&self) -> Ended {
        let mut c = Command::new(std::env::current_exe().expect("this program"));
        c.args(["--exact", "child", "--ignored", "--nocapture"]).env(SETUP, self.setup).env(TEXT, self.text).env(WAY, format!("{:?}", self.way)).env(STOP, u8::from(self.stop).to_string());
        c.env(LIMIT, self.limit.unwrap_or(0).to_string());
        let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("the child starts");
        let mut stdout = child.stdout.take().expect("piped");
        let start = Instant::now();
        let mut peak = 0;
        let status = loop {
            if let Some(s) = child.try_wait().expect("a child") {
                break s.to_string();
            }
            if start.elapsed() > RUN {
                child.kill().expect("a running child");
                child.wait().expect("a killed child");
                break "still running, killed".into();
            }
            peak = peak.max(Self::resident(child.id()));
            std::thread::sleep(WATCH);
        };
        let mut text = String::new();
        stdout.read_to_string(&mut text).expect("text");
        let mut fields = text.lines().find_map(|l| l.split_once("@@").map(|(_, r)| r.splitn(3, ' '))).into_iter().flatten();
        let late = Duration::from_millis(fields.next().and_then(|f| f.parse().ok()).unwrap_or(0));
        let steps = fields.next().and_then(|f| f.parse().ok()).unwrap_or(0);
        Ended { outcome: fields.next().map(Into::into), late, steps, peak, status }
    }

    fn resident(pid: u32) -> usize {
        let out = Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().expect("ps");
        String::from_utf8_lossy(&out.stdout).trim().parse::<usize>().unwrap_or(0) << 10
    }
}

/// One script, for the parent.
#[test]
#[ignore = "started by the other tests"]
fn child() {
    let var = |k| std::env::var(k).unwrap_or_default();
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = Way::ALL.into_iter().find(|w| format!("{w:?}") == var(WAY)).expect("a way to run").executor();
        let js = set.spawn(executor, &WebAssembly::from(Builtins));
        if var(STOP) == "1" {
            // The first compilation on this thread also sets the compiler up, which takes a debug build a quarter of a second, and far more on a full machine
            js.eval(&Source { text: "for (let i = 0; i < 3; i++);", file: "warm.js" }, ScriptKind::Classic).expect("a loop runs");
        }
        js.eval(&Source { text: &var(SETUP), file: "setup.js" }, ScriptKind::Classic).expect("the setup runs");
        js.set_heap_limit(var(LIMIT).parse().ok().and_then(NonZeroUsize::new), None);
        let handle = js.handle();
        let before = js.spent();
        let start = Instant::now();
        let r = std::thread::scope(|s| {
            if var(STOP) == "1" {
                s.spawn(|| {
                    std::thread::sleep(SPIN);
                    handle.terminate();
                });
            }
            let r = js.eval(&Source { text: &var(TEXT), file: "extreme.js" }, ScriptKind::Classic).and_then(|_| js.run());
            (r, start.elapsed())
        });
        let what = match r.0 {
            Ok(()) => "ok".into(),
            Err(Error::Terminated) => "terminated".into(),
            Err(e) => format!("threw {e:?}").replace('\n', " "),
        };
        println!("@@{} {} {what}", r.1.saturating_sub(SPIN).as_millis(), js.spent() - before);
        // The isolate is still usable after whatever the script did.
        js.set_heap_limit(None, None);
        js.enter(|a| assert_eq!(a.get_named(Value::Object(a.context.global), "undefined").expect("a global"), Value::Undefined));
    });
}

/// Runs every case and lists all that went wrong, not only the first.
fn all(cases: &[(&str, Run<'_>)], wrong: impl Fn(&Ended) -> Option<&'static str>) {
    let mut bad = Vec::new();
    for (what, run) in cases {
        let e = run.go();
        let verdict = wrong(&e);
        println!(
            "{:<34} {:<11} late {:>5} ms  peak {:>5} MiB  {:<24} {}",
            what,
            format!("{:?}", run.way),
            e.late.as_millis(),
            e.peak >> 20,
            e.outcome.as_deref().unwrap_or(&e.status).chars().take(60).collect::<String>(),
            verdict.unwrap_or("fine")
        );
        if let Some(why) = verdict {
            bad.push(format!("{what} ({:?}): {why}: {e:?}", run.way));
        }
    }
    assert!(bad.is_empty(), "{} of {}:\n{}", bad.len(), cases.len(), bad.join("\n"));
}

/// Makes `x` an array of `n` elements. Only the first few thousand are computed: computing them all took longer than a script may run.
fn doubled(element: &str, n: usize) -> String {
    format!("globalThis.x = Array.from({{ length: 3000 }}, (_, i) => {element}); while (x.length < {n}) x = x.concat(x); x.length = {n};")
}

/// A script that is terminated ends soon, whatever builtin it is in.
#[test]
fn a_termination_is_seen_in_time() {
    terminated_in_time(&[
        ("a loop", "", "for (;;) {}"),
        ("sort", &doubled("String((i * 7919) % 1000003)", 6_000_000), "x.sort()"),
        ("sort with a comparator", &doubled("(i * 7919) % 1000003", 3_000_000), "for (;;) x.slice().sort((a, b) => a - b)"),
        ("slice", &doubled("i", 3_000_000), "for (;;) x.slice()"),
        ("JSON.parse", "globalThis.x = '[' + '{\"a\":[1,2,3]},'.repeat(6e6) + '1]';", "JSON.parse(x)"),
        ("JSON.stringify", &doubled("({ a: i, b: [i] })", 3_000_000), "JSON.stringify(x)"),
        ("BigInt powers", "", "for (;;) 3n ** 600000n"),
        ("a BigInt as text", "globalThis.x = (1n << 1048575n) - 1n;", "for (;;) x.toString()"),
        ("indexOf over a huge length", "", "Array.prototype.indexOf.call({ length: 2 ** 53 - 1 }, 1)"),
        ("join over a huge length", "", "Array.prototype.join.call({ length: 2 ** 32 - 1 }, '')"),
        ("a microtask that makes another", "", "(function f() { Promise.resolve().then(f) })()"),
    ]);
}

#[test]
#[ignore = "the regular expression engine does not look for a termination while it backtracks"]
fn a_termination_is_seen_in_time_by_patterns() {
    terminated_in_time(&[("a backtracking pattern", "", "/^(a+)+$/.test('a'.repeat(40) + 'b')"), ("a backreference pattern", "", "/^(a*)*\\1$/.test('a'.repeat(40) + 'b')")]);
}

/// Each script is its name, what runs before it, and the text that is terminated.
fn terminated_in_time(scripts: &[(&str, &str, &str)]) {
    let cases: Vec<_> = scripts.iter().flat_map(|&(what, setup, text)| Way::ALL.map(|way| (what, Run { setup, text, way, stop: true, limit: None }))).collect();
    all(&cases, |e| match e.outcome.as_deref() {
        Some("terminated") if e.late <= LAG => None,
        Some("terminated") => Some("terminated late"),
        Some("ok") => Some("ended by itself: the script is too short to tell"),
        Some(_) => Some("threw instead"),
        None => Some("crashed or hung"),
    });
}

/// Whatever a script fills memory with, the process stays near the heap limit.
#[test]
fn memory_stays_near_the_heap_limit() {
    near_the_heap_limit(&[
        ("arrays", "const k = []; for (;;) k.push(new Array(1000).fill(0))"),
        ("objects", "let k = null; for (;;) k = { k }"),
        ("strings kept", "const k = []; for (let i = 0; ; i++) k.push(('x' + i).repeat(1000))"),
        ("join", "const k = []; const a = new Array(2 ** 25); for (;;) k.push(a.join('ab'))"),
        ("split", "const s = 'x,'.repeat(4e6); const k = []; for (;;) k.push(s.split(','))"),
        ("buffers", "const k = []; for (;;) k.push(new Uint8Array(1 << 20).fill(1))"),
        ("BigInts", "let x = 1n; const k = []; for (;;) k.push(x = (x << 100000n) | 1n)"),
        ("functions from text", "const k = []; for (let i = 0; ; i++) k.push(new Function('return ' + i + ';' + '() => 0;'.repeat(200)))"),
        ("functions with a long text", "const k = []; for (let i = 0; ; i++) k.push(new Function('return ' + i + ';//' + 'a'.repeat(1e6)))"),
        ("a large pattern", "new RegExp('(a|b)'.repeat(2e6))"),
        ("reactions", "const p = new Promise(() => {}); for (;;) p.then(() => {})"),
        ("generators", "function* g() { yield 1 } const k = []; for (;;) { const i = g(); i.next(); k.push(i) }"),
        ("a WebAssembly memory", "const m = new WebAssembly.Memory({ initial: 1 }); for (;;) { m.grow(16); new Uint8Array(m.buffer).fill(1) }"),
        ("WebAssembly memories", "const k = []; for (;;) { const m = new WebAssembly.Memory({ initial: 16 }); new Uint8Array(m.buffer).fill(1); k.push(m) }"),
    ]);
}

#[test]
#[ignore = "memory outside the heap that the limit does not count yet: takes up to 13 GiB; `symbols` hangs"]
fn memory_stays_near_the_heap_limit_outside_the_heap() {
    near_the_heap_limit(&[
        ("a string that doubles", "let s = 'x'; for (;;) s += s"),
        ("repeat", "const k = []; for (;;) k.push('x'.repeat(2 ** 28))"),
        ("padStart", "const k = []; for (;;) k.push('x'.padStart(2 ** 28, 'ab'))"),
        ("replaceAll", "const s = 'x'.repeat(2e6); const k = []; for (;;) k.push(s.replaceAll('x', 'y'.repeat(100)))"),
        ("a map", "const m = new Map(); for (let i = 0; ; i++) m.set(i, i)"),
        ("properties", "const o = {}; for (let i = 0; ; i++) o['p' + i] = i"),
        ("symbols", "const o = {}; for (;;) o[Symbol()] = 1"),
        ("one large script", "(0, eval)('var a = [' + '{},'.repeat(3e6) + '1]')"),
        ("a WebAssembly table", "const t = new WebAssembly.Table({ initial: 1, element: 'externref' }); for (;;) t.grow(100000, {})"),
    ]);
}

fn near_the_heap_limit(scripts: &[(&str, &str)]) {
    let idle = Run::default().go().peak;
    let cases: Vec<_> = scripts.iter().flat_map(|&(what, text)| Way::ALL.map(|way| (what, Run { text, way, limit: Some(HEAP), ..Run::default() }))).collect();
    println!("idle: {} MiB", idle >> 20);
    all(&cases, |e| match e.outcome.as_deref() {
        None => Some("crashed or hung"),
        Some("ok") => Some("it was let through"),
        Some(_) if e.peak > idle + MEMORY => Some("took too much memory"),
        Some(_) => None,
    });
}

/// Nesting without end throws; it never overflows the native stack.
#[test]
fn nesting_throws_instead_of_crashing() {
    let scripts = [
        ("calls", "(function f() { f() })()"),
        ("getters", "const o = { get a() { return this.a } }; o.a"),
        ("toString", "const o = { toString() { return '' + this } }; '' + o"),
        ("sort calling sort", "(function f() { [2, 1].sort(f) })()"),
        ("replace calling replace", "(function f() { 'a'.replace(/a/, f) })()"),
        ("proxies", "let p = {}; for (let i = 0; i < 1e6; i++) p = new Proxy(p, {}); p.a"),
        ("bound functions", "let f = () => 1; for (let i = 0; i < 1e6; i++) f = f.bind(null); f()"),
        ("a prototype chain", "let o = {}; for (let i = 0; i < 1e6; i++) o = Object.create(o); o.a"),
        ("arrays as text", "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; String(a)"),
        ("flat", "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; a.flat(Infinity)"),
        ("JSON.stringify", "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; JSON.stringify(a)"),
        ("JSON.parse", "JSON.parse('['.repeat(1e6) + ']'.repeat(1e6))"),
        ("parentheses", "(0, eval)('('.repeat(1e6) + '1' + ')'.repeat(1e6))"),
        ("array literals", "(0, eval)('['.repeat(1e6) + ']'.repeat(1e6))"),
        ("unary operators", "(0, eval)('!'.repeat(1e6) + '1')"),
        ("a sum", "(0, eval)('1' + '+1'.repeat(1e6))"),
        ("blocks", "(0, eval)('{'.repeat(1e6) + '}'.repeat(1e6))"),
        ("functions", "(0, eval)('()=>'.repeat(1e6) + '1')"),
        ("a nested pattern", "new RegExp('('.repeat(1e6) + ')'.repeat(1e6))"),
        ("a pattern of many groups", "new RegExp('(?:a|b)*'.repeat(1e6))"),
        ("a nested pattern in the text", "(0, eval)('/' + '('.repeat(1e6) + ')'.repeat(1e6) + '/')"),
        ("a regular expression that hides a bracket", "(0, eval)('if(a)/)/.a(function(){'.repeat(1e5))"),
        ("a brace before a regular expression", "(0, eval)('a=>{}\\n/)/.a(function(){'.repeat(1e6))"),
        ("a Function", "Function('return ' + '('.repeat(1e6) + '1' + ')'.repeat(1e6))"),
        ("eval in deep calls", "(function f(n) { if (n) return f(n - 1); return eval('('.repeat(5000) + '1' + ')'.repeat(5000)) })(5000)"),
        ("a list the collector follows", "let k = null; for (let i = 0; i < 3e6; i++) k = { k }; globalThis.k = k; for (let i = 0; i < 1e6; i++) ({ i })"),
        (
            "WebAssembly calling JavaScript",
            "const g = () => new WebAssembly.Instance(m, { a: { g } }).exports; const m = new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 2,7,1,1,97,1,103,0,0, 3,2,1,0, 8,1,1, 10,6,1,4,0,16,0,11])); g()",
        ),
    ];
    let cases: Vec<_> = scripts.iter().flat_map(|&(what, text)| Way::ALL.map(|way| (what, Run { text, way, limit: Some(2 << 30), ..Run::default() }))).collect();
    all(&cases, |e| e.outcome.is_none().then_some("crashed or hung"));
}

/// Code that nests too deeply throws a RangeError a script can catch, and code that nests less runs.
#[test]
fn code_that_nests_deeply_runs_or_can_be_caught() {
    for (text, want) in [
        ("let e; try { (0, eval)('('.repeat(1e5) + '1' + ')'.repeat(1e5)) } catch (x) { e = x } if (!(e instanceof RangeError)) throw e", "ok"),
        ("let e; try { new Function('['.repeat(1e5) + ']'.repeat(1e5)) } catch (x) { e = x } if (!(e instanceof RangeError)) throw e", "ok"),
        ("if ((0, eval)('('.repeat(5000) + '1' + ')'.repeat(5000)) !== 1) throw 1", "ok"),
        ("if ((0, eval)('1' + '+1'.repeat(10000)) !== 10001) throw 1", "ok"),
        ("if ((0, eval)('(() => '.repeat(2000) + '7' + ')()'.repeat(2000)) !== 7) throw 1", "ok"),
        ("if ((0, eval)('1' + '+1'.repeat(10000)) !== 1) throw 1", "threw Exception"),
    ] {
        for way in Way::ALL {
            let e = Run { text, way, ..Run::default() }.go();
            assert_eq!(e.outcome.as_deref(), Some(want), "{text}, {way:?}: {e:?}");
        }
    }
}

/// Ten times the work is charged about ten times the steps, in every tier.
#[test]
fn work_is_charged_in_every_tier() {
    let works = [
        ("a loop", "", "(function () { let s = 0; for (let i = 0; i < N; i++) s += i; return s })()", [200_000, 2_000_000]),
        ("calls", "", "(function () { const g = x => x + 1; let s = 0; for (let i = 0; i < N; i++) s = g(s); return s })()", [200_000, 2_000_000]),
        ("callbacks of a builtin", "globalThis.g = x => { let s = 0; for (let i = 0; i < 10; i++) s += x; return s };", "new Array(N).fill(1).map(g).length", [20_000, 200_000]),
        ("straight code", "globalThis.h = new Function('x', 'x = x + 1 | 0;'.repeat(2000) + 'return x');", "(function () { for (let i = 0; i < N; i++) h(i) })()", [100, 1_000]),
        ("sort", "", "new Array(N).fill(0).map((_, i) => (i * 7919) % 10007).sort().length", [20_000, 200_000]),
        ("WebAssembly", CALLS, "f(N)", [14, 18]),
    ];
    let mut bad = Vec::new();
    for (what, setup, text, sizes) in works {
        let mut large = Vec::new();
        for way in Way::ALL {
            let [a, b] = sizes.map(|n: u32| {
                let e = Run { setup, text: &text.replace('N', &n.to_string()), way, ..Run::default() }.go();
                assert_eq!(e.outcome.as_deref(), Some("ok"), "{what}, {way:?}: {e:?}");
                e.steps
            });
            println!("{what:<26} {way:?} {a:>10} {b:>10} steps");
            if b < a.max(1) * 5 {
                bad.push(format!("{what}, {way:?}: ten times the work, {a} then {b} steps"));
            }
            large.push(b.max(1));
        }
        if large[0] > large[1] * 2 || large[1] > large[0] * 2 {
            bad.push(format!("{what}: {} steps interpreted, {} compiled", large[0], large[1]));
        }
    }
    assert!(bad.is_empty(), "{}:\n{}", bad.len(), bad.join("\n"));
}

/// Scripts that ask for nothing unusual are left alone by the same limits.
#[test]
fn ordinary_scripts_run_under_the_same_limits() {
    let scripts = [
        ("garbage", "let n = 0; for (let i = 0; i < 20000; i++) n += new Array(1000).fill(0).length; if (n !== 2e7) throw n"),
        ("a few megabytes", "const k = []; for (let i = 0; i < 1000; i++) k.push(new Array(1000).fill(i)); if (k[999][999] !== 999) throw 1"),
        ("nesting", "let a = []; for (let i = 0; i < 100; i++) a = [a]; if (JSON.stringify(JSON.parse(JSON.stringify(a))).length !== 202) throw 1"),
        ("recursion", "const f = n => n ? 1 + f(n - 1) : 0; if (f(2000) !== 2000) throw 1"),
        ("a sort", "const a = Array.from({ length: 1e5 }, (_, i) => (i * 7919) % 100003).sort((x, y) => x - y); if (a[0] > a[1]) throw 1"),
    ];
    let cases: Vec<_> = scripts.iter().flat_map(|&(what, text)| Way::ALL.map(|way| (what, Run { text, way, limit: Some(HEAP), ..Run::default() }))).collect();
    all(&cases, |e| (e.outcome.as_deref() != Some("ok")).then_some("it did not run to its end"));
}

/// A loop that puts the object of one iteration into the object of the next needs both on the heap; one that only reads the
/// fields of the last object doesn't. Machine code must give what the interpreter gives for either.
#[test]
fn objects_carried_around_a_loop_are_real() {
    let scripts = [
        ("a list", "(function () { let k = null; for (let i = 0; i < 5000; i++) k = { k }; let n = 0; for (let p = k; p; p = p.k) n++; if (n !== 5000) throw n })()"),
        ("a list at the top level", "let k = null; for (let i = 0; i < 1e6; i++) k = { k }; let n = 0; for (let p = k; p; p = p.k) n++; if (n !== 1e6) throw n"),
        ("a list with numbers", "(function () { let k = null; for (let i = 0; i < 5000; i++) k = { i, k }; let s = 0; for (let p = k; p; p = p.k) s += p.i; if (s !== 12497500) throw s })()"),
        (
            "two lists",
            "(function () { let a = null, b = null; for (let i = 0; i < 5000; i++) { const t = { i, k: a }; a = { i, k: b }; b = t } let n = 0; for (let p = a; p; p = p.k) n++; if (n !== 5000) throw n })()",
        ),
        (
            "an object in an object",
            "(function () { let k = { v: 0, k: null }; for (let i = 1; i < 5000; i++) k = { v: k.v + i, k: { v: i, k: null } }; if (k.v !== 12497500 || k.k.v !== 4999) throw k.v })()",
        ),
        ("a captured list", "(function () { let k = null; const get = () => k; for (let i = 0; i < 5000; i++) k = { k }; let n = 0; for (let p = get(); p; p = p.k) n++; if (n !== 5000) throw n })()"),
        ("only fields", "(function () { let p = { x: 0, y: 0 }; for (let i = 0; i < 5000; i++) p = { x: p.y + 1, y: p.x }; if (p.x + p.y !== 5000) throw p.x })()"),
    ];
    let cases: Vec<_> = scripts.iter().flat_map(|&(what, text)| Way::ALL.map(|way| (what, Run { text, way, ..Run::default() }))).collect();
    all(&cases, |e| (e.outcome.as_deref() != Some("ok")).then_some("it did not run to its end"));
}

/// What JavaScript is charged is the bytecode instructions it runs, whatever runs them: machine code that inlines, unrolls,
/// leaves out or gives up on some of them pays for all of them, once.
#[test]
fn both_tiers_charge_the_same() {
    let scripts = [
        ("a loop", "(function () { let s = 0; for (let i = 0; i < 50000; i++) s += i; return s })()"),
        ("nested loops", "(function () { let s = 0; for (let i = 0; i < 300; i++) for (let j = 0; j < 200; j++) s += i ^ j; return s })()"),
        ("arms of different length", "(function () { let s = 0; for (let i = 0; i < 50000; i++) { if (i % 3) s += i; else { s ^= i; s = s * 3 | 0; s -= 7 } } return s })()"),
        ("early ways out", "(function () { let s = 0; for (let i = 0; i < 20000; i++) { if (i % 5 === 0) continue; for (let j = 0; j < 9; j++) { if (j === i % 7) break; s++ } } return s })()"),
        ("an inlined function", "(function () { const g = x => x + 1; let s = 0; for (let i = 0; i < 50000; i++) s = g(s); return s })()"),
        (
            "an inlined function with two returns",
            "(function () { const g = x => { if (x & 1) return x * 3 + 1; return x >> 1 }; let s = 7; for (let i = 0; i < 50000; i++) s = g(s) + 1; return s })()",
        ),
        ("recursion", "(function f(n) { return n < 2 ? n : f(n - 1) + f(n - 2) })(20)"),
        ("objects", "(function () { let p = { x: 0, y: 0 }; for (let i = 0; i < 20000; i++) p = { x: p.y + 1, y: p.x }; return p.x })()"),
        ("types that change", "(function () { let s = 0; for (let i = 0; i < 20000; i++) s = i < 10000 ? s + i : s + 0.5; for (let i = 0; i < 20; i++) s = s + 'a'; return s })()"),
        ("exceptions", "(function () { let n = 0; const g = i => { if (i % 100 === 0) throw i; return i }; for (let i = 0; i < 20000; i++) { try { g(i) } catch { n++ } } return n })()"),
        ("a failing builtin", "(function () { let n = 0; for (let i = 0; i < 2000; i++) { try { null.x } catch { n++ } } return n })()"),
        ("callbacks", "new Array(5000).fill(1).map(x => { let s = 0; for (let i = 0; i < 10; i++) s += x; return s }).length"),
        ("constructors", "(function () { class A { constructor(x) { this.x = x } get y() { return this.x + 1 } } let s = 0; for (let i = 0; i < 20000; i++) s += new A(i).y; return s })()"),
        (
            "long calls of what is not compiled",
            "(function () { const g = n => { let s = 0; try { for (let i = 0; i < n; i++) s += i } catch {} return s }; let s = 0; for (let i = 0; i < 9000; i++) s += g(i % 3000 ? 2 : 40000); return s })()",
        ),
        ("generators", "(function () { function* g() { for (let i = 0; i < 5000; i++) yield i } let s = 0; for (const x of g()) s += x; return s })()"),
    ];
    let mut bad = Vec::new();
    for (what, text) in scripts {
        let [interpreted, compiled, shipped] = Way::ALL.map(|way| {
            let e = Run { text, way, ..Run::default() }.go();
            assert_eq!(e.outcome.as_deref(), Some("ok"), "{what}, {way:?}: {e:?}");
            e.steps
        });
        println!("{what:<38} {interpreted:>9} interpreted {compiled:>9} compiled {shipped:>9} shipped {}", if interpreted == compiled && interpreted == shipped { "same" } else { "DIFFERENT" });
        if interpreted != compiled || interpreted != shipped {
            bad.push(what);
        }
    }
    assert!(bad.is_empty(), "charged differently: {bad:?}");
}

/// The same for WebAssembly. A trap in machine code may charge up to the end of its straight run of instructions more.
#[test]
fn both_tiers_charge_webassembly_the_same() {
    // f(n): its body after the locals; memory 0 has a page and the import a.g is function 0
    let module = |body: &str| {
        let len = body.split(',').count();
        format!(
            "const {{ f }} = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 1,6,1,96,1,127,1,127, 2,7,1,1,97,1,103,0,0, 3,2,1,0, 5,3,1,0,1, 7,5,1,1,102,0,1, 10,{},1,{},1,1,127,{body}])), {{ a: {{ g: x => {{ let s = 0; for (let i = 0; i < 5; i++) s += x; return s }} }} }}).exports; globalThis.f = f;",
            len + 5,
            len + 3
        )
    };
    let sum = module("3,64,32,1,32,0,106,33,1,32,0,65,1,107,34,0,13,0,11,32,1,11");
    let memory = module("3,64,32,1,32,0,65,252,255,3,113,40,2,0,106,32,0,115,33,1,32,0,65,252,255,3,113,32,1,54,2,0,32,0,65,1,107,34,0,13,0,11,32,1,11");
    let arms = module("3,64,32,0,65,3,112,4,64,32,1,65,7,106,33,1,5,32,1,65,3,108,65,1,106,32,0,115,33,1,11,32,0,65,1,107,34,0,13,0,11,32,1,11");
    let table = module("3,64,2,64,2,64,2,64,32,0,65,3,113,14,2,0,1,2,11,32,1,65,1,106,33,1,11,32,1,65,5,106,33,1,11,32,0,65,1,107,34,0,13,0,11,32,1,11");
    let recursion = module("32,0,65,2,72,4,64,32,0,15,11,32,0,65,1,107,16,1,32,0,65,2,107,16,1,106,11");
    let callback = module("3,64,32,1,32,0,16,0,106,33,1,32,0,65,1,107,34,0,13,0,11,32,1,11");
    let divide = module("65,10,32,0,109,11");
    let cases = [
        ("a loop", &sum, "f(50000)", 0),
        ("many short calls", &sum, "for (let i = 1; i < 3000; i++) f(3)", 0),
        ("memory", &memory, "f(50000)", 0),
        ("arms of different length", &arms, "f(50000)", 0),
        ("a branch table", &table, "f(50000)", 0),
        ("recursion", &recursion, "f(20)", 0),
        ("callbacks to JavaScript", &callback, "f(5000)", 0),
        ("traps", &divide, "let n = 0; for (let i = 0; i < 3000; i++) { try { f(i % 2) } catch { n++ } } if (n !== 1500) throw n", 1500 * 4),
    ];
    let mut bad = Vec::new();
    for (what, setup, text, more) in cases {
        let [interpreted, compiled, shipped] = Way::ALL.map(|way| {
            let e = Run { setup, text, way, ..Run::default() }.go();
            assert_eq!(e.outcome.as_deref(), Some("ok"), "{what}, {way:?}: {e:?}");
            e.steps
        });
        let fine = [compiled, shipped].iter().all(|s| (interpreted..=interpreted + more).contains(s)) && interpreted > 5_000;
        println!("{what:<26} {interpreted:>9} interpreted {compiled:>9} compiled {shipped:>9} shipped {}", if fine { "fine" } else { "WRONG" });
        if !fine {
            bad.push(what);
        }
    }
    assert!(bad.is_empty(), "charged differently, or not at all: {bad:?}");
}

/// Work done inside a builtin is paid for by its size, the same in both tiers, and small work costs next to nothing.
#[test]
fn builtins_are_charged_by_their_work() {
    let array = "globalThis.x = Array.from({ length: 1 << 20 }, (_, i) => i);";
    let text = "globalThis.x = 'a'.repeat(1 << 24);";
    let big = "globalThis.x = (1n << 500000n) - 1n;";
    // what it costs at least and at most, in bytecode instructions
    let cases = [
        ("indexOf in an array", array, "x.indexOf(-1)", 200_000, 400_000),
        ("includes in an array", array, "x.includes(-1)", 200_000, 400_000),
        ("indexOf without elements", "", "Array.prototype.indexOf.call({ length: 200000 }, 1)", 200_000, 900_000),
        ("join", array, "x.join()", 200_000, 2_000_000),
        ("sort", array, "x.sort()", 2_000_000, 20_000_000),
        ("indexOf in text", text, "x.indexOf('b')", 1_000_000, 1_100_000),
        ("repeat", "", "'a'.repeat(1 << 24)", 1_000_000, 1_100_000),
        ("padStart", "", "'a'.padStart(1 << 24)", 1_000_000, 3_000_000),
        ("a typed array", "globalThis.x = new Float64Array(1 << 20);", "x.fill(1); x.indexOf(2)", 1_000_000, 1_100_000),
        ("JSON.parse", "globalThis.x = '[' + '1,'.repeat(1 << 20) + '1]';", "JSON.parse(x)", 500_000, 600_000),
        ("a BigInt product", big, "x * x", 100_000, 1_000_000),
        ("a BigInt quotient", big, "x / (x >> 250000n)", 100_000, 10_000_000),
        ("a BigInt power", "", "3n ** 300000n", 100_000, 2_000_000),
        ("a BigInt as text", big, "x.toString()", 1_000_000, 20_000_000),
        ("small work", "globalThis.x = [1, 2, 3];", "for (let i = 0; i < 1000; i++) { x.indexOf(3); 'abc'.indexOf('c'); 'ab'.repeat(3); 7n * 8n; }", 1_000, 60_000),
    ];
    let mut bad = Vec::new();
    for (what, setup, text, least, most) in cases {
        let steps = [Way::Interpreted, Way::Compiled].map(|way| {
            let e = Run { setup, text, way, ..Run::default() }.go();
            assert_eq!(e.outcome.as_deref(), Some("ok"), "{what}, {way:?}: {e:?}");
            e.steps
        });
        let fine = steps[0] == steps[1] && (least..=most).contains(&steps[0]);
        println!("{what:<26} {:>9} interpreted {:>9} compiled {}", steps[0], steps[1], if fine { "fine" } else { "WRONG" });
        if !fine {
            bad.push(what);
        }
    }
    assert!(bad.is_empty(), "charged wrongly: {bad:?}");
}

/// A BigInt has a largest size: what stays below it works, what would pass it throws before the work is done.
#[test]
fn bigints_have_a_largest_size() {
    let fits = [
        "if ((1n << 1048575n) >> 1048575n !== 1n) throw 1",
        "if (2n ** 1048575n !== 1n << 1048575n) throw 1",
        "if ((1n << 600000n) * (1n << 400000n) !== 1n << 1000000n) throw 1",
        "if (0n << (1n << 90n) !== 0n || 5n >> (1n << 90n) !== 0n || -5n >> (1n << 90n) !== -1n || 5n << -(1n << 90n) !== 0n) throw 1",
        "if (BigInt.asIntN(2 ** 53 - 1, -5n) !== -5n || BigInt.asUintN(2 ** 53 - 1, 5n) !== 5n || BigInt.asUintN(8, -1n) !== 255n) throw 1",
        "if (1n ** (1n << 90n) !== 1n || (-1n) ** ((1n << 90n) + 1n) !== -1n) throw 1",
        "if (BigInt('9'.repeat(300000)) + 1n !== 10n ** 300000n) throw 1",
    ];
    let refused = [
        "1n << 1048576n",
        "1n >> -1048576n",
        "2n ** 1048576n",
        "3n ** 30000000n",
        "(1n << 600000n) * (1n << 600000n)",
        "((1n << 1048575n) - 1n) + (1n << 1048575n) + 1n",
        "BigInt.asUintN(2 ** 53 - 1, -1n)",
        "1n << (1n << 90n)",
    ];
    for text in fits {
        let e = Run { text, ..Run::default() }.go();
        assert_eq!(e.outcome.as_deref(), Some("ok"), "{text}");
    }
    for text in refused {
        let text = &format!("let r = ''; try {{ {text}; r = 'let through' }} catch (e) {{ if (!(e instanceof RangeError)) r = String(e) }} if (r) throw r");
        let e = Run { text, ..Run::default() }.go();
        assert_eq!(e.outcome.as_deref(), Some("ok"), "{text}");
        assert!(e.late < LAG, "{text}: {:?}", e.late);
    }
}
