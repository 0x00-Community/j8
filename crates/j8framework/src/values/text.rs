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
/// before the text grows, so a builder never holds much more than the longest string it may return.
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
        self.text.push_str(piece);
        Ok(())
    }

    /// A JS string's text: its code units are already counted.
    pub fn push_js(&mut self, piece: &JsStr<'_>) -> Result<(), StringTooLong> {
        self.grow(piece.utf16_len())?;
        self.text.push_str(piece.as_str());
        Ok(())
    }

    pub fn push(&mut self, c: char) -> Result<(), StringTooLong> {
        self.grow(c.len_utf16())?;
        self.text.push(c);
        Ok(())
    }

    fn grow(&mut self, units: usize) -> Result<(), StringTooLong> {
        self.units = self.units.checked_add(units).filter(|&n| n <= MAX_STRING_LENGTH).ok_or(StringTooLong)?;
        Ok(())
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn units(&self) -> usize {
        self.units
    }

    pub fn into_string(self) -> String {
        self.text
    }
}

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
    pub(crate) const UNITS_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, units);

    const LONE: u32 = 1 << 31;

    fn capacity(&self) -> usize {
        debug_assert!(self.buf.is_none());
        (self.cap_or_start & !Self::LONE) as usize
    }

    #[inline]
    pub fn lone_surrogates(&self) -> bool {
        self.cap_or_start & Self::LONE != 0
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
        (self.cap_or_start & !Self::LONE) as usize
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

    /// The code units of a string that is not all ASCII. A view that has some starts at its buffer's first one ([`JsStr::extend_wide`] makes no other).
    #[expect(clippy::cast_ptr_alignment)]
    pub fn wide(&self) -> Option<&[u16]> {
        let own = self.buf.as_ref().map_or(self, |b| ScopeLocal::get(*b));
        (!self.unit_ascii()).then(|| unsafe { core::slice::from_raw_parts(own.tail().add(own.capacity().next_multiple_of(2)).cast::<u16>(), self.utf16_len()) })
    }

    /// The code units a buffer of `cap` bytes has room for when it was made for `len` bytes and `units` code units: the spare is shared out as the text is.
    fn unit_room(len: usize, units: usize, cap: usize) -> usize {
        let spare = (cap.saturating_sub(len) as u64).saturating_mul(units as u64) / (len.max(1) as u64);
        units.saturating_add(usize::try_from(spare).unwrap_or(usize::MAX))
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

    #[inline]
    fn place(mc: &Mutation<'scope>, s: Self, tail: usize, fill: impl FnOnce(Tail<'_>)) -> ScopeLocal<'scope, Self> {
        Self::try_place(mc, s, tail, fill).unwrap_or_else(|e| panic!("a string's {tail} bytes: {e}"))
    }

    #[inline]
    fn try_place(mc: &Mutation<'scope>, s: Self, tail: usize, fill: impl FnOnce(Tail<'_>)) -> Result<ScopeLocal<'scope, Self>, paragc::AllocError> {
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        return mc.gc_scope().try_alloc_shared_tail(s, tail, fill);
        #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
        mc.gc_scope().try_alloc_tail(s, tail, fill)
    }

    /// Make a string of `len` bytes and `units` code units in a buffer of `cap` bytes, refused when it has more than `max_units` code units (the JS limit
    /// [`MAX_STRING_LENGTH`] for text a program builds) or does not fit the string header or the heap. Nothing is allocated when it is refused.
    fn try_own(mc: &Mutation<'scope>, len: usize, units: usize, cap: usize, lone: bool, max_units: usize, fill: impl FnOnce(Tail<'_>, Tail<'_>)) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        if units > max_units {
            return Err(StringTooLong);
        }
        let n = |x: usize| u32::try_from(x).ok().filter(|x| x & Self::LONE == 0).ok_or(StringTooLong);
        let wide = if len == units && !lone { 0 } else { Self::unit_room(len, units, cap).checked_mul(2).ok_or(StringTooLong)? };
        let head = if wide == 0 { cap } else { cap.next_multiple_of(2) };
        let mark = if lone { Self::LONE } else { 0 };
        let s = Self {
            buf: None,
            len: n(len)?,
            units: n(units)?,
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            start: 0,
            cap_or_start: n(cap)? | mark,
            used: AtomicU32::new(n(len)?),
        };
        let tail = head.checked_add(wide).ok_or(StringTooLong)?;
        Self::try_place(mc, s, tail, |t| {
            let (bytes, rest) = t.split_at_mut(head);
            fill(&mut bytes[..len], &mut rest[..wide.min(2 * units)]);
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
        let units = if ascii { s.len() } else { s.encode_utf16().count() };
        Self::try_own(mc, s.len(), units, s.len(), false, max_units, |bytes, wide| {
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
            return Self::try_own(mc, units.len(), units.len(), units.len(), false, max_units, |bytes, _| {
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
        Self::try_own(mc, len, units.len(), len, lone, max_units, |bytes, wide| {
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
            _ => Self::append_wide(mc, a, b.units(), b.as_bytes(), b.lone_surrogates()),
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
            (_, false, false) => Self::append_wide(mc, s, Units::Ascii(extra), extra, false),
            (_, false, true) => Self::join(mc, Units::Ascii(extra), s.units(), [extra, s.as_bytes()], s.lone_surrogates(), false),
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
        let fill = |bytes: Tail<'_>, _: Tail<'_>| {
            let at = Self::write(bytes, a);
            Self::write(&mut bytes[at..], b);
        };
        if room { Self::own_with_room(mc, total, total, false, fill) } else { Self::try_own(mc, total, total, total, false, MAX_STRING_LENGTH, fill) }
    }

    /// Two texts of which one is not ASCII, as [`JsStr::append`]. A high surrogate at the end of the first and a low one at the start of the second become
    /// one code point, which changes the bytes the first one ends in: only then is the text encoded again.
    #[inline(never)]
    fn append_wide(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: Units<'_>, bytes: &[u8], lone: bool) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let first = s.units();
        if first.len() + extra.len() > MAX_STRING_LENGTH {
            return Err(StringTooLong);
        }
        let ends = first.get(first.len() - 1).is_some_and(|u| (0xD800..0xDC00).contains(&u));
        if ends && extra.get(0).is_some_and(|u| (0xDC00..0xE000).contains(&u)) {
            return Self::try_alloc_units(mc, &first.iter().chain(extra.iter()).collect::<Vec<u16>>());
        }
        let lone = lone || s.lone_surrogates();
        let grows = s.byte_len() + bytes.len() >= EXTEND_MIN;
        match grows.then(|| Self::extend_wide(mc, s, extra, bytes, lone)).flatten() {
            Some(longer) => Ok(longer),
            None => Self::join(mc, first, extra, [s.as_bytes(), bytes], lone, grows),
        }
    }

    /// Two texts of which one is not ASCII and whose surrogates do not meet, in a new buffer.
    fn join(mc: &Mutation<'scope>, a: Units<'_>, b: Units<'_>, bytes: [&[u8]; 2], lone: bool, room: bool) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let (units, total) = (a.len() + b.len(), bytes[0].len() + bytes[1].len());
        let fill = |to: Tail<'_>, wide: Tail<'_>| {
            let at = Self::write(to, bytes[0]);
            Self::write(&mut to[at..], bytes[1]);
            let at = Self::copy_units(wide, a);
            Self::copy_units(&mut wide[at..], b);
        };
        if room { Self::own_with_room(mc, total, units, lone, fill) } else { Self::try_own(mc, total, units, total, lone, MAX_STRING_LENGTH, fill) }
    }

    /// A string that `+` may extend in place later: with room past its text ([`EXTEND_SLACK_MAX`] at most), or without when the heap cannot hold the room.
    fn own_with_room(mc: &Mutation<'scope>, total: usize, units: usize, lone: bool, fill: impl Fn(Tail<'_>, Tail<'_>)) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let cap = total.saturating_add(total.min(EXTEND_SLACK_MAX)).min((Self::LONE - 1) as usize);
        Self::try_own(mc, total, units, cap, lone, MAX_STRING_LENGTH, &fill).or_else(|StringTooLong| Self::try_own(mc, total, units, total, lone, MAX_STRING_LENGTH, fill))
    }

    /// As [`JsStr::extend`] when `a` is not ASCII: the bytes and the code units go into the room its buffer has for each. Whoever claims the bytes past a text owns
    /// the units past it too, as a text's bytes tell how many units it has.
    fn extend_wide(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, units: Units<'_>, bytes: &[u8], lone: bool) -> Option<ScopeLocal<'scope, Self>> {
        if a.unit_ascii() {
            return None;
        }
        let (own, start) = Self::backing(a);
        debug_assert!(start == 0 && !own.unit_ascii(), "a view with units of its own starts at its buffer's start");
        let (end, total) = (a.byte_len(), a.utf16_len() + units.len());
        if own.capacity().checked_sub(end)? < bytes.len() || Self::unit_room(own.byte_len(), own.utf16_len(), own.capacity()) < total {
            return None;
        }
        let (from, to) = (u32::try_from(end).ok()?, u32::try_from(end + bytes.len()).ok()?);
        own.used.compare_exchange(from, to, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed).ok()?;
        let tail = own.as_ptr().cast_mut().wrapping_add(1).cast::<MaybeUninit<u8>>();
        let at = own.capacity().next_multiple_of(2) + 2 * a.utf16_len();
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), tail.add(end), bytes.len());
            Self::copy_units(core::slice::from_raw_parts_mut(tail.add(at), 2 * units.len()), units);
        }
        Some(Self::view(mc, own, start, end + bytes.len(), total, lone))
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
        Some(Self::view(mc, own, start, a.byte_len() + bytes.len(), a.byte_len() + bytes.len(), false))
    }

    #[inline]
    fn view(mc: &Mutation<'scope>, own: ScopeLocal<'scope, Self>, start: usize, len: usize, units: usize, lone: bool) -> ScopeLocal<'scope, Self> {
        let n = |x: usize| u32::try_from(x).expect("a string is shorter than 4 GiB");
        let mark = if lone { Self::LONE } else { 0 };
        let view = Self {
            buf: Some(own),
            len: n(len),
            units: n(units),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            start: n(start),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            cap_or_start: mark,
            #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
            cap_or_start: n(start) | mark,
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
                Self::view(mc, own, start + at, piece.len(), piece.len(), false)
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

    fn same(s: &JsStr<'_>, want: &[u16]) {
        assert!(s.units().iter().eq(want.iter().copied()), "the units");
        assert_eq!(s.utf16_len(), want.len(), "the unit count");
        let lone = char::decode_utf16(want.iter().copied()).any(|c| c.is_err());
        assert_eq!(s.lone_surrogates(), lone, "a lone surrogate or not");
        assert_eq!(s.as_str(), String::from_utf16_lossy(want), "the bytes");
    }

    #[test]
    fn appends_that_are_not_ascii_share_a_buffer() {
        with_heap(|mc| {
            let pieces: [&[u16]; 6] = [&[0x61, 0x62], &[0xE9], &[0x4E2D, 0x6587], &[0xD83D, 0xDE00], &[0xDC00], &[0xD800]];
            let mut want = alloc::vec![0xE9];
            let mut s = JsStr::alloc_units(mc, &want);
            let mut buffers = alloc::collections::BTreeSet::new();
            for i in 0..3000 {
                let piece = pieces[i * 7 % 6];
                want.extend_from_slice(piece);
                s = JsStr::concat(mc, s, JsStr::alloc_units(mc, piece));
                if i % 97 == 0 {
                    same(&s, &want);
                }
                if s.byte_len() >= super::EXTEND_MIN {
                    buffers.insert(JsStr::backing(s).0.as_ptr().addr());
                }
            }
            same(&s, &want);
            assert!(buffers.len() < 40, "{} buffers for 3000 appends", buffers.len());
        });
    }

    #[test]
    fn two_continuations_of_a_wide_text_do_not_see_each_other() {
        with_heap(|mc| {
            let text = |unit: u16, n: usize| alloc::vec![unit; n];
            for unit in [0x4E2D, 0xDC00] {
                let base = JsStr::concat(mc, JsStr::alloc_units(mc, &text(unit, 100)), JsStr::alloc(mc, "x"));
                let one = JsStr::concat(mc, base, JsStr::alloc(mc, "é"));
                let other = JsStr::try_concat_ascii(mc, base, b"!", false).expect("within the limit");
                let head = [text(unit, 100), alloc::vec![0x78]].concat();
                same(&base, &head);
                same(&one, &[&head[..], &[0xE9]].concat());
                same(&other, &[&head[..], &[0x21]].concat());
                assert_ne!(&*one, &*other);
            }
        });
    }

    #[test]
    fn surrogates_that_meet_pair_up_in_a_long_text() {
        with_heap(|mc| {
            let mut head = alloc::vec![0x4E2D; 100];
            head.push(0xD83D);
            let high = JsStr::concat(mc, JsStr::alloc_units(mc, &head[..100]), JsStr::alloc_units(mc, &[0xD83D]));
            same(&high, &head);
            let pair = JsStr::concat(mc, high, JsStr::alloc_units(mc, &[0xDE00, 0x61]));
            same(&pair, &[&head[..], &[0xDE00, 0x61]].concat());
            assert!(!pair.lone_surrogates(), "the two halves are one code point");
            let apart = JsStr::concat(mc, high, JsStr::alloc_units(mc, &[0x61, 0xDE00]));
            assert!(apart.lone_surrogates(), "the halves do not touch");
            same(&high, &head);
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
