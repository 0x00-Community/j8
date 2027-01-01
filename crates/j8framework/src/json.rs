use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use crate::{Error, ErrorKind, HiddenSurrogates, JsObject, Property, Scope, ShapeRef, Slot, Value};

const SHAPES_CACHED: usize = 8;

/// The bytes that a JSON string cannot hold as they are.
pub const ESCAPE: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 0x20 {
        t[i] = 1;
        i += 1;
    }
    t[b'"' as usize] = 1;
    t[b'\\' as usize] = 1;
    t
};

#[inline]
fn has_zero_byte(word: u64) -> bool {
    word.wrapping_sub(0x0101_0101_0101_0101) & !word & 0x8080_8080_8080_8080 != 0
}

#[inline]
pub fn unescaped_prefix(bytes: &[u8]) -> usize {
    let special = |&b: &u8| ESCAPE[usize::from(b)] != 0;
    let initial = bytes.len().min(8);
    if let Some(at) = bytes[..initial].iter().position(special) {
        return at;
    }
    if bytes.len() == initial {
        return initial;
    }
    initial + unescaped_words(&bytes[initial..])
}

#[inline(never)]
fn unescaped_words(bytes: &[u8]) -> usize {
    let special = |&b: &u8| ESCAPE[usize::from(b)] != 0;
    let (words, tail) = bytes.as_chunks::<8>();
    for (i, word) in words.iter().enumerate() {
        let word = u64::from_ne_bytes(*word);
        if has_zero_byte(word & u64::from_ne_bytes([0xe0; 8])) || has_zero_byte(word ^ u64::from_ne_bytes([b'"'; 8])) || has_zero_byte(word ^ u64::from_ne_bytes([b'\\'; 8])) {
            let start = i * 8;
            return start + bytes[start..start + 8].iter().position(special).expect("a special byte in this word");
        }
    }
    bytes.len() - tail.len() + tail.iter().position(special).unwrap_or(tail.len())
}

struct Parser<'s, 'a, 'scope, 'x> {
    a: &'a mut Scope<'scope, 'x>,
    text: &'s str,
    pos: usize,
    shapes: Vec<(Vec<String>, ShapeRef<'scope>)>,
    spare_pairs: Vec<Vec<(Cow<'s, str>, Value<'scope>)>>,
    spare_items: Vec<Vec<Value<'scope>>>,
    scratch: String,
}

impl<'s, 'scope> Parser<'s, '_, 'scope, '_> {
    fn units(text: &str) -> Vec<u16> {
        HiddenSurrogates::reveal(text).unwrap_or_else(|| text.encode_utf16().collect())
    }

    /// What is wrong at this position, by line and column too.
    #[cold]
    #[inline(never)]
    fn error(&self, what: &str) -> Error {
        self.placed(&alloc::format!("{what} in JSON"))
    }

    #[cold]
    fn placed(&self, what: &str) -> Error {
        const NEW_LINE: [u16; 2] = [0x0a, 0x0d];
        let before = Self::units(&self.text[..self.pos]);
        let breaks = before.iter().enumerate().filter(|&(i, u)| NEW_LINE.contains(u) && !(*u == NEW_LINE[1] && before.get(i + 1) == Some(&NEW_LINE[0])));
        let line = 1 + breaks.count();
        let column = 1 + before.iter().rev().take_while(|u| !NEW_LINE.contains(u)).count();
        Error::Syntax(alloc::format!("{what} at position {} (line {line} column {column})", before.len()))
    }

    /// The text goes on in a way that it cannot, or ends where a value has to be.
    #[cold]
    #[inline(never)]
    fn unexpected(&self) -> Error {
        const AROUND: usize = 10;
        const NOT_JSON: [&str; 4] = ["undefined", "NaN", "Infinity", "[object Object]"];
        let found = match self.text[self.pos..].chars().next() {
            None => return Error::Syntax(String::from("Unexpected end of JSON input")),
            Some('0'..='9' | '-') => return self.error("Unexpected number"),
            Some('"') => return self.error("Unexpected string"),
            Some(c) => c,
        };
        if NOT_JSON.contains(&self.text) {
            return Error::Syntax(alloc::format!("\"{}\" is not valid JSON", self.text));
        }
        let (all, at) = (Self::units(self.text), Self::units(&self.text[..self.pos]).len());
        let long = all.len() > 2 * AROUND;
        let from = if long { at.saturating_sub(AROUND) } else { 0 };
        let to = if long && at + AROUND < all.len() { at + AROUND } else { all.len() };
        let (cut_before, cut_after) = (if from > 0 || (long && at == AROUND) { "..." } else { "" }, if to < all.len() { "..." } else { "" });
        let part = HiddenSurrogates::hide(all[from..to].iter().copied());
        let found = String::from(found);
        let (found, part) = (HiddenSurrogates::shown(&found), HiddenSurrogates::shown(&part));
        Error::Syntax(alloc::format!("Unexpected token '{found}', {cut_before}\"{part}\"{cut_after} is not valid JSON"))
    }

    /// The first byte that is not what `literal` has there.
    #[cold]
    fn not_literal(&mut self, literal: &str) -> Error {
        self.pos += literal.bytes().zip(self.text[self.pos..].bytes()).take_while(|(a, b)| a == b).count();
        self.unexpected()
    }

    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.text.as_bytes().get(self.pos) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn eat(&mut self, lit: &[u8]) -> bool {
        if self.text.as_bytes()[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, b: u8, what: &str) -> Result<(), Error> {
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error(what))
        }
    }

    fn value(&mut self) -> Result<Value<'scope>, Error> {
        self.a.check_stop()?;
        self.skip_ws();
        let v = match self.peek() {
            Some(b'{') => self.object()?,
            Some(b'[') => self.array()?,
            Some(b'"') => self.string_value()?,
            Some(b'-' | b'0'..=b'9') => self.number()?,
            Some(b't') if self.eat(b"true") => true.into(),
            Some(b'f') if self.eat(b"false") => false.into(),
            Some(b'n') if self.eat(b"null") => Value::Null,
            Some(b't') => return Err(self.not_literal("true")),
            Some(b'f') => return Err(self.not_literal("false")),
            Some(b'n') => return Err(self.not_literal("null")),
            _ => return Err(self.unexpected()),
        };
        self.skip_ws();
        Ok(v)
    }

    fn object(&mut self) -> Result<Value<'scope>, Error> {
        self.a.check_stack()?;
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(self.a.object().into());
        }
        let mut pairs = self.spare_pairs.pop().unwrap_or_default();
        pairs.clear();
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.error(if pairs.is_empty() { "Expected property name or '}'" } else { "Expected double-quoted property name" }));
            }
            let k = self.string()?;
            self.skip_ws();
            self.expect(b':', "Expected ':' after property name")?;
            let v = self.value()?;
            pairs.push((k, v));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    let o = self.build(&pairs);
                    pairs.clear();
                    self.spare_pairs.push(pairs);
                    return Ok(o.into());
                }
                _ => return Err(self.error("Expected ',' or '}' after property value")),
            }
        }
    }

    fn build(&mut self, pairs: &[(Cow<'s, str>, Value<'scope>)]) -> JsObject<'scope> {
        let n = pairs.len();
        if let Some(hit) = self.shapes.iter().rposition(|(keys, shape)| shape.len() == n && keys.len() == n && keys.iter().zip(pairs).all(|(k, (p, _))| k.as_str() == p.as_ref())) {
            let last = self.shapes.len() - 1;
            if hit != last {
                self.shapes.swap(hit, last);
            }
            let o = self.a.object_with(n);
            o.fill(self.a.mc, self.shapes[last].1, pairs.iter().map(|&(_, v)| Slot::Data(v)));
            return o;
        }
        let o = self.a.object_with(n);
        for (k, v) in pairs {
            o.define(self.a.mc, k, Property::data(*v));
        }
        if self.shapes.len() < SHAPES_CACHED
            && let Some(shape) = o.get().props().shape().filter(|s| s.len() == n)
        {
            self.shapes.push((pairs.iter().map(|(k, _)| String::from(k.as_ref())).collect(), shape));
        }
        o
    }

    fn array(&mut self) -> Result<Value<'scope>, Error> {
        self.a.check_stack()?;
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(self.a.array_from_slice(&[]).into());
        }
        let mut items = self.spare_items.pop().unwrap_or_default();
        items.clear();
        loop {
            items.push(self.value()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    let o = self.a.array_from_slice(&items);
                    items.clear();
                    self.spare_items.push(items);
                    return Ok(o.into());
                }
                _ => return Err(self.error("Expected ',' or ']' after array element")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, Error> {
        let mut unit = 0;
        for _ in 0..4 {
            let digit = self.peek().and_then(|b| char::from(b).to_digit(16)).ok_or_else(|| self.error("Bad Unicode escape"))?;
            self.pos += 1;
            unit = unit << 4 | u16::try_from(digit).unwrap_or(0);
        }
        Ok(unit)
    }

    /// A property name of the text, which is read as [`crate::JsStr::name`] gives it, so names in it are names already.
    fn string(&mut self) -> Result<Cow<'s, str>, Error> {
        let start = self.pos + 1;
        let text: &'s str = self.text;
        let end = start + unescaped_prefix(&text.as_bytes()[start..]);
        if text.as_bytes().get(end) == Some(&b'"') {
            self.pos = end + 1;
            return Ok(Cow::Borrowed(&text[start..end]));
        }
        self.pos = end;
        let mut out = String::from(&text[start..end]);
        self.escaped(&mut out)?;
        // an escaped half and one written out can make a pair
        Ok(Cow::Owned(HiddenSurrogates::reveal(&out).map_or(out, |units| HiddenSurrogates::hide(units.iter().copied()))))
    }

    /// Like `string`, but makes the JS string directly: escaped text is
    /// decoded into a reused buffer instead of a fresh `String`.
    fn string_value(&mut self) -> Result<Value<'scope>, Error> {
        let start = self.pos + 1;
        let text: &'s str = self.text;
        let end = start + unescaped_prefix(&text.as_bytes()[start..]);
        if text.as_bytes().get(end) == Some(&b'"') {
            self.pos = end + 1;
            return Ok(self.a.name_string(&text[start..end]).into());
        }
        self.pos = end;
        let mut out = core::mem::take(&mut self.scratch);
        out.clear();
        out.push_str(&text[start..end]);
        let v = self.escaped(&mut out).map(|()| self.a.name_string(&out).into());
        self.scratch = out;
        v
    }

    fn escaped(&mut self, out: &mut String) -> Result<(), Error> {
        let mut units: Vec<u16> = Vec::new();
        loop {
            let b = self.peek().ok_or_else(|| self.error("Unterminated string"))?;
            if b != b'\\' && !units.is_empty() {
                out.push_str(&HiddenSurrogates::hide(units.iter().copied()));
                units.clear();
            }
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(());
                }
                0..=0x1f => return Err(self.error("Bad control character in string literal")),
                b'\\' => {
                    self.pos += 1;
                    let e = self.peek().ok_or_else(|| self.unexpected())?;
                    self.pos += 1;
                    let simple = match e {
                        b'"' => Some('"'),
                        b'\\' => Some('\\'),
                        b'/' => Some('/'),
                        b'b' => Some('\u{8}'),
                        b'f' => Some('\u{c}'),
                        b'n' => Some('\n'),
                        b'r' => Some('\r'),
                        b't' => Some('\t'),
                        b'u' => None,
                        _ => {
                            self.pos -= 1;
                            return Err(self.error("Bad escaped character"));
                        }
                    };
                    match simple {
                        Some(ch) => {
                            if !units.is_empty() {
                                out.push_str(&HiddenSurrogates::hide(units.iter().copied()));
                                units.clear();
                            }
                            out.push(ch);
                        }
                        None => units.push(self.hex4()?),
                    }
                }
                _ => {
                    // The run ends at an ASCII special byte, so it ends on a char boundary.
                    let run = unescaped_prefix(&self.text.as_bytes()[self.pos..]);
                    out.push_str(&self.text[self.pos..self.pos + run]);
                    self.pos += run;
                }
            }
        }
    }

    fn number(&mut self) -> Result<Value<'scope>, Error> {
        let start = self.pos;
        let neg = self.peek() == Some(b'-');
        if neg {
            self.pos += 1;
        }
        let digits_at = self.pos;
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while let Some(b'0'..=b'9') = self.peek() {
                    self.pos += 1;
                }
            }
            _ => return Err(self.error("No number after minus sign")),
        }
        let digits_end = self.pos;
        if self.text.as_bytes()[digits_at] == b'0'
            && let Some(b'0'..=b'9') = self.peek()
        {
            return Err(self.error("Unexpected number"));
        }
        let mut plain = true;
        if self.peek() == Some(b'.') {
            plain = false;
            self.pos += 1;
            let frac = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == frac {
                return Err(self.error("Unterminated fractional number"));
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            plain = false;
            self.pos += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.pos += 1;
            }
            let exp = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == exp {
                return Err(self.error("Exponent part is missing a number"));
            }
        }
        if plain && digits_end - digits_at <= 15 {
            return Ok(int_f64(&self.text.as_bytes()[digits_at..digits_end], neg).into());
        }
        let x: f64 = self.text[start..self.pos].parse().map_err(|_| self.error("Unexpected number"))?;
        Ok(x.into())
    }
}

fn int_f64(digits: &[u8], neg: bool) -> f64 {
    let mut n = 0u64;
    for &d in digits {
        n = n * 10 + (u64::from(d) - u64::from(b'0'));
    }
    #[expect(clippy::cast_precision_loss, reason = "at most 15 digits, exact in f64")]
    let x = n as f64;
    if neg { -x } else { x }
}

impl<'scope> Scope<'scope, '_> {
    /// The value that JSON text stands for, as `JSON.parse` gives it, or the `SyntaxError` it throws. The text of a
    /// string is its [`crate::JsStr::name`].
    pub fn parse_json(&mut self, text: &str) -> Result<Value<'scope>, Error> {
        self.read_json(text).map_err(|error| match error {
            Error::Syntax(message) => self.throw(ErrorKind::Syntax, &message),
            error => error,
        })
    }

    /// Like `parse_json`, with `Error::Syntax` for text that is not JSON.
    pub fn read_json(&mut self, text: &str) -> Result<Value<'scope>, Error> {
        let mut p = Parser { a: self, text, pos: 0, shapes: Vec::with_capacity(SHAPES_CACHED), spare_pairs: Vec::new(), spare_items: Vec::new(), scratch: String::new() };
        let v = p.value()?;
        if p.pos == text.len() { Ok(v) } else { Err(p.placed("Unexpected non-whitespace character after JSON")) }
    }
}

#[cfg(test)]
mod tests {
    use super::{ESCAPE, unescaped_prefix};
    use alloc::vec;

    #[test]
    fn word_scan_matches_byte_scan_across_boundaries() {
        for len in [0, 1, 7, 8, 9, 15, 16, 17, 23, 24, 25, 64] {
            let mut bytes = vec![b'a'; len];
            assert_eq!(unescaped_prefix(&bytes), len);
            for at in 0..len {
                for byte in 0..=u8::MAX {
                    bytes[at] = byte;
                    let expected = if ESCAPE[usize::from(byte)] == 0 { len } else { at };
                    assert_eq!(unescaped_prefix(&bytes), expected);
                }
                bytes[at] = b'a';
            }
        }
    }
}
