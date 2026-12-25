use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

use j8bytecode::{Decoded, OperandValue, WasmBytecode, WasmStorageType, WasmValType};
use j8framework::paragc::WORD_POINTER_MIN;
use j8framework::{Charge, Collect, IsoCell, Limits, Mutation, ScopeLocal, Static, WordSlot};

use super::entity::{Held, Ptr, WasmInstance, WasmTag};
use super::types::{Field, Hierarchy, Layout};
use super::{Slot, WasmStore, WasmTrap};

const I31_TAG: u64 = 1 << 62;
const HOST_TAG: u64 = 1 << 61;
const I31_MASK: u64 = (1 << 31) - 1;
const I31_SIGN: u32 = 1 << 30;
const HOST_MASK: u64 = HOST_TAG - 1;
const BYTE_MASK: u64 = 0xff;
const SHORT_MASK: u64 = 0xffff;
const EXCEPTION: u32 = u32::MAX;
pub const BOX: u32 = u32::MAX - 1;

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmObject<'scope> {
    head: u32,
    len: u32,
    aux: WordSlot<'scope>,
    js: WordSlot<'scope>,
    refs: Box<[WordSlot<'scope>]>,
    data: Box<[IsoCell<u64>]>,
    /// for the bytes of the two
    charge: Static<Option<Charge>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    Null,
    I31(i32),
    Host(u32),
    Object(u64),
    Func(u64),
    Js(u64),
}

impl Word {
    pub fn decode(w: u64, h: Hierarchy) -> Self {
        match w {
            0 => Self::Null,
            _ if h == Hierarchy::Func => Self::Func(w),
            _ if Ptr::is_wasm(w) => Self::Object(w),
            _ if w >= WORD_POINTER_MIN => Self::Js(w),
            _ if w & I31_TAG != 0 => {
                let v = u32::try_from(w & I31_MASK).unwrap_or(0);
                Self::I31(if v & I31_SIGN == 0 { v.cast_signed() } else { (v | !u32::try_from(I31_MASK).unwrap_or(0)).cast_signed() })
            }
            _ => Self::Host(u32::try_from(w & HOST_MASK).unwrap_or(u32::MAX)),
        }
    }
}

impl From<Word> for u64 {
    fn from(w: Word) -> Self {
        match w {
            Word::Null => 0,
            Word::I31(v) => I31_TAG | (u64::from(v.cast_unsigned()) & I31_MASK),
            Word::Host(n) => HOST_TAG | u64::from(n),
            Word::Object(w) | Word::Func(w) | Word::Js(w) => w,
        }
    }
}

impl<'scope> WasmObject<'scope> {
    pub fn get(w: u64) -> Option<&'scope Self> {
        Ptr::get(w)
    }

    pub fn head(&self) -> u32 {
        self.head
    }

    pub fn aux(&self) -> u64 {
        self.aux.get()
    }

    pub fn js(&self) -> &WordSlot<'scope> {
        &self.js
    }

    pub fn length(&self) -> u32 {
        self.len
    }

    pub fn is_box(&self) -> bool {
        self.head == BOX
    }

    pub fn boxed(&self) -> u64 {
        self.data.first().map_or(0, IsoCell::get)
    }

    pub fn boxed_value(mc: &Mutation<'scope>, bits: u64) -> u64 {
        Ptr::of(mc.alloc(Self { head: BOX, len: 0, aux: WordSlot::new(0), js: WordSlot::new(0), refs: Box::new([]), data: Box::new([IsoCell::new(bits)]), charge: Static(None) }))
    }

    /// The bytes that `n` elements of `layout` take outside the heap.
    fn bytes(n: u32, layout: &Layout) -> usize {
        let each = layout.refs as usize * size_of::<WordSlot<'scope>>() + layout.words as usize * size_of::<u64>();
        (n.max(1) as usize).saturating_mul(each)
    }

    fn cells<T>(n: usize, zero: impl Fn() -> T) -> Option<Box<[T]>> {
        let mut cells = Vec::new();
        cells.try_reserve_exact(n).ok()?;
        cells.extend(core::iter::repeat_with(zero).take(n));
        Some(cells.into())
    }

    /// None when the system has no memory for its fields.
    fn make(mc: &Mutation<'scope>, head: u32, aux: u64, len: u32, layout: &Layout, held: Held) -> Option<u64> {
        let n = len.max(1) as usize;
        let refs = Self::cells((layout.refs as usize).checked_mul(n)?, || WordSlot::new(0))?;
        let data = Self::cells((layout.words as usize).checked_mul(n)?, || IsoCell::new(0))?;
        Some(Ptr::of(mc.alloc(Self { head, len, aux: WordSlot::new(aux), js: WordSlot::new(0), refs, data, charge: Static(held.0) })))
    }

    /// An object of `len` elements, all zero or null; a trap when `limits` or the system has no room for it.
    pub fn alloc(mc: &Mutation<'scope>, limits: Option<&Limits<'_>>, head: u32, len: u32, layout: &Layout) -> Result<u64, WasmTrap> {
        Held::of(mc, limits, Self::bytes(len, layout)).and_then(|held| Self::make(mc, head, 0, len, layout, held)).ok_or(WasmTrap::OutOfMemory)
    }

    pub fn exception(mc: &Mutation<'scope>, limits: Option<&Limits<'_>>, tag: ScopeLocal<'scope, WasmTag<'scope>>, layout: &Layout) -> u64 {
        let held = Held::few(mc, limits, Self::bytes(1, layout));
        Self::make(mc, EXCEPTION, Ptr::of(tag), 1, layout, held).expect("memory for the parameters of a function")
    }

    fn at(f: Field, i: u32, layout: &Layout) -> usize {
        (f.index + i * if f.is_ref { layout.refs } else { layout.words }) as usize
    }

    pub fn read(&self, f: Field, i: u32, layout: &Layout) -> (u64, u128) {
        let at = Self::at(f, i, layout);
        if f.is_ref {
            (self.refs[at].get(), 0)
        } else if f.is_vector() {
            let (lo, hi) = (self.data[at].get(), self.data[at + 1].get());
            (lo, u128::from(lo) | (u128::from(hi) << u64::BITS))
        } else {
            (self.data[at].get(), 0)
        }
    }

    pub fn write(&self, mc: &Mutation<'scope>, f: Field, i: u32, layout: &Layout, (s, v): (u64, u128)) {
        let at = Self::at(f, i, layout);
        match f.storage {
            _ if f.is_ref => self.refs[at].set(mc.gc_scope(), s),
            WasmStorageType::I8 => self.data[at].set(s & BYTE_MASK),
            WasmStorageType::I16 => self.data[at].set(s & SHORT_MASK),
            WasmStorageType::Val(WasmValType::I32 | WasmValType::F32) => self.data[at].set(s & u64::from(u32::MAX)),
            WasmStorageType::Val(WasmValType::V128) => {
                self.data[at].set(u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0));
                self.data[at + 1].set(u64::try_from(v >> u64::BITS).unwrap_or(0));
            }
            WasmStorageType::Val(_) => self.data[at].set(s),
        }
    }
}

pub struct Objects<'a, 'b, 'scope> {
    pub store: &'a mut WasmStore<'b, 'scope>,
    pub fp: usize,
    pub instance: &'scope WasmInstance<'scope>,
}

impl Objects<'_, '_, '_> {
    fn reg(&self, r: OperandValue) -> (u64, u128) {
        let at = self.fp + usize::try_from(r).unwrap_or(0);
        (self.store.stack[at], self.store.vstack[at])
    }

    fn set(&mut self, r: OperandValue, (s, v): (u64, u128)) {
        let at = self.fp + usize::try_from(r).unwrap_or(0);
        self.store.stack[at] = s;
        self.store.vstack[at] = v;
    }

    fn ty(&self, t: OperandValue) -> u32 {
        self.instance.ty(usize::try_from(t).unwrap_or(0))
    }

    fn layout(&self, id: u32) -> Arc<Layout> {
        self.store.registry().get(id).layout.clone()
    }

    fn alloc(&self, id: u32, n: u32, layout: &Layout) -> Result<u64, WasmTrap> {
        WasmObject::alloc(self.store.mc, self.store.limits.as_ref(), id, n, layout)
    }

    fn array(&self, t: OperandValue) -> (u32, Field) {
        let id = self.ty(t);
        (id, self.layout(id).fields[0])
    }

    fn object<'s>(w: u64, null: WasmTrap) -> Result<&'s WasmObject<'s>, WasmTrap> {
        WasmObject::get(w).ok_or(null)
    }

    fn range(len: u32, at: u64, n: u64) -> Result<(u32, u32), WasmTrap> {
        let (at, n) = (Slot(at).u32(), Slot(n).u32());
        match at.checked_add(n) {
            Some(e) if e <= len => Ok((at, n)),
            _ => Err(WasmTrap::OutOfBoundsArray),
        }
    }

    fn unpack(f: Field, s: u64, signed: bool) -> u64 {
        let (bits, mask) = match f.storage {
            WasmStorageType::I8 => (u8::BITS, BYTE_MASK),
            WasmStorageType::I16 => (u16::BITS, SHORT_MASK),
            WasmStorageType::Val(_) => return s,
        };
        let s = s & mask;
        if signed && s >> (bits - 1) != 0 { (s | !mask) & u64::from(u32::MAX) } else { s }
    }

    fn element(f: Field, bytes: &[u8]) -> (u64, u128) {
        let mut b = [0u8; 16];
        b[..bytes.len()].copy_from_slice(bytes);
        let v = u128::from_le_bytes(b);
        (u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0), if f.is_vector() { v } else { 0 })
    }

    fn elems(&self, seg: OperandValue) -> Vec<u64> {
        self.instance.elem(usize::try_from(seg).unwrap_or(0)).iter().map(WordSlot::get).collect()
    }

    #[expect(clippy::too_many_lines, reason = "one arm per GC bytecode")]
    pub fn run(mut self, d: &Decoded<WasmBytecode>) -> Result<(), WasmTrap> {
        let o = d.operands;
        let mc = self.store.mc;
        match d.bytecode {
            WasmBytecode::StructNew | WasmBytecode::StructNewDefault => {
                let id = self.ty(o[1]);
                let layout = self.layout(id);
                let w = self.alloc(id, 1, &layout)?;
                if let (WasmBytecode::StructNew, Some(obj)) = (d.bytecode, WasmObject::get(w)) {
                    for (i, &f) in layout.fields.iter().enumerate() {
                        obj.write(mc, f, 0, &layout, self.reg(o[2] + OperandValue::try_from(i).unwrap_or(0)));
                    }
                }
                self.set(o[0], (w, 0));
            }
            WasmBytecode::StructGet | WasmBytecode::StructGetS | WasmBytecode::StructGetU => {
                let obj = Self::object(self.reg(o[1]).0, WasmTrap::NullStructure)?;
                let layout = &*self.layout(obj.head);
                let f = layout.fields[usize::try_from(o[3]).unwrap_or(0)];
                let (s, v) = obj.read(f, 0, layout);
                self.set(o[0], (Self::unpack(f, s, d.bytecode == WasmBytecode::StructGetS), v));
            }
            WasmBytecode::StructSet => {
                let obj = Self::object(self.reg(o[0]).0, WasmTrap::NullStructure)?;
                let layout = &*self.layout(obj.head);
                let f = layout.fields[usize::try_from(o[3]).unwrap_or(0)];
                obj.write(mc, f, 0, layout, self.reg(o[1]));
            }
            WasmBytecode::ArrayNew | WasmBytecode::ArrayNewDefault => {
                let (len_reg, ty) = if d.bytecode == WasmBytecode::ArrayNew { (o[2], o[3]) } else { (o[1], o[2]) };
                let (id, f) = self.array(ty);
                let n = Slot(self.reg(len_reg).0).u32();
                let layout = self.layout(id);
                let w = self.alloc(id, n, &layout)?;
                if d.bytecode == WasmBytecode::ArrayNew
                    && let Some(obj) = WasmObject::get(w)
                {
                    let v = self.reg(o[1]);
                    for i in 0..n {
                        obj.write(mc, f, i, &layout, v);
                    }
                }
                self.set(o[0], (w, 0));
            }
            WasmBytecode::ArrayNewFixed => {
                let (id, f) = self.array(o[2]);
                let n = u32::try_from(o[3]).unwrap_or(0);
                let layout = self.layout(id);
                let w = self.alloc(id, n, &layout)?;
                if let Some(obj) = WasmObject::get(w) {
                    for i in 0..n {
                        obj.write(mc, f, i, &layout, self.reg(o[1] + OperandValue::from(i)));
                    }
                }
                self.set(o[0], (w, 0));
            }
            WasmBytecode::ArrayNewData | WasmBytecode::ArrayNewElem => {
                let (id, f) = self.array(o[2]);
                let (s, n) = (self.reg(o[1]).0, self.reg(o[1] + 1).0);
                let (s, n) = (Slot(s).u32(), Slot(n).u32());
                let layout = self.layout(id);
                let items: Vec<(u64, u128)> = if d.bytecode == WasmBytecode::ArrayNewData {
                    let bytes = self.instance.data(usize::try_from(o[3]).unwrap_or(0));
                    let size = f.bytes();
                    let (start, end) = (s as usize, (s as usize).checked_add((n as usize).checked_mul(size).ok_or(WasmTrap::OutOfBoundsMemory)?).ok_or(WasmTrap::OutOfBoundsMemory)?);
                    let chunk = bytes.get(start..end).ok_or(WasmTrap::OutOfBoundsMemory)?;
                    chunk.chunks(size).map(|c| Self::element(f, c)).collect()
                } else {
                    let items = self.elems(o[3]);
                    let end = s.checked_add(n).ok_or(WasmTrap::OutOfBoundsTable)?;
                    items.get(s as usize..end as usize).ok_or(WasmTrap::OutOfBoundsTable)?.iter().map(|&w| (w, 0)).collect()
                };
                let w = self.alloc(id, n, &layout)?;
                if let Some(obj) = WasmObject::get(w) {
                    for (i, &v) in (0..n).zip(&items) {
                        obj.write(mc, f, i, &layout, v);
                    }
                }
                self.set(o[0], (w, 0));
            }
            WasmBytecode::ArrayGet | WasmBytecode::ArrayGetS | WasmBytecode::ArrayGetU => {
                let obj = Self::object(self.reg(o[1]).0, WasmTrap::NullArray)?;
                let i = Self::range(obj.len, self.reg(o[2]).0, 1)?.0;
                let layout = &*self.layout(obj.head);
                let f = layout.fields[0];
                let (s, v) = obj.read(f, i, layout);
                self.set(o[0], (Self::unpack(f, s, d.bytecode == WasmBytecode::ArrayGetS), v));
            }
            WasmBytecode::ArraySet => {
                let obj = Self::object(self.reg(o[0]).0, WasmTrap::NullArray)?;
                let i = Self::range(obj.len, self.reg(o[1]).0, 1)?.0;
                let layout = &*self.layout(obj.head);
                obj.write(mc, layout.fields[0], i, layout, self.reg(o[2]));
            }
            WasmBytecode::ArrayLen => {
                let obj = Self::object(self.reg(o[1]).0, WasmTrap::NullArray)?;
                self.set(o[0], (u64::from(obj.len), 0));
            }
            WasmBytecode::ArrayFill => {
                let obj = Self::object(self.reg(o[0]).0, WasmTrap::NullArray)?;
                let (at, n) = Self::range(obj.len, self.reg(o[0] + 1).0, self.reg(o[0] + 3).0)?;
                let v = self.reg(o[0] + 2);
                let layout = &*self.layout(obj.head);
                for i in at..at + n {
                    obj.write(mc, layout.fields[0], i, layout, v);
                }
            }
            WasmBytecode::ArrayCopy => {
                let dst = Self::object(self.reg(o[0]).0, WasmTrap::NullArray)?;
                let src = Self::object(self.reg(o[0] + 2).0, WasmTrap::NullArray)?;
                let n = self.reg(o[0] + 4).0;
                let (da, n) = Self::range(dst.len, self.reg(o[0] + 1).0, n)?;
                let (sa, _) = Self::range(src.len, self.reg(o[0] + 3).0, u64::from(n))?;
                let layout = &*self.layout(src.head);
                let f = layout.fields[0];
                let items: Vec<(u64, u128)> = (sa..sa + n).map(|i| src.read(f, i, layout)).collect();
                let layout = &*self.layout(dst.head);
                for (i, v) in (da..da + n).zip(items) {
                    dst.write(mc, layout.fields[0], i, layout, v);
                }
            }
            WasmBytecode::ArrayInitData | WasmBytecode::ArrayInitElem => {
                let obj = Self::object(self.reg(o[0]).0, WasmTrap::NullArray)?;
                let (da, s, n) = (self.reg(o[0] + 1).0, Slot(self.reg(o[0] + 2).0).u32(), self.reg(o[0] + 3).0);
                let (da, n) = Self::range(obj.len, da, n)?;
                let layout = self.layout(obj.head);
                let f = layout.fields[0];
                let items: Vec<(u64, u128)> = if d.bytecode == WasmBytecode::ArrayInitData {
                    let bytes = self.instance.data(usize::try_from(o[2]).unwrap_or(0));
                    let size = f.bytes();
                    let end = (s as usize).checked_add(n as usize * size).ok_or(WasmTrap::OutOfBoundsMemory)?;
                    bytes.get(s as usize..end).ok_or(WasmTrap::OutOfBoundsMemory)?.chunks(size).map(|c| Self::element(f, c)).collect()
                } else {
                    let items = self.elems(o[2]);
                    let end = s.checked_add(n).ok_or(WasmTrap::OutOfBoundsTable)?;
                    items.get(s as usize..end as usize).ok_or(WasmTrap::OutOfBoundsTable)?.iter().map(|&w| (w, 0)).collect()
                };
                for (i, v) in (da..da + n).zip(items) {
                    obj.write(mc, f, i, &layout, v);
                }
            }
            WasmBytecode::RefTest | WasmBytecode::RefTestNull => {
                let ok = self.store.test(self.instance, self.reg(o[1]).0, o[2], d.bytecode == WasmBytecode::RefTestNull);
                self.set(o[0], (u64::from(ok), 0));
            }
            WasmBytecode::RefCast | WasmBytecode::RefCastNull => {
                let w = self.reg(o[1]).0;
                if !self.store.test(self.instance, w, o[2], d.bytecode == WasmBytecode::RefCastNull) {
                    return Err(WasmTrap::CastFailure);
                }
                self.set(o[0], (w, 0));
            }
            WasmBytecode::AnyConvertExtern | WasmBytecode::ExternConvertAny => {
                let w = self.reg(o[1]);
                self.set(o[0], w);
            }
            WasmBytecode::RefI31 => {
                let v = Slot(self.reg(o[1]).0).u32().cast_signed();
                self.set(o[0], (u64::from(Word::I31(v)), 0));
            }
            WasmBytecode::I31GetS | WasmBytecode::I31GetU => {
                let Word::I31(v) = Word::decode(self.reg(o[1]).0, Hierarchy::Any) else { return Err(WasmTrap::NullI31) };
                let v = if d.bytecode == WasmBytecode::I31GetS { u64::from(v.cast_unsigned()) } else { u64::from(v.cast_unsigned()) & I31_MASK };
                self.set(o[0], (v, 0));
            }
            _ => return Err(WasmTrap::Unsupported),
        }
        Ok(())
    }
}
