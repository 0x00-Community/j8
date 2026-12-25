//! The entries of Map, Set, WeakMap and WeakSet.

use super::object::{JsObject, ObjectData, ObjectKind};
use crate::ValueKind;
use crate::{Mutation, ScopeLocal};
use crate::{SmallStr, Value};
use alloc::boxed::Box;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MapKey {
    Undefined,
    Null,
    Bool(bool),
    Number(u64),
    String(SmallStr),
    BigInt(Box<str>),
    Ref(usize),
}

impl From<Value<'_>> for MapKey {
    fn from(v: Value<'_>) -> Self {
        match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => MapKey::Undefined,
            ValueKind::Null => MapKey::Null,
            ValueKind::Bool(b) => MapKey::Bool(b),
            ValueKind::Number(x) if x.is_nan() => MapKey::Number(f64::NAN.to_bits()),
            ValueKind::Number(x) => MapKey::Number((x + 0.0).to_bits()),
            ValueKind::String(s) => MapKey::String(crate::SmallStr::from(s.name())),
            ValueKind::BigInt(b) => MapKey::BigInt(alloc::format!("{}", b.0).into()),
            ValueKind::Symbol(s) => MapKey::Ref(ScopeLocal::as_ptr(s) as usize),
            ValueKind::Object(o) => MapKey::Ref(ScopeLocal::as_ptr(o).cast::<u8>() as usize),
        }
    }
}

/// Entries are kept in insertion order with deleted ones left as holes, so positions stay put for iterators; once holes are
/// at least half of them (and more than [`COMPACT_MIN`]) they are compacted. Iterators keep up through eras: an iterator
/// (or a running forEach) holds the era current when it last looked, and a compaction or clear closes the current era with
/// the [`Shift`] it made and links it to the next one. An iterator then walks the chain on its next step, shifting its position.
/// Eras nobody holds any more are garbage: only iterators point at old ones.
#[derive(Debug)]
pub struct Collection<'scope> {
    entries: Vec<Option<(Value<'scope>, Value<'scope>)>>,
    index: crate::Static<hashbrown::HashMap<MapKey, usize, core::hash::BuildHasherDefault<rustc_hash::FxHasher>>>,
    pub size: usize,
    pub weak: bool,
    table: Option<Box<crate::WeakTable<'scope>>>,
    era: Option<JsObject<'scope>>,
}

/// Fewer holes than this are never compacted (small collections churn without moving anything).
const COMPACT_MIN: usize = 16;

/// What closing an era did to entry positions.
#[derive(Debug, Default)]
pub enum Shift {
    /// The era is still current
    #[default]
    Open,
    /// Every entry was removed
    Cleared,
    /// The holes at these positions (ascending) were compacted away
    Removed(Box<[u32]>),
}

impl Shift {
    /// Where position `i` (the next one to look at) is after this shift.
    fn apply(&self, i: usize) -> usize {
        match self {
            Shift::Open => i,
            Shift::Cleared => 0,
            Shift::Removed(gone) => i - gone.partition_point(|&g| (g as usize) < i),
        }
    }
}

unsafe impl crate::Trace for Collection<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.entries.trace(t);
        self.era.trace(t);
        if let Some(w) = &self.table {
            w.trace(t);
        }
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        crate::Trace::relocate(&mut self.era, t);
        if let Some(w) = &mut self.table {
            w.relocate(t);
        }
        for (i, entry) in self.entries.iter_mut().enumerate() {
            let Some((k, v)) = entry else { continue };
            let old = matches!(k.kind(), ValueKind::Object(_) | ValueKind::Symbol(_)).then(|| MapKey::from(*k));
            crate::Trace::relocate(k, t);
            crate::Trace::relocate(v, t);
            if let Some(old) = old {
                let new = MapKey::from(*k);
                if new != old {
                    self.index.0.remove(&old);
                    self.index.0.insert(new, i);
                }
            }
        }
    }
}

impl<'scope> Collection<'scope> {
    pub fn new(weak: bool) -> Self {
        Self { entries: Vec::new(), index: crate::Static(hashbrown::HashMap::default()), size: 0, weak, table: weak.then(Box::default), era: None }
    }

    pub fn weak_table(&self) -> Option<&crate::WeakTable<'scope>> {
        self.table.as_deref()
    }

    pub fn weak_table_mut(&mut self) -> Option<&mut crate::WeakTable<'scope>> {
        self.table.as_deref_mut()
    }

    pub fn entries(&self) -> &[Option<(Value<'scope>, Value<'scope>)>] {
        &self.entries
    }

    pub fn get(&self, key: Value<'scope>) -> Option<Value<'scope>> {
        let i = *self.index.0.get(&MapKey::from(key))?;
        self.entries[i].map(|(_, v)| v)
    }

    pub fn has(&self, key: Value<'scope>) -> bool {
        self.index.0.contains_key(&MapKey::from(key))
    }

    pub fn set(&mut self, key: Value<'scope>, value: Value<'scope>) {
        let key = match key.kind() {
            ValueKind::Number(x) => Value::Number(x + 0.0),
            k => k.into(),
        };
        match self.index.0.entry(MapKey::from(key)) {
            hashbrown::hash_map::Entry::Occupied(e) => {
                let i = *e.get();
                self.entries[i] = Some((key, value));
            }
            hashbrown::hash_map::Entry::Vacant(e) => {
                e.insert(self.entries.len());
                self.entries.push(Some((key, value)));
                self.size += 1;
            }
        }
    }

    pub fn delete(&mut self, mc: &Mutation<'scope>, key: Value<'scope>) -> bool {
        let Some(i) = self.index.0.remove(&MapKey::from(key)) else { return false };
        self.entries[i] = None;
        self.size -= 1;
        let holes = self.entries.len() - self.size;
        if holes > COMPACT_MIN && holes * 2 >= self.entries.len() {
            self.compact(mc);
        }
        true
    }

    pub fn clear(&mut self, mc: &Mutation<'scope>) {
        self.close_era(mc, Shift::Cleared);
        self.entries = Vec::new();
        self.index.0.clear();
        self.size = 0;
    }

    fn compact(&mut self, mc: &Mutation<'scope>) {
        if self.era.is_some() {
            let gone = self.entries.iter().enumerate().filter(|(_, e)| e.is_none()).map(|(i, _)| u32::try_from(i).unwrap_or(u32::MAX)).collect();
            self.close_era(mc, Shift::Removed(gone));
        }
        self.entries.retain(Option::is_some);
        if self.entries.capacity() > 4 * self.entries.len().max(COMPACT_MIN) {
            self.entries.shrink_to(2 * self.entries.len());
        }
        for (i, (k, _)) in self.entries.iter().flatten().enumerate() {
            if let Some(at) = self.index.0.get_mut(&MapKey::from(*k)) {
                *at = i;
            }
        }
    }

    /// Close the current era (if an iterator ever took one) with `shift` and open the next.
    fn close_era(&mut self, mc: &Mutation<'scope>, shift: Shift) {
        let Some(era) = self.era else { return };
        let next = Self::new_era(mc);
        era.borrow_mut(mc).kind = ObjectKind::CollectionEra { shift, next: Some(next) };
        self.era = Some(next);
    }

    fn new_era(mc: &Mutation<'scope>) -> JsObject<'scope> {
        ObjectData { kind: ObjectKind::CollectionEra { shift: Shift::Open, next: None }, ..ObjectData::default() }.alloc(mc)
    }

    /// The current era, for an iterator or forEach starting now.
    pub fn era(&mut self, mc: &Mutation<'scope>) -> JsObject<'scope> {
        *self.era.get_or_insert_with(|| Self::new_era(mc))
    }

    /// Follow `era` to the current one, shifting position `i` (the next one to look at) through every compaction or clear since.
    pub fn catch_up(mut era: JsObject<'scope>, mut i: usize) -> (JsObject<'scope>, usize) {
        loop {
            let next = match &era.borrow().kind {
                ObjectKind::CollectionEra { shift, next: Some(next) } => {
                    i = shift.apply(i);
                    *next
                }
                _ => return (era, i),
            };
            era = next;
        }
    }
}
