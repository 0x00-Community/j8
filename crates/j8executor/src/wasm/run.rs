use alloc::vec::Vec;

use j8bytecode::WasmBytecode;

use super::code::{Inst, Op};
use super::entity::WasmInstance;
use super::gc::Objects;
use super::jit::WasmJit;
use super::{Activation, WasmScalar, WasmStore, WasmTrap, simd};

impl<'scope> WasmStore<'_, 'scope> {
    /// Runs the last of `frames` and what it calls until there are none, or one has an exception: that is for [`WasmStore::catch`], and the frames are
    /// those that were under way.
    ///
    /// What the loop uses most it keeps in its own variables: the place, the registers and the memory of the frame. They are made again when another frame
    /// runs, and after what may move the stack or the memory. Only then, and when something may throw, does the frame know its place.
    #[expect(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the interpreter loop: one arm per instruction, with WebAssembly's wrapping and bit-level numeric semantics"
    )]
    pub(super) fn run(&mut self, frames: &mut Vec<Activation<'scope>>) -> Result<(), WasmTrap> {
        let tiered = self.tier.is_some();
        'frames: while let Some(f) = frames.last() {
            let (instance, code, fp) = (f.instance, f.code, f.fp);
            let insts = code.insts.as_ptr();
            let registers = self.stack[fp..fp + code.registers as usize].as_mut_ptr();
            let (memory, mut size) = Self::near(instance);
            // SAFETY: a frame is at 0, at a place its code goes to, or after an instruction, and the last instruction of a function goes nowhere:
            // `place` stays among the instructions. So do the places that `Code` lets them name.
            let mut place = unsafe { insts.add(f.pc) };

            // SAFETY of both: `Code` lets an instruction name only registers of the frame, whose room `registers` was taken from above.
            macro_rules! r {
                ($i:expr) => {
                    unsafe { *registers.add($i as usize) }
                };
            }
            macro_rules! set {
                ($i:expr, $v:expr) => {{
                    let v = $v;
                    unsafe { *registers.add($i as usize) = v }
                }};
            }
            macro_rules! pause {
                () => {
                    if let Some(f) = frames.last_mut() {
                        // SAFETY: both are places of the same instructions.
                        f.pc = unsafe { place.offset_from(insts) } as usize;
                    }
                };
            }
            macro_rules! go {
                ($to:expr) => {{
                    let (from, to) = (place, $to as usize);
                    place = unsafe { insts.add(to) };
                    if place < from {
                        if tiered {
                            pause!();
                            self.tick()?;
                            WasmJit::osr(self, frames)?;
                            continue 'frames;
                        }
                        self.tick()?;
                    }
                }};
            }
            macro_rules! scalar {
                ($op:ident, $x:expr, $y:expr) => {
                    WasmScalar::eval(WasmBytecode::$op, $x, $y)?.unwrap_or_default()
                };
            }
            // The bytes an access is to. SAFETY: they are checked to be among those of the memory, which only another agent can have grown since: then they are where
            // they were.
            macro_rules! at {
                ($address:expr, $offset:expr, $t:ty) => {{
                    let at = u64::from($address as u32) + u64::from($offset);
                    if at + size_of::<$t>() as u64 > size {
                        size = Self::near(instance).1;
                        if at + size_of::<$t>() as u64 > size {
                            return Err(WasmTrap::OutOfBoundsMemory);
                        }
                    }
                    memory.wrapping_add(at as usize).cast::<[u8; size_of::<$t>()]>()
                }};
            }

            loop {
                let i: &Inst = unsafe { &*place };
                place = unsafe { place.add(1) };
                macro_rules! num {
                    ($op:ident) => {
                        set!(i.a, scalar!($op, r!(i.b), r!(i.c)))
                    };
                }
                macro_rules! word {
                    ($op:ident) => {{
                        set!(i.a, scalar!($op, r!(i.b), Self::widened(i.c)));
                        place = unsafe { place.add(1) };
                    }};
                }
                macro_rules! go_if {
                    ($taken:expr) => {
                        if $taken {
                            go!(i.c);
                        } else {
                            place = unsafe { place.add(usize::from(i.d)) };
                        }
                    };
                }
                macro_rules! load {
                    ($t:ty, |$v:ident| $wide:expr) => {{
                        let from = at!(r!(i.b), i.c, $t);
                        let $v = <$t>::from_le_bytes(unsafe { from.read() });
                        set!(i.a, $wide);
                    }};
                }
                macro_rules! store {
                    ($t:ty) => {{
                        let (v, to) = (r!(i.b) as $t, at!(r!(i.a), i.c, $t));
                        unsafe { to.write(v.to_le_bytes()) }
                    }};
                }
                match i.op {
                    Op::Invalid => return Err(WasmTrap::Unsupported),
                    Op::Stop => return Ok(()),
                    Op::Rare => {
                        pause!();
                        self.rare(frames, i.a as usize)?;
                        continue 'frames;
                    }
                    Op::CallIndirect => {
                        pause!();
                        let o = code.rare[i.a as usize].operands;
                        let table = instance.table(o[1]);
                        let element = table.cells().get(usize::try_from(table.index(r!(o[2]))).unwrap_or(usize::MAX)).ok_or(WasmTrap::UndefinedElement)?.get();
                        let callee = self.callee(instance, o[0], element)?;
                        self.call_function(frames, callee, fp + o[3] as usize)?;
                        continue 'frames;
                    }
                    Op::Call => {
                        pause!();
                        self.call_function(frames, instance.func(i.a as usize), fp + i.b as usize)?;
                        continue 'frames;
                    }
                    Op::Vector => simd::Vector { store: self, fp, instance }.run(&code.rare[i.a as usize], &code.bits)?,
                    Op::Object => Objects { store: self, fp, instance }.run(&code.rare[i.a as usize])?,
                    Op::Jump => go!(i.c),
                    Op::JumpIfZero => go_if!(r!(i.a) as u32 == 0),
                    Op::JumpIfNonZero => go_if!(r!(i.a) as u32 != 0),
                    Op::BrTable => {
                        let table = &code.tables[i.c as usize];
                        go!(table[(r!(i.a) as u32 as usize).min(table.len() - 1)]);
                    }
                    Op::Return => {
                        let n = i.b as usize;
                        if n == 1 && !code.vector {
                            set!(0, r!(i.a));
                        } else {
                            self.copy(fp + i.a as usize, fp, n);
                        }
                        frames.pop();
                        continue 'frames;
                    }
                    Op::Mov => set!(i.a, r!(i.b)),
                    Op::Movs => {
                        set!(i.a, r!(i.b));
                        set!(i.d, r!(i.c));
                        place = unsafe { place.add(1) };
                    }
                    Op::MovWide => {
                        set!(i.a, r!(i.b));
                        self.vstack[fp + i.a as usize] = self.vstack[fp + i.b as usize];
                    }
                    Op::Select => set!(i.a, if r!(i.d) as u32 == 0 { r!(i.c) } else { r!(i.b) }),
                    Op::Word => set!(i.a, u64::from(i.c)),
                    Op::Signed => set!(i.a, Self::widened(i.c)),
                    Op::Constant => set!(i.a, code.bits[i.c as usize]),
                    Op::GlobalGet => set!(i.a, instance.global(i.c as usize).value.get()),
                    Op::GlobalSet => instance.global(i.c as usize).value.set(r!(i.a)),
                    Op::I32LoadMem => load!(u32, |v| u64::from(v)),
                    Op::I32LoadMem8S => load!(i8, |v| u64::from(i32::from(v) as u32)),
                    Op::I32LoadMem8U => load!(u8, |v| u64::from(v)),
                    Op::I32LoadMem16S => load!(i16, |v| u64::from(i32::from(v) as u32)),
                    Op::I32LoadMem16U => load!(u16, |v| u64::from(v)),
                    Op::I64LoadMem => load!(u64, |v| v),
                    Op::I64LoadMem8S => load!(i8, |v| i64::from(v) as u64),
                    Op::I64LoadMem16S => load!(i16, |v| i64::from(v) as u64),
                    Op::I64LoadMem32S => load!(i32, |v| i64::from(v) as u64),
                    Op::StoreMem8 => store!(u8),
                    Op::StoreMem16 => store!(u16),
                    Op::StoreMem32 => store!(u32),
                    Op::StoreMem64 => store!(u64),
                    Op::AddShifted => {
                        set!(i.a, u64::from((r!(i.b) as u32).wrapping_add((r!(i.c) as u32) << i.d)));
                        place = unsafe { place.add(2) };
                    }
                    Op::AddWordIf => {
                        let v = (r!(i.a) as u32).wrapping_add(i.b);
                        set!(i.a, u64::from(v));
                        go_if!(v != 0);
                    }
                    Op::LoadThrough => {
                        let first = at!(r!(i.b), i.d, u32);
                        let second = at!(u32::from_le_bytes(unsafe { first.read() }), i.c, u32);
                        set!(i.a, u64::from(u32::from_le_bytes(unsafe { second.read() })));
                        place = unsafe { place.add(1) };
                    }
                    Op::StoreWord => {
                        let to = at!(r!(i.a), i.c, u32);
                        unsafe { to.write(i.b.to_le_bytes()) };
                        place = unsafe { place.add(1) };
                    }
                    Op::IfI32AndWord => go_if!(r!(i.a) as u32 & i.b != 0),
                    Op::IfNotI32AndWord => go_if!(r!(i.a) as u32 & i.b == 0),
                    Op::RefIsNull => num!(RefIsNull),
                    Op::RefAsNonNull => num!(RefAsNonNull),
                    Op::RefEq => num!(RefEq),
                    Op::I32Add => num!(I32Add),
                    Op::I32Sub => num!(I32Sub),
                    Op::I32Mul => num!(I32Mul),
                    Op::I32DivS => num!(I32DivS),
                    Op::I32DivU => num!(I32DivU),
                    Op::I32RemU => num!(I32RemU),
                    Op::I32RemS => num!(I32RemS),
                    Op::I32And => num!(I32And),
                    Op::I32Ior => num!(I32Ior),
                    Op::I32Xor => num!(I32Xor),
                    Op::I32Shl => num!(I32Shl),
                    Op::I32ShrS => num!(I32ShrS),
                    Op::I32ShrU => num!(I32ShrU),
                    Op::I32Rol => num!(I32Rol),
                    Op::I32Ror => num!(I32Ror),
                    Op::I32Clz => num!(I32Clz),
                    Op::I32Ctz => num!(I32Ctz),
                    Op::I32Popcnt => num!(I32Popcnt),
                    Op::I32Eqz => num!(I32Eqz),
                    Op::I32Eq => num!(I32Eq),
                    Op::I32Ne => num!(I32Ne),
                    Op::I32LtS => num!(I32LtS),
                    Op::I32LtU => num!(I32LtU),
                    Op::I32GtS => num!(I32GtS),
                    Op::I32GtU => num!(I32GtU),
                    Op::I32LeS => num!(I32LeS),
                    Op::I32LeU => num!(I32LeU),
                    Op::I32GeS => num!(I32GeS),
                    Op::I32GeU => num!(I32GeU),
                    Op::I64Add => num!(I64Add),
                    Op::I64Sub => num!(I64Sub),
                    Op::I64Mul => num!(I64Mul),
                    Op::I64DivS => num!(I64DivS),
                    Op::I64DivU => num!(I64DivU),
                    Op::I64RemU => num!(I64RemU),
                    Op::I64RemS => num!(I64RemS),
                    Op::I64And => num!(I64And),
                    Op::I64Ior => num!(I64Ior),
                    Op::I64Xor => num!(I64Xor),
                    Op::I64Shl => num!(I64Shl),
                    Op::I64ShrS => num!(I64ShrS),
                    Op::I64ShrU => num!(I64ShrU),
                    Op::I64Rol => num!(I64Rol),
                    Op::I64Ror => num!(I64Ror),
                    Op::I64Clz => num!(I64Clz),
                    Op::I64Ctz => num!(I64Ctz),
                    Op::I64Popcnt => num!(I64Popcnt),
                    Op::I64Eqz => num!(I64Eqz),
                    Op::I64Eq => num!(I64Eq),
                    Op::I64Ne => num!(I64Ne),
                    Op::I64LtS => num!(I64LtS),
                    Op::I64LtU => num!(I64LtU),
                    Op::I64GtS => num!(I64GtS),
                    Op::I64GtU => num!(I64GtU),
                    Op::I64LeS => num!(I64LeS),
                    Op::I64LeU => num!(I64LeU),
                    Op::I64GeS => num!(I64GeS),
                    Op::I64GeU => num!(I64GeU),
                    Op::F32Eq => num!(F32Eq),
                    Op::F32Ne => num!(F32Ne),
                    Op::F32Lt => num!(F32Lt),
                    Op::F32Gt => num!(F32Gt),
                    Op::F32Le => num!(F32Le),
                    Op::F32Ge => num!(F32Ge),
                    Op::F64Eq => num!(F64Eq),
                    Op::F64Ne => num!(F64Ne),
                    Op::F64Lt => num!(F64Lt),
                    Op::F64Gt => num!(F64Gt),
                    Op::F64Le => num!(F64Le),
                    Op::F64Ge => num!(F64Ge),
                    Op::F32Abs => num!(F32Abs),
                    Op::F32Neg => num!(F32Neg),
                    Op::F32Ceil => num!(F32Ceil),
                    Op::F32Floor => num!(F32Floor),
                    Op::F32Trunc => num!(F32Trunc),
                    Op::F32NearestInt => num!(F32NearestInt),
                    Op::F32Sqrt => num!(F32Sqrt),
                    Op::F32Add => num!(F32Add),
                    Op::F32Sub => num!(F32Sub),
                    Op::F32Mul => num!(F32Mul),
                    Op::F32Div => num!(F32Div),
                    Op::F32Min => num!(F32Min),
                    Op::F32Max => num!(F32Max),
                    Op::F32CopySign => num!(F32CopySign),
                    Op::F64Abs => num!(F64Abs),
                    Op::F64Neg => num!(F64Neg),
                    Op::F64Ceil => num!(F64Ceil),
                    Op::F64Floor => num!(F64Floor),
                    Op::F64Trunc => num!(F64Trunc),
                    Op::F64NearestInt => num!(F64NearestInt),
                    Op::F64Sqrt => num!(F64Sqrt),
                    Op::F64Add => num!(F64Add),
                    Op::F64Sub => num!(F64Sub),
                    Op::F64Mul => num!(F64Mul),
                    Op::F64Div => num!(F64Div),
                    Op::F64Min => num!(F64Min),
                    Op::F64Max => num!(F64Max),
                    Op::F64CopySign => num!(F64CopySign),
                    Op::I32ConvertI64 => num!(I32ConvertI64),
                    Op::I32SConvertF32 => num!(I32SConvertF32),
                    Op::I32UConvertF32 => num!(I32UConvertF32),
                    Op::I32SConvertF64 => num!(I32SConvertF64),
                    Op::I32UConvertF64 => num!(I32UConvertF64),
                    Op::I64SConvertF32 => num!(I64SConvertF32),
                    Op::I64UConvertF32 => num!(I64UConvertF32),
                    Op::I64SConvertF64 => num!(I64SConvertF64),
                    Op::I64UConvertF64 => num!(I64UConvertF64),
                    Op::I32SConvertSatF32 => num!(I32SConvertSatF32),
                    Op::I32UConvertSatF32 => num!(I32UConvertSatF32),
                    Op::I32SConvertSatF64 => num!(I32SConvertSatF64),
                    Op::I32UConvertSatF64 => num!(I32UConvertSatF64),
                    Op::I64SConvertSatF32 => num!(I64SConvertSatF32),
                    Op::I64UConvertSatF32 => num!(I64UConvertSatF32),
                    Op::I64SConvertSatF64 => num!(I64SConvertSatF64),
                    Op::I64UConvertSatF64 => num!(I64UConvertSatF64),
                    Op::I64SConvertI32 => num!(I64SConvertI32),
                    Op::I64UConvertI32 => num!(I64UConvertI32),
                    Op::F32SConvertI32 => num!(F32SConvertI32),
                    Op::F32UConvertI32 => num!(F32UConvertI32),
                    Op::F32SConvertI64 => num!(F32SConvertI64),
                    Op::F32UConvertI64 => num!(F32UConvertI64),
                    Op::F32ConvertF64 => num!(F32ConvertF64),
                    Op::F64SConvertI32 => num!(F64SConvertI32),
                    Op::F64UConvertI32 => num!(F64UConvertI32),
                    Op::F64SConvertI64 => num!(F64SConvertI64),
                    Op::F64UConvertI64 => num!(F64UConvertI64),
                    Op::F64ConvertF32 => num!(F64ConvertF32),
                    Op::I32ReinterpretF32 => num!(I32ReinterpretF32),
                    Op::F32ReinterpretI32 => num!(F32ReinterpretI32),
                    Op::I64ReinterpretF64 => num!(I64ReinterpretF64),
                    Op::F64ReinterpretI64 => num!(F64ReinterpretI64),
                    Op::I32SExtendI8 => num!(I32SExtendI8),
                    Op::I32SExtendI16 => num!(I32SExtendI16),
                    Op::I64SExtendI8 => num!(I64SExtendI8),
                    Op::I64SExtendI16 => num!(I64SExtendI16),
                    Op::I64SExtendI32 => num!(I64SExtendI32),
                    Op::I32AddWord => word!(I32Add),
                    Op::I32AndWord => word!(I32And),
                    Op::I32IorWord => word!(I32Ior),
                    Op::I32XorWord => word!(I32Xor),
                    Op::I32ShlWord => word!(I32Shl),
                    Op::I32ShrSWord => word!(I32ShrS),
                    Op::I32ShrUWord => word!(I32ShrU),
                    Op::I32MulWord => word!(I32Mul),
                    Op::I32RolWord => word!(I32Rol),
                    Op::I32RorWord => word!(I32Ror),
                    Op::I64AddWord => word!(I64Add),
                    Op::I64AndWord => word!(I64And),
                    Op::I64IorWord => word!(I64Ior),
                    Op::I64XorWord => word!(I64Xor),
                    Op::I64ShlWord => word!(I64Shl),
                    Op::I64ShrSWord => word!(I64ShrS),
                    Op::I64ShrUWord => word!(I64ShrU),
                    Op::I64MulWord => word!(I64Mul),
                    Op::I64RolWord => word!(I64Rol),
                    Op::I64RorWord => word!(I64Ror),
                    Op::IfI32Eq => go_if!(0 != scalar!(I32Eq, r!(i.a), r!(i.b))),
                    Op::IfI32EqWord => go_if!(0 != scalar!(I32Eq, r!(i.a), Self::widened(i.b))),
                    Op::IfI32Ne => go_if!(0 != scalar!(I32Ne, r!(i.a), r!(i.b))),
                    Op::IfI32NeWord => go_if!(0 != scalar!(I32Ne, r!(i.a), Self::widened(i.b))),
                    Op::IfI32LtS => go_if!(0 != scalar!(I32LtS, r!(i.a), r!(i.b))),
                    Op::IfI32LtSWord => go_if!(0 != scalar!(I32LtS, r!(i.a), Self::widened(i.b))),
                    Op::IfI32LtU => go_if!(0 != scalar!(I32LtU, r!(i.a), r!(i.b))),
                    Op::IfI32LtUWord => go_if!(0 != scalar!(I32LtU, r!(i.a), Self::widened(i.b))),
                    Op::IfI32GtS => go_if!(0 != scalar!(I32GtS, r!(i.a), r!(i.b))),
                    Op::IfI32GtSWord => go_if!(0 != scalar!(I32GtS, r!(i.a), Self::widened(i.b))),
                    Op::IfI32GtU => go_if!(0 != scalar!(I32GtU, r!(i.a), r!(i.b))),
                    Op::IfI32GtUWord => go_if!(0 != scalar!(I32GtU, r!(i.a), Self::widened(i.b))),
                    Op::IfI32LeS => go_if!(0 != scalar!(I32LeS, r!(i.a), r!(i.b))),
                    Op::IfI32LeSWord => go_if!(0 != scalar!(I32LeS, r!(i.a), Self::widened(i.b))),
                    Op::IfI32LeU => go_if!(0 != scalar!(I32LeU, r!(i.a), r!(i.b))),
                    Op::IfI32LeUWord => go_if!(0 != scalar!(I32LeU, r!(i.a), Self::widened(i.b))),
                    Op::IfI32GeS => go_if!(0 != scalar!(I32GeS, r!(i.a), r!(i.b))),
                    Op::IfI32GeSWord => go_if!(0 != scalar!(I32GeS, r!(i.a), Self::widened(i.b))),
                    Op::IfI32GeU => go_if!(0 != scalar!(I32GeU, r!(i.a), r!(i.b))),
                    Op::IfI32GeUWord => go_if!(0 != scalar!(I32GeU, r!(i.a), Self::widened(i.b))),
                    Op::IfI64Eq => go_if!(0 != scalar!(I64Eq, r!(i.a), r!(i.b))),
                    Op::IfI64EqWord => go_if!(0 != scalar!(I64Eq, r!(i.a), Self::widened(i.b))),
                    Op::IfI64Ne => go_if!(0 != scalar!(I64Ne, r!(i.a), r!(i.b))),
                    Op::IfI64NeWord => go_if!(0 != scalar!(I64Ne, r!(i.a), Self::widened(i.b))),
                    Op::IfI64LtS => go_if!(0 != scalar!(I64LtS, r!(i.a), r!(i.b))),
                    Op::IfI64LtSWord => go_if!(0 != scalar!(I64LtS, r!(i.a), Self::widened(i.b))),
                    Op::IfI64LtU => go_if!(0 != scalar!(I64LtU, r!(i.a), r!(i.b))),
                    Op::IfI64LtUWord => go_if!(0 != scalar!(I64LtU, r!(i.a), Self::widened(i.b))),
                    Op::IfI64GtS => go_if!(0 != scalar!(I64GtS, r!(i.a), r!(i.b))),
                    Op::IfI64GtSWord => go_if!(0 != scalar!(I64GtS, r!(i.a), Self::widened(i.b))),
                    Op::IfI64GtU => go_if!(0 != scalar!(I64GtU, r!(i.a), r!(i.b))),
                    Op::IfI64GtUWord => go_if!(0 != scalar!(I64GtU, r!(i.a), Self::widened(i.b))),
                    Op::IfI64LeS => go_if!(0 != scalar!(I64LeS, r!(i.a), r!(i.b))),
                    Op::IfI64LeSWord => go_if!(0 != scalar!(I64LeS, r!(i.a), Self::widened(i.b))),
                    Op::IfI64LeU => go_if!(0 != scalar!(I64LeU, r!(i.a), r!(i.b))),
                    Op::IfI64LeUWord => go_if!(0 != scalar!(I64LeU, r!(i.a), Self::widened(i.b))),
                    Op::IfI64GeS => go_if!(0 != scalar!(I64GeS, r!(i.a), r!(i.b))),
                    Op::IfI64GeSWord => go_if!(0 != scalar!(I64GeS, r!(i.a), Self::widened(i.b))),
                    Op::IfI64GeU => go_if!(0 != scalar!(I64GeU, r!(i.a), r!(i.b))),
                    Op::IfI64GeUWord => go_if!(0 != scalar!(I64GeU, r!(i.a), Self::widened(i.b))),
                }
            }
        }
        Ok(())
    }

    /// The constant of an instruction, with its sign
    fn widened(constant: u32) -> u64 {
        i64::from(constant.cast_signed()).cast_unsigned()
    }

    /// The bytes of memory 0 and how many there are
    fn near(instance: &WasmInstance<'scope>) -> (*mut u8, u64) {
        instance.memories.first().and_then(j8framework::GcSlot::get).map_or((core::ptr::null_mut(), 0), |m| {
            let bytes = m.get().data();
            (bytes.as_mut_ptr(), bytes.len() as u64)
        })
    }
}
