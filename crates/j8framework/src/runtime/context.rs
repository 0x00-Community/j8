use alloc::vec::Vec;
use core::fmt;

use core::sync::atomic::{AtomicU64, Ordering};

use crate::GcSlot as Slot;
use crate::{Collect, Cow, GcCell, GcQueue, Mutation, ScopeLocal, Trace, Tracer};

use crate::{ErrorKind, Job, JsObject, JsString, JsSymbol, Native, NativeFn, ObjectData, ObjectKind, Property, SymbolData, Value, ValueKind};

#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
pub struct WellKnown<'scope> {
    pub iterator: JsSymbol<'scope>,
    pub async_iterator: JsSymbol<'scope>,
    pub has_instance: JsSymbol<'scope>,
    pub to_primitive: JsSymbol<'scope>,
    pub to_string_tag: JsSymbol<'scope>,
    pub species: JsSymbol<'scope>,
    pub unscopables: JsSymbol<'scope>,
    pub is_concat_spreadable: JsSymbol<'scope>,
    pub match_: JsSymbol<'scope>,
    pub match_all: JsSymbol<'scope>,
    pub replace: JsSymbol<'scope>,
    pub search: JsSymbol<'scope>,
    pub split: JsSymbol<'scope>,
    pub dispose: JsSymbol<'scope>,
    pub async_dispose: JsSymbol<'scope>,
}

impl<'scope> WellKnown<'scope> {
    pub fn all(&self) -> [(&'static str, JsSymbol<'scope>); 15] {
        [
            ("iterator", self.iterator),
            ("asyncIterator", self.async_iterator),
            ("hasInstance", self.has_instance),
            ("toPrimitive", self.to_primitive),
            ("toStringTag", self.to_string_tag),
            ("species", self.species),
            ("unscopables", self.unscopables),
            ("isConcatSpreadable", self.is_concat_spreadable),
            ("match", self.match_),
            ("matchAll", self.match_all),
            ("replace", self.replace),
            ("search", self.search),
            ("split", self.split),
            ("dispose", self.dispose),
            ("asyncDispose", self.async_dispose),
        ]
    }
}

/// What the realms of one agent share (ECMA-262 §9.7).
#[derive(Collect)]
#[collect(no_drop)]
pub struct Agent<'scope> {
    pub symbols: WellKnown<'scope>,
    pub symbol_registry: Cow<'scope, alloc::vec::Vec<(JsString<'scope>, JsSymbol<'scope>)>>,
    pub jobs: GcQueue<'scope, Job<'scope>>,
    pub rejections: GcQueue<'scope, Rejection<'scope>>,
    pub weak: GcCell<'scope, crate::WeakState<'scope>>,
    pub(crate) checkpoint: GcCell<'scope, Checkpoint<'scope>>,
    /// See `Scope::set_async_context`.
    pub(crate) async_context: GcCell<'scope, Value<'scope>>,
    /// The number of its first realm.
    #[collect(require_static)]
    pub first_realm: u32,
}

/// The host's checkpoint hook (see `Scope::set_checkpoint_hook`), and when it runs next.
pub(crate) struct Checkpoint<'scope> {
    /// The function to call, or `undefined` for none.
    pub(crate) hook: Value<'scope>,
    /// No job of the current checkpoint has been handed out yet.
    pub(crate) fresh: bool,
    /// A job ran since the hook last did.
    pub(crate) due: bool,
}

unsafe impl Trace for Checkpoint<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.hook.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.hook.relocate(t);
    }
}

impl fmt::Debug for Checkpoint<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Checkpoint").field("hook", &!matches!(self.hook.kind(), ValueKind::Undefined)).field("fresh", &self.fresh).field("due", &self.due).finish()
    }
}

/// A promise rejected without a handler, and the realm that ran then.
#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
pub struct Rejection<'scope> {
    pub promise: JsObject<'scope>,
    #[collect(require_static)]
    pub realm: u32,
}

impl<'scope> Agent<'scope> {
    fn new(mc: &Mutation<'scope>, first_realm: u32) -> ScopeLocal<'scope, Self> {
        let symbol = |d: &str| mc.alloc(SymbolData::public(Some(alloc::format!("Symbol.{d}").into())));
        mc.alloc(Self {
            symbols: WellKnown {
                iterator: symbol("iterator"),
                async_iterator: symbol("asyncIterator"),
                has_instance: symbol("hasInstance"),
                to_primitive: symbol("toPrimitive"),
                to_string_tag: symbol("toStringTag"),
                species: symbol("species"),
                unscopables: symbol("unscopables"),
                is_concat_spreadable: symbol("isConcatSpreadable"),
                match_: symbol("match"),
                match_all: symbol("matchAll"),
                replace: symbol("replace"),
                search: symbol("search"),
                split: symbol("split"),
                dispose: symbol("dispose"),
                async_dispose: symbol("asyncDispose"),
            },
            symbol_registry: Cow::new(mc, alloc::vec::Vec::new()),
            jobs: GcQueue::new(mc),
            rejections: GcQueue::new(mc),
            weak: GcCell::new(mc, crate::WeakState::default()),
            checkpoint: GcCell::new(mc, Checkpoint { hook: Value::Undefined, fresh: true, due: false }),
            async_context: GcCell::new(mc, Value::Undefined),
            first_realm,
        })
    }
}

/// A realm (ECMA-262 §9.3).
#[derive(Collect)]
#[collect(no_drop)]
pub struct Context<'scope> {
    /// Its number in its isolate.
    #[collect(require_static)]
    pub realm: u32,
    /// Its own handle's id.
    this: core::sync::atomic::AtomicUsize,
    pub agent: ScopeLocal<'scope, Agent<'scope>>,
    pub global: JsObject<'scope>,
    pub object_proto: JsObject<'scope>,
    pub function_proto: JsObject<'scope>,
    pub array_proto: JsObject<'scope>,
    pub string_proto: JsObject<'scope>,
    pub chars: alloc::vec::Vec<crate::JsString<'scope>>,
    pub empty: crate::JsString<'scope>,
    pub number_proto: JsObject<'scope>,
    pub boolean_proto: JsObject<'scope>,
    pub error_protos: [JsObject<'scope>; ErrorKind::ALL.len()],
    pub symbol_proto: JsObject<'scope>,
    pub iterator_proto: JsObject<'scope>,
    pub array_iterator_proto: JsObject<'scope>,
    pub string_iterator_proto: JsObject<'scope>,
    pub generator_proto: JsObject<'scope>,
    pub generator_function_proto: JsObject<'scope>,
    pub async_function_proto: JsObject<'scope>,
    pub async_generator_function_proto: JsObject<'scope>,
    pub async_iterator_proto: JsObject<'scope>,
    pub async_generator_proto: JsObject<'scope>,
    pub async_from_sync_iterator_proto: JsObject<'scope>,
    pub promise_proto: JsObject<'scope>,
    pub promise_ctor: JsObject<'scope>,
    pub error_ctor: JsObject<'scope>,
    pub regexp_proto: JsObject<'scope>,
    pub regexp_ctor: JsObject<'scope>,
    pub eval: JsObject<'scope>,
    /// `%ThrowTypeError%`: what reads and writes `caller` and `arguments` of a function and `callee` of strict arguments.
    pub throw_type_error: JsObject<'scope>,
    pub bigint_proto: JsObject<'scope>,
    pub map_proto: JsObject<'scope>,
    pub set_proto: JsObject<'scope>,
    pub weakmap_proto: JsObject<'scope>,
    pub weakset_proto: JsObject<'scope>,
    pub collection_iterator_proto: JsObject<'scope>,
    pub set_iterator_proto: JsObject<'scope>,
    pub iterator_helper_proto: JsObject<'scope>,
    pub wrap_iterator_proto: JsObject<'scope>,
    pub date_proto: JsObject<'scope>,
    pub weak_ref_proto: JsObject<'scope>,
    /// Of `DisposableStack` and of `AsyncDisposableStack`
    pub disposable_stack_protos: [JsObject<'scope>; 2],
    pub finalization_registry_proto: JsObject<'scope>,
    pub shadow_realm_proto: JsObject<'scope>,
    pub regexp_string_iterator_proto: JsObject<'scope>,
    pub array_buffer_proto: JsObject<'scope>,
    pub shared_array_buffer_proto: JsObject<'scope>,
    pub data_view_proto: JsObject<'scope>,
    pub typed_array_ctor: JsObject<'scope>,
    pub typed_array_proto: JsObject<'scope>,
    pub typed_ctors: [JsObject<'scope>; 12],
    pub typed_protos: [JsObject<'scope>; 12],
    /// Has a property for each binding at the top level of a script: the environment it is in.
    pub script_scope: JsObject<'scope>,
    pub symbols: WellKnown<'scope>,
    pub(crate) modules: GcCell<'scope, alloc::vec::Vec<crate::ModuleRecord<'scope>>>,
    pub random_state: AtomicU64,
    pub templates: Cow<'scope, alloc::collections::BTreeMap<(u32, u32), JsObject<'scope>>>,
    pub string_constants: Cow<'scope, alloc::collections::BTreeMap<(u32, u32), JsString<'scope>>>,
    pub regexp_cache: [Slot<'scope, RegExpCompiled<'scope>>; RegExpCompiled::BUCKETS],
    pub regexp_literals: [Slot<'scope, RegExpLiteralEntry<'scope>>; RegExpCompiled::BUCKETS],
    pub regexp_pristine: Cow<'scope, Option<RegExpPristine<'scope>>>,
    pub regexp_literal: Cow<'scope, crate::Static<Option<RegExpLiteral>>>,
    pub regexp_last: RegExpLast<'scope>,
    /// The time zones the builtins have read.
    pub zones: Cow<'scope, crate::Static<Option<alloc::boxed::Box<dyn core::any::Any + Send + Sync>>>>,
    pub fast_builtins: Cow<'scope, crate::Static<FastTable>>,
    /// `next` of the iterators of arrays and of strings, and `values` of arrays.
    pub builtin_nexts: Cow<'scope, [Option<JsObject<'scope>>; 3]>,
    /// The constructors of `Intl`: the first slot of each is its prototype.
    pub services: Cow<'scope, Vec<JsObject<'scope>>>,
    /// What the interfaces of `WebAssembly` share in this realm, once they are installed.
    pub web_assembly: Cow<'scope, Option<JsObject<'scope>>>,
    /// The embedder's objects for this realm. No property, prototype or binding leads here from script.
    pub host: Cow<'scope, Option<JsObject<'scope>>>,
    /// The embedder's word (`Scope::realm_host`).
    pub(crate) host_word: AtomicU64,
    /// The shape of what an iterator's `next` returns: `value`, then `done`.
    pub(crate) iter_result: crate::ShapeRef<'scope>,
    pub indexed_cache: AtomicU64,
    pub async_evaluation_order: AtomicU64,
}

#[derive(Clone, Collect)]
#[collect(no_drop)]
pub struct RegExpPristine<'scope> {
    pub shape: crate::ShapeRef<'scope>,
    pub last_index: crate::ShapeRef<'scope>,
    pub words: [(u16, Value<'scope>); 10],
    pub constructor: (u16, Value<'scope>),
    pub methods: [JsObject<'scope>; 5],
    pub species: JsObject<'scope>,
}

pub type RegExpLiteral = for<'scope, 'a> fn(&crate::Scope<'scope, 'a>, &str, u16) -> Result<Value<'scope>, crate::Error>;

#[derive(Clone, Collect)]
#[collect(no_drop)]
pub struct RegExpLiteralEntry<'scope> {
    #[collect(require_static)]
    pub ptr: usize,
    #[collect(require_static)]
    pub len: usize,
    #[collect(require_static)]
    pub flags: u16,
    pub compiled: RegExpCompiled<'scope>,
    pub shared: crate::RegExpShared<'scope>,
}

pub type Fast0 = for<'scope, 'x> fn(&mut crate::Scope<'scope, 'x>, Value<'scope>) -> Option<Value<'scope>>;

pub type Fast1 = for<'scope, 'x> fn(&mut crate::Scope<'scope, 'x>, Value<'scope>, Value<'scope>) -> Option<Value<'scope>>;

pub type Fast2 = for<'scope, 'x> fn(&mut crate::Scope<'scope, 'x>, Value<'scope>, Value<'scope>, Value<'scope>) -> Option<Value<'scope>>;

#[derive(Clone, Copy)]
pub enum FastCall {
    A0(Fast0),
    A1(Fast1),
    A2(Fast2),
}

impl FastCall {
    pub fn arity(self) -> u8 {
        match self {
            Self::A0(_) => 0,
            Self::A1(_) => 1,
            Self::A2(_) => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastOut {
    Value,
    Number,
    Bool,
}

/// What machine code does itself in place of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastInline {
    /// `push` of one value.
    Push,
    /// `Math.imul`.
    Imul,
    /// The getter of `length` of typed arrays.
    TypedLength,
}

#[derive(Clone, Copy)]
pub struct FastBuiltin {
    pub native: NativeFn,
    pub call: FastCall,
    pub out: FastOut,
    pub inline: Option<FastInline>,
}

#[derive(Clone, Copy)]
pub struct FastTable {
    len: u8,
    entries: [Option<FastBuiltin>; Self::CAP],
}

impl Default for FastTable {
    fn default() -> Self {
        Self { len: 0, entries: [None; Self::CAP] }
    }
}

impl FastTable {
    pub(crate) const CAP: usize = 24;

    pub fn push(&mut self, entry: FastBuiltin) {
        let i = usize::from(self.len);
        assert!(i < Self::CAP, "fast builtin table is full");
        self.entries[i] = Some(entry);
        self.len += 1;
    }

    pub fn get(&self, index: usize) -> Option<FastBuiltin> {
        self.entries.get(index).copied().flatten()
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, FastBuiltin)> + '_ {
        let n = usize::from(self.len);
        self.entries[..n].iter().enumerate().filter_map(|(i, e)| e.map(|e| (u32::try_from(i).unwrap_or(0), e)))
    }
}

#[derive(Clone, Collect)]
#[collect(no_drop)]
pub struct RegExpCompiled<'scope> {
    pub source: JsString<'scope>,
    pub flags: JsString<'scope>,
    pub compiled: ScopeLocal<'scope, crate::Static<alloc::boxed::Box<dyn core::any::Any + Send + Sync>>>,
}

impl RegExpCompiled<'_> {
    /// The places of each of the realm's two caches of regexes. An entry goes to the place its key names or to the one after it, so that two that name
    /// the same place do not take turns to be compiled.
    pub const BUCKETS: usize = 1024;
    const FNV: (u64, u64) = (0xcbf2_9ce4_8422_2325, 0x0100_0000_01b3);

    pub fn bucket(source: &str, flags: &str) -> usize {
        let h = source.bytes().chain([0]).chain(flags.bytes()).fold(Self::FNV.0, |h, b| (h ^ u64::from(b)).wrapping_mul(Self::FNV.1));
        usize::try_from(h % Self::BUCKETS as u64).unwrap_or(0)
    }
}

/// The last match of this realm's regular expressions, which `RegExp.$1`, `RegExp.lastMatch` and the like tell. Only what is needed
/// to find it again is kept, so that a match costs next to nothing more: hardly any script asks.
#[derive(Default, Collect)]
#[collect(no_drop)]
pub struct RegExpLast<'scope> {
    pub compiled: Slot<'scope, crate::Static<alloc::boxed::Box<dyn core::any::Any + Send + Sync>>>,
    pub subject: Slot<'scope, crate::JsStr<'scope>>,
    /// What a script set `RegExp.input` to, in force while [`RegExpLast::INPUT`] is on.
    pub input: Slot<'scope, crate::JsStr<'scope>>,
    /// Where to look for the match from, with the two flags.
    pub at: AtomicU64,
}

impl<'scope> RegExpLast<'scope> {
    /// The match is the last of all those from the place on, not the first.
    pub const FINAL: u64 = 1 << 63;
    pub const INPUT: u64 = 1 << 62;

    #[inline]
    pub fn record(&self, mc: &Mutation<'scope>, compiled: ScopeLocal<'scope, crate::Static<alloc::boxed::Box<dyn core::any::Any + Send + Sync>>>, subject: JsString<'scope>, at: u64) {
        if !self.compiled.get().is_some_and(|c| ScopeLocal::ptr_eq(c, compiled)) {
            self.compiled.set(mc.gc_scope(), Some(compiled));
        }
        self.subject.set(mc.gc_scope(), Some(subject));
        self.at.store(at, Ordering::Relaxed);
    }
}

impl fmt::Debug for Context<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Context")
    }
}

impl<'scope> Context<'scope> {
    /// The realm's module table, read only: a lookup that runs no JS (`Scope::modules` holds the
    /// same guard while a scope is at hand)
    pub fn module_table(&self) -> crate::CellRef<'_, alloc::vec::Vec<crate::ModuleRecord<'scope>>> {
        self.modules.borrow()
    }

    fn new(mc: &Mutation<'scope>, realm: u32, agent: ScopeLocal<'scope, Agent<'scope>>) -> Self {
        let object_proto = ObjectData::default().alloc(mc);
        let derived = |proto: JsObject<'scope>| ObjectData { proto: Some(proto), ..ObjectData::default() }.alloc(mc);
        let error = derived(object_proto);
        let error_protos = ErrorKind::ALL.map(|k| if k == ErrorKind::Error { error } else { derived(error) });
        let iterator_proto = derived(object_proto);
        let async_iterator_proto = derived(object_proto);
        let function_proto = derived(object_proto);
        let placeholder = |proto: JsObject<'scope>| ObjectData { kind: ObjectKind::Native(Native::function(Self::no_regexp).of_realm(realm)), proto: Some(proto), ..ObjectData::default() }.alloc(mc);
        let typed_array_ctor = placeholder(function_proto);
        let typed_array_proto = derived(object_proto);
        let array_proto = derived(object_proto);
        object_proto.get().mark_watched();
        array_proto.get().mark_watched();
        Self {
            date_proto: derived(object_proto),
            weak_ref_proto: derived(object_proto),
            disposable_stack_protos: [derived(object_proto), derived(object_proto)],
            finalization_registry_proto: derived(object_proto),
            shadow_realm_proto: derived(object_proto),
            regexp_string_iterator_proto: derived(iterator_proto),
            array_buffer_proto: derived(object_proto),
            shared_array_buffer_proto: derived(object_proto),
            data_view_proto: derived(object_proto),
            typed_array_ctor,
            typed_array_proto,
            typed_ctors: [(); 12].map(|()| placeholder(typed_array_ctor)),
            typed_protos: [(); 12].map(|()| derived(typed_array_proto)),
            symbol_proto: derived(object_proto),
            iterator_proto,
            array_iterator_proto: derived(iterator_proto),
            string_iterator_proto: derived(iterator_proto),
            generator_proto: derived(iterator_proto),
            async_iterator_proto,
            generator_function_proto: derived(function_proto),
            async_function_proto: derived(function_proto),
            async_generator_function_proto: derived(function_proto),
            async_generator_proto: derived(async_iterator_proto),
            async_from_sync_iterator_proto: derived(async_iterator_proto),
            promise_proto: derived(object_proto),
            promise_ctor: placeholder(function_proto),
            error_ctor: placeholder(function_proto),
            regexp_proto: derived(object_proto),
            regexp_ctor: placeholder(function_proto),
            eval: ObjectData { kind: ObjectKind::Native(Native::function(Self::no_eval).of_realm(realm)), proto: Some(function_proto), ..ObjectData::default() }.alloc(mc),
            throw_type_error: ObjectData { kind: ObjectKind::Native(Native::function(Self::restricted).of_realm(realm)), proto: Some(function_proto), ..ObjectData::default() }.alloc(mc),
            bigint_proto: derived(object_proto),
            map_proto: derived(object_proto),
            set_proto: derived(object_proto),
            weakmap_proto: derived(object_proto),
            weakset_proto: derived(object_proto),
            collection_iterator_proto: derived(iterator_proto),
            set_iterator_proto: derived(iterator_proto),
            iterator_helper_proto: derived(iterator_proto),
            wrap_iterator_proto: derived(iterator_proto),
            script_scope: Self::wide(ObjectData::default().alloc(mc)),
            symbols: agent.symbols,
            realm,
            this: core::sync::atomic::AtomicUsize::new(0),
            agent,
            regexp_cache: core::array::from_fn(|_| Slot::default()),
            regexp_literals: core::array::from_fn(|_| Slot::default()),
            regexp_pristine: Cow::new(mc, None),
            regexp_literal: Cow::new(mc, crate::Static(None)),
            regexp_last: RegExpLast::default(),
            zones: Cow::new(mc, crate::Static(None)),
            fast_builtins: Cow::new(mc, crate::Static(FastTable::default())),
            builtin_nexts: Cow::new(mc, [None; 3]),
            services: Cow::new(mc, Vec::new()),
            web_assembly: Cow::new(mc, None),
            host: Cow::new(mc, None),
            host_word: AtomicU64::new(0),
            iter_result: Self::iter_result_shape(mc, object_proto),
            indexed_cache: AtomicU64::new(0),
            async_evaluation_order: AtomicU64::new(0),
            modules: GcCell::new(mc, alloc::vec::Vec::new()),
            random_state: AtomicU64::new(0),
            templates: Cow::new(mc, alloc::collections::BTreeMap::new()),
            string_constants: Cow::new(mc, alloc::collections::BTreeMap::new()),
            global: Self::wide(derived(object_proto)),
            object_proto,
            function_proto,
            array_proto,
            string_proto: derived(object_proto),
            chars: (0u8..128).map(|c| crate::JsStr::alloc_known(mc, alloc::string::String::from(char::from(c)).as_str(), true)).collect(),
            empty: crate::JsStr::alloc_known(mc, "", true),
            number_proto: derived(object_proto),
            boolean_proto: derived(object_proto),
            error_protos,
        }
    }

    fn iter_result_shape(mc: &crate::Mutation<'scope>, object_proto: JsObject<'scope>) -> crate::ShapeRef<'scope> {
        let o = ObjectData::ordinary(mc, Some(object_proto), 2);
        o.set(mc, "value", Value::Undefined);
        o.set(mc, "done", Value::Undefined);
        o.get().props().shape().expect("an object with two properties has a shape")
    }

    fn wide(o: JsObject<'scope>) -> JsObject<'scope> {
        o.get().widen();
        o
    }

    fn no_regexp<'g>(a: &mut crate::Scope<'g, '_>, _: Value<'g>, _: &[Value<'g>]) -> Result<Value<'g>, crate::Error> {
        Err(a.throw(ErrorKind::Syntax, "regular expressions are not available in this realm"))
    }

    /// A function that is not strict has neither a `caller` nor `arguments`, as in an engine without this extension; for
    /// all else this throws.
    fn restricted<'g>(a: &mut crate::Scope<'g, '_>, this: Value<'g>, _: &[Value<'g>]) -> Result<Value<'g>, crate::Error> {
        if a.is_sloppy_function(this) {
            return Ok(Value::Undefined);
        }
        Err(a.throw(ErrorKind::Type, "'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions or the arguments objects for calls to them"))
    }

    fn no_eval<'g>(a: &mut crate::Scope<'g, '_>, _: Value<'g>, _: &[Value<'g>]) -> Result<Value<'g>, crate::Error> {
        Err(a.throw(ErrorKind::Type, "eval is not available in this realm"))
    }

    pub fn error_proto(&self, kind: ErrorKind) -> JsObject<'scope> {
        self.error_protos[kind as usize]
    }

    /// A handle that keeps it alive, for the code loaded in it.
    pub fn handle(&self) -> crate::Code {
        // SAFETY: `create` stores the id of this object's handle
        unsafe { crate::Code::from_id(self.this.load(Ordering::Relaxed)) }
    }

    pub fn native(&self, mc: &Mutation<'scope>, f: NativeFn) -> JsObject<'scope> {
        ObjectData { kind: ObjectKind::Native(Native::function(f).of_realm(self.realm)), proto: Some(self.function_proto), ..ObjectData::default() }.alloc(mc)
    }

    /// The prototype of what the constructor `f` makes when `new.target` has none: for a service of `Intl`, that of this realm's.
    pub fn closure_proto(&self, f: crate::ClosureFn) -> JsObject<'scope> {
        let of = |o: &JsObject<'scope>| match &o.borrow().kind {
            ObjectKind::NativeClosure(c) if core::ptr::fn_addr_eq(c.f, f) => c.slots.first()?.as_object(),
            _ => None,
        };
        self.services.get().iter().find_map(of).unwrap_or(self.object_proto)
    }

    /// A native of this realm that keeps `slots`.
    pub fn native_closure(&self, mc: &Mutation<'scope>, f: crate::ClosureFn, slots: Vec<Value<'scope>>, constructor: bool) -> JsObject<'scope> {
        let kind = ObjectKind::NativeClosure(crate::NativeClosure { f, slots, constructor, realm: self.realm });
        ObjectData { kind, proto: Some(self.function_proto), ..ObjectData::default() }.alloc(mc)
    }

    /// Gives `f` the name whose property name is `name`, see [`crate::JsStr::name`].
    pub fn name_function(&self, mc: &Mutation<'scope>, f: JsObject<'scope>, name: &str, length: Option<u32>) {
        let prop = |v: Value<'scope>| Property { slot: crate::Slot::Data(v), enumerable: false, writable: false, configurable: true };
        if let Some(n) = length {
            f.define(mc, "length", prop(f64::from(n).into()));
        }
        f.define(mc, "name", prop(Value::String(crate::JsStr::named_by(mc, name))));
    }

    pub fn named_native(&self, mc: &Mutation<'scope>, f: NativeFn, name: &str, length: u32) -> JsObject<'scope> {
        let func = self.native(mc, f);
        self.name_function(mc, func, name, Some(length));
        func
    }

    pub fn symbol_method(&self, mc: &Mutation<'scope>, target: JsObject<'scope>, key: JsSymbol<'scope>, f: NativeFn, length: u32) -> JsObject<'scope> {
        let func = self.named_native(mc, f, &alloc::format!("[{}]", key.description.as_deref().unwrap_or("")), length);
        target.borrow_mut(mc).define_symbol(key, Property::hidden(Value::Object(func)));
        func
    }

    pub fn method(&self, mc: &Mutation<'scope>, target: JsObject<'scope>, name: &str, f: NativeFn, length: u32) {
        let func = self.named_native(mc, f, name, length);
        target.define(mc, name, Property::hidden(Value::Object(func)));
    }

    pub fn add_fast(&self, mc: &Mutation<'scope>, native: NativeFn, call: FastCall, out: FastOut) {
        self.add_fast_at(mc, native, call, out, None);
    }

    pub fn add_fast_inline(&self, mc: &Mutation<'scope>, native: NativeFn, call: FastCall, out: FastOut, inline: FastInline) {
        self.add_fast_at(mc, native, call, out, Some(inline));
    }

    fn add_fast_at(&self, mc: &Mutation<'scope>, native: NativeFn, call: FastCall, out: FastOut, inline: Option<FastInline>) {
        self.fast_builtins.update_with(mc, |table| {
            let mut table = *table;
            table.push(FastBuiltin { native, call, out, inline });
            (table, ())
        });
    }

    pub fn indexed_fast(&self) -> bool {
        let stamp = crate::indexed_stamp();
        let cached = self.indexed_cache.load(Ordering::Relaxed);
        if stamp != 0 && stamp < 1 << 63 && cached & ((1 << 63) - 1) == stamp {
            return cached >> 63 != 0;
        }
        self.indexed_refill(stamp)
    }

    #[cold]
    #[inline(never)]
    fn indexed_refill(&self, stamp: u64) -> bool {
        let clean = self.array_proto.get().anchors_plain_arrays(self.object_proto);
        if stamp != 0 && stamp < 1 << 63 && crate::indexed_stamp() == stamp {
            self.indexed_cache.store(stamp | (u64::from(clean) << 63), Ordering::Relaxed);
        }
        clean
    }
}

pub trait Intrinsics {
    fn install<'scope>(&self, mc: &Mutation<'scope>, context: &Context<'scope>);
}

impl<'scope> Context<'scope> {
    /// The context of number `realm`, of `agent` or else of a new one.
    pub(super) fn create(mc: &Mutation<'scope>, intrinsics: &dyn Intrinsics, realm: u32, agent: Option<ScopeLocal<'scope, Agent<'scope>>>) -> ScopeLocal<'scope, Self> {
        let handle = mc.gc_scope().alloc_handle(Self::new(mc, realm, agent.unwrap_or_else(|| Agent::new(mc, realm))));
        let context = handle.get();
        context.this.store(handle.id(), Ordering::Relaxed);
        intrinsics.install(mc, context.get());
        context
    }
}
