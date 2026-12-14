// Map and Set iteration while entries are deleted, added and cleared: deleted holes are compacted once they are half the
// entries, and live iterators (and a running forEach) must see exactly what the spec's append-only list would give them.
use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{ContextBrand, CreateParams, Isolate, ObjectKind, ScopeGlobal, Source, Value, ValueKind};
use j8platform::DefaultPlatform;

struct Js<'i, 'p> {
    isolate: &'i mut Isolate<'p>,
    executor: Executor<'p>,
    cx: ScopeGlobal<'p, ContextBrand>,
}

impl Js<'_, '_> {
    fn eval<R>(&mut self, text: &str, f: impl for<'s> FnOnce(Value<'s>) -> R) -> R {
        let g = self.executor.eval(self.isolate, &self.cx, &Source { text, file: "collections.js" }).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        self.isolate.enter(&self.cx, &self.executor, |a| f(a.local(&g)))
    }

    fn text(&mut self, text: &str) -> String {
        self.eval(text, |v| match v.kind() {
            ValueKind::String(s) => s.to_string(),
            _ => panic!("{text}: not a string"),
        })
    }
}

fn with_js(jit: bool, f: impl FnOnce(&mut Js<'_, '_>)) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
    let cx = isolate.create_context(&Builtins);
    f(&mut Js { isolate: &mut isolate, executor, cx });
}

fn each_mode(f: impl Fn(&mut Js<'_, '_>, bool)) {
    for jit in [false, true] {
        with_js(jit, |js| f(js, jit));
    }
}

// Each case returns what was visited; 100 entries so that deleting most of them compacts at least once.
const CASES: &[(&str, &str, &str)] = &[
    (
        "deleting the current entry and every later one of the same parity",
        "const m = new Map(); for (let i = 0; i < 100; i++) m.set(i, i); const seen = [];
         for (const [k] of m) { seen.push(k); m.delete(k); for (let j = k + 2; j < 100; j += 2) m.delete(j); }
         seen.join() + '|' + m.size",
        "0,1|0",
    ),
    (
        "entries added during iteration are visited, a deleted and re-added key comes again at the end",
        "const m = new Map(); for (let i = 0; i < 40; i++) m.set(i, i); const seen = [];
         for (const [k] of m) { seen.push(k); if (k < 40) { m.delete(k); if (k % 10 === 0) m.set(100 + k, 0); } if (k === 39) m.set(0, 0); }
         seen.slice(36).join() + '|' + m.size",
        "36,37,38,39,100,110,120,130,0|4",
    ),
    (
        "clear, then entries added later are visited by an iterator made before",
        "const m = new Map(); for (let i = 0; i < 50; i++) m.set(i, i); const it = m.keys();
         const a = [it.next().value, it.next().value]; m.clear(); m.set('x', 1); m.set('y', 2);
         const b = [...it]; m.set('z', 3); a.join() + '|' + b.join() + '|' + it.next().done",
        "0,1|x,y|true",
    ),
    (
        "several iterators at different positions across several compactions",
        "const m = new Map(); for (let i = 0; i < 200; i++) m.set(i, i);
         const its = [m.keys(), m.keys(), m.keys()]; its[1].next(); for (let i = 0; i < 120; i++) its[2].next();
         for (let round = 0; round < 3; round++) { for (const k of [...m.keys()]) if ((k + round) % 3 !== 0 && k % 7 !== 0) m.delete(k); for (let i = 0; i < 30; i++) m.set(1000 * (round + 1) + i, 0); }
         its.map(it => { const out = []; for (let n = 0; n < 5; n++) out.push(it.next().value); return out.join(); }).join('|')",
        "0,7,14,21,28|7,14,21,28,35|126,133,140,147,154",
    ),
    (
        "forEach while its callback deletes ahead, adds and clears",
        "const m = new Map(); for (let i = 0; i < 64; i++) m.set(i, i); const seen = [];
         m.forEach((v, k) => { seen.push(k); if (k === 0) for (let j = 1; j < 60; j++) m.delete(j); if (k === 61) { m.clear(); m.set('a', 0); m.set('b', 0); } });
         seen.join() + '|' + m.size",
        "0,60,61,a,b|2",
    ),
    (
        "Set iteration with deletes behind and ahead",
        "const s = new Set(); for (let i = 0; i < 80; i++) s.add(i); const seen = [];
         for (const v of s) { seen.push(v); if (v === 10) { for (let j = 0; j < 70; j++) if (j !== 10) s.delete(j); s.add('n'); } }
         seen.join() + '|' + s.size",
        "0,1,2,3,4,5,6,7,8,9,10,70,71,72,73,74,75,76,77,78,79,n|12",
    ),
    (
        "a finished iterator stays done",
        "const m = new Map([[1, 1]]); const it = m.values(); it.next(); const end = it.next().done; for (let i = 0; i < 40; i++) m.set(i + 10, 0);
         for (let i = 0; i < 40; i++) m.delete(i + 10); m.set('late', 0); end + '|' + it.next().done",
        "true|true",
    ),
];

#[test]
fn iterators_see_deletes_adds_and_clears_as_the_spec_says() {
    each_mode(|js, jit| {
        for &(what, script, expected) in CASES {
            assert_eq!(js.text(&format!("{{ {script} }}")), expected, "{what}: jit {jit}");
        }
    });
}

// Random operations on a Map and a Set against a model that never compacts (the spec's list: deleted entries stay as
// empty slots, clear empties every slot, iterators are positions into it). Iterators and forEach steps are interleaved.
const MODEL: &str = r"
function check(seed, set) {
  let x = seed >>> 0;
  const rand = (n) => { x ^= x << 13; x >>>= 0; x ^= x >>> 17; x ^= x << 5; x >>>= 0; return x % n; };
  const real = set ? new Set() : new Map();
  const list = [];
  const at = new Map();
  const add = (k) => { if (set) real.add(k); else real.set(k, k * 2); if (!at.has(k)) { at.set(k, list.length); list.push(k); } };
  const del = (k) => { real.delete(k); if (at.has(k)) { list[at.get(k)] = undefined; at.delete(k); } };
  const clear = () => { real.clear(); for (const k of at.keys()) list[at.get(k)] = undefined; at.clear(); };
  const step = (pos) => { while (pos.i < list.length && list[pos.i] === undefined) pos.i++; if (pos.i >= list.length) { pos.done = true; return undefined; } return list[pos.i++]; };
  const its = [];
  const op = () => {
    const r = rand(100);
    if (r < 35) add(rand(300));
    else if (r < 70) { const ks = [...at.keys()]; if (ks.length) del(ks[rand(ks.length)]); }
    else if (r < 71) clear();
    else if (r < 76 && its.length < 8) its.push({ it: real.keys(), pos: { i: 0, done: false } });
    else if (its.length) {
      const t = its[rand(its.length)];
      const got = t.it.next();
      const want = t.pos.done ? undefined : step(t.pos);
      if (got.done !== t.pos.done || got.value !== want) throw new Error(`seed ${seed} set ${set}: iterator gave ${got.done ? 'done' : got.value}, model ${t.pos.done ? 'done' : want}`);
    }
  };
  for (let n = 0; n < 6000; n++) {
    op();
    if (rand(500) === 0) {
      const pos = { i: 0, done: false };
      real.forEach((v, k) => {
        const want = step(pos);
        if (pos.done || k !== want) throw new Error(`seed ${seed} set ${set}: forEach gave ${k}, model ${pos.done ? 'done' : want}`);
        for (let j = rand(20); j > 0; j--) op();
      });
      if (step(pos) !== undefined || !pos.done) throw new Error(`seed ${seed} set ${set}: forEach stopped early`);
    }
    if (real.size !== at.size) throw new Error(`seed ${seed} set ${set}: size ${real.size}, model ${at.size}`);
  }
  for (const k of at.keys()) if (!real.has(k) || (!set && real.get(k) !== k * 2)) throw new Error(`seed ${seed}: lost ${k}`);
  return 'ok';
}
";

#[test]
fn map_and_set_iterators_match_a_model_that_never_compacts() {
    each_mode(|js, jit| {
        js.text(&format!("{MODEL}; 'ok'"));
        for seed in 1..=12 {
            for set in [false, true] {
                assert_eq!(js.text(&format!("{MODEL}; check({seed}, {set})")), "ok", "seed {seed} set {set} jit {jit}");
            }
        }
    });
}

fn map_slots(js: &mut Js<'_, '_>, text: &str) -> (usize, usize) {
    js.eval(text, |v| {
        let ValueKind::Object(o) = v.kind() else { panic!("{text}: not an object") };
        match &o.borrow().kind {
            ObjectKind::Map(c) | ObjectKind::Set(c) => (c.entries().len(), c.size),
            _ => panic!("{text}: not a Map or Set"),
        }
    })
}

#[test]
fn deleted_entries_do_not_pile_up() {
    each_mode(|js, jit| {
        js.text("globalThis.m = new Map(); globalThis.s = new Set(); for (let i = 0; i < 1000; i++) { m.set(i, i); s.add(i); } 'ok'");
        js.text("for (let i = 1000; i < 200000; i++) { m.set(i, i); m.delete(i - 1000); s.add(i); s.delete(i - 1000); } 'ok'");
        for name in ["m", "s"] {
            let (slots, size) = map_slots(js, name);
            assert_eq!(size, 1000, "jit {jit}");
            assert!(slots <= 2 * size + 16, "{name}: {slots} slots for {size} entries, jit {jit}");
        }
        js.text("const it = m.keys(); for (let i = 0; i < 500; i++) it.next(); for (let i = 200000; i < 300000; i++) { m.set(i, i); m.delete(i - 1000); } globalThis.rest = [...it].length; 'ok'");
        let (slots, size) = map_slots(js, "m");
        assert!(slots <= 2 * size + 16, "with a live iterator: {slots} slots for {size} entries");
        assert_eq!(js.text("String(rest)"), "1000", "the old iterator went on through every compaction to the entries added since");
        js.text("m.clear(); 'ok'");
        assert_eq!(map_slots(js, "m"), (0, 0), "clear frees the slots");
    });
}
