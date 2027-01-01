use core::sync::atomic::{Ordering, fence};
use core::time::Duration;

use j8bytecode::{WasmAtomic, WasmAtomicOp as Op};
use j8framework::{SharedMemory, WaitResult};

use super::entity::WasmInstance;
use super::{WasmStore, WasmTrap};

/// The threads proposal's operators. On a memory that belongs to one agent each is a plain access that checks its alignment.
pub struct Atomic<'a, 'b, 'scope> {
    pub store: &'a mut WasmStore<'b, 'scope>,
    /// The address, the operands after it; the result goes to the address's place.
    pub base: usize,
    pub instance: &'scope WasmInstance<'scope>,
}

impl Atomic<'_, '_, '_> {
    fn operand(&self, i: usize) -> u64 {
        self.store.stack[self.base + i]
    }

    /// What an operator that always writes makes of the old number.
    fn updated(op: Op, old: u64, with: u64) -> Option<u64> {
        Some(match op {
            Op::Add => old.wrapping_add(with),
            Op::Sub => old.wrapping_sub(with),
            Op::And => old & with,
            Op::Or => old | with,
            Op::Xor => old ^ with,
            Op::Exchange | Op::Store => with,
            _ => return None,
        })
    }

    fn narrowed(v: u64, size: usize) -> u64 {
        if size < size_of::<u64>() { v & ((1 << (size * 8)) - 1) } else { v }
    }

    pub fn run(mut self, WasmAtomic { op, size, memory, offset }: WasmAtomic) -> Result<(), WasmTrap> {
        if op == Op::Fence {
            fence(Ordering::SeqCst);
            return Ok(());
        }
        let size = usize::from(size);
        let m = self.instance.memory(memory as usize);
        let at = m.address(self.operand(0), offset, size)?;
        if !at.is_multiple_of(size) {
            return Err(WasmTrap::UnalignedAtomic);
        }
        let result = match m.shared() {
            Some(shared) => self.run_shared(op, shared, at, size)?,
            None => self.run_own(op, &mut m.data()[at..at + size])?,
        };
        if op != Op::Store {
            self.store.stack[self.base] = result;
        }
        Ok(())
    }

    fn run_own(&self, op: Op, cell: &mut [u8]) -> Result<u64, WasmTrap> {
        let size = cell.len();
        let mut bytes = [0; 8];
        bytes[..size].copy_from_slice(cell);
        let old = u64::from_le_bytes(bytes);
        let new = match op {
            Op::Wait => return Err(WasmTrap::UnsharedWait),
            Op::Notify => return Ok(0),
            Op::Load => None,
            Op::CompareExchange => (old == Self::narrowed(self.operand(1), size)).then(|| self.operand(2)),
            _ => Self::updated(op, old, self.operand(1)),
        };
        if let Some(new) = new {
            cell.copy_from_slice(&new.to_le_bytes()[..size]);
        }
        Ok(old)
    }

    fn run_shared(&mut self, op: Op, memory: &SharedMemory, at: usize, size: usize) -> Result<u64, WasmTrap> {
        Ok(match op {
            Op::Load => memory.update(at, size, |_| None),
            Op::CompareExchange => {
                let (expected, new) = (Self::narrowed(self.operand(1), size), self.operand(2));
                memory.update(at, size, |old| (old == expected).then_some(new))
            }
            Op::Notify => {
                let most = u32::try_from(Self::narrowed(self.operand(1), size)).unwrap_or(u32::MAX);
                u64::try_from(memory.notify(at, usize::try_from(most).unwrap_or(usize::MAX))).unwrap_or(u64::MAX)
            }
            Op::Wait => {
                let (expected, timeout) = (Self::narrowed(self.operand(1), size), self.operand(2).cast_signed());
                let timeout = u64::try_from(timeout).ok().map(Duration::from_nanos);
                match self.store.host.wait(memory, at, size, expected, timeout)? {
                    WaitResult::Ok => 0,
                    WaitResult::NotEqual => 1,
                    WaitResult::TimedOut => 2,
                }
            }
            _ => {
                let with = self.operand(1);
                memory.update(at, size, |old| Self::updated(op, old, with))
            }
        })
    }
}
