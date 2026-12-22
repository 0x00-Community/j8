//! The interpreter's quick handlers: what they run themselves, and what they must leave to the full ones.

use j8builtins::Builtins;
use j8bytecode::{Asm, Unit};
use j8compiler::{Compile, DebugInfo};
use j8executor::Executor;
use j8framework::{CodeKind, CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

fn completion(text: &str, tier: bool) -> String {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    // A tier that compiles nothing: the handlers record type histories
    let executor = if tier { Executor::default().with_tier(j8jit::Jit::from(u32::MAX)) } else { Executor::default() };
    let cx = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "quick_ops.js" });
    isolate.enter(&cx, &executor, |a| {
        let v = match &r {
            Ok(v) => a.local(v),
            Err(_) => a.take_exception(),
        };
        a.to_string(v).map_or_default(|s| String::from(&**s))
    })
}

fn check(cases: &[(&str, &str)]) {
    for (text, want) in cases {
        for tier in [false, true] {
            assert_eq!(completion(text, tier), *want, "tier: {tier}, {text}");
        }
    }
}

#[test]
fn numbers_take_the_quick_way() {
    check(&[
        ("function f(a, b) { return [a + b, a - b, a * b, a / b, a % b].join(); } f(7, 2)", "9,5,14,3.5,1"),
        ("function f(a, b) { return [a & b, a | b, a ^ b, a << b, a >> b, a >>> b].join(); } f(-7, 2)", "0,-5,-5,-28,-2,1073741822"),
        ("function f(a) { return [a & 3, a | 3, a ^ 3, a << 3, a >> 3, a >>> 3, a + 3, -a].join(); } f(4294967299.5)", "3,3,0,24,0,0,4294967302.5,-4294967299.5"),
        ("function f(a, b) { return 1 / (a % b); } f(-4, 2)", "-Infinity"),
        ("function f(a) { return 1 / -a; } f(0)", "-Infinity"),
        ("function f(a, b) { return a + b; } f(2147483647, 1)", "2147483648"),
        ("function f(a) { return a === a; } [f(NaN), f(1), f(-0)].join()", "false,true,true"),
    ]);
}

#[test]
fn other_operands_take_the_full_way() {
    check(&[
        ("function f(a, b) { return a + b; } [f('1', 2), f(1, '2'), f(1, null), f(1, undefined), f(true, true)].join()", "12,12,1,NaN,2"),
        ("function f(a, b) { return a * b - 1n; } f(3n, 5n)", "14"),
        ("function f(a, b) { return a + b; } f({ valueOf: () => 40 }, 2)", "42"),
        ("function f(a, b) { return a - b; } try { f(1n, 1); } catch (e) { e.name }", "TypeError"),
        ("function f(a) { return a & 6; } [f('7'), f(null), f({ valueOf: () => 3 })].join()", "6,0,2"),
        ("let log = ''; function f(a, b) { return a < b; } f({ valueOf() { log += 'a'; return 1; } }, { valueOf() { log += 'b'; return 2; } }) + log", "trueab"),
        ("function f(a) { a++; return a; } [f('4'), f(4n), f(4)].join()", "5,5,5"),
        ("function f(a) { return +a; } [f('8'), f(true), f(8)].join()", "8,1,8"),
    ]);
}

#[test]
fn equality_of_every_kind() {
    let values = "const o = {}, y = Symbol(); const v = [1, NaN, 0, -0, '1', '', 'ab', 'a' + 'b', 1n, 10n ** 30n, 10n ** 30n, true, false, null, undefined, o, {}, y];";
    let text = format!(
        "{values} function eq(a, b) {{ return a === b; }} function br(a, b) {{ if (a === b) return true; return false; }} function ne(a, b) {{ if (a !== b) return true; return false; }}
        let r = ''; for (let i = 0; i < v.length; i++) for (let k = i; k < v.length; k++) {{
        const e = eq(v[i], v[k]); if (e !== br(v[i], v[k]) || e === ne(v[i], v[k])) throw new Error(i + ' ' + k); if (e && i !== k) r += i + '=' + k + ' '; if (!e && i === k) r += '!' + i + ' '; }} r"
    );
    check(&[(&text, "!1 2=3 6=7 9=10 ")]);
}

#[test]
fn branches_on_values() {
    check(&[
        (
            "function f(v) { return (v ? 'T' : 'F') + (!v ? 't' : 'f'); } [true, false, 0, -0, NaN, 5, '', 'x', 0n, 1n, null, undefined, {}, Symbol()].map(f).join()",
            "Tf,Ft,Ft,Ft,Ft,Tf,Ft,Tf,Ft,Tf,Ft,Ft,Tf,Tf",
        ),
        ("function f(v) { return !v; } [true, 0, '', 'x', null, {}].map((v) => f(v)).join()", "false,true,true,false,true,false"),
        (
            "function f(v) { return (v ?? 'd') + '' + (v === null) + (v === undefined) + (v == null); } [0, null, undefined, ''].map((v) => f(v)).join()",
            "0falsefalsefalse,dtruefalsetrue,dfalsetruetrue,falsefalsefalse",
        ),
        (
            "function f(a, b) { let r = ''; if (a < b) r += 'lt'; if (a <= b) r += 'le'; if (a > b) r += 'gt'; if (a >= b) r += 'ge'; return r; } [f(1, 2), f(2, 2), f(3, 2), f(NaN, 1), f('10', '9'), f('10', 9)].join()",
            "ltle,lege,gtge,,ltle,gtge",
        ),
        (
            "function f(a) { let r = ''; if (a < 5) r += 'lt'; if (!(a >= 5)) r += 'nge'; if (a === 5) r += 'eq'; if (a !== 5) r += 'ne'; return r; } [f(1), f(5), f(NaN), f('4')].join()",
            "ltngene,eq,ngene,ltngene",
        ),
    ]);
}

#[test]
fn loops_and_variables_of_outer_functions() {
    check(&[
        ("function f(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; } [f(10000), f('5'), f({ valueOf: () => 4 }), f(NaN)].join()", "49995000,10,6,0"),
        ("function f() { let n = 0; const up = () => { const more = () => { n += 2; return n; }; return more() + more(); }; return up() + ':' + n; } f()", "6:4"),
        ("function f() { const g = () => x; try { g(); } catch (e) { return e.name; } let x = 1; } f()", "ReferenceError"),
        ("function f() { try { x; } catch (e) { return e.name + x2(); } let x = 1; function x2() { return 1; } } f()", "ReferenceError1"),
        ("function f(a) { for (;;) { try { if (a++ > 3) throw a; } catch (e) { return e; } } } f(0)", "5"),
    ]);
}

/// What code of four registers made of `text` gives: its value, the message of what it throws, or that it was stopped by a check of the engine's.
fn assembled(text: &str, tier: bool) -> String {
    let insns = Asm::parse(text).expect("assembly");
    let run = || {
        let platform = DefaultPlatform::default();
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let executor = if tier { Executor::default().with_tier(j8jit::Jit::from(u32::MAX)) } else { Executor::default() };
        let cx = isolate.create_context(&Builtins);
        let mut unit = Unit::compile(&Source { text: "1", file: "asm.js" }, CodeKind::Script, DebugInfo::default()).expect("a script");
        let code = &mut unit.functions[0].code;
        code.insns = insns.into();
        code.registers = 4;
        isolate.enter(&cx, &executor, |a| {
            let main = executor.load(a.mc, unit, "".into());
            let v = executor.run_script(a, main).unwrap_or_else(|_| {
                let e = a.take_exception();
                a.get_named(e, "message").expect("an error has a message")
            });
            a.to_string(v).map_or_default(|s| String::from(&**s))
        })
    };
    std::panic::catch_unwind(run).unwrap_or_else(|_| "stopped".into())
}

/// The quick handlers look at no operand: code whose operands are out of bounds must not get them.
#[test]
fn operands_out_of_bounds_take_the_full_way() {
    let past = "ran past the end of the code";
    // The sum of a place and a branch to before the code overflows, which debug builds stop at
    let before = if cfg!(debug_assertions) { "stopped" } else { past };
    let cases = [
        ("li r2, 40\nli r3, 2\nadd r2, r2, r3\nret r2", "42"),
        ("li r2, 1\nj .+2\nli r2, 2\nret r2", "1"),
        ("li r2, 0\naddi r2, r2, 1\njlt.ri r2, 9, .-1\nret r2", "9"),
        // Registers above the window: written, and read as either operand
        ("li r4, 1\nret r2", "stopped"),
        ("li r2, 1\nmov r3, r4\nret r3", "stopped"),
        ("li r2, 1\nmov r4, r2\nret r2", "stopped"),
        ("li r2, 1\nadd r3, r4, r2\nret r3", "stopped"),
        ("li r2, 1\nadd r3, r2, r250\nret r3", "stopped"),
        ("li r2, 1\njlt.ri r4, 2, .+1\nret r2", "stopped"),
        ("ret r4", "stopped"),
        // Branches out of the code, to both sides, and to its very end
        ("li r2, 1\nj .+9\nret r2", past),
        ("li r2, 1\nj .-5\nret r2", before),
        ("li r2, 1\njlt.ri r2, 2, .+9\nret r2", past),
        ("li r2, 1\njlt.ri r2, 2, .-9\nret r2", before),
        ("li r2, 1\nj .+2\nret r2", past),
        // No return
        ("li r2, 1", past),
        ("li r2, 1\nmov r3, r2", past),
    ];
    for (text, want) in cases {
        for tier in [false, true] {
            assert_eq!(assembled(text, tier), want, "tier: {tier}\n{text}");
        }
    }
}
