use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use j8framework::ValueKind;

use j8framework::{Error, ErrorKind, HiddenSurrogates, JsObject, Key, ObjectData, ObjectKind, Property, PropertyKey, Scope, ShapeRef, Slot, SmallStr, Value};

use crate::{Args, Installer};

/// The property of an object of `JSON.rawJSON`
const RAW: &str = "rawJSON";

/// Output past this many bytes holds more than [`j8framework::MAX_STRING_LENGTH`] code units (a code unit takes at most three UTF-8 bytes), so
/// stringify stops there instead of building text it cannot return.
const OUT_MAX: usize = 3 * j8framework::MAX_STRING_LENGTH;

const MAX_GAP: usize = 10;

const SHAPES_CACHED: usize = 8;

const PAR_ARRAY: usize = 1 << 14;

const TOJSON_SHAPES: usize = 32;

const TOJSON_PROTOS: usize = 8;

const SHAPES_WRITTEN: usize = 32;

const RESERVE_MAX: usize = 1 << 20;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

const ESCAPE: [u8; 256] = {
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

/// The bytes an ASCII byte takes quoted: two for a short escape (`\n`), six for `\u00XX`.
const fn escaped_len(b: u8) -> usize {
    match b {
        b'"' | b'\\' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => 2,
        0..=0x1f => 6,
        _ => 1,
    }
}

/// The bytes `s` takes quoted, with its quotes.
fn quoted_len(s: &str) -> usize {
    s.bytes().fold(2, |n, b| n + if b.is_ascii() { escaped_len(b) } else { 1 })
}

/// As [`quoted_len`] for code units with lone surrogates, which are written as `\uXXXX`.
fn quoted_units_len(units: &[u16]) -> usize {
    char::decode_utf16(units.iter().copied()).fold(2, |n, c| {
        n + match c {
            Ok(c) => u8::try_from(c).ok().filter(u8::is_ascii).map_or_else(|| c.len_utf8(), escaped_len),
            Err(_) => 6,
        }
    })
}

/// Whether `s` quoted after `len` bytes of output keeps the output within [`OUT_MAX`]. No code unit takes more than six bytes quoted, so a string that fits on
/// that count is not measured: only one long enough to reach the limit is.
fn quote_fits(len: usize, s: &j8framework::JsStr<'_>) -> bool {
    let most = s.utf16_len().saturating_mul(6).saturating_add(2);
    len.saturating_add(most) <= OUT_MAX
        || len.saturating_add(match s.wide().filter(|_| s.lone_surrogates()) {
            Some(units) => quoted_units_len(units),
            None => quoted_len(s.as_str()),
        }) <= OUT_MAX
}

/// As [`quote_fits`] for the name of a property (no byte of it takes more than six quoted).
fn key_fits(len: usize, key: &str) -> bool {
    len.saturating_add(key.len().saturating_mul(6).saturating_add(2)) <= OUT_MAX
        || len.saturating_add(HiddenSurrogates::reveal(key).map_or_else(|| quoted_len(key), |units| quoted_units_len(&units))) <= OUT_MAX
}

/// The fewest code units and the most bytes JSON text for a primitive takes (None for any other value): a string's own units and six bytes for each, one
/// digit and 24 bytes for a number (`-1.2345678901234567e+308`), the literal for the rest.
fn plain_bounds(v: Value<'_>) -> Option<(usize, usize)> {
    Some(match v.kind() {
        ValueKind::Number(x) if x.is_finite() => (1, 24),
        ValueKind::String(s) => (s.utf16_len().saturating_add(2), s.utf16_len().saturating_mul(6).saturating_add(2)),
        ValueKind::Bool(false) => (5, 5),
        ValueKind::Bool(_) | ValueKind::Number(_) | ValueKind::Null | ValueKind::Undefined => (4, 4),
        _ => return None,
    })
}

#[inline]
fn has_zero_byte(word: u64) -> bool {
    word.wrapping_sub(0x0101_0101_0101_0101) & !word & 0x8080_8080_8080_8080 != 0
}

#[inline]
fn unescaped_prefix(bytes: &[u8]) -> usize {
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
    fn error(&self, what: &str) -> Error {
        let found = self.text[self.pos..].chars().next().map_or_else(|| String::from("end of JSON input"), |c| alloc::format!("token '{}'", HiddenSurrogates::shown(c.encode_utf8(&mut [0; 4]))));
        self.a.throw(ErrorKind::Syntax, &alloc::format!("Unexpected {found} in JSON at position {} ({what})", self.pos))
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
            _ => return Err(self.error("expected a value")),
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
                return Err(self.error("expected a property name"));
            }
            let k = self.string()?;
            self.skip_ws();
            self.expect(b':', "expected ':'")?;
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
                _ => return Err(self.error("expected ',' or '}'")),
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
                _ => return Err(self.error("expected ',' or ']'")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, Error> {
        let digits = self.text.get(self.pos..self.pos + 4).filter(|d| d.bytes().all(|c| c.is_ascii_hexdigit())).ok_or_else(|| self.error("bad \\u escape"))?;
        self.pos += 4;
        u16::from_str_radix(digits, 16).map_err(|_| self.error("bad \\u escape"))
    }

    /// A property name of the text, which is read as [`j8framework::JsStr::name`] gives it, so names in it are names already.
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
            let b = self.peek().ok_or_else(|| self.error("unterminated string"))?;
            if b != b'\\' && !units.is_empty() {
                out.push_str(&HiddenSurrogates::hide(units.iter().copied()));
                units.clear();
            }
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(());
                }
                0..=0x1f => return Err(self.error("bad control character in string")),
                b'\\' => {
                    self.pos += 1;
                    let e = self.peek().ok_or_else(|| self.error("unterminated string"))?;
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
                            return Err(self.error("bad escape"));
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
            _ => return Err(self.error("bad number")),
        }
        let digits_end = self.pos;
        let mut plain = true;
        if self.peek() == Some(b'.') {
            plain = false;
            self.pos += 1;
            let frac = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == frac {
                return Err(self.error("bad number"));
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
                return Err(self.error("bad number"));
            }
        }
        if plain && digits_end - digits_at <= 15 {
            return Ok(int_f64(&self.text.as_bytes()[digits_at..digits_end], neg).into());
        }
        let x: f64 = self.text[start..self.pos].parse().map_err(|_| self.error("bad number"))?;
        Ok(x.into())
    }
}

/// The enumerable properties of a shape, with their names as they are written.
struct CachedShape {
    ptr: usize,
    keys: Vec<CachedKey>,
    /// The quoted names of `keys`, one after another.
    quoted: String,
}

struct CachedKey {
    at: usize,
    name: SmallStr,
    /// Where its quoted name ends.
    end: usize,
}

/// Any of the page's functions can be collected in, which moves values. So what the writer goes on with is among the handles, from `first` on:
/// the replacer, the object that holds the value to write, and the objects and arrays around what is being written. The last one is the holder of
/// what is being written, and every use after a call reads it there again.
struct Writer<'scope> {
    gap: String,
    indent: String,
    allow: Option<Rc<[SmallStr]>>,
    replaces: bool,
    first: usize,
    clean_shapes: Vec<usize>,
    clean_protos: Vec<JsObject<'scope>>,
    cached_shapes: Vec<Rc<CachedShape>>,
    plain: Vec<Value<'scope>>,
}

impl<'scope> Writer<'scope> {
    fn quote_string(out: &mut String, s: &j8framework::JsStr<'_>) {
        match s.wide().filter(|_| s.lone_surrogates()) {
            Some(units) => quote_units(out, units),
            None => Self::quote(out, s.as_str()),
        }
    }

    fn quote_name(out: &mut String, name: &str) {
        match HiddenSurrogates::reveal(name) {
            Some(units) => quote_units(out, &units),
            None => Self::quote(out, name),
        }
    }

    fn quote(out: &mut String, s: &str) {
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            out.push_str("\"\"");
            return;
        }
        if bytes.len() == 1 && ESCAPE[usize::from(bytes[0])] == 0 {
            out.push('"');
            out.push(char::from(bytes[0]));
            out.push('"');
            return;
        }
        let n = bytes.len();
        let i = unescaped_prefix(bytes);
        if i == n {
            out.reserve(n + 2);
            out.push('"');
            out.push_str(s);
            out.push('"');
            return;
        }
        quote_from(out, s, i);
    }

    /// The enumerable own properties of what is written as an object, with where each is when it can be read from there.
    fn keys(a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<Vec<(SmallStr, Option<usize>)>, Error> {
        if !o.get().has_ordinary_properties() {
            let mut keys = Vec::new();
            for k in a.own_property_keys(o)? {
                if let PropertyKey::String(s) = k
                    && a.get_own_property(o, Key::Str(s.name()))?.is_some_and(|p| p.enumerable)
                {
                    keys.push((SmallStr::from(s.name()), None));
                }
            }
            return Ok(keys);
        }
        let props = o.get().props();
        let direct = !props.is_dict();
        Ok(props.listed().into_iter().filter(|&i| props.attrs(i).enumerable()).map(|i| (props.key(i), direct.then_some(i))).collect())
    }

    /// Forgets what was found out, which the page's code that ran since `before` can have changed.
    #[cold]
    fn user_code(&mut self, a: &Scope<'scope, '_>, before: u64) {
        self.clean_shapes.clear();
        self.clean_protos.clear();
        if a.mc.generation() != before {
            self.cached_shapes.clear();
        }
    }

    /// Calls a function of the page.
    fn call(&mut self, a: &mut Scope<'scope, '_>, f: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let before = a.mc.generation();
        let r = a.call_safe(f, this, args);
        self.user_code(a, before);
        r
    }

    /// The object or array whose properties are being written.
    fn holder(a: &Scope<'scope, '_>) -> JsObject<'scope> {
        a.handles.last().and_then(|v| v.as_object()).expect("what holds a value is among the handles")
    }

    fn owns_to_json(&mut self, o: JsObject<'scope>) -> bool {
        const KEY: &str = "toJSON";
        let props = o.get().props();
        if let Some(ptr) = props.shape_id() {
            if self.clean_shapes.contains(&ptr) {
                return false;
            }
            if props.position(KEY).is_some() {
                return true;
            }
            if self.clean_shapes.len() < TOJSON_SHAPES {
                self.clean_shapes.push(ptr);
            }
            return false;
        }
        props.position(KEY).is_some()
    }

    fn remember_proto(&mut self, o: JsObject<'scope>) {
        if self.clean_protos.len() < TOJSON_PROTOS && !self.clean_protos.iter().any(|&p| j8framework::ScopeLocal::ptr_eq(p, o)) {
            self.clean_protos.push(o);
        }
    }

    fn to_json_absent(&self, v: Value<'scope>) -> bool {
        let Some(o) = v.as_object() else {
            return !matches!(v.kind(), ValueKind::BigInt(_));
        };
        if !o.get().is_plain() {
            return false;
        }
        let props = o.get().props();
        let own_clean = match props.shape_id() {
            Some(ptr) => self.clean_shapes.contains(&ptr),
            None => !props.is_dict(),
        };
        if !own_clean {
            return false;
        }
        match o.get().proto() {
            Some(p) => self.clean_protos.iter().any(|&c| j8framework::ScopeLocal::ptr_eq(c, p)),
            None => true,
        }
    }

    /// Reads `toJSON` of `v`, which can be a getter or a trap.
    fn read_to_json(&mut self, a: &mut Scope<'scope, '_>, v: &mut Value<'scope>) -> Result<Value<'scope>, Error> {
        let before = a.mc.generation();
        let read = *v;
        let r = a.keeping(core::slice::from_mut(v), |a| a.get_named_safe(read, "toJSON"));
        self.user_code(a, before);
        r
    }

    /// The `toJSON` of `v`, which moves when looking for it runs the page's code.
    fn resolve_to_json(&mut self, a: &mut Scope<'scope, '_>, v: &mut Value<'scope>) -> Result<Value<'scope>, Error> {
        if self.to_json_absent(*v) {
            return Ok(Value::Undefined);
        }
        let Some(mut o) = v.as_object() else { return self.read_to_json(a, v) };
        let mut root = true;
        loop {
            if self.clean_protos.iter().any(|&p| j8framework::ScopeLocal::ptr_eq(p, o)) {
                return Ok(Value::Undefined);
            }
            if !o.get().is_plain() || self.owns_to_json(o) {
                return self.read_to_json(a, v);
            }
            let Some(p) = o.get().proto() else {
                if !root {
                    self.remember_proto(o);
                }
                return Ok(Value::Undefined);
            };
            if !root {
                self.remember_proto(o);
            }
            root = false;
            o = p;
        }
    }

    /// Writes the property `key` of the holder, false for one that is left out.
    fn property(&mut self, a: &mut Scope<'scope, '_>, key: &str, read: Option<Value<'scope>>, out: &mut String) -> Result<bool, Error> {
        let mut v = match read {
            Some(v) => v,
            None => {
                let before = a.mc.generation();
                let v = a.get_named_safe(Self::holder(a).into(), key)?;
                self.user_code(a, before);
                v
            }
        };
        if matches!(v.kind(), ValueKind::Object(_) | ValueKind::BigInt(_)) {
            let to_json = self.resolve_to_json(a, &mut v)?;
            if a.is_callable(to_json) {
                let k = a.name_string(key);
                v = self.call(a, to_json, v, &[k.into()])?;
            }
        }
        if self.replaces {
            let k = a.name_string(key);
            v = self.call(a, a.handles[self.first], Self::holder(a).into(), &[k.into(), v])?;
        }
        self.write_value(a, v, out)
    }

    fn write_value(&mut self, a: &mut Scope<'scope, '_>, v: Value<'scope>, out: &mut String) -> Result<bool, Error> {
        a.check_stop()?;
        let v = if v.as_object().is_some() && v.unwrapped().as_object().is_none() { self.unwrapped_safe(a, v)? } else { v };
        match v.kind() {
            ValueKind::Null => out.push_str("null"),
            ValueKind::Number(x) if !x.is_finite() => out.push_str("null"),
            ValueKind::Bool(true) => out.push_str("true"),
            ValueKind::Bool(false) => out.push_str("false"),
            ValueKind::String(s) => Self::write_string(a, out, j8framework::ScopeLocal::get(s))?,
            ValueKind::Number(x) => push_number(out, x),
            ValueKind::BigInt(_) => return Err(a.throw(ErrorKind::Type, "Do not know how to serialize a BigInt")),
            ValueKind::Object(o) if matches!(o.borrow().kind, ObjectKind::RawJson) => match a.get_named(v, RAW)?.as_string() {
                Some(raw) if out.len().saturating_add(raw.as_str().len()) <= OUT_MAX => out.push_str(raw.as_str()),
                _ => return Err(a.string_too_long()),
            },
            ValueKind::Object(o) if !o.is_callable() => {
                a.check_stack()?;
                // Circles are rare: comparing with all of them has no branch in the loop
                let bits = v.bits();
                if a.handles[self.first + 2..].iter().fold(false, |found, around| found | (around.bits() == bits)) {
                    return Err(a.throw(ErrorKind::Type, "Converting circular structure to JSON"));
                }
                let array = a.is_array(v)?;
                a.handles.push(v);
                if array {
                    self.array(a, out)?;
                } else {
                    self.object(a, out)?;
                }
                a.handles.pop();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// [`Self::unwrapped`] for a caller that has everything it goes on with among the handles.
    #[inline(never)]
    fn unwrapped_safe(&mut self, a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        let before = a.mc.generation();
        let r = match v.unwrapped().kind() {
            ValueKind::String(_) => a.to_string_safe(v)?.into(),
            ValueKind::Number(_) => a.to_number_safe(v)?.into(),
            _ => return Self::unwrapped(a, v),
        };
        self.user_code(a, before);
        Ok(r)
    }

    /// What an object made of a primitive stands for; anything else itself.
    #[inline]
    fn unwrapped(a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        if v.as_object().is_none() {
            return Ok(v);
        }
        let inner = v.unwrapped();
        if inner.as_object().is_some() { Ok(v) } else { Self::unwrap(a, v, inner) }
    }

    #[inline(never)]
    fn unwrap(a: &mut Scope<'scope, '_>, v: Value<'scope>, inner: Value<'scope>) -> Result<Value<'scope>, Error> {
        Ok(match inner.kind() {
            ValueKind::String(_) => a.to_string(v)?.into(),
            ValueKind::Number(_) => a.to_number(v)?.into(),
            ValueKind::Bool(_) | ValueKind::BigInt(_) => inner,
            _ => v,
        })
    }

    /// The length of what is written as an array.
    fn array_len(a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<u32, Error> {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a length is an integer from 0")]
        let n = a.length_of_array_like(o.into())? as u64;
        u32::try_from(n).map_err(|_| a.string_too_long())
    }

    /// Quote a string value, refusing it before writing when it would take the output past [`OUT_MAX`]. Strings are what makes the output long fast (an
    /// escaped one is up to six times longer); the final string is checked exactly anyway. Kept out of [`Writer::write_value`], whose frame every level of
    /// nesting takes.
    #[inline(never)]
    fn write_string(a: &Scope<'_, '_>, out: &mut String, s: &j8framework::JsStr<'_>) -> Result<(), Error> {
        if !quote_fits(out.len(), s) {
            return Err(a.string_too_long());
        }
        Self::quote_string(out, s);
        Ok(())
    }

    fn newline(&self, out: &mut String) {
        if !self.gap.is_empty() {
            out.push('\n');
            out.push_str(&self.indent);
        }
    }

    fn reserve_rest(out: &mut String, each: usize, rest: usize) {
        if rest == 0 || each == 0 {
            return;
        }
        let step = each.saturating_add(each / 8).saturating_add(1);
        out.reserve(step.saturating_mul(rest).min(RESERVE_MAX));
    }

    fn one(&mut self, a: &mut Scope<'scope, '_>, key: &str, read: Option<Value<'scope>>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let mark = out.len();
        if !*first {
            out.push(',');
        }
        self.newline(out);
        if !key_fits(out.len(), key) {
            return Err(a.string_too_long());
        }
        Self::quote_name(out, key);
        out.push(':');
        if !self.gap.is_empty() {
            out.push(' ');
        }
        if self.property(a, key, read, out)? {
            *first = false;
        } else {
            out.truncate(mark);
        }
        Ok(())
    }

    fn object_allow(&mut self, a: &mut Scope<'scope, '_>, allow: &[SmallStr], out: &mut String, first: &mut bool) -> Result<(), Error> {
        allow.iter().try_for_each(|k| self.one(a, k, None, out, first))
    }

    fn object_keys(&mut self, a: &mut Scope<'scope, '_>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let o = Self::holder(a);
        let before = a.mc.generation();
        let shape = o.get().props().shape_id();
        for (k, at) in Self::keys(a, o)? {
            // A collection moves the object and its shape: from then on the properties are looked up
            let at = at.filter(|_| shape.is_some() && a.mc.generation() == before);
            let read = at.filter(|_| o.get().props().shape_id() == shape).and_then(|i| o.get().props().read_data(i));
            self.one(a, &k, read, out, first)?;
        }
        Ok(())
    }

    fn object_cached(&mut self, a: &mut Scope<'scope, '_>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let o = Self::holder(a);
        let ptr = o.get().props().shape_id().expect("shaped object");
        if let Some(c) = self.cached_shapes.iter().find(|c| c.ptr == ptr) {
            return self.write_cached(a, &Rc::clone(c), out, first);
        }
        if self.cached_shapes.len() >= SHAPES_WRITTEN || o.get().props().may_have_indices() {
            return self.object_keys(a, out, first);
        }
        let shape = o.get().props().shape().expect("shape pointer is live");
        let (mut keys, mut quoted) = (Vec::with_capacity(shape.len()), String::new());
        for at in (0..shape.len()).filter(|&at| shape.attrs(at).enumerable()) {
            let name = shape.key(at);
            if !key_fits(quoted.len(), name) {
                return Err(a.string_too_long());
            }
            Self::quote_name(&mut quoted, name);
            keys.push(CachedKey { at, name: SmallStr::from(name), end: quoted.len() });
        }
        let cached = Rc::new(CachedShape { ptr, keys, quoted });
        self.cached_shapes.push(Rc::clone(&cached));
        self.write_cached(a, &cached, out, first)
    }

    fn write_cached(&mut self, a: &mut Scope<'scope, '_>, cached: &CachedShape, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let before = a.mc.generation();
        let o = Self::holder(a);
        let mut start = 0;
        for k in &cached.keys {
            let quoted = &cached.quoted[start..k.end];
            start = k.end;
            if out.len().saturating_add(quoted.len()) > OUT_MAX {
                return Err(a.string_too_long());
            }
            let mark = out.len();
            if !*first {
                out.push(',');
            }
            self.newline(out);
            out.push_str(quoted);
            out.push(':');
            if !self.gap.is_empty() {
                out.push(' ');
            }
            // As in `object_keys`
            let read = if a.mc.generation() == before && o.get().props().shape_id() == Some(cached.ptr) { o.get().props().read_data(k.at) } else { None };
            let wrote = match read {
                Some(v) if !self.replaces && self.to_json_absent(v) => self.write_value(a, v, out)?,
                _ => self.property(a, &k.name, read, out)?,
            };
            if wrote {
                *first = false;
            } else {
                out.truncate(mark);
            }
        }
        Ok(())
    }

    /// Writes the last of the handles as an object.
    fn object(&mut self, a: &mut Scope<'scope, '_>, out: &mut String) -> Result<(), Error> {
        let outer = if self.gap.is_empty() { String::new() } else { self.indent.clone() };
        if !self.gap.is_empty() {
            self.indent.push_str(&self.gap);
        }
        out.push('{');
        let mut first = true;
        let o = Self::holder(a);
        if let Some(allow) = self.allow.clone() {
            self.object_allow(a, &allow, out, &mut first)?;
        } else if !self.replaces && o.get().has_ordinary_properties() && !o.get().props().is_dict() && o.get().props().shape_id().is_some() {
            self.object_cached(a, out, &mut first)?;
        } else {
            self.object_keys(a, out, &mut first)?;
        }
        if !self.gap.is_empty() {
            self.indent = outer;
        }
        if !first {
            self.newline(out);
        }
        out.push('}');
        Ok(())
    }

    fn dense_len(o: JsObject<'scope>) -> Option<u32> {
        if !o.is_array() {
            return None;
        }
        let len = o.array_length()?;
        (len as usize == o.elements().len()).then_some(len)
    }

    fn element_at(o: JsObject<'scope>, i: u32, len: u32) -> Option<Value<'scope>> {
        let n = o.elements().len();
        if o.array_length() != Some(len) || len as usize != n || i as usize >= n {
            return None;
        }
        o.elements().get(i as usize)
    }

    /// Writes a dense array of primitives (false for any other array). Text that cannot be a string is refused before it is written: one pass counts the
    /// fewest code units and the most bytes the elements take, and only output whose most may pass [`OUT_MAX`] is checked element by element.
    fn plain_array(&mut self, a: &Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String) -> Result<bool, Error> {
        if self.replaces || !self.gap.is_empty() || !o.is_array() {
            return Ok(false);
        }
        let Some(len) = Self::dense_len(o) else {
            return Ok(false);
        };
        let n = len as usize;
        if n == 0 {
            out.push_str("[]");
            return Ok(true);
        }
        if o.elements().get(0).and_then(plain_bounds).is_none() {
            return Ok(false);
        }
        let mut items = core::mem::take(&mut self.plain);
        o.elements().extend_into(&mut items);
        let written = Self::plain_items(a, &items, out);
        items.clear();
        self.plain = items;
        written
    }

    /// [`Writer::plain_array`] for the elements, copied once into the writer's reused buffer.
    fn plain_items(a: &Scope<'scope, '_>, items: &[Value<'scope>], out: &mut String) -> Result<bool, Error> {
        let n = items.len();
        let (mut least, mut most) = (n + 1, n + 1);
        for &v in items {
            let Some((l, m)) = plain_bounds(v) else {
                return Ok(false);
            };
            least = least.saturating_add(l);
            most = most.saturating_add(m);
        }
        if least > j8framework::MAX_STRING_LENGTH {
            return Err(a.string_too_long());
        }
        let fits = out.len().saturating_add(most) <= OUT_MAX;
        if fits && n >= PAR_ARRAY {
            Self::parallel_plain(a, items, out);
            return Ok(true);
        }
        out.push('[');
        for (i, &v) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            if !fits && !Self::plain_fits(out.len(), v) {
                return Err(a.string_too_long());
            }
            Self::push_plain(out, v);
        }
        out.push(']');
        Ok(true)
    }

    /// Whether a primitive written after `len` bytes of output keeps it within [`OUT_MAX`].
    fn plain_fits(len: usize, v: Value<'_>) -> bool {
        match v.kind() {
            ValueKind::String(s) => quote_fits(len, j8framework::ScopeLocal::get(s)),
            _ => len.saturating_add(24) <= OUT_MAX,
        }
    }

    /// Writes a long dense array of primitives in chunks on the pool's threads. Only for elements whose most bytes fit [`OUT_MAX`]: no chunk then builds
    /// more than its share of that.
    fn parallel_plain(a: &Scope<'scope, '_>, items: &[Value<'scope>], out: &mut String) {
        #[derive(Clone, Copy)]
        enum Part<'s> {
            Number(f64),
            Text(&'s str),
            Units(&'s [u16]),
            Raw(&'static str),
        }
        let parts: Vec<Part<'_>> = items
            .iter()
            .map(|v| match v.kind() {
                ValueKind::Number(x) if x.is_finite() => Part::Number(x),
                ValueKind::String(s) => match j8framework::ScopeLocal::get(s) {
                    s if s.lone_surrogates() => Part::Units(s.wide().unwrap_or_default()),
                    s => Part::Text(s.as_str()),
                },
                ValueKind::Bool(true) => Part::Raw("true"),
                ValueKind::Bool(false) => Part::Raw("false"),
                _ => Part::Raw("null"),
            })
            .collect();
        let pieces = a.par().chunks(&parts, &|chunk: &[Part<'_>]| {
            let mut s = String::new();
            for (i, p) in chunk.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                match *p {
                    Part::Number(x) => push_number(&mut s, x),
                    Part::Text(t) => Writer::quote(&mut s, t),
                    Part::Units(u) => quote_units(&mut s, u),
                    Part::Raw(r) => s.push_str(r),
                }
            }
            s
        });
        let bytes = pieces.iter().map(String::len).sum::<usize>() + pieces.len() + 1;
        out.reserve(bytes);
        out.push('[');
        for (i, p) in pieces.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(p);
        }
        out.push(']');
    }

    /// Writes the last of the handles as an array.
    fn array(&mut self, a: &mut Scope<'scope, '_>, out: &mut String) -> Result<(), Error> {
        let o = Self::holder(a);
        if self.plain_array(a, o, out)? {
            return Ok(());
        }
        let outer = if self.gap.is_empty() { String::new() } else { self.indent.clone() };
        if !self.gap.is_empty() {
            self.indent.push_str(&self.gap);
        }
        let dense = Self::dense_len(o);
        let len = if let Some(n) = dense { n } else { Self::array_len(a, o)? };
        out.push('[');
        let generation = a.mc.generation();
        for i in 0..len {
            let before = out.len();
            if i > 0 {
                out.push(',');
            }
            self.newline(out);
            let mut buf = [0u8; 10];
            let key = fmt_index(i, &mut buf);
            let read = dense.and_then(|n| Self::element_at(if a.mc.generation() == generation { o } else { Self::holder(a) }, i, n));
            if !self.property(a, key, read, out)? {
                out.push_str("null");
            }
            if out.len() > OUT_MAX {
                return Err(a.string_too_long());
            }
            if i == 0 && len > 1 {
                Self::reserve_rest(out, out.len().saturating_sub(before), (len - 1) as usize);
            }
        }
        if !self.gap.is_empty() {
            self.indent = outer;
        }
        if len > 0 {
            self.newline(out);
        }
        out.push(']');
        Ok(())
    }
}

/// Where the values of a parsed text are in it: what a reviver gets as `context.source`.
enum Node {
    Primitive(core::ops::Range<usize>),
    /// The place of the array or object among those of the text, and its children
    Array(usize, Vec<Node>),
    Object(usize, BTreeMap<String, Node>),
}

/// Reads the text once more, along with the value it gave
struct Parsed<'s, 'scope> {
    text: &'s str,
    pos: usize,
    objects: Vec<Value<'scope>>,
}

impl<'scope> Parsed<'_, 'scope> {
    fn byte(&self) -> u8 {
        self.text.as_bytes().get(self.pos).copied().unwrap_or_default()
    }

    fn skip(&mut self, of: impl Fn(u8) -> bool) {
        while self.pos < self.text.len() && of(self.byte()) {
            self.pos += 1;
        }
    }

    fn skip_ws(&mut self) {
        self.skip(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
    }

    fn string(&mut self) {
        self.pos += 1;
        while self.pos < self.text.len() && self.byte() != b'"' {
            self.pos += if self.byte() == b'\\' { 2 } else { 1 };
        }
        self.pos += 1;
    }

    /// `value` is None for one that a later property of the same name took the place of
    fn node(&mut self, a: &mut Scope<'scope, '_>, value: Option<Value<'scope>>) -> Result<Node, Error> {
        a.check_stack()?;
        self.skip_ws();
        let start = self.pos;
        let close = match self.byte() {
            b'{' => b'}',
            b'[' => b']',
            b'"' => {
                self.string();
                return Ok(Node::Primitive(start..self.pos));
            }
            _ => {
                self.skip(|b| !matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'));
                return Ok(Node::Primitive(start..self.pos));
            }
        };
        let place = self.objects.len();
        self.objects.push(value.unwrap_or_default());
        let own = value.and_then(Value::as_object);
        let (mut items, mut properties) = (Vec::new(), BTreeMap::new());
        self.pos += 1;
        loop {
            self.skip_ws();
            match self.byte() {
                b if b == close => break,
                b',' => self.pos += 1,
                _ if close == b']' => {
                    let item = own.and_then(|o| o.elements().get(items.len()));
                    items.push(self.node(a, item)?);
                }
                _ => {
                    let from = self.pos;
                    self.string();
                    let name = Json::parse_text(a, &self.text[from..self.pos])?;
                    let name = a.to_string(name)?;
                    self.skip_ws();
                    self.pos += 1;
                    let property = own.map(|o| a.get_named(o.into(), name.name())).transpose()?;
                    let node = self.node(a, property)?;
                    properties.insert(name.name().into(), node);
                }
            }
        }
        self.pos += 1;
        Ok(if close == b']' { Node::Array(place, items) } else { Node::Object(place, properties) })
    }
}

struct Json;

impl Json {
    fn parse<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let text = a.to_string(args.at(0))?;
        a.work(text.len() / 4)?;
        let v = Self::parse_text(a, text.name())?;
        let reviver = args.at(1);
        if !a.is_callable(reviver) {
            return Ok(v);
        }
        let text = String::from(text.name());
        let mut parsed = Parsed { text: &text, pos: 0, objects: Vec::new() };
        let node = parsed.node(a, Some(v))?;
        let objects = a.array(parsed.objects);
        let root = a.object();
        root.set(a.mc, "", v);
        let key = a.string("");
        Self::revive(a, [root.into(), key.into(), reviver, objects.into()], &text, Some(&node))
    }

    fn parse_text<'scope>(a: &mut Scope<'scope, '_>, text: &str) -> Result<Value<'scope>, Error> {
        let mut p = Parser { a, text, pos: 0, shapes: Vec::with_capacity(SHAPES_CACHED), spare_pairs: Vec::new(), spare_items: Vec::new(), scratch: String::new() };
        let v = p.value()?;
        if p.pos == text.len() { Ok(v) } else { Err(p.error("unexpected trailing input")) }
    }

    /// `JSON.rawJSON`: a frozen object that `stringify` writes as the text it was made of, which is the JSON of a primitive.
    fn raw_json<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let text = a.to_string(args.at(0))?;
        let name = text.name();
        let edge = |b: Option<&u8>| b.is_none_or(|b| matches!(b, b'\t' | b'\n' | b'\r' | b' '));
        if edge(name.as_bytes().first()) || edge(name.as_bytes().last()) || matches!(name.as_bytes().first(), Some(b'{' | b'[')) {
            return Err(a.throw(ErrorKind::Syntax, "Invalid value for JSON.rawJSON"));
        }
        Self::parse_text(a, name)?;
        let o = ObjectData { kind: ObjectKind::RawJson, ..ObjectData::default() }.alloc(a.mc);
        o.define(a.mc, RAW, Property::data(text.into()));
        a.set_integrity_level(o, j8framework::Integrity::Frozen)?;
        Ok(o.into())
    }

    fn is_raw_json<'scope>(_: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(args.at(0).as_object().is_some_and(|o| matches!(o.borrow().kind, ObjectKind::RawJson)).into())
    }

    /// Whether `v` is still what the text gave at `node`.
    fn unchanged<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>, text: &str, node: &Node, objects: Value<'scope>) -> Result<bool, Error> {
        Ok(match node {
            Node::Primitive(_) if v.as_object().is_some() => false,
            Node::Primitive(at) => Self::parse_text(a, &text[at.clone()])?.same_value(v),
            #[expect(clippy::cast_precision_loss, reason = "a text has fewer objects than 2^53")]
            Node::Array(place, _) | Node::Object(place, _) => a.get_index(objects, *place as f64)?.same_value(v),
        })
    }

    /// `given` is the holder, the key, the reviver and the arrays and objects of the text. Nothing the caller had is used once this returned: the reviver can
    /// be collected in, which moves values.
    fn revive<'scope>(a: &mut Scope<'scope, '_>, given: [Value<'scope>; 4], text: &str, node: Option<&Node>) -> Result<Value<'scope>, Error> {
        a.check_stack()?;
        let [holder, key, reviver, objects] = given;
        let name = a.to_string(key)?;
        let v = a.get_named(holder, name.name())?;
        let node = match node {
            Some(node) if Self::unchanged(a, v, text, node, objects)? => Some(node),
            _ => None,
        };
        let mut held = [holder, key, reviver, objects, v];
        if let Some(o) = v.as_object() {
            let keys = if a.is_array(v)? { None } else { Some(Writer::keys(a, o)?) };
            let n = match &keys {
                Some(keys) => u32::try_from(keys.len()).map_err(|_| a.string_too_long())?,
                None => Writer::array_len(a, o)?,
            };
            for i in 0..n {
                a.check_stop()?;
                let mut digits = [0; 10];
                let (name, k) = match &keys {
                    Some(keys) => (&*keys[i as usize].0, a.name_string(&keys[i as usize].0)),
                    None => {
                        let name = fmt_index(i, &mut digits);
                        (name, a.string(name))
                    }
                };
                let child = match node {
                    Some(Node::Array(_, items)) => items.get(i as usize),
                    Some(Node::Object(_, properties)) => properties.get(name),
                    _ => None,
                };
                let given = [held[4], k.into(), held[2], held[3]];
                let nv = a.keeping(&mut held, |a| Self::revive(a, given, text, child))?;
                let o = held[4].as_object().expect("a held object");
                if nv == Value::Undefined {
                    a.delete(o.into(), name)?;
                } else {
                    a.create_data_property(o, j8framework::Key::Str(name), nv)?;
                }
            }
        }
        let [holder, key, reviver, _, v] = held;
        let context = a.object();
        if let Some(Node::Primitive(at)) = node {
            let source = a.name_string(&text[at.clone()]);
            context.set(a.mc, "source", source.into());
        }
        a.call_safe(reviver, holder, &[key, v, context.into()])
    }

    fn stringify<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let (replacer, allow) = match args.at(1).kind() {
            f if a.is_callable(Value::from(f)) => (Some(Value::from(f)), None),
            ValueKind::Object(o) if a.is_array(o.into())? => {
                let mut keys: Vec<SmallStr> = Vec::new();
                for i in 0..Writer::array_len(a, o)? {
                    a.check_stop()?;
                    let item = a.get_named(o.into(), fmt_index(i, &mut [0; 10]))?;
                    let k = match item.unwrapped().kind() {
                        ValueKind::String(_) | ValueKind::Number(_) => Some(a.to_string(item)?),
                        _ => None,
                    };
                    if let Some(k) = k.map(|k| SmallStr::from(k.name()))
                        && !keys.contains(&k)
                    {
                        keys.push(k);
                    }
                }
                (None, Some(keys.into()))
            }
            _ => (None, None),
        };
        let gap = match Writer::unwrapped(a, args.at(2))?.kind() {
            ValueKind::Number(n) => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [0, MAX_GAP]")]
                let n = libm::trunc(n.clamp(0.0, 10.0)) as usize;
                " ".repeat(n.min(MAX_GAP))
            }
            ValueKind::String(s) => s.chars().take(MAX_GAP).collect(),
            _ => String::new(),
        };
        let mut w = Writer {
            gap,
            indent: String::new(),
            allow,
            replaces: replacer.is_some(),
            first: a.handles.len(),
            clean_shapes: Vec::new(),
            clean_protos: Vec::new(),
            cached_shapes: Vec::new(),
            plain: Vec::new(),
        };
        let wrapper = ObjectData { proto: Some(a.context.object_proto), ..ObjectData::default() }.alloc(a.mc);
        wrapper.set(a.mc, "", args.at(0));
        a.handles.extend([replacer.unwrap_or_default(), wrapper.into()]);
        let mut out = String::new();
        let written = w.property(a, "", None, &mut out);
        a.handles.truncate(w.first);
        if written? { Ok(a.try_string(&out)?.into()) } else { Ok(Value::Undefined) }
    }
}

impl Installer<'_, '_> {
    pub(crate) fn json(&mut self) {
        let j = self.plain();
        self.method(j, "parse", Json::parse, 2);
        self.method(j, "rawJSON", Json::raw_json, 1);
        self.method(j, "isRawJSON", Json::is_raw_json, 1);
        self.method(j, "stringify", Json::stringify, 3);
        self.set(self.context.global, "JSON", j.into());
    }
}

impl Writer<'_> {
    fn push_plain(out: &mut String, v: Value<'_>) {
        match v.kind() {
            ValueKind::Number(x) if x.is_finite() => push_number(out, x),
            ValueKind::String(s) => Self::quote_string(out, j8framework::ScopeLocal::get(s)),
            ValueKind::Bool(true) => out.push_str("true"),
            ValueKind::Bool(false) => out.push_str("false"),
            _ => out.push_str("null"),
        }
    }
}

#[inline]
fn push_number(out: &mut String, x: f64) {
    #[expect(clippy::cast_possible_truncation, reason = "the comparison below confirms it is a safe integer")]
    let i = x as i64;
    #[expect(clippy::cast_precision_loss, reason = "exact within the safe integer range")]
    if x.abs() <= MAX_SAFE_INTEGER && i as f64 == x {
        push_int(out, i);
        return;
    }
    let mut buf = ryu_js::Buffer::new();
    out.push_str(buf.format(x));
}

fn push_int(out: &mut String, i: i64) {
    let mut buf = [0u8; 20];
    let mut at = buf.len();
    let mut n = i.unsigned_abs();
    loop {
        at -= 1;
        let digit = (n % 10) as u8;
        buf[at] = b'0' + digit;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if i < 0 {
        at -= 1;
        buf[at] = b'-';
    }
    out.push_str(core::str::from_utf8(&buf[at..]).expect("digits are ascii"));
}

fn fmt_index(i: u32, buf: &mut [u8; 10]) -> &str {
    let mut n = i;
    let mut at = buf.len();
    loop {
        at -= 1;
        let digit = (n % 10) as u8;
        buf[at] = b'0' + digit;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    core::str::from_utf8(&buf[at..]).expect("digits are ascii")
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

fn quote_from(out: &mut String, s: &str, mut i: usize) {
    let bytes = s.as_bytes();
    out.reserve(s.len().saturating_mul(2).saturating_add(2));
    out.push('"');
    let mut from = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if ESCAPE[usize::from(b)] == 0 {
            i += 1;
            continue;
        }
        out.push_str(&s[from..i]);
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            _ => push_u00(out, b),
        }
        i += 1;
        from = i;
    }
    out.push_str(&s[from..]);
    out.push('"');
}

fn quote_units(out: &mut String, units: &[u16]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('"');
    for c in char::decode_utf16(units.iter().copied()) {
        match c {
            Ok('"') => out.push_str("\\\""),
            Ok('\\') => out.push_str("\\\\"),
            Ok('\u{8}') => out.push_str("\\b"),
            Ok('\u{c}') => out.push_str("\\f"),
            Ok('\n') => out.push_str("\\n"),
            Ok('\r') => out.push_str("\\r"),
            Ok('\t') => out.push_str("\\t"),
            Ok(c) if u32::from(c) < 0x20 => push_u00(out, u8::try_from(c).unwrap_or_default()),
            Ok(c) => out.push(c),
            Err(e) => {
                let u = e.unpaired_surrogate();
                out.push_str("\\u");
                for shift in [12, 8, 4, 0] {
                    out.push(char::from(HEX[usize::from(u >> shift & 0xf)]));
                }
            }
        }
    }
    out.push('"');
}

fn push_u00(out: &mut String, b: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push_str("\\u00");
    out.push(char::from(HEX[usize::from(b >> 4)]));
    out.push(char::from(HEX[usize::from(b & 0x0f)]));
}

#[cfg(test)]
mod tests {
    use super::{ESCAPE, unescaped_prefix};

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
