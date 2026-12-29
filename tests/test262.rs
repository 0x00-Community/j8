use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{Error, Isolate, ModuleLoad, Platform, Scope, ScriptKind, Source, Task, TypedModuleLookup, Value};
use j8lockfree::Chain;
use serde::Deserialize;

#[path = "test262_agent.rs"]
mod agent;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/test262");

const BASELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/test262.passing");

const CASE_ENV: &str = "J8_TEST262_CASE";
const UPDATE_ENV: &str = "J8_TEST262_UPDATE";
const VERBOSE_ENV: &str = "J8_TEST262_VERBOSE";

const CROSSHEAP_ENV: &str = "J8_TEST262_CROSSHEAP";
/// `J8_TEST262_JIT=n`: run every case through the JIT with threshold `n`.
const JIT_ENV: &str = "J8_TEST262_JIT";

/// The executor a case runs on: the interpreter, or the JIT when `JIT_ENV` names a threshold; it compiles in the
/// background with `bg` before the threshold.
fn executor<'p>() -> Executor<'p> {
    let set = std::env::var(JIT_ENV).unwrap_or_default();
    let threshold = set.strip_prefix("bg");
    match (threshold.unwrap_or(&set).parse::<u32>(), threshold.is_some()) {
        (Ok(n), false) => Executor::default().with_tier(j8jit::Jit::from(n)),
        (Ok(n), true) => Executor::default().with_tier(j8jit::Jit::from(n).in_background()),
        (Err(_), _) => Executor::default(),
    }
}

const COLLECT_THRESHOLD_ENV: &str = "J8_TEST262_COLLECT_THRESHOLD";

const TIMEOUT: Duration = Duration::from_secs(10);

const POLL: Duration = Duration::from_millis(2);

const ASYNC_DONE: &str = "Test262:AsyncTestComplete";
const UNHANDLED: &str = "unhandled rejection: ";
const ASYNC_FAILURE: &str = "Test262:AsyncTestFailure:";

const GROUP_DEPTH: usize = 2;

#[derive(Deserialize, Default)]
struct Meta {
    #[serde(default)]
    includes: Vec<String>,
    #[serde(default)]
    flags: Vec<Flag>,
    negative: Option<Negative>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
enum Flag {
    #[serde(rename = "onlyStrict")]
    OnlyStrict,
    #[serde(rename = "noStrict")]
    NoStrict,
    #[serde(rename = "module")]
    Module,
    #[serde(rename = "raw")]
    Raw,
    #[serde(rename = "async")]
    Async,
    CanBlockIsFalse,
    CanBlockIsTrue,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Negative {
    phase: Phase,
    #[serde(rename = "type")]
    kind: ErrorType,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Parse,
    Resolution,
    Runtime,
}

impl Phase {
    const fn name(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Resolution => "resolution",
            Self::Runtime => "runtime",
        }
    }
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
enum ErrorType {
    SyntaxError,
    TypeError,
    ReferenceError,
    RangeError,
    EvalError,
    URIError,
    Test262Error,
    #[serde(other)]
    Other,
}

impl ErrorType {
    const fn name(self) -> &'static str {
        match self {
            Self::SyntaxError => "SyntaxError",
            Self::TypeError => "TypeError",
            Self::ReferenceError => "ReferenceError",
            Self::RangeError => "RangeError",
            Self::EvalError => "EvalError",
            Self::URIError => "URIError",
            Self::Test262Error => "Test262Error",
            Self::Other => "?",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
enum Outcome {
    Pass = 0,
    Fail = 1,
    Unsupported = 2,
    Skip = 3,
    Timeout = 4,
    Crash = 5,
}

impl Outcome {
    const ALL: [Self; 6] = [Self::Pass, Self::Fail, Self::Unsupported, Self::Skip, Self::Timeout, Self::Crash];

    const fn name(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Unsupported => "unsupported",
            Self::Skip => "skip",
            Self::Timeout => "timeout",
            Self::Crash => "crash",
        }
    }
}

impl From<Outcome> for ExitCode {
    fn from(o: Outcome) -> Self {
        ExitCode::from(o as u8)
    }
}

impl TryFrom<i32> for Outcome {
    type Error = ();

    fn try_from(code: i32) -> Result<Self, ()> {
        Self::ALL.into_iter().find(|o| i32::from(*o as u8) == code).ok_or(())
    }
}

struct Capture {
    start: Instant,
    lines: Chain<String>,
}

impl Capture {
    /// What was printed, in order.
    fn lines(&self) -> Vec<&str> {
        let mut lines: Vec<&str> = self.lines.iter().map(String::as_str).collect();
        lines.reverse();
        lines
    }

    fn failure(&self) -> Option<String> {
        self.lines().into_iter().find(|line| line.starts_with(ASYNC_FAILURE) || line.starts_with(UNHANDLED)).map(str::to_owned)
    }
}

impl j8framework::Pool for Capture {
    fn threads(&self) -> usize {
        1
    }

    fn run(&self, tasks: Vec<Task<'_>>) {
        for t in tasks {
            t();
        }
    }
}

impl Platform for Capture {
    fn wall_clock(&self) -> Duration {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
    }

    fn load_module(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), Error> {
        let base = Suite::test_dir().join(referrer);
        let read = base.parent().map(|dir| dir.join(specifier)).ok_or(()).and_then(|p| std::fs::canonicalize(p).map_err(drop));
        let read = read.and_then(|path| Ok((path.display().to_string(), std::fs::read_to_string(&path).map_err(drop)?)));
        read.map_err(|()| scope.module_not_found(referrer, specifier))
    }

    fn load_typed_module(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str, module_type: &str, _: &TypedModuleLookup<'_>) -> Result<ModuleLoad, Error> {
        let (path, text) = self.load_module(scope, referrer, specifier)?;
        match module_type {
            "json" => Ok(ModuleLoad::Json { path, text }),
            "text" => Ok(ModuleLoad::Text { path, text }),
            _ => Err(scope.module_type_unknown(specifier, module_type)),
        }
    }

    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn print(&self, line: &str) {
        self.lines.push(line.into());
    }

    fn unhandled_rejection<'scope>(&self, scope: &mut Scope<'scope, '_>, _: j8framework::JsObject<'scope>, reason: Value<'scope>) {
        self.print(&format!("{UNHANDLED}{}", scope.describe(reason)));
    }
}

struct Case {
    path: PathBuf,
    text: String,
    meta: Meta,
}

impl Case {
    fn load(path: PathBuf) -> Result<Self, String> {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let meta = match (text.find("/*---"), text.find("---*/")) {
            (Some(a), Some(b)) if a < b => serde_yaml::from_str(&text[a + 5..b]).map_err(|e| format!("metadata: {e}"))?,
            _ => Meta::default(),
        };
        Ok(Self { path, text, meta })
    }

    fn has(&self, flag: Flag) -> bool {
        self.meta.flags.contains(&flag)
    }

    fn harness(&self) -> Result<String, String> {
        let mut src = String::from(HOST_262);
        let mut harness = vec!["assert.js", "sta.js"];
        if self.has(Flag::Async) {
            src.push_str("function print(m) { console.log(m); }\n");
            harness.push("doneprintHandle.js");
        }
        for h in harness.into_iter().chain(self.meta.includes.iter().map(String::as_str)) {
            let p = Path::new(ROOT).join("harness").join(h);
            src.push_str(&std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?);
            src.push('\n');
        }
        Ok(src)
    }

    fn run(&self) -> (Outcome, String) {
        if self.has(Flag::Module) || self.has(Flag::Raw) || self.has(Flag::NoStrict) {
            return self.run_mode(false);
        }
        if !self.has(Flag::OnlyStrict) {
            let (outcome, why) = self.run_mode(false);
            if outcome != Outcome::Pass {
                return (outcome, format!("sloppy: {why}"));
            }
        }
        let (outcome, why) = self.run_mode(true);
        (outcome, if outcome == Outcome::Pass { why } else { format!("strict: {why}") })
    }

    fn run_mode(&self, strict: bool) -> (Outcome, String) {
        let platform = Capture { start: Instant::now(), lines: Chain::default() };
        let uses_agents = self.text.contains("$262.agent.") || self.meta.includes.iter().any(|file| file == "atomicsHelper.js");
        let allow_atomics_wait = !self.has(Flag::CanBlockIsFalse) && (self.has(Flag::CanBlockIsTrue) || uses_agents);
        if self.has(Flag::Async) && self.path.components().any(|part| part.as_os_str() == "Atomics") {
            return self.run_async_atomics(&platform, strict, allow_atomics_wait);
        }
        let mut isolate = Isolate::new(&platform, agent::params(allow_atomics_wait));
        let crossheap = std::env::var_os(CROSSHEAP_ENV).is_some();
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        let space = crossheap.then(|| paragc::CrossHeapSpace::reserve_fixed().expect("the fixed-address region is free"));
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        if let Some(space) = &space {
            isolate.attach_cross_heap(unsafe { space.create_anonymous_unchecked(core::num::NonZeroUsize::MIN) }.expect("a cross-heap")).expect("attached");
        }
        #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
        assert!(!crossheap, "{CROSSHEAP_ENV} needs the crossheap feature on Linux");
        let executor = executor();
        let file = self.path.strip_prefix(Suite::test_dir()).unwrap_or(&self.path).display().to_string();
        let expected = self.meta.negative.as_ref();
        let cx = isolate.create_context(&Builtins);
        if uses_agents && let Err(e) = isolate.enter(&cx, &executor, |a| agent::install_main(a, false)) {
            return (Outcome::Fail, format!("install main agent: {e:?}"));
        }
        if let Err(e) = isolate.enter(&cx, &executor, install_natives) {
            return (Outcome::Fail, format!("install $262.gc: {e:?}"));
        }
        if !self.has(Flag::Raw) {
            let harness = match self.harness() {
                Ok(source) => source,
                Err(error) => return (Outcome::Fail, error),
            };
            if let Err(error) = executor.eval(&mut isolate, &cx, &Source { text: &harness, file: "[harness]" }) {
                return (Outcome::Fail, format!("could not initialize harness: {error}"));
            }
            if crossheap {
                isolate.collect();
            }
        }
        let r = if self.has(Flag::Module) {
            let module = std::fs::canonicalize(&self.path).map_or(file, |p| p.display().to_string());
            executor.eval_module(&mut isolate, &cx, &Source { text: &self.text, file: &module })
        } else {
            let text = if strict { std::borrow::Cow::Owned(format!("\"use strict\";\n{}", self.text)) } else { std::borrow::Cow::Borrowed(self.text.as_str()) };
            executor.eval(&mut isolate, &cx, &Source { text: &text, file: &file })
        };
        let (outcome, why) = isolate.enter(&cx, &executor, |agent| match (r, expected) {
            (Err(Error::Unsupported(m)), _) => (Outcome::Unsupported, m),
            (Err(Error::Syntax(_)), Some(n)) if n.phase != Phase::Runtime && n.kind == ErrorType::SyntaxError => (Outcome::Pass, String::new()),
            (Err(Error::Syntax(m)), _) => (Outcome::Fail, format!("syntax error: {m}")),
            (Err(Error::Range(m)), _) => (Outcome::Fail, format!("range error: {m}")),
            (Err(Error::Terminated), _) => (Outcome::Fail, String::from("execution terminated")),
            (Err(Error::Parked(_)), _) => (Outcome::Fail, String::from("a parked exception reached the script")),
            (Err(Error::Exception), n) => {
                let v = agent.take_exception();
                let name = agent.get_named(v, "constructor").and_then(|c| agent.get_named(c, "name")).and_then(|n| agent.to_string(n));
                let name = name.map_or_else(|_| String::new(), |s| String::from(&**s));
                match n {
                    Some(n) if n.phase == Phase::Runtime && name == n.kind.name() => (Outcome::Pass, String::new()),
                    _ => {
                        let text = agent.to_string(v).map_or_else(|_| String::from("?"), |s| String::from(&**s));
                        (Outcome::Fail, format!("threw {text}"))
                    }
                }
            }
            (Ok(_), Some(n)) => (Outcome::Fail, format!("expected {} ({} phase)", n.kind.name(), n.phase.name())),
            (Ok(_), None) => (Outcome::Pass, String::new()),
        });
        if crossheap {
            isolate.collect();
        }
        if uses_agents && let Err(why) = agent::finish_main(outcome == Outcome::Pass) {
            return (Outcome::Fail, why);
        }
        if outcome == Outcome::Pass && self.has(Flag::Async) {
            let lines = platform.lines();
            if !lines.contains(&ASYNC_DONE) || lines.iter().any(|line| line.starts_with(ASYNC_FAILURE)) {
                return (Outcome::Fail, format!("async: {}", lines.join(" | ")));
            }
        }
        (outcome, why)
    }

    fn run_async_atomics(&self, platform: &Capture, strict: bool, allow_atomics_wait: bool) -> (Outcome, String) {
        let result = EventLoopSet::scope(platform, std::num::NonZeroUsize::MIN, |set| {
            let executor = executor();
            let loop_ = set.spawn_with_params(executor, &Builtins, agent::params(allow_atomics_wait));
            loop_.enter(|a| agent::install_main(a, true)).map_err(|e| format!("install async main agent: {e:?}"))?;
            loop_.enter(install_natives).map_err(|e| format!("install the natives of $262: {e:?}"))?;
            let execute = || {
                agent::eval(&loop_, &Source { text: agent::TIMERS, file: "[agent timers]" }, ScriptKind::Classic)?;
                let file = self.path.display().to_string();
                if !self.has(Flag::Raw) {
                    let harness = self.harness()?;
                    agent::eval(&loop_, &Source { text: &harness, file: "[harness]" }, ScriptKind::Classic)?;
                }
                if self.has(Flag::Module) {
                    agent::eval(&loop_, &Source { text: &self.text, file: &file }, ScriptKind::Module)?;
                } else {
                    let text = if strict { std::borrow::Cow::Owned(format!("\"use strict\";\n{}", self.text)) } else { std::borrow::Cow::Borrowed(self.text.as_str()) };
                    agent::eval(&loop_, &Source { text: &text, file: &file }, ScriptKind::Classic)?;
                }
                agent::run(&loop_)?;
                if let Some(failure) = platform.failure() {
                    return Err(failure);
                }
                let lines = platform.lines();
                if lines.iter().filter(|&&line| line == ASYNC_DONE).count() != 1 {
                    return Err(format!("expected exactly one successful $DONE: {}", lines.join(" | ")));
                }
                Ok(())
            };
            let status = execute();
            let passed = status.is_ok();
            let cleaned = loop_.enter(move |_| agent::finish_main(passed));
            status.and(cleaned)
        });
        result.map_or_else(|why| (Outcome::Fail, why), |()| (Outcome::Pass, String::new()))
    }
}

const HOST_262: &str = "var $262 = (function (transfer, detached, apply, realm) { return { global: globalThis, gc: (function (collect) { return collect ? function () { collect(); } : function () {}; })(globalThis.__j8Test262Gc), evalScript: function (s) { return (0, eval)(s); }, \
createRealm: function () { return realm(); }, \
detachArrayBuffer: function (b) { if (!apply(detached, b, [])) apply(transfer, b, [0]); return null; }, agent: globalThis.__j8Test262Agent || {} }; })(ArrayBuffer.prototype.transfer, Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'detached').get, Reflect.apply, globalThis.__j8Test262Realm);\n\
delete globalThis.__j8Test262Agent;\ndelete globalThis.__j8Test262Gc;\ndelete globalThis.__j8Test262Realm;\nif (typeof print === 'undefined') Object.defineProperty(globalThis, 'print', { value: function print() {}, writable: true, configurable: true });\n";

/// What `HOST_262` takes from the global object.
fn install_natives(a: &mut Scope<'_, '_>) -> Result<(), Error> {
    agent::install_gc(a)?;
    let maker = a.context.native(a.mc, create_realm);
    a.set_named(a.context.global.into(), "__j8Test262Realm", maker.into())
}

/// The `$262` of a new realm of the same agent.
fn create_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let cx = a.create_realm(&Builtins);
    a.enter_realm(cx, |a| {
        install_natives(a)?;
        a.eval_code(HOST_262, j8framework::CodeKind::Script)?;
        a.get_named(a.context.global.into(), "$262")
    })
}

struct Ran {
    rel: String,
    outcome: Outcome,
    why: String,
}

struct Suite {
    cases: Vec<String>,
    exe: PathBuf,
}

impl Suite {
    fn test_dir() -> PathBuf {
        Path::new(ROOT).join("test")
    }

    fn baseline() -> Result<BTreeSet<String>, String> {
        let text = std::fs::read_to_string(BASELINE).map_err(|e| format!("{BASELINE}: {e}"))?;
        Ok(text.lines().filter(|l| !l.is_empty()).map(String::from).collect())
    }

    fn walk(dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
        let read = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in read {
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let p = entry.path();
            let kind = entry.file_type().map_err(|e| format!("{}: {e}", p.display()))?;
            if kind.is_dir() {
                Self::walk(&p, out)?;
            } else if kind.is_file() && p.extension().is_some_and(|x| x == "js") && !p.to_string_lossy().contains("_FIXTURE") {
                let rel = p.strip_prefix(Self::test_dir()).unwrap_or(&p);
                out.push(rel.to_string_lossy().into_owned());
            }
        }
        Ok(())
    }

    fn new(filters: &[String]) -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut cases = Vec::new();
        if filters.is_empty() {
            cases.extend(Self::baseline()?);
        }
        for f in filters {
            let p = Self::test_dir().join(f);
            if p.is_file() {
                cases.push(f.clone());
            } else if p.is_dir() {
                let before = cases.len();
                Self::walk(&p, &mut cases)?;
                if cases.len() == before {
                    return Err(format!("{}: no test cases found", p.display()));
                }
            } else {
                return Err(format!("{}: no such test file or directory", p.display()));
            }
        }
        cases.sort();
        cases.dedup();
        Ok(Self { cases, exe })
    }

    fn run_one(&self, rel: &str) -> Ran {
        let spawned = Command::new(&self.exe).env(CASE_ENV, Self::test_dir().join(rel)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => return Ran { rel: rel.into(), outcome: Outcome::Crash, why: e.to_string() },
        };
        let mut stderr = child.stderr.take().expect("piped stderr");
        let diagnostics = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if start.elapsed() < TIMEOUT => std::thread::sleep(POLL),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let why = diagnostics.join().expect("reading stderr does not panic");
        let outcome = match status.map(|s| s.code()) {
            None => Outcome::Timeout,
            Some(code) => code.and_then(|c| Outcome::try_from(c).ok()).unwrap_or(Outcome::Crash),
        };
        Ran { rel: rel.into(), outcome, why: why.trim().into() }
    }

    fn run(&self) -> Vec<Ran> {
        let jobs = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let next = AtomicUsize::new(0);
        let run = || std::iter::from_fn(|| self.cases.get(next.fetch_add(1, Ordering::Relaxed))).map(|rel| self.run_one(rel)).collect::<Vec<_>>();
        let mut done: Vec<Ran> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..jobs).map(|_| s.spawn(run)).collect();
            workers.into_iter().flat_map(|w| w.join().expect("a worker's results")).collect()
        });
        done.sort_by(|a, b| a.rel.cmp(&b.rel));
        done
    }
}

struct Report<'r> {
    ran: &'r [Ran],
}

impl Report<'_> {
    fn counts<'a>(rs: impl Iterator<Item = &'a Ran>) -> [usize; Outcome::ALL.len()] {
        let mut c = [0; Outcome::ALL.len()];
        rs.for_each(|r| c[r.outcome as usize] += 1);
        c
    }

    fn row(label: &str, c: &[usize; Outcome::ALL.len()]) {
        let total: usize = c.iter().sum();
        let cols: Vec<String> = c.iter().map(|n| format!("{n:>12}")).collect();
        #[expect(clippy::cast_precision_loss, reason = "percentage")]
        let pct = if total == 0 { 0.0 } else { c[Outcome::Pass as usize] as f64 * 100.0 / total as f64 };
        println!("{label:<48}{}{total:>8}{pct:>7.1}%", cols.concat());
    }

    fn print(&self) {
        let heads: Vec<String> = Outcome::ALL.iter().map(|o| format!("{:>12}", o.name())).collect();
        println!("{:<48}{}{:>8}{:>8}", "test262", heads.concat(), "total", "pass%");
        let mut groups: Vec<&str> = self.ran.iter().map(|r| Self::group(&r.rel)).collect();
        groups.dedup();
        for g in groups {
            Self::row(g, &Self::counts(self.ran.iter().filter(|r| Self::group(&r.rel) == g)));
        }
        Self::row("total", &Self::counts(self.ran.iter()));
        if std::env::var_os(VERBOSE_ENV).is_some() {
            for r in self.ran.iter().filter(|r| r.outcome != Outcome::Pass) {
                println!("{:<11} {}  {}", r.outcome.name(), r.rel, r.why.lines().next().unwrap_or(""));
            }
        }
    }

    fn group(rel: &str) -> &str {
        rel.match_indices('/').nth(GROUP_DEPTH - 1).map_or(rel, |(i, _)| &rel[..i])
    }

    fn against_baseline(&self, update: bool) -> Result<Vec<&str>, String> {
        let base = Suite::baseline()?;
        let passing: BTreeSet<&str> = self.ran.iter().filter(|r| r.outcome == Outcome::Pass).map(|r| r.rel.as_str()).collect();
        let lost: Vec<&str> = self.ran.iter().map(|r| r.rel.as_str()).filter(|r| base.contains(*r) && !passing.contains(r)).collect();
        let gained = passing.iter().filter(|r| !base.contains(**r)).count();
        if update {
            let ran: BTreeSet<&str> = self.ran.iter().map(|r| r.rel.as_str()).collect();
            let merged: BTreeSet<&str> = base.iter().map(String::as_str).filter(|r| !ran.contains(r)).chain(passing.iter().copied()).collect();
            let text: String = merged.iter().flat_map(|r| [*r, "\n"]).collect();
            std::fs::write(BASELINE, text).map_err(|e| format!("{BASELINE}: {e}"))?;
            println!("baseline: {} passing (+{gained}, -{})", merged.len(), lost.len());
        } else if gained > 0 {
            println!("{gained} newly passing; rerun with {UPDATE_ENV}=1 to record them");
        }
        let mut all = Vec::new();
        Suite::walk(&Suite::test_dir(), &mut all)?;
        let open = all.iter().filter(|r| !base.contains(*r)).count();
        println!("test262 has {} cases: {} in the baseline, which run by default, and {open} not in it", all.len(), base.len());
        Ok(lost)
    }
}

fn main() -> ExitCode {
    if let Some(path) = std::env::var_os(CASE_ENV) {
        let (outcome, why) = match Case::load(PathBuf::from(path)) {
            Ok(case) => case.run(),
            Err(e) => (Outcome::Fail, e),
        };
        if !why.is_empty() {
            eprintln!("{why}");
        }
        return outcome.into();
    }
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    let suite = match Suite::new(&filters) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("test262: {e}");
            return ExitCode::FAILURE;
        }
    };
    if suite.cases.is_empty() {
        eprintln!("test262: no tests selected (check the baseline or pass a test directory)");
        return ExitCode::FAILURE;
    }
    let ran = suite.run();
    let report = Report { ran: &ran };
    report.print();
    match report.against_baseline(std::env::var_os(UPDATE_ENV).is_some()) {
        Ok(lost) if lost.is_empty() => ExitCode::SUCCESS,
        Ok(lost) => {
            println!("{} regressions against {BASELINE}:", lost.len());
            for r in &lost {
                println!("  {r}");
            }
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("test262: {e}");
            ExitCode::FAILURE
        }
    }
}
