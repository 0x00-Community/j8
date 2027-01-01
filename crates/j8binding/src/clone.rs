use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use j8framework::{
    Backing, BufferData, Collection, ElementKind, Error, ErrorKind, JsObject, JsString, Key, ObjectData, ObjectKind, Property, PropertyKey, Scope, SharedMemory, Slot, Value, ValueKind, ViewData,
};

const VERSION: u8 = 1;

mod tag {
    pub const VERSION: u8 = 0xFF;
    pub const UNDEFINED: u8 = b'_';
    pub const NULL: u8 = b'0';
    pub const TRUE: u8 = b'T';
    pub const FALSE: u8 = b'F';
    pub const INT32: u8 = b'I';
    pub const DOUBLE: u8 = b'N';
    pub const BIGINT: u8 = b'Z';
    pub const ONE_BYTE_STRING: u8 = b'"';
    pub const TWO_BYTE_STRING: u8 = b'c';
    pub const REFERENCE: u8 = b'^';
    pub const OBJECT: u8 = b'o';
    pub const END_OBJECT: u8 = b'{';
    pub const ARRAY: u8 = b'A';
    pub const END_ARRAY: u8 = b'$';
    pub const DATE: u8 = b'D';
    pub const TRUE_OBJECT: u8 = b'y';
    pub const FALSE_OBJECT: u8 = b'x';
    pub const NUMBER_OBJECT: u8 = b'n';
    pub const BIGINT_OBJECT: u8 = b'z';
    pub const STRING_OBJECT: u8 = b's';
    pub const REGEXP: u8 = b'R';
    pub const MAP: u8 = b';';
    pub const END_MAP: u8 = b':';
    pub const SET: u8 = b'\'';
    pub const END_SET: u8 = b',';
    pub const ERROR: u8 = b'r';
    pub const ARRAY_BUFFER: u8 = b'B';
    pub const RESIZABLE_ARRAY_BUFFER: u8 = b'~';
    pub const TRANSFERRED_ARRAY_BUFFER: u8 = b't';
    pub const SHARED_ARRAY_BUFFER: u8 = b'u';
    pub const VIEW: u8 = b'V';
    pub const HOST_OBJECT: u8 = b'\\';
}

mod error_tag {
    pub const MESSAGE: u8 = b'm';
    pub const STACK: u8 = b's';
    pub const CAUSE: u8 = b'c';
    pub const END: u8 = b'.';
}

const DATA_VIEW: u8 = 0xFF;
const ERROR_NAMES: [(&str, ErrorKind); 7] = [
    ("Error", ErrorKind::Error),
    ("EvalError", ErrorKind::Eval),
    ("RangeError", ErrorKind::Range),
    ("ReferenceError", ErrorKind::Reference),
    ("SyntaxError", ErrorKind::Syntax),
    ("TypeError", ErrorKind::Type),
    ("URIError", ErrorKind::Uri),
];

#[derive(Debug)]
pub enum CloneError {
    DataClone(String),
    Thrown(Error),
}

impl From<Error> for CloneError {
    fn from(e: Error) -> Self {
        Self::Thrown(e)
    }
}

fn refuse<T>(message: impl Into<String>) -> Result<T, CloneError> {
    Err(CloneError::DataClone(message.into()))
}

fn malformed<T>() -> Result<T, CloneError> {
    refuse("Unable to deserialize cloned data.")
}

#[derive(Debug, Default)]
pub struct Serialized {
    pub bytes: Vec<u8>,
    pub shared: Vec<Arc<SharedMemory>>,
    pub transferred: Vec<Backing>,
}

impl Serialized {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self { bytes, shared: Vec::new(), transferred: Vec::new() }
    }
}

pub trait Delegate<'scope> {
    fn is_host_object(&mut self, a: &mut Scope<'scope, '_>, object: JsObject<'scope>) -> Result<bool, CloneError> {
        let _ = (a, object);
        Ok(false)
    }

    fn write_host_object(&mut self, w: &mut Serializer<'scope>, a: &mut Scope<'scope, '_>, object: JsObject<'scope>) -> Result<(), CloneError> {
        let _ = (w, object);
        refuse(format!("{} could not be cloned.", a.describe(object.into())))
    }

    fn read_host_object(&mut self, r: &mut Deserializer<'_, 'scope>, a: &mut Scope<'scope, '_>) -> Result<JsObject<'scope>, CloneError> {
        let _ = (r, a);
        malformed()
    }
}

pub struct Plain;

impl Delegate<'_> for Plain {}

pub fn serialize_value<'scope>(a: &mut Scope<'scope, '_>, value: Value<'scope>, transfer: &[Value<'scope>], delegate: &mut dyn Delegate<'scope>) -> Result<Serialized, CloneError> {
    let mut w = Serializer::new();
    let moving = w.take_transfer_list(transfer)?;
    w.bytes.extend([tag::VERSION, VERSION]);
    w.write_value(a, delegate, value)?;
    for (i, buffer) in moving.iter().enumerate() {
        if !matches!(&buffer.borrow().kind, ObjectKind::ArrayBuffer(b) if b.bytes().is_some()) {
            return refuse(format!("ArrayBuffer at index {i} is already detached."));
        }
    }
    let mut transferred = Vec::with_capacity(moving.len());
    for buffer in moving {
        let detached = match &mut buffer.borrow_mut(a.mc).kind {
            ObjectKind::ArrayBuffer(b) => b.detach(),
            _ => None,
        };
        transferred.extend(detached);
    }
    Ok(Serialized { bytes: w.bytes, shared: w.shared, transferred })
}

pub fn deserialize_value<'scope>(a: &mut Scope<'scope, '_>, serialized: Serialized, delegate: &mut dyn Delegate<'scope>) -> Result<Value<'scope>, CloneError> {
    let Serialized { bytes, shared, transferred } = serialized;
    let mut r = Deserializer { bytes: &bytes, at: 0, objects: Vec::new(), shared, transferred: transferred.into_iter().map(Some).collect() };
    if r.byte()? != tag::VERSION || r.byte()? != VERSION {
        return malformed();
    }
    let value = r.read_value(a, delegate)?;
    if r.at != r.bytes.len() {
        return malformed();
    }
    Ok(value)
}

pub struct Serializer<'scope> {
    bytes: Vec<u8>,
    ids: BTreeMap<usize, u32>,
    transfer: Vec<JsObject<'scope>>,
    shared: Vec<Arc<SharedMemory>>,
}

impl<'scope> Serializer<'scope> {
    fn new() -> Self {
        Self { bytes: Vec::new(), ids: BTreeMap::new(), transfer: Vec::new(), shared: Vec::new() }
    }

    fn take_transfer_list(&mut self, transfer: &[Value<'scope>]) -> Result<Vec<JsObject<'scope>>, CloneError> {
        for (i, item) in transfer.iter().enumerate() {
            let buffer = item.as_object().filter(|o| matches!(&o.borrow().kind, ObjectKind::ArrayBuffer(b) if !b.shared));
            let Some(buffer) = buffer else { return refuse(format!("Value at index {i} does not have a transferable type.")) };
            if self.transfer.iter().any(|known| JsObject::ptr_eq(*known, buffer)) {
                return refuse(format!("ArrayBuffer at index {i} is a duplicate of an earlier ArrayBuffer."));
            }
            let (attached, detachable) = match &buffer.borrow().kind {
                ObjectKind::ArrayBuffer(b) => (b.bytes().is_some(), b.is_detachable()),
                _ => (false, false),
            };
            if !attached {
                return refuse(format!("ArrayBuffer at index {i} is already detached."));
            }
            if !detachable {
                return refuse(format!("ArrayBuffer at index {i} is not detachable and could not be transferred."));
            }
            self.transfer.push(buffer);
        }
        Ok(self.transfer.clone())
    }

    pub fn write_u8(&mut self, b: u8) {
        self.bytes.push(b);
    }

    pub fn write_varint(&mut self, mut n: u64) {
        loop {
            let low = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                self.bytes.push(low);
                return;
            }
            self.bytes.push(low | 0x80);
        }
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_varint(bytes.len() as u64);
        self.bytes.extend_from_slice(bytes);
    }

    fn write_double(&mut self, n: f64) {
        self.bytes.extend_from_slice(&n.to_le_bytes());
    }

    fn write_units(&mut self, units: &[u16]) {
        if units.iter().all(|&u| u < 0x100) {
            self.write_u8(tag::ONE_BYTE_STRING);
            self.write_varint(units.len() as u64);
            self.bytes.extend(units.iter().map(|&u| u as u8));
        } else {
            self.write_u8(tag::TWO_BYTE_STRING);
            self.write_varint(units.len() as u64);
            for u in units {
                self.bytes.extend_from_slice(&u.to_le_bytes());
            }
        }
    }

    fn write_string(&mut self, s: JsString<'scope>) {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.write_units(&units);
    }

    fn write_number(&mut self, n: f64) {
        let int = n as i32;
        if f64::from(int) == n && !(n == 0.0 && n.is_sign_negative()) {
            self.write_u8(tag::INT32);
            self.write_varint(u64::from(((int << 1) ^ (int >> 31)) as u32));
        } else {
            self.write_u8(tag::DOUBLE);
            self.write_double(n);
        }
    }

    fn write_bigint(&mut self, text: String) {
        self.write_units(&text.encode_utf16().collect::<Vec<u16>>());
    }

    pub fn write_value(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>, v: Value<'scope>) -> Result<(), CloneError> {
        match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => self.write_u8(tag::UNDEFINED),
            ValueKind::Null => self.write_u8(tag::NULL),
            ValueKind::Bool(true) => self.write_u8(tag::TRUE),
            ValueKind::Bool(false) => self.write_u8(tag::FALSE),
            ValueKind::Number(n) => self.write_number(n),
            ValueKind::String(s) => self.write_string(s),
            ValueKind::BigInt(b) => {
                self.write_u8(tag::BIGINT);
                self.write_bigint(b.0.to_str_radix(16));
            }
            ValueKind::Symbol(_) => return refuse(format!("{} could not be cloned.", a.describe(v))),
            ValueKind::Object(o) => self.write_object(a, delegate, o)?,
        }
        Ok(())
    }

    fn write_object(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>, o: JsObject<'scope>) -> Result<(), CloneError> {
        let key = o.as_ptr() as usize;
        if let Some(&id) = self.ids.get(&key) {
            self.write_u8(tag::REFERENCE);
            self.write_varint(u64::from(id));
            return Ok(());
        }
        a.check_stack()?;
        let id = u32::try_from(self.ids.len()).map_err(|_| CloneError::DataClone("too many objects to clone".into()))?;
        self.ids.insert(key, id);
        enum Shape<'scope> {
            Plain,
            Array,
            Date(f64),
            Primitive(Value<'scope>),
            RegExp(JsString<'scope>, JsString<'scope>),
            Map(Vec<(Value<'scope>, Value<'scope>)>),
            Set(Vec<Value<'scope>>),
            Error,
            Buffer,
            View(Option<ElementKind>, ViewData<'scope>),
            Host,
            Refused,
        }
        let shape = match &o.borrow().kind {
            ObjectKind::Ordinary | ObjectKind::Arguments(_) => Shape::Plain,
            ObjectKind::Array => Shape::Array,
            ObjectKind::Date(t) => Shape::Date(*t),
            ObjectKind::Primitive(p) => Shape::Primitive(*p),
            ObjectKind::RegExp(r) => Shape::RegExp(r.source, r.flags),
            ObjectKind::Map(c) if !c.weak => Shape::Map(c.entries().iter().flatten().copied().collect()),
            ObjectKind::Set(c) if !c.weak => Shape::Set(c.entries().iter().flatten().map(|(k, _)| *k).collect()),
            ObjectKind::Error(_) => Shape::Error,
            ObjectKind::ArrayBuffer(_) => Shape::Buffer,
            ObjectKind::TypedArray(kind, view) => Shape::View(Some(*kind), *view),
            ObjectKind::DataView(view) => Shape::View(None, *view),
            ObjectKind::Host(_) | ObjectKind::Opaque(_) => Shape::Host,
            _ => Shape::Refused,
        };
        match shape {
            Shape::Plain | Shape::Host if delegate.is_host_object(a, o)? => {
                self.write_u8(tag::HOST_OBJECT);
                delegate.write_host_object(self, a, o)
            }
            Shape::Plain => {
                self.write_u8(tag::OBJECT);
                let count = self.write_properties(a, delegate, o)?;
                self.write_u8(tag::END_OBJECT);
                self.write_varint(count);
                Ok(())
            }
            Shape::Array => {
                let length = a.get_named(o.into(), "length")?;
                let length = a.to_uint32(length)?;
                self.write_u8(tag::ARRAY);
                self.write_varint(u64::from(length));
                let count = self.write_properties(a, delegate, o)?;
                self.write_u8(tag::END_ARRAY);
                self.write_varint(count);
                Ok(())
            }
            Shape::Date(t) => {
                self.write_u8(tag::DATE);
                self.write_double(t);
                Ok(())
            }
            Shape::Primitive(p) => match p.kind() {
                ValueKind::Bool(b) => {
                    self.write_u8(if b { tag::TRUE_OBJECT } else { tag::FALSE_OBJECT });
                    Ok(())
                }
                ValueKind::Number(n) => {
                    self.write_u8(tag::NUMBER_OBJECT);
                    self.write_double(n);
                    Ok(())
                }
                ValueKind::BigInt(b) => {
                    self.write_u8(tag::BIGINT_OBJECT);
                    self.write_bigint(b.0.to_str_radix(16));
                    Ok(())
                }
                ValueKind::String(s) => {
                    self.write_u8(tag::STRING_OBJECT);
                    self.write_string(s);
                    Ok(())
                }
                _ => refuse(format!("{} could not be cloned.", a.describe(o.into()))),
            },
            Shape::RegExp(source, flags) => {
                self.write_u8(tag::REGEXP);
                self.write_string(source);
                self.write_string(flags);
                Ok(())
            }
            Shape::Map(entries) => {
                self.write_u8(tag::MAP);
                for (k, v) in &entries {
                    self.write_value(a, delegate, *k)?;
                    self.write_value(a, delegate, *v)?;
                }
                self.write_u8(tag::END_MAP);
                self.write_varint(2 * entries.len() as u64);
                Ok(())
            }
            Shape::Set(keys) => {
                self.write_u8(tag::SET);
                for k in &keys {
                    self.write_value(a, delegate, *k)?;
                }
                self.write_u8(tag::END_SET);
                self.write_varint(keys.len() as u64);
                Ok(())
            }
            Shape::Error => self.write_error(a, delegate, o),
            Shape::Buffer => self.write_buffer(o),
            Shape::View(kind, view) => {
                self.write_u8(tag::VIEW);
                self.write_object(a, delegate, view.buffer)?;
                self.write_u8(kind.and_then(|k| ElementKind::ALL.iter().position(|&known| known == k)).map_or(DATA_VIEW, |at| at as u8));
                self.write_varint(view.offset as u64);
                match view.length {
                    Some(n) => {
                        self.write_u8(0);
                        self.write_varint(n as u64);
                    }
                    None => self.write_u8(1),
                }
                Ok(())
            }
            Shape::Host | Shape::Refused => refuse(format!("{} could not be cloned.", a.describe(o.into()))),
        }
    }

    fn write_properties(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>, o: JsObject<'scope>) -> Result<u64, CloneError> {
        let mut names = Vec::new();
        for key in a.own_property_keys(o)? {
            let PropertyKey::String(name) = key else { continue };
            if a.get_own_property(o, key.key())?.is_some_and(|p| p.enumerable) {
                names.push(name);
            }
        }
        let mut count = 0;
        for name in names {
            if a.get_own_property(o, Key::Str(name.name()))?.is_none() {
                continue;
            }
            let value = a.get_keyed(o.into(), name.into())?;
            self.write_string(name);
            self.write_value(a, delegate, value)?;
            count += 1;
        }
        Ok(count)
    }

    fn write_error(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>, o: JsObject<'scope>) -> Result<(), CloneError> {
        let name = a.get_named(o.into(), "name")?;
        let name = name.as_string().map_or_default(|s| String::from(s.as_str()));
        let at = ERROR_NAMES.iter().position(|(known, _)| *known == name).unwrap_or(0);
        self.write_u8(tag::ERROR);
        self.write_u8(at as u8);
        if let Some(Property { slot: Slot::Data(message), .. }) = a.get_own_property(o, Key::Str("message"))? {
            let message = a.to_string(message)?;
            self.write_u8(error_tag::MESSAGE);
            self.write_string(message);
        }
        let stack = a.get_named(o.into(), "stack")?;
        if let Some(stack) = stack.as_string() {
            self.write_u8(error_tag::STACK);
            self.write_string(stack);
        }
        if let Some(Property { slot: Slot::Data(cause), .. }) = a.get_own_property(o, Key::Str("cause"))? {
            self.write_u8(error_tag::CAUSE);
            self.write_value(a, delegate, cause)?;
        }
        self.write_u8(error_tag::END);
        Ok(())
    }

    fn write_buffer(&mut self, o: JsObject<'scope>) -> Result<(), CloneError> {
        if let Some(at) = self.transfer.iter().position(|known| JsObject::ptr_eq(*known, o)) {
            self.write_u8(tag::TRANSFERRED_ARRAY_BUFFER);
            self.write_varint(at as u64);
            return Ok(());
        }
        let data = o.borrow();
        let ObjectKind::ArrayBuffer(b) = &data.kind else { return malformed() };
        let Some(bytes) = b.bytes() else { return refuse("An ArrayBuffer is detached and could not be cloned.") };
        if let Some(memory) = bytes.shared() {
            let at = self.shared.iter().position(|known| Arc::ptr_eq(known, memory)).unwrap_or_else(|| {
                self.shared.push(Arc::clone(memory));
                self.shared.len() - 1
            });
            self.write_u8(tag::SHARED_ARRAY_BUFFER);
            self.write_varint(at as u64);
            return Ok(());
        }
        match b.max {
            Some(max) => {
                self.write_u8(tag::RESIZABLE_ARRAY_BUFFER);
                self.write_varint(max as u64);
            }
            None => self.write_u8(tag::ARRAY_BUFFER),
        }
        let bytes: &[u8] = bytes;
        self.write_bytes(bytes);
        Ok(())
    }
}

pub struct Deserializer<'b, 'scope> {
    bytes: &'b [u8],
    at: usize,
    objects: Vec<Option<JsObject<'scope>>>,
    shared: Vec<Arc<SharedMemory>>,
    transferred: Vec<Option<Backing>>,
}

impl<'scope> Deserializer<'_, 'scope> {
    pub fn read_u8(&mut self) -> Result<u8, CloneError> {
        self.byte()
    }

    fn byte(&mut self) -> Result<u8, CloneError> {
        let Some(&b) = self.bytes.get(self.at) else { return malformed() };
        self.at += 1;
        Ok(b)
    }

    pub fn read_varint(&mut self) -> Result<u64, CloneError> {
        let mut n = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            n |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(n);
            }
        }
        malformed()
    }

    fn read_len(&mut self) -> Result<usize, CloneError> {
        usize::try_from(self.read_varint()?).or_else(|_| malformed())
    }

    fn take(&mut self, n: usize) -> Result<&[u8], CloneError> {
        let end = self.at.checked_add(n).filter(|&end| end <= self.bytes.len());
        let Some(end) = end else { return malformed() };
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }

    pub fn read_bytes(&mut self) -> Result<Vec<u8>, CloneError> {
        let n = self.read_len()?;
        Ok(self.take(n)?.to_vec())
    }

    fn read_double(&mut self) -> Result<f64, CloneError> {
        let raw = self.take(8)?;
        let mut eight = [0u8; 8];
        eight.copy_from_slice(raw);
        Ok(f64::from_le_bytes(eight))
    }

    fn read_units(&mut self, tag: u8) -> Result<Vec<u16>, CloneError> {
        let n = self.read_len()?;
        match tag {
            tag::ONE_BYTE_STRING => Ok(self.take(n)?.iter().map(|&b| u16::from(b)).collect()),
            tag::TWO_BYTE_STRING => {
                let bytes = self.take(n.saturating_mul(2))?;
                Ok(bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect())
            }
            _ => malformed(),
        }
    }

    fn read_string(&mut self, a: &Scope<'scope, '_>) -> Result<JsString<'scope>, CloneError> {
        let tag = self.byte()?;
        let units = self.read_units(tag)?;
        Ok(a.try_string_units(&units)?)
    }

    fn read_bigint(&mut self, a: &Scope<'scope, '_>) -> Result<Value<'scope>, CloneError> {
        let tag = self.byte()?;
        let units = self.read_units(tag)?;
        let text = String::from_utf16(&units).or_else(|_| malformed())?;
        let (negative, digits) = match text.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, text.as_str()),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return malformed();
        }
        let Some(magnitude) = Scope::parse_bigint(&format!("0x{digits}")) else { return malformed() };
        Ok(a.try_bigint(if negative { -magnitude } else { magnitude })?)
    }

    fn reserve(&mut self) -> usize {
        self.objects.push(None);
        self.objects.len() - 1
    }

    fn fill(&mut self, id: usize, o: JsObject<'scope>) -> JsObject<'scope> {
        self.objects[id] = Some(o);
        o
    }

    fn adopt(&mut self, o: JsObject<'scope>) -> JsObject<'scope> {
        self.objects.push(Some(o));
        o
    }

    pub fn read_value(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>) -> Result<Value<'scope>, CloneError> {
        let tag = self.byte()?;
        Ok(match tag {
            tag::UNDEFINED => Value::Undefined,
            tag::NULL => Value::Null,
            tag::TRUE => Value::Bool(true),
            tag::FALSE => Value::Bool(false),
            tag::INT32 => {
                let raw = u32::try_from(self.read_varint()?).or_else(|_| malformed())?;
                Value::Number(f64::from(((raw >> 1) as i32) ^ -((raw & 1) as i32)))
            }
            tag::DOUBLE => Value::Number(self.read_double()?),
            tag::BIGINT => self.read_bigint(a)?,
            tag::ONE_BYTE_STRING | tag::TWO_BYTE_STRING => {
                let units = self.read_units(tag)?;
                Value::String(a.try_string_units(&units)?)
            }
            tag::REFERENCE => {
                let id = self.read_len()?;
                match self.objects.get(id) {
                    Some(Some(o)) => (*o).into(),
                    _ => return malformed(),
                }
            }
            _ => {
                a.check_stack()?;
                self.read_object(a, delegate, tag)?.into()
            }
        })
    }

    fn read_object(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>, tag: u8) -> Result<JsObject<'scope>, CloneError> {
        match tag {
            tag::OBJECT => {
                let o = a.object();
                self.adopt(o);
                self.read_properties(a, delegate, o, tag::END_OBJECT)?;
                Ok(o)
            }
            tag::ARRAY => {
                let length = u32::try_from(self.read_varint()?).or_else(|_| malformed())?;
                let o = a.array(Vec::new());
                self.adopt(o);
                a.set_named(o.into(), "length", Value::Number(f64::from(length)))?;
                self.read_properties(a, delegate, o, tag::END_ARRAY)?;
                Ok(o)
            }
            tag::DATE => {
                let t = self.read_double()?;
                let o = ObjectData { kind: ObjectKind::Date(t), proto: Some(a.context.date_proto), ..ObjectData::default() }.alloc(a.mc);
                Ok(self.adopt(o))
            }
            tag::TRUE_OBJECT | tag::FALSE_OBJECT => {
                let o = a.to_object(Value::Bool(tag == tag::TRUE_OBJECT))?;
                Ok(self.adopt(o))
            }
            tag::NUMBER_OBJECT => {
                let n = self.read_double()?;
                let o = a.to_object(Value::Number(n))?;
                Ok(self.adopt(o))
            }
            tag::BIGINT_OBJECT => {
                let b = self.read_bigint(a)?;
                let o = a.to_object(b)?;
                Ok(self.adopt(o))
            }
            tag::STRING_OBJECT => {
                let s = self.read_string(a)?;
                let o = a.to_object(Value::String(s))?;
                Ok(self.adopt(o))
            }
            tag::REGEXP => {
                let id = self.reserve();
                let source = self.read_string(a)?;
                let flags = self.read_string(a)?;
                let ctor = a.context.regexp_ctor;
                let made = a.call(ctor.into(), Value::Undefined, &[Value::String(source), Value::String(flags)]).map_err(|_| {
                    let _ = a.take_exception();
                    CloneError::DataClone("Unable to deserialize cloned data.".into())
                })?;
                let Some(o) = made.as_object() else { return malformed() };
                Ok(self.fill(id, o))
            }
            tag::MAP | tag::SET => {
                let set = tag == tag::SET;
                let kind = if set { ObjectKind::Set(Box::new(Collection::new(false))) } else { ObjectKind::Map(Box::new(Collection::new(false))) };
                let proto = if set { a.context.set_proto } else { a.context.map_proto };
                let o = ObjectData { kind, proto: Some(proto), ..ObjectData::default() }.alloc(a.mc);
                self.adopt(o);
                let end = if set { tag::END_SET } else { tag::END_MAP };
                let mut count = 0u64;
                while self.bytes.get(self.at) != Some(&end) {
                    let k = self.read_value(a, delegate)?;
                    let v = if set { k } else { self.read_value(a, delegate)? };
                    match &mut o.borrow_mut(a.mc).kind {
                        ObjectKind::Map(c) | ObjectKind::Set(c) => c.set(k, v),
                        _ => return malformed(),
                    }
                    count += if set { 1 } else { 2 };
                }
                self.at += 1;
                if self.read_varint()? != count {
                    return malformed();
                }
                Ok(o)
            }
            tag::ERROR => self.read_error(a, delegate),
            tag::ARRAY_BUFFER | tag::RESIZABLE_ARRAY_BUFFER => {
                let max = if tag == tag::RESIZABLE_ARRAY_BUFFER { Some(self.read_len()?) } else { None };
                let bytes = self.read_bytes()?;
                if max.is_some_and(|max| max < bytes.len()) {
                    return malformed();
                }
                let o = buffer(a, Backing::Owned(bytes), max, false)?;
                Ok(self.adopt(o))
            }
            tag::TRANSFERRED_ARRAY_BUFFER => {
                let at = self.read_len()?;
                let Some(bytes) = self.transferred.get_mut(at).and_then(Option::take) else { return malformed() };
                let o = buffer(a, bytes, None, false)?;
                Ok(self.adopt(o))
            }
            tag::SHARED_ARRAY_BUFFER => {
                let at = self.read_len()?;
                let Some(memory) = self.shared.get(at).cloned() else { return malformed() };
                let max = memory.max();
                let o = buffer(a, Backing::Shared(memory), max, true)?;
                Ok(self.adopt(o))
            }
            tag::VIEW => self.read_view(a, delegate),
            tag::HOST_OBJECT => {
                let id = self.reserve();
                let o = delegate.read_host_object(self, a)?;
                Ok(self.fill(id, o))
            }
            _ => malformed(),
        }
    }

    fn read_properties(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>, o: JsObject<'scope>, end: u8) -> Result<(), CloneError> {
        let mut count = 0u64;
        while self.bytes.get(self.at) != Some(&end) {
            let name = self.read_string(a)?;
            let value = self.read_value(a, delegate)?;
            a.create_data_property_or_throw(o, Key::Str(name.name()), value)?;
            count += 1;
        }
        self.at += 1;
        if self.read_varint()? != count {
            return malformed();
        }
        Ok(())
    }

    fn read_error(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>) -> Result<JsObject<'scope>, CloneError> {
        let Some(&(_, kind)) = ERROR_NAMES.get(usize::from(self.byte()?)) else { return malformed() };
        let o = ObjectData { kind: ObjectKind::Error(Vec::new()), proto: Some(a.context.error_proto(kind)), ..ObjectData::default() }.alloc(a.mc);
        self.adopt(o);
        loop {
            match self.byte()? {
                error_tag::MESSAGE => {
                    let message = self.read_string(a)?;
                    o.define(a.mc, "message", Property::hidden(message.into()));
                }
                error_tag::STACK => {
                    let stack = self.read_string(a)?;
                    o.define(a.mc, "stack", Property::hidden(stack.into()));
                }
                error_tag::CAUSE => {
                    let cause = self.read_value(a, delegate)?;
                    o.define(a.mc, "cause", Property::hidden(cause));
                }
                error_tag::END => return Ok(o),
                _ => return malformed(),
            }
        }
    }

    fn read_view(&mut self, a: &mut Scope<'scope, '_>, delegate: &mut dyn Delegate<'scope>) -> Result<JsObject<'scope>, CloneError> {
        let id = self.reserve();
        let buffer = self.read_value(a, delegate)?;
        let Some(buffer) = buffer.as_object().filter(|o| matches!(o.borrow().kind, ObjectKind::ArrayBuffer(_))) else { return malformed() };
        let kind = self.byte()?;
        let offset = self.read_len()?;
        let length = match self.byte()? {
            0 => Some(self.read_len()?),
            1 => None,
            _ => return malformed(),
        };
        let element = if kind == DATA_VIEW { None } else { Some(*ElementKind::ALL.get(usize::from(kind)).ok_or(CloneError::DataClone("Unable to deserialize cloned data.".into()))?) };
        let size = element.map_or(1, ElementKind::size);
        let available = Scope::buffer_len(buffer).unwrap_or(0);
        let end = length.map_or(Some(offset), |n| n.checked_mul(size).and_then(|bytes| bytes.checked_add(offset)));
        if !offset.is_multiple_of(size) || end.is_none_or(|end| end > available) {
            return malformed();
        }
        let view = ViewData { buffer, offset, length };
        let o = match element {
            Some(kind) => {
                let Some(at) = ElementKind::ALL.iter().position(|&known| known == kind) else { return malformed() };
                ObjectData { kind: ObjectKind::TypedArray(kind, view), proto: Some(a.context.typed_protos[at]), ..ObjectData::default() }.alloc(a.mc)
            }
            None => ObjectData { kind: ObjectKind::DataView(view), proto: Some(a.context.data_view_proto), ..ObjectData::default() }.alloc(a.mc),
        };
        Ok(self.fill(id, o))
    }
}

fn buffer<'scope>(a: &mut Scope<'scope, '_>, bytes: Backing, max: Option<usize>, shared: bool) -> Result<JsObject<'scope>, CloneError> {
    let charge = a.charge_external(if shared { 0 } else { bytes.len() })?;
    let proto = if shared { a.context.shared_array_buffer_proto } else { a.context.array_buffer_proto };
    let data = BufferData::new(bytes, max, shared, charge);
    Ok(ObjectData { kind: ObjectKind::ArrayBuffer(Box::new(data)), proto: Some(proto), ..ObjectData::default() }.alloc(a.mc))
}
