// The stacks of errors in code that runs often enough to be compiled. Shows each stack that differs, with how often it came; the expectation is V8's.
(() => {
    const shown = [];
    Error.stackTraceLimit = 12;
    const plain = (e) => String(e.stack).split('\n').map((line) => {
        const at = /^ {4}at (?:(.*) )?\(?[^()]*?(\d+:\d+)\)?$/.exec(line);
        if (!at) return /^ {4}at /.test(line) ? undefined : line;
        const name = (at[1] || '').replace(/ \[as [^\]]*\]/, '');
        return `${name.startsWith('new ') ? 'new ' : ''}${name.replace(/^new /, '').replace(/^.*\./, '')}@${at[2]}`;
    }).filter((line) => line !== undefined).join(' ').replace(/ run@.*$/, '');
    const run = (what, f) => {
        const seen = new Map();
        for (let i = 0; i < 400; i++) {
            let got = 'nothing';
            try { const e = f(i); if (e instanceof Error) got = 'made ' + plain(e); } catch (e) { got = plain(e); }
            seen.set(got, (seen.get(got) || 0) + 1);
        }
        for (const [text, n] of seen) shown.push(`${what}: ${n} ${text}`);
    };

    function fails(x) { if (x > 2) throw new Error('boom'); return x; }
    function around(x) { return fails(x) + 1; }
    run('thrown in a function that is called', function one(i) { return around(i % 5) * 2; });

    function deep(o) { return o.a.b.c; }
    function middle(o) { let s = 0; for (let i = 0; i < 3; i++) s += i; return deep(o) + s; }
    run('a property of null', function two(i) { return middle(i % 7 ? { a: { b: { c: 1 } } } : { a: null }); });

    function calls(x) { return x.q(); }
    run('what is no function', function three(i) { return calls(i % 3 ? { q() { return 1; } } : {}); });
    run('a variable that is no function', function three(i) { const f = i % 3 ? () => 1 : undefined; return f(i) + 1; });

    function constructs(C) { return new C(1); }
    class Base { constructor(x) { if (x !== 1) throw new Error('x'); this.x = x; } check() { return fails(this.x + 2); } get bad() { return this.check(); } set bad(v) { this.check(v); } }
    class Derived extends Base { constructor(x) { super(x + (Derived.more ? 1 : 0)); } get bad() { return super.bad; } }
    run('a constructor', function four(i) { Derived.more = i % 4 === 0; return constructs(Derived); });
    run('what is no constructor', function four(i) { return constructs(i % 4 ? Base : { a: 1 }); });
    const bases = { null: null, object: { a: 1 }, array: [1], arrow: () => 1, native: parseInt, async: async function foo() {} };
    for (const k in bases) {
        class Implicit extends Base {}
        class Explicit extends Base { constructor() { super(1 + 1); } check() { return this.x; } }
        Object.setPrototypeOf(Implicit, bases[k]);
        Object.setPrototypeOf(Explicit, bases[k]);
        run(`a class over ${k}`, function four() { return new Implicit(1); });
        run(`a class over ${k} that says so`, function four() { return new Explicit(1); });
    }
    run('a class without a name', function four() { return new (class extends null {})(); });
    run('super within an arrow', function four() { return new (class extends Base { constructor() { const f = () => super(1); f(); f(); } })(); });
    run('super twice', function four() { return new (class Twice extends Base { constructor() { super(1); super(1); } })(); });
    run('a method', function five() { return new Base(1).check(); });
    run('a getter', function five() { return new Base(1).bad + 1; });
    run('a getter of a base', function five() { return new Derived(1).bad + 1; });
    run('a setter', function five(i) { const o = new Base(1); o.bad = i; return o; });

    run('what a native calls', function six() { return [3, 1, 2].map((x) => new Error('in ' + x))[1]; });
    run('a comparison', function six() { return [3, 1, 2].sort(function compare(a, b) { return around(5) + a - b; }); });
    function replaces(text) { return text.replace(/b/g, function found(m) { return calls(m); }); }
    run('a replacement', function seven() { return replaces('abcb'); });

    function loops(n) { let s = 0; for (let i = 0; i < n; i++) { s += i; if (i === 150) return new Error('at ' + s); } return s; }
    run('a loop', function eight(i) { return loops(i % 2 ? 200 : 100); });
    function catches(x) { try { return fails(x); } catch (e) { e.again = 1; throw e; } finally { shown.length += 0; } }
    run('caught and thrown again', function nine() { return catches(3); });
    function wraps(x) { try { return fails(x); } catch (e) { throw new TypeError('not ' + e.message); } }
    run('another is thrown', function nine() { return wraps(3); });

    function down(n) { return n ? down(n - 1) + 1 : fails(9); }
    run('a recursion', function ten() { return down(4); });
    run('a recursion that is deeper than is shown', function ten() { return down(30); });
    function ping(n) { return n ? pong(n - 1) : new Error('end'); }
    function pong(n) { return n ? ping(n - 1) : new Error('odd'); }
    run('two that call each other', function ten(i) { return ping(3 + i % 2); });

    function spreads(f, list) { return f(...list); }
    run('spread', function eleven(i) { return spreads(around, i % 3 ? [1] : null); });
    run('spread into what throws', function eleven() { return spreads(around, [3]); });
    function many(a, b, c, d, e, f) { return fails(a + b + c + d + e + f); }
    run('more arguments than registers', function twelve() { return many(1, 2, 3, 4, 5, 6) + 1; });
    run('apply', function twelve() { return around.apply(null, [3]); });
    run('bind', function twelve() { return around.bind(null, 3)(); });

    function reads(name) { return name === 0 ? missing : 1; }
    run('a global there is not', function thirteen(i) { return reads(i % 2); });
    function early(x) { if (x) return function reads() { return later; }; let later = 1; return later; }
    run('a variable before its declaration', function thirteen() { return early(1)(); });
    function converts(x) { return x + 1; }
    run('a conversion', function fourteen(i) { return converts(i % 9 ? i : { valueOf() { return fails(4); } }); });
    run('a symbol', function fourteen(i) { return converts(i % 9 ? i : Symbol('s')); });
    run('a key', function fourteen(i) { const o = i % 9 ? [1, 2] : undefined, k = i % 2; return o[k]; });
    run('a store', function fourteen(i) { 'use strict'; const o = i % 9 ? {} : Object.freeze({ k: 1 }); o.k = i; return o; });
    function parts({ a, b: [c] }) { return a + c; }
    run('taken apart', function fifteen(i) { return parts(i % 5 ? { a: 1, b: [2] } : i % 2 ? undefined : { b: 1 }); });
    function* gives(n) { for (let i = 0; i < n; i++) yield fails(i); }
    run('a generator', function sixteen() { let s = 0; const g = gives(5); for (let i = 0; i < 5; i++) s += g.next().value; return s; });
    function closes(n) { return () => () => fails(n); }
    run('a function in a function', function seventeen() { return closes(3)()(); });
    run('JSON', function eighteen() { return JSON.stringify({ toJSON() { return around(3); } }); });
    function captured() { const o = {}; Error.captureStackTrace(o, captured); return Object.assign(new Error('x'), { stack: 'Error: x' + o.stack.slice(5) }); }
    run('captureStackTrace', function nineteen() { return captured(); });
    function other() { const o = {}; Error.captureStackTrace(o, down); return Object.assign(new Error('x'), { stack: String(o.stack.split('\n').length) }); }
    run('captureStackTrace of what does not run', function nineteen() { return other(); });
    function within(n) { if (n) return within(n - 1); const o = {}; Error.captureStackTrace(o, within); return Object.assign(new Error('x'), { stack: 'Error: x' + o.stack.slice(5) }); }
    run('captureStackTrace in a recursion', function nineteen() { return within(3); });
    function makes(n) { const list = []; for (let i = 0; i < n; i++) list.push({ i, s: 's' + i }); return list; }
    run('with what is collected', function twenty(i) { const kept = makes(50); const e = down(0 * i + 1 && 0 ? 1 : 0); return kept && e; });
    return shown.join('\n');
})()
