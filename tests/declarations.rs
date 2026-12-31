//! Names declared more than once: which of them the language allows, and which one a name is then. V8 gives the same answers.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

/// Bodies of functions, and what they return.
const RIGHT: &[(&str, &str)] = &[
    ("function a(){return 1} {var a} return typeof a", "function"),
    ("function a(){return 1} {var a=2} return a", "2"),
    ("function a(){return 1} {{var a=2}} return a", "2"),
    ("{function a(){return 1}} {var a} return typeof a", "function"),
    ("{function a(){return 1}} {var a=2} return a", "2"),
    ("{function a(){return 1}} let a=3; return a", "3"),
    ("{let a=1;{function g(){}}} let g=4; return g", "4"),
    ("{{function a(){}}} let a=3; return a", "3"),
    ("const r=[typeof a]; {function a(){}} r.push(typeof a); {var a=1} r.push(a); return r.join()", "undefined,function,1"),
    ("switch(1){case 1: function a(){}} {var a=5} return a", "5"),
    ("l: function a(){return 1} {var a=2} return a", "2"),
    ("l: function a(){return 1} return a()", "1"),
    ("const r=[typeof a]; {l: function a(){return 1} r.push(typeof a)} r.push(typeof a); return r.join()", "undefined,function,function"),
    ("function a(){return 1} l: {var a=2} return a", "2"),
    ("if(1) function a(){return 1} {var a=2} return a", "2"),
    ("for(var a=0;a<1;a++){function a2(){}} {var a2=1} return a2", "1"),
    ("function a(){} for(var a of [7]); return a", "7"),
    ("function a(){} for(var a in {k:1}); return a", "k"),
    ("try{function a(){}}finally{var a=2} return a", "2"),
    ("return eval('function a(){return 1} {var a} typeof a')", "function"),
    ("return eval('{function a(){}} {var a=2} a')", "2"),
    ("return eval('{function a(){return 1}} let a=3; a')", "3"),
    ("return Function('function a(){} {var a=6} return a')()", "6"),
    ("return Function('{function a(){}} let a=6; return a')()", "6"),
    ("const f=()=>{function a(){} {var a=6} return a}; return f()", "6"),
    ("class C{static{function a(){} {var a=6} C.v=a}} return C.v", "6"),
    ("class C{m(){function a(){} {var a=6} return a}} return new C().m()", "6"),
    ("const g=function*(){function a(){} {var a=6} yield a}; return g().next().value", "6"),
    ("return [...function*(a,a){yield a}(1,2)].join()", "2"),
    ("return (function f(f){return f})(3)", "3"),
    ("return (function f(f){return typeof f})()", "undefined"),
    ("return (function f(f){return ()=>f})(3)()", "3"),
    ("return (function f(f){f=4;return f})(3)", "4"),
    ("return (function f(){var f; return typeof f})()", "undefined"),
    ("return (function f(f){return eval('typeof f')})(3)", "number"),
    ("return (function f(){return eval('var f=2;f')})()", "2"),
    ("return (function f(f){return arguments[0]+f})(3)", "6"),
    ("return (function f(f){f=5;return arguments[0]})(3)", "5"),
    ("return (function f(f){arguments[0]=5;return f})(3)", "5"),
    ("return (function f(f){var f; return f})(3)", "3"),
    ("return typeof (function* f(f){yield f})(3).next().value", "number"),
    ("return (function arguments(){return typeof arguments})()", "object"),
    ("return (function arguments(arguments){return arguments})(3)", "3"),
    ("return (function(a,a){return a})(1,2)", "2"),
    ("return (function(a,a){return a})(1)", "undefined"),
    ("return (function(a,b,a){return [a,b].join()})(1,2,3)", "3,2"),
    ("return (function(a,a){return ()=>a})(1,2)()", "2"),
    ("return (function(a,a){a=9; return [a,arguments[0],arguments[1]].join()})(1,2)", "9,1,9"),
    ("return (function(a,a){arguments[0]=9; return a})(1,2)", "2"),
    ("return (function(a,a){arguments[1]=9; return a})(1,2)", "9"),
    ("return (function(a,a){arguments[1]=9; return a})(1)", "undefined"),
    ("return (function(a,a){var a; return a})(1,2)", "2"),
    ("return (function(a,a){function a(){return 7} return typeof arguments[0]+typeof arguments[1]})(1,2)", "numberfunction"),
    ("return (function(a,a){{function a(){return 7}} return a})(1,2)", "2"),
    ("return (function(a,a){return eval('a')})(1,2)", "2"),
    ("return (function(a,a){eval('var a=5'); return [a,arguments[0],arguments[1]].join()})(1,2)", "5,1,5"),
    ("return (function(a,a){return delete arguments[1], arguments[1]=5, a})(1,2)", "2"),
    ("return (function(){var arguments;return typeof arguments})(1)", "object"),
    ("return (function(a){var arguments;arguments[0]=2;return a})(1)", "2"),
    ("return (function(a){{var arguments} return arguments.length})(1,2)", "2"),
    ("with({}) var x=1; return x", "1"),
    ("with({}) {var x=1} return x", "1"),
    ("with({}) for(var x of [8]); return x", "8"),
    ("with({}) for(var x in {k:1}); return x", "k"),
    ("with({}) var {x,y:[z]}={x:1,y:[2]}; return x+z", "3"),
    ("with({}){function g(){return 1}} return typeof g", "function"),
    ("with({g:5}){function g(){return 1}} return typeof g", "function"),
    ("with({})with({}){function g(){return 1} var y=g()} return y+typeof g", "1function"),
    ("with({}) l: var x=1; return x", "1"),
    ("with({}) if(1) var x=1; return x", "1"),
    ("with({}) try{var x=1}catch{} return x", "1"),
    ("with({}) switch(1){case 1: var x=1} return x", "1"),
    ("with({}) var w1leak=1; return typeof globalThis.w1leak", "undefined"),
    ("with({}){let x=1; {var y=x}} return y", "1"),
    ("const c=1; return eval('{function c(){}}2')", "2"),
    ("const c=1; eval('{function c(){}}'); return c", "1"),
    ("const c=1; eval('{function c(){} c.k=1}'); return c", "1"),
    ("let c=1; {eval('{function c(){}}')} return c", "1"),
    ("{let c=1; eval('{function c(){}}');} return typeof c", "undefined"),
    ("return (function f(){eval('var f=2'); return f})()", "2"),
    ("return (function f(){eval('var f=2'); return (()=>f)()})()", "2"),
    ("return (function f(){eval('{function f(){return 7}}'); return f()})()", "7"),
    ("return (function f(){eval('var f=2'); f=3; return f})()", "3"),
    ("let c=1; return eval('{function c(){return 5} c()}')", "5"),
    ("let c=1; eval('if(1) function c(){}'); return c", "1"),
    ("let c=1; eval('switch(1){case 1: function c(){}}'); return c", "1"),
    ("return (0,eval)('l: function gg2(){return 3} gg2()')", "3"),
    ("l: l2: function q(){return 4} return q()", "4"),
    ("const g=eval('(function f(f){return f})'); return g(3)", "3"),
    ("return (function(a=1){function a(){} return typeof a})()", "function"),
    ("return (function({a}){function a(){} return typeof a})({a:1})", "function"),
    ("return (function(...a){function a(){} return typeof a})()", "function"),
    ("return (function(a,b=a){function a(){} return typeof a+b})(1)", "function1"),
    ("return (function*(a=1){function a(){} yield typeof a})().next().value", "function"),
    ("return ((a=1)=>{function a(){} return typeof a})()", "function"),
    ("return eval('try{1;throw 0}catch{}')", "undefined"),
    ("return eval('try{1;throw 0}catch(e){}')", "undefined"),
    ("return eval('try{1;throw 0}catch({a}){var c}')", "undefined"),
    ("return eval('5;try{1;throw 0}catch{}')", "undefined"),
    ("return eval('do{try{1;throw 0}catch{continue}}while(0)')", "undefined"),
    ("return eval('try{1;throw 0}catch{}finally{3}')", "undefined"),
    ("return (function(a,b=a){function b(){} return typeof b})(1)", "function"),
    ("{ {function c1(){}} var c1 } return typeof c1", "function"),
];

/// Those that were right before there was a check of our own.
const AS_BEFORE: &[(&str, &str)] = &[
    ("{var a=2} {function a(){}} return typeof a", "function"),
    ("switch(1){case 0: function a(){return 1} case 1: {var b} default: function a(){return 2}} return a()", "2"),
    ("try{throw 1}catch(a){var a=2} return typeof a", "undefined"),
    ("try{throw 1}catch(e){{var e=5} return e}", "5"),
    ("return (function f({f}){return f})({f:3})", "3"),
    ("return (function f(){'use strict';try{f=1}catch(e){return e.name}})()", "TypeError"),
    ("return (function f(){{function f(){return 1}} return typeof f})()", "function"),
    ("return (function(a,a){var a=3; return a})(1,2)", "3"),
    ("return (function(){var arguments=1;return arguments})(1)", "1"),
    ("with({x:5}) var x=1; return x", "undefined"),
    ("const o={g:5}; with(o){function g(){return 1}} return o.g", "5"),
    ("return eval('{function z9(){}} typeof z9')", "function"),
    ("try{throw 1}catch(c){eval('var c=2'); return c}", "2"),
    ("function g(){} eval('var g=1'); return g", "1"),
    ("var __proto__=1; {var __proto__=2} return __proto__", "2"),
    ("return (function f(){eval('1'); f=2; return typeof f})()", "function"),
    ("return (function f(){eval('function f(){return 7}'); return f()})()", "7"),
    ("return (function(a,p=eval('{function a(){}}typeof a')){return typeof a+p})(1)", "numbernumber"),
    ("for(var i=0;i<3;i++){function q(){return i}} return q()", "3"),
    ("try{throw 1}catch(c){var c=3} return c", "undefined"),
    ("return (function(a,b=()=>g()){function g(){return 1} return g()})()", "1"),
    ("return eval('try{1;throw 0}catch{2}')", "2"),
    ("(function(){ {function arguments(){}} })(); return arguments.length", "0"),
    ("return (function(a,{b}){function a(){} return typeof a+b})(1,{b:2})", "function2"),
];

const EARLY_ERRORS: &[&str] = &[
    "let a; let a",
    "let a; const a=1",
    "let a; var a",
    "var a; let a",
    "let a; {var a}",
    "{var a} let a",
    "{let a; var a}",
    "{let a; {var a}}",
    "{{var a} let a}",
    "{let a; let a}",
    "function a(){} let a",
    "let a; function a(){}",
    "{function a(){} let a}",
    "{let a; function a(){}}",
    "{function a(){} var a}",
    "{var a; function a(){}}",
    "{function a(){} {var a}}",
    "{{var a} function a(){}}",
    "{function a(){} function* a(){}}",
    "{async function a(){} function a(){}}",
    "'use strict'; {function a(){} function a(){}}",
    "class a{} var a",
    "class a{} function a(){}",
    "{class a{} class a{}}",
    "switch(1){case 0: let a; case 1: let a}",
    "switch(1){case 0: let a; case 1: var a}",
    "switch(1){case 0: function a(){} case 1: var a}",
    "switch(1){case 0: function a(){} default: let a}",
    "'use strict'; switch(1){case 0: function a(){} case 1: function a(){}}",
    "for(let a;;){var a}",
    "for(let a of []){var a}",
    "for(let a in {}){{var a}}",
    "for(let a,a;;);",
    "for(let [a,a] of []);",
    "for(const a=0;;){var a}",
    "try{}catch(a){let a}",
    "try{}catch(a){const a=1}",
    "try{}catch(a){function a(){}}",
    "try{}catch([a]){var a}",
    "try{}catch([a]){{var a}}",
    "try{}catch([a,a]){}",
    "try{}catch([a]){for(var a of []);}",
    "try{}catch(a){class a{}}",
    "try{let a; var a}catch{}",
    "try{}finally{let a; let a}",
    "(function(a){let a})",
    "(function(a){const a=1})",
    "(function(a){class a{}})",
    "(function(...a){let a})",
    "(function({a}){let a})",
    "(a=>{let a})",
    "(a=>{{var a} let b; let b})",
    "((a,a)=>a)",
    "(function(a,a){'use strict'})",
    "'use strict';(function(a,a){})",
    "(function(a,a=1){})",
    "(function(a=1,a){})",
    "(function(a,[a]){})",
    "(function(a,...a){})",
    "(function({a,b:a}){})",
    "({m(a,a){}})",
    "({set x(a){let a}})",
    "(class{m(a,a){}})",
    "({async m(a,a){}})",
    "({*m(a,a){}})",
    "(async(a,a)=>{})",
    "class C{static{let a; var a}}",
    "class C{static{let a; let a}}",
    "class C{static{function a(){} let a}}",
    "class C{static{{function a(){} function a(){}}}}",
    "class C{#a;#a}",
    "({__proto__:1,__proto__:2})",
    "var __proto__; ({__proto__:1,'__proto__':2})",
    "l:{l:;}",
    "{l: function a(){} let a}",
    "let a; l: function a(){}",
    "with({}){let a; var a}",
    "if(1) function a(){} let a; let a",
    "function a(){} {var a} let b; let b",
    "{function a(){}} {var a} let a",
    "{function a(){}} let a; {var a}",
    "{function a(){}} {let b; {var b}}",
    "{let a;{{{var a}}}}",
    "let undefined; let undefined",
    "for(let a;;){for(var a;;);}",
    "for(let a;;){let a; var a}",
    "let let1; {function let1(){}} var let1",
    "Function('let a; let a')",
    "return eval('let a; let a')",
    "return eval('let a; var a')",
    "return eval('{function a(){} var a}')",
    "return eval('function a(){} let a')",
    "let c; return eval('var c')",
    "{let c; eval('var c')}",
    "{function g(){} eval('var g=1')}",
    "{function g(){} eval('function g(){}')}",
    "switch(1){case 1: function g(){} eval('var g')}",
    "{function g(){} {eval('var g')}}",
    "{class g{} eval('var g')}",
    "{const c=1; eval('function c(){}')}",
    "{function g(){} {function g(){} eval('var g')}}",
    "'use strict'; l: function a(){}",
    "while(0) function a(){}",
    "if(1) l: function a(){}",
    "while(0) l: function a(){}",
    "let c; try{}catch(c){var c}",
    "for(let c;;){try{}catch(c){var {c}=1}}",
    "{function c(){} try{}catch(c){var c}}",
    "try{}catch(c){let d; try{}catch(d){{var d}}}",
    "try{}catch(c){try{}catch([c]){var c}}",
    "try{}catch([c]){try{}catch(c){var c}}",
    "switch(1){case 1: if(0) var {c}={c:2}; l6: function c(){} }",
    "{function c(){} {var c}}",
    "function o(){{function c(){} {var c}}}",
];

fn check<'t>(cases: impl Iterator<Item = (&'t str, &'t str)>) {
    let platform = DefaultPlatform::default();
    let cases: Vec<_> = cases.collect();
    for jit in [false, true] {
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let cx = isolate.create_context(&Builtins);
        for &(body, want) in &cases {
            let text = format!("((r) => {{ try {{ r = Function({body:?})() }} catch (e) {{ return e.name }} return typeof r === 'function' ? 'fn' : String(r) }})()");
            let g = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "case.js" }).expect("it runs");
            let got = isolate.enter(&cx, &executor, |a| {
                let v = a.local(&g);
                String::from(&**a.to_string(v).expect("a string"))
            });
            assert_eq!(got, want, "jit {jit}: {body}");
        }
    }
}

#[test]
fn the_last_of_the_names_that_may_be_declared_again_counts() {
    check(RIGHT.iter().chain(AS_BEFORE).copied());
}

#[test]
fn a_name_is_not_declared_again_where_it_may_not_be() {
    check(EARLY_ERRORS.iter().map(|body| (*body, "SyntaxError")));
}

/// As test262 has it, and unlike V8, which lets them out.
#[test]
fn a_function_of_a_block_stays_in_when_the_name_is_taken_around_it() {
    let arguments = [
        ("return (function() { { function arguments() {} } return typeof arguments })()", "object"),
        ("return (function(a = 1) { { function arguments() {} } return typeof arguments })()", "object"),
        ("return (() => { { function arguments() {} } return typeof arguments })()", "function"),
        ("(function() { { function arguments() {} } })(); return typeof arguments", "object"),
        ("(() => { { function arguments() {} } })(); return typeof arguments", "object"),
    ];
    check(arguments.into_iter());
    check([("{ function f() { return 1 } { function f() { return 2 } } } return f()", "1"), ("{ function f() { return 1 } } { function f() { return 2 } } return f()", "2")].into_iter());
}

/// Whether it can be declared or not, what comes after a function of a block goes on, and an error after it is that error.
#[test]
fn a_function_of_a_block_that_cannot_be_declared_leaves_no_error_behind() {
    let after = "try { null.x } catch (e) { r.push(e.name) } try { r.push(1) } finally { r.push(2) } r.join()";
    let scripts = [
        ("let taken = 1; var r = []; 'ready'".to_owned(), "ready"),
        // One script after the other: the name is taken, then free
        (format!("r = []; {{ function taken() {{}} }} r.push(typeof taken); {after}"), "number,TypeError,1,2"),
        (format!("r = []; {{ function free() {{}} }} r.push(typeof free); {after}"), "function,TypeError,1,2"),
        // The same in an eval
        (format!("(() => {{ let own = 1, r = []; return eval(\"{{ function own() {{}} }} r.push(typeof own); {after}\") }})()"), "number,TypeError,1,2"),
        (format!("(() => {{ let r = []; return eval(\"{{ function own() {{}} }} r.push(typeof own); {after}\") }})()"), "function,TypeError,1,2"),
        // One that has to be declared still throws
        ("try { (0, eval)('var taken') } catch (e) { e.name + (() => { try { return 3 } finally {} })() }".to_owned(), "SyntaxError3"),
    ];
    let platform = DefaultPlatform::default();
    for jit in [false, true] {
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let cx = isolate.create_context(&Builtins);
        for (text, want) in &scripts {
            let g = executor.eval(&mut isolate, &cx, &Source { text, file: "script.js" }).expect("it runs");
            let got = isolate.enter(&cx, &executor, |a| {
                let v = a.local(&g);
                String::from(&**a.to_string(v).expect("a string"))
            });
            assert_eq!(got, *want, "jit {jit}: {text}");
        }
    }
}

/// What a body declares with `let` is there from the start of it, also when it has no value yet, but not for an eval in the parameters.
#[test]
fn an_eval_cannot_declare_what_the_body_declares_further_down() {
    let eval = |code: &str, rest: &str| format!("let r = []; try {{ r.push(eval({code:?})) }} catch (e) {{ r.push(e.name) }} {rest}; r.push(typeof a); return r.join()");
    let cases = [
        (eval("var a = 1", "let a = 2"), "SyntaxError,number"),
        (eval("function a() {}", "const a = 2"), "SyntaxError,number"),
        (eval("var a", "class a {}"), "SyntaxError,function"),
        (eval("eval('var a')", "let a = 2"), "SyntaxError,number"),
        (eval("{ function a() {} } 7", "let a = 2"), "7,number"),
        (eval("(() => eval('var a = 1; a'))()", "let a = 2"), "1,number"),
        (eval("var a = 1; a", ""), "1,number"),
        ("return (function(p = eval('var x = 1; x')) { let x = 2; return p + x })()".to_owned(), "3"),
        ("return (function(p = eval('eval(\"var x = 1; x\")')) { let x = 2; return p + x })()".to_owned(), "3"),
        ("return (function(p = eval('{ function x() { return 1 } } x()')) { const x = 2; return p + x })()".to_owned(), "3"),
        ("return (([] = eval('var x = 1; [x]')) => { let x = 2; return x })()".to_owned(), "2"),
    ];
    check(cases.iter().map(|(body, want)| (body.as_str(), *want)));
}

/// What a parameter starts as is outside the body: the names the body declares are not there, nor what it gives them.
#[test]
fn the_expressions_of_parameters_do_not_see_into_the_body() {
    let forms = |params: &str, body: &str, want: &'static str| {
        let own = body.replace("return", "yield");
        [
            (format!("let x = 1; return (function({params}) {{ {body} }})()"), want),
            (format!("let x = 1; return (({params}) => {{ {body} }})()"), want),
            (format!("let x = 1; return ({{ m({params}) {{ {body} }} }}).m()"), want),
            (format!("let x = 1; return (function*({params}) {{ {own} }})().next().value"), want),
        ]
    };
    let cases = [
        forms("q = x", "let x = 2; return q + x", "3"),
        forms("q = () => x", "let x = 2; return q() + x", "3"),
        forms("q = () => x", "var x = 2; return q() + x", "3"),
        forms("q = () => x", "function x() {} return q() + typeof x", "1function"),
        forms("{ p = () => x } = {}", "class x {} return p() + typeof x", "1function"),
        forms("q = () => { x = 7 }", "var x = 2; q(); return x", "2"),
        forms("q = () => { x = 7; return x }", "return q() + x", "14"),
        forms("q = eval('() => x')", "let x = 2; return q() + x", "3"),
        // Those of the body: a `var` starts as the parameter, and is another variable from then on
        forms("a = 1, q = () => a", "var a; return [a, q()].join()", "1,1"),
        forms("a = 1, q = () => a", "var a = 2; return [a, q()].join()", "2,1"),
        forms("a = 1, q = () => { a = 5 }", "var a; q(); return a", "1"),
        forms("a = 1, q = () => a", "function a() {} return typeof a + q()", "function1"),
        forms("a = 1, q = () => a", "eval('var a = 2'); return [a, q()].join()", "2,1"),
        forms("a, q = () => typeof z", "eval('var z = 2'); return q() + z", "undefined2"),
        // The body gives the parameter itself something else
        forms("a = 1, q = () => a", "a = 2; return [a, q()].join()", "2,2"),
        forms("a = 1, q = () => { a = 5 }", "q(); return a", "5"),
        forms("a = 1, b = a", "var a = 3; return [a, b].join()", "3,1"),
    ];
    check(cases.iter().flatten().map(|(code, want)| (code.as_str(), *want)));
    let more = [
        ("return (function g(q = g) { let g = 2; return typeof q + g })()", "function2"),
        ("return (function f(q = () => f) { var f; return typeof q() + f })()", "functionundefined"),
        ("return (function(q = arguments) { let arguments = 2; return typeof q + arguments })()", "object2"),
        ("return (function(q = () => arguments) { var arguments; return q() === arguments })()", "true"),
        ("return (function({ b } = { b: 5 }) { eval('var b'); return b })()", "undefined"),
        ("return (function({ b }) { eval('var b'); return b })({ b: 5 })", "5"),
        ("return (function(q = x) { let x = 2 })()", "ReferenceError"),
        ("let x = 1, r; (async (q = () => x) => { var x = 2; r = q() + x })(); return r", "3"),
        ("let x = 1; class A { constructor(q = () => x) { let x = 2; this.v = q() + x } } return new A().v", "3"),
    ];
    check(more.into_iter());
}

/// A function of the body is made before the eval runs, and sees what that declares all the same.
#[test]
fn a_function_of_the_body_sees_what_an_eval_declares() {
    let cases = [
        ("let b = 'B'; return (function() { eval('var b = 8'); function c() { return b } return c() })()", "8"),
        ("let b = 'B'; return (() => { eval('var b = 8'); function c() { return () => b } return c()() })()", "8"),
        ("let b = 'B'; return (function(q = 1) { eval('var b = 8'); function c() { return b } return c() })()", "8"),
        ("let b = 'B'; return (function() { eval('var b = 8'); function c() { b = 3 } c(); return b })() + b", "3B"),
        ("let b = 'B'; return (function() { eval('1'); function c() { return b } return c() })()", "B"),
        ("let b = 'B'; return (function() { 'use strict'; eval('var b = 8'); function c() { return b } return c() })()", "B"),
    ];
    check(cases.into_iter());
}

/// A parameter has no value before its turn comes, whether it is read, written or asked for its type, in a closure too.
#[test]
fn a_parameter_is_not_there_before_its_turn() {
    let wrong = [
        "(function(a = a) {})()",
        "(function(a = (a = 3)) {})()",
        "(function(a = typeof a) {})()",
        "(function(a = b, b) {})()",
        "(function(a = (b = 1), b) {})()",
        "(function({ a = a } = {}) {})()",
        "(function({ a = (a = 3) } = {}) {})()",
        "(function({ a = typeof b, b } = {}) {})()",
        "(function([b] = [typeof b]) {})()",
        "(function(a = (() => b)(), b) { return () => b })()",
        "(function(a = (() => { b = 1 })(), b) { return () => b })()",
        "(function(a = eval('b'), b) {})()",
        "(function(a = (() => r)(), ...r) {})()",
        "(function(a = r, ...[r]) {})()",
        "((a = b, { b }) => {})(undefined, {})",
        "(function*(a = b, b) {})()",
    ];
    check(wrong.map(|code| (code, "ReferenceError")).into_iter());
    let right = [
        ("return (function(a, b = a, c = () => a + b) { return c() })(1)", "2"),
        ("return (function(a, { b, c = b } = { b: a }, ...[d = c]) { return (() => [a, b, c, d].join())() })(1)", "1,1,1,1"),
        ("return (function(a = 1, b) { b = 5; return (() => a + b)() })()", "6"),
        ("return (function(a, b = () => a) { a = 7; return b() })(1)", "7"),
        ("return (function(a, b = () => { a = 9 }) { b(); return a })(1)", "9"),
        ("return (function(a, b = 2) { return [a, (() => b)(), arguments.length].join() })(1)", "1,2,1"),
        ("return [...(function*(a, b = a) { yield () => a; yield b })(4)].map((v) => typeof v === 'function' ? v() : v).join()", "4,4"),
        ("return (function(a, b = 1) { function a() {} return typeof a + (() => b)() })(1)", "function1"),
    ];
    check(right.into_iter());
}
