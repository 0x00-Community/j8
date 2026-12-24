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

const HEAP: usize = 32 << 20;
const RUN: Duration = Duration::from_secs(20);
const WATCH: Duration = Duration::from_millis(2);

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
}

#[derive(Debug)]
struct Ended {
    /// What the child reported: `ok`, `terminated` or `threw …`; `None` when it crashed or was killed.
    outcome: Option<String>,
    peak: usize,
    status: String,
}

impl Run<'_> {
    fn go(&self) -> Ended {
        let mut c = Command::new(std::env::current_exe().expect("this program"));
        c.args(["--exact", "child", "--ignored", "--nocapture"]).env(SETUP, self.setup).env(TEXT, self.text).env(WAY, format!("{:?}", self.way));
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
        Ended { outcome: text.lines().find_map(|l| l.split_once("@@").map(|(_, r)| r.into())), peak, status }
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
        js.eval(&Source { text: &var(SETUP), file: "setup.js" }, ScriptKind::Classic).expect("the setup runs");
        js.set_heap_limit(var(LIMIT).parse().ok().and_then(NonZeroUsize::new), None);
        let r = js.eval(&Source { text: &var(TEXT), file: "extreme.js" }, ScriptKind::Classic).and_then(|_| js.run());
        let what = match r {
            Ok(()) => "ok".into(),
            Err(Error::Terminated) => "terminated".into(),
            Err(e) => format!("threw {e:?}").replace('\n', " "),
        };
        println!("@@{what}");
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
            "{:<34} {:<11} peak {:>5} MiB  {:<24} {}",
            what,
            format!("{:?}", run.way),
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
        ("bound functions", "let f = () => 1; for (let i = 0; i < 1e6; i++) { f = f.bind(null); delete f.name } f()"),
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
        ("labels", "(0, eval)('a:'.repeat(1e6) + '1')"),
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
