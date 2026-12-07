extern crate alloc;
extern crate self as j8bytecode;

mod asm;
mod code;
mod function;
mod insn;
mod isa;
mod v8;
mod wasm_module;

pub use asm::{Asm, AsmError};
pub use insn::{Arg, Ext, FeedbackKind, Fmt, Insn, InsnError, OpSpec, Tier, Tiers};
pub use isa::Op;
pub use code::{Code, Function, Kind, KindMap, Unit};
pub use v8::{FunctionKind, Intrinsic, NativeContextIndex, Runtime, ScopeType, VariableMode};
pub use function::{ArrayBoilerplate, CatchPrediction, ClassBoilerplate, ClassMember, Constant, Context, ContextVariable, EvalDeclaration, VariableRole, ContinuationToken, CreateArrayLiteralFlags, CreateClosureFlags, CreateObjectLiteralFlags, DebugTable, GlobalDeclaration, HandlerEntry, WasmMemArg, LiteralFlags, LiteralValue, LocalVariable, MemberKind, ObjectBoilerplate, ScopeInfo, SourcePosition, StoreLookupSlotFlags, TemplateObject, TypeOfLiteral};
pub use wasm_module::{WasmData, WasmElement, WasmExport, WasmExternKind, WasmFuncType, WasmFunction, WasmGlobal, WasmGlobalType, WasmHeapType, WasmImport, WasmImportKind, WasmLimits, WasmMemoryType, WasmModule, WasmRefType, WasmSegmentMode, WasmTable, WasmTableType, WasmValType, WasmCatch, WasmCatchKind, WasmCompositeType, WasmFieldType, WasmHandler, WasmStorageType, WasmSubType, WasmCustom};
