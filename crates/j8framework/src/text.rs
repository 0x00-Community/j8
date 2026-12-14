use alloc::string::String;
use alloc::sync::Arc;
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};

use crate::{Collect, Mutation, ScopeLocal};

const INLINE: usize = 22;

#[derive(Clone, Collect)]
#[collect(require_static)]
pub struct SmallStr(Repr);

#[derive(Clone)]
enum Repr {
    Inline { len: u8, bytes: [u8; INLINE] },
    Heap(Arc<str>),
}

const _: () = assert!(core::mem::size_of::<SmallStr>() == 24, "a string is three words");

impl SmallStr {
    #[inline]
    pub fn byte_len(&self) -> usize {
        match &self.0 {
            Repr::Inline { len, .. } => usize::from(*len),
            Repr::Heap(s) => s.len(),
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Inline { len, bytes } => unsafe { core::str::from_utf8_unchecked(&bytes[..usize::from(*len)]) },
            Repr::Heap(s) => s,
        }
    }
}

impl core::ops::Deref for SmallStr {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl core::borrow::Borrow<str> for SmallStr {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for SmallStr {
    fn from(s: &str) -> Self {
        match u8::try_from(s.len()) {
            Ok(len) if s.len() <= INLINE => {
                let mut bytes = [0; INLINE];
                bytes[..s.len()].copy_from_slice(s.as_bytes());
                Self(Repr::Inline { len, bytes })
            }
            _ => Self(Repr::Heap(Arc::from(s))),
        }
    }
}

pub struct Pieces {
    to: *mut u8,
    len: usize,
    at: usize,
}

impl Pieces {
    pub fn push(&mut self, piece: &str) {
        assert!(piece.len() <= self.len - self.at, "a piece runs past the announced length");
        unsafe { core::ptr::copy_nonoverlapping(piece.as_ptr(), self.to.add(self.at), piece.len()) };
        self.at += piece.len();
    }

    pub fn push_swapped(&mut self, piece: &str, from: u8, to: u8) {
        assert!(from.is_ascii() && to.is_ascii(), "only ASCII bytes are swapped, which keeps UTF-8 well formed");
        assert!(piece.len() <= self.len - self.at, "a piece runs past the announced length");
        let out = unsafe { core::slice::from_raw_parts_mut(self.to.add(self.at).cast::<core::mem::MaybeUninit<u8>>(), piece.len()) };
        for (o, &b) in out.iter_mut().zip(piece.as_bytes()) {
            o.write(if b == from { to } else { b });
        }
        self.at += piece.len();
    }
}

impl SmallStr {
    pub fn build(len: usize, fill: impl FnOnce(&mut Pieces)) -> Self {
        if let Ok(n) = u8::try_from(len)
            && len <= INLINE
        {
            let mut bytes = [0; INLINE];
            let mut pieces = Pieces { to: bytes.as_mut_ptr(), len, at: 0 };
            fill(&mut pieces);
            assert!(pieces.at == len, "the pieces add up to the announced length");
            return Self(Repr::Inline { len: n, bytes });
        }
        let mut buf = Arc::<[u8]>::new_uninit_slice(len);
        let to = Arc::get_mut(&mut buf).expect("a fresh buffer").as_mut_ptr().cast::<u8>();
        let mut pieces = Pieces { to, len, at: 0 };
        fill(&mut pieces);
        assert!(pieces.at == len, "the pieces add up to the announced length");
        let raw = Arc::into_raw(unsafe { buf.assume_init() });
        Self(Repr::Heap(unsafe { Arc::from_raw(raw as *const str) }))
    }
}

impl fmt::Debug for SmallStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq for SmallStr {
    #[inline]
    fn eq(&self, o: &Self) -> bool {
        self.byte_len() == o.byte_len() && self.as_str() == o.as_str()
    }
}

impl Eq for SmallStr {}

impl PartialOrd for SmallStr {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for SmallStr {
    fn cmp(&self, o: &Self) -> Ordering {
        self.as_str().cmp(o.as_str())
    }
}

impl Hash for SmallStr {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.as_str().hash(h);
    }
}

const EXTEND_MIN: usize = 128;

const VIEW_MIN: usize = 32;

#[repr(C)]
#[derive(Collect)]
#[cfg_attr(all(target_os = "linux", feature = "crossheap"), derive(paragc::Shared))]
pub struct JsStr<'scope> {
    buf: Option<ScopeLocal<'scope, JsStr<'scope>>>,
    len: u32,
    units: u32,
    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    start: u32,
    // Only private heaps reuse the capacity field as the byte offset of a view.
    cap_or_start: u32,
    used: AtomicU32,
}

#[cfg(not(all(target_os = "linux", feature = "crossheap")))]
const _: () = assert!(core::mem::size_of::<JsStr<'static>>() == 24);
#[cfg(all(target_os = "linux", feature = "crossheap"))]
const _: () = {
    use core::mem::{offset_of, size_of};

    assert!(size_of::<JsStr<'static>>() == 32);
    assert!(offset_of!(JsStr<'static>, buf) == 0);
    assert!(offset_of!(JsStr<'static>, len) == 8);
    assert!(offset_of!(JsStr<'static>, start) == 16);
    assert!(offset_of!(JsStr<'static>, cap_or_start) == 20);
    assert!(offset_of!(JsStr<'static>, used) == 24);
};
const _: () = assert!(core::mem::offset_of!(JsStr<'static>, units) == 12);
const _: () = assert!(JsStr::UNITS_OFFSET == 12);

type Tail<'a> = &'a mut [MaybeUninit<u8>];

impl<'scope> JsStr<'scope> {
    pub const UNITS_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, units);

    const LONE: u32 = 1 << 31;

    fn capacity(&self) -> usize {
        debug_assert!(self.buf.is_none());
        (self.cap_or_start & !Self::LONE) as usize
    }

    #[inline]
    pub fn lone_surrogates(&self) -> bool {
        self.buf.is_none() && self.cap_or_start & Self::LONE != 0
    }

    fn tail(&self) -> *const u8 {
        (&raw const *self).wrapping_add(1).cast()
    }

    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    fn view_start(&self) -> usize {
        self.start as usize
    }

    #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
    fn view_start(&self) -> usize {
        self.cap_or_start as usize
    }

    fn backing(this: ScopeLocal<'scope, Self>) -> (ScopeLocal<'scope, Self>, usize) {
        match this.buf {
            Some(b) => (b, this.view_start()),
            None => (this, 0),
        }
    }

    #[inline]
    pub fn byte_len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        let (tail, start) = match &self.buf {
            Some(b) => (ScopeLocal::get(*b).tail(), self.view_start()),
            None => (self.tail(), 0),
        };
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(tail.add(start), self.byte_len())) }
    }

    #[inline]
    pub fn unit_ascii(&self) -> bool {
        self.len == self.units
    }

    pub fn utf16_len(&self) -> usize {
        self.units as usize
    }

    pub fn code_unit(&self, i: usize) -> Option<u16> {
        self.units().get(i)
    }

    // A view with units of its own starts at its owner's first unit (`extend` only builds those), so its units are the
    // owner's from 0
    #[expect(clippy::cast_ptr_alignment)]
    pub fn wide(&self) -> Option<&[u16]> {
        if self.unit_ascii() {
            return None;
        }
        let base = match self.buf {
            Some(b) => ScopeLocal::get(b).units_base(),
            None => self.units_base(),
        };
        Some(unsafe { core::slice::from_raw_parts(base.cast::<u16>(), self.utf16_len()) })
    }

    fn units_base(&self) -> *const u8 {
        unsafe { self.tail().add(self.capacity().next_multiple_of(2)) }
    }

    pub fn source_text(&self) -> String {
        if self.lone_surrogates() { HiddenSurrogates::hide(self.encode_utf16()) } else { String::from(self.as_str()) }
    }

    pub fn encode_utf16(&self) -> impl Iterator<Item = u16> + Clone + '_ {
        self.units().iter()
    }

    pub fn units(&self) -> Units<'_> {
        match self.wide() {
            Some(w) => Units::Wide(w),
            None => Units::Ascii(self.as_bytes()),
        }
    }

    fn place(mc: &Mutation<'scope>, s: Self, tail: usize, fill: impl FnOnce(Tail<'_>)) -> ScopeLocal<'scope, Self> {
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        return mc.gc_scope().alloc_shared_tail(s, tail, fill);
        #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
        mc.gc_scope().alloc_tail(s, tail, fill)
    }

    // `cap` bytes, then room for `room` units when the string is not all ASCII. A string with spare bytes has as much
    // room for units as for bytes: no text takes more UTF-16 units than UTF-8 bytes, so bytes that fit bring units that fit
    fn own(mc: &Mutation<'scope>, len: usize, units: usize, cap: usize, lone: bool, fill: impl FnOnce(Tail<'_>, Tail<'_>)) -> ScopeLocal<'scope, Self> {
        let n = |x: usize| u32::try_from(x).ok().filter(|x| x & Self::LONE == 0).expect("a string is shorter than 2 GiB");
        let room = if cap > len { cap } else { units };
        let wide = if len == units && !lone { 0 } else { 2 * room };
        let head = if wide == 0 { cap } else { cap.next_multiple_of(2) };
        let mark = if lone { Self::LONE } else { 0 };
        let s = Self {
            buf: None,
            len: n(len),
            units: n(units),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            start: 0,
            cap_or_start: n(cap) | mark,
            used: AtomicU32::new(n(len)),
        };
        Self::place(mc, s, head + wide, |t| {
            let (bytes, rest) = t.split_at_mut(head);
            fill(&mut bytes[..len], &mut rest[..wide.min(2 * units)]);
        })
    }

    fn write(to: Tail<'_>, from: &[u8]) -> usize {
        for (t, &b) in to.iter_mut().zip(from) {
            t.write(b);
        }
        from.len()
    }

    fn write_units(to: Tail<'_>, from: impl Iterator<Item = u16>) -> usize {
        let mut n = 0;
        for (t, u) in to.as_chunks_mut::<2>().0.iter_mut().zip(from) {
            let [lo, hi] = u.to_ne_bytes();
            t[0].write(lo);
            t[1].write(hi);
            n += 2;
        }
        n
    }

    pub fn alloc(mc: &Mutation<'scope>, s: &str) -> ScopeLocal<'scope, Self> {
        Self::alloc_known(mc, s, s.is_ascii())
    }

    pub fn alloc_known(mc: &Mutation<'scope>, s: &str, ascii: bool) -> ScopeLocal<'scope, Self> {
        let units = if ascii { s.len() } else { s.encode_utf16().count() };
        Self::own(mc, s.len(), units, s.len(), false, |bytes, wide| {
            Self::write(bytes, s.as_bytes());
            Self::write_units(wide, s.encode_utf16());
        })
    }

    pub fn alloc_units(mc: &Mutation<'scope>, units: &[u16]) -> ScopeLocal<'scope, Self> {
        if units.iter().all(|&u| u < 0x80) {
            return Self::own(mc, units.len(), units.len(), units.len(), false, |bytes, _| {
                for (byte, &u) in bytes.iter_mut().zip(units) {
                    byte.write(u.to_le_bytes()[0]);
                }
            });
        }
        let mut len = 0;
        let mut lone = false;
        for decoded in char::decode_utf16(units.iter().copied()) {
            match decoded {
                Ok(c) => len += c.len_utf8(),
                Err(_) => {
                    len += char::REPLACEMENT_CHARACTER.len_utf8();
                    lone = true;
                }
            }
        }
        Self::own(mc, len, units.len(), len, lone, |bytes, wide| {
            let mut at = 0;
            let mut buffer = [0; 4];
            for decoded in char::decode_utf16(units.iter().copied()) {
                let c = decoded.unwrap_or(char::REPLACEMENT_CHARACTER);
                at += Self::write(&mut bytes[at..], c.encode_utf8(&mut buffer).as_bytes());
            }
            Self::write_units(wide, units.iter().copied());
        })
    }

    pub fn slice_units(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, r: core::ops::Range<usize>) -> ScopeLocal<'scope, Self> {
        if r.start == 0 && r.end == of.utf16_len() {
            return of;
        }
        match of.units() {
            Units::Ascii(b) => Self::alloc_known(mc, core::str::from_utf8(&b[r]).unwrap_or_default(), true),
            Units::Wide(w) => Self::alloc_units(mc, &w[r]),
        }
    }

    // A long result keeps as much spare as it is long, so a string appended to again and again is copied O(log n) times:
    // the next append writes into the spare (`extend`) when it continues the last text written there
    fn spare(total: usize) -> usize {
        if total >= EXTEND_MIN { total.saturating_mul(2).min((Self::LONE - 1) as usize) } else { total }
    }

    pub fn concat(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, b: ScopeLocal<'scope, Self>) -> ScopeLocal<'scope, Self> {
        if b.len == 0 {
            return a;
        }
        if a.len == 0 {
            return b;
        }
        if a.lone_surrogates() || b.lone_surrogates() {
            let units: alloc::vec::Vec<u16> = a.encode_utf16().chain(b.encode_utf16()).collect();
            return Self::alloc_units(mc, &units);
        }
        let total = a.byte_len() + b.byte_len();
        if total >= EXTEND_MIN
            && let Some(s) = Self::extend(mc, a, b.as_bytes(), b.units())
        {
            return s;
        }
        Self::own(mc, total, a.utf16_len() + b.utf16_len(), Self::spare(total), false, |bytes, wide| {
            let at = Self::write(bytes, a.as_bytes());
            Self::write(&mut bytes[at..], b.as_bytes());
            let at = Self::write_units(wide, a.units().iter());
            Self::write_units(&mut wide[at..], b.units().iter());
        })
    }

    pub fn concat_ascii(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: &[u8], extra_first: bool) -> ScopeLocal<'scope, Self> {
        debug_assert!(extra.is_ascii(), "appended text is ASCII");
        if extra.is_empty() {
            return s;
        }
        if s.len == 0 {
            return Self::alloc_known(mc, core::str::from_utf8(extra).expect("appended text is ASCII"), true);
        }
        if s.lone_surrogates() {
            return Self::concat_lone(mc, s, extra, extra_first);
        }
        let total = s.byte_len() + extra.len();
        if !extra_first
            && total >= EXTEND_MIN
            && let Some(v) = Self::extend(mc, s, extra, Units::Ascii(extra))
        {
            return v;
        }
        // a prepend keeps no spare: an append could not continue it
        let cap = if extra_first { total } else { Self::spare(total) };
        Self::own(mc, total, s.utf16_len() + extra.len(), cap, false, |bytes, wide| {
            let ((first, first_units), (second, second_units)) =
                if extra_first { ((extra, Units::Ascii(extra)), (s.as_bytes(), s.units())) } else { ((s.as_bytes(), s.units()), (extra, Units::Ascii(extra))) };
            let at = Self::write(bytes, first);
            Self::write(&mut bytes[at..], second);
            let at = Self::write_units(wide, first_units.iter());
            Self::write_units(&mut wide[at..], second_units.iter());
        })
    }

    #[cold]
    #[inline(never)]
    fn concat_lone(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: &[u8], extra_first: bool) -> ScopeLocal<'scope, Self> {
        let mut units = alloc::vec::Vec::with_capacity(s.utf16_len() + extra.len());
        if extra_first {
            units.extend(extra.iter().copied().map(u16::from));
            units.extend(s.encode_utf16());
        } else {
            units.extend(s.encode_utf16());
            units.extend(extra.iter().copied().map(u16::from));
        }
        Self::alloc_units(mc, &units)
    }

    // Appends in place when `a` ends where the text written into its buffer ends: claims the bytes with one CAS on `used`
    // and writes them (and their units, when the buffer keeps units) after `a`. The units of a prefix follow from its
    // bytes, so whoever claims a byte range owns the matching unit range too. Strings with lone surrogates are not
    // extended (a low surrogate could pair with a high one before it).
    fn extend(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, bytes: &[u8], units: Units<'_>) -> Option<ScopeLocal<'scope, Self>> {
        debug_assert!(!a.lone_surrogates(), "a lone surrogate is never extended");
        let (own, start) = Self::backing(a);
        let wide = !own.unit_ascii();
        if own.lone_surrogates() || (matches!(units, Units::Wide(_)) && !wide) || (wide && start != 0) {
            return None;
        }
        let end = start + a.byte_len();
        if own.capacity().checked_sub(end)? < bytes.len() {
            return None;
        }
        let (from, to) = (u32::try_from(end).ok()?, u32::try_from(end + bytes.len()).ok()?);
        own.used.compare_exchange(from, to, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed).ok()?;
        let tail = own.as_ptr().cast_mut().wrapping_add(1).cast::<u8>();
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), tail.add(end), bytes.len()) };
        if wide {
            // within the room: a.utf16_len() + units.len() <= end + bytes.len() <= capacity, the room of a buffer with spare
            let at = own.capacity().next_multiple_of(2) + 2 * a.utf16_len();
            let to = unsafe { core::slice::from_raw_parts_mut(tail.add(at).cast::<MaybeUninit<u8>>(), 2 * units.len()) };
            Self::write_units(to, units.iter());
        }
        Some(Self::view(mc, own, start, a.byte_len() + bytes.len(), a.utf16_len() + units.len()))
    }

    fn view(mc: &Mutation<'scope>, own: ScopeLocal<'scope, Self>, start: usize, len: usize, units: usize) -> ScopeLocal<'scope, Self> {
        debug_assert!(len == units || start == 0, "a view with units of its own starts at its owner's start");
        let n = |x: usize| u32::try_from(x).expect("a string is shorter than 4 GiB");
        let view = Self {
            buf: Some(own),
            len: n(len),
            units: n(units),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            start: n(start),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            cap_or_start: 0,
            #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
            cap_or_start: n(start),
            used: AtomicU32::new(0),
        };
        Self::place(mc, view, 0, |_| {})
    }

    pub fn piece(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, piece: &str) -> ScopeLocal<'scope, Self> {
        let text = of.as_str();
        let at = piece.as_ptr().addr().checked_sub(text.as_ptr().addr()).filter(|&at| at + piece.len() <= text.len());
        match at {
            Some(_) if piece.len() == text.len() => of,
            Some(at) if of.unit_ascii() && piece.len() >= VIEW_MIN => {
                let (own, start) = Self::backing(of);
                Self::view(mc, own, start + at, piece.len(), piece.len())
            }
            _ => Self::alloc_known(mc, piece, of.unit_ascii()),
        }
    }
}

impl core::ops::Deref for JsStr<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl core::borrow::Borrow<str> for JsStr<'_> {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Debug for JsStr<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq for JsStr<'_> {
    fn eq(&self, o: &Self) -> bool {
        if self.lone_surrogates() || o.lone_surrogates() {
            return self.lone_surrogates() == o.lone_surrogates() && self.wide() == o.wide();
        }
        self.len == o.len && self.as_str() == o.as_str()
    }
}

impl Eq for JsStr<'_> {}

impl PartialOrd for JsStr<'_> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for JsStr<'_> {
    fn cmp(&self, o: &Self) -> Ordering {
        if self.unit_ascii() && o.unit_ascii() {
            return self.as_str().cmp(o.as_str());
        }
        self.units().iter().cmp(o.units().iter())
    }
}

impl Hash for JsStr<'_> {
    fn hash<H: Hasher>(&self, h: &mut H) {
        match self.wide().filter(|_| self.lone_surrogates()) {
            Some(w) => w.hash(h),
            None => self.as_str().hash(h),
        }
    }
}

pub struct HiddenSurrogates;

impl HiddenSurrogates {
    const BASE: u32 = 0x10_F800;
    const SURROGATES: u32 = 0x800;
    const FIRST: u32 = 0xD800;

    fn hidden(c: char) -> Option<u16> {
        let v = u32::from(c).checked_sub(Self::BASE).filter(|&v| v < Self::SURROGATES)?;
        u16::try_from(v + Self::FIRST).ok()
    }

    pub fn hide(units: impl Iterator<Item = u16>) -> String {
        char::decode_utf16(units).map(|c| c.unwrap_or_else(|e| char::from_u32(Self::BASE + u32::from(e.unpaired_surrogate()) - Self::FIRST).unwrap_or(char::REPLACEMENT_CHARACTER))).collect()
    }

    pub fn reveal(text: &str) -> Option<alloc::vec::Vec<u16>> {
        if !text.chars().any(|c| Self::hidden(c).is_some()) {
            return None;
        }
        let mut out = alloc::vec::Vec::with_capacity(text.len());
        for c in text.chars() {
            match Self::hidden(c) {
                Some(u) => out.push(u),
                None => out.extend_from_slice(c.encode_utf16(&mut [0; 2])),
            }
        }
        Some(out)
    }
}

#[derive(Clone, Copy)]
pub enum Units<'a> {
    Ascii(&'a [u8]),
    Wide(&'a [u16]),
}

impl Units<'_> {
    pub fn len(self) -> usize {
        match self {
            Units::Ascii(b) => b.len(),
            Units::Wide(w) => w.len(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn get(self, i: usize) -> Option<u16> {
        match self {
            Units::Ascii(b) => b.get(i).map(|&c| u16::from(c)),
            Units::Wide(w) => w.get(i).copied(),
        }
    }

    pub fn to_vec(self) -> Vec<u16> {
        match self {
            Units::Ascii(b) => b.iter().map(|&c| u16::from(c)).collect(),
            Units::Wide(w) => w.to_vec(),
        }
    }
}

impl<'a> Units<'a> {
    pub fn iter(self) -> impl Iterator<Item = u16> + Clone + 'a {
        let (ascii, wide) = match self {
            Units::Ascii(b) => (b, &[][..]),
            Units::Wide(w) => (&[][..], w),
        };
        ascii.iter().map(|&c| u16::from(c)).chain(wide.iter().copied())
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroUsize;

    use super::JsStr;
    use crate::{Heap, Mutation};

    fn with_heap(f: impl FnOnce(&Mutation<'_>)) {
        Heap::new(NonZeroUsize::MIN, |mut heap| {
            heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 0) };
                f(&mc);
            });
        });
    }

    fn ascii<'scope>(mc: &Mutation<'scope>, n: usize, byte: u8) -> crate::ScopeLocal<'scope, JsStr<'scope>> {
        JsStr::alloc_known(mc, core::str::from_utf8(&alloc::vec![byte; n]).expect("one ASCII byte"), true)
    }

    #[test]
    fn concat_ascii_matches_concat_including_lone_surrogates() {
        with_heap(|mc| {
            let left = JsStr::alloc(mc, "é");
            let digits = JsStr::alloc(mc, "21");
            let joined = JsStr::concat_ascii(mc, left, b"21", false);
            assert_eq!(&*joined, &*JsStr::concat(mc, left, digits), "ASCII digits after a non-ASCII string");
            let before = JsStr::concat_ascii(mc, left, b"21", true);
            assert_eq!(&*before, &*JsStr::concat(mc, digits, left), "ASCII digits before a non-ASCII string");
            let high = JsStr::alloc_units(mc, &[0xD800]);
            let low = JsStr::alloc_units(mc, &[0xDE00]);
            let pair = JsStr::concat(mc, high, low);
            assert!(!pair.lone_surrogates(), "a split surrogate pair is one code point");
            assert_eq!(pair.utf16_len(), 2, "the pair is two units");
            assert_eq!((pair.code_unit(0), pair.code_unit(1)), (Some(0xD800), Some(0xDE00)), "the units stay the surrogate pair");
            assert_eq!(pair.as_str().chars().count(), 1, "the pair is one scalar");
            let held = JsStr::concat_ascii(mc, high, b"A", false);
            assert_eq!(&*held, &*JsStr::concat(mc, high, JsStr::alloc(mc, "A")), "a digit cannot complete a lone surrogate");
            assert!(held.lone_surrogates(), "the high surrogate is still lone");
            let grown = JsStr::concat(mc, JsStr::concat(mc, JsStr::alloc(mc, "ab"), high), low);
            assert!(!grown.lone_surrogates(), "a high surrogate at the end of one piece joins the next low surrogate");
            assert_eq!(grown.as_str(), "ab\u{10200}", "D800 DE00 is U+10200");
        });
    }

    fn owner<'scope>(s: crate::ScopeLocal<'scope, JsStr<'scope>>) -> *const JsStr<'scope> {
        JsStr::backing(s).0.as_ptr()
    }

    fn same(s: &JsStr<'_>, want: &str) {
        assert_eq!(s.as_str(), want, "the bytes");
        assert_eq!(s.utf16_len(), want.encode_utf16().count(), "the unit count");
        assert!(s.units().iter().eq(want.encode_utf16()), "the units");
        assert_eq!(s.unit_ascii(), want.is_ascii(), "ASCII or not");
    }

    #[test]
    fn non_ascii_appends_write_into_one_buffer() {
        with_heap(|mc| {
            let mut want = String::from("é");
            let mut s = JsStr::alloc(mc, "é");
            let mut owners = alloc::vec::Vec::new();
            for i in 0..2000 {
                let piece = match i % 4 {
                    0 => "ab",
                    1 => "ü€",
                    2 => "😀",
                    _ => "xyz-",
                };
                s = if i % 8 == 3 { JsStr::concat_ascii(mc, s, b"42", false) } else { JsStr::concat(mc, s, JsStr::alloc(mc, piece)) };
                want.push_str(if i % 8 == 3 { "42" } else { piece });
                if want.len() > super::EXTEND_MIN {
                    owners.push(owner(s));
                }
                same(&s, &want);
            }
            owners.dedup();
            assert!(owners.len() <= 10, "past the first long result the buffer doubles, so 2000 appends replace it a few times: {}", owners.len());
        });
    }

    #[test]
    fn non_ascii_forks_and_mixed_appends_stay_apart() {
        with_heap(|mc| {
            let base = JsStr::concat(mc, JsStr::alloc(mc, &"é".repeat(80)), JsStr::alloc(mc, "x"));
            let one = JsStr::concat(mc, base, JsStr::alloc(mc, "ü"));
            let other = JsStr::concat(mc, base, JsStr::alloc(mc, "ab"));
            same(&base, &("é".repeat(80) + "x"));
            same(&one, &("é".repeat(80) + "xü"));
            same(&other, &("é".repeat(80) + "xab"));
            assert_eq!(owner(one), owner(base), "the first continuation writes into the spare");
            assert_ne!(owner(other), owner(base), "the second continuation is a copy");
            let ascii = JsStr::concat(mc, JsStr::alloc(mc, &"a".repeat(100)), JsStr::alloc(mc, "b".repeat(40).as_str()));
            let wide = JsStr::concat(mc, ascii, JsStr::alloc(mc, "ß"));
            same(&wide, &("a".repeat(100) + &"b".repeat(40) + "ß"));
            assert_ne!(owner(wide), owner(ascii), "an ASCII buffer keeps no units, so a non-ASCII append copies");
            let more = JsStr::concat(mc, wide, JsStr::alloc(mc, "tail"));
            same(&more, &("a".repeat(100) + &"b".repeat(40) + "ßtail"));
            assert_eq!(owner(more), owner(wide), "then appends continue in place");
            let cut = JsStr::piece(mc, more, &more.as_str()[10..60]);
            let after = JsStr::concat(mc, cut, JsStr::alloc(mc, "ö"));
            same(&after, &("a".repeat(50) + "ö"));
            same(&more, &("a".repeat(100) + &"b".repeat(40) + "ßtail"));
            let high = JsStr::alloc_units(mc, &[0xD83D]);
            let lone = JsStr::concat(mc, JsStr::concat(mc, JsStr::alloc(mc, &"é".repeat(100)), high), JsStr::alloc_units(mc, &[0xDE00]));
            assert!(!lone.lone_surrogates(), "a pair split over two appends joins");
            assert_eq!(lone.as_str(), "é".repeat(100) + "\u{1F600}", "D83D DE00 is U+1F600");
        });
    }

    #[test]
    fn long_appends_keep_spare_and_prepends_stay_exact() {
        with_heap(|mc| {
            let short = JsStr::concat(mc, JsStr::alloc(mc, "hi"), JsStr::alloc(mc, "!"));
            assert_eq!(short.capacity(), short.byte_len(), "a short result is exact");
            let fresh = ascii(mc, 200, b'x');
            let doubled = JsStr::concat(mc, fresh, JsStr::alloc(mc, "b"));
            assert_eq!(doubled.capacity(), doubled.byte_len() * 2, "a long ASCII append keeps spare");
            assert_eq!(doubled.as_str(), &("x".repeat(200) + "b"), "the doubled result is the concatenation");
            let head = ascii(mc, 100, b'a');
            let tail = ascii(mc, 60, b'b');
            let owned = JsStr::concat(mc, head, tail);
            assert!(owned.capacity() >= owned.byte_len() * 2, "the first long join has spare");
            let extended = JsStr::concat(mc, owned, JsStr::alloc(mc, "c"));
            assert_eq!(extended.as_str(), &("a".repeat(100) + &"b".repeat(60) + "c"), "the spare is claimed by the next append");
            let forked = JsStr::concat(mc, owned, JsStr::alloc(mc, "!"));
            assert!(forked.capacity() >= forked.byte_len() * 2, "a forked append still keeps spare for whoever holds the result");
            assert_eq!(forked.as_str(), &("a".repeat(100) + &"b".repeat(60) + "!"), "the fork is the prefix plus the new piece");
            assert_eq!(owned.as_str(), &("a".repeat(100) + &"b".repeat(60)), "the prefix is unchanged");
            let same = ascii(mc, 80, b'q');
            let doubled_self = JsStr::concat(mc, same, same);
            assert_eq!(doubled_self.as_str(), "q".repeat(160), "appending a string to itself copies both halves");
            let prefix = ascii(mc, 180, b'm');
            let one = JsStr::concat(mc, prefix, JsStr::alloc(mc, "a"));
            let other = JsStr::concat(mc, prefix, JsStr::alloc(mc, "b"));
            assert_eq!(one.as_str(), &("m".repeat(180) + "a"), "the first continuation");
            assert_eq!(other.as_str(), &("m".repeat(180) + "b"), "the second continuation of the same prefix");
            let pre = JsStr::concat_ascii(mc, fresh, b"n", true);
            assert_eq!(pre.capacity(), pre.byte_len(), "a prepend has no spare an append could not claim");
            assert_eq!(pre.as_str(), &("n".to_owned() + &"x".repeat(200)), "the digits come first");
        });
    }
}
