use crate::{JsStr, Mutation, Object, ObjectKind, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Lazy {
    FunctionName,
    BoundName,
}

impl Lazy {
    const ALL: [Self; 2] = [Self::FunctionName, Self::BoundName];

    pub fn possible(name: &str) -> bool {
        Self::ALL.iter().any(|k| k.key() == name)
    }

    const fn key(self) -> &'static str {
        match self {
            Self::FunctionName | Self::BoundName => "name",
        }
    }

    pub fn resolve<'scope>(self, holder: &Object<'scope>, mc: &Mutation<'scope>) -> Value<'scope> {
        match self {
            Self::FunctionName => holder.closure().and_then(|c| c.code).map(|c| unsafe { c.info() }).map(|info| Value::String(JsStr::named_by(mc, &info.name))),
            Self::BoundName => match &holder.borrow().kind {
                ObjectKind::Bound(b) => Some(Value::String(b.name.text(mc))),
                _ => None,
            },
        }
        .unwrap_or_default()
    }
}

impl From<Lazy> for u64 {
    fn from(l: Lazy) -> Self {
        l as Self
    }
}

impl TryFrom<u64> for Lazy {
    type Error = u64;

    fn try_from(n: u64) -> Result<Self, u64> {
        usize::try_from(n).ok().and_then(|i| Self::ALL.get(i)).copied().ok_or(n)
    }
}
