//! Objects with more properties than machine code passes at once, made in machine code: what they hold, also while the collector runs often, and that the
//! loop that makes them is compiled at all.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use j8builtins::Builtins;
use j8executor::{Entry, Executor, Tier, Tiered};
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

const SIZES: [usize; 12] = [1, 4, 5, 14, 15, 16, 17, 24, 40, 63, 64, 65];

/// The JIT, counting the loops that went on in machine code.
struct Counting(Jit, Arc<AtomicUsize>);

impl Tier for Counting {
    fn threshold(&self) -> u32 {
        self.0.threshold()
    }

    fn enter(&self, e: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered {
        self.0.enter(e)
    }

    fn osr(&self, e: &mut Entry<'_, '_, '_, '_, '_>, at: usize) -> Tiered {
        let r = self.0.osr(e, at);
        self.1.fetch_add(usize::from(matches!(r, Tiered::Resumed)), Ordering::Relaxed);
        r
    }
}

/// What the script gives, and how many loops went on in machine code.
fn run(text: &str, jit: Option<Jit>, collect_threshold: Option<NonZeroUsize>) -> (String, usize) {
    let ran = Arc::new(AtomicUsize::new(0));
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold, ..CreateParams::default() });
    let executor = jit.into_iter().fold(Executor::default(), |e, jit| e.with_tier(Counting(jit, Arc::clone(&ran))));
    let context = isolate.create_context(&Builtins);
    let got = executor.eval(&mut isolate, &context, &Source { text, file: "objects.js" }).unwrap_or_else(|e| panic!("{text}: {e:?}"));
    let got = isolate.enter(&context, &executor, |a| {
        let v = a.local(&got);
        String::from(&**a.to_string(v).expect("a string"))
    });
    (got, ran.load(Ordering::Relaxed))
}

/// The loop runs in machine code, and the script gives `expected` whether it does or not.
fn gives(what: &str, text: &str, expected: &str) {
    assert_eq!(run(text, None, None).0, expected, "{what}, interpreted");
    for (how, collect) in [("", None), (", with collections", NonZeroUsize::new(64 << 10))] {
        let (got, ran) = run(text, Some(Jit::from(16)), collect);
        assert_eq!(got, expected, "{what}{how}");
        assert!(ran > 0, "{what}{how}: no loop ran in machine code");
    }
}

/// Property `i` of round `r`: a number, a string, an array or an object.
fn field(i: usize) -> String {
    ["r + I", "'s' + (r + I)", "[r, I]", "r / 2 + I", "{ v: r + I }"][i % 5].replace('I', &i.to_string())
}

/// What `JSON.stringify` gives of it.
fn field_text(i: usize, r: usize) -> String {
    let (sum, half) = (r + i, format!("{}", r as f64 / 2.0 + i as f64));
    [format!("{sum}"), format!("\"s{sum}\""), format!("[{r},{i}]"), half, format!("{{\"v\":{sum}}}")][i % 5].clone()
}

fn object_text(n: usize, r: usize) -> String {
    format!("{{{}}}", (0..n).map(|i| format!("\"p{i}\":{}", field_text(i, r))).collect::<Vec<_>>().join(","))
}

const ROUNDS: usize = 600;

/// The last three objects of `ROUNDS` that `make` makes of `r`.
fn last_three(make: &str) -> String {
    format!("const kept = [0, 0, 0]; for (let r = 0; r < {ROUNDS}; r++) kept[r % 3] = {make}; JSON.stringify(kept)")
}

#[test]
fn a_literal_holds_what_it_was_given() {
    for n in SIZES {
        let fields = (0..n).map(|i| format!("p{i}: {}", field(i))).collect::<Vec<_>>().join(", ");
        let expected = format!("[{}]", (ROUNDS - 3..ROUNDS).map(|r| object_text(n, r)).collect::<Vec<_>>().join(","));
        gives(&format!("a literal with {n} properties"), &last_three(&format!("{{ {fields} }}")), &expected);
    }
}

#[test]
fn a_constructed_object_holds_what_it_was_given() {
    for n in SIZES {
        let fields = (0..n).map(|i| format!("this.p{i} = {};", field(i))).collect::<Vec<_>>().join(" ");
        let expected = format!("[{}]", (ROUNDS - 3..ROUNDS).map(|r| object_text(n, r)).collect::<Vec<_>>().join(","));
        gives(&format!("a constructor of {n} properties"), &format!("class A {{ constructor(r) {{ {fields} }} }} {}", last_three("new A(r)")), &expected);
    }
}

/// The object is not made while nobody looks; where machine code is left, the interpreter has to find it whole.
#[test]
fn an_object_is_whole_where_machine_code_is_left() {
    for n in SIZES {
        let fields = (0..n).map(|i| format!("p{i}: r + {i}")).collect::<Vec<_>>().join(", ");
        let sum = (0..n).map(|i| format!("o.p{i}")).collect::<Vec<_>>().join(" + ");
        // In the last rounds `x` is no number any more
        let text = format!("let t = 0, last = ''; for (let r = 0; r < {ROUNDS}; r++) {{ const o = {{ {fields} }}; const x = r < {ROUNDS} - 2 ? 1 : 'x'; last = x + 1; t += {sum}; }} t + last");
        let expected = (0..ROUNDS).map(|r| n * r + n * (n - 1) / 2).sum::<usize>();
        gives(&format!("{n} properties"), &text, &format!("{expected}x1"));
    }
}

/// A property that is given twice, and one that is changed after, among those that are stored one by one.
#[test]
fn a_later_value_replaces_an_earlier_one() {
    let fields = (0..20).map(|i| format!("p{i}: {i}")).collect::<Vec<_>>().join(", ");
    gives(
        "20 properties",
        &format!(
            "const kept = []; for (let r = 0; r < {ROUNDS}; r++) {{ const o = {{ {fields}, p18: r }}; o.p17 = 'n' + r; kept[r % 2] = o; }} kept.map(o => [o.p0, o.p16, o.p17, o.p18, o.p19, Object.keys(o).length]).join()"
        ),
        "0,16,n598,598,19,20,0,16,n599,599,19,20",
    );
}
