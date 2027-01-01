//! Compiling in the background: the script goes on interpreted until the machine code is ready, and sees no difference.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use j8builtins::Builtins;
use j8executor::{Compiled, Entry, Executor, Tier, Tiered, WasmJitFunction, WasmMachine, WebAssembly};
use j8framework::{CreateParams, Isolate, Source};
use j8jit::{Jit, Machine};
use j8platform::DefaultPlatform;

/// A JIT that counts the frames it is asked to go on with and those it does.
struct Counting {
    jit: Jit,
    asked: Arc<AtomicUsize>,
    ran: Arc<AtomicUsize>,
}

impl Counting {
    fn count(&self, ran: bool) {
        self.asked.fetch_add(1, Ordering::Relaxed);
        self.ran.fetch_add(usize::from(ran), Ordering::Relaxed);
    }
}

impl Tier for Counting {
    fn threshold(&self) -> u32 {
        self.jit.threshold()
    }

    fn enter(&self, e: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered {
        let r = self.jit.enter(e);
        self.count(matches!(r, Tiered::Resumed));
        r
    }

    fn osr(&self, e: &mut Entry<'_, '_, '_, '_, '_>, at: usize) -> Tiered {
        let r = self.jit.osr(e, at);
        self.count(matches!(r, Tiered::Resumed));
        r
    }

    fn wasm(&self, f: &WasmJitFunction<'_>) -> Compiled<WasmMachine> {
        let r = self.jit.wasm(f);
        self.count(matches!(r, Compiled::Ready(_)));
        r
    }
}

/// What `text` gives, how often the JIT was asked and how often its code ran.
fn run(jit: Jit, text: &str) -> (String, usize, usize) {
    run_until(jit, text, |_| true)
}

/// As `run`, with `text` evaluated again and again until `done`, which gets how often compiled code ran.
fn run_until(jit: Jit, text: &str, done: impl Fn(usize) -> bool) -> (String, usize, usize) {
    let platform = DefaultPlatform::default();
    let (asked, ran) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let executor = Executor::default().with_tier(Counting { jit, asked: Arc::clone(&asked), ran: Arc::clone(&ran) });
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let context = isolate.create_context(&WebAssembly::from(Builtins));
    let r = loop {
        let r = executor.eval(&mut isolate, &context, &Source { text, file: "background.js" }).expect("the script runs");
        if done(ran.load(Ordering::Relaxed)) {
            break r;
        }
    };
    let got = isolate.enter(&context, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).expect("a primitive"))
    });
    (got, asked.load(Ordering::Relaxed), ran.load(Ordering::Relaxed))
}

/// Evaluated until the code is ready, however slow the machine is.
const LONG: &str = "globalThis.wrong ??= 0; globalThis.f ??= function (n) { let s = 0; for (let i = 0; i < n; i++) s += i & 7; return s; }; \
    for (let i = 0; i < 100; i++) if (f(800) !== 2800) wrong++; wrong";

#[test]
fn a_function_goes_on_interpreted_until_its_code_is_ready() {
    let (got, asked, ran) = run_until(Jit::from(64).in_background(), LONG, |ran| ran > 0);
    assert_eq!(got, "0");
    assert!(asked > ran, "{asked} times asked, and the script never went on without the code");
}

#[test]
fn a_script_that_waits_has_its_code_at_once() {
    let (got, asked, ran) = run(Jit::from(0), "function f(n) { let s = 0; for (let i = 0; i < n; i++) s += i & 7; return s; } f(800)");
    assert_eq!(got, "2800");
    assert_eq!(asked, ran, "asked {asked} times, ran {ran}");
}

#[test]
fn a_short_script_is_not_compiled() {
    let (got, asked, _) = run(Jit::default(), "let s = 0; for (let i = 0; i < 1000; i++) s += i; s");
    assert_eq!((got.as_str(), asked), ("499500", 0));
}

/// Many functions at once, over a heap that is collected while they are compiled: their graphs name shapes and functions.
#[test]
fn many_functions_are_compiled_while_the_heap_is_collected() {
    let text = "let wrong = 0; const end = Date.now() + 1500; for (let k = 0; Date.now() < end; k++) { \
        const f = new Function('o', 'n', 'let s = 0; for (let i = 0; i < n; i++) { const p = { x' + k + ': i, y: o }; s += p.x' + k + ' + p.y.v; } return s;'); \
        for (let r = 0; r < 40; r++) if (f({ v: k }, 50) !== 1225 + 50 * k) wrong++; } wrong";
    for _ in 0..2 {
        assert_eq!(run(Jit::from(8).in_background(), text).0, "0");
    }
}

/// Dropping an isolate does not wait for what is still being compiled for it: this function takes the compiler longer than
/// all of the test may.
#[test]
fn leaving_does_not_wait_for_the_compiler() {
    let body = "x = (x + 1) | 0; ".repeat(20000);
    let text = format!("const f = new Function('x', '{body} return x;'); for (let i = 0; i < 6; i++) f(i); f(1)");
    let start = Instant::now();
    let (got, ..) = run(Jit::from(4).in_background(), &text);
    assert_eq!(got, "20001");
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
}

/// `f(n)` adds up `i & 7` for `i` from `n` down to 1.
const SUM: &str = "const { f } = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 1,6,1,96,1,127,1,127, 3,2,1,0, \
    7,5,1,1,102,0,0, 10,30,1,28,1,1,127, 3,64, 32,1,32,0,65,7,113,106,33,1, 32,0,65,1,107,34,0,13,0, 11,32,1,11]))).exports;";

/// The script does no more than call: whatever the tier compiled is WebAssembly's.
fn calls(n: usize) -> String {
    format!("{SUM} let s = 0; {} s", "s += f(800);".repeat(n))
}

#[test]
fn webassembly_is_compiled_by_the_executors_tier() {
    let (got, asked, ran) = run(Jit::from(64), &calls(4));
    assert_eq!(got, "11200");
    assert_eq!((asked, ran), (1, 1), "asked once, and the code stays");
}

#[test]
fn webassembly_below_the_threshold_is_not_compiled() {
    let (got, asked, _) = run(Jit::from(8000), &calls(4));
    assert_eq!((got.as_str(), asked), ("11200", 0));
}

#[test]
fn webassembly_goes_on_interpreted_until_its_code_is_ready() {
    let text = format!(
        "if (!globalThis.sum) {{ {SUM} globalThis.sum = f; globalThis.wrong = 0; }} (function go(n) {{ for (const _ of [1, 2, 3]) if (sum(800) !== 2800) wrong++; if (n) go(n - 1); }})(100); wrong"
    );
    let (got, asked, ran) = run_until(Jit::from(64).in_background(), &text, |ran| ran > 0);
    assert_eq!(got, "0");
    assert!(asked > ran, "{asked} times asked, and the script never went on without the code");
}

#[test]
fn engines_that_share_a_machine() {
    for background in [false, true] {
        let machine = Machine::default();
        let jit = |machine: &Machine| if background { Jit::from(64).in_background() } else { Jit::from(64) }.with_machine(machine);
        let right = |jit: Jit| {
            let (got, _, ran) = run_until(jit, LONG, |ran| ran > 0);
            assert!(got == "0" && ran > 0, "{got}, its code ran {ran} times, in the background: {background}");
        };
        // They are there together, and the first is gone when the second compiles
        let (first, second) = (jit(&machine), jit(&machine));
        right(first);
        right(second);
        // On several threads, which are the first to compile at the same time
        let machine = Machine::default();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| (0..3).for_each(|_| right(jit(&machine))));
            }
        });
    }
}
