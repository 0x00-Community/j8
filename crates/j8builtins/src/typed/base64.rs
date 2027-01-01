use alloc::{string::String, vec::Vec};

use j8framework::{ElementKind, Error, ErrorKind, JsString, ObjectKind, Property, Scope, Value, ValueKind, ViewData};

use super::Typed;
use crate::Args;

#[derive(Clone, Copy)]
enum Alphabet {
    Standard,
    Url,
}

impl Alphabet {
    fn option<'scope>(a: &mut Scope<'scope, '_>, options: Value<'scope>) -> Result<Self, Error> {
        match option(a, options, "alphabet")?.kind() {
            ValueKind::Undefined => Ok(Self::Standard),
            ValueKind::String(value) if value.as_str() == "base64" => Ok(Self::Standard),
            ValueKind::String(value) if value.as_str() == "base64url" => Ok(Self::Url),
            _ => Err(a.throw(ErrorKind::Type, "Invalid base64 alphabet")),
        }
    }

    const fn digits(self) -> &'static [u8; 64] {
        match self {
            Self::Standard => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
            Self::Url => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
        }
    }

    const fn value(self, byte: u8) -> Option<u8> {
        match (byte, self) {
            (b'A'..=b'Z', _) => Some(byte - b'A'),
            (b'a'..=b'z', _) => Some(byte - b'a' + 26),
            (b'0'..=b'9', _) => Some(byte - b'0' + 52),
            (b'+', Self::Standard) | (b'-', Self::Url) => Some(62),
            (b'/', Self::Standard) | (b'_', Self::Url) => Some(63),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tail {
    Loose,
    Strict,
    Stop,
}

impl Tail {
    fn option<'scope>(a: &mut Scope<'scope, '_>, options: Value<'scope>) -> Result<Self, Error> {
        match option(a, options, "lastChunkHandling")?.kind() {
            ValueKind::Undefined => Ok(Self::Loose),
            ValueKind::String(value) if value.as_str() == "loose" => Ok(Self::Loose),
            ValueKind::String(value) if value.as_str() == "strict" => Ok(Self::Strict),
            ValueKind::String(value) if value.as_str() == "stop-before-partial" => Ok(Self::Stop),
            _ => Err(a.throw(ErrorKind::Type, "Invalid base64 lastChunkHandling")),
        }
    }
}

fn option<'scope>(a: &mut Scope<'scope, '_>, options: Value<'scope>, key: &str) -> Result<Value<'scope>, Error> {
    match options.kind() {
        ValueKind::Undefined => Ok(Value::Undefined),
        ValueKind::Object(_) => a.get_named(options, key),
        _ => Err(a.throw(ErrorKind::Type, "Base64 options must be an object")),
    }
}

fn input<'scope>(a: &Scope<'scope, '_>, value: Value<'scope>) -> Result<JsString<'scope>, Error> {
    match value.kind() {
        ValueKind::String(text) => Ok(text),
        _ => Err(a.throw(ErrorKind::Type, "Base64 input must be a string")),
    }
}

fn view<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<ViewData<'scope>, Error> {
    match this.as_object().and_then(Scope::typed_array) {
        Some((ElementKind::Uint8, view)) => Ok(view),
        _ => Err(a.throw(ErrorKind::Type, "Receiver must be a Uint8Array")),
    }
}

fn length(a: &Scope<'_, '_>, view: &ViewData<'_>) -> Result<usize, Error> {
    Scope::view_length(view, 1).ok_or_else(|| a.throw(ErrorKind::Type, "Uint8Array is detached or out of bounds"))
}

fn space(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

fn skip_space(input: &[u8], mut offset: usize) -> usize {
    while input.get(offset).is_some_and(|&byte| space(byte)) {
        offset += 1;
    }
    offset
}

fn append_chunk(bytes: &mut Vec<u8>, word: u32, count: usize, strict: bool) -> Result<(), ()> {
    let decoded = (word << (6 * (4 - count))).to_be_bytes();
    if strict && decoded[count] != 0 {
        return Err(());
    }
    bytes.extend_from_slice(&decoded[1..count]);
    Ok(())
}

fn finish(input: &[u8], after_padding: usize, bytes: &mut Vec<u8>, word: u32, count: usize, tail: Tail, read: usize) -> Result<usize, ()> {
    if count < 2 {
        return Err(());
    }
    let next = skip_space(input, after_padding);
    let end = if count == 2 {
        match input.get(next) {
            Some(b'=') => skip_space(input, next + 1),
            None if tail == Tail::Stop => return Ok(read),
            _ => return Err(()),
        }
    } else {
        next
    };
    if end != input.len() {
        return Err(());
    }
    append_chunk(bytes, word, count, tail == Tail::Strict)?;
    Ok(end)
}

fn decode(input: &[u8], alphabet: Alphabet, tail: Tail, limit: usize, bytes: &mut Vec<u8>) -> Result<usize, ()> {
    if limit == 0 {
        return Ok(0);
    }
    let (mut offset, mut read, mut count, mut word) = (0, 0, 0_usize, 0_u32);
    loop {
        offset = skip_space(input, offset);
        let Some(&byte) = input.get(offset) else {
            match (count, tail) {
                (0, _) => return Ok(offset),
                (_, Tail::Stop) => return Ok(read),
                (1, _) | (_, Tail::Strict) => return Err(()),
                (_, Tail::Loose) => {
                    append_chunk(bytes, word, count, false)?;
                    return Ok(offset);
                }
            }
        };
        offset += 1;
        if byte == b'=' {
            return finish(input, offset, bytes, word, count, tail, read);
        }
        let value = alphabet.value(byte).ok_or(())?;
        if limit - bytes.len() == count.saturating_sub(1) {
            return Ok(read);
        }
        word = (word << 6) | u32::from(value);
        count += 1;
        if count == 4 {
            append_chunk(bytes, word, count, false)?;
            read = offset;
            if bytes.len() == limit {
                return Ok(read);
            }
            (count, word) = (0, 0);
        }
    }
}

fn encode(len: usize, mut byte_at: impl FnMut(usize) -> u8, alphabet: Alphabet, omit_padding: bool) -> String {
    let digits = alphabet.digits();
    let mut out = String::with_capacity(len.div_ceil(3) * 4);
    for base in (0..len).step_by(3) {
        let remaining = len - base;
        let first = byte_at(base);
        let second = if remaining >= 2 { byte_at(base + 1) } else { 0 };
        let third = if remaining >= 3 { byte_at(base + 2) } else { 0 };
        out.push(char::from(digits[usize::from(first >> 2)]));
        out.push(char::from(digits[usize::from((first & 3) << 4 | second >> 4)]));
        if remaining >= 2 {
            out.push(char::from(digits[usize::from((second & 15) << 2 | third >> 6)]));
        } else if !omit_padding {
            out.push('=');
        }
        if remaining >= 3 {
            out.push(char::from(digits[usize::from(third & 63)]));
        } else if !omit_padding {
            out.push('=');
        }
    }
    out
}

fn write<'scope>(a: &Scope<'scope, '_>, view: ViewData<'scope>, bytes: &[u8]) {
    let ObjectKind::ArrayBuffer(buffer) = &mut view.buffer.borrow_mut(a.mc).kind else {
        unreachable!("typed array backing");
    };
    if buffer.bytes().is_some_and(|b| b.shared().is_some()) {
        for (i, &byte) in bytes.iter().enumerate() {
            buffer.update(view.offset + i, 1, |_| Some(u64::from(byte)));
        }
    } else {
        buffer.bytes_mut().expect("validated attached buffer")[view.offset..view.offset + bytes.len()].copy_from_slice(bytes);
    }
}

pub(super) fn from_base64<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let input = input(a, args.at(0))?;
    let options = args.at(1);
    let alphabet = Alphabet::option(a, options)?;
    let tail = Tail::option(a, options)?;
    let mut bytes = Vec::new();
    decode(input.as_str().as_bytes(), alphabet, tail, usize::MAX, &mut bytes).map_err(|()| a.throw(ErrorKind::Syntax, "Invalid base64 input"))?;
    array_of(a, &bytes)
}

fn array_of<'scope>(a: &mut Scope<'scope, '_>, bytes: &[u8]) -> Result<Value<'scope>, Error> {
    let kind = ElementKind::Uint8;
    let result = Typed::create(a, kind, a.context.typed_protos[Typed::index_of_kind(kind)], bytes.len())?;
    let (_, view) = Scope::typed_array(result).expect("new Uint8Array");
    write(a, view, bytes);
    Ok(result.into())
}

pub(super) fn set_from_base64<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let view = view(a, this)?;
    a.require_mutable_buffer(view.buffer)?;
    let input = input(a, args.at(0))?;
    let options = args.at(1);
    let alphabet = Alphabet::option(a, options)?;
    let tail = Tail::option(a, options)?;
    let len = length(a, &view)?;
    let mut bytes = Vec::new();
    let read = decode(input.as_str().as_bytes(), alphabet, tail, len, &mut bytes);
    write(a, view, &bytes);
    let read = read.map_err(|()| a.throw(ErrorKind::Syntax, "Invalid base64 input"))?;
    Ok(written(a, read, bytes.len()))
}

fn written<'scope>(a: &Scope<'scope, '_>, read: usize, written: usize) -> Value<'scope> {
    let result = a.object_with(2);
    result.define(a.mc, "read", Property::data(Typed::usize_value(read)));
    result.define(a.mc, "written", Property::data(Typed::usize_value(written)));
    result.into()
}

pub(super) fn set_from_hex<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let view = view(a, this)?;
    a.require_mutable_buffer(view.buffer)?;
    let input = input(a, args.at(0))?;
    let max = length(a, &view)?;
    let mut bytes = Vec::new();
    let read = decode_hex(input, max, &mut bytes);
    write(a, view, &bytes);
    read.map_err(|()| a.throw(ErrorKind::Syntax, "Invalid hexadecimal input"))?;
    Ok(written(a, bytes.len() * 2, bytes.len()))
}

pub(super) fn from_hex<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let input = input(a, args.at(0))?;
    let mut bytes = Vec::new();
    decode_hex(input, usize::MAX, &mut bytes).map_err(|()| a.throw(ErrorKind::Syntax, "Invalid hexadecimal input"))?;
    array_of(a, &bytes)
}

/// Reads at most `max` bytes; those before a character that is no digit are in `bytes` all the same
fn decode_hex(input: JsString<'_>, max: usize, bytes: &mut Vec<u8>) -> Result<(), ()> {
    let len = input.utf16_len();
    if !len.is_multiple_of(2) {
        return Err(());
    }
    let digit = |unit: u16| char::from_u32(u32::from(unit)).and_then(|c| c.to_digit(16));
    let mut units = input.units().iter();
    for _ in 0..max.min(len / 2) {
        let hi = units.next().and_then(digit);
        let lo = units.next().and_then(digit);
        bytes.push(u8::try_from(hi.ok_or(())? * 16 + lo.ok_or(())?).expect("two hex digits fit in one byte"));
    }
    Ok(())
}

pub(super) fn to_hex<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let view = view(a, this)?;
    let len = length(a, &view)?;
    if len.saturating_mul(2) > j8framework::MAX_STRING_LENGTH {
        return Err(a.string_too_long());
    }
    let encoded = encoded(a, &view, |byte_at| {
        let mut out = String::with_capacity(len * 2);
        for byte in (0..len).map(byte_at) {
            out.extend([byte >> 4, byte & 15].map(|digit| char::from(b"0123456789abcdef"[usize::from(digit)])));
        }
        out
    });
    Ok(a.try_string(&encoded)?.into())
}

/// The text `f` makes of the bytes of `view`, which it gets by their index
fn encoded<'scope>(a: &Scope<'scope, '_>, view: &ViewData<'scope>, f: impl FnOnce(&mut dyn FnMut(usize) -> u8) -> String) -> String {
    let ObjectKind::ArrayBuffer(buffer) = &mut view.buffer.borrow_mut(a.mc).kind else {
        unreachable!("typed array backing");
    };
    if buffer.bytes().is_some_and(|b| b.shared().is_some()) {
        f(&mut |i| buffer.update(view.offset + i, 1, |_| None).and_then(|b| u8::try_from(b).ok()).expect("one byte"))
    } else {
        let backing = buffer.bytes().expect("validated attached buffer");
        f(&mut |i| backing[view.offset + i])
    }
}

pub(super) fn to_base64<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let view = view(a, this)?;
    let options = args.at(0);
    let alphabet = Alphabet::option(a, options)?;
    let padding = option(a, options, "omitPadding")?;
    let omit_padding = a.to_boolean(padding);
    let len = length(a, &view)?;
    if len.div_ceil(3) * 4 > j8framework::MAX_STRING_LENGTH {
        return Err(a.string_too_long());
    }
    let encoded = encoded(a, &view, |byte_at| encode(len, byte_at, alphabet, omit_padding));
    Ok(a.try_string(&encoded)?.into())
}
