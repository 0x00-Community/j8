use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::fmt;
use core::ptr::NonNull;

use paragc::Ephemerons;

use crate::{JsObject, Mutation, Object, ScopeLocal, Static, SymbolData, Trace, Tracer, Value, ValueKind, Weak};

paragc::brand!(pub ObjectBrand = for<'heap, 'scope> Object<'scope>);
paragc::brand!(pub SymbolBrand = for<'heap, 'scope> SymbolData);

pub enum WeakTarget<'scope> {
    Object(Weak<'scope, ObjectBrand>),
    Symbol(Weak<'scope, SymbolBrand>),
}

unsafe impl Trace for WeakTarget<'_> {
    const NO_EDGES: bool = true;

    fn trace(&self, _: &mut Tracer<'_>) {}
}

impl fmt::Debug for WeakTarget<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_cleared() { "WeakTarget(cleared)" } else { "WeakTarget" })
    }
}

impl<'scope> WeakTarget<'scope> {
    pub fn new(mc: &Mutation<'scope>, v: Value<'scope>) -> Option<Self> {
        match v.kind() {
            ValueKind::Object(o) => Some(Self::Object(mc.weak::<ObjectBrand>(o))),
            ValueKind::Symbol(s) => Some(Self::Symbol(mc.weak::<SymbolBrand>(s))),
            _ => None,
        }
    }

    pub fn get(&self, mc: &Mutation<'scope>) -> Option<Value<'scope>> {
        match self {
            Self::Object(w) => mc.upgrade(w).map(Value::from),
            Self::Symbol(w) => mc.upgrade(w).map(Value::from),
        }
    }

    pub fn is_cleared(&self) -> bool {
        match self {
            Self::Object(w) => w.is_cleared(),
            Self::Symbol(w) => w.is_cleared(),
        }
    }
}

fn address(v: Value<'_>) -> Option<usize> {
    match v.kind() {
        ValueKind::Object(o) => Some(ScopeLocal::as_ptr(o).cast::<u8>() as usize),
        ValueKind::Symbol(s) => Some(ScopeLocal::as_ptr(s).cast::<u8>() as usize),
        _ => None,
    }
}

type Index = hashbrown::HashMap<usize, u32, core::hash::BuildHasherDefault<rustc_hash::FxHasher>>;

#[derive(Debug)]
struct Entry<'scope> {
    key: Value<'scope>,
    value: Value<'scope>,
}

/// The entries of a weak collection: a value lives only as long as its key does. A collection drops the entries of dead
/// keys itself; one that moves keys leaves `index` stale for the next use.
#[derive(Debug, Default)]
struct Entries<'scope> {
    list: Vec<Option<Entry<'scope>>>,
    index: Static<Index>,
    holes: usize,
    moved: bool,
}

/// Boxed: the collector goes on from its address while the object holding the table may move.
#[derive(Default)]
pub struct WeakTable<'scope>(Box<UnsafeCell<Entries<'scope>>>);

unsafe impl Send for WeakTable<'_> {}
unsafe impl Sync for WeakTable<'_> {}

impl fmt::Debug for WeakTable<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WeakTable")
    }
}

unsafe impl Ephemerons for Entries<'_> {
    fn live(&mut self, entry: u32, t: &mut Tracer<'_>) {
        unsafe { Self::relocate(NonNull::from(self), entry, t) };
    }

    fn dead(&mut self, entry: u32) {
        let Some(e) = self.list[entry as usize].take() else { return };
        self.holes += 1;
        if let Some(at) = address(e.key)
            && self.index.0.get(&at) == Some(&entry)
        {
            self.index.0.remove(&at);
        }
    }
}

impl Entries<'_> {
    unsafe fn relocate(table: NonNull<Self>, entry: u32, t: &mut Tracer<'_>) {
        let Some(e) = (unsafe { &mut (&mut (*table.as_ptr()).list)[entry as usize] }) else { return };
        let before = address(e.key);
        if t.weak_key_relocate(table, entry, &mut e.key) {
            t.weak_value_relocate(&mut e.value);
            if address(e.key) != before {
                unsafe { (*table.as_ptr()).moved = true };
            }
        }
    }

    fn reindex(&mut self) {
        self.moved = false;
        self.index.0.clear();
        for (i, e) in (0..).zip(&self.list) {
            if let Some(at) = e.as_ref().and_then(|e| address(e.key)) {
                self.index.0.insert(at, i);
            }
        }
    }
}

unsafe impl Trace for WeakTable<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        let table = NonNull::from(&*self.0).cast::<Entries<'_>>();
        for (i, e) in (0..).zip(unsafe { &(*self.0.get()).list }) {
            if let Some(e) = e
                && t.weak_key(table, i, &e.key)
            {
                t.weak_value(&e.value);
            }
        }
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        let count = self.0.get_mut().list.len();
        let table = NonNull::from(&*self.0).cast::<Entries<'_>>();
        for (i, _) in (0..).zip(0..count) {
            unsafe { Entries::relocate(table, i, t) };
        }
    }
}

impl<'scope> WeakTable<'scope> {
    fn entries(&mut self) -> &mut Entries<'scope> {
        let entries = self.0.get_mut();
        if entries.holes * 2 > entries.list.len() {
            entries.list.retain(Option::is_some);
            entries.holes = 0;
            entries.reindex();
        } else if entries.moved {
            entries.reindex();
        }
        entries
    }

    pub fn get(&mut self, key: Value<'scope>) -> Option<Value<'scope>> {
        let at = address(key)?;
        let entries = self.entries();
        let i = *entries.index.0.get(&at)?;
        entries.list[i as usize].as_ref().map(|e| e.value)
    }

    pub fn has(&mut self, key: Value<'scope>) -> bool {
        address(key).is_some_and(|at| self.entries().index.0.contains_key(&at))
    }

    pub fn set(&mut self, mc: &Mutation<'scope>, key: Value<'scope>, value: Value<'scope>) {
        let Some(at) = address(key) else { return };
        key.stick(mc);
        value.stick(mc);
        let entries = self.entries();
        if let Some(&i) = entries.index.0.get(&at) {
            if let Some(e) = &mut entries.list[i as usize] {
                e.value = value;
            }
            return;
        }
        entries.index.0.insert(at, u32::try_from(entries.list.len()).expect("a weak collection holds under 2^32 entries"));
        entries.list.push(Some(Entry { key, value }));
    }

    pub fn delete(&mut self, key: Value<'scope>) -> bool {
        let Some(at) = address(key) else { return false };
        let entries = self.entries();
        let Some(i) = entries.index.0.remove(&at) else { return false };
        entries.list[i as usize] = None;
        entries.holes += 1;
        true
    }
}

#[derive(Debug)]
pub struct RegistryCell<'scope> {
    pub target: WeakTarget<'scope>,
    pub held: Value<'scope>,
    pub token: Option<WeakTarget<'scope>>,
}

unsafe impl Trace for RegistryCell<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.held.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.held.relocate(t);
    }
}

#[derive(Default)]
pub struct WeakState<'scope> {
    pub kept: Vec<Value<'scope>>,
    pub registries: Vec<Weak<'scope, ObjectBrand>>,
    pub scanned: u64,
}

unsafe impl Trace for WeakState<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.kept.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.kept.relocate(t);
    }
}

impl fmt::Debug for WeakState<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakState").field("kept", &self.kept.len()).field("registries", &self.registries.len()).finish()
    }
}

impl<'scope> WeakState<'scope> {
    pub fn registry(&mut self, mc: &Mutation<'scope>, o: JsObject<'scope>) {
        self.registries.push(mc.weak::<ObjectBrand>(o));
    }
}

impl<'scope> crate::Scope<'scope, '_> {
    pub fn keep_during_job(&self, v: Value<'scope>) {
        self.context.weak.borrow_mut(self.mc).kept.push(v);
    }

    pub fn track_registry(&self, o: JsObject<'scope>) {
        self.context.weak.borrow_mut(self.mc).registry(self.mc, o);
    }

    pub(crate) fn finalization_due(&mut self) -> bool {
        let generation = self.mc.generation();
        let live: Vec<JsObject<'scope>> = {
            let mut w = self.context.weak.borrow_mut(self.mc);
            w.kept.clear();
            if w.scanned == generation {
                return false;
            }
            w.scanned = generation;
            let mut live = Vec::new();
            w.registries.retain(|r| self.mc.upgrade(r).map(|o| live.push(o)).is_some());
            live
        };
        let mut queued = false;
        for registry in live {
            let mut cleared = Vec::new();
            if let crate::ObjectKind::FinalizationRegistry { cells, .. } = &mut registry.borrow_mut(self.mc).kind {
                cells.retain(|c| {
                    let dead = c.target.is_cleared();
                    if dead {
                        cleared.push(c.held);
                    }
                    !dead
                });
                for c in cells.iter_mut() {
                    if c.token.as_ref().is_some_and(WeakTarget::is_cleared) {
                        c.token = None;
                    }
                }
            }
            for held in cleared {
                self.enqueue_job(crate::Job::Cleanup { registry, held });
                queued = true;
            }
        }
        queued
    }
}
