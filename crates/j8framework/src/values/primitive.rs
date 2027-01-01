//! Heap primitives and regular expressions.

use crate::{Collect, ScopeLocal, SmallStr};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicU64, Ordering};

pub type JsString<'scope> = ScopeLocal<'scope, crate::JsStr<'scope>>;

#[derive(Debug, Collect)]
#[collect(require_static)]
pub struct SymbolData {
    /// The description's name, see [`crate::JsStr::name`]
    pub description: Option<Box<str>>,
    private: PrivateKey,
}

impl SymbolData {
    pub fn public(description: Option<Box<str>>) -> Self {
        Self { description, private: PrivateKey { id: 0, text: SmallStr::from("") } }
    }

    pub fn private(description: &str) -> Self {
        Self { description: Some(Box::from(description)), private: PrivateKey::fresh() }
    }

    /// `Some` for a private name, which is no key any script can get at.
    #[inline]
    pub fn private_key(&self) -> Option<&PrivateKey> {
        (self.private.id != 0).then_some(&self.private)
    }

    pub(crate) const PRIVATE_OFFSET: usize = core::mem::offset_of!(Self, private) + core::mem::offset_of!(PrivateKey, id);
}

/// What an object has the property of a private name under, among those with strings for keys: text that no string is written
/// as. It starts with the two characters for lone surrogates that are a pair, which has a character of its own
/// ([`crate::HiddenSurrogates`]).
#[derive(Debug)]
pub struct PrivateKey {
    id: u64,
    text: SmallStr,
}

impl PrivateKey {
    const START: &str = "\u{10F800}\u{10FC00}";
    const DIGIT_BITS: u32 = 7;

    fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut text = alloc::string::String::from(Self::START);
        let mut rest = id;
        while rest != 0 {
            text.push(char::from((rest & ((1 << Self::DIGIT_BITS) - 1)) as u8));
            rest >>= Self::DIGIT_BITS;
        }
        Self { id, text: SmallStr::from(&*text) }
    }

    /// A number only this name has, and never 0.
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the property with this key is one of a private name, which is not listed with the others.
    pub fn is(key: &str) -> bool {
        key.starts_with(Self::START)
    }
}

pub type JsSymbol<'scope> = ScopeLocal<'scope, SymbolData>;

/// A BigInt and what the heap counts for its digits.
#[derive(Debug, Collect)]
#[collect(require_static)]
pub struct BigIntData(pub num_bigint::BigInt, #[expect(dead_code, reason = "held for what dropping it gives back")] pub(crate) Option<crate::ExternalCharge>);

pub type JsBigInt<'scope> = ScopeLocal<'scope, BigIntData>;

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct RegExpData<'scope> {
    pub source: JsString<'scope>,
    pub flags: JsString<'scope>,
    pub compiled: ScopeLocal<'scope, crate::Static<Box<dyn core::any::Any + Send + Sync>>>,
    /// The realm whose `RegExp` made it; none for an instance of a subclass, which has no legacy features.
    pub legacy: Option<u32>,
}
