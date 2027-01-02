#![cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

#[derive(Clone, Copy)]
enum Tier {
    Interpreter,
    Immediate,
    Threshold,
    Default,
}

impl Tier {
    fn label(self) -> &'static str {
        match self {
            Self::Interpreter => "interpreter",
            Self::Immediate => "threshold 0",
            Self::Threshold => "threshold 64",
            Self::Default => "in the background",
        }
    }
}

struct Case {
    what: &'static str,
    text: &'static str,
    want: &'static str,
}

const CASES: &[Case] = &[
    Case {
        what: "one argument on the way down a recursion, which makes machine code, and all four at its end",
        text: "const f = (a, b, c, d) => a > 1 ? f(a - 1) : a === 1 ? f(0, 0, 0, 7) : d; let n = 0; for (let i = 0; i < 3000; i++) n += f(1 + i % 12); n",
        want: "21000",
    },
    Case {
        what: "five and six of six parameters given at the end of a recursion",
        text: "const f = (a, b, c, d, e, g) => a > 1 ? f(a - 1, 2, 3) : a === 1 ? f(0, 0, 0, 1, 2, 4) : a === 0 ? f(-1, b, c, d + 1, e) : d + e + (g ?? 100); let n = 0; for (let i = 0; i < 3000; i++) n += f(1 + i % 12); n",
        want: "312000",
    },
    Case {
        what: "five arguments for three parameters",
        text: "const f = (a, b, c) => a > 1 ? f(a - 1) : a === 1 ? f(0, 0, 5, 7, 9) : c; let n = 0; for (let i = 0; i < 3000; i++) n += f(1 + i % 12); n",
        want: "15000",
    },
    Case {
        what: "three arguments for four parameters",
        text: "const f = (a, b, c, d) => a > 1 ? f(a - 1) : a === 1 ? f(0, 0, 5) : d === undefined ? c : 1000; let n = 0; for (let i = 0; i < 3000; i++) n += f(1 + i % 12); n",
        want: "15000",
    },
    Case {
        what: "a default for the fourth parameter, which is given or not",
        text: "const f = (a, b, c, d = 50) => a > 1 ? f(a - 1) : a === 1 ? f(0, 0, 0, 7) : a === 0 ? d + f(-1) : d; let n = 0; for (let i = 0; i < 3000; i++) n += f(1 + i % 12); n",
        want: "171000",
    },
    Case {
        what: "`arguments` and rest parameters see all five",
        text: "function f(a) { return a > 1 ? f(a - 1) : a === 1 ? f(0, 1, 2, 3, 4) : arguments.length * 10 + arguments[4]; } const g = (a, ...z) => a > 1 ? g(a - 1) : a === 1 ? g(0, 1, 2, 3, 4) : z.length * 10 + z[3]; let n = 0; for (let i = 0; i < 3000; i++) n += f(1 + i % 12) + g(1 + i % 12); n",
        want: "294000",
    },
    Case {
        what: "functions of three to eighteen parameters, given fewer arguments, as many and more",
        text: "let t = ''; for (let p = 3; p < 19; p++) { const ps = Array.from({ length: p }, (_, i) => 'p' + i); const f = new Function(...ps, 'return ' + ps.map((q, i) => `(${q} === undefined ? 1 : ${q} * ${i + 2})`).join(' + '));
for (const n of [0, 2, 3, 4, p - 1, p, p + 1, 16]) { const g = new Function('f', `let s = 0; for (let i = 0; i < 150; i++) s += f(${Array.from({ length: n }, (_, i) => 'i + ' + i).join(', ')}); return s;`); t += g(f) + ' '; } } t",
        want: "450 56475 102225 102225 56475 102225 102225 102225 600 56625 102375 160350 102375 160350 160350 160350 750 56775 102525 160500 160500 231000 231000 231000 900 56925 102675 160650 231150 314475 314475 314475 1050 57075 102825 160800 314625 411075 411075 411075 1200 57225 102975 160950 411225 521100 521100 521100 1350 57375 103125 161100 521250 644850 644850 644850 1500 57525 103275 161250 645000 782625 782625 782625 1650 57675 103425 161400 782775 934725 934725 934725 1800 57825 103575 161550 934875 1101450 1101450 1101450 1950 57975 103725 161700 1101600 1283100 1283100 1283100 2100 58125 103875 161850 1283250 1479975 1479975 1479975 2250 58275 104025 162000 1480125 1692375 1692375 1692375 2400 58425 104175 162150 1692525 1920600 1920600 1920600 2550 58575 104325 162300 1920750 2164950 2164950 1920750 2700 58725 104475 162450 2165100 2425725 2425725 1920900 ",
    },
    Case {
        what: "arguments of every sort behind the third, through a recursion that makes garbage",
        text: "const f = (n, a, b, c, d, e, g, h) => { if (n === 0) return [a, b, c, d, e, g && g.k, h].join('/'); const o = { k: (g ? g.k : 0) + 1, pad: [n, n, n] }; return f(n - 1, b, a, c + 0.5, d + 'x', !e, o, h ?? n); };
let t; for (let i = 0; i < 400; i++) t = f(i % 23, i, 's' + i, i, 'd', true, null, i % 2 ? undefined : Symbol.iterator.description); t",
        want: "399/s399/403/dxxxxxxxx/true/8/8",
    },
    Case {
        what: "methods and callbacks with more than three parameters",
        text: "class M { constructor(k) { this.k = k; } m(a, b, c, d, e) { return this.k + a * b - c * d + (e === undefined ? 7 : e); } } const ms = [new M(1), new M(2)]; function sloppy(a, b, c, d) { return typeof this + d; } let s = 0;
for (let i = 0; i < 600; i++) { s += ms[i % 2].m(i, 2, 3, i) + ms[1].m(1, 2, 3, 4, 5) + [1, 2, 3].reduce((x, v, k, all) => x + v * k + all.length, i) + [3, 1, 2].sort((a, b, c, d, e) => a - b + (e === undefined ? 0 : 9))[0] + [4, 5].map((v, k, all, z) => z === undefined ? v : 99)[1]; if (i > 590) s += sloppy(1, 2, 3, i).length; } String(s)",
        want: "17181",
    },
    Case {
        what: "a call within the arguments of another, and functions that call one another",
        text: "const a = (p, q, r, s, t, u) => p + q * 2 + r * 3 + s * 5 + t * 7 + (u ?? 11); const b = (n, p, q, r, s) => n ? c(n - 1, s, p, a(p, q, r, s, n), q, r) : p + q + r + s; const c = (n, p, q, r, s, t) => n ? b(n - 1, t % 1000, p % 1000, q % 1000, r % 1000) : p - q + r - s + t;
let s = 0; for (let i = 0; i < 500; i++) s += a(a(1, 2, 3, 4, 5, 6), i, a(i, i, i, i, i), 4, a(1, 1, 1, 1, 1), 6) + b(i % 9, i, 1, 2, 3); String(s)",
        want: "7985006",
    },
    Case {
        what: "what is thrown in and out of functions with many parameters, and too deep",
        text: "const f = (n, a, b, c, d, e) => { if (n > 20) throw new Error([a, b, c, d, e].join()); return n % 2 ? f(n + 2, b, a, d, c, e) : e; }; let t = []; for (let i = 0; i < 400; i++) { try { t[i % 4] = f(i % 4, i, 2, 3, 4, i); } catch (e) { t[i % 4] = e.message; } }
const deep = (a, b, c, d, e) => deep(a + 1, b, c, d, e) + 1; for (let i = 0; i < 3; i++) try { deep(0, 1, 2, 3, 4); } catch (e) { t.push(e.constructor.name); } t.join('|')",
        want: "396|397,2,3,4,397|398|2,399,4,3,399|RangeError|RangeError|RangeError",
    },
    Case {
        what: "fourteen arguments to a built-in, the most the helper buffer holds",
        text: "function f() { return String.fromCharCode(97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110).length; } let n = 0; for (let i = 0; i < 5000; i++) n += f(); n",
        want: "70000",
    },
    Case {
        what: "fifteen arguments to a built-in",
        text: "function f() { return String.fromCharCode(97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111).length; } let n = 0; for (let i = 0; i < 5000; i++) n += f(); n",
        want: "75000",
    },
    Case {
        what: "thirty arguments to a built-in in a top-level loop",
        text: "let n = 0; for (let i = 0; i < 5000; i++) n += Math.max(i, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29); n",
        want: "12497935",
    },
    Case {
        what: "twenty arguments to a closure that reads the last one",
        text: "function g(a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p, q, r, s, t) { return a + t; } let n = 0; for (let i = 0; i < 5000; i++) n += g(i, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1); n",
        want: "12502500",
    },
    Case {
        what: "sixteen arguments to a constructor",
        text: "function K() { this.n = arguments.length; } function mk() { return new K(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16).n; } let n = 0; for (let i = 0; i < 5000; i++) n += mk(); n",
        want: "80000",
    },
    Case {
        what: "twenty arguments to a built-in constructor",
        text: "function mk() { return new Array(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20).length; } let n = 0; for (let i = 0; i < 5000; i++) n += mk(); n",
        want: "100000",
    },
];

fn completion(text: &str, tier: Tier) -> String {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = match tier {
        Tier::Interpreter => Executor::default(),
        Tier::Immediate => Executor::default().with_tier(j8jit::Jit::from(0)),
        Tier::Threshold => Executor::default().with_tier(j8jit::Jit::from(64)),
        Tier::Default => Executor::default().with_tier(j8jit::Jit::default()),
    };
    let cx = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "jit_args.js" }).unwrap_or_else(|e| panic!("script failed ({}): {e:?}\n{text}", tier.label()));
    isolate.enter(&cx, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).unwrap_or_else(|e| panic!("ToString failed ({}): {e:?}\n{text}", tier.label())))
    })
}

#[test]
fn long_argument_lists_match_the_interpreter() {
    for case in CASES {
        for tier in [Tier::Interpreter, Tier::Immediate, Tier::Threshold, Tier::Default] {
            assert_eq!(completion(case.text, tier), case.want, "{} ({}): {}", case.what, tier.label(), case.text);
        }
    }
}
