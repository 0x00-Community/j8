use crate::values::{Accessor, TypedView, Window};
use crate::{Cells, Closure, Env, Object, StorePath, ValueArray, ValueCell};

pub struct Layout;

impl Layout {
    pub const OBJECT_PROTO: usize = Object::PROTO_OFFSET;
    pub const ARRAY_LEN: usize = Object::ELEMENTS_OFFSET + ValueArray::LEN_OFFSET;
    pub const ARRAY_ROOT: usize = Object::ELEMENTS_OFFSET + ValueArray::ROOT_OFFSET;
    pub(crate) const NODE_TAIL_META: usize = crate::Store::TAIL_META;
    pub const OBJECT_CALL: usize = Object::CALL_OFFSET;
    pub const OBJECT_CLASS: usize = Object::ELEMENTS_OFFSET + ValueArray::CLASS_OFFSET;
    pub const OBJECT_PLAIN_BIT: u8 = Object::PLAIN_BIT;
    pub const OBJECT_ARRAY_BIT: u8 = Object::ARRAY_BIT;
    pub const OBJECT_SHAPE: usize = Object::PROPS_OFFSET + Cells::SHAPE_OFFSET;
    pub const OBJECT_STORE: usize = Object::PROPS_OFFSET + Cells::STORE_OFFSET;
    pub const OBJECT_FLAGS: usize = Object::ELEMENTS_OFFSET + ValueArray::FLAGS_OFFSET;
    /// Set in the flags of an object whose properties are in a dictionary.
    pub const OBJECT_DICT_BIT: u8 = Object::FLAG_DICT;
    /// Set in the flags of an array that is longer than its elements reach.
    pub const OBJECT_SPARSE_BIT: u8 = Object::FLAG_SPARSE;
    pub const OBJECT_INLINE: usize = Object::PROPS_OFFSET + Cells::INLINE_OFFSET;
    pub const INLINE_PROPS: usize = Cells::INLINE;
    /// The most properties that are in an object and the one leaf behind it. Those of a bigger one are in several.
    pub const FLAT_PROPS: usize = crate::storage::shape::FLAT;
    pub const CELL: usize = core::mem::size_of::<ValueCell<'static>>();
    pub const STORE_CELLS: usize = core::mem::size_of::<usize>();
    /// How many cells a leaf of an array's elements has at most, and how many leaves the node above; each takes a `CELL`.
    pub const STORE_FAN: usize = crate::Store::FAN;
    /// What an array's elements start with when they are in more than one leaf, plus the levels there are.
    pub const STORE_NODE: usize = crate::Store::NODE_MARK;
    pub const ENV_PARENT: usize = Env::PARENT_OFFSET;
    pub const ENV_TAG: usize = Env::SLOTS_OFFSET;
    pub const ENV_INLINE_TAG: u8 = 0;
    pub const ENV_INLINE_CELLS: usize = Env::SLOTS_OFFSET + 16;
    pub const ENV_BOXED_PTR: usize = Env::SLOTS_OFFSET + 8;
    pub const FAST_CLOSURE_TAG: u8 = 0;
    pub const FAST_CLOSURE: usize = 8;
    pub const FAST_NATIVE_TAG: u8 = Object::FAST_NATIVE_TAG;
    pub const FAST_NATIVE_FN: usize = Object::FAST_NATIVE_FN;
    pub const ACCESSOR_GET: usize = core::mem::offset_of!(Accessor<'static>, get);
    pub const ACCESSOR_SET: usize = core::mem::offset_of!(Accessor<'static>, set);
    pub const FAST_TYPED_TAG: u8 = Object::FAST_TYPED_TAG;
    /// Of a typed array: the kind of its elements, the window of its buffer, where it starts there in bytes and how many elements it has.
    pub const TYPED_KIND: usize = 8 + TypedView::KIND;
    /// Its elements are two to the power of this bytes, and whether it is as long as its buffer.
    pub const TYPED_SHIFT: usize = 8 + TypedView::SHIFT;
    pub const TYPED_TRACKS: usize = 8 + TypedView::TRACKS;
    pub const TYPED_WINDOW: usize = 8 + TypedView::WINDOW;
    pub const TYPED_OFFSET: usize = 8 + TypedView::OFFSET;
    pub const TYPED_LENGTH: usize = 8 + TypedView::LENGTH;
    pub const WINDOW_BYTES: usize = Window::BYTES;
    pub const WINDOW_LEN: usize = Window::LEN;
    pub const WINDOW_ROOM: usize = Window::ROOM;
    pub const CLOSURE_FUNC: usize = core::mem::offset_of!(Closure<'static>, func);
    pub const CLOSURE_ENV: usize = core::mem::offset_of!(Closure<'static>, env);
    pub const STR_UNITS: usize = crate::JsStr::UNITS_OFFSET;

    /// Where property `slot` lies in the store of an object with more than `FLAT_PROPS` of them, when that is one node with leaves.
    pub fn node_path(slot: usize) -> Option<StorePath> {
        crate::Store::path_in_node(slot.checked_sub(Self::INLINE_PROPS)?)
    }

    /// Of a symbol: the number of the private name it is, or else 0.
    pub const SYMBOL_PRIVATE: usize = crate::SymbolData::PRIVATE_OFFSET;
}

const _: () = assert!(core::mem::size_of::<crate::ValueCell<'static>>() == 16);
const _: () = assert!(Layout::STR_UNITS == crate::JsStr::UNITS_OFFSET);
const _: () = assert!(Layout::STR_UNITS == 12);
const _: () = assert!(core::mem::size_of::<crate::JsString<'static>>() == 8);
const _: () = assert!(Layout::OBJECT_CLASS == Layout::ARRAY_LEN + 4);
const _: () = assert!(Layout::ARRAY_LEN == 136 && Layout::ARRAY_ROOT == 120);
const _: () = assert!(Layout::NODE_TAIL_META == Layout::STORE_CELLS + Layout::STORE_FAN * Layout::CELL);
const _: () = assert!(Layout::STORE_FAN.is_power_of_two() && Layout::STORE_FAN < Layout::STORE_NODE);
