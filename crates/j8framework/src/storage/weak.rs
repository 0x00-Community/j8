use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::fmt;
use core::ptr::NonNull;

use paragc::{Ephemerons, WeakEdge};

use crate::{JsObject, Mutation, Object, SymbolData, Trace, Tracer, Value, ValueKind, Weak};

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

type Index = hashbrown::HashMap<usize, u32, core::hash::BuildHasherDefault<rustc_hash::FxHasher>>;

/// Fewer entries than this keep the room they have.
const ROOM: usize = 16;

/// The entries of a [`WeakTable`], with holes where one was deleted or its key died. The collector names an entry by its position, so entries change
/// places only between collections.
#[derive(Default)]
struct Entries<'scope> {
    list: Vec<Option<(Value<'scope>, Value<'scope>)>>,
    /// The position of a key by its address, which the collector keeps right when it moves the key
    index: Index,
    holes: usize,
}

impl<'scope> Entries<'scope> {
    fn address(key: Value<'scope>) -> Option<usize> {
        key.data().map(|at| at.as_ptr().addr())
    }

    fn at(&self, key: Value<'scope>) -> Option<usize> {
        self.index.get(&Self::address(key)?).map(|&i| i as usize)
    }

    fn position(i: usize) -> u32 {
        u32::try_from(i).expect("fewer entries than addresses")
    }

    fn remove(&mut self, i: usize) -> bool {
        let Some((key, _)) = self.list[i].take() else { return false };
        if let Some(at) = Self::address(key) {
            self.index.remove(&at);
        }
        self.holes += 1;
        true
    }

    fn close_holes(&mut self) {
        if self.holes * 2 <= self.list.len() {
            return;
        }
        self.list.retain(Option::is_some);
        self.holes = 0;
        if self.list.capacity() > 4 * self.list.len().max(ROOM) {
            self.list.shrink_to(2 * self.list.len());
        }
        self.index.clear();
        self.index.extend(self.list.iter().flatten().enumerate().filter_map(|(i, (key, _))| Some((Self::address(*key)?, Self::position(i)))));
        self.index.shrink_to(2 * self.list.len());
    }

    /// Follow entry `i` to where its key and value are now. Nothing when its key was not reached so far: then `live` or `dead` settles the entry.
    fn follow(table: NonNull<Self>, i: usize, t: &mut Tracer<'_>) {
        let entries = unsafe { &mut *table.as_ptr() };
        let Some((key, value)) = &mut entries.list[i] else { return };
        let old = Self::address(*key);
        if !t.weak_key_relocate(table, Self::position(i), key) {
            return;
        }
        t.weak_value_relocate(value);
        let new = Self::address(*key);
        if let (Some(old), Some(new)) = (old, new)
            && old != new
        {
            entries.index.remove(&old);
            entries.index.insert(new, Self::position(i));
        }
    }
}

unsafe impl Ephemerons for Entries<'_> {
    fn live(&mut self, entry: u32, t: &mut Tracer<'_>) {
        Self::follow(NonNull::from(self), entry as usize, t);
    }

    fn dead(&mut self, entry: u32) {
        self.remove(entry as usize);
    }
}

/// What a `WeakMap` or `WeakSet` holds: a value lives only while its key does, and does not keep its key alive, however it reaches it.
#[derive(Default)]
pub struct WeakTable<'scope>(UnsafeCell<Entries<'scope>>);

unsafe impl Sync for WeakTable<'_> {}

impl fmt::Debug for WeakTable<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakTable").field("entries", &(self.entries().list.len() - self.entries().holes)).finish()
    }
}

/// The table must stay where it is while a collection runs (see [`Ephemerons`]): a [`crate::Collection`] has it in a box.
unsafe impl Trace for WeakTable<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        let table = unsafe { NonNull::new_unchecked(self.0.get()) };
        for (i, entry) in self.entries().list.iter().enumerate() {
            if let Some((key, value)) = entry
                && t.weak_key(table, Entries::position(i), key)
            {
                t.weak_value(value);
            }
        }
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        let table = unsafe { NonNull::new_unchecked(self.0.get()) };
        for i in 0..self.entries().list.len() {
            Entries::follow(table, i, t);
        }
    }
}

impl<'scope> WeakTable<'scope> {
    fn entries(&self) -> &Entries<'scope> {
        unsafe { &*self.0.get() }
    }

    pub fn get(&self, key: Value<'scope>) -> Option<Value<'scope>> {
        let entries = self.entries();
        entries.list[entries.at(key)?].map(|(_, value)| value)
    }

    pub fn has(&self, key: Value<'scope>) -> bool {
        self.entries().at(key).is_some()
    }

    /// `key` is an object or a symbol.
    pub fn set(&mut self, mc: &Mutation<'scope>, key: Value<'scope>, value: Value<'scope>) {
        let Some(address) = Entries::address(key) else { return };
        mc.stick(value);
        let entries = self.0.get_mut();
        if let Some(i) = entries.at(key) {
            entries.list[i] = Some((key, value));
            return;
        }
        mc.stick(key);
        entries.close_holes();
        entries.index.insert(address, Entries::position(entries.list.len()));
        entries.list.push(Some((key, value)));
    }

    pub fn delete(&mut self, key: Value<'scope>) -> bool {
        let entries = self.0.get_mut();
        let deleted = entries.at(key).is_some_and(|i| entries.remove(i));
        entries.close_holes();
        deleted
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
        self.context.agent.weak.borrow_mut(self.mc).kept.push(v);
    }

    pub fn track_registry(&self, o: JsObject<'scope>) {
        self.context.agent.weak.borrow_mut(self.mc).registry(self.mc, o);
    }

    pub(crate) fn finalization_due(&mut self) -> bool {
        let generation = self.mc.generation();
        let live: Vec<JsObject<'scope>> = {
            let mut w = self.context.agent.weak.borrow_mut(self.mc);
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
