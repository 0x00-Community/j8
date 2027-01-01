use j8bytecode::{Decoded, OperandValue, WasmBytecode, WasmBytecode as B};

use super::entity::WasmInstance;
use super::{WasmStore, WasmTrap};

#[derive(Clone, Copy)]
enum Access {
    Load,
    Store,
    /// Writes what the function makes of the old value and the operand, gives the old value
    Update(fn(u64, u64) -> u64),
    CompareExchange,
    Wait,
    Notify,
}

impl Access {
    /// What an operator does to memory, and to how many bytes. `None` for a fence.
    const fn of(b: WasmBytecode) -> Option<(Self, usize)> {
        Some(match b {
            B::I32AtomicAdd8U | B::I64AtomicAdd8U => (Self::Update(u64::wrapping_add), 1),
            B::I32AtomicAdd16U | B::I64AtomicAdd16U => (Self::Update(u64::wrapping_add), 2),
            B::I32AtomicAdd | B::I64AtomicAdd32U => (Self::Update(u64::wrapping_add), 4),
            B::I64AtomicAdd => (Self::Update(u64::wrapping_add), 8),
            B::I32AtomicSub8U | B::I64AtomicSub8U => (Self::Update(u64::wrapping_sub), 1),
            B::I32AtomicSub16U | B::I64AtomicSub16U => (Self::Update(u64::wrapping_sub), 2),
            B::I32AtomicSub | B::I64AtomicSub32U => (Self::Update(u64::wrapping_sub), 4),
            B::I64AtomicSub => (Self::Update(u64::wrapping_sub), 8),
            B::I32AtomicAnd8U | B::I64AtomicAnd8U => (Self::Update(|a, b| a & b), 1),
            B::I32AtomicAnd16U | B::I64AtomicAnd16U => (Self::Update(|a, b| a & b), 2),
            B::I32AtomicAnd | B::I64AtomicAnd32U => (Self::Update(|a, b| a & b), 4),
            B::I64AtomicAnd => (Self::Update(|a, b| a & b), 8),
            B::I32AtomicOr8U | B::I64AtomicOr8U => (Self::Update(|a, b| a | b), 1),
            B::I32AtomicOr16U | B::I64AtomicOr16U => (Self::Update(|a, b| a | b), 2),
            B::I32AtomicOr | B::I64AtomicOr32U => (Self::Update(|a, b| a | b), 4),
            B::I64AtomicOr => (Self::Update(|a, b| a | b), 8),
            B::I32AtomicXor8U | B::I64AtomicXor8U => (Self::Update(|a, b| a ^ b), 1),
            B::I32AtomicXor16U | B::I64AtomicXor16U => (Self::Update(|a, b| a ^ b), 2),
            B::I32AtomicXor | B::I64AtomicXor32U => (Self::Update(|a, b| a ^ b), 4),
            B::I64AtomicXor => (Self::Update(|a, b| a ^ b), 8),
            B::I32AtomicExchange8U | B::I64AtomicExchange8U => (Self::Update(|_, b| b), 1),
            B::I32AtomicExchange16U | B::I64AtomicExchange16U => (Self::Update(|_, b| b), 2),
            B::I32AtomicExchange | B::I64AtomicExchange32U => (Self::Update(|_, b| b), 4),
            B::I64AtomicExchange => (Self::Update(|_, b| b), 8),
            B::I32AtomicCompareExchange8U | B::I64AtomicCompareExchange8U => (Self::CompareExchange, 1),
            B::I32AtomicCompareExchange16U | B::I64AtomicCompareExchange16U => (Self::CompareExchange, 2),
            B::I32AtomicCompareExchange | B::I64AtomicCompareExchange32U => (Self::CompareExchange, 4),
            B::I64AtomicCompareExchange => (Self::CompareExchange, 8),
            B::I32AtomicLoad8U | B::I64AtomicLoad8U => (Self::Load, 1),
            B::I32AtomicLoad16U | B::I64AtomicLoad16U => (Self::Load, 2),
            B::I32AtomicLoad | B::I64AtomicLoad32U => (Self::Load, 4),
            B::I64AtomicLoad => (Self::Load, 8),
            B::I32AtomicStore8U | B::I64AtomicStore8U => (Self::Store, 1),
            B::I32AtomicStore16U | B::I64AtomicStore16U => (Self::Store, 2),
            B::I32AtomicStore | B::I64AtomicStore32U => (Self::Store, 4),
            B::I64AtomicStore => (Self::Store, 8),
            B::I32AtomicWait => (Self::Wait, 4),
            B::I64AtomicWait => (Self::Wait, 8),
            B::AtomicNotify => (Self::Notify, 4),
            _ => return None,
        })
    }
}

/// The threads proposal's operators. A memory belongs to one agent, so each is a plain access that checks its alignment.
pub struct Atomic<'a, 'b, 'scope> {
    pub store: &'a mut WasmStore<'b, 'scope>,
    pub fp: usize,
    pub instance: &'scope WasmInstance<'scope>,
}

impl Atomic<'_, '_, '_> {
    fn register(&mut self, operand: OperandValue) -> &mut u64 {
        &mut self.store.stack[self.fp + usize::try_from(operand).unwrap_or(usize::MAX)]
    }

    pub fn run(mut self, d: &Decoded<WasmBytecode>) -> Result<(), WasmTrap> {
        let Some((access, size)) = Access::of(d.bytecode) else { return Ok(()) };
        let o = d.operands.all();
        let (base, memory, offset) = match access {
            Access::Load => (o[1], o[2], o[3]),
            Access::Store => (o[0], o[2], o[3]),
            Access::Update(_) | Access::Notify => (o[1], o[3], o[4]),
            Access::CompareExchange | Access::Wait => (o[1], o[4], o[5]),
        };
        let m = self.instance.memory(memory);
        let at = m.address(*self.register(base), offset, size)?;
        if !at.is_multiple_of(size) {
            return Err(WasmTrap::UnalignedAtomic);
        }
        let cell = &mut m.data()[at..at + size];
        let mut bytes = [0; 8];
        bytes[..size].copy_from_slice(cell);
        let old = u64::from_le_bytes(bytes);
        let new = match access {
            Access::Load => None,
            Access::Store => Some(*self.register(o[1])),
            Access::Update(f) => Some(f(old, *self.register(o[2]))),
            Access::CompareExchange => (*cell == self.register(o[2]).to_le_bytes()[..size]).then(|| *self.register(o[3])),
            Access::Wait => return Err(WasmTrap::UnsharedWait),
            Access::Notify => {
                *self.register(o[0]) = 0;
                return Ok(());
            }
        };
        if let Some(new) = new {
            cell.copy_from_slice(&new.to_le_bytes()[..size]);
        }
        if !matches!(access, Access::Store) {
            *self.register(o[0]) = old;
        }
        Ok(())
    }
}
