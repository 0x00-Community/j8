#![cfg(feature = "napi")]

use core::ffi::{c_char, c_void};
use core::ptr::{null, null_mut};

use j8binding::{CallbackInfo, Env, Handle, Status};
use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CodeKind, ContextBrand, CreateParams, Isolate, Scope, ScopeGlobal, Source};
use j8platform::DefaultPlatform;

type Cb = Option<unsafe extern "C" fn(*mut Env, *mut CallbackInfo) -> Handle>;
type Fin = Option<unsafe extern "C" fn(*mut Env, *mut c_void, *mut c_void)>;

#[allow(improper_ctypes, reason = "the addon treats env / info as opaque pointers")]
unsafe extern "C" {
    fn napi_create_function(env: *mut Env, name: *const c_char, len: usize, cb: Cb, data: *mut c_void, result: *mut Handle) -> Status;
    fn napi_set_named_property(env: *mut Env, o: Handle, name: *const c_char, v: Handle) -> Status;
    fn napi_create_buffer(env: *mut Env, size: usize, data: *mut *mut c_void, result: *mut Handle) -> Status;
    fn napi_create_buffer_copy(env: *mut Env, length: usize, data: *const c_void, result_data: *mut *mut c_void, result: *mut Handle) -> Status;
    fn napi_create_external_buffer(env: *mut Env, length: usize, data: *mut c_void, fin: Fin, hint: *mut c_void, result: *mut Handle) -> Status;
    fn napi_create_arraybuffer(env: *mut Env, length: usize, data: *mut *mut c_void, result: *mut Handle) -> Status;
    fn node_api_create_buffer_from_arraybuffer(env: *mut Env, arraybuffer: Handle, offset: usize, length: usize, result: *mut Handle) -> Status;
    fn napi_create_typedarray(env: *mut Env, kind: i32, length: usize, arraybuffer: Handle, offset: usize, result: *mut Handle) -> Status;
    fn napi_is_buffer(env: *mut Env, value: Handle, result: *mut bool) -> Status;
    fn napi_get_boolean(env: *mut Env, value: bool, result: *mut Handle) -> Status;
    fn napi_get_cb_info(env: *mut Env, info: *mut CallbackInfo, argc: *mut usize, argv: *mut Handle, this: *mut Handle, data: *mut *mut c_void) -> Status;
}

const UINT8_ARRAY: i32 = 1;

static EXTERNAL: [u8; 3] = *b"ext";

unsafe fn put(env: *mut Env, exports: Handle, name: &core::ffi::CStr, v: Handle) {
    assert_eq!(unsafe { napi_set_named_property(env, exports, name.as_ptr(), v) }, Status::Ok);
}

unsafe fn fresh(env: *mut Env) -> Handle {
    let (mut h, mut data) = (Handle::default(), null_mut::<c_void>());
    unsafe {
        assert_eq!(napi_create_buffer(env, 3, &raw mut data, &raw mut h), Status::Ok);
        data.cast::<u8>().copy_from_nonoverlapping(b"new".as_ptr(), 3);
    }
    h
}

unsafe fn buffers(env: *mut Env, into: Handle) {
    let (mut copy, mut external, mut ab, mut view, mut plain) = (Handle::default(), Handle::default(), Handle::default(), Handle::default(), Handle::default());
    let mut data = null_mut::<c_void>();
    unsafe {
        put(env, into, c"created", fresh(env));
        assert_eq!(napi_create_buffer_copy(env, 4, c"copy".as_ptr().cast(), null_mut(), &raw mut copy), Status::Ok);
        put(env, into, c"copied", copy);
        assert_eq!(napi_create_external_buffer(env, EXTERNAL.len(), EXTERNAL.as_ptr().cast_mut().cast(), None, null_mut(), &raw mut external), Status::Ok);
        put(env, into, c"external", external);
        assert_eq!(napi_create_arraybuffer(env, 6, &raw mut data, &raw mut ab), Status::Ok);
        data.cast::<u8>().copy_from_nonoverlapping(b"xview!".as_ptr(), 6);
        assert_eq!(node_api_create_buffer_from_arraybuffer(env, ab, 1, 4, &raw mut view), Status::Ok);
        put(env, into, c"viewed", view);
        assert_eq!(napi_create_typedarray(env, UINT8_ARRAY, 2, ab, 0, &raw mut plain), Status::Ok);
        put(env, into, c"typed", plain);
    }
}

unsafe extern "C" fn make(env: *mut Env, _: *mut CallbackInfo) -> Handle {
    unsafe { fresh(env) }
}

unsafe extern "C" fn is_buffer(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    let (mut argc, mut arg, mut is, mut r) = (1usize, Handle::default(), false, Handle::default());
    unsafe {
        napi_get_cb_info(env, info, &raw mut argc, &raw mut arg, null_mut(), null_mut());
        assert_eq!(napi_is_buffer(env, arg, &raw mut is), Status::Ok);
        napi_get_boolean(env, is, &raw mut r);
    }
    r
}

unsafe extern "C" fn register(env: *mut Env, exports: Handle) -> Handle {
    let (mut f, mut g) = (Handle::default(), Handle::default());
    unsafe {
        buffers(env, exports);
        napi_create_function(env, null(), 0, Some(make), null_mut(), &raw mut f);
        put(env, exports, c"make", f);
        napi_create_function(env, null(), 0, Some(is_buffer), null_mut(), &raw mut g);
        put(env, exports, c"isBuffer", g);
    }
    exports
}

const BUF: &str = "globalThis.Buf = class Buf extends Uint8Array { text() { return String.fromCharCode(...this); } }; Buf.prototype";

const SEEN: &str = "
    const { created, copied, external, viewed, typed, make, isBuffer } = addon;
    const made = make();
    const kind = (b) => Object.getPrototypeOf(b) === Uint8Array.prototype ? 'u8' : globalThis.Buf && b instanceof Buf ? `buf:${b.text()}` : 'other';
    [created, copied, external, viewed, made, typed].map(kind).join(' ') + ' ' + [created, made, typed].map(isBuffer).join(',')
";

fn open(a: &mut Scope<'_, '_>) {
    let exports = Env::open(a, register).expect("register");
    a.set_named(a.context.global.into(), "addon", exports).expect("global");
}

fn prototype_of_buf(a: &mut Scope<'_, '_>) {
    let proto = a.eval_code(BUF, CodeKind::Script).expect("Buf").as_object().expect("Buf.prototype");
    Env::set_buffer_prototype(a, proto);
}

fn seen<'p>(isolate: &mut Isolate<'p>, cx: &ScopeGlobal<'p, ContextBrand>, executor: &Executor<'p>) -> String {
    let r = executor.eval(isolate, cx, &Source { text: SEEN, file: "seen.js" }).expect("run");
    isolate.enter(cx, executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).expect("ToString"))
    })
}

#[test]
fn buffers_have_the_registered_prototype_from_register_on() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, &executor, |a| {
        prototype_of_buf(a);
        open(a);
    });
    assert_eq!(seen(&mut isolate, &cx, &executor), "buf:new buf:copy buf:ext buf:view buf:new u8 true,true,true");
}

#[test]
fn buffers_are_uint8_arrays_without_a_registered_prototype() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, &executor, open);
    assert_eq!(seen(&mut isolate, &cx, &executor), "u8 u8 u8 u8 u8 u8 true,true,true");
}

#[test]
fn a_registered_prototype_belongs_to_its_realm() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let (with, without) = (isolate.create_context(&Builtins), isolate.create_context(&Builtins));
    isolate.enter(&with, &executor, |a| {
        prototype_of_buf(a);
        open(a);
    });
    isolate.enter(&without, &executor, open);
    assert_eq!(seen(&mut isolate, &with, &executor), "buf:new buf:copy buf:ext buf:view buf:new u8 true,true,true");
    assert_eq!(seen(&mut isolate, &without, &executor), "u8 u8 u8 u8 u8 u8 true,true,true");
}
