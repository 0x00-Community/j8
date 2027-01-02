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

/// How many code units lie between two signs of an owner that is not all ASCII, see [`JsStr::signs`].
const SIGN: usize = 256;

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
    /// The bytes that appends have claimed; of a view, the code unit it starts at in what it is a view of.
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

/// What [`JsStr::join_named`] puts together: a string's text, code units and name.
struct Operand<'a> {
    units: Units<'a>,
    bytes: &'a [u8],
    name: &'a [u8],
    lone: bool,
}

impl<'scope> JsStr<'scope> {
    pub const UNITS_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, units);

    /// Set in `cap_or_start` of a string that keeps a name of its own behind its units, see [`JsStr::name`].
    const NAMED: u32 = 1 << 31;

    /// Set in the length before that name when the string has lone surrogates.
    const LONE: u32 = 1 << 31;

    const NAME_HEAD: usize = core::mem::size_of::<u32>();

    fn capacity(&self) -> usize {
        debug_assert!(self.buf.is_none());
        (self.cap_or_start & !Self::NAMED) as usize
    }

    #[inline]
    fn named(&self) -> bool {
        self.cap_or_start & Self::NAMED != 0
    }

    #[inline]
    pub fn lone_surrogates(&self) -> bool {
        self.named() && self.name_head().0 & Self::LONE != 0
    }

    fn name_head(&self) -> (u32, *const u8) {
        debug_assert!(self.named());
        let at = self.tail().wrapping_add(self.capacity().next_multiple_of(2) + 2 * self.utf16_len());
        (unsafe { at.cast::<u32>().read_unaligned() }, at.wrapping_add(Self::NAME_HEAD))
    }

    /// The text that stands for this string as a property name. [`JsStr::as_str`] shows every lone surrogate as U+FFFD, so
    /// strings that differ can share it; no two strings share a name. It is the text itself for all but the strings
    /// [`HiddenSurrogates`] rewrites, and [`crate::Scope::name_string`] leads back from it.
    #[inline]
    pub fn name(&self) -> &str {
        if self.named() { self.stored_name() } else { self.as_str() }
    }

    #[cold]
    #[inline(never)]
    fn stored_name(&self) -> &str {
        let (head, at) = self.name_head();
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(at, (head & !Self::LONE) as usize)) }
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

    /// The code units kept behind the text of an owner that is not all ASCII. There is room for as many more of them as there
    /// is for bytes of text, since no unit takes less than a byte of it.
    fn wide_start(&self) -> *const u16 {
        self.tail().wrapping_add(self.capacity().next_multiple_of(2)).cast()
    }

    pub fn wide(&self) -> Option<&[u16]> {
        if self.unit_ascii() {
            return None;
        }
        let (own, start) = match &self.buf {
            Some(b) => (ScopeLocal::get(*b), self.used.load(AtomicOrdering::Relaxed) as usize),
            None => (self, 0),
        };
        Some(unsafe { core::slice::from_raw_parts(own.wide_start().add(start), self.utf16_len()) })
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

    fn own(mc: &Mutation<'scope>, len: usize, units: usize, cap: usize, fill: impl FnOnce(Tail<'_>, Tail<'_>)) -> ScopeLocal<'scope, Self> {
        let (wide, room) = if len == units { (0, 0) } else { (2 * units, 2 * (units + cap - len)) };
        let head = if wide == 0 { cap } else { cap.next_multiple_of(2) };
        let (at, signs) = Self::signs(head, room / 2);
        let tail = if signs == 0 { head + room } else { at + signs * size_of::<AtomicU32>() };
        Self::place(mc, Self::header(len, units, cap, 0), tail, |t| {
            let (bytes, rest) = t.split_at_mut(head);
            let (units, signs) = rest.split_at_mut(room);
            signs.fill(MaybeUninit::new(0));
            fill(&mut bytes[..len], &mut units[..wide]);
        })
    }

    /// As [`JsStr::own`] for a string whose name is not its text: the name, after its length, is behind the code units.
    fn own_named(mc: &Mutation<'scope>, len: usize, units: usize, name: [&[u8]; 2], lone: bool, fill: impl FnOnce(Tail<'_>, Tail<'_>)) -> ScopeLocal<'scope, Self> {
        let head = len.next_multiple_of(2);
        let name_len = name[0].len() + name[1].len();
        let name_head = Self::length(name_len) | if lone { Self::LONE } else { 0 };
        Self::place(mc, Self::header(len, units, len, Self::NAMED), head + 2 * units + Self::NAME_HEAD + name_len, |t| {
            let (bytes, rest) = t.split_at_mut(head);
            let (wide, rest) = rest.split_at_mut(2 * units);
            fill(&mut bytes[..len], wide);
            let at = Self::write(rest, &name_head.to_ne_bytes());
            let at = at + Self::write(&mut rest[at..], name[0]);
            Self::write(&mut rest[at..], name[1]);
        })
    }

    /// The code units a string has at most, as in V8.
    pub const MAX_LENGTH: usize = (1 << 29) - 24;

    fn length(n: usize) -> u32 {
        u32::try_from(n).ok().filter(|n| n & Self::NAMED == 0).expect("a string is shorter than 2 GiB")
    }

    fn header(len: usize, units: usize, cap: usize, mark: u32) -> Self {
        Self {
            buf: None,
            len: Self::length(len),
            units: Self::length(units),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            start: 0,
            cap_or_start: Self::length(cap) | mark,
            used: AtomicU32::new(Self::length(len)),
        }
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

    fn copy_units(to: Tail<'_>, from: Units<'_>) -> usize {
        match from {
            Units::Ascii(_) => Self::write_units(to, from.iter()),
            Units::Wide(w) => {
                let bytes = 2 * w.len();
                unsafe { core::ptr::copy_nonoverlapping(w.as_ptr().cast::<MaybeUninit<u8>>(), to[..bytes].as_mut_ptr(), bytes) };
                bytes
            }
        }
    }

    pub fn alloc(mc: &Mutation<'scope>, s: &str) -> ScopeLocal<'scope, Self> {
        Self::alloc_known(mc, s, s.is_ascii())
    }

    pub fn alloc_known(mc: &Mutation<'scope>, s: &str, ascii: bool) -> ScopeLocal<'scope, Self> {
        if ascii {
            return Self::own(mc, s.len(), s.len(), s.len(), |bytes, _| {
                Self::write(bytes, s.as_bytes());
            });
        }
        let (units, hidden) = HiddenSurrogates::scan(s);
        if hidden { Self::alloc_units(mc, &s.encode_utf16().collect::<alloc::vec::Vec<u16>>()) } else { Self::plain(mc, s, units) }
    }

    /// Text of `units` code units that is not all ASCII and is its own name.
    fn plain(mc: &Mutation<'scope>, s: &str, units: usize) -> ScopeLocal<'scope, Self> {
        Self::own(mc, s.len(), units, s.len(), |bytes, wide| {
            Self::write(bytes, s.as_bytes());
            Self::write_units(wide, s.encode_utf16());
        })
    }

    pub fn alloc_units(mc: &Mutation<'scope>, units: &[u16]) -> ScopeLocal<'scope, Self> {
        if units.iter().all(|&u| u < 0x80) {
            return Self::own(mc, units.len(), units.len(), units.len(), |bytes, _| {
                for (byte, &u) in bytes.iter_mut().zip(units) {
                    byte.write(u.to_le_bytes()[0]);
                }
            });
        }
        let mut len = 0;
        let (mut lone, mut named) = (false, false);
        for decoded in char::decode_utf16(units.iter().copied()) {
            match decoded {
                Ok(c) => {
                    len += c.len_utf8();
                    named |= HiddenSurrogates::hidden(c).is_some();
                }
                Err(_) => {
                    len += char::REPLACEMENT_CHARACTER.len_utf8();
                    lone = true;
                }
            }
        }
        let fill = |bytes: Tail<'_>, wide: Tail<'_>| {
            let mut at = 0;
            let mut buffer = [0; 4];
            for decoded in char::decode_utf16(units.iter().copied()) {
                let c = decoded.unwrap_or(char::REPLACEMENT_CHARACTER);
                at += Self::write(&mut bytes[at..], c.encode_utf8(&mut buffer).as_bytes());
            }
            Self::write_units(wide, units.iter().copied());
        };
        if lone || named { Self::own_named(mc, len, units.len(), [HiddenSurrogates::hide(units.iter().copied()).as_bytes(), &[]], lone, fill) } else { Self::own(mc, len, units.len(), len, fill) }
    }

    /// The string whose name is `name`: the way back from [`JsStr::name`].
    pub fn named_by(mc: &Mutation<'scope>, name: &str) -> ScopeLocal<'scope, Self> {
        if name.is_ascii() {
            return Self::alloc_known(mc, name, true);
        }
        let (units, hidden) = HiddenSurrogates::scan(name);
        match hidden.then(|| HiddenSurrogates::reveal(name)).flatten() {
            Some(units) => Self::alloc_units(mc, &units),
            None => Self::plain(mc, name, units),
        }
    }

    pub fn slice_units(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, r: core::ops::Range<usize>) -> ScopeLocal<'scope, Self> {
        if r.start == 0 && r.end == of.utf16_len() {
            return of;
        }
        match of.units() {
            Units::Ascii(_) => Self::piece(mc, of, &of.as_str()[r]),
            Units::Wide(w) => Self::wide_view(mc, of, w, &r).unwrap_or_else(|| Self::alloc_units(mc, &w[r])),
        }
    }

    /// The bytes that text of these code units takes. Every surrogate is one of a pair.
    fn text_len(units: &[u16]) -> usize {
        units.iter().map(|&u| 1 + usize::from(u >= 0x80) + usize::from(u >= 0x800 && !(0xD800..0xE000).contains(&u))).sum()
    }

    /// A part of a string that is not all ASCII, without a copy.
    fn wide_view(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, w: &[u16], r: &core::ops::Range<usize>) -> Option<ScopeLocal<'scope, Self>> {
        let part = w.get(r.clone())?;
        let splits = |at: usize| at > 0 && (0xD800..0xDC00).contains(&w[at - 1]) && w.get(at).is_some_and(|u| (0xDC00..0xE000).contains(u));
        if part.len() < VIEW_MIN || of.named() || splits(r.start) || splits(r.end) {
            return None;
        }
        let (own, _) = Self::backing(of);
        let first = of.unit_start();
        let (from, to) = (own.bytes_before(first + r.start), own.bytes_before(first + r.end));
        Some(Self::view(mc, own, from, to - from, first + r.start, part.len()))
    }

    /// Where an owner with room for `units` code units behind `head` bytes keeps how many bytes there are before every `SIGN`th of them but the first, 0
    /// for what is not known yet, and how many of these it has.
    fn signs(head: usize, units: usize) -> (usize, usize) {
        ((head + 2 * units).next_multiple_of(align_of::<AtomicU32>()), units / SIGN)
    }

    /// How many bytes the first `n` code units of an owner have that is not all ASCII and has no name of its own. They are counted once.
    #[expect(clippy::cast_ptr_alignment)]
    fn bytes_before(&self, n: usize) -> usize {
        debug_assert!(self.buf.is_none() && !self.unit_ascii() && !self.named());
        let head = self.capacity().next_multiple_of(2);
        let (at, count) = Self::signs(head, self.utf16_len() + self.capacity() - self.byte_len());
        let units = unsafe { core::slice::from_raw_parts(self.wide_start(), n) };
        let signs = unsafe { core::slice::from_raw_parts(self.tail().wrapping_add(at).cast::<AtomicU32>(), count.min(n / SIGN)) };
        let known = signs.iter().rposition(|sign| sign.load(AtomicOrdering::Relaxed) != 0).map_or(0, |i| i + 1);
        let mut bytes = known.checked_sub(1).map_or(0, |i| signs[i].load(AtomicOrdering::Relaxed) as usize);
        for (sign, units) in signs.iter().zip(units.as_chunks::<SIGN>().0).skip(known) {
            bytes += Self::text_len(units);
            sign.store(Self::length(bytes), AtomicOrdering::Relaxed);
        }
        bytes + Self::text_len(&units[signs.len() * SIGN..])
    }

    /// The code unit a string starts at in what it is a view of.
    fn unit_start(&self) -> usize {
        if self.buf.is_some() { self.used.load(AtomicOrdering::Relaxed) as usize } else { 0 }
    }

    pub fn concat(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, b: ScopeLocal<'scope, Self>) -> ScopeLocal<'scope, Self> {
        if b.len == 0 {
            return a;
        }
        if a.len == 0 {
            return b;
        }
        if a.named() || b.named() {
            return Self::join_named(mc, &a.operand(), &b.operand());
        }
        let total = a.byte_len() + b.byte_len();
        let ascii = a.unit_ascii() && b.unit_ascii();
        if total >= EXTEND_MIN
            && let Some(s) = Self::extend(mc, a, b.as_bytes(), b.units())
        {
            return s;
        }
        Self::own(mc, total, a.utf16_len() + b.utf16_len(), Self::room(total, ascii), |bytes, wide| {
            let at = Self::write(bytes, a.as_bytes());
            Self::write(&mut bytes[at..], b.as_bytes());
            if !ascii {
                let at = Self::copy_units(wide, a.units());
                Self::copy_units(&mut wide[at..], b.units());
            }
        })
    }

    /// The capacity of a string that another has been appended to, as more may be. One that is not all ASCII has its code units
    /// to keep room for as well, and gets less.
    fn room(total: usize, ascii: bool) -> usize {
        let more = match (total >= EXTEND_MIN, ascii) {
            (false, _) => 0,
            (true, true) => total,
            (true, false) => total / 2,
        };
        total.saturating_add(more).min((Self::NAMED - 1) as usize).max(total)
    }

    fn operand(&self) -> Operand<'_> {
        Operand { units: self.units(), bytes: self.as_bytes(), name: self.name().as_bytes(), lone: self.lone_surrogates() }
    }

    /// Two texts of which one has a name of its own. A high surrogate at the end of the first and a low one at the start of the second become one code
    /// point: only then is the text encoded again.
    fn join_named(mc: &Mutation<'scope>, a: &Operand<'_>, b: &Operand<'_>) -> ScopeLocal<'scope, Self> {
        let ends = a.units.len().checked_sub(1).and_then(|last| a.units.get(last)).is_some_and(|u| (0xD800..0xDC00).contains(&u));
        if ends && b.units.get(0).is_some_and(|u| (0xDC00..0xE000).contains(&u)) {
            return Self::alloc_units(mc, &a.units.iter().chain(b.units.iter()).collect::<alloc::vec::Vec<u16>>());
        }
        Self::own_named(mc, a.bytes.len() + b.bytes.len(), a.units.len() + b.units.len(), [a.name, b.name], a.lone || b.lone, |bytes, wide| {
            let at = Self::write(bytes, a.bytes);
            Self::write(&mut bytes[at..], b.bytes);
            let at = Self::copy_units(wide, a.units);
            Self::copy_units(&mut wide[at..], b.units);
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
        if s.named() || !s.unit_ascii() {
            return Self::concat_wide(mc, s, extra, extra_first);
        }
        let total = s.byte_len() + extra.len();
        if !extra_first
            && total >= EXTEND_MIN
            && let Some(v) = Self::extend(mc, s, extra, Units::Ascii(extra))
        {
            return v;
        }
        let cap = if extra_first { total } else { Self::room(total, true) };
        Self::own(mc, total, total, cap, |bytes, _| {
            let (first, second) = if extra_first { (extra, s.as_bytes()) } else { (s.as_bytes(), extra) };
            let at = Self::write(bytes, first);
            Self::write(&mut bytes[at..], second);
        })
    }

    #[cold]
    #[inline(never)]
    fn concat_wide(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: &[u8], extra_first: bool) -> ScopeLocal<'scope, Self> {
        if s.named() {
            let extra = Operand { units: Units::Ascii(extra), bytes: extra, name: extra, lone: false };
            return if extra_first { Self::join_named(mc, &extra, &s.operand()) } else { Self::join_named(mc, &s.operand(), &extra) };
        }
        let total = s.byte_len() + extra.len();
        if !extra_first
            && total >= EXTEND_MIN
            && let Some(v) = Self::extend(mc, s, extra, Units::Ascii(extra))
        {
            return v;
        }
        let units = s.utf16_len() + extra.len();
        let cap = if extra_first { total } else { Self::room(total, false) };
        Self::own(mc, total, units, cap, |bytes, wide| {
            if extra_first {
                let at = Self::write(bytes, extra);
                Self::write(&mut bytes[at..], s.as_bytes());
                let at = Self::copy_units(wide, Units::Ascii(extra));
                Self::copy_units(&mut wide[at..], s.units());
            } else {
                let at = Self::write(bytes, s.as_bytes());
                Self::write(&mut bytes[at..], extra);
                let at = Self::copy_units(wide, s.units());
                Self::copy_units(&mut wide[at..], Units::Ascii(extra));
            }
        })
    }

    /// Text and its code units after `a`, in the room behind it when `a` is the last string in there.
    fn extend(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, bytes: &[u8], units: Units<'_>) -> Option<ScopeLocal<'scope, Self>> {
        let (own, start) = Self::backing(a);
        let end = start + a.byte_len();
        let wide = !own.unit_ascii();
        if own.capacity().checked_sub(end)? < bytes.len() || !(wide || matches!(units, Units::Ascii(_))) {
            return None;
        }
        let (from, to) = (u32::try_from(end).ok()?, u32::try_from(end + bytes.len()).ok()?);
        own.used.compare_exchange(from, to, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed).ok()?;
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), own.as_ptr().cast_mut().add(1).cast::<u8>().add(end), bytes.len()) };
        let unit_start = a.unit_start();
        if wide {
            let at = own.wide_start().wrapping_add(unit_start + a.utf16_len()).cast_mut();
            Self::copy_units(unsafe { core::slice::from_raw_parts_mut(at.cast(), 2 * units.len()) }, units);
        }
        Some(Self::view(mc, own, start, a.byte_len() + bytes.len(), unit_start, a.utf16_len() + units.len()))
    }

    fn view(mc: &Mutation<'scope>, own: ScopeLocal<'scope, Self>, start: usize, len: usize, unit_start: usize, units: usize) -> ScopeLocal<'scope, Self> {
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
            used: AtomicU32::new(n(unit_start)),
        };
        Self::place(mc, view, 0, |_| {})
    }

    pub fn piece(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, piece: &str) -> ScopeLocal<'scope, Self> {
        let text = of.as_str();
        let at = piece.as_ptr().addr().checked_sub(text.as_ptr().addr()).filter(|&at| at + piece.len() <= text.len());
        match at {
            Some(_) if piece.len() == text.len() => of,
            Some(at) if piece.len() >= VIEW_MIN && !of.named() && (of.unit_ascii() || text.len() - piece.len() <= piece.len()) => {
                let (own, start) = Self::backing(of);
                let count = |s: &str| if of.unit_ascii() { s.len() } else { s.encode_utf16().count() };
                let before = count(&text[..at]);
                let units = of.utf16_len() - before - count(&text[at + piece.len()..]);
                Self::view(mc, own, start + at, piece.len(), of.unit_start() + before, units)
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
        core::ptr::eq(self, o) || (self.len == o.len && if self.named() || o.named() { self.wide() == o.wide() } else { core::ptr::eq(self.as_str(), o.as_str()) || self.as_str() == o.as_str() })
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
        match self.wide().filter(|_| self.named()) {
            Some(w) => w.hash(h),
            None => self.as_str().hash(h),
        }
    }
}

/// Text for any string of UTF-16 units, one to one: a lone surrogate is written as a private-use character of the last 2048
/// (U+10F800 to U+10FFFF), and one of those characters itself as the two that stand for its surrogate pair. All other text
/// is written as it is. Property names are kept this way ([`JsStr::name`]), and source text with lone surrogates.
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
        let mut out = String::with_capacity(units.size_hint().0);
        let hide = |u: u16| char::from_u32(Self::BASE + u32::from(u) - Self::FIRST).unwrap_or(char::REPLACEMENT_CHARACTER);
        for c in char::decode_utf16(units) {
            match c {
                Ok(c) if Self::hidden(c).is_some() => out.extend(c.encode_utf16(&mut [0; 2]).iter().map(|&u| hide(u))),
                Ok(c) => out.push(c),
                Err(e) => out.push(hide(e.unpaired_surrogate())),
            }
        }
        out
    }

    /// How many code units `text` has, and whether it has any of the characters [`HiddenSurrogates::hide`] writes.
    fn scan(text: &str) -> (usize, bool) {
        let (mut units, mut last_plane) = (0, false);
        // in chunks whose counts fit a byte, which the compiler counts many bytes at a time
        for chunk in text.as_bytes().chunks(127) {
            let mut n = 0u8;
            for &b in chunk {
                n += u8::from(b & 0xC0 != 0x80) + u8::from(b >= 0xF0);
                last_plane |= b == 0xF4;
            }
            units += usize::from(n);
        }
        (units, last_plane && Self::any(text))
    }

    /// Whether `text` has any of the characters [`HiddenSurrogates::hide`] writes, which start with the bytes F4 8F.
    pub fn any(text: &str) -> bool {
        text.as_bytes().contains(&0xF4) && text.as_bytes().windows(3).any(|w| w[0] == 0xF4 && w[1] == 0x8F && w[2] >= 0xA0)
    }

    /// The property name of the string `text`, see [`JsStr::name`].
    pub fn name(text: &str) -> alloc::borrow::Cow<'_, str> {
        if Self::any(text) { Self::hide(text.encode_utf16()).into() } else { text.into() }
    }

    /// A property name as text to show: lone surrogates are U+FFFD again.
    pub fn shown(name: &str) -> alloc::borrow::Cow<'_, str> {
        Self::reveal(name).map_or(name.into(), |units| String::from_utf16_lossy(&units).into())
    }

    /// The code units of the string whose name is `name`.
    pub fn units(name: &str) -> alloc::vec::Vec<u16> {
        Self::reveal(name).unwrap_or_else(|| name.encode_utf16().collect())
    }

    /// `map` over the text of a string, around its lone surrogates.
    pub fn map(name: &str, map: impl Fn(&str) -> String) -> String {
        if !Self::any(name) {
            return map(name);
        }
        let mut out = String::with_capacity(name.len());
        let mut run = String::new();
        for c in char::decode_utf16(Self::units(name)) {
            match c {
                Ok(c) => run.push(c),
                Err(e) => {
                    out.push_str(&Self::name(&map(&run)));
                    run.clear();
                    out.push_str(&Self::hide(core::iter::once(e.unpaired_surrogate())));
                }
            }
        }
        out.push_str(&Self::name(&map(&run)));
        out
    }

    pub fn reveal(text: &str) -> Option<alloc::vec::Vec<u16>> {
        if !Self::any(text) {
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
    /// The order of two strings, unit by unit.
    pub fn compare(self, other: Units<'_>) -> core::cmp::Ordering {
        match (self, other) {
            (Units::Ascii(a), Units::Ascii(b)) => a.cmp(b),
            (Units::Wide(a), Units::Wide(b)) => {
                let same = a.chunks(8).zip(b.chunks(8)).take_while(|(x, y)| x == y).count() * 8;
                a.get(same..).unwrap_or_default().cmp(b.get(same..).unwrap_or_default())
            }
            (Units::Ascii(a), Units::Wide(b)) => a.iter().map(|&c| u16::from(c)).cmp(b.iter().copied()),
            (Units::Wide(a), Units::Ascii(b)) => a.iter().copied().cmp(b.iter().map(|&c| u16::from(c))),
        }
    }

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

    use super::{HiddenSurrogates, JsStr};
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

    /// Pieces whose names are their own, joined with each other and with plain ones, are the string that encoding all the units at once gives.
    #[test]
    fn joined_pieces_are_the_string_of_all_their_units() {
        fn check<'scope>(mc: &Mutation<'scope>, got: &JsStr<'scope>, units: &[u16]) {
            let want = JsStr::alloc_units(mc, units);
            assert_eq!((got.as_str(), got.name(), got.lone_surrogates()), (want.as_str(), want.name(), want.lone_surrogates()), "{units:x?}");
            assert_eq!(got.units().iter().collect::<alloc::vec::Vec<_>>(), units);
            assert!(got == &*want, "{units:x?}");
        }
        let pieces: &[&[u16]] = &[
            &[],
            &[0x61],
            &[0xE9, 0x4E2D],
            &[0xD800],
            &[0xDC00],
            &[0xD83D, 0xDE00],
            &[0xDBFE, 0xDC00],
            &[0xDC00, 0x61, 0xD800],
            &[0xD800, 0xD800],
            &[0xDC00, 0xDC00],
            &[0x61, 0xFFFD, 0xDBFF],
            &[0xDFFF, 0xDBFE, 0xDC01],
        ];
        with_heap(|mc| {
            for a in pieces {
                let left = JsStr::alloc_units(mc, a);
                check(mc, &JsStr::concat_ascii(mc, left, b"21", false), &[a, &[0x32, 0x31][..]].concat());
                check(mc, &JsStr::concat_ascii(mc, left, b"21", true), &[&[0x32, 0x31][..], a].concat());
                for b in pieces {
                    let both = JsStr::concat(mc, left, JsStr::alloc_units(mc, b));
                    check(mc, &both, &[*a, *b].concat());
                    for c in pieces {
                        check(mc, &JsStr::concat(mc, both, JsStr::alloc_units(mc, c)), &[*a, *b, *c].concat());
                    }
                }
            }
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

    fn same<'scope>(mc: &Mutation<'scope>, s: &JsStr<'scope>, want: &[u16]) {
        assert!(s.units().iter().eq(want.iter().copied()), "the units");
        assert_eq!(s.utf16_len(), want.len(), "the unit count");
        let lone = char::decode_utf16(want.iter().copied()).any(|c| c.is_err());
        assert_eq!(s.lone_surrogates(), lone, "a lone surrogate or not");
        assert_eq!(s.as_str(), String::from_utf16_lossy(want), "the bytes");
        assert_eq!(s.name(), HiddenSurrogates::hide(want.iter().copied()), "the name");
        assert_eq!(&*JsStr::named_by(mc, s.name()), s, "the string of that name");
    }

    /// Slices, trimmed texts and joins of texts of all sorts, and of each other, have the code units, bytes and name they should.
    /// Slices, trimmed texts and joins of texts of all sorts, and of each other, have the code units, bytes and name they should.
    #[test]
    fn parts_of_parts_are_what_their_units_say() {
        let parts: [&[u16]; 9] = [&[0x61; 40], &[0x20; 3], &[0xE9; 35], &[0x4E2D, 0x61], &[0xD83D, 0xDE00], &[0xD83D], &[0xDE00, 0x62], &[0x62; 200], &[0xDBFF, 0xDFFF]];
        let mut seed = 7_u32;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize % n
        };
        with_heap(|mc| {
            let mut views = 0;
            for round in 0..400 {
                // Lone and hidden surrogates in every fourth one only: a text with a name of its own is copied
                let kinds = if round % 4 == 0 { 9 } else { 5 };
                let mut want: Vec<u16> = (0..=next(12)).flat_map(|_| parts[next(kinds)]).copied().collect();
                let mut s = JsStr::alloc_units(mc, &want);
                for _ in 0..12 {
                    match next(4) {
                        0 => {
                            let extra = parts[next(kinds)];
                            s = JsStr::concat(mc, s, JsStr::alloc_units(mc, extra));
                            want.extend_from_slice(extra);
                        }
                        1 if !s.lone_surrogates() => {
                            s = JsStr::piece(mc, s, s.as_str().trim_matches([' ', 'a']));
                            want = String::from_utf16_lossy(&want).trim_matches([' ', 'a']).encode_utf16().collect();
                        }
                        _ => {
                            let (a, b) = (next(want.len() + 1), next(want.len() + 1));
                            let (a, b) = if next(2) == 0 { (a.min(b), a.max(b)) } else { (a.min(3), want.len() - b.min(3).min(want.len() - a.min(3))) };
                            s = JsStr::slice_units(mc, s, a..b);
                            want = want[a..b].to_vec();
                        }
                    }
                    same(mc, s.get(), &want);
                    views += usize::from(s.buf.is_some() && !s.unit_ascii());
                }
            }
            assert!(views > 500, "{views} views of text that is not ASCII");
        });
    }

    #[test]
    fn a_long_text_taken_from_the_front_is_not_copied() {
        with_heap(|mc| {
            let text: Vec<u16> = (0..5000).map(|i| if i % 7 == 0 { 0x4E2D } else { 0x61 }).collect();
            let whole = JsStr::alloc_units(mc, &text);
            let mut rest = whole;
            while rest.utf16_len() > 100 {
                rest = JsStr::slice_units(mc, rest, 3..rest.utf16_len());
                assert!(rest.buf.is_some_and(|own| core::ptr::eq(own.get(), whole.get())), "a view of the first text");
            }
            same(mc, rest.get(), &text[text.len() - rest.utf16_len()..]);
            for i in 0..2000 {
                let (from, n) = (i * 7919 % 4900, 32 + i % 60);
                same(mc, JsStr::slice_units(mc, whole, from..from + n).get(), &text[from..from + n]);
            }
        });
    }
}
