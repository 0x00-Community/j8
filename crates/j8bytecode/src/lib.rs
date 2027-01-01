extern crate alloc;

mod codec;
mod function;
mod v8;
mod wasm;
mod wasm_module;

pub use codec::{BytecodeError, Decoded, Decoder, Encoder, Opcode, OperandScale, OperandSize, OperandValue, Operands};
pub use function::{
    ArrayBoilerplate, BytecodeArray, CatchPrediction, ClassBoilerplate, ClassMember, Constant, Context, ContextVariable, ContinuationToken, CreateArrayLiteralFlags, CreateClosureFlags,
    CreateObjectLiteralFlags, DebugTable, EvalDeclaration, GlobalDeclaration, HandlerEntry, LiteralFlags, LiteralValue, LocalVariable, MemberKind, Module, ObjectBoilerplate, ScopeInfo,
    SharedFunction, SourcePosition, StoreLookupSlotFlags, TemplateObject, TypeOfLiteral, VariableRole,
};
pub use v8::{Bytecode, FeedbackSlotKind, FunctionKind, ImplicitRegisterUse, Intrinsic, NativeContextIndex, OperandType, OperandTypeInfo, Register, Runtime, ScopeType, VariableMode};
pub use wasm::{WasmBytecode, WasmOperandType};
pub use wasm_module::{
    WasmCatch, WasmCatchKind, WasmCompositeType, WasmCustom, WasmData, WasmElement, WasmExport, WasmExternKind, WasmFieldType, WasmFuncType, WasmFunction, WasmGlobal, WasmGlobalType, WasmHandler,
    WasmHeapType, WasmImport, WasmImportKind, WasmLimits, WasmMemoryType, WasmModule, WasmRefType, WasmReferences, WasmSegmentMode, WasmStorageType, WasmSubType, WasmTable, WasmTableType,
    WasmValType,
};
