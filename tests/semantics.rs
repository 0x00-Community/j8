use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Error, Isolate, Platform, Pool, Source, Task};
use j8platform::DefaultPlatform;

const CASES: &[(&str, &str)] = &[
    // 默认比较函数按 ToString 的 UTF-16 码元序排序，不是数值序
    ("[10, 9, 1].sort().join()", "1,10,9"),
    // map 跳过空洞，结果里保留空洞
    ("[1, , 3].map(x => x * 2).join('|')", "2||6"),
    // 显式 String() 允许把 Symbol 转成字符串（对应隐式 ToString 会抛错）
    ("String(Symbol('x'))", "Symbol(x)"),
    ("'' + Symbol('x')", "Uncaught TypeError: Cannot convert a Symbol value to a string"),
    // 函数里 try、catch、finally、with 块中的 var 属于该函数（曾写错变量或触发编译器断言）
    (
        "(function () { var a = 0, b = 0, c = 0, d = 0; (function () { \
         try { var a = 1; throw 0 } catch (e) { var b = 1 } finally { var c = 1 } \
         with ({}) { var d = 1 } })(); return [a, b, c, d].join() })()",
        "0,0,0,0",
    ),
    // 正在 join 的数组再遇到自己时给空串，和 V8、SpiderMonkey 一样
    ("var a = [1]; a.push(a, 2); String(a)", "1,,2"),
    ("var a = [1]; a.push(a, 2); a.toLocaleString()", "1,,2"),
    ("var a = [1]; var b = [a, [a, a]]; b.push(b); b.join(';')", "1;1,1;"),
    // join 中途抛错后不留下正在 join 的记录
    ("var bad = [{ toString() { throw 0; } }]; try { String(bad); } catch (e) {} bad[0] = 1; String([bad, bad])", "1,1"),
    ("var o = {}; o.o = o; try { JSON.stringify(o); } catch (e) { e.name; }", "TypeError"),
    // 对象字面量里键是算出来的时，没有名字的函数、类和访问器取键的名字；类自己有静态成员 name 时不动它
    (
        "var q = 'Ab', y = Symbol('s'), at = (o, k, p) => Object.getOwnPropertyDescriptor(o, k)[p]; \
         [({ [q]: class {} }).Ab, ({ [q]: () => 1 }).Ab, ({ [q]() {} }).Ab, ({ [y]: function () {} })[y], at({ get [q]() { return 1 } }, q, 'get'), at({ set [y](v) {} }, y, 'set'), \
         at({ get ''() { return 1 } }, '', 'get'), ({ [q]: class { static name = 5 } }).Ab, ({ [q]: class { static ['na' + 'me'] = 'k' } }).Ab, ({ [q]: class Own {} }).Ab, \
         (class { static [q] = class { static name = 7 } }).Ab].map((f) => f.name).join('|') + typeof ({ [q]: class { static name() {} } }).Ab.name",
        "Ab|Ab|Ab|[s]|get Ab|set [s]|get |5|k|Own|7function",
    ),
    // 用户函数的 toString 是它的源码；内建函数和绑定函数仍是 [native code]
    ("(function f(a) { return a }).toString()", "function f(a) { return a }"),
    ("((a, b) => a + b).toString()", "(a, b) => a + b"),
    ("({ async *gen(x) {} }).gen.toString()", "async *gen(x) {}"),
    (
        "class A { m() {} static /* c */ s() {} get g() { return 1 } }; \
         [A, A.prototype.m, A.s, Object.getOwnPropertyDescriptor(A.prototype, 'g').get].map(String).join('|')",
        "class A { m() {} static /* c */ s() {} get g() { return 1 } }|m() {}|s() {}|get g() { return 1 }",
    ),
    ("new Function('a', 'return a').toString()", "function anonymous(a\n) {\nreturn a\n}"),
    ("[Math.max, (function f() {}).bind(null)].map(String).join('|')", "function max() { [native code] }|function () { [native code] }"),
    // 常量池过 256 项后，之前发出的前向跳转仍跳到原定目标（曾截断常量下标，跳回函数开头）
    (
        "var s = ''; for (var i = 0; i < 300; i++) s += 'case \"k' + i + '\": return ' + i + '; '; \
         var f = Function('k', 'var entered; if (entered) throw \"back at the start\"; entered = true; switch (k) { ' + s + '} return -1'); \
         [f('k0'), f('k150'), f('k299'), f('none')].join()",
        "0,150,299,-1",
    ),
    // String.prototype.lastIndexOf 遵循 ECMA-262 的 fromIndex 语义
    (
        "['abc'.lastIndexOf('b'), 'abc'.lastIndexOf('b', undefined), 'abc'.lastIndexOf('b', NaN), 'abc'.lastIndexOf('b', -1), 'abc'.lastIndexOf('b', -Infinity), 'abc'.lastIndexOf('b', Infinity), 'abc'.lastIndexOf('a', 0), 'ababa'.lastIndexOf('ba', 2), 'abc'.lastIndexOf('', -2), 'abc'.lastIndexOf('', 99), 'a😀b'.lastIndexOf('😀', 1), 'a😀b'.lastIndexOf('😀', 0)].join(',')",
        "1,1,1,-1,-1,1,0,1,0,3,1,-1",
    ),
    ("(function () { var hit = 0; var r = 'a'.lastIndexOf('abcd', { valueOf() { hit++; return 0; } }); return r + ':' + hit; })()", "-1:1"),
    // 跨大块字节码且中间穿插常量分配的跳转，不会错位读到常量槽
    (
        "(function () { var x = 'ok'; if (false) { var s = ''; s += 'c0'; s += 'c1'; s += 'c2'; s += 'c3'; s += 'c4'; s += 'c5'; s += 'c6'; s += 'c7'; s += 'c8'; s += 'c9'; s += 'c10'; s += 'c11'; s += 'c12'; s += 'c13'; s += 'c14'; s += 'c15'; s += 'c16'; s += 'c17'; s += 'c18'; s += 'c19'; s += 'c20'; s += 'c21'; s += 'c22'; s += 'c23'; s += 'c24'; s += 'c25'; s += 'c26'; s += 'c27'; s += 'c28'; s += 'c29'; s += 'c30'; s += 'c31'; s += 'c32'; s += 'c33'; s += 'c34'; s += 'c35'; s += 'c36'; s += 'c37'; s += 'c38'; s += 'c39'; x = s; } return x; })()",
        "ok",
    ),
];

const ABRUPT_COMPLETIONS: &[(&str, &str)] = &[
    (
        r"(() => {
            const original = {};
            const closeError = {};
            const log = [];
            const iterable = { [Symbol.iterator]() {
                return {
                    next() { log.push('next'); return { value: 1, done: false }; },
                    return() { log.push('close'); throw closeError; },
                };
            }};
            let caught;
            try {
                for (const value of iterable) { log.push(value); throw original; }
            } catch (error) { caught = error; }
            return [caught === original, caught === closeError, log.join()].join('|');
        })()",
        "true|false|next,1,close",
    ),
    (
        r"(() => {
            const log = [];
            function run() {
                try { log.push('try'); return 1; }
                finally { log.push('finally'); throw log; }
            }
            try { run(); } catch (error) { return [error === log, log.join()].join('|'); }
            return 'completed';
        })()",
        "true|try,finally",
    ),
];

const TYPED_ARRAY_ABRUPT_COMPLETIONS: &[(&str, &str)] = &[
    (
        r"(() => {
            const target = new Uint8Array([10, 20, 30, 40]);
            const error = {};
            const log = [];
            const source = {
                get length() { log.push('length'); return 3; },
                get 0() { log.push('0'); return { valueOf() { log.push('convert'); return 257; } }; },
                get 1() { log.push('1'); throw error; },
                get 2() { log.push('2'); return 9; },
            };
            let thrown;
            try { target.set(source, { valueOf() { log.push('offset'); return 1; } }); }
            catch (caught) { thrown = caught; }
            return [thrown === error, log.join(), target.join()].join('|');
        })()",
        "true|offset,length,0,convert,1|10,1,30,40",
    ),
    (
        r"(() => {
            const buffer = new ArrayBuffer(4, { maxByteLength: 8 });
            const view = new Uint8Array(buffer);
            view.set([1, 2, 3, 4]);
            const fixed = new Uint8Array(buffer, 1, 3);
            buffer.resize(2);
            let name;
            try { fixed.set([7]); } catch (error) { name = error.name; }
            const shortened = [fixed.length, view.join(), name].join('|');
            buffer.resize(5);
            return [shortened, fixed.length, view.join()].join('|');
        })()",
        "0|1,2|TypeError|3|1,2,0,0,0",
    ),
    // `slice` and `set` between arrays of one kind copy bits, a signaling NaN too, in shared memory as elsewhere; between kinds they convert
    (
        "(() => { const make = (B, n) => new Float32Array(new B(n * 4)), out = []; \
         const bits = (t) => [...new Uint32Array(t.buffer, t.byteOffset, t.length)].map((x) => x.toString(16)).join(); \
         for (const B of [ArrayBuffer, SharedArrayBuffer]) { const f = make(B, 3); new Uint32Array(f.buffer).set([0x7f800001, 0xffbfffff, 0x3f800000]); \
         out.push(bits(f.slice(0))); f.constructor = { [Symbol.species]: function (n) { return make(SharedArrayBuffer, n); } }; out.push(bits(f.slice(1))); \
         const t = make(SharedArrayBuffer, 3); t.set(f); out.push(bits(t)); f.set(new Float32Array(f.buffer, 0, 2), 1); out.push(bits(f)); \
         const d = new Float64Array(new SharedArrayBuffer(16)); d.set(new Float32Array([1.5, NaN])); out.push(d.join()); } return out.join('|'); })()",
        "7f800001,ffbfffff,3f800000|ffbfffff,3f800000|7f800001,ffbfffff,3f800000|7f800001,7f800001,ffbfffff|1.5,NaN|7f800001,ffbfffff,3f800000|ffbfffff,3f800000|7f800001,ffbfffff,3f800000|7f800001,7f800001,ffbfffff|1.5,NaN",
    ),
    // An array iterator goes by the length of the view, not by `length`; by `length` for what is no typed array, as an integer
    (
        "(() => { const a = new Uint8Array([1, 2]), end = (r) => `${r.value}${r.done}`, out = []; Object.defineProperty(a, 'length', { value: 0 }); \
         out.push([...a].join(), [...Array.prototype.values.call(a)].join(), [...a.entries()].join(';')); \
         out.push([...Array.prototype.values.call({ length: 2.9, 0: 'a', 1: 'b', 2: 'c' })].join(), [...Array.prototype.keys.call({ length: NaN })].length); \
         const s = [1, 2, 3]; let n = 0; for (const x of s) { if (n++ < 2) s.push(x); } out.push(n, end([, 1].values().next())); \
         return out.join('|'); })()",
        "1,2|1,2|0,1;1,2|a,b|0|5|undefinedfalse",
    ),
    // One of a view that is gone throws, unless it had ended before; an error ends it
    (
        "(() => { const next = (i) => { try { const r = i.next(); return `${r.value}${r.done}`; } catch (e) { return e.name ?? e; } }; \
         const b = new ArrayBuffer(2), a = new Uint8Array(b), ended = a.values(), live = a.keys(); next(ended); next(ended); next(ended); next(live); b.transfer(); \
         const r = new ArrayBuffer(4, { maxByteLength: 8 }), fixed = new Uint8Array(r, 2, 2).values(), follows = new Uint8Array(r).keys(); next(follows); r.resize(3); \
         const bad = Array.prototype.values.call({ length: 2, get 0() { throw 'x'; }, 1: 1 }), len = Array.prototype.keys.call({ get length() { throw 'y'; } }); \
         return [ended, ended, live, live, fixed, fixed, follows, follows, follows, bad, bad, len, len].map(next).join(); })()",
        "undefinedtrue,undefinedtrue,TypeError,undefinedtrue,TypeError,undefinedtrue,1false,2false,undefinedtrue,x,undefinedtrue,y,undefinedtrue",
    ),
    // A direct eval in strict code has the early errors of strict code, and the completion value of its own text
    (
        "(() => { const name = (f) => { try { return String(f()); } catch (e) { return e.name; } }, texts = ['with ({}) {}', 'var public', '010', 'var x; delete x', 'function f(a, a) {}', 'arguments = 1', 'var x = 1', '1; var y', '\"a\"', '\"use strict\"']; \
         const strict = (t) => { 'use strict'; return eval(t); }, sloppy = (t) => eval(t); \
         return [texts.map((t) => name(() => strict(t))), texts.map((t) => name(() => sloppy(t))), name(() => (0, eval)(\"'use strict'; eval('var public')\")), name(() => { 'use strict'; return (0, eval)('var x = 010; x'); })].join('|'); })()",
        "SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,undefined,1,a,use strict|undefined,undefined,8,true,undefined,1,undefined,1,a,use strict|SyntaxError|8",
    ),
    // The well-known symbols of `Symbol` cannot be replaced or removed; its other properties can
    (
        "(() => { 'use strict'; const names = Object.getOwnPropertyNames(Symbol).filter((k) => typeof Symbol[k] === 'symbol'), before = names.map((k) => Symbol[k]); \
         const fails = (f) => { try { f(); return false; } catch (e) { return e instanceof TypeError; } }; \
         const kept = names.every((k) => fails(() => { Symbol[k] = 1; }) && fails(() => delete Symbol[k]) && fails(() => Object.defineProperty(Symbol, k, { value: 1 })) && !Object.getOwnPropertyDescriptor(Symbol, k).enumerable); \
         const d = Object.getOwnPropertyDescriptor(Symbol, 'for'); return [names.length, kept, names.every((k, i) => Symbol[k] === before[i]), d.writable, d.configurable, d.enumerable].join(); })()",
        "15,true,true,true,true,false",
    ),
    // `caller` and `arguments` are of `Function.prototype`, by the one function of the realm that throws
    (
        "(() => { const t = Object.getOwnPropertyDescriptor(Function.prototype, 'caller').get, name = (f) => { try { return f(); } catch (e) { return e.name; } }; \
         const callee = Object.getOwnPropertyDescriptor((function () { 'use strict'; return arguments; })(), 'callee'); class C {} \
         return [t === callee.get, t === callee.set, t === Object.getOwnPropertyDescriptor(Function.prototype, 'arguments').set, Object.isFrozen(t), t.length, t.name === '', \
         ...[function () {}, function () { 'use strict'; }, () => {}, C, Math.max, C.bind()].map((f) => name(() => f.caller)), name(() => { C.arguments = 1; }), \
         Object.hasOwn(C, 'caller')].join(); })()",
        "true,true,true,true,0,true,,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,false",
    ),
    // What a tag gets is frozen; `BigInt` can be extended but not constructed
    (
        "(() => { const t = ((s) => s)`a${1}b`, name = (f) => { try { return f(); } catch (e) { return e.message; } }; \
         return [Object.isFrozen(t), Object.isFrozen(t.raw), name(() => new BigInt(1)), name(() => { class B extends BigInt {} return 'ok'; })].join(); })()",
        "true,true,BigInt is not a constructor,ok",
    ),
    // Typed array element loads and stores with a Number: conversions, rounding, bounds, -0 and
    // fractional indices, detached and immutable buffers, BigInt arrays still converting (and throwing)
    (
        "(() => { const c = new Uint8ClampedArray(3), f = new Float32Array(2), u = new Uint16Array(2), i = new Int8Array(1); \
         c[0] = 300; c[1] = 1.5; c[2] = -4; f[0] = 0.1; f[1] = 1e40; u[0] = 65537; u[1] = -1; i[0] = 200; \
         return [c.join(), f[0] === Math.fround(0.1), f[1], u.join(), i[0]].join('|'); })()",
        "255,2,0|true|Infinity|1,65535|-56",
    ),
    (
        "(() => { const t = new Uint8Array(2); t[2] = 7; t[-0] = 5; t[1.5] = 9; t[-1] = 3; \
         return [t.join(), t[2], t[1.5], t[-0], Object.keys(t).join()].map(String).join('|'); })()",
        "5,0|undefined|undefined|5|0,1",
    ),
    (
        "(() => { const b = new ArrayBuffer(4); const t = new Uint8Array(b); t[0] = 1; b.transfer(); t[0] = 2; \
         return [t.length, t[0], b.detached].map(String).join('|'); })()",
        "0|undefined|true",
    ),
    (
        "(() => { const t = new Uint8Array(new ArrayBuffer(2).transferToImmutable()); t[0] = 9; \
         let name; (function () { 'use strict'; try { t[1] = 9; } catch (e) { name = e.name; } })(); \
         return [t.join(), name].join('|'); })()",
        "0,0|TypeError",
    ),
    (
        "(() => { const t = new BigInt64Array(1); let name; try { t[0] = 1; } catch (e) { name = e.name; } t[0] = 5n; \
         return [name, t[0]].map(String).join('|'); })()",
        "TypeError|5",
    ),
];

struct Host {
    inner: DefaultPlatform,
    locale: &'static str,
    time_zone: &'static str,
}

impl Pool for Host {
    fn threads(&self) -> usize {
        self.inner.threads()
    }

    fn run(&self, tasks: Vec<Task<'_>>) {
        self.inner.run(tasks);
    }
}

impl Platform for Host {
    fn now(&self) -> Duration {
        self.inner.now()
    }

    fn wall_clock(&self) -> Duration {
        self.inner.wall_clock()
    }

    fn locale(&self) -> Option<String> {
        Some(self.locale.into())
    }

    fn time_zone(&self) -> Option<String> {
        Some(self.time_zone.into())
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }
}

const INTL_FORMATS: &[(&str, &str)] = &[
    ("new Intl.NumberFormat('en-US').format(1234567.891)", "1,234,567.891"),
    ("new Intl.NumberFormat('de-DE').format(1234567.891)", "1.234.567,891"),
    ("new Intl.NumberFormat('en-IN').format(1234567)", "12,34,567"),
    ("new Intl.NumberFormat('en', { maximumSignificantDigits: 2 }).format(1234)", "1,200"),
    ("new Intl.NumberFormat('en', { minimumFractionDigits: 2 }).format(1.5)", "1.50"),
    ("new Intl.NumberFormat('en', { notation: 'compact' }).format(12345)", "12K"),
    ("new Intl.NumberFormat('en', { notation: 'scientific' }).format(123456)", "1.235E5"),
    ("new Intl.NumberFormat('en', { style: 'percent' }).format(0.256)", "26%"),
    ("new Intl.NumberFormat('en', { signDisplay: 'always' }).format(5)", "+5"),
    ("new Intl.NumberFormat('ar-EG').format(123)", "١٢٣"),
    ("new Intl.NumberFormat('en').formatToParts(-1234.5).map(p => p.type).join()", "minusSign,integer,group,integer,decimal,fraction"),
    ("(1234.5).toLocaleString('en-US')", "1,234.5"),
    ("(12345678901234567890n).toLocaleString('en-US')", "12,345,678,901,234,567,890"),
    ("['b', 'a', 'ä'].sort(new Intl.Collator('de').compare).join()", "a,ä,b"),
    ("['z', 'ä', 'a'].sort(new Intl.Collator('sv').compare).join()", "a,z,ä"),
    ("['a10', 'a9'].sort(new Intl.Collator('en', { numeric: true }).compare).join()", "a9,a10"),
    ("'a'.localeCompare('A', 'en', { sensitivity: 'base' })", "0"),
    ("'I'.toLocaleLowerCase('tr')", "ı"),
    ("'i'.toLocaleUpperCase('tr')", "İ"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC' }).format(Date.UTC(2020, 0, 2))", "1/2/2020"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', dateStyle: 'long' }).format(Date.UTC(2020, 0, 2))", "January 2, 2020"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hour: 'numeric', minute: '2-digit' }).format(Date.UTC(2020, 6, 1, 16, 5))", "12:05 PM"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', hour: 'numeric', hour12: false }).resolvedOptions().hourCycle", "h23"),
    ("new Intl.DateTimeFormat('en', { timeZone: 'asia/kolkata' }).resolvedOptions().timeZone", "Asia/Kolkata"),
    ("new Intl.DateTimeFormat('en', { timeZone: '+05:30' }).resolvedOptions().timeZone", "+05:30"),
    ("Intl.getCanonicalLocales('EN-us')[0]", "en-US"),
    ("Intl.getCanonicalLocales('zh-u-co-pinyin-kn-true')[0]", "zh-u-co-pinyin-kn"),
    (
        "Array.from(new Intl.Segmenter('en', { granularity: 'word' }).segment('v1.2.a:b _.é.c\u{301}.𐐨．x 1．2'), s => s.segment + (s.isWordLike ? '' : '~')).join('|')",
        "v1.2|.~|a|:~|b| ~|_~|.~|é|.~|c\u{301}|.~|𐐨|．~|x| ~|1．2",
    ),
    ("new Intl.PluralRules('en').select(1)", "one"),
    ("new Intl.PluralRules('en', { type: 'ordinal' }).select(22)", "two"),
    ("new Intl.PluralRules('ar').resolvedOptions().pluralCategories.join()", "zero,one,two,few,many,other"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(-1234.5)", "-$1,234.50"),
    ("new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'EUR' }).format(1234.5)", "1.234,50\u{a0}€"),
    ("new Intl.NumberFormat('zh-CN', { style: 'currency', currency: 'CNY' }).format(1234.5)", "¥1,234.50"),
    ("new Intl.NumberFormat('ja-JP', { style: 'currency', currency: 'JPY' }).format(1234)", "￥1,234"),
    ("new Intl.NumberFormat('fr-FR', { style: 'currency', currency: 'CNY' }).format(1)", "1,00\u{a0}CNY"),
    ("new Intl.NumberFormat('de-CH', { style: 'currency', currency: 'EUR' }).format(-1)", "EUR-1.00"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'XYZ' }).format(5)", "XYZ\u{a0}5.00"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD', currencySign: 'accounting' }).format(-5)", "($5.00)"),
    ("new Intl.NumberFormat('en-CA', { style: 'currency', currency: 'USD', currencyDisplay: 'narrowSymbol' }).format(5)", "$5.00"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD', currencyDisplay: 'code' }).format(5)", "USD\u{a0}5.00"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD', currencyDisplay: 'name' }).format(1)", "1.00 US dollars"),
    ("new Intl.NumberFormat('ru-RU', { style: 'currency', currency: 'USD', currencyDisplay: 'name', maximumFractionDigits: 0 }).format(3)", "3 доллара США"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD', notation: 'compact' }).format(1234567)", "$1.2M"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(-Infinity)", "-$∞"),
    (
        "new Intl.NumberFormat('he-IL', { style: 'currency', currency: 'EUR' }).formatToParts(-1.5).map(p => `${p.type}:${p.value}`).join()",
        "literal:\u{200f}\u{200e},minusSign:-,integer:1,decimal:.,fraction:50,literal:\u{a0}\u{200f},currency:€",
    ),
    ("new Intl.NumberFormat('de-DE', { style: 'percent' }).format(-0.5)", "-50\u{a0}%"),
    ("new Intl.NumberFormat('tr-TR', { style: 'percent' }).format(-0.5)", "-%50"),
    ("new Intl.NumberFormat('ar-EG', { style: 'percent' }).format(0.5)", "٥٠٪\u{61c}"),
    ("new Intl.NumberFormat('ar-EG', { notation: 'scientific' }).format(0.0001)", "١أس\u{61c}-٤"),
    ("new Intl.NumberFormat('ru-RU', {}).format(NaN)", "не\u{a0}число"),
    ("new Intl.NumberFormat('en-US', { style: 'unit', unit: 'megabyte' }).format(16)", "16 MB"),
    ("new Intl.NumberFormat('en-US', { style: 'unit', unit: 'celsius' }).formatToParts(16).map(p => `${p.type}:${p.value}`).join()", "integer:16,unit:°C"),
    ("new Intl.NumberFormat('zh-CN', { style: 'unit', unit: 'kilometer-per-hour' }).format(16)", "16 km/h"),
    ("new Intl.NumberFormat('de-DE', { style: 'unit', unit: 'kilobyte-per-second' }).format(16)", "16 kB/s"),
    ("new Intl.NumberFormat('en-US', { style: 'unit', unit: 'acre-per-mile', unitDisplay: 'long' }).format(2)", "2 acres per mile"),
    ("new Intl.NumberFormat('sr-Latn', { style: 'unit', unit: 'hour', unitDisplay: 'long' }).format(1)", "1 sat"),
    ("new Intl.NumberFormat('ar-EG', { style: 'unit', unit: 'hour', unitDisplay: 'long' }).format(1)", "ساعة"),
    ("new Intl.NumberFormat('fr-FR', { style: 'unit', unit: 'percent' }).formatToParts(4).map(p => `${p.type}:${p.value}`).join()", "integer:4,literal:\u{a0},unit:%"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).formatRange(3, 5)", "$3.00 – $5.00"),
    ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).formatRange(3, 3)", "~$3.00"),
    ("new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'EUR' }).formatRangeToParts(3, 5).map(p => `${p.source[0]}:${p.value}`).join()", "s:3,s:,,s:00,s:–,e:5,e:,,e:00,s:\u{a0},s:€"),
    ("new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'EUR' }).formatRange(-3, 5)", "-3,00\u{a0}€ – 5,00\u{a0}€"),
    ("new Intl.NumberFormat('en-US', { notation: 'compact' }).formatRange(1e3, 2e3)", "1K – 2K"),
    ("new Intl.NumberFormat('ru-RU', { style: 'unit', unit: 'kilometer', unitDisplay: 'long' }).formatRange(1, 2)", "1–2 километра"),
    ("new Intl.NumberFormat('zh-TW', {}).formatRange(1, 5)", "1-5"),
    ("new Intl.PluralRules('sr-Latn').select(1)", "one"),
    ("new Intl.DateTimeFormat('en-US', { minute: '2-digit', second: '2-digit', fractionalSecondDigits: 3 }).format(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)))", "04:05.007"),
    ("new Intl.DateTimeFormat('de-DE', { minute: '2-digit' }).format(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)))", "4"),
    ("new Intl.DateTimeFormat('en-US', { timeStyle: 'short' }).format(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)))", "3:04 PM"),
    (
        "new Intl.DateTimeFormat('en-US', { dateStyle: 'medium' }).formatRange(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)), new Date(Date.UTC(2026, 11, 27, 15, 4, 5, 7)))",
        "Dec 24\u{2009}–\u{2009}27, 2026",
    ),
    (
        "new Intl.DateTimeFormat('en-US', { dateStyle: 'medium' }).formatRangeToParts(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)), new Date(Date.UTC(2026, 11, 27, 15, 4, 5, 7))).map(p => `${p.source[0]}:${p.value}`).join()",
        "s:Dec,s: ,s:24,s:\u{2009}–\u{2009},e:27,s:, ,s:2026",
    ),
    ("new Intl.DateTimeFormat('en-US', { dateStyle: 'medium' }).formatRange(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)), new Date(Date.UTC(2026, 11, 24, 16, 4)))", "Dec 24, 2026"),
    ("new Intl.DateTimeFormat('en-US', { timeStyle: 'short' }).formatRange(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)), new Date(Date.UTC(2026, 11, 24, 16, 4)))", "3:04\u{2009}–\u{2009}4:04 PM"),
    (
        "new Intl.DateTimeFormat('en-US', { timeStyle: 'short' }).formatRange(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)), new Date(Date.UTC(2026, 11, 27, 15, 4, 5, 7)))",
        "12/24/2026, 3:04 PM\u{2009}–\u{2009}12/27/2026, 3:04 PM",
    ),
    (
        "new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric' }).formatRange(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)), new Date(Date.UTC(2027, 1, 2, 15, 4)))",
        "Dec 24, 2026\u{2009}–\u{2009}Feb 2, 2027",
    ),
    (
        "new Intl.DateTimeFormat('en-US', { dateStyle: 'long' }).formatRange(new Date(Date.UTC(2026, 11, 24, 15, 4, 5, 7)), new Date(Date.UTC(2027, 1, 2, 15, 4)))",
        "December 24, 2026\u{2009}–\u{2009}February 2, 2027",
    ),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', year: '2-digit', month: '2-digit', day: '2-digit' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "01/05/26"),
    ("new Intl.DateTimeFormat('de', { timeZone: 'UTC', year: '2-digit', month: '2-digit', day: '2-digit' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "05.01.26"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', weekday: 'narrow', month: 'narrow', day: 'numeric' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "M, J 5"),
    (
        "new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))",
        "Jan 5, 03:07 PM",
    ),
    ("new Intl.DateTimeFormat('zh-CN', { timeZone: 'UTC', weekday: 'long', month: 'numeric', day: 'numeric' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "1/5星期一"),
    ("new Intl.DateTimeFormat('ko', { timeZone: 'UTC', dateStyle: 'medium' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "2026. 1. 5."),
    ("new Intl.DateTimeFormat('ko', { timeZone: 'UTC', year: '2-digit', month: 'numeric', day: 'numeric' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "26/1/5"),
    ("new Intl.DateTimeFormat('zh-TW', { timeZone: 'UTC', dateStyle: 'full', timeStyle: 'short' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "2026年1月5日 星期一 下午3:07"),
    ("new Intl.DateTimeFormat('zh-TW', { timeZone: 'UTC', timeStyle: 'short' }).format(new Date(Date.UTC(2026, 0, 5, 19, 7)))", "晚上7:07"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', dateStyle: 'long', timeStyle: 'short' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "January 5, 2026 at 3:07 PM"),
    ("new Intl.DateTimeFormat('en-GB', { timeZone: 'UTC', timeStyle: 'medium', hour12: true }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "03:07:09 pm"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', timeStyle: 'short', hour12: false }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "15:07"),
    ("new Intl.DateTimeFormat('ja', { timeZone: 'UTC', weekday: 'short', hour: 'numeric' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "月 15時"),
    (
        "new Intl.DateTimeFormat('es', { timeZone: 'UTC', weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))",
        "lunes, 5 de enero de 2026",
    ),
    (
        "new Intl.DateTimeFormat('fa', { timeZone: 'UTC', dateStyle: 'long', timeStyle: 'short' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))",
        "\u{6f1}\u{6f5} \u{62f}\u{6cc} \u{6f1}\u{6f4}\u{6f0}\u{6f4} \u{633}\u{627}\u{639}\u{62a} \u{6f1}\u{6f5}:\u{6f0}\u{6f7}",
    ),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', hour: 'numeric', dayPeriod: 'short' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "3 in the afternoon"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', dayPeriod: 'long' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "in the afternoon"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', hour: 'numeric', dayPeriod: 'narrow' }).format(Date.UTC(2026, 0, 5, 12))", "12 n"),
    ("new Intl.DateTimeFormat('zh-CN', { timeZone: 'UTC', calendar: 'chinese', dateStyle: 'long' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "2025乙巳年十一月十七"),
    (
        "new Intl.DateTimeFormat('he', { timeZone: 'UTC', calendar: 'hebrew', dateStyle: 'long' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))",
        "\u{5d8}\u{5f4}\u{5d6} \u{5d1}\u{5d8}\u{5d1}\u{5ea} \u{5ea}\u{5e9}\u{5e4}\u{5f4}\u{5d5}",
    ),
    ("new Intl.DateTimeFormat('ja-JP-u-ca-japanese', { timeZone: 'UTC', dateStyle: 'long' }).format(Date.UTC(2019, 5, 9))", "令和元年6月9日"),
    ("new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', era: 'short', year: 'numeric', month: 'short' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))", "Jan 2026 AD"),
    (
        "new Intl.DateTimeFormat('fr', { timeZone: 'UTC', hour: 'numeric', timeZoneName: 'shortOffset', timeZone: 'America/New_York' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))",
        "10 UTC\u{2212}5",
    ),
    (
        "new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', hour: 'numeric', timeZoneName: 'longGeneric', timeZone: 'Asia/Shanghai' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))",
        "11 PM China Standard Time",
    ),
    (
        "new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', hour: 'numeric', timeZoneName: 'longGeneric', timeZone: 'America/New_York' }).format(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)))",
        "10 AM Eastern Time",
    ),
    (
        "new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', dateStyle: 'long', timeStyle: 'short' }).formatRange(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)), new Date(Date.UTC(2026, 0, 5, 16, 30)))",
        "January 5, 2026, 3:07\u{2009}–\u{2009}4:30 PM",
    ),
    (
        "new Intl.DateTimeFormat('de', { timeZone: 'UTC', dateStyle: 'short', timeStyle: 'medium' }).formatRange(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)), new Date(Date.UTC(2026, 0, 5, 16, 30)))",
        "5.1.26, 15:07:09\u{2009}–\u{2009}16:30:00",
    ),
    (
        "new Intl.DateTimeFormat('de', { timeZone: 'UTC', hour: 'numeric' }).formatRangeToParts(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)), new Date(Date.UTC(2026, 1, 9, 16, 30))).map(p => `${p.source.slice(0, 2)}:${p.value}`).join('|')",
        "st:5|st:.|st:1|st:.|st:2026|st:, |st:15|sh: Uhr\u{2009}–\u{2009}|en:9|en:.|en:2|en:.|en:2026|en:, |en:16|sh: Uhr",
    ),
    (
        "new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', hour: 'numeric', dayPeriod: 'short' }).formatRange(Date.UTC(2026, 0, 5, 9), Date.UTC(2026, 0, 5, 14))",
        "9 in the morning\u{2009}–\u{2009}2 in the afternoon",
    ),
    (
        "new Intl.DateTimeFormat('zh-CN', { timeZone: 'UTC', year: 'numeric', month: 'long', day: 'numeric' }).formatRange(new Date(Date.UTC(2026, 0, 5, 15, 7, 9, 120)), new Date(Date.UTC(2026, 1, 9, 16, 30)))",
        "2026/1/5 – 2026/2/9",
    ),
    ("['resolvedOptions'].map(m => new Intl.DateTimeFormat('en-GB', { hour: 'numeric', dayPeriod: 'short' })[m]().dayPeriod).join()", ""),
    (
        "[1, 2, 3].map(i => new Date(Date.UTC(2026, 0, i, 12)).toLocaleDateString(i === 2 ? 'de' : 'en-US', i === 3 ? { month: 'long', day: 'numeric' } : undefined)).join()",
        "1/1/2026,2.1.2026,January 3",
    ),
    ("(() => { new Date(0).toLocaleDateString(); try { new Date(0).toLocaleDateString('') } catch (e) { return e.name } })()", "RangeError"),
    ("new Intl.DisplayNames('en', { type: 'language' }).of('zh-Hans')", "Simplified Chinese"),
    ("new Intl.DisplayNames('zh', { type: 'language' }).of('zh-Hant-TW')", "中文（繁体，台湾）"),
    ("new Intl.DisplayNames('de', { type: 'currency' }).of('CNY')", "Renminbi Yuan"),
    ("new Intl.DateTimeFormat('en', { timeZone: 'UTC', year: 'numeric' }).format(8.64e15)", "275760"),
    ("[['USD', 'CNY', 'XYZ'].map(c => Intl.supportedValuesOf('currency').includes(c))].join()", "true,true,false"),
    (
        "new Intl.DateTimeFormat('fr-BE', { timeZone: 'UTC', dateStyle: 'long', timeStyle: 'long' }).formatRange(Date.UTC(2026, 0, 5, 15, 7, 9), Date.UTC(2026, 0, 8, 15, 7, 9))",
        "5 janvier 2026 à 15:07:09 TU\u{2009}–\u{2009}8 janvier 2026 à 15:07:09 TU",
    ),
    (
        "new Intl.DateTimeFormat('de', { timeZone: 'UTC', dateStyle: 'full', timeStyle: 'full' }).formatRange(Date.UTC(2026, 0, 5, 15, 7, 9), Date.UTC(2026, 0, 5, 17, 7, 9))",
        "Montag, 5. Januar 2026, 15:07:09 UTC\u{2009}–\u{2009}17:07:09 UTC",
    ),
    (
        "new Intl.DateTimeFormat('es-AR', { timeZone: 'UTC', dateStyle: 'short', timeStyle: 'short' }).formatRange(Date.UTC(2026, 0, 5, 15, 7, 9), Date.UTC(2026, 0, 8, 15, 7, 9))",
        "5/1/26, 15:07 a el 8/1/26, 15:07",
    ),
    (
        "new Intl.DateTimeFormat('zh-Hant-MO', { timeZone: 'UTC', weekday: 'short', month: 'short', day: 'numeric' }).formatRange(Date.UTC(2026, 0, 5, 15, 7, 9), Date.UTC(2026, 0, 8, 15, 7, 9))",
        "5/1（週一） 至 8/1（週四）",
    ),
    (
        "new Intl.DateTimeFormat('fr-CA', { timeZone: 'UTC', hour: 'numeric', dayPeriod: 'long', hour12: true }).formatRange(Date.UTC(2026, 0, 5, 15, 7, 9), Date.UTC(2026, 0, 8, 15, 7, 9))",
        "2026-01-05 3 h après-midi\u{2009}–\u{2009}2026-01-08 3 h après-midi",
    ),
    ("['en-DE', 'ff-Latn-GH', 'fr-CA', 'es', 'bo-IN'].map(l => new Intl.DateTimeFormat(l, { hour: 'numeric' }).resolvedOptions().hourCycle).join()", "h23,h12,h23,h23,h12"),
    ("try { new Intl.NumberFormat('en').formatRange(1, NaN) } catch (e) { `${e.name}: ${e.message}` }", "RangeError: Invalid end : NaN"),
    ("try { new Intl.NumberFormat('en').formatRange(1) } catch (e) { e.name }", "TypeError"),
    ("try { new Intl.DateTimeFormat('en').formatRange(0) } catch (e) { e.name }", "TypeError"),
    ("try { new Intl.DateTimeFormat('en').formatRange(0, NaN) } catch (e) { e.name }", "RangeError"),
];

const INTL_HOST: &[(&str, &str)] = &[
    ("new Intl.NumberFormat().resolvedOptions().locale", "de-DE"),
    ("new Intl.DateTimeFormat().resolvedOptions().timeZone", "Asia/Shanghai"),
    ("(1234.5).toLocaleString()", "1.234,5"),
    ("new Date(0).getHours()", "8"),
    ("new Date(0).getTimezoneOffset()", "-480"),
    ("new Date(1970, 0, 1).getTime()", "-28800000"),
    ("new Date('1970-01-01T00:00').getTime()", "-28800000"),
    ("new Date('1970-01-01').getTime()", "0"),
    ("new Date(0).toLocaleTimeString('en-US')", "8:00:00 AM"),
];

fn outcome<P: Platform>(platform: &P, text: &str) -> String {
    let mut isolate = Isolate::new(platform, CreateParams::default());
    // `J8_JIT=n`: through the JIT with threshold `n`.
    let executor = match std::env::var("J8_JIT").ok().and_then(|n| n.parse::<u32>().ok()) {
        Some(n) => Executor::default().with_tier(j8jit::Jit::from(n)),
        None => Executor::default(),
    };
    let cx = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "semantics.js" });
    isolate.enter(&cx, &executor, |a| match r {
        Ok(g) => {
            let v = a.local(&g);
            String::from(&**a.to_string(v).expect("ToString"))
        }
        Err(Error::Exception) => {
            let v = a.take_exception();
            format!("Uncaught {}", String::from(&**a.to_string(v).expect("ToString")))
        }
        Err(e) => panic!("not a completion: {e}"),
    })
}

fn check<P: Platform>(platform: &P, cases: &[(&str, &str)]) {
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|(text, want)| {
            let got = outcome(platform, text);
            (got != *want).then(|| format!("{text}\n  want: {want}\n  got:  {got}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

fn as_in_v8(script: &str, want: &str) {
    let got = outcome(&DefaultPlatform::default(), script);
    let bad: Vec<_> = got.lines().zip(want.lines()).filter(|(got, want)| got != want).collect();
    assert!(bad.is_empty(), "{bad:#?}");
    assert_eq!(got.lines().count(), want.lines().count());
}

#[test]
fn lone_surrogates_as_in_v8() {
    as_in_v8(include_str!("surrogate_text.js"), include_str!("surrogate_text.expected"));
}

#[test]
fn javascript_semantics() {
    check(&DefaultPlatform::default(), CASES);
}

#[test]
fn abrupt_completions_preserve_exception_precedence() {
    check(&DefaultPlatform::default(), ABRUPT_COMPLETIONS);
}

#[test]
fn typed_arrays_observe_failures_and_resize_at_the_right_time() {
    check(&DefaultPlatform::default(), TYPED_ARRAY_ABRUPT_COMPLETIONS);
}

/// `Iterator.concat`, `zip`, `zipKeyed`, `join` and `includes`; expected as Chrome 159 gives it.
#[test]
fn errors_are_placed_as_in_v8() {
    as_in_v8(include_str!("positions.js"), include_str!("positions.expected"));
}

#[test]
fn private_names_as_in_v8() {
    as_in_v8(include_str!("private_names.js"), include_str!("private_names.expected"));
}

#[test]
fn iterators_over_several_as_in_v8() {
    as_in_v8(include_str!("iterators.js"), include_str!("iterators.expected"));
}

/// Half a surrogate pair is kept by whatever puts strings together: `[...text].join('')` with the halves of an emoji is the emoji.
#[test]
fn intl_formats() {
    check(&Host { inner: DefaultPlatform::default(), locale: "en-US", time_zone: "UTC" }, INTL_FORMATS);
}

#[test]
fn intl_host_locale_and_time_zone() {
    check(&Host { inner: DefaultPlatform::default(), locale: "de-DE", time_zone: "Asia/Shanghai" }, INTL_HOST);
}

/// What people and programs write, `toLocaleString` among them, not only ISO dates.
#[test]
fn dates_are_read_from_many_texts() {
    as_in_v8(include_str!("date_texts.js"), include_str!("date_texts.expected"));
}

/// A language may be five to eight letters long, which no data is for: `default` is what pages write.
#[test]
fn locales_of_long_languages() {
    as_in_v8(include_str!("intl_locales.js"), include_str!("intl_locales.expected"));
}

/// Its functions run often enough for caches to hold what they saw first.
#[test]
fn iteration_and_names_that_are_missing() {
    as_in_v8(include_str!("iteration.js"), include_str!("iteration.expected"));
}

/// `RegExp.$1`, `RegExp.lastMatch` and the like after every way to match.
#[test]
fn what_the_last_match_was() {
    as_in_v8(include_str!("regexp_last.js"), include_str!("regexp_last.expected"));
}

/// What an error says: which expression of the source could not be called, iterated, taken apart or changed.
#[test]
fn messages_as_in_v8() {
    as_in_v8(include_str!("messages.js"), include_str!("messages.expected"));
}

/// An error whose message is the error itself is shown without looking into it for ever.
#[test]
fn an_error_in_its_own_message() {
    let text = "(() => { const e = new Error('x'); e.message = e; try { null[e]; } catch (f) { return f.message; } })()";
    as_in_v8(text, "Cannot read properties of null (reading 'Error: [object Object]')\n");
}

#[test]
fn switches_over_integers() {
    as_in_v8(include_str!("switch.js"), include_str!("switch.expected"));
}

#[test]
fn elements_of_typed_arrays_and_rounding() {
    as_in_v8(include_str!("elements.js"), include_str!("elements.expected"));
}

/// An object a property was deleted from has no shape, and neither has an empty one: what a cache found for the one says nothing of the other.
#[test]
fn caches_tell_an_empty_object_from_one_without_a_shape() {
    let text = "(() => { const get = (o) => o.toString, empty = {}; for (let i = 0; i < 5; i++) get(empty); \
                const o = { a: 1, b: 2 }; delete o.a; o.toString = 1; return get(o); })()";
    as_in_v8(text, "1\n");
}

#[test]
fn random_programs() {
    as_in_v8(include_str!("programs.js"), include_str!("programs.expected"));
}

/// Evaluates `J8_EVAL` and prints the completion: `J8_EVAL='1+1' cargo test --test semantics eval -- --ignored --nocapture`
/// (with `J8_JIT=64`, through the JIT).
#[test]
#[ignore = "a tool, driven by J8_EVAL"]
fn eval() {
    let text = std::env::var("J8_EVAL").unwrap_or_default();
    for t in text.split("\n---\n") {
        println!("{t}\n  => {}", outcome(&DefaultPlatform::default(), t));
    }
}

/// A platform that moves from one zone to another.
struct Traveller {
    inner: DefaultPlatform,
    zones: &'static [Option<&'static str>],
    at: AtomicUsize,
}

impl Traveller {
    fn new(zones: &'static [Option<&'static str>]) -> Self {
        Self { inner: DefaultPlatform::default(), zones, at: AtomicUsize::new(0) }
    }
}

impl Pool for Traveller {
    fn threads(&self) -> usize {
        self.inner.threads()
    }

    fn run(&self, tasks: Vec<Task<'_>>) {
        self.inner.run(tasks);
    }
}

impl Platform for Traveller {
    fn now(&self) -> Duration {
        self.inner.now()
    }

    fn wall_clock(&self) -> Duration {
        self.inner.wall_clock()
    }

    fn time_zone(&self) -> Option<String> {
        self.zones[self.at.load(Ordering::Relaxed)].map(String::from)
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }
}

/// The clocks of New York go forward at 2010-03-14T07:00Z and back at 2010-11-07T06:00Z.
const NEW_YORK: &[(&str, &str)] = &[
    ("new Date(Date.UTC(2010, 2, 14, 6, 59, 59, 999)).getTimezoneOffset()", "300"),
    ("new Date(Date.UTC(2010, 2, 14, 7)).getTimezoneOffset()", "240"),
    ("new Date(Date.UTC(2010, 10, 7, 5, 59, 59, 999)).getTimezoneOffset()", "240"),
    ("new Date(Date.UTC(2010, 10, 7, 6)).getTimezoneOffset()", "300"),
    ("new Date(2010, 2, 14, 1, 59).toISOString()", "2010-03-14T06:59:00.000Z"),
    ("new Date(2010, 2, 14, 3).toISOString()", "2010-03-14T07:00:00.000Z"),
    ("new Date(Date.UTC(2010, 2, 14, 7)).toString()", "Sun Mar 14 2010 03:00:00 GMT-0400 (EDT)"),
    ("new Date(Date.UTC(2010, 10, 7, 6)).toString()", "Sun Nov 07 2010 01:00:00 GMT-0500 (EST)"),
    ("new Date(NaN).getTimezoneOffset()", "NaN"),
];

#[test]
fn local_time_follows_the_clock_changes() {
    check(&Host { inner: DefaultPlatform::default(), locale: "en-US", time_zone: "America/New_York" }, NEW_YORK);
}

/// Names no zone has: the local time is UTC, and `Intl` refuses one that is asked for by name.
#[test]
fn unknown_zones() {
    for time_zone in ["Not/AZone", "../etc/passwd", "", "+25:00"] {
        let platform = Host { inner: DefaultPlatform::default(), locale: "en-US", time_zone };
        check(
            &platform,
            &[
                ("new Date(0).getTimezoneOffset()", "0"),
                ("new Date(0).toString()", "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)"),
                ("new Intl.DateTimeFormat().resolvedOptions().timeZone", "UTC"),
                ("new Intl.DateTimeFormat('en', { timeZone: 'Not/AZone' })", "Uncaught RangeError: Invalid time zone specified: Not/AZone"),
                ("new Intl.DateTimeFormat('en', { timeZone: 'america/NEW_YORK' }).resolvedOptions().timeZone", "America/New_York"),
                ("new Intl.DateTimeFormat('en', { timeZone: 'etc/unknown' }).resolvedOptions().timeZone", "etc/unknown"),
                ("(z => [z.length > 400, z.includes('Asia/Kolkata'), z.includes('Factory'), z.includes('UTC')].join())(Intl.supportedValuesOf('timeZone'))", "true,true,false,true"),
            ],
        );
    }
}

/// One context sees each zone the platform moves to, an unknown one and none among them, and those it comes back to.
#[test]
fn a_context_follows_the_platform_to_another_zone() {
    let platform = Traveller::new(&[Some("Asia/Shanghai"), Some("America/New_York"), Some("Not/AZone"), Some("+05:30"), None]);
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    let text = "[new Date(0).getTimezoneOffset(), new Date(0).getHours(), new Intl.DateTimeFormat().resolvedOptions().timeZone].join()";
    let seen: Vec<String> = [0, 0, 1, 2, 3, 4, 1, 0]
        .into_iter()
        .map(|at| {
            platform.at.store(at, Ordering::Relaxed);
            let g = executor.eval(&mut isolate, &cx, &Source { text, file: "zone.js" }).expect("it runs");
            isolate.enter(&cx, &executor, |a| {
                let v = a.local(&g);
                String::from(&**a.to_string(v).expect("a string"))
            })
        })
        .collect();
    assert_eq!(seen, ["-480,8,Asia/Shanghai", "-480,8,Asia/Shanghai", "300,19,America/New_York", "0,0,UTC", "-330,5,+05:30", "0,0,UTC", "300,19,America/New_York", "-480,8,Asia/Shanghai"]);
}

/// Contexts on many threads, each in a zone of its own, all read the clock at once.
#[test]
fn threads_have_zones_of_their_own() {
    const ZONES: [(&str, &str); 4] = [("Asia/Shanghai", "-480"), ("America/New_York", "300"), ("Asia/Kolkata", "-330"), ("Not/AZone", "0")];
    let text = "(() => { const seen = new Set(); for (let i = 0; i < 2000; i++) seen.add(new Date(i).getTimezoneOffset()); return [...seen].join(); })()";
    std::thread::scope(|s| {
        for (time_zone, want) in ZONES.into_iter().cycle().take(16) {
            s.spawn(move || check(&Host { inner: DefaultPlatform::default(), locale: "en-US", time_zone }, &[(text, want)]));
        }
    });
}
