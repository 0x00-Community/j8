use std::num::NonZeroUsize;

use j8::{CloneError, Delegate, Deserializer, Plain, Serialized, Serializer, deserialize_value, serialize_value};
use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{JsObject, Key, Scope, Value};
use j8platform::DefaultPlatform;

j8::runtime! {
    Clones {}
}

fn text(e: CloneError) -> String {
    match e {
        CloneError::DataClone(message) => message,
        CloneError::Thrown(_) => "thrown".into(),
    }
}

fn listed<'scope>(a: &mut Scope<'scope, '_>, name: &str) -> Vec<Value<'scope>> {
    let global: Value<'scope> = a.context.global.into();
    let Ok(list) = a.get_named(global, name) else { return Vec::new() };
    if list.as_object().is_none() {
        return Vec::new();
    }
    let n = a.get_named(list, "length").and_then(|n| a.to_uint32(n)).unwrap_or(0);
    (0..n).filter_map(|i| a.get_index(list, f64::from(i)).ok()).collect()
}

fn pack<'scope, D: Delegate<'scope>>(a: &mut Scope<'scope, '_>, delegate: &mut D) -> Result<Serialized, String> {
    let global: Value<'scope> = a.context.global.into();
    let v = a.get_named(global, "v").map_err(|_| "no v".to_owned())?;
    let transfer = listed(a, "list");
    serialize_value(a, v, &transfer, delegate).map_err(text)
}

fn unpack<'scope, D: Delegate<'scope>>(a: &mut Scope<'scope, '_>, serialized: Serialized, delegate: &mut D) -> Result<(), String> {
    let c = deserialize_value(a, serialized, delegate).map_err(text)?;
    let global: Value<'scope> = a.context.global.into();
    a.set_named(global, "c", c).map_err(|_| "could not set c".to_owned())
}

struct Tagged;

impl<'scope> Delegate<'scope> for Tagged {
    fn is_host_object(&mut self, a: &mut Scope<'scope, '_>, object: JsObject<'scope>) -> Result<bool, CloneError> {
        Ok(a.get_own_property(object, Key::Str("host"))?.is_some())
    }

    fn write_host_object(&mut self, w: &mut Serializer<'scope>, a: &mut Scope<'scope, '_>, object: JsObject<'scope>) -> Result<(), CloneError> {
        let n = a.get_named(object.into(), "host")?;
        let n = a.to_uint32(n)?;
        w.write_varint(u64::from(n));
        Ok(())
    }

    fn read_host_object(&mut self, r: &mut Deserializer<'_, 'scope>, a: &mut Scope<'scope, '_>) -> Result<JsObject<'scope>, CloneError> {
        let n = r.read_varint()?;
        let o = a.object();
        a.create_data_property_or_throw(o, Key::Str("revived"), Value::Number(n as f64))?;
        Ok(o)
    }
}

fn with_runtime<R>(f: impl FnOnce(&j8::Runtime<'_>) -> R) -> R {
    let platform = Clones::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = Clones::runtime(set, Executor::default()).expect("a bare runtime starts");
        f(&rt)
    })
}

fn eval(rt: &j8::Runtime<'_>, code: &str) -> String {
    match rt.eval(code, "test.js") {
        Ok(out) => rt.text(&out),
        Err(_) => format!("threw: {}", rt.exception_text()),
    }
}

fn round_trip(setup: &str, check: &str) -> String {
    with_runtime(|rt| {
        eval(rt, setup);
        let done = rt.enter(|a| pack(a, &mut Plain).and_then(|s| unpack(a, s, &mut Plain)));
        match done {
            Ok(()) => eval(rt, check),
            Err(message) => format!("refused: {message}"),
        }
    })
}

#[test]
fn primitives_and_strings() {
    assert_eq!(
        round_trip(
            "globalThis.v = [undefined, null, true, false, 0, -0, 7, -7, 2 ** 31, 1.5, NaN, Infinity, 'latin é', 'wide 中文', 10n, -(2n ** 100n)]",
            "c.map((x) => typeof x === 'bigint' ? x.toString() + 'n' : Object.is(x, -0) ? '-0' : String(x)).join('|')"
        ),
        "undefined|null|true|false|0|-0|7|-7|2147483648|1.5|NaN|Infinity|latin é|wide 中文|10n|-1267650600228229401496703205376n"
    );
    assert_eq!(round_trip("globalThis.v = 'lone \\uD800'", "c === 'lone \\uD800'"), "true", "a lone surrogate survives");
}

#[test]
fn objects_arrays_wrappers_dates_regexps_maps_sets_and_errors() {
    let check = "[c.o.a, c.o.nested.b, c.arr.length, 1 in c.arr, c.arr[2], c.arr.extra, c.w1 instanceof Boolean && c.w1.valueOf(), c.w2 + 1, \
        typeof c.w3, c.w4.valueOf() === 3n, c.d.getTime(), c.r.source, c.r.flags, c.m.get(c.key), c.m.size, c.s.has(c.key), c.e instanceof TypeError, \
        c.e.message, c.e.cause.why, Object.keys(c.e).length, typeof c.e.stack].join()";
    assert_eq!(
        round_trip(
            "const key = { k: 1 }; const arr = [1, , 3]; arr.extra = 'x'; \
             globalThis.v = { o: { a: 1, nested: { b: 'two' } }, arr, w1: new Boolean(true), w2: new Number(4), w3: new String('s'), w4: Object(3n), \
             d: new Date(1234), r: /a+b/gi, key, m: new Map([[key, 'v']]), s: new Set([key]), e: new TypeError('bad', { cause: { why: 'here' } }) }",
            check
        ),
        "1,two,3,false,3,x,true,5,object,true,1234,a+b,gi,v,1,true,true,bad,here,0,string"
    );
}

#[test]
fn identity_and_cycles_survive() {
    assert_eq!(
        round_trip("const shared = { n: 1 }; const self = { shared }; self.self = self; self.again = shared; globalThis.v = self", "[c.self === c, c.again === c.shared, c.shared.n].join()"),
        "true,true,1"
    );
}

#[test]
fn buffers_and_views_keep_their_memory_together() {
    assert_eq!(
        round_trip(
            "const b = new ArrayBuffer(16); new Float32Array(b)[1] = 2.5; const r = new ArrayBuffer(4, { maxByteLength: 32 }); \
             globalThis.v = { f: new Float32Array(b), u: new Uint8Array(b, 4, 4), d: new DataView(b, 8), r, t: new Uint16Array(r) }",
            "const f1 = c.f[1]; c.u[0] = 9; [f1, c.f.buffer === c.u.buffer && c.u.buffer === c.d.buffer, c.u.byteOffset, c.d.byteLength, \
             new Uint8Array(c.f.buffer)[4], c.r.resizable, c.r.maxByteLength, c.t.buffer === c.r, (c.r.resize(8), c.t.length)].join()"
        ),
        "2.5,true,4,8,9,true,32,true,4"
    );
}

#[test]
fn refused_values_name_themselves() {
    for (setup, needle) in [
        ("globalThis.v = { f() {} }", "could not be cloned"),
        ("globalThis.v = Symbol('s')", "could not be cloned"),
        ("globalThis.v = Promise.resolve(1)", "could not be cloned"),
        ("globalThis.v = new WeakMap()", "could not be cloned"),
        ("globalThis.v = new Proxy({}, {})", "could not be cloned"),
        ("const b = new ArrayBuffer(4); b.transfer(); globalThis.v = b", "detached"),
    ] {
        let out = round_trip(setup, "'cloned'");
        assert!(out.starts_with("refused: ") && out.contains(needle), "{setup}: {out}");
    }
}

#[test]
fn transfer_moves_buffers_only_when_everything_is_written() {
    assert_eq!(
        round_trip(
            "globalThis.b = new ArrayBuffer(8); new Uint8Array(b)[0] = 5; globalThis.v = { a: new Uint8Array(b), b }; globalThis.list = [b]",
            "[b.detached, b.byteLength, c.a[0], c.a.buffer === c.b, c.b.byteLength].join()"
        ),
        "true,0,5,true,8"
    );
    for (setup, needle) in [
        ("globalThis.b = new ArrayBuffer(8); globalThis.v = { b }; globalThis.list = [b, b]", "duplicate"),
        ("globalThis.b = new ArrayBuffer(8); globalThis.v = { b }; globalThis.list = [b, 5]", "transferable type"),
        ("globalThis.b = new ArrayBuffer(8); const d = new ArrayBuffer(2); d.transfer(); globalThis.v = { b }; globalThis.list = [b, d]", "already detached"),
        ("globalThis.b = new ArrayBuffer(8); globalThis.v = { b, f() {} }; globalThis.list = [b]", "could not be cloned"),
    ] {
        let out = with_runtime(|rt| {
            eval(rt, setup);
            let refused = rt.enter(|a| pack(a, &mut Plain).err());
            (refused.unwrap_or_default(), eval(rt, "[b.detached, b.byteLength].join()"))
        });
        assert!(out.0.contains(needle), "{setup}: {}", out.0);
        assert_eq!(out.1, "false,8", "{setup}: nothing is detached");
    }
}

#[test]
fn a_transferred_and_a_shared_buffer_cross_to_another_runtime() {
    let platform = Clones::platform(DefaultPlatform::default());
    let out = j8::EventLoopSet::scope(&platform, NonZeroUsize::new(2).expect("two"), |set| {
        let sender = Clones::runtime(set, Executor::default()).expect("sender");
        let receiver = Clones::runtime(set, Executor::default()).expect("receiver");
        eval(
            &sender,
            "globalThis.s = new SharedArrayBuffer(8); globalThis.b = new ArrayBuffer(4); new Uint32Array(b)[0] = 77; \
             globalThis.v = { s, again: new Int32Array(s), b: new Uint32Array(b) }; globalThis.list = [b]",
        );
        let packed = sender.enter(|a| pack(a, &mut Plain)).expect("packed");
        receiver.enter(|a| unpack(a, packed, &mut Plain)).expect("unpacked");
        eval(&receiver, "new Int32Array(c.s)[1] = 42; globalThis.seen = [c.again.buffer === c.s, c.b[0]].join()");
        (eval(&sender, "[new Int32Array(s)[1], b.detached].join()"), eval(&receiver, "seen"))
    });
    assert_eq!(out, ("42,true".to_owned(), "true,77".to_owned()), "the shared memory is one; the transferred one moved");
}

#[test]
fn host_objects_go_through_the_delegate() {
    let out = with_runtime(|rt| {
        eval(rt, "globalThis.v = { key: { host: 12 }, plain: { host2: 1 } }");
        let done = rt.enter(|a| pack(a, &mut Tagged).and_then(|s| unpack(a, s, &mut Tagged)));
        done.map(|()| eval(rt, "[c.key.revived, c.key.host, c.plain.host2].join()"))
    });
    assert_eq!(out, Ok("12,,1".to_owned()));
    assert!(round_trip("globalThis.v = { key: { host: 12 } }", "'plain'").contains("plain"), "without a delegate it is a plain object");
}

#[test]
fn malformed_bytes_are_refused_without_a_panic() {
    with_runtime(|rt| {
        eval(rt, "globalThis.v = { a: [1, , 'x', 2n ** 70n], m: new Map([[1, new Date(5)]]), b: new Uint16Array([1, 2, 3]), e: new RangeError('r'), r: /x/y }");
        let packed = rt.enter(|a| pack(a, &mut Plain)).expect("packed");
        let bytes = packed.bytes;
        for cut in 0..bytes.len() {
            let truncated = Serialized::from_bytes(bytes[..cut].to_vec());
            assert!(rt.enter(|a| unpack(a, truncated, &mut Plain)).is_err(), "a cut at {cut} is refused");
        }
        for at in 0..bytes.len() {
            for flip in [0x01u8, 0x80, 0xff] {
                let mut changed = bytes.clone();
                changed[at] ^= flip;
                let _ = rt.enter(|a| unpack(a, Serialized::from_bytes(changed), &mut Plain));
            }
        }
    });
}

#[test]
fn deep_nesting_is_a_range_error_not_a_crash() {
    let out = with_runtime(|rt| {
        eval(rt, "let deep = []; for (let i = 0; i < 100000; i++) deep = [deep]; globalThis.v = deep");
        rt.enter(|a| {
            let refused = pack(a, &mut Plain).err();
            let thrown = a.take_exception();
            let name = a.get_named(thrown, "name").ok().and_then(|n| n.as_string().map(|s| String::from(s.as_str())));
            (refused, name)
        })
    });
    assert_eq!(out, (Some("thrown".to_owned()), Some("RangeError".to_owned())));
}

#[test]
fn values_read_in_another_realm_take_its_prototypes() {
    let out = with_runtime(|rt| {
        eval(rt, "globalThis.v = { arr: [1], d: new Date(1), m: new Map([[1, 2]]), e: new TypeError('t') }");
        let done = rt.enter(|a| {
            let frame = a.create_realm(&Builtins);
            let global: Value = a.context.global.into();
            a.set_named(global, "other", frame.global.into()).map_err(|_| "could not set other".to_owned())?;
            let packed = pack(a, &mut Plain)?;
            a.enter_realm(frame, |a| unpack(a, packed, &mut Plain))
        });
        done.map(|()| {
            eval(
                rt,
                "const c = other.c; [c instanceof other.Object, c instanceof Object, c.arr instanceof other.Array, c.d instanceof other.Date, \
                 c.m instanceof other.Map, c.e instanceof other.TypeError, c.m.get(1)].join()",
            )
        })
    });
    assert_eq!(out, Ok("true,false,true,true,true,true,2".to_owned()));
}
