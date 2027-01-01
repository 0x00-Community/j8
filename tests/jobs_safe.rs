use std::num::NonZeroUsize;

use j8::Host;
use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{CreateParams, Error, Scope, ScriptKind, Source};
use j8platform::DefaultPlatform;

struct Tasks;

#[j8::object("tasks")]
impl Tasks {
    fn run_safe(a: &mut Scope<'_, '_>) -> Result<(), Error> {
        a.run_jobs_safe()
    }

    fn run(a: &mut Scope<'_, '_>) -> Result<(), Error> {
        a.run_jobs()
    }
}

j8::runtime! {
    TaskHost {
        globals: [Tasks],
    }
}

const GARBAGE: &str = "let n = 0; for (let i = 0; i < 2000000; i++) { if (`prefix length ${i % 70}, byte at index ${i} modified`.length > 0) n++ }";

const WORKOUT: &str = r"
const log = [];
const junk = (k) => { let a = []; for (let i = 0; i < 64; i++) a.push({ i, s: 'x' + i + k }); return a.length };
const mark = (tag, o) => { junk(tag); log.push(tag + ':' + o.k + ':' + o.list.join('.')); };
const keep = (k) => ({ k, list: [k, k + 1, k + 2] });
class Sub extends Promise {}
async function chain(k) {
  const o = keep(k);
  await null;
  mark('a1', o);
  const v = await new Promise((r) => r(keep(k + 10)));
  mark('a2', v);
  const t = await { then(r) { junk('t'); r(keep(k + 20)) } };
  mark('a3', t);
  try { await Promise.reject(keep(k + 30)) } catch (e) { mark('a4', e) }
  mark('a5', o);
  return keep(k + 40);
}
async function* gen(k) {
  const o = keep(k);
  yield keep(k + 1);
  junk('g');
  try { yield keep(k + 2) } finally { mark('g-finally', o) }
}
async function run() {
  const results = await Promise.all([chain(1), chain(100), Sub.resolve(keep(7)).then((v) => { mark('sub', v); return keep(8) })]);
  for (const r of results) mark('all', r);
  for await (const v of gen(200)) { mark('for-await', v); if (v.k === 202) break }
  const g = gen(300);
  mark('next', (await g.next()).value);
  mark('return', { k: 'r', list: [String((await g.return(keep(9))).done)] });
  const thenable = { then(ok) { junk('th'); ok(keep(400)) } };
  mark('thenable', await Promise.resolve(thenable));
  const caught = await Promise.reject(keep(500)).then(null, (e) => (mark('rejected', e), keep(501)));
  mark('caught', caught);
  const viaNative = await Promise.resolve([keep(600)]).then(Array.from);
  mark('native-then', viaNative[0]);
  return log.join(' ');
}
";

fn spawn<'p>(set: &EventLoopSet<'_, 'p>, jit: bool, params: CreateParams) -> EventLoop<'p> {
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
    let js = set.spawn_with_params(executor, &Builtins, CreateParams { collector_threads: Some(NonZeroUsize::MIN), ..params });
    js.enter(TaskHost::install);
    js
}

fn eval<'p>(js: &EventLoop<'p>, text: &str) -> Result<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>, Error> {
    js.eval(&Source { text, file: "jobs.js" }, ScriptKind::Classic)
}

fn text(rt: &EventLoop<'_>, src: &str) -> String {
    let g = eval(rt, src).expect("reads");
    rt.enter(|a| {
        let v = a.local(&g);
        a.to_string(v).map_or_default(|s| String::from(&**s))
    })
}

fn garbage_in_a_continuation_a_native_drains(jit: bool) {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = spawn(set, jit, CreateParams::default());
        rt.set_heap_limit(NonZeroUsize::new(256 << 20), None);
        let script = format!("(async () => {{ await null; {GARBAGE}; globalThis.done = n }})(); tasks.runSafe(); String(globalThis.done)");
        let r = eval(&rt, &script).map(drop);
        assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
        assert_eq!(text(&rt, "String(globalThis.done)"), "2000000", "jit {jit}");
        assert!(rt.enter(|a| a.mc.gc_scope().used()) < 256 << 20, "jit {jit}");
    });
}

#[test]
fn garbage_in_an_async_continuation_a_native_drains_safely_is_collected() {
    garbage_in_a_continuation_a_native_drains(false);
}

#[test]
fn garbage_in_an_async_continuation_a_native_drains_safely_is_collected_compiled() {
    garbage_in_a_continuation_a_native_drains(true);
}

fn workout(drain: &str, jit: bool, threshold: Option<usize>) -> (String, u64) {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = spawn(set, jit, CreateParams { collect_threshold: threshold.and_then(NonZeroUsize::new), ..CreateParams::default() });
        let script = format!(
            "{WORKOUT}\nglobalThis.out = 'pending'; (async () => {{ let r; for (let i = 0; i < 10; i++) {{ log.length = 0; r = await run() }} return r }})().then((v) => {{ globalThis.out = v }}, (e) => {{ globalThis.out = 'failed ' + e }}); {drain}"
        );
        eval(&rt, &script).expect("runs");
        rt.run().expect("idle");
        (text(&rt, "globalThis.out"), rt.enter(|a| a.mc.generation()))
    })
}

#[test]
fn jobs_a_native_drains_safely_keep_their_values_through_collections() {
    let (expected, _) = workout("", false, None);
    assert!(expected.starts_with("a1:1:1.2.3 ") && expected.contains("native-then:600:600.601.602"), "{expected}");
    for jit in [false, true] {
        for threshold in [4 << 10, 16 << 10, 64 << 10] {
            let (safe, collected) = workout("tasks.runSafe()", jit, Some(threshold));
            assert_eq!(safe, expected, "run_jobs_safe, jit {jit}, threshold {threshold}");
            let (raw, deferred) = workout("tasks.run()", jit, Some(threshold));
            assert_eq!(raw, expected, "run_jobs, jit {jit}, threshold {threshold}");
            assert!(collected > deferred, "run_jobs_safe collects while the jobs run: {collected} against {deferred}, jit {jit}, threshold {threshold}");
            assert_eq!(workout("", jit, Some(threshold)).0, expected, "the event loop's own jobs, jit {jit}, threshold {threshold}");
        }
    }
}

/// The queue a job came from does not lead from it to those that came after: they are garbage once they ran, also when the job is old by then.
#[test]
fn jobs_that_ran_are_garbage() {
    const THRESHOLD: usize = 4 << 20;
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = spawn(set, false, CreateParams { collect_threshold: NonZeroUsize::new(THRESHOLD), ..CreateParams::default() });
        eval(&rt, "(async () => { for (let i = 0; i < 60000; i++) await { at: [i, i + 1, i + 2, i + 3] } })()").expect("runs");
        rt.run().expect("idle");
        let stats = rt.enter(|a| a.mc.gc_scope().stats());
        assert!(stats.young_collections > 5, "{stats:?}");
        // What the last collection kept, in place or moved
        assert!(stats.live + stats.evacuated_bytes < THRESHOLD / 10, "{stats:?}");
    });
}
