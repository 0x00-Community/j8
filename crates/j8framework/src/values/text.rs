use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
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
        match Self::try_build(len, |out| {
            fill(out);
            Ok::<(), core::convert::Infallible>(())
        }) {
            Ok(built) => built,
            Err(never) => match never {},
        }
    }

    /// As [`SmallStr::build`] for a fill that can fail part way through (a search it runs is stopped): the text
    /// written so far is dropped and the error returned.
    pub fn try_build<E>(len: usize, fill: impl FnOnce(&mut Pieces) -> Result<(), E>) -> Result<Self, E> {
        if let Ok(n) = u8::try_from(len)
            && len <= INLINE
        {
            let mut bytes = [0; INLINE];
            let mut pieces = Pieces { to: bytes.as_mut_ptr(), len, at: 0 };
            fill(&mut pieces)?;
            assert!(pieces.at == len, "the pieces add up to the announced length");
            return Ok(Self(Repr::Inline { len: n, bytes }));
        }
        let mut buf = Arc::<[u8]>::new_uninit_slice(len);
        let to = Arc::get_mut(&mut buf).expect("a fresh buffer").as_mut_ptr().cast::<u8>();
        let mut pieces = Pieces { to, len, at: 0 };
        fill(&mut pieces)?;
        assert!(pieces.at == len, "the pieces add up to the announced length");
        let raw = Arc::into_raw(unsafe { buf.assume_init() });
        Ok(Self(Repr::Heap(unsafe { Arc::from_raw(raw as *const str) })))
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

/// Room kept past a string that `+` may extend in place: as much as the string holds, but at most this much, so a long string asks for little more than it needs.
const EXTEND_SLACK_MAX: usize = 16 << 20;

/// The longest JS string, in UTF-16 code units (V8's limit, 2^29 - 24). Making a longer one throws a RangeError ("Invalid string length").
pub const MAX_STRING_LENGTH: usize = (1 << 29) - 24;

/// A string could not be made: it would be longer than [`MAX_STRING_LENGTH`], or the heap could not hold it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StringTooLong;

/// The text of a new JS string built piece by piece in Rust. A piece that would make it longer than [`MAX_STRING_LENGTH`] code units is refused
/// before the text grows, so a builder never holds much more than the longest string it may return. What it holds is the string's name
/// ([`JsStr::name`]), in which the halves of a surrogate pair that meet are kept until [`crate::Scope::try_name_string`] makes them one.
#[derive(Default)]
pub struct TextBuilder {
    text: String,
    units: usize,
}

impl TextBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_str(&mut self, piece: &str) -> Result<(), StringTooLong> {
        let units = if piece.is_ascii() { piece.len() } else { piece.encode_utf16().count() };
        self.grow(units)?;
        self.text.push_str(&HiddenSurrogates::name(piece));
        Ok(())
    }

    /// A JS string's text: its code units are already counted.
    pub fn push_js(&mut self, piece: &JsStr<'_>) -> Result<(), StringTooLong> {
        self.grow(piece.utf16_len())?;
        self.text.push_str(piece.name());
        Ok(())
    }

    pub fn push(&mut self, c: char) -> Result<(), StringTooLong> {
        self.push_str(c.encode_utf8(&mut [0; 4]))
    }

    fn grow(&mut self, units: usize) -> Result<(), StringTooLong> {
        self.units = self.units.checked_add(units).filter(|&n| n <= MAX_STRING_LENGTH).ok_or(StringTooLong)?;
        Ok(())
    }

    pub fn name(&self) -> &str {
        &self.text
    }

    pub fn units(&self) -> usize {
        self.units
    }

    pub fn into_name(self) -> String {
        self.text
    }
}

const VIEW_MIN: usize = 32;

/// How many code units lie between two signs of a buffer, see [`JsStr::signs`].
const SIGN: usize = 256;

#[repr(C)]
#[derive(Collect)]
pub struct JsStr<'scope> {
    buf: Option<ScopeLocal<'scope, JsStr<'scope>>>,
    len: u32,
    units: u32,
    // Only private heaps reuse the capacity field as the byte offset of a view.
    cap_or_start: u32,
    // How much of a buffer is taken; of a view, the code units before its first one.
    used: AtomicU32,
}

const _: () = assert!(core::mem::size_of::<JsStr<'static>>() == 24);
const _: () = assert!(core::mem::offset_of!(JsStr<'static>, units) == 12);
const _: () = assert!(JsStr::UNITS_OFFSET == 12);

type Tail<'a> = &'a mut [MaybeUninit<u8>];

/// The bytes that hold how long a string's name is. A buffer has them between its code units and the name, a view right behind its header.
const NAME_HEAD: usize = core::mem::size_of::<u32>();

/// How long a string's name is, for a string that has one of its own ([`JsStr::name`]), and whether the string has lone surrogates.
#[derive(Clone, Copy)]
struct Named {
    len: usize,
    lone: bool,
}

/// What `+` puts together: a string's text, code units and name.
#[derive(Clone, Copy)]
struct Operand<'a> {
    units: Units<'a>,
    bytes: &'a [u8],
    name: &'a [u8],
    named: bool,
    lone: bool,
}

impl<'a> Operand<'a> {
    fn ascii(bytes: &'a [u8]) -> Self {
        Self { units: Units::Ascii(bytes), bytes, name: bytes, named: false, lone: false }
    }

    /// Of this text with `next` after it, when that has a name of its own.
    fn named_with(&self, next: &Self) -> Option<Named> {
        (self.named || next.named).then(|| Named { len: self.name.len() + next.name.len(), lone: self.lone || next.lone })
    }
}

impl<'scope> JsStr<'scope> {
    pub(crate) const UNITS_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, units);

    /// Set in `cap_or_start` of a string that keeps a name of its own, see [`JsStr::name`].
    const NAMED: u32 = 1 << 31;

    /// Set in the length of that name when the string has lone surrogates.
    const LONE: u32 = 1 << 31;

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
        self.named() && self.own_name().lone
    }

    /// Where a buffer that has a name keeps it, after its length.
    fn name_at(&self) -> usize {
        self.capacity().next_multiple_of(2) + 2 * Self::room(self.byte_len(), self.utf16_len(), self.capacity()) + NAME_HEAD
    }

    #[cold]
    fn own_name(&self) -> Named {
        debug_assert!(self.named());
        let head = if self.buf.is_some() { 0 } else { self.name_at() - NAME_HEAD };
        let head = unsafe { self.tail().add(head).cast::<u32>().read_unaligned() };
        Named { len: (head & !Self::LONE) as usize, lone: head & Self::LONE != 0 }
    }

    fn name_head(name: Named) -> Result<[u8; NAME_HEAD], StringTooLong> {
        let len = u32::try_from(name.len).ok().filter(|len| len & Self::LONE == 0).ok_or(StringTooLong)?;
        Ok((len | if name.lone { Self::LONE } else { 0 }).to_ne_bytes())
    }

    /// The text that stands for this string as a property name. [`JsStr::as_str`] shows every lone surrogate as U+FFFD, so strings that differ can share
    /// it; no two strings share a name. It is the text itself for all but the strings [`HiddenSurrogates`] rewrites, and [`crate::Scope::name_string`]
    /// leads back from it.
    #[inline]
    pub fn name(&self) -> &str {
        if self.named() { self.stored_name() } else { self.as_str() }
    }

    #[cold]
    fn stored_name(&self) -> &str {
        // a view that has a name starts where its buffer does, so its name does too
        let own = self.buf.as_ref().map_or(self, |b| ScopeLocal::get(*b));
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(own.tail().add(own.name_at()), self.own_name().len)) }
    }

    fn operand(&self) -> Operand<'_> {
        Operand { units: self.units(), bytes: self.as_bytes(), name: self.name().as_bytes(), named: self.named(), lone: self.lone_surrogates() }
    }

    fn tail(&self) -> *const u8 {
        (&raw const *self).wrapping_add(1).cast()
    }

    fn view_start(&self) -> usize {
        (self.cap_or_start & !Self::NAMED) as usize
    }

    #[inline]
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

    /// The code units of a string that is not all ASCII.
    #[expect(clippy::cast_ptr_alignment)]
    pub fn wide(&self) -> Option<&[u16]> {
        let (own, before) = (self.buf.as_ref().map_or(self, |b| ScopeLocal::get(*b)), self.units_before());
        (!self.unit_ascii()).then(|| unsafe { core::slice::from_raw_parts(own.tail().add(own.capacity().next_multiple_of(2)).cast::<u16>().add(before), self.utf16_len()) })
    }

    /// The code units, or the bytes of a name, a buffer of `cap` bytes has room for when it was made for `len` bytes and `n` of them: the spare is shared
    /// out as the text is.
    fn room(len: usize, n: usize, cap: usize) -> usize {
        let spare = (cap.saturating_sub(len) as u64).saturating_mul(n as u64) / (len.max(1) as u64);
        n.saturating_add(usize::try_from(spare).unwrap_or(usize::MAX))
    }

    pub fn source_text(&self) -> String {
        String::from(if self.lone_surrogates() { self.name() } else { self.as_str() })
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

    #[inline]
    fn place(mc: &Mutation<'scope>, s: Self, tail: usize, fill: impl FnOnce(Tail<'_>)) -> ScopeLocal<'scope, Self> {
        Self::try_place(mc, s, tail, fill).unwrap_or_else(|e| panic!("a string's {tail} bytes: {e}"))
    }

    #[inline]
    fn try_place(mc: &Mutation<'scope>, s: Self, tail: usize, fill: impl FnOnce(Tail<'_>)) -> Result<ScopeLocal<'scope, Self>, paragc::AllocError> {
        mc.gc_scope().try_alloc_tail(s, tail, fill)
    }

    /// Make a string of `len` bytes and `units` code units in a buffer of `cap` bytes, refused when it has more than `max_units` code units (the JS limit
    /// [`MAX_STRING_LENGTH`] for text a program builds) or does not fit the string header or the heap. Nothing is allocated when it is refused.
    fn try_own(
        mc: &Mutation<'scope>,
        len: usize,
        units: usize,
        cap: usize,
        name: Option<Named>,
        max_units: usize,
        fill: impl FnOnce(Tail<'_>, Tail<'_>, Tail<'_>),
    ) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        if units > max_units {
            return Err(StringTooLong);
        }
        let n = |x: usize| u32::try_from(x).ok().filter(|x| x & Self::NAMED == 0).ok_or(StringTooLong);
        let wide = if len == units { 0 } else { Self::room(len, units, cap).checked_mul(2).ok_or(StringTooLong)? };
        let head = if wide == 0 { cap } else { cap.next_multiple_of(2) };
        let (mark, name_head, behind) = match name {
            Some(name) => (Self::NAMED, Self::name_head(name)?, Self::room(len, name.len, cap).checked_add(NAME_HEAD).ok_or(StringTooLong)?),
            None => (0, [0; NAME_HEAD], 0),
        };
        let s = Self { buf: None, len: n(len)?, units: n(units)?, cap_or_start: n(cap)? | mark, used: AtomicU32::new(n(len)?) };
        let text = head.checked_add(wide).and_then(|to| to.checked_add(behind)).ok_or(StringTooLong)?;
        // A name makes up what is behind the units otherwise
        let signs = if name.is_none() { Self::signs(head, wide / 2) } else { (text, 0) };
        let tail = if signs.1 == 0 { text } else { signs.0.checked_add(signs.1 * size_of::<AtomicU32>()).ok_or(StringTooLong)? };
        Self::try_place(mc, s, tail, |t| {
            let (bytes, rest) = t.split_at_mut(head);
            let (code, rest) = rest.split_at_mut(wide);
            if signs.1 != 0 {
                rest.fill(MaybeUninit::new(0));
            }
            let to = name.map_or(0, |name| Self::write(rest, &name_head) + name.len);
            fill(&mut bytes[..len], &mut code[..wide.min(2 * units)], &mut rest[to.min(NAME_HEAD)..to]);
        })
        .map_err(|_| StringTooLong)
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

    pub(crate) fn alloc_known(mc: &Mutation<'scope>, s: &str, ascii: bool) -> ScopeLocal<'scope, Self> {
        Self::text(mc, s, ascii, usize::MAX).unwrap_or_else(|StringTooLong| panic!("a string of {} bytes cannot be made", s.len()))
    }

    /// As [`JsStr::alloc`] for text a program built: refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    pub(crate) fn try_alloc(mc: &Mutation<'scope>, s: &str) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        Self::text(mc, s, s.is_ascii(), MAX_STRING_LENGTH)
    }

    fn text(mc: &Mutation<'scope>, s: &str, ascii: bool, max_units: usize) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let (units, hidden) = if ascii { (s.len(), false) } else { HiddenSurrogates::scan(s) };
        if hidden && units <= max_units { Self::units_text(mc, &s.encode_utf16().collect::<Vec<u16>>(), max_units) } else { Self::plain(mc, s, units, max_units) }
    }

    /// Text of `units` code units that is its own name.
    fn plain(mc: &Mutation<'scope>, s: &str, units: usize, max_units: usize) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        Self::try_own(mc, s.len(), units, s.len(), None, max_units, |bytes, wide, _| {
            Self::write(bytes, s.as_bytes());
            Self::write_units(wide, s.encode_utf16());
        })
    }

    pub(crate) fn alloc_units(mc: &Mutation<'scope>, units: &[u16]) -> ScopeLocal<'scope, Self> {
        Self::units_text(mc, units, usize::MAX).unwrap_or_else(|StringTooLong| panic!("a string of {} code units cannot be made", units.len()))
    }

    /// As [`JsStr::alloc_units`] for text a program built: refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    pub(crate) fn try_alloc_units(mc: &Mutation<'scope>, units: &[u16]) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        Self::units_text(mc, units, MAX_STRING_LENGTH)
    }

    fn units_text(mc: &Mutation<'scope>, units: &[u16], max_units: usize) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        if units.len() > max_units {
            return Err(StringTooLong);
        }
        if units.iter().all(|&u| u < 0x80) {
            return Self::try_own(mc, units.len(), units.len(), units.len(), None, max_units, |bytes, _, _| {
                for (byte, &u) in bytes.iter_mut().zip(units) {
                    byte.write(u.to_le_bytes()[0]);
                }
            });
        }
        let mut len = 0;
        let (mut lone, mut hidden) = (false, false);
        for decoded in char::decode_utf16(units.iter().copied()) {
            match decoded {
                Ok(c) => {
                    len += c.len_utf8();
                    hidden |= HiddenSurrogates::hidden(c).is_some();
                }
                Err(_) => {
                    len += char::REPLACEMENT_CHARACTER.len_utf8();
                    lone = true;
                }
            }
        }
        let name = if lone || hidden { HiddenSurrogates::hide(units.iter().copied()) } else { String::new() };
        let named = (lone || hidden).then_some(Named { len: name.len(), lone });
        Self::try_own(mc, len, units.len(), len, named, max_units, |bytes, wide, to| {
            Self::write(to, name.as_bytes());
            let mut at = 0;
            let mut buffer = [0; 4];
            for decoded in char::decode_utf16(units.iter().copied()) {
                let c = decoded.unwrap_or(char::REPLACEMENT_CHARACTER);
                at += Self::write(&mut bytes[at..], c.encode_utf8(&mut buffer).as_bytes());
            }
            Self::write_units(wide, units.iter().copied());
        })
    }

    /// The string whose name is `name`: the way back from [`JsStr::name`].
    pub(crate) fn named_by(mc: &Mutation<'scope>, name: &str) -> ScopeLocal<'scope, Self> {
        Self::of_name(mc, name, usize::MAX).unwrap_or_else(|StringTooLong| panic!("a string of {} bytes cannot be made", name.len()))
    }

    /// As [`JsStr::named_by`] for text a program built: refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    pub(crate) fn try_named_by(mc: &Mutation<'scope>, name: &str) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        Self::of_name(mc, name, MAX_STRING_LENGTH)
    }

    fn of_name(mc: &Mutation<'scope>, name: &str, max_units: usize) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let (units, hidden) = if name.is_ascii() { (name.len(), false) } else { HiddenSurrogates::scan(name) };
        match hidden.then(|| HiddenSurrogates::reveal(name)).flatten() {
            Some(units) => Self::units_text(mc, &units, max_units),
            None => Self::plain(mc, name, units, max_units),
        }
    }

    pub fn slice_units(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, r: core::ops::Range<usize>) -> ScopeLocal<'scope, Self> {
        if r.start == 0 && r.end == of.utf16_len() {
            return of;
        }
        match of.units() {
            Units::Ascii(b) if b[r.clone()].len() >= VIEW_MIN => Self::view_within(mc, of, [r.start, 0], [r.len(); 2]),
            Units::Ascii(b) => Self::alloc_known(mc, core::str::from_utf8(&b[r]).unwrap_or_default(), true),
            Units::Wide(w) => Self::view_units(mc, of, w, r.clone()).unwrap_or_else(|| Self::alloc_units(mc, &w[r])),
        }
    }

    /// The code units `r` of `of`, which are `w` and not ASCII, as a view of its buffer, unless it has a name of its own or a pair of surrogates is cut.
    fn view_units(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, w: &[u16], r: core::ops::Range<usize>) -> Option<ScopeLocal<'scope, Self>> {
        let cut = |at: usize| w.get(at).is_some_and(|u| (0xDC00..0xE000).contains(u));
        if w[r.clone()].len() < VIEW_MIN || of.named() || cut(r.start) || cut(r.end) {
            return None;
        }
        let (own, start) = Self::backing(of);
        let first = of.units_before();
        let (from, to) = (own.bytes_before(first + r.start), own.bytes_before(first + r.end));
        Some(Self::view_within(mc, of, [from - start, r.start], [to - from, r.len()]))
    }

    /// The code units of a view's buffer before its first one.
    fn units_before(&self) -> usize {
        if self.buf.is_some() { self.used.load(AtomicOrdering::Relaxed) as usize } else { 0 }
    }

    /// Where a buffer without a name of its own keeps how many bytes there are before every `SIGN`th code unit but the first, 0 for what is not known
    /// yet, and how many of these it has for `units` code units.
    fn signs(head: usize, units: usize) -> (usize, usize) {
        ((head + 2 * units).next_multiple_of(align_of::<AtomicU32>()), units / SIGN)
    }

    /// How many bytes the first `n` code units of a buffer have that is not ASCII and has no name of its own. They are counted once.
    #[expect(clippy::cast_ptr_alignment)]
    fn bytes_before(&self, n: usize) -> usize {
        debug_assert!(self.buf.is_none() && !self.unit_ascii() && !self.named());
        let head = self.capacity().next_multiple_of(2);
        let (at, count) = Self::signs(head, Self::room(self.byte_len(), self.utf16_len(), self.capacity()));
        let (units, signs) = unsafe { (core::slice::from_raw_parts(self.tail().add(head).cast::<u16>(), n), core::slice::from_raw_parts(self.tail().add(at).cast::<AtomicU32>(), count)) };
        let signs = &signs[..count.min(n / SIGN)];
        let known = signs.iter().rposition(|sign| sign.load(AtomicOrdering::Relaxed) != 0).map_or(0, |i| i + 1);
        let mut bytes = known.checked_sub(1).map_or(0, |i| signs[i].load(AtomicOrdering::Relaxed) as usize);
        for (sign, units) in signs.iter().zip(units.as_chunks::<SIGN>().0).skip(known) {
            bytes += Self::bytes_of(units);
            sign.store(u32::try_from(bytes).unwrap_or(0), AtomicOrdering::Relaxed);
        }
        bytes + Self::bytes_of(&units[signs.len() * SIGN..])
    }

    /// How many bytes code units without lone surrogates have as UTF-8.
    fn bytes_of(units: &[u16]) -> usize {
        units.iter().map(|&u| 1 + usize::from(u >= 0x80) + usize::from(u >= 0x800) - usize::from((0xD800..0xE000).contains(&u))).sum()
    }

    /// The text of so many bytes and code units in `of` after so many, which has no name of its own.
    fn view_within(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, [skip, before]: [usize; 2], [len, units]: [usize; 2]) -> ScopeLocal<'scope, Self> {
        let (own, start) = Self::backing(of);
        Self::view(mc, own, start + skip, of.units_before() + before, len, units, None)
    }

    pub fn concat(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, b: ScopeLocal<'scope, Self>) -> ScopeLocal<'scope, Self> {
        Self::try_concat(mc, a, b).unwrap_or_else(|StringTooLong| panic!("a string of {} bytes cannot be made", a.byte_len() + b.byte_len()))
    }

    /// `a + b`, refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    #[inline]
    pub(crate) fn try_concat(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, b: ScopeLocal<'scope, Self>) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        match (a.len, b.len) {
            (_, 0) => Ok(a),
            (0, _) => Ok(b),
            _ if a.unit_ascii() && b.unit_ascii() => Self::append(mc, a, b.as_bytes()),
            _ => Self::append_wide(mc, a, &b.operand()),
        }
    }

    /// `s` with ASCII text before or after it, refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    #[inline]
    pub(crate) fn try_concat_ascii(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: &[u8], extra_first: bool) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        debug_assert!(extra.is_ascii(), "appended text is ASCII");
        match (extra.is_empty(), s.unit_ascii(), extra_first) {
            (true, ..) => Ok(s),
            (_, true, false) => Self::append(mc, s, extra),
            (_, true, true) => Self::join_ascii(mc, extra, s.as_bytes(), false),
            (_, false, false) => Self::append_wide(mc, s, &Operand::ascii(extra)),
            (_, false, true) => Self::join(mc, &Operand::ascii(extra), &s.operand(), false),
        }
    }

    /// Two ASCII texts: in the room of the first one's buffer, or else in a new buffer that has room for the next.
    #[inline]
    fn append(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: &[u8]) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let grows = s.byte_len() + extra.len() >= EXTEND_MIN;
        match grows.then(|| Self::extend(mc, s, extra)).flatten() {
            Some(longer) => Ok(longer),
            None => Self::join_ascii(mc, s.as_bytes(), extra, grows),
        }
    }

    #[inline]
    fn join_ascii(mc: &Mutation<'scope>, a: &[u8], b: &[u8], room: bool) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let total = a.len() + b.len();
        let fill = |bytes: Tail<'_>, _: Tail<'_>, _: Tail<'_>| {
            let at = Self::write(bytes, a);
            Self::write(&mut bytes[at..], b);
        };
        if room { Self::own_with_room(mc, total, total, None, fill) } else { Self::try_own(mc, total, total, total, None, MAX_STRING_LENGTH, fill) }
    }

    /// Two texts of which one is not ASCII, as [`JsStr::append`]. A high surrogate at the end of the first and a low one at the start of the second become
    /// one code point, which changes the bytes the first one ends in: only then is the text encoded again.
    #[inline(never)]
    fn append_wide(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: &Operand<'_>) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let first = s.operand();
        if first.units.len() + extra.units.len() > MAX_STRING_LENGTH {
            return Err(StringTooLong);
        }
        let ends = first.units.get(first.units.len() - 1).is_some_and(|u| (0xD800..0xDC00).contains(&u));
        if ends && extra.units.get(0).is_some_and(|u| (0xDC00..0xE000).contains(&u)) {
            return Self::try_alloc_units(mc, &first.units.iter().chain(extra.units.iter()).collect::<Vec<u16>>());
        }
        let grows = first.bytes.len() + extra.bytes.len() >= EXTEND_MIN;
        match grows.then(|| Self::extend_wide(mc, s, &first, extra)).flatten() {
            Some(longer) => Ok(longer),
            None => Self::join(mc, &first, extra, grows),
        }
    }

    /// Two texts of which one is not ASCII and whose surrogates do not meet, in a new buffer.
    fn join(mc: &Mutation<'scope>, a: &Operand<'_>, b: &Operand<'_>, room: bool) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let (units, total, name) = (a.units.len() + b.units.len(), a.bytes.len() + b.bytes.len(), a.named_with(b));
        let fill = |to: Tail<'_>, wide: Tail<'_>, name: Tail<'_>| {
            let at = Self::write(to, a.bytes);
            Self::write(&mut to[at..], b.bytes);
            let at = Self::copy_units(wide, a.units);
            Self::copy_units(&mut wide[at..], b.units);
            if !name.is_empty() {
                let at = Self::write(name, a.name);
                Self::write(&mut name[at..], b.name);
            }
        };
        if room { Self::own_with_room(mc, total, units, name, fill) } else { Self::try_own(mc, total, units, total, name, MAX_STRING_LENGTH, fill) }
    }

    /// A string that `+` may extend in place later: with room past its text ([`EXTEND_SLACK_MAX`] at most), or without when the heap cannot hold the room.
    fn own_with_room(mc: &Mutation<'scope>, total: usize, units: usize, name: Option<Named>, fill: impl Fn(Tail<'_>, Tail<'_>, Tail<'_>)) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let cap = total.saturating_add(total.min(EXTEND_SLACK_MAX)).min((Self::NAMED - 1) as usize);
        Self::try_own(mc, total, units, cap, name, MAX_STRING_LENGTH, &fill).or_else(|StringTooLong| Self::try_own(mc, total, units, total, name, MAX_STRING_LENGTH, fill))
    }

    /// As [`JsStr::extend`] when `a`, whose text is `first`, is not ASCII: the bytes, the code units and the name go into the room its buffer has for each.
    /// Whoever claims the bytes past a text owns the units and the name past it too, as a text's bytes tell how many units it has and how long its name is.
    fn extend_wide(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, first: &Operand<'_>, extra: &Operand<'_>) -> Option<ScopeLocal<'scope, Self>> {
        if a.unit_ascii() || (extra.named && !first.named) {
            return None;
        }
        let (own, start) = Self::backing(a);
        if start != 0 {
            return None;
        }
        debug_assert!(!own.unit_ascii(), "a buffer has the units of its views");
        debug_assert!(own.named() == first.named, "a view has a name of its own when its buffer has");
        let (end, total, name) = (first.bytes.len(), first.units.len() + extra.units.len(), first.named_with(extra));
        let (len, cap) = (own.byte_len(), own.capacity());
        if cap.checked_sub(end)? < extra.bytes.len() || Self::room(len, own.utf16_len(), cap) < total {
            return None;
        }
        if name.is_some_and(|name| Self::room(len, own.own_name().len, cap) < name.len || Self::name_head(name).is_err()) {
            return None;
        }
        let (from, to) = (u32::try_from(end).ok()?, u32::try_from(end + extra.bytes.len()).ok()?);
        own.used.compare_exchange(from, to, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed).ok()?;
        let tail = own.as_ptr().cast_mut().wrapping_add(1).cast::<MaybeUninit<u8>>();
        let at = cap.next_multiple_of(2) + 2 * first.units.len();
        unsafe {
            core::ptr::copy_nonoverlapping(extra.bytes.as_ptr().cast(), tail.add(end), extra.bytes.len());
            Self::copy_units(core::slice::from_raw_parts_mut(tail.add(at), 2 * extra.units.len()), extra.units);
            if name.is_some() {
                core::ptr::copy_nonoverlapping(extra.name.as_ptr().cast(), tail.add(own.name_at() + first.name.len()), extra.name.len());
            }
        }
        Some(Self::view(mc, own, start, 0, end + extra.bytes.len(), total, name))
    }

    /// `a` with the ASCII text `bytes` after it, written into the room of its own buffer when that has it. Both are ASCII.
    #[inline]
    fn extend(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, bytes: &[u8]) -> Option<ScopeLocal<'scope, Self>> {
        if a.byte_len() + bytes.len() > MAX_STRING_LENGTH {
            return None;
        }
        let (own, start) = Self::backing(a);
        let end = start + a.byte_len();
        if own.capacity().checked_sub(end)? < bytes.len() {
            return None;
        }
        let (from, to) = (u32::try_from(end).ok()?, u32::try_from(end + bytes.len()).ok()?);
        own.used.compare_exchange(from, to, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed).ok()?;
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), own.as_ptr().cast_mut().add(1).cast::<u8>().add(end), bytes.len()) };
        Some(Self::view(mc, own, start, 0, a.byte_len() + bytes.len(), a.byte_len() + bytes.len(), None))
    }

    /// The text of `len` bytes and `units` code units that starts in the buffer `own` at byte `start`, after `before` code units.
    #[inline]
    fn view(mc: &Mutation<'scope>, own: ScopeLocal<'scope, Self>, start: usize, before: usize, len: usize, units: usize, name: Option<Named>) -> ScopeLocal<'scope, Self> {
        let n = |x: usize| u32::try_from(x).expect("a string is shorter than 4 GiB");
        let mark = if name.is_some() { Self::NAMED } else { 0 };
        let head = name.map(|name| Self::name_head(name).unwrap_or_else(|StringTooLong| panic!("a name is shorter than 2 GiB")));
        let view = Self { buf: Some(own), len: n(len), units: n(units), cap_or_start: n(start) | mark, used: AtomicU32::new(n(before)) };
        Self::place(mc, view, head.map_or(0, |head| head.len()), |t| {
            Self::write(t, head.as_ref().map_or(&[], |head| head));
        })
    }

    pub fn piece(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, piece: &str) -> ScopeLocal<'scope, Self> {
        let text = of.as_str();
        let at = piece.as_ptr().addr().checked_sub(text.as_ptr().addr()).filter(|&at| at + piece.len() <= text.len());
        match at {
            Some(_) if piece.len() == text.len() => of,
            Some(at) if of.unit_ascii() && piece.len() >= VIEW_MIN => Self::view_within(mc, of, [at, 0], [piece.len(); 2]),
            // Most of the text, as what `trim` leaves: to count what is around it is less work than to copy it
            Some(at) if !of.named() && piece.len() >= VIEW_MIN.max(text.len() - piece.len()) => {
                let count = |text: &str| text.encode_utf16().count();
                let (before, after) = (count(&text[..at]), count(&text[at + piece.len()..]));
                Self::view_within(mc, of, [at, before], [piece.len(), of.utf16_len() - before - after])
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
        self.len == o.len && if self.named() || o.named() { self.wide() == o.wide() } else { self.as_str() == o.as_str() }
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
    use alloc::borrow::ToOwned;
    use alloc::string::String;
    use alloc::vec::Vec;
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
            let joined = JsStr::try_concat_ascii(mc, left, b"21", false).expect("within the limit");
            assert_eq!(&*joined, &*JsStr::concat(mc, left, digits), "ASCII digits after a non-ASCII string");
            let before = JsStr::try_concat_ascii(mc, left, b"21", true).expect("within the limit");
            assert_eq!(&*before, &*JsStr::concat(mc, digits, left), "ASCII digits before a non-ASCII string");
            let high = JsStr::alloc_units(mc, &[0xD800]);
            let low = JsStr::alloc_units(mc, &[0xDE00]);
            let pair = JsStr::concat(mc, high, low);
            assert!(!pair.lone_surrogates(), "a split surrogate pair is one code point");
            assert_eq!(pair.utf16_len(), 2, "the pair is two units");
            assert_eq!((pair.code_unit(0), pair.code_unit(1)), (Some(0xD800), Some(0xDE00)), "the units stay the surrogate pair");
            assert_eq!(pair.as_str().chars().count(), 1, "the pair is one scalar");
            let held = JsStr::try_concat_ascii(mc, high, b"A", false).expect("within the limit");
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
                check(mc, &JsStr::try_concat_ascii(mc, left, b"21", false).expect("within the limit"), &[a, &[0x32, 0x31][..]].concat());
                check(mc, &JsStr::try_concat_ascii(mc, left, b"21", true).expect("within the limit"), &[&[0x32, 0x31][..], a].concat());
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
            let pre = JsStr::try_concat_ascii(mc, fresh, b"n", true).expect("within the limit");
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

    #[test]
    fn appends_that_are_not_ascii_share_a_buffer() {
        with_heap(|mc| {
            let pieces: [&[u16]; 7] = [&[0x61, 0x62], &[0xE9], &[0x4E2D, 0x6587], &[0xD83D, 0xDE00], &[0xDC00], &[0xD800], &[0xDBFE, 0xDC00]];
            let mut want = alloc::vec![0xE9];
            let mut s = JsStr::alloc_units(mc, &want);
            let mut buffers = alloc::collections::BTreeSet::new();
            for i in 0..3000 {
                let piece = pieces[i * 5 % 7];
                want.extend_from_slice(piece);
                s = JsStr::concat(mc, s, JsStr::alloc_units(mc, piece));
                if i % 97 == 0 {
                    same(mc, &s, &want);
                }
                if s.byte_len() >= super::EXTEND_MIN {
                    buffers.insert(JsStr::backing(s).0.as_ptr().addr());
                }
            }
            same(mc, &s, &want);
            assert!(buffers.len() < 40, "{} buffers for 3000 appends", buffers.len());
        });
    }

    #[test]
    fn two_continuations_of_a_wide_text_do_not_see_each_other() {
        with_heap(|mc| {
            let text = |unit: u16, n: usize| alloc::vec![unit; n];
            for unit in [0x4E2D, 0xDC00, 0xDBFF] {
                let base = JsStr::concat(mc, JsStr::alloc_units(mc, &text(unit, 100)), JsStr::alloc(mc, "x"));
                let one = JsStr::concat(mc, base, JsStr::alloc(mc, "é"));
                let other = JsStr::try_concat_ascii(mc, base, b"!", false).expect("within the limit");
                let head = [text(unit, 100), alloc::vec![0x78]].concat();
                same(mc, &base, &head);
                same(mc, &one, &[&head[..], &[0xE9]].concat());
                same(mc, &other, &[&head[..], &[0x21]].concat());
                assert_ne!(&*one, &*other);
            }
        });
    }

    #[test]
    fn a_name_of_its_own_comes_and_goes_with_the_text() {
        with_heap(|mc| {
            let plain = JsStr::alloc_units(mc, &[0x4E2D; 100]);
            let grown = JsStr::concat(mc, plain, JsStr::alloc(mc, "x"));
            assert!(core::ptr::eq(grown.name(), grown.as_str()), "ordinary text is its own name");
            // U+10F800, which stands for a lone U+D800 in a name
            let mut want = [&[0x4E2D; 100][..], &[0x78]].concat();
            want.extend([0xDBFE, 0xDC00]);
            let private = JsStr::concat(mc, grown, JsStr::alloc(mc, "\u{10F800}"));
            same(mc, &private, &want);
            assert_ne!(private.name(), private.as_str());
            assert_ne!(JsStr::alloc_units(mc, &[0xD800]).name(), JsStr::alloc(mc, "\u{10F800}").name());
            let after = JsStr::concat(mc, private, JsStr::alloc(mc, "é"));
            want.push(0xE9);
            same(mc, &after, &want);
            assert!(core::ptr::eq(&raw const *JsStr::backing(after).0, &raw const *JsStr::backing(private).0), "in the room of the same buffer");
            let head = JsStr::slice_units(mc, after, 0..101);
            same(mc, &head, &want[..101]);
            assert!(core::ptr::eq(head.name(), head.as_str()));
        });
    }

    #[test]
    fn surrogates_that_meet_pair_up_in_a_long_text() {
        with_heap(|mc| {
            let mut head = alloc::vec![0x4E2D; 100];
            head.push(0xD83D);
            let high = JsStr::concat(mc, JsStr::alloc_units(mc, &head[..100]), JsStr::alloc_units(mc, &[0xD83D]));
            same(mc, &high, &head);
            let pair = JsStr::concat(mc, high, JsStr::alloc_units(mc, &[0xDE00, 0x61]));
            same(mc, &pair, &[&head[..], &[0xDE00, 0x61]].concat());
            assert!(!pair.lone_surrogates(), "the two halves are one code point");
            let apart = JsStr::concat(mc, high, JsStr::alloc_units(mc, &[0x61, 0xDE00]));
            assert!(apart.lone_surrogates(), "the halves do not touch");
            same(mc, &high, &head);
        });
    }

    #[test]
    fn a_short_or_prepended_wide_text_has_no_room() {
        with_heap(|mc| {
            let short = JsStr::concat(mc, JsStr::alloc(mc, "é"), JsStr::alloc(mc, "é"));
            assert_eq!(short.capacity(), short.byte_len());
            let long = JsStr::alloc_units(mc, &[0x4E2D; 100]);
            let first = JsStr::try_concat_ascii(mc, long, b"n", true).expect("within the limit");
            assert_eq!(first.capacity(), first.byte_len());
            assert_eq!(first.code_unit(0), Some(0x6E));
        });
    }
}
