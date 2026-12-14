use alloc::vec::Vec;
use core::fmt;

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

type Index = hashbrown::HashMap<usize, usize, core::hash::BuildHasherDefault<rustc_hash::FxHasher>>;

#[derive(Debug)]
struct Entry<'scope> {
    key: WeakTarget<'scope>,
    value: Value<'scope>,
    at: usize,
}

#[derive(Debug)]
pub struct WeakTable<'scope> {
    entries: Vec<Option<Entry<'scope>>>,
    index: Static<Index>,
    checked: u64,
    holes: usize,
}

unsafe impl Trace for WeakTable<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        for e in self.entries.iter().flatten() {
            e.value.trace(t);
        }
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        for e in self.entries.iter_mut().flatten() {
            e.value.relocate(t);
        }
    }
}

impl Default for WeakTable<'_> {
    fn default() -> Self {
        Self { entries: Vec::new(), index: Static(Index::default()), checked: 0, holes: 0 }
    }
}

impl<'scope> WeakTable<'scope> {
    fn fresh(&mut self, mc: &Mutation<'scope>) {
        if self.checked != mc.generation() {
            self.checked = mc.generation();
            let mut moved = Vec::new();
            for (i, slot) in self.entries.iter_mut().enumerate() {
                let Some(e) = slot else { continue };
                match e.key.get(mc).and_then(address) {
                    Some(now) if now == e.at => {}
                    now => {
                        if self.index.0.get(&e.at) == Some(&i) {
                            self.index.0.remove(&e.at);
                        }
                        match now {
                            Some(now) => {
                                e.at = now;
                                moved.push(i);
                            }
                            None => {
                                *slot = None;
                                self.holes += 1;
                            }
                        }
                    }
                }
            }
            for i in moved {
                if let Some(e) = &self.entries[i] {
                    self.index.0.insert(e.at, i);
                }
            }
        }
        if self.holes * 2 > self.entries.len() {
            self.entries.retain(Option::is_some);
            self.holes = 0;
            self.index.0.clear();
            for (i, e) in self.entries.iter().flatten().enumerate() {
                self.index.0.insert(e.at, i);
            }
        }
    }

    pub fn get(&mut self, mc: &Mutation<'scope>, key: Value<'scope>) -> Option<Value<'scope>> {
        let at = address(key)?;
        self.fresh(mc);
        let i = *self.index.0.get(&at)?;
        self.entries[i].as_ref().map(|e| e.value)
    }

    pub fn has(&mut self, mc: &Mutation<'scope>, key: Value<'scope>) -> bool {
        let Some(at) = address(key) else { return false };
        self.fresh(mc);
        self.index.0.contains_key(&at)
    }

    pub fn set(&mut self, mc: &Mutation<'scope>, key: Value<'scope>, value: Value<'scope>) {
        let Some(at) = address(key) else { return };
        self.fresh(mc);
        if let Some(&i) = self.index.0.get(&at) {
            if let Some(e) = &mut self.entries[i] {
                e.value = value;
            }
            return;
        }
        let Some(key) = WeakTarget::new(mc, key) else { return };
        self.index.0.insert(at, self.entries.len());
        self.entries.push(Some(Entry { key, value, at }));
    }

    pub fn delete(&mut self, mc: &Mutation<'scope>, key: Value<'scope>) -> bool {
        let Some(at) = address(key) else { return false };
        self.fresh(mc);
        let Some(i) = self.index.0.remove(&at) else { return false };
        self.entries[i] = None;
        self.holes += 1;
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
