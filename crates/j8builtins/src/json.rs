use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use j8framework::ValueKind;
use j8framework::json::{ESCAPE, unescaped_prefix};

use j8framework::{Error, ErrorKind, HiddenSurrogates, JsObject, JsString, Key, ObjectData, ObjectKind, Property, PropertyKey, Scope, ShapeRef, SmallStr, Value};

use crate::{Args, Installer};

/// The property of an object of `JSON.rawJSON`
const RAW: &str = "rawJSON";

const MAX_GAP: usize = 10;

const PAR_ARRAY: usize = 1 << 14;

const TOJSON_SHAPES: usize = 32;

const TOJSON_PROTOS: usize = 8;

const SHAPES_WRITTEN: usize = 32;

const RESERVE_MAX: usize = 1 << 20;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

struct CachedShape<'scope> {
    ptr: usize,
    shape: ShapeRef<'scope>,
    base: usize,
    n: usize,
}

struct Writer<'scope> {
    gap: String,
    indent: String,
    allow: Option<Vec<JsString<'scope>>>,
    replacer: Option<Value<'scope>>,
    stack: j8framework::Visiting<'scope>,
    clean_shapes: Vec<usize>,
    clean_protos: Vec<JsObject<'scope>>,
    quoted: String,
    cached_shapes: Vec<CachedShape<'scope>>,
    cached_at: Vec<usize>,
    cached_len: Vec<usize>,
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

    #[cold]
    fn user_code(&mut self) {
        self.clean_shapes.clear();
        self.clean_protos.clear();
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

    fn resolve_to_json(&mut self, a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        const KEY: &str = "toJSON";
        if self.to_json_absent(v) {
            return Ok(Value::Undefined);
        }
        let Some(mut o) = v.as_object() else {
            self.user_code();
            return a.get_named(v, KEY);
        };
        let mut root = true;
        loop {
            if self.clean_protos.iter().any(|&p| j8framework::ScopeLocal::ptr_eq(p, o)) {
                return Ok(Value::Undefined);
            }
            if !o.get().is_plain() || self.owns_to_json(o) {
                self.user_code();
                return a.get_named(v, KEY);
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

    fn property(&mut self, a: &mut Scope<'scope, '_>, holder: Value<'scope>, key: &str, read: Option<Value<'scope>>, out: &mut String) -> Result<bool, Error> {
        let mut v = match read {
            Some(v) => v,
            None => {
                let v = a.get_named(holder, key)?;
                self.user_code();
                v
            }
        };
        if matches!(v.kind(), ValueKind::Object(_) | ValueKind::BigInt(_)) {
            let to_json = self.resolve_to_json(a, v)?;
            if a.is_callable(to_json) {
                let k = a.name_string(key);
                v = a.call(to_json, v, &[k.into()])?;
                self.user_code();
            }
        }
        if let Some(r) = self.replacer {
            let k = a.name_string(key);
            v = a.call(r, holder, &[k.into(), v])?;
            self.user_code();
        }
        self.write_value(a, v, out)
    }

    fn write_value(&mut self, a: &mut Scope<'scope, '_>, v: Value<'scope>, out: &mut String) -> Result<bool, Error> {
        match Self::unwrapped(a, v)?.kind() {
            ValueKind::Null => out.push_str("null"),
            ValueKind::Number(x) if !x.is_finite() => out.push_str("null"),
            ValueKind::Bool(true) => out.push_str("true"),
            ValueKind::Bool(false) => out.push_str("false"),
            ValueKind::String(s) => Self::quote_string(out, j8framework::ScopeLocal::get(s)),
            ValueKind::Number(x) => push_number(out, x),
            ValueKind::BigInt(_) => return Err(a.throw(ErrorKind::Type, "Do not know how to serialize a BigInt")),
            ValueKind::Object(o) if matches!(o.borrow().kind, ObjectKind::RawJson) => {
                if let Some(raw) = a.get_named(v, RAW)?.as_string() {
                    out.push_str(raw.as_str());
                }
            }
            ValueKind::Object(o) if !o.is_callable() => {
                a.check_stack()?;
                if !self.stack.enter(o) {
                    return Err(a.throw(ErrorKind::Type, "Converting circular structure to JSON"));
                }
                if a.is_array(o.into())? {
                    self.array(a, o, out)?;
                } else {
                    self.object(a, o, out)?;
                }
                self.stack.leave();
            }
            _ => return Ok(false),
        }
        Ok(true)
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
        u32::try_from(n).map_err(|_| a.throw(ErrorKind::Range, "Invalid string length"))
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

    fn one(&mut self, a: &mut Scope<'scope, '_>, holder: Value<'scope>, key: &str, read: Option<Value<'scope>>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let mark = out.len();
        if !*first {
            out.push(',');
        }
        self.newline(out);
        Self::quote_name(out, key);
        out.push(':');
        if !self.gap.is_empty() {
            out.push(' ');
        }
        if self.property(a, holder, key, read, out)? {
            *first = false;
        } else {
            out.truncate(mark);
        }
        a.fits(out.len() / 3)
    }

    fn object_allow(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let keys = self.allow.clone().unwrap_or_default();
        for k in keys {
            let text = j8framework::SmallStr::from(k.name());
            self.one(a, o.into(), &text, None, out, first)?;
        }
        Ok(())
    }

    fn object_keys(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let keys = Self::keys(a, o)?;
        let shape = o.get().props().shape_id();
        for (k, at) in keys {
            let read = at.filter(|_| shape.is_some() && o.get().props().shape_id() == shape).and_then(|i| o.get().props().read_data(i));
            self.one(a, o.into(), &k, read, out, first)?;
        }
        Ok(())
    }

    fn object_cached(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let ptr = o.get().props().shape_id().expect("shaped object");
        if let Some(hit) = self.cached_shapes.iter().position(|c| c.ptr == ptr) {
            return self.write_cached(a, o, hit, out, first);
        }
        if self.cached_shapes.len() >= SHAPES_WRITTEN || o.get().props().may_have_indices() {
            return self.object_keys(a, o, out, first);
        }
        let shape = o.get().props().shape().expect("shape pointer is live");
        let n = shape.len();
        let base = self.cached_at.len();
        for i in 0..n {
            if !shape.attrs(i).enumerable() {
                self.cached_at.push(usize::MAX);
                self.cached_len.push(0);
                continue;
            }
            let start = self.quoted.len();
            Self::quote_name(&mut self.quoted, shape.key(i));
            self.cached_at.push(start);
            self.cached_len.push(self.quoted.len() - start);
        }
        self.cached_shapes.push(CachedShape { ptr: shape.id(), shape, base, n });
        self.write_cached(a, o, self.cached_shapes.len() - 1, out, first)
    }

    fn write_cached(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, hit: usize, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let (base, n, ptr) = {
            let c = &self.cached_shapes[hit];
            (c.base, c.n, c.ptr)
        };
        for i in 0..n {
            let start = self.cached_at[base + i];
            if start == usize::MAX {
                continue;
            }
            let len = self.cached_len[base + i];
            let mark = out.len();
            if !*first {
                out.push(',');
            }
            self.newline(out);
            out.push_str(&self.quoted[start..start + len]);
            out.push(':');
            if !self.gap.is_empty() {
                out.push(' ');
            }
            let read = if o.get().props().shape_id() == Some(ptr) { o.get().props().read_data(i) } else { None };
            let wrote = match read {
                Some(v) if self.replacer.is_none() && self.to_json_absent(v) => self.write_value(a, v, out)?,
                _ => {
                    let key = SmallStr::from(self.cached_shapes[hit].shape.key(i));
                    self.property(a, o.into(), &key, read, out)?
                }
            };
            if wrote {
                *first = false;
            } else {
                out.truncate(mark);
            }
        }
        Ok(())
    }

    fn object(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String) -> Result<(), Error> {
        let outer = if self.gap.is_empty() { String::new() } else { self.indent.clone() };
        if !self.gap.is_empty() {
            self.indent.push_str(&self.gap);
        }
        out.push('{');
        let mut first = true;
        if self.allow.is_some() {
            self.object_allow(a, o, out, &mut first)?;
        } else if self.replacer.is_none() && o.get().has_ordinary_properties() && !o.get().props().is_dict() && o.get().props().shape_id().is_some() {
            self.object_cached(a, o, out, &mut first)?;
        } else {
            self.object_keys(a, o, out, &mut first)?;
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

    fn plain_array(&mut self, a: &Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String) -> bool {
        if self.replacer.is_some() || !self.gap.is_empty() || !o.is_array() {
            return false;
        }
        let Some(len) = Self::dense_len(o) else {
            return false;
        };
        let n = len as usize;
        if n == 0 {
            out.push_str("[]");
            return true;
        }
        if o.elements().get(0).is_none_or(|v| !json_primitive(v)) {
            return false;
        }
        if n >= PAR_ARRAY {
            return Self::parallel_plain(a, o, out);
        }
        let before = out.len();
        out.push('[');
        for i in 0..n {
            let Some(v) = o.elements().get(i) else {
                out.truncate(before);
                return false;
            };
            if !json_primitive(v) {
                out.truncate(before);
                return false;
            }
            if i > 0 {
                out.push(',');
            }
            Self::push_plain(out, v);
        }
        out.push(']');
        true
    }

    fn parallel_plain(a: &Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String) -> bool {
        #[derive(Clone, Copy)]
        enum Part<'s> {
            Number(f64),
            Text(&'s str),
            Units(&'s [u16]),
            Raw(&'static str),
        }
        let items = o.elements().to_vec();
        if !items.iter().all(|v| json_primitive(*v)) {
            return false;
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
        true
    }

    fn array(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String) -> Result<(), Error> {
        if self.plain_array(a, o, out) {
            return Ok(());
        }
        let outer = if self.gap.is_empty() { String::new() } else { self.indent.clone() };
        if !self.gap.is_empty() {
            self.indent.push_str(&self.gap);
        }
        let dense = Self::dense_len(o);
        let len = if let Some(n) = dense { n } else { Self::array_len(a, o)? };
        out.push('[');
        for i in 0..len {
            let before = out.len();
            if i > 0 {
                out.push(',');
            }
            self.newline(out);
            let mut buf = [0u8; 10];
            let key = fmt_index(i, &mut buf);
            let read = dense.and_then(|n| Self::element_at(o, i, n));
            if !self.property(a, o.into(), key, read, out)? {
                out.push_str("null");
            }
            a.fits(out.len() / 3)?;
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
                    let name = a.parse_json(&self.text[from..self.pos])?;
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
        let v = a.parse_json(text.name())?;
        let reviver = args.at(1);
        if !a.is_callable(reviver) {
            return Ok(v);
        }
        let text = String::from(text.name());
        let mut parsed = Parsed { text: &text, pos: 0, objects: Vec::new() };
        let node = parsed.node(a, Some(v))?;
        let objects = a.array(parsed.objects);
        let root = a.object();
        root.borrow_mut(a.mc).set("", v);
        let key = a.string("");
        Self::revive(a, [root.into(), key.into(), reviver, objects.into()], &text, Some(&node))
    }

    /// `JSON.rawJSON`: a frozen object that `stringify` writes as the text it was made of, which is the JSON of a primitive.
    fn raw_json<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let text = a.to_string(args.at(0))?;
        let name = text.name();
        let edge = |b: Option<&u8>| b.is_none_or(|b| matches!(b, b'\t' | b'\n' | b'\r' | b' '));
        if edge(name.as_bytes().first()) || edge(name.as_bytes().last()) || matches!(name.as_bytes().first(), Some(b'{' | b'[')) {
            return Err(a.throw(ErrorKind::Syntax, "Invalid value for JSON.rawJSON"));
        }
        a.parse_json(name)?;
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
            Node::Primitive(at) => a.parse_json(&text[at.clone()])?.same_value(v),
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
                Some(keys) => keys.len(),
                None => Writer::array_len(a, o)? as usize,
            };
            for i in 0..n {
                let mut digits = [0; 10];
                let name = match &keys {
                    Some(keys) => &*keys[i].0,
                    None => fmt_index(u32::try_from(i).unwrap_or(u32::MAX), &mut digits),
                };
                let k = a.name_string(name);
                let child = match node {
                    Some(Node::Array(_, items)) => items.get(i),
                    Some(Node::Object(_, properties)) => properties.get(name),
                    _ => None,
                };
                let given = [held[4], k.into(), held[2], held[3]];
                let (nv, _) = a.holding(&mut held, |a| {
                    a.gc_safe.set(false);
                    Self::revive(a, given, text, child)
                });
                let nv = nv?;
                let o = held[4].as_object().expect("a held object");
                if nv == Value::Undefined {
                    a.delete(o.into(), name)?;
                } else {
                    a.create_data_property(o, Key::Str(name), nv)?;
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
                let mut keys: Vec<JsString<'scope>> = Vec::new();
                for i in 0..Writer::array_len(a, o)? {
                    let item = a.get_named(o.into(), fmt_index(i, &mut [0; 10]))?;
                    let k = match item.unwrapped().kind() {
                        ValueKind::String(_) | ValueKind::Number(_) => Some(a.to_string(item)?),
                        _ => None,
                    };
                    if let Some(k) = k
                        && !keys.iter().any(|e| **e == *k)
                    {
                        keys.push(k);
                    }
                }
                (None, Some(keys))
            }
            _ => (None, None),
        };
        let gap = match Writer::unwrapped(a, args.at(2))?.kind() {
            ValueKind::Number(n) => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [0, MAX_GAP]")]
                let n = j8framework::rounding::trunc(n.clamp(0.0, 10.0)) as usize;
                " ".repeat(n.min(MAX_GAP))
            }
            ValueKind::String(s) => s.chars().take(MAX_GAP).collect(),
            _ => String::new(),
        };
        let mut w = Writer {
            gap,
            indent: String::new(),
            allow,
            replacer,
            stack: j8framework::Visiting::default(),
            clean_shapes: Vec::new(),
            clean_protos: Vec::new(),
            quoted: String::new(),
            cached_shapes: Vec::new(),
            cached_at: Vec::new(),
            cached_len: Vec::new(),
        };
        let wrapper = ObjectData { proto: Some(a.context.object_proto), ..ObjectData::default() }.alloc(a.mc);
        wrapper.borrow_mut(a.mc).set("", args.at(0));
        let key = SmallStr::from("");
        let mut out = String::new();
        if w.property(a, wrapper.into(), &key, None, &mut out)? { Ok(a.built(&out)?.into()) } else { Ok(Value::Undefined) }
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

#[inline]
fn json_primitive(v: Value<'_>) -> bool {
    matches!(v.kind(), ValueKind::Number(_) | ValueKind::String(_) | ValueKind::Bool(_) | ValueKind::Null | ValueKind::Undefined)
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
