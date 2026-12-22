use j8executor::Executor;
use j8platform::DefaultPlatform;

j8::runtime! {
    JsonRt {}
}

struct Case {
    script: &'static str,
    expect: &'static str,
}

const CASES: &[Case] = &[
    Case { script: "JSON.stringify({})", expect: "{}" },
    Case { script: "JSON.stringify([])", expect: "[]" },
    Case { script: "JSON.stringify('')", expect: "\"\"" },
    Case { script: "JSON.stringify('a'.repeat(80))", expect: "\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"" },
    Case { script: r#"(() => { const value = 'prefix with é and 🙂 before escapes\n\t"\\ trailing'; return JSON.parse(JSON.stringify(value)) === value; })()"#, expect: "true" },
    Case { script: "JSON.stringify({'': 1})", expect: "{\"\":1}" },
    Case { script: r"JSON.stringify('\u0000\u0008\u000c\n\r\t\u001f\u007f')", expect: "\"\\u0000\\b\\f\\n\\r\\t\\u001f\u{7f}\"" },
    Case { script: r"JSON.stringify('\u2028\u2029é')", expect: "\"\u{2028}\u{2029}é\"" },
    Case {
        script: r#"JSON.stringify({'"': '"', '\\': '\\', '\u0008': '\u0008', '\n': '\n', '\u0001': '\u0001', '\u007f': '\u007f', '\u2028': '\u2028'})"#,
        expect: "{\"\\\"\":\"\\\"\",\"\\\\\":\"\\\\\",\"\\b\":\"\\b\",\"\\n\":\"\\n\",\"\\u0001\":\"\\u0001\",\"\u{7f}\":\"\u{7f}\",\"\u{2028}\":\"\u{2028}\"}",
    },
    Case { script: r#"JSON.stringify([{'"':1,'\n':2},{'"':3,'\n':4}])"#, expect: "[{\"\\\"\":1,\"\\n\":2},{\"\\\"\":3,\"\\n\":4}]" },
    Case {
        script: "JSON.stringify([0,-0,1,-1,9007199254740991,-9007199254740991,9007199254740992,9007199254740993,1e21,1e-7,0.1,123456789012,NaN,Infinity,-Infinity])",
        expect: "[0,0,1,-1,9007199254740991,-9007199254740991,9007199254740992,9007199254740992,1e+21,1e-7,0.1,123456789012,null,null,null]",
    },
    Case { script: "JSON.stringify({n:0,z:-0,f:0.1,e:1e21,s:1e-7,b:123456789012})", expect: "{\"n\":0,\"z\":0,\"f\":0.1,\"e\":1e+21,\"s\":1e-7,\"b\":123456789012}" },
    Case { script: "JSON.stringify({a:1,2:2,b:3,10:4,'01':5,'1':6})", expect: "{\"1\":6,\"2\":2,\"10\":4,\"a\":1,\"b\":3,\"01\":5}" },
    Case { script: "JSON.stringify({10:1,2:2,a:3})", expect: "{\"2\":2,\"10\":1,\"a\":3}" },
    Case { script: "JSON.stringify({a:1,[Symbol('s')]:2,b:3})", expect: "{\"a\":1,\"b\":3}" },
    Case { script: "(() => { const o = {a:1}; Object.defineProperty(o, 'b', {value:2, enumerable:false}); o.c = 3; return JSON.stringify(o); })()", expect: "{\"a\":1,\"c\":3}" },
    Case { script: "JSON.stringify(Object.assign(Object.create(null), {a:1, b:2}))", expect: "{\"a\":1,\"b\":2}" },
    Case { script: "JSON.stringify([1,,3])", expect: "[1,null,3]" },
    Case { script: "JSON.stringify([undefined, function(){}, 1, Symbol('s')])", expect: "[null,null,1,null]" },
    Case { script: "JSON.stringify({a:undefined, b:function(){}, c:1, d:Symbol('s')})", expect: "{\"c\":1}" },
    Case { script: "JSON.stringify([true, false, null])", expect: "[true,false,null]" },
    Case { script: "(() => { const a = [1,2]; a.extra = 3; a.foo = 'z'; return JSON.stringify(a); })()", expect: "[1,2]" },
    Case { script: "JSON.stringify([[], {a:[1]}], null, 0)", expect: "[[],{\"a\":[1]}]" },
    Case { script: "JSON.stringify({a:{}, b:[], c:{d:[]}}, null, 2)", expect: "{\n  \"a\": {},\n  \"b\": [],\n  \"c\": {\n    \"d\": []\n  }\n}" },
    Case { script: "JSON.stringify({a:1, b:[2]}, null, 2)", expect: "{\n  \"a\": 1,\n  \"b\": [\n    2\n  ]\n}" },
    Case { script: "JSON.stringify({a:1}, null, '\\t')", expect: "{\n\t\"a\": 1\n}" },
    Case { script: "JSON.stringify({a:1}, null, 100)", expect: "{\n          \"a\": 1\n}" },
    Case { script: "JSON.stringify({a:1}, null, 0)", expect: "{\"a\":1}" },
    Case { script: "JSON.stringify({a:1}, null, -5)", expect: "{\"a\":1}" },
    Case { script: "JSON.stringify({a:1}, null, 2.9)", expect: "{\n  \"a\": 1\n}" },
    Case { script: "JSON.stringify({a:1}, null, '1234567890XYZ')", expect: "{\n1234567890\"a\": 1\n}" },
    Case { script: "JSON.stringify({a:[]}, null, '')", expect: "{\"a\":[]}" },
    Case { script: "JSON.stringify([[], {}], null, 1)", expect: "[\n [],\n {}\n]" },
    Case {
        script: "(() => { const holder = {a:1, b:2}; const seen = []; const s = JSON.stringify(holder, function(k, v) { seen.push(k + (this === holder ? '=H' : '=W')); return v; }); return s + '|' + seen.join(','); })()",
        expect: "{\"a\":1,\"b\":2}|=W,a=H,b=H",
    },
    Case { script: "JSON.stringify({a:1, b:2, c:3, 1:4, '01':5}, ['b', 'a', 'b', 1, '1', 1.5, true, '01'])", expect: "{\"b\":2,\"a\":1,\"1\":4,\"01\":5}" },
    Case { script: "JSON.stringify([1,2,3], ['0'])", expect: "[1,2,3]" },
    Case {
        script: "(() => { const o = {a:1, b:2, c:3}; Object.defineProperty(o, 'a', {enumerable:true, configurable:true, get() { delete o.b; o.d = 4; return 1; }}); return JSON.stringify(o); })()",
        expect: "{\"a\":1,\"c\":3}",
    },
    Case {
        script: "(() => { const o = {a:1, b:{c:1}}; Object.defineProperty(o, 'a', {enumerable:true, configurable:true, get() { Object.prototype.toJSON = function() { return 5; }; return 1; }}); let r; try { r = JSON.stringify([o, {d:2}]); } finally { delete Object.prototype.toJSON; } return r; })()",
        expect: "[{\"a\":1,\"b\":5},5]",
    },
    Case { script: "JSON.stringify({toJSON(){ return {a:1}; }, b:2})", expect: "{\"a\":1}" },
    Case { script: "(() => { const p = {toJSON(){ return 7; }}; return JSON.stringify(Object.create(p, {a:{value:1, enumerable:true}})); })()", expect: "7" },
    Case { script: "(() => { const a = [1,2]; a.toJSON = () => 'Z'; return JSON.stringify(a); })()", expect: "\"Z\"" },
    Case {
        script: "(() => { Array.prototype.toJSON = function(){ return this.length; }; let r; try { r = JSON.stringify([1,2,3]); } finally { delete Array.prototype.toJSON; } return r; })()",
        expect: "3",
    },
    Case {
        script: "(() => { const o = {a:1,b:2,c:3,d:4,e:5,f:6,g:7,h:8,i:9}; delete o.a; delete o.c; delete o.e; delete o.g; delete o.i; o.z = 1; return JSON.stringify(o); })()",
        expect: "{\"b\":2,\"d\":4,\"f\":6,\"h\":8,\"z\":1}",
    },
    Case {
        script: "(() => { const a = [1,2,3,4]; Object.defineProperty(a, '0', {enumerable:true, configurable:true, get(){ a.length = 2; return 9; }}); return JSON.stringify(a); })()",
        expect: "[9,2,null,null]",
    },
    Case {
        script: "(() => { const o = {}; o.self = o; try { JSON.stringify(o); return 'no'; } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "TypeError: Converting circular structure to JSON",
    },
    Case {
        script: "(() => { const a = []; a.push(a); try { JSON.stringify(a); return 'no'; } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "TypeError: Converting circular structure to JSON",
    },
    Case { script: "(() => { try { return JSON.stringify(1n); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "TypeError: Do not know how to serialize a BigInt" },
    Case { script: "(() => { try { return JSON.stringify({a:1n}); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "TypeError: Do not know how to serialize a BigInt" },
    Case { script: "(() => { try { return JSON.stringify([1n]); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "TypeError: Do not know how to serialize a BigInt" },
    Case { script: "JSON.stringify(new Date(0))", expect: "\"1970-01-01T00:00:00.000Z\"" },
    Case { script: "JSON.stringify(new Date(NaN))", expect: "null" },
    Case { script: "(JSON.stringify(undefined) === undefined && JSON.stringify(function(){}) === undefined && JSON.stringify(Symbol()) === undefined) ? 'skip-root' : 'bad'", expect: "skip-root" },
    Case {
        script: "(() => { const calls = []; const p = new Proxy({a:1, b:2}, { get(t, k, r) { calls.push('get:' + String(k)); return Reflect.get(t, k, r); }, ownKeys(t) { calls.push('keys'); return Reflect.ownKeys(t); } }); return JSON.stringify(p) + '|' + calls.join(','); })()",
        expect: "{\"a\":1,\"b\":2}|get:toJSON,keys,get:a,get:b",
    },
    Case { script: "JSON.stringify(JSON.parse('{\"a\":[1,{\"b\":\"c\"}],\"d\":true}'))", expect: "{\"a\":[1,{\"b\":\"c\"}],\"d\":true}" },
    Case { script: "(() => { const o = JSON.parse('{\"a\":1,\"b\":2,\"a\":3}'); return JSON.stringify(o) + '|' + Object.keys(o).join(','); })()", expect: "{\"a\":3,\"b\":2}|a,b" },
    Case {
        script: "(() => { const o = JSON.parse('{\"__proto__\":{\"admin\":true},\"a\":1}'); return JSON.stringify(o) + '|' + (Object.getPrototypeOf(o) === Object.prototype) + '|' + String(o.admin) + '|' + Object.prototype.hasOwnProperty.call(o, '__proto__') + '|' + Object.keys(o).join(','); })()",
        expect: "{\"__proto__\":{\"admin\":true},\"a\":1}|true|undefined|true|__proto__,a",
    },
    Case {
        script: "(() => { const o = JSON.parse('{\"1\":\"a\",\"0\":\"b\",\"2\":\"c\",\"01\":\"d\"}'); return JSON.stringify(o) + '|' + Object.keys(o).join(','); })()",
        expect: "{\"0\":\"b\",\"1\":\"a\",\"2\":\"c\",\"01\":\"d\"}|0,1,2,01",
    },
    Case {
        script: "(() => { const a = JSON.parse('-0'); const b = JSON.parse('-0.0'); const c = JSON.parse('0'); return (Object.is(a, -0) && Object.is(b, -0) && Object.is(c, 0) && JSON.stringify(a) === '0') ? 'zeros' : 'bad-zeros'; })()",
        expect: "zeros",
    },
    Case {
        script: "JSON.stringify(JSON.parse('[0,-0,1E5,1e-5,1e21,0.1,123456789012,999999999999999,9007199254740991,9007199254740993,12345678901234567890]'))",
        expect: "[0,0,100000,0.00001,1e+21,0.1,123456789012,999999999999999,9007199254740991,9007199254740992,12345678901234567000]",
    },
    Case { script: r#"JSON.stringify(JSON.parse('"\\"\\\\\\/\\b\\f\\n\\r\\t\\u0041\\uD83D\\uDE00"'))"#, expect: "\"\\\"\\\\/\\b\\f\\n\\r\\tA😀\"" },
    Case { script: r#"JSON.stringify(JSON.parse('"\\uD800"'))"#, expect: "\"\u{FFFD}\"" },
    Case {
        script: "(() => { const o = JSON.parse('{\"a\":1,\"b\":2,\"c\":{\"d\":4,\"e\":5}}', function(k, v) { if (k === 'b') return undefined; if (k === 'd') return 9; if (k === 'e') return undefined; return v; }); return JSON.stringify(o) + '|' + Object.keys(o.c).join(','); })()",
        expect: "{\"a\":1,\"c\":{\"d\":9}}|d",
    },
    Case {
        script: "(() => { let s = ''; for (let i = 0; i < 9; i++) s += JSON.stringify(JSON.parse('{\"k' + i + '\":' + i + ',\"z\":1}')); return s + '|' + JSON.stringify(JSON.parse('{\"k0\":0,\"z\":1}')); })()",
        expect: "{\"k0\":0,\"z\":1}{\"k1\":1,\"z\":1}{\"k2\":2,\"z\":1}{\"k3\":3,\"z\":1}{\"k4\":4,\"z\":1}{\"k5\":5,\"z\":1}{\"k6\":6,\"z\":1}{\"k7\":7,\"z\":1}{\"k8\":8,\"z\":1}|{\"k0\":0,\"z\":1}",
    },
    Case {
        script: "(() => { let ok = true; for (let i = 0; i < 40; i++) { const o = JSON.parse('{\"id\":' + i + ',\"name\":\"n\",\"tags\":[\"a\",\"b\",\"c\"],\"nested\":{\"v\":' + i + '}}'); ok = ok && o.id === i && o.name === 'n' && o.tags.join() === 'a,b,c' && o.nested.v === i && Object.keys(o).join() === 'id,name,tags,nested'; } return ok ? 'repeat' : 'bad-repeat'; })()",
        expect: "repeat",
    },
    Case { script: "(() => { const a = []; for (let i = 0; i < 100; i++) a.push(i); return JSON.stringify(a) === '[' + a.join(',') + ']' ? 'small-numbers' : 'bad'; })()", expect: "small-numbers" },
    Case {
        script: "(() => { const a = []; for (let i = 0; i < 100; i++) a.push('s' + i); return JSON.stringify(a) === '[' + a.map(x => '\"' + x + '\"').join(',') + ']' ? 'small-strings' : 'bad'; })()",
        expect: "small-strings",
    },
    Case { script: "(() => { const a = []; for (let i = 0; i < 100000; i++) a.push(i); return JSON.stringify(a) === '[' + a.join(',') + ']' ? 'numbers' : 'bad-numbers'; })()", expect: "numbers" },
    Case {
        script: "(() => { const a = []; for (let i = 0; i < 100000; i++) a.push('s' + i); return JSON.stringify(a) === '[' + a.map(x => '\"' + x + '\"').join(',') + ']' ? 'strings' : 'bad-strings'; })()",
        expect: "strings",
    },
    Case { script: "(() => { const a = [1]; a[3] = 4; return JSON.stringify(a); })()", expect: "[1,null,null,4]" },
    Case { script: "JSON.parse('   1  ')", expect: "1" },
    Case { script: "JSON.parse('true')", expect: "true" },
    Case { script: "JSON.parse('false')", expect: "false" },
    Case { script: "JSON.parse('null')", expect: "null" },
    Case {
        script: "(() => { try { JSON.parse(''); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected end of JSON input in JSON at position 0 (expected a value)",
    },
    Case {
        script: "(() => { try { JSON.parse('1 2'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected token '2' in JSON at position 2 (unexpected trailing input)",
    },
    Case { script: "(() => { try { JSON.parse('[1,]'); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "SyntaxError: Unexpected token ']' in JSON at position 3 (expected a value)" },
    Case {
        script: "(() => { try { JSON.parse('{\"a\":1,}'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected token '}' in JSON at position 7 (expected a property name)",
    },
    Case { script: "(() => { try { JSON.parse('{\"a\" 1}'); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "SyntaxError: Unexpected token '1' in JSON at position 5 (expected ':')" },
    Case {
        script: "(() => { try { JSON.parse('{a:1}'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected token 'a' in JSON at position 1 (expected a property name)",
    },
    Case { script: "(() => { try { JSON.parse('-'); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "SyntaxError: Unexpected end of JSON input in JSON at position 1 (bad number)" },
    Case {
        script: "(() => { try { JSON.parse('01'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected token '1' in JSON at position 1 (unexpected trailing input)",
    },
    Case { script: "(() => { try { JSON.parse('1.'); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "SyntaxError: Unexpected end of JSON input in JSON at position 2 (bad number)" },
    Case { script: "(() => { try { JSON.parse('1e'); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "SyntaxError: Unexpected end of JSON input in JSON at position 2 (bad number)" },
    Case { script: "(() => { try { JSON.parse('1e+'); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "SyntaxError: Unexpected end of JSON input in JSON at position 3 (bad number)" },
    Case {
        script: "(() => { try { JSON.parse('\"hi'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected end of JSON input in JSON at position 3 (unterminated string)",
    },
    Case {
        script: "(() => { try { JSON.parse('\"' + '\\u0001' + '\"'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected token '\u{1}' in JSON at position 1 (bad control character in string)",
    },
    Case { script: "(() => { try { JSON.parse('\"\\\\q\"'); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "SyntaxError: Unexpected token 'q' in JSON at position 2 (bad escape)" },
    Case {
        script: "(() => { try { JSON.parse('\"\\\\u12\"'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected token '1' in JSON at position 3 (bad \\u escape)",
    },
    Case {
        script: "(() => { try { JSON.parse('\"\\\\uXXXX\"'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected token 'X' in JSON at position 3 (bad \\u escape)",
    },
    Case {
        script: "(() => { try { JSON.parse('['); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected end of JSON input in JSON at position 1 (expected a value)",
    },
    Case {
        script: "(() => { try { JSON.parse('{'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected end of JSON input in JSON at position 1 (expected a property name)",
    },
    Case {
        script: "(() => { try { JSON.parse('[1,2'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected end of JSON input in JSON at position 4 (expected ',' or ']')",
    },
    Case {
        script: "(() => { try { JSON.parse('{\"a\":1'); } catch (e) { return e.name + ': ' + e.message; } })()",
        expect: "SyntaxError: Unexpected end of JSON input in JSON at position 6 (expected ',' or '}')",
    },
    Case { script: "(() => { try { JSON.parse(\"'\"); } catch (e) { return e.name + ': ' + e.message; } })()", expect: "SyntaxError: Unexpected token ''' in JSON at position 0 (expected a value)" },
    Case {
        script: r#"(() => { const vs = ['plain', 'a\nb', 'long run before the escape é 🙂 here\t and after it "quoted" \\ done', 'x', '\n', '\u2028\u0000\u001f', 'é\nü\n漢字\n🙂', '"', 'tail\\']; const s = JSON.stringify(vs); const back = JSON.parse(s); return back.length === vs.length && back.every((v, i) => v === vs[i]) ? 'escaped-runs' : 'bad:' + JSON.stringify(back); })()"#,
        expect: "escaped-runs",
    },
    Case {
        script: r#"JSON.stringify(JSON.parse('["ab\\u0041cd\\uD83D\\uDE00ef\\ngh", "\\u00e9\\u00e9x", "\\uD83Dz", "\\uDE00\\u0041", "q\\u0041\\n\\u0042r"]'))"#,
        expect: "[\"abAcd😀ef\\ngh\",\"ééx\",\"\u{FFFD}z\",\"\u{FFFD}A\",\"qA\\nBr\"]",
    },
    Case {
        script: r#"(() => { const o = JSON.parse('{"k\\ney":"v\\talue","plain":"p","k\\ney2":"long \\" value"}'); return Object.keys(o).join('|') + '/' + Object.values(o).join('|'); })()"#,
        expect: "k\ney|plain|k\ney2/v\talue|p|long \" value",
    },
    Case {
        script: r#"(() => { try { JSON.parse('"abc\\ndef' + '\u0001' + '"'); } catch (e) { return e.name + ': ' + e.message; } })()"#,
        expect: "SyntaxError: Unexpected token '\u{1}' in JSON at position 9 (bad control character in string)",
    },
    Case {
        script: r#"(() => { try { JSON.parse('"abc\\ndef'); } catch (e) { return e.name + ': ' + e.message; } })()"#,
        expect: "SyntaxError: Unexpected end of JSON input in JSON at position 9 (unterminated string)",
    },
    Case {
        script: "(() => { const r = []; for (const s of ['tru', 'nul', 'fals', 'True', 'nulll']) { try { JSON.parse(s); r.push('ok'); } catch (e) { r.push(e.message); } } return r.join('|'); })()",
        expect: "Unexpected token 't' in JSON at position 0 (expected a value)|Unexpected token 'n' in JSON at position 0 (expected a value)|Unexpected token 'f' in JSON at position 0 (expected a value)|Unexpected token 'T' in JSON at position 0 (expected a value)|Unexpected token 'l' in JSON at position 4 (unexpected trailing input)",
    },
    Case {
        script: "(() => { const xs = ['0.1', '1.25', '-1.25', '0.0', '-0.0', '0e5', '-0e-5', '1e22', '1e23', '-1e-22', '1e-23', '123456789012345.6', '12345678901234.56', '1234567890123456.7', '0.000001', '0.1e1', '1.5e300', '1.7976931348623157e308', '1.8e308', '-1.8e308', '5e-324', '2e-324', '2.2250738585072014e-308', '1e-400', '9007199254740993', '9007199254740993.0', '123456789012345678901234567890', '0.30000000000000004', '428.42857142857144', '-428.42857142857144', '3.141592653589793', '100E-2', '1E+2', '1e0', '1e-0', '999999999999999.9', '99999999999999.99', '4.35', '0.000123456789012345', '1e00000000000000000022', '1.0000000000000000000000001', '00.5'.slice(1)]; for (let i = 0; i < 3000; i++) { xs.push(String(i * 1.25), String(i / 7), String(-i / 9), (i % 997) + '.' + (i * 7919 % 100000) + 'e' + ((i % 61) - 30)); } const bad = xs.filter(s => { const a = JSON.parse(s), b = Number(s); return !(Object.is(a, b)); }); return bad.length ? 'mismatch:' + bad.slice(0, 5).join(',') : 'numbers-agree'; })()",
        expect: "numbers-agree",
    },
    // Whatever is no plain object or array; what is expected is what V8 writes
    Case {
        script: r#"JSON.stringify([Object(1), Object('ab'), Object(true), Object(false), new Number(1.5), new String('x'), new Boolean(false), new Number(NaN), Object(Symbol())])"#,
        expect: r#"[1,"ab",true,false,1.5,"x",false,null,{}]"#,
    },
    Case {
        script: r#"(() => { const r = []; for (const v of [Object(1n), [Object(1n)], { a: Object(1n) }]) try { r.push(JSON.stringify(v)); } catch (e) { r.push(e.name); } return r.join(); })()"#,
        expect: r#"TypeError,TypeError,TypeError"#,
    },
    Case {
        script: r#"(() => { const n = new Number(1), s = new String('a'), b = new Boolean(true); n.valueOf = () => 7; s.toString = () => 'changed'; b.valueOf = () => false; return JSON.stringify({ n, s, b, root: [n, s, b] }); })()"#,
        expect: r#"{"n":7,"s":"changed","b":true,"root":[7,"changed",true]}"#,
    },
    Case { script: r#"JSON.stringify(new String('q"')) + JSON.stringify(new Number(-0)) + JSON.stringify(new Boolean(true))"#, expect: r#""q\""0true"# },
    Case {
        script: r#"JSON.stringify([new Uint8Array([1, 2]), new Float64Array([0.5, NaN]), new BigInt64Array(0), new DataView(new ArrayBuffer(2)), new ArrayBuffer(2)])"#,
        expect: r#"[{"0":1,"1":2},{"0":0.5,"1":null},{},{},{}]"#,
    },
    Case {
        script: r#"JSON.stringify(Object.assign(new Uint8Array([1, 2]), { x: 3 }), null, 1)"#,
        expect: r#"{
 "0": 1,
 "1": 2,
 "x": 3
}"#,
    },
    Case {
        script: r#"JSON.stringify([new Map([[1, 2]]), new Set([1]), new WeakMap(), /x/g, Object.assign(new Map(), { x: 1, 0: 2 }), new Error('m'), Promise.resolve(1)])"#,
        expect: r#"[{},{},{},{},{"0":2,"x":1},{},{}]"#,
    },
    Case { script: r#"(() => { const f = function () { return JSON.stringify(arguments); }; return f(1, 'a') + f(); })()"#, expect: r#"{"0":1,"1":"a"}{}"# },
    Case {
        script: r#"(() => { const calls = []; const p = new Proxy({ b: 1, 2: 2, h: 3 }, { get(t, k) { calls.push('get ' + String(k)); return t[k]; }, ownKeys(t) { calls.push('keys'); return Reflect.ownKeys(t); }, getOwnPropertyDescriptor(t, k) { calls.push('own ' + String(k)); const d = Reflect.getOwnPropertyDescriptor(t, k); if (k === 'h') return undefined; return d; } }); try { return JSON.stringify(p) + calls.join(); } catch (e) { return e.name; } })()"#,
        expect: r#"{"2":2,"b":1}get toJSON,keys,own 2,own b,own h,get 2,get b"#,
    },
    Case { script: r#"JSON.stringify([new Proxy([1, [2], {}], {}), new Proxy({ a: 1 }, {}), new Proxy(function () {}, {})])"#, expect: r#"[[1,[2],{}],{"a":1},null]"# },
    Case { script: r#"(() => { const { proxy, revoke } = Proxy.revocable([], {}); revoke(); try { return JSON.stringify(proxy); } catch (e) { return e.name; } })()"#, expect: r#"TypeError"# },
    Case {
        script: r#"JSON.stringify({ toJSON(k) { return [k, typeof this.toJSON]; } }) + JSON.stringify({ a: { toJSON: k => k + '!' }, b: { toJSON: 1 }, c: [{ toJSON: k => k }] })"#,
        expect: r#"["","function"]{"a":"a!","b":{"toJSON":1},"c":["0"]}"#,
    },
    Case {
        script: r#"(() => { const save = Object.getOwnPropertyDescriptor(BigInt.prototype, 'toJSON'); BigInt.prototype.toJSON = function () { return this.toString() + typeof this; }; try { return JSON.stringify([1n, { a: 2n }, Object(3n)]); } finally { delete BigInt.prototype.toJSON; } })()"#,
        expect: r#"["1object",{"a":"2object"},"3object"]"#,
    },
    Case { script: r#"(() => { Number.prototype.toJSON = () => 'no'; try { return JSON.stringify([1, new Number(1)]); } finally { delete Number.prototype.toJSON; } })()"#, expect: r#"[1,"no"]"# },
    Case { script: r#"JSON.stringify({ [Symbol('s')]: 1, b: 1, 1: 1, [Symbol.iterator]: 1, 0: [] })"#, expect: r#"{"0":[],"1":1,"b":1}"# },
    Case {
        script: r#"JSON.stringify([[], [[]], [[1, [2, [3]]], { a: [{ b: [] }] }], [,], [undefined, () => 1]], null, 2)"#,
        expect: r#"[
  [],
  [
    []
  ],
  [
    [
      1,
      [
        2,
        [
          3
        ]
      ]
    ],
    {
      "a": [
        {
          "b": []
        }
      ]
    }
  ],
  [
    null
  ],
  [
    null,
    null
  ]
]"#,
    },
    Case {
        script: r#"JSON.stringify({ a: {}, b: [], c: [{}], 1: { x: [1, 2] } }, null, '--')"#,
        expect: r#"{
--"1": {
----"x": [
------1,
------2
----]
--},
--"a": {},
--"b": [],
--"c": [
----{}
--]
}"#,
    },
    Case {
        script: r#"['12345678901', new String('ab'), new Number(2.9), 11, -1, NaN, true, {}].map(g => JSON.stringify([1], null, g)).join('|')"#,
        expect: r#"[
12345678901
]|[
ab1
]|[
  1
]|[
          1
]|[1]|[1]|[1]|[1]"#,
    },
    Case { script: r#"JSON.stringify({ 1: 1, a: 2, 1.5: 3, b: 4, x: 5 }, [1, 'a', new Number(1.5), new String('b'), 'a', {}, null, true])"#, expect: r#"{"1":1,"a":2,"1.5":3,"b":4}"# },
    Case { script: r#"JSON.stringify({ a: 1, b: [{ a: 2, c: 3 }] }, new Proxy(['b', 'a'], {}))"#, expect: r#"{"b":[{"a":2}],"a":1}"# },
    Case {
        script: r#"JSON.stringify({ b: 1, 1: 2, n: new Number(3), t: new Uint8Array(1) }, function (k, v) { return k === '' ? v : typeof v === 'number' ? v + 1 : v; })"#,
        expect: r#"{"1":3,"b":2,"n":3,"t":{"0":1}}"#,
    },
    Case { script: r#"JSON.stringify({ a: 1 }, (k, v) => k === 'a' ? new String('s') : v)"#, expect: r#"{"a":"s"}"# },
    Case {
        script: r#"JSON.stringify(Object.create({ inherited: 1 }, { own: { value: 1, enumerable: true }, hidden: { value: 2 }, get: { get() { return 'g'; }, enumerable: true }, 7: { value: 7, enumerable: true } }))"#,
        expect: r#"{"7":7,"own":1,"get":"g"}"#,
    },
    Case { script: r#"(() => { const o = { get a() { delete this.b; this.c = 3; return 1; }, b: 2, d: 4 }; return JSON.stringify(o); })()"#, expect: r#"{"a":1,"d":4}"# },
    Case { script: r#"(() => { const a = [1, 2, 3]; Object.defineProperty(a, 0, { get() { a.length = 1; return 'g'; } }); return JSON.stringify(a); })()"#, expect: r#"["g",null,null]"# },
    Case { script: r#"(() => { const a = []; a[5] = 1; a.x = 2; return JSON.stringify(a); })()"#, expect: r#"[null,null,null,null,null,1]"# },
    Case {
        script: r#"(() => { const seen = []; JSON.parse('{"b":1,"2":[3,{}],"1":4}', function (k, v) { seen.push(k + (Array.isArray(this) ? 'a' : 'o')); return v; }); return seen.join(); })()"#,
        expect: r#"1o,0a,1a,2o,bo,o"#,
    },
    Case { script: r#"JSON.stringify(JSON.parse('[1,2,3,{"a":1,"b":2}]', (k, v) => k === '1' || k === 'a' ? undefined : v))"#, expect: r#"[1,null,3,{"b":2}]"# },
    Case {
        script: r#"JSON.stringify(JSON.parse('[0,1]', function (k, v) { if (k === '0') this[1] = new Proxy({ a: 1, 0: 2 }, {}); return typeof v === 'number' ? v + 1 : v; }))"#,
        expect: r#"[1,{"0":3,"1":{"0":2,"a":1},"a":2}]"#,
    },
    Case {
        script: r#"(() => { try { JSON.parse('[0,0]', function (k, v) { if (k === '0') this[1] = new Proxy([1], { defineProperty() { throw 'trapped'; } }); return v; }); return 'no'; } catch (e) { return e; } })()"#,
        expect: r#"trapped"#,
    },
    // The quick ways of writing against those that ask for everything
    Case {
        script: r#"(() => { class P { constructor(i) { this.a = i; this.b = [i, 'x']; if (i % 3 === 0) this[i] = i; if (i % 5 === 0) delete this.a; } } const parts = [1, 'a', null, true, undefined, -0, NaN, () => 1, Symbol(), [], {}, [1, 2], ['a', {}], new P(1), new P(3), new P(5), new P(15), new Number(2), new String('s'), new Boolean(true), new Uint8Array(2), new Map(), new Date(0), new Proxy({ z: 1, 1: 1 }, {}), new Proxy([1], {}), { toJSON() { return [this.k]; }, k: 4 }, { [Symbol()]: 1, 2: 1, k: undefined, 1: [undefined] }]; let n = 0; const bad = []; for (const x of parts) for (const y of parts) for (const v of [[x, y], { x, y }, { 5: x, y, 1: [y] }]) { n++; const fast = JSON.stringify(v); for (const other of [JSON.stringify(v, (k, w) => w), JSON.stringify(v, null, '\t').replace(/\n\t*|(?<=:) /g, ''), JSON.stringify(new Proxy(v, {}))]) if (other !== fast) bad.push(fast + ' ' + other); } return n + ' ' + bad.slice(0, 3).join(' | '); })()"#,
        expect: "2187 ",
    },
    // A length is no reason to list as many indices
    Case {
        script: "(() => { let n = 0; try { JSON.parse('[0,1]', function (k, v) { if (k === '0') this[1] = new Proxy([], { get: (t, k) => k === 'length' ? 4294967295 : 1 }); else if (++n === 5) throw 'enough'; return v; }); } catch (e) { return e + n; } })()",
        expect: "enough5",
    },
    // Array indices come first, from the lowest, whichever way the object is written
    Case {
        script: "(() => { const o = { b: 1, 10: 1, 2: 1, a: 1 }; const all = [JSON.stringify(o), JSON.stringify([o]), JSON.stringify(o, (k, v) => v), JSON.stringify(o, null, ' ').replace(/\\s/g, ''), JSON.stringify(o)]; return new Set(all).size + all[0].replace('[', ''); })()",
        expect: r#"2{"2":1,"10":1,"b":1,"a":1}"#,
    },
    Case {
        script: "(() => { class A { constructor() { this.y = 1; this[0] = 2; } } const d = { x: 1, y: 1, 5: 1, 3: 1 }; delete d.x; return JSON.stringify(new A()) + JSON.stringify(JSON.parse('{\"b\":1,\"1\":2}')) + JSON.stringify(d); })()",
        expect: r#"{"0":2,"y":1}{"1":2,"b":1}{"3":1,"5":1,"y":1}"#,
    },
    // These look like indices and are none
    Case { script: "JSON.stringify({ b: 1, '01': 1, '4294967295': 1, '-1': 1, '1.5': 1, 4294967294: 1 })", expect: r#"{"4294967294":1,"b":1,"01":1,"4294967295":1,"-1":1,"1.5":1}"# },
    Case { script: "JSON.stringify([[], [1, , 2], {}])", expect: "[[],[1,null,2],{}]" },
];

#[test]
fn json_fast_paths_keep_the_language_result() {
    let platform = JsonRt::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = JsonRt::runtime(set, Executor::default()).expect("runtime");
        for (i, case) in CASES.iter().enumerate() {
            let got = rt.eval(case.script, "json.js").unwrap_or_else(|e| panic!("case {i} threw {e}"));
            assert_eq!(rt.text(&got), case.expect, "case {i}");
        }
    });
}
