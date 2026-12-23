use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use j8builtins::Builtins;
use j8executor::{Executor, WebAssembly};
use j8framework::{CreateParams, Error, Isolate, Platform, Source, Task};
use j8lockfree::Chain;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/wasm-jsapi");

const HARNESS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/wasmjsapi.harness.js");

const BASELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/wasmjsapi.passing");

const UPDATE_ENV: &str = "J8_WASMJSAPI_UPDATE";
const VERBOSE_ENV: &str = "J8_WASMJSAPI_VERBOSE";
const CASE_ENV: &str = "J8_WASMJSAPI_CASE";
/// The threshold of the JIT to run on.
const JIT_ENV: &str = "J8_WASMJSAPI_JIT";

const TIMEOUT: Duration = Duration::from_secs(300);
/// It builds modules of up to ten million entries in JavaScript, which takes the interpreter about 400 s on a slow machine: it is slow, not stuck.
const LONG: (&str, Duration) = ("limits.any.js", Duration::from_mins(20));
const POLL: Duration = Duration::from_millis(5);

const META: &str = "// META: script=";
const SITE: &str = "/wasm/jsapi/";
const PASS: &str = "PASS\t";
const FAIL: &str = "FAIL\t";
const DONE: &str = "DONE";
/// The case that stands for how a file's process ended.
const ENDED: &str = "[ended]";

struct Capture {
    rel: String,
    start: Instant,
    lines: Chain<String>,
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

    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn print(&self, line: &str) {
        if let Some(c) = Case::console(&self.rel, line) {
            println!("{}", c.line());
        }
        self.lines.push(line.into());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Pass,
    Fail,
}

struct Case {
    id: String,
    outcome: Outcome,
    why: String,
}

impl Case {
    fn line(&self) -> String {
        format!("{}{}\t{}", if self.outcome == Outcome::Pass { PASS } else { FAIL }, self.id, self.why)
    }

    fn console(rel: &str, l: &str) -> Option<Self> {
        let (outcome, rest) = if let Some(r) = l.strip_prefix(PASS) { (Outcome::Pass, r) } else { (Outcome::Fail, l.strip_prefix(FAIL)?) };
        let (name, why) = rest.split_once('\t').unwrap_or((rest, ""));
        Some(Self { id: format!("{rel}\t{}", name.replace('\t', " ")), outcome, why: why.into() })
    }

    fn parse(l: &str) -> Option<Self> {
        let (outcome, rest) = if let Some(r) = l.strip_prefix(PASS) { (Outcome::Pass, r) } else { (Outcome::Fail, l.strip_prefix(FAIL)?) };
        let mut parts = rest.splitn(3, '\t');
        let (file, name, why) = (parts.next()?, parts.next()?, parts.next().unwrap_or(""));
        Some(Self { id: format!("{file}\t{name}"), outcome, why: why.into() })
    }
}

struct File {
    path: PathBuf,
    rel: String,
}

impl File {
    fn all(filters: &[String]) -> Vec<Self> {
        let mut out = Vec::new();
        Self::walk(Path::new(ROOT), &mut out);
        out.retain(|f| filters.is_empty() || filters.iter().any(|x| f.rel.starts_with(x.as_str())));
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        out
    }

    fn walk(dir: &Path, out: &mut Vec<Self>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                Self::walk(&p, out);
            } else if p.to_string_lossy().ends_with(".any.js") {
                let rel = p.strip_prefix(ROOT).unwrap_or(&p).to_string_lossy().into_owned();
                out.push(Self { path: p, rel });
            }
        }
    }

    fn source(&self) -> Result<String, String> {
        let text = std::fs::read_to_string(&self.path).map_err(|e| e.to_string())?;
        let mut src = std::fs::read_to_string(HARNESS).map_err(|e| e.to_string())?;
        let dir = self.path.parent().unwrap_or(Path::new(ROOT));
        for line in text.lines().filter_map(|l| l.strip_prefix(META)) {
            let p = line.strip_prefix(SITE).map_or_else(|| dir.join(line.trim()), |rest| Path::new(ROOT).join(rest.trim()));
            src.push_str(&std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?);
            src.push('\n');
        }
        src.push_str(&text);
        src.push_str("\n__run();\n");
        Ok(src)
    }

    fn spawn(&self, exe: &Path) -> Vec<Case> {
        self.watch(Command::new(exe).env(CASE_ENV, &self.rel))
    }

    /// The cases a process reports, and one more that failed when it does not end by itself and in good order.
    fn watch(&self, command: &mut Command) -> Vec<Case> {
        let fail = |why: String| vec![Case { id: format!("{}\t{ENDED}", self.rel), outcome: Outcome::Fail, why }];
        let Ok(mut child) = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return fail("could not start".into()) };
        let mut out = child.stdout.take();
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(o) = out.as_mut() {
                let _ = o.read_to_string(&mut text);
            }
            text
        });
        let start = Instant::now();
        let timeout = if self.rel == LONG.0 { LONG.1 } else { TIMEOUT };
        let ended = loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break None,
                Ok(Some(status)) => break Some(status.to_string()),
                Ok(None) if start.elapsed() > timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Some("timed out".into());
                }
                Ok(None) => std::thread::sleep(POLL),
                Err(e) => break Some(e.to_string()),
            }
        };
        let mut cases: Vec<Case> = reader.join().unwrap_or_default().lines().filter_map(Case::parse).collect();
        if let Some(why) = ended {
            cases.extend(fail(why));
        } else if cases.is_empty() {
            cases.extend(fail("reported nothing".into()));
        }
        cases
    }

    fn run(&self) -> Vec<Case> {
        let load = |why: String| vec![Case { id: format!("{}\t[load]", self.rel), outcome: Outcome::Fail, why }];
        let src = match self.source() {
            Ok(s) => s,
            Err(e) => return load(e),
        };
        let platform = Capture { rel: self.rel.clone(), start: Instant::now(), lines: Chain::default() };
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let executor = match std::env::var(JIT_ENV).ok().and_then(|n| n.parse::<u32>().ok()) {
            Some(threshold) => Executor::default().with_tier(j8jit::Jit::from(threshold)),
            None => Executor::default(),
        };
        let wasm = WebAssembly::from(Builtins);
        let cx = isolate.create_context(&wasm);
        let r = executor.eval(&mut isolate, &cx, &Source { text: &src, file: &self.rel });
        let error = isolate.enter(&cx, &executor, |agent| match r {
            Ok(_) => None,
            Err(Error::Exception) => {
                let v = agent.take_exception();
                Some(agent.to_string(v).map_or_else(|_| String::from("?"), |s| String::from(&**s)))
            }
            Err(e) => Some(format!("{e:?}")),
        });
        let mut out = Vec::new();
        if let Some(e) = error {
            out.extend(load(e));
        } else if !platform.lines.iter().any(|l| l == DONE) {
            out.extend(load(String::from("promise tests did not finish")));
        }
        out
    }
}

fn file_for(id: &str) -> &str {
    id.split_once('\t').map_or(id, |(file, _)| file)
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|_| {}));
    if let Some(rel) = std::env::var_os(CASE_ENV) {
        let rel = rel.to_string_lossy().into_owned();
        let f = File { path: Path::new(ROOT).join(&rel), rel };
        let cases = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f.run())).unwrap_or_else(|p| {
            let why = p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
            vec![Case { id: format!("{}\t[load]", f.rel), outcome: Outcome::Fail, why: format!("panicked: {why}") }]
        });
        for c in cases {
            println!("{}", c.line());
        }
        return ExitCode::SUCCESS;
    }
    let Ok(exe) = std::env::current_exe() else { return ExitCode::FAILURE };
    let dies = File { path: PathBuf::new(), rel: "a process that dies".into() }.watch(Command::new("sh").args(["-c", "printf 'PASS\\tit\\tfirst\\t\\n'; kill -9 $$"]));
    if !matches!(&dies[..], [first, end] if first.outcome == Outcome::Pass && end.outcome == Outcome::Fail && end.id.ends_with(ENDED)) {
        eprintln!("wasmjsapi: a process that dies after its first case goes unnoticed");
        return ExitCode::FAILURE;
    }
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    let files = File::all(&filters);
    if files.is_empty() {
        eprintln!("wasmjsapi: no .any.js files under {ROOT}");
        return ExitCode::FAILURE;
    }
    let verbose = std::env::var_os(VERBOSE_ENV).is_some();
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let run = || std::iter::from_fn(|| files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))).flat_map(|f| f.spawn(&exe)).collect::<Vec<_>>();
    let cases: Vec<Case> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..workers).map(|_| s.spawn(run)).collect();
        workers.into_iter().flat_map(|w| w.join().expect("a worker's results")).collect()
    });
    let mut per: BTreeMap<String, [usize; 2]> = BTreeMap::new();
    for c in &cases {
        let file = c.id.split('\t').next().unwrap_or_default().to_owned();
        let row = per.entry(file).or_default();
        row[usize::from(c.outcome == Outcome::Fail)] += 1;
        if c.outcome == Outcome::Fail && (verbose || c.id.ends_with(ENDED)) {
            println!("FAIL {}\t{}", c.id, c.why);
        }
    }
    println!("{:<60}{:>8}{:>8}", "wasmjsapi", "pass", "fail");
    for (f, [p, x]) in &per {
        println!("{f:<60}{p:>8}{x:>8}");
    }
    let passing: BTreeSet<&str> = cases.iter().filter(|c| c.outcome == Outcome::Pass).map(|c| c.id.as_str()).collect();
    println!("{} files, {} subtests, {} passing", files.len(), cases.len(), passing.len());
    let base_text = match std::fs::read_to_string(BASELINE) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("wasmjsapi: {BASELINE}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let base: BTreeSet<&str> = base_text.lines().filter(|l| !l.is_empty()).collect();
    let ran: BTreeSet<&str> = files.iter().map(|f| f.rel.as_str()).collect();
    let in_ran = |id: &str| ran.contains(file_for(id));
    let lost: Vec<&str> = base
        .iter()
        .copied()
        .filter(|id| {
            let file = file_for(id);
            let selected = filters.is_empty() || filters.iter().any(|filter| file.starts_with(filter.as_str()));
            selected && !passing.contains(id)
        })
        .collect();
    if std::env::var_os(UPDATE_ENV).is_some() {
        let merged: BTreeSet<&str> = base.iter().copied().filter(|b| !in_ran(b)).chain(passing.iter().copied()).collect();
        let body: String = merged.iter().flat_map(|l| [*l, "\n"]).collect();
        if let Err(e) = std::fs::write(BASELINE, body) {
            eprintln!("wasmjsapi: {BASELINE}: {e}");
            return ExitCode::FAILURE;
        }
        println!("baseline: {} passing", merged.len());
    }
    for l in &lost {
        println!("REGRESSED {l}");
    }
    if lost.is_empty() && !cases.iter().any(|c| c.id.ends_with(ENDED)) { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
