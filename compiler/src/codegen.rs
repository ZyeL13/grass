//! Codegen: Grass IR -> native executable, via Cranelift.
//!
//! Pipeline (three steps, each visible in the code):
//!   1. Lower Grass IR to Cranelift IR and emit an object file (`.o`).
//!   2. Link that object file with the system C compiler (`cc` — gcc on
//!      Linux, clang on Termux) so the result links against the system
//!      libc (glibc on Linux, Bionic on Android) instead of us guessing
//!      which libc the host has.
//!   3. The linked executable is the program. Nothing else is needed
//!      at runtime: no interpreter, no VM, no extra files.
//!
//! WHY Cranelift and not LLVM here: Cranelift is pure Rust (no system
//! library to install on the phone), it supports AArch64, and it
//! compiles fast. LLVM is a later opt-in backend, not a v0 dependency.
//!
//! Values are uniformly 64-bit in generated code: integers are i64,
//! booleans are i64 0/1, strings are pointers to NUL-terminated data,
//! arrays (v0.5) are pointers to a heap block laid out as
//! `[length, elem0, elem1, ...]` (one i64 each, allocated with
//! `malloc`). The IR carries each value's type, so codegen always
//! knows which one it is looking at — it never guesses from the
//! bits. Indexing is bounds-checked: an out-of-range index calls a
//! small helper that prints the index and the array length and exits
//! with code 1, instead of reading arbitrary memory. Arrays are
//! freed by the drops the borrow analysis inserts (v0.6); a failed
//! `malloc` prints `grass: out of memory` and exits with code 1
//! instead of dereferencing NULL (v0.6.1, audit SEC-F2).
//!
//! v0.3 functions: every Grass function is one Cranelift function.
//! Parameters arrive as Cranelift block parameters and are stored
//! into their stack slots at entry; a call is a direct `call` to the
//! callee (recursion works because every function is declared before
//! any of them is defined); `main` is the exported entry point and
//! returns 0.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, AbiParam, Block, BlockArg, FuncRef, InstBuilder, MemFlagsData, Signature, StackSlot, StackSlotData, StackSlotKind, Type, Value};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataDescription, DataId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};

use crate::ir::{IrBinOp, IrExpr, IrInstr, IrModule, IrType};

/// Build the Cranelift ISA (instruction set) for the host machine:
/// x86_64 on this VM, AArch64 on the phone. Nothing here is hardcoded
/// to one CPU — `cranelift_native` asks the machine it runs on.
fn host_isa() -> Result<std::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>, String> {
    // `cranelift_native::builder()` detects the host CPU and returns an
    // ISA builder for it (x86_64 here, AArch64 on the phone). The
    // builder's `finish` then combines that with the shared flags.
    let isa_builder = cranelift_native::builder().map_err(|e| e.to_string())?;
    let mut flag_builder = settings::builder();
    // `is_pic = true`: position-independent code. The system linker
    // produces PIE executables by default on both Linux and Android
    // (Android *requires* PIE), so the object file must be PIC too —
    // otherwise linking fails with a relocation error.
    flag_builder
        .set("is_pic", "true")
        .map_err(|e| e.to_string())?;
    // `opt_level = none`: v0 compiles as fast as possible. The program
    // is small; there is nothing worth optimising yet, and on a phone
    // compile speed matters more than a few saved cycles.
    flag_builder
        .set("opt_level", "none")
        .map_err(|e| e.to_string())?;
    let flags = settings::Flags::new(flag_builder);
    isa_builder.finish(flags).map_err(|e| e.to_string())
}

/// The state codegen needs while emitting one function: the stack
/// slots for variables, the libc functions it calls, and the data
/// objects for string literals. The `FunctionBuilder` and the module
/// are passed to each method instead of living here, so the borrow
/// checker stays happy while the emitter recurses into blocks.
struct Emitter {
    /// Stack slots by variable slot index. Created lazily by `Decl`
    /// and, for function parameters, by `define_param_slot`.
    slots: Vec<StackSlot>,
    /// Every Grass function except the one being emitted, as a
    /// Cranelift reference in the current function. Built fresh for
    /// each function, because `declare_func_in_func` is per-function.
    funcs: HashMap<String, FuncRef>,
    puts_ref: FuncRef,
    printf_ref: Option<FuncRef>,
    /// libc `malloc`, when the program builds an array (v0.5).
    malloc_ref: Option<FuncRef>,
    /// libc `free`, when the program drops an array (v0.6).
    free_ref: Option<FuncRef>,
    /// libc `strlen`, when the program measures a string (v0.5).
    strlen_ref: Option<FuncRef>,
    /// libc `putchar`, when the program prints an array (v0.5).
    putchar_ref: Option<FuncRef>,
    /// The bounds-error helper, when the program indexes (v0.5).
    bounds_ref: Option<FuncRef>,
    /// The out-of-memory helper, when the program builds an array.
    oom_ref: Option<FuncRef>,
    /// libc `memcpy`, when a policy clone copies an array (v0.7).
    memcpy_ref: Option<FuncRef>,
    /// Data objects for every string literal, by content — including
    /// the helper strings "%lld\n", "true" and "false" when they are
    /// needed. Sharing one object per distinct string keeps the
    /// lookup order-independent.
    strings: HashMap<String, DataId>,
    pointer_ty: Type,
    /// Enclosing loops as (exit, header) blocks for break/continue.
    loops: Vec<(Block, Block)>,
}

impl Emitter {

    /// Deep-clone an array block: copy the block, then recursively
    /// clone every element that is itself an array (type depth is
    /// finite, so the recursion is in the compiler, the loop is in
    /// the generated code).
    fn emit_deep_clone(&mut self, builder: &mut FunctionBuilder, src: Value, ty: &IrType) -> Value {
        let len = builder.ins().load(types::I64, MemFlagsData::new(), src, 0);
        let words = builder.ins().iadd_imm_s(len, 1);
        let size = builder.ins().imul_imm_s(words, 8);
        let call = builder
            .ins()
            .call(self.malloc_ref.expect("malloc declared"), &[size]);
        let dst = builder.inst_results(call)[0];
        let null = builder.ins().icmp_imm_s(IntCC::Equal, dst, 0);
        let oom_block = builder.create_block();
        let ok_block = builder.create_block();
        builder.ins().brif(null, oom_block, &[], ok_block, &[]);
        builder.switch_to_block(oom_block);
        builder.seal_block(oom_block);
        builder
            .ins()
            .call(self.oom_ref.expect("oom helper declared"), &[]);
        builder.ins().jump(ok_block, &[]);
        builder.switch_to_block(ok_block);
        builder.seal_block(ok_block);
        builder.ins().call(
            self.memcpy_ref.expect("memcpy declared"),
            &[dst, src, size],
        );
        if let IrType::Array(elem) = ty {
            if matches!(&**elem, IrType::Array(_)) {
                // for i in 1..=len: dst[i] = deep_clone(dst[i])
                let header = builder.create_block();
                builder.append_block_param(header, types::I64);
                let body = builder.create_block();
                builder.append_block_param(body, types::I64);
                let exit = builder.create_block();
                let one = builder.ins().iconst(types::I64, 1);
                builder.ins().jump(header, &[BlockArg::Value(one)]);
                builder.switch_to_block(header);
                let i = builder.block_params(header)[0];
                let cond = builder.ins().icmp(IntCC::SignedLessThanOrEqual, i, len);
                builder.ins().brif(cond, body, &[BlockArg::Value(i)], exit, &[]);
                builder.switch_to_block(body);
                let i = builder.block_params(body)[0];
                let offset = builder.ins().imul_imm_s(i, 8);
                let addr = builder.ins().iadd(dst, offset);
                let elem_ptr = builder.ins().load(types::I64, MemFlagsData::new(), addr, 0);
                let cloned = self.emit_deep_clone(builder, elem_ptr, elem);
                // dst/addr may be in earlier blocks; values dominate
                // the body, so re-deriving addr is unnecessary but
                // the store must use the body's i.
                let offset = builder.ins().imul_imm_s(i, 8);
                let addr = builder.ins().iadd(dst, offset);
                builder.ins().store(MemFlagsData::new(), cloned, addr, 0);
                let next = builder.ins().iadd_imm_s(i, 1);
                builder.ins().jump(header, &[BlockArg::Value(next)]);
                builder.seal_block(header);
                builder.seal_block(body);
                builder.switch_to_block(exit);
                builder.seal_block(exit);
            }
        }
        dst
    }

    /// Emit one value. Always returns an i64: integers as-is, booleans
    /// as 0/1 (comparisons are converted with `bint`), strings as a
    /// pointer to their data object.
    fn emit_expr(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        expr: &IrExpr,
    ) -> Value {
        match expr {
            IrExpr::Int(n) => builder.ins().iconst(types::I64, *n),
            IrExpr::Str(s) => {
                let data_id = self.strings[s];
                let local = module.declare_data_in_func(data_id, builder.func);
                builder.ins().symbol_value(self.pointer_ty, local)
            }
            IrExpr::Bool(b) => builder.ins().iconst(types::I64, *b as i64),
            IrExpr::Var { slot, .. } => {
                builder
                    .ins()
                    .stack_load(types::I64, types::I64, self.slots[*slot], 0)
            }
            IrExpr::MoveVar { slot, .. } => {
                // A move (v0.6): take the pointer, null the slot so
                // the variable's drop frees nothing.
                let v = builder
                    .ins()
                    .stack_load(types::I64, types::I64, self.slots[*slot], 0);
                let zero = builder.ins().iconst(types::I64, 0);
                builder
                    .ins()
                    .stack_store(types::I64, zero, self.slots[*slot], 0);
                v
            }
            IrExpr::Neg(inner) => {
                let v = self.emit_expr(builder, module, inner);
                builder.ins().ineg(v)
            }
            IrExpr::Bin {
                op, left, right, ..
            } => {
                // Short-circuit (v0.8): the right side only runs
                // when the left does not decide the answer, so
                // `x != 0 && 10 / x > 1` is safe.
                if matches!(op, IrBinOp::And | IrBinOp::Or) {
                    let l = self.emit_expr(builder, module, left);
                    let l_bool = builder.ins().icmp_imm_s(IntCC::NotEqual, l, 0);
                    let rhs_block = builder.create_block();
                    let merge = builder.create_block();
                    builder.append_block_param(merge, types::I64);
                    let decided = builder
                        .ins()
                        .iconst(types::I64, if matches!(op, IrBinOp::Or) { 1 } else { 0 });
                    if matches!(op, IrBinOp::Or) {
                        builder.ins().brif(
                            l_bool,
                            merge,
                            &[BlockArg::Value(decided)],
                            rhs_block,
                            &[],
                        );
                    } else {
                        builder.ins().brif(
                            l_bool,
                            rhs_block,
                            &[],
                            merge,
                            &[BlockArg::Value(decided)],
                        );
                    }
                    builder.switch_to_block(rhs_block);
                    builder.seal_block(rhs_block);
                    let r = self.emit_expr(builder, module, right);
                    let r_bool = builder.ins().icmp_imm_s(IntCC::NotEqual, r, 0);
                    let r_i64 = self.bool_to_i64(builder, r_bool);
                    builder.ins().jump(merge, &[BlockArg::Value(r_i64)]);
                    builder.switch_to_block(merge);
                    builder.seal_block(merge);
                    return builder.block_params(merge)[0];
                }
                let l = self.emit_expr(builder, module, left);
                let r = self.emit_expr(builder, module, right);
                match op {
                    IrBinOp::Add => builder.ins().iadd(l, r),
                    IrBinOp::Sub => builder.ins().isub(l, r),
                    IrBinOp::Mul => builder.ins().imul(l, r),
                    // Division and remainder by zero trap (the CPU
                    // raises a fault); v0.2 does not check for it.
                    // That is honest, documented behaviour, not a
                    // silent wrong answer — see BUILD-REPORT §12.
                    IrBinOp::Div => builder.ins().sdiv(l, r),
                    IrBinOp::Mod => builder.ins().srem(l, r),
                    IrBinOp::Eq => {
                        let b = builder.ins().icmp(IntCC::Equal, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    IrBinOp::Ne => {
                        let b = builder.ins().icmp(IntCC::NotEqual, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    IrBinOp::Lt => {
                        let b = builder.ins().icmp(IntCC::SignedLessThan, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    IrBinOp::Le => {
                        let b = builder
                            .ins()
                            .icmp(IntCC::SignedLessThanOrEqual, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    IrBinOp::Gt => {
                        let b = builder.ins().icmp(IntCC::SignedGreaterThan, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    IrBinOp::Ge => {
                        let b = builder
                            .ins()
                            .icmp(IntCC::SignedGreaterThanOrEqual, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    IrBinOp::And | IrBinOp::Or => unreachable!("handled above"),
                }
            }
            IrExpr::Call { name, args, .. } => {
                let func_ref = self.funcs[name];
                let arg_vals: Vec<Value> = args
                    .iter()
                    .map(|a| self.emit_expr(builder, module, a))
                    .collect();
                let call = builder.ins().call(func_ref, &arg_vals);
                builder.inst_results(call)[0]
            }
            IrExpr::ArrayLit { elems, .. } => {
                // Elements first (they may call functions), then one
                // malloc for [length, elem0, elem1, ...]. The block
                // is freed by the owner's drop (v0.6). A NULL malloc
                // is a clean out-of-memory exit, never a dereference.
                let values: Vec<Value> = elems
                    .iter()
                    .map(|e| self.emit_expr(builder, module, e))
                    .collect();
                let size = builder
                    .ins()
                    .iconst(types::I64, ((elems.len() + 1) * 8) as i64);
                let call = builder
                    .ins()
                    .call(self.malloc_ref.expect("malloc declared"), &[size]);
                let ptr = builder.inst_results(call)[0];
                let null = builder.ins().icmp_imm_s(IntCC::Equal, ptr, 0);
                let oom_block = builder.create_block();
                let ok_block = builder.create_block();
                builder.ins().brif(null, oom_block, &[], ok_block, &[]);
                builder.switch_to_block(oom_block);
                builder.seal_block(oom_block);
                builder
                    .ins()
                    .call(self.oom_ref.expect("oom helper declared"), &[]);
                builder.ins().jump(ok_block, &[]);
                builder.switch_to_block(ok_block);
                builder.seal_block(ok_block);
                let len_val = builder.ins().iconst(types::I64, elems.len() as i64);
                builder.ins().store(MemFlagsData::new(), len_val, ptr, 0);
                for (i, v) in values.iter().enumerate() {
                    builder
                        .ins()
                        .store(MemFlagsData::new(), *v, ptr, ((i + 1) * 8) as i32);
                }
                ptr
            }
            IrExpr::Clone(inner, ty) => {
                // Deep copy (audit SEC7-3): a shallow block copy at
                // depth >= 3 still points into temporaries that
                // die at statement end. Clone recursively by type.
                let src = self.emit_expr(builder, module, inner);
                self.emit_deep_clone(builder, src, ty)
            }
            IrExpr::CloneFree(inner, ty) => {
                // Audit SEC9-4: the source outer block is an
                // ownerless temporary; free it after cloning or
                // it leaks once per execution.
                let src = self.emit_expr(builder, module, inner);
                let cloned = self.emit_deep_clone(builder, src, ty);
                builder
                    .ins()
                    .call(self.free_ref.expect("free declared"), &[src]);
                cloned
            }
            IrExpr::CloneChain { base, indices, ty } => {
                // Audit SEC9-4: clone the final element, then
                // free every intermediate level block.
                let mut levels = vec![self.emit_expr(builder, module, base)];
                for index in indices {
                    let ptr = *levels.last().expect("base level");
                    let idx = self.emit_expr(builder, module, index);
                    self.emit_bounds_check(builder, ptr, idx);
                    let offset = builder.ins().imul_imm_s(idx, 8);
                    let addr = builder.ins().iadd(ptr, offset);
                    levels.push(builder.ins().load(types::I64, MemFlagsData::new(), addr, 8));
                }
                let src = *levels.last().expect("final level");
                let cloned = self.emit_deep_clone(builder, src, ty);
                for level in levels {
                    builder
                        .ins()
                        .call(self.free_ref.expect("free declared"), &[level]);
                }
                cloned
            }
            IrExpr::Push { array, value, .. } => {
                // Grown copy: malloc one word more, memcpy the old
                // block, append. Exact-size (no capacity header):
                // building by repeated push is O(n^2) copies, stated
                // in the README rather than hidden.
                let src = self.emit_expr(builder, module, array);
                let val = self.emit_expr(builder, module, value);
                let len = builder.ins().load(types::I64, MemFlagsData::new(), src, 0);
                let words = builder.ins().iadd_imm_s(len, 2);
                let size = builder.ins().imul_imm_s(words, 8);
                let call = builder
                    .ins()
                    .call(self.malloc_ref.expect("malloc declared"), &[size]);
                let dst = builder.inst_results(call)[0];
                let null = builder.ins().icmp_imm_s(IntCC::Equal, dst, 0);
                let oom_block = builder.create_block();
                let ok_block = builder.create_block();
                builder.ins().brif(null, oom_block, &[], ok_block, &[]);
                builder.switch_to_block(oom_block);
                builder.seal_block(oom_block);
                builder
                    .ins()
                    .call(self.oom_ref.expect("oom helper declared"), &[]);
                builder.ins().jump(ok_block, &[]);
                builder.switch_to_block(ok_block);
                builder.seal_block(ok_block);
                let old_words = builder.ins().iadd_imm_s(len, 1);
                let old_size = builder.ins().imul_imm_s(old_words, 8);
                builder.ins().call(
                    self.memcpy_ref.expect("memcpy declared"),
                    &[dst, src, old_size],
                );
                let new_len = builder.ins().iadd_imm_s(len, 1);
                builder.ins().store(MemFlagsData::new(), new_len, dst, 0);
                let addr = builder.ins().iadd(dst, old_size);
                builder.ins().store(MemFlagsData::new(), val, addr, 0);
                dst
            }
            IrExpr::Index { array, index, .. } => {
                let ptr = self.emit_expr(builder, module, array);
                let idx = self.emit_expr(builder, module, index);
                self.emit_bounds_check(builder, ptr, idx);
                let offset = builder.ins().imul_imm_s(idx, 8);
                let addr = builder.ins().iadd(ptr, offset);
                builder.ins().load(types::I64, MemFlagsData::new(), addr, 8)
            }
            IrExpr::Len { value, is_string } => {
                let v = self.emit_expr(builder, module, value);
                if *is_string {
                    let call = builder
                        .ins()
                        .call(self.strlen_ref.expect("strlen declared"), &[v]);
                    builder.inst_results(call)[0]
                } else {
                    // The length is the first word of the array block.
                    builder.ins().load(types::I64, MemFlagsData::new(), v, 0)
                }
            }
        }
    }

    /// Emit the runtime bounds check for `ptr[idx]`: if the index is
    /// out of range, call the helper that prints it and exits. The
    /// comparison is unsigned on purpose — a negative index becomes
    /// a huge unsigned number, so one comparison catches both
    /// `idx < 0` and `idx >= len`. Ends in the "ok" block, where the
    /// caller continues.
    fn emit_bounds_check(&mut self, builder: &mut FunctionBuilder, ptr: Value, idx: Value) {
        let len = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 0);
        let bad = builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, idx, len);
        let err_block = builder.create_block();
        let ok_block = builder.create_block();
        builder.ins().brif(bad, err_block, &[], ok_block, &[]);
        builder.switch_to_block(err_block);
        builder.seal_block(err_block);
        builder.ins().call(
            self.bounds_ref.expect("bounds helper declared"),
            &[idx, len],
        );
        // The helper exits the process, so this jump is never taken;
        // it exists because the block needs a terminator.
        builder.ins().jump(ok_block, &[]);
        builder.switch_to_block(ok_block);
        builder.seal_block(ok_block);
    }

    fn emit_putchar(&mut self, builder: &mut FunctionBuilder, ch: i64) {
        let c = builder.ins().iconst(types::I32, ch);
        builder
            .ins()
            .call(self.putchar_ref.expect("putchar declared"), &[c]);
    }

    /// Create every stack slot up front and zero it (v0.6). Slots
    /// used to be created and zeroed by `Decl` as it executed; with
    /// drops, a slot must hold NULL before its first declaration
    /// executes (a drop frees whatever is there, and `free(NULL)`
    /// is a no-op), and a declaration inside a loop must not zero
    /// the previous iteration's pointer before dropping it.
    fn create_slots(&mut self, builder: &mut FunctionBuilder, count: usize) {
        let zero = builder.ins().iconst(types::I64, 0);
        for _ in 0..count {
            let stack_slot = builder
                .create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 0));
            builder
                .ins()
                .stack_store(types::I64, zero, stack_slot, 0);
            self.slots.push(stack_slot);
        }
    }

    /// Store an incoming argument into a parameter's stack slot.
    /// Called once per parameter, before the function body runs.
    fn define_param_slot(
        &mut self,
        builder: &mut FunctionBuilder,
        slot: usize,
        arg: Value,
    ) {
        builder
            .ins()
            .stack_store(types::I64, arg, self.slots[slot], 0);
    }

    /// Convert a boolean Cranelift value to i64 0/1. (Cranelift 0.138
    /// has no `bint` instruction; `select` between 1 and 0 is the
    /// same thing, and keeps every bool uniformly i64 in the
    /// generated code.)
    fn bool_to_i64(&mut self, builder: &mut FunctionBuilder, cond: Value) -> Value {
        let one = builder.ins().iconst(types::I64, 1);
        let zero = builder.ins().iconst(types::I64, 0);
        builder.ins().select(cond, one, zero)
    }

    fn string_ptr(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        text: &str,
    ) -> Value {
        let data_id = self.strings[text];
        let local = module.declare_data_in_func(data_id, builder.func);
        builder.ins().symbol_value(self.pointer_ty, local)
    }

    /// Emit `print(value)` for a value already lowered to a Value.
    fn emit_print(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        value: Value,
        ty: IrType,
    ) {
        match ty {
            IrType::Str => {
                builder.ins().call(self.puts_ref, &[value]);
            }
            IrType::Int => {
                // `printf("%lld\n", value)`. The format string is a
                // data object like any other literal.
                let fmt_ptr = self.string_ptr(builder, module, "%lld\n");
                builder
                    .ins()
                    .call(self.printf_ref.expect("printf declared"), &[fmt_ptr, value]);
            }
            IrType::Bool => {
                // Pick the "true" or "false" string, then puts it.
                // `select` needs a boolean condition, so compare
                // against zero first.
                let cond = builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0);
                let true_ptr = self.string_ptr(builder, module, "true");
                let false_ptr = self.string_ptr(builder, module, "false");
                let ptr = builder.ins().select(cond, true_ptr, false_ptr);
                builder.ins().call(self.puts_ref, &[ptr]);
            }
            IrType::Array(elem) => {
                // `[elem, elem, ...]` plus a newline. The loop
                // counter is a block parameter (SSA), so printing
                // needs no stack slot of its own. Nested arrays and
                // unknown element types are rejected by the
                // typechecker before codegen ever runs.
                let len = builder.ins().load(types::I64, MemFlagsData::new(), value, 0);
                self.emit_putchar(builder, '[' as i64);
                let header = builder.create_block();
                let body = builder.create_block();
                let exit = builder.create_block();
                builder.append_block_param(header, types::I64);
                let zero = builder.ins().iconst(types::I64, 0);
                builder.ins().jump(header, &[BlockArg::Value(zero)]);
                builder.switch_to_block(header);
                let i = builder.block_params(header)[0];
                let cond = builder.ins().icmp(IntCC::SignedLessThan, i, len);
                builder.ins().brif(cond, body, &[], exit, &[]);
                builder.switch_to_block(body);
                builder.seal_block(body);
                // ", " before every element except the first.
                let sep_block = builder.create_block();
                let elem_block = builder.create_block();
                let not_first = builder.ins().icmp_imm_s(IntCC::NotEqual, i, 0);
                builder.ins().brif(not_first, sep_block, &[], elem_block, &[]);
                builder.switch_to_block(sep_block);
                builder.seal_block(sep_block);
                self.emit_putchar(builder, ',' as i64);
                self.emit_putchar(builder, ' ' as i64);
                builder.ins().jump(elem_block, &[]);
                builder.switch_to_block(elem_block);
                builder.seal_block(elem_block);
                let offset = builder.ins().imul_imm_s(i, 8);
                let addr = builder.ins().iadd(value, offset);
                let elem_val = builder.ins().load(types::I64, MemFlagsData::new(), addr, 8);
                self.emit_print_elem(builder, module, elem_val, &elem);
                let next = builder.ins().iadd_imm_s(i, 1);
                builder.ins().jump(header, &[BlockArg::Value(next)]);
                // The header's back-edge predecessor (the jump just
                // emitted) exists now, so it can be sealed.
                builder.seal_block(header);
                builder.switch_to_block(exit);
                builder.seal_block(exit);
                self.emit_putchar(builder, ']' as i64);
                self.emit_putchar(builder, '\n' as i64);
            }
            IrType::Unknown => {
                // Unreachable: the typechecker rejects printing a
                // value of unknown type before codegen ever runs.
                unreachable!("typechecker must reject printing an unknown-typed value")
            }
        }
    }

    /// Print one array element, without a newline.
    fn emit_print_elem(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        value: Value,
        elem_ty: &IrType,
    ) {
        match elem_ty {
            IrType::Int => {
                let fmt_ptr = self.string_ptr(builder, module, "%lld");
                builder
                    .ins()
                    .call(self.printf_ref.expect("printf declared"), &[fmt_ptr, value]);
            }
            IrType::Str => {
                let fmt_ptr = self.string_ptr(builder, module, "%s");
                builder
                    .ins()
                    .call(self.printf_ref.expect("printf declared"), &[fmt_ptr, value]);
            }
            IrType::Bool => {
                let cond = builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0);
                let true_ptr = self.string_ptr(builder, module, "true");
                let false_ptr = self.string_ptr(builder, module, "false");
                let ptr = builder.ins().select(cond, true_ptr, false_ptr);
                let fmt_ptr = self.string_ptr(builder, module, "%s");
                builder
                    .ins()
                    .call(self.printf_ref.expect("printf declared"), &[fmt_ptr, ptr]);
            }
            IrType::Array(_) | IrType::Unknown => {
                unreachable!("typechecker must reject printing nested or unknown-typed arrays")
            }
        }
    }

    /// Emit a list of instructions in the current block.
    fn emit_block(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        instrs: &[IrInstr],
    ) {
        for instr in instrs {
            match instr {
                IrInstr::Decl { .. } => {
                    // Slots are created and zeroed at function entry
                    // (v0.6); a declaration is just the store after it.
                }
                IrInstr::Drop { slot } => {
                    let ptr = builder.ins().stack_load(
                        types::I64,
                        types::I64,
                        self.slots[*slot],
                        0,
                    );
                    builder
                        .ins()
                        .call(self.free_ref.expect("free declared"), &[ptr]);
                }
                IrInstr::DropOld { slot, new_slot } => {
                    let old = builder.ins().stack_load(
                        types::I64,
                        types::I64,
                        self.slots[*slot],
                        0,
                    );
                    let new = builder.ins().stack_load(
                        types::I64,
                        types::I64,
                        self.slots[*new_slot],
                        0,
                    );
                    let different =
                        builder.ins().icmp(IntCC::NotEqual, old, new);
                    let free_block = builder.create_block();
                    let ok_block = builder.create_block();
                    builder.ins().brif(different, free_block, &[], ok_block, &[]);
                    builder.switch_to_block(free_block);
                    builder.seal_block(free_block);
                    builder
                        .ins()
                        .call(self.free_ref.expect("free declared"), &[old]);
                    builder.ins().jump(ok_block, &[]);
                    builder.switch_to_block(ok_block);
                    builder.seal_block(ok_block);
                }
                IrInstr::NullSlot { slot } => {
                    let zero = builder.ins().iconst(types::I64, 0);
                    builder
                        .ins()
                        .stack_store(types::I64, zero, self.slots[*slot], 0);
                }
                IrInstr::NullSlotIf { slot, other } => {
                    let ptr = builder.ins().stack_load(
                        types::I64,
                        types::I64,
                        self.slots[*slot],
                        0,
                    );
                    let holder = builder.ins().stack_load(
                        types::I64,
                        types::I64,
                        self.slots[*other],
                        0,
                    );
                    let same = builder.ins().icmp(IntCC::Equal, ptr, holder);
                    let null_block = builder.create_block();
                    let ok_block = builder.create_block();
                    builder.ins().brif(same, null_block, &[], ok_block, &[]);
                    builder.switch_to_block(null_block);
                    builder.seal_block(null_block);
                    let zero = builder.ins().iconst(types::I64, 0);
                    builder
                        .ins()
                        .stack_store(types::I64, zero, self.slots[*slot], 0);
                    builder.ins().jump(ok_block, &[]);
                    builder.switch_to_block(ok_block);
                    builder.seal_block(ok_block);
                }
                IrInstr::Store { slot, value } => {
                    let v = self.emit_expr(builder, module, value);
                    let stack_slot = self.slots[*slot];
                    builder
                        .ins()
                        .stack_store(types::I64, v, stack_slot, 0);
                }
                IrInstr::IndexAssign { slot, index, value } => {
                    let ptr = builder.ins().stack_load(
                        types::I64,
                        types::I64,
                        self.slots[*slot],
                        0,
                    );
                    let idx = self.emit_expr(builder, module, index);
                    self.emit_bounds_check(builder, ptr, idx);
                    let v = self.emit_expr(builder, module, value);
                    let offset = builder.ins().imul_imm_s(idx, 8);
                    let addr = builder.ins().iadd(ptr, offset);
                    builder.ins().store(MemFlagsData::new(), v, addr, 8);
                }
                IrInstr::Print { value } => {
                    let ty = value.ty();
                    let v = self.emit_expr(builder, module, value);
                    self.emit_print(builder, module, v, ty);
                }
                IrInstr::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    let cond_val = self.emit_expr(builder, module, cond);
                    let then_block = builder.create_block();
                    let else_block = builder.create_block();
                    let merge_block = builder.create_block();
                    // `brif` branches to the then-block when the
                    // condition is non-zero, else to the else-block.
                    // (Cranelift 0.138 has no `brz` instruction.)
                    builder
                        .ins()
                        .brif(cond_val, then_block, &[], else_block, &[]);
                    builder.switch_to_block(then_block);
                    builder.seal_block(then_block);
                    self.emit_block(builder, module, then_body);
                    builder.ins().jump(merge_block, &[]);
                    builder.switch_to_block(else_block);
                    builder.seal_block(else_block);
                    self.emit_block(builder, module, else_body);
                    builder.ins().jump(merge_block, &[]);
                    builder.switch_to_block(merge_block);
                    builder.seal_block(merge_block);
                }
                IrInstr::While {
                    cond_instrs,
                    cond,
                    body,
                } => {
                    let header = builder.create_block();
                    let body_block = builder.create_block();
                    let exit = builder.create_block();
                    builder.ins().jump(header, &[]);
                    builder.switch_to_block(header);
                    // The condition is computed here, at the top of
                    // every iteration — including any `if` value
                    // temporaries, which is why the condition has its
                    // own instruction list instead of sharing the
                    // code before the loop.
                    self.emit_block(builder, module, cond_instrs);
                    let cond_val = self.emit_expr(builder, module, cond);
                    builder
                        .ins()
                        .brif(cond_val, body_block, &[], exit, &[]);
                    builder.switch_to_block(body_block);
                    self.loops.push((exit, header));
                    self.emit_block(builder, module, body);
                    self.loops.pop();
                    builder.ins().jump(header, &[]);
                    // The header has a back-edge predecessor (the jump
                    // just emitted), so it can only be sealed now.
                    builder.seal_block(header);
                    builder.seal_block(body_block);
                    builder.switch_to_block(exit);
                    builder.seal_block(exit);
                }
                IrInstr::Break => {
                    let (exit, _) = *self.loops.last().expect("break inside a loop");
                    builder.ins().jump(exit, &[]);
                    // Dead block for anything after the break.
                    let dead = builder.create_block();
                    builder.switch_to_block(dead);
                    builder.seal_block(dead);
                }
                IrInstr::Return { value } => {
                    let v = self.emit_expr(builder, module, value);
                    builder.ins().return_(&[v]);
                    let dead = builder.create_block();
                    builder.switch_to_block(dead);
                    builder.seal_block(dead);
                }
                IrInstr::Continue => {
                    let (_, header) = *self.loops.last().expect("continue inside a loop");
                    builder.ins().jump(header, &[]);
                    let dead = builder.create_block();
                    builder.switch_to_block(dead);
                    builder.seal_block(dead);
                }
            }
        }
    }
}

/// What the program needs from libc and the runtime helpers, found
/// by scanning the IR before anything is declared — so a Hello
/// World program does not carry `malloc` or the bounds helper it
/// never uses.
#[derive(Default)]
struct Needs {
    /// `printf("%lld\n", n)` — printing a number.
    fmt_int: bool,
    /// `printf("%lld", n)` — printing a number array element.
    fmt_int_bare: bool,
    /// `printf("%s", p)` — printing a string/boolean array element.
    fmt_str_bare: bool,
    /// The "true"/"false" strings — printing a boolean.
    bool_strs: bool,
    /// `malloc` — building an array.
    malloc: bool,
    /// `free` — dropping an array (v0.6).
    free: bool,
    /// `strlen` — measuring a string.
    strlen: bool,
    /// `putchar` — printing an array's brackets and separators.
    putchar: bool,
    /// The bounds-error helper — indexing an array.
    bounds: bool,
    /// `memcpy` — a policy clone copies an array (v0.7).
    memcpy: bool,
}

/// Collect the string literals inside an expression (recursing into
/// sub-expressions) into `strings`, and note what it needs.
fn collect_expr(expr: &IrExpr, strings: &mut std::collections::HashSet<String>, needs: &mut Needs) {
    match expr {
        IrExpr::Str(s) => {
            strings.insert(s.clone());
        }
        IrExpr::Neg(inner) => collect_expr(inner, strings, needs),
        IrExpr::Bin { left, right, .. } => {
            collect_expr(left, strings, needs);
            collect_expr(right, strings, needs);
        }
        IrExpr::Call { args, .. } => {
            for a in args {
                collect_expr(a, strings, needs);
            }
        }
        IrExpr::ArrayLit { elems, .. } => {
            needs.malloc = true;
            for e in elems {
                collect_expr(e, strings, needs);
            }
        }
        IrExpr::Index { array, index, .. } => {
            needs.bounds = true;
            collect_expr(array, strings, needs);
            collect_expr(index, strings, needs);
        }
        IrExpr::Clone(inner, _) => {
            needs.malloc = true;
            needs.memcpy = true;
            collect_expr(inner, strings, needs);
        }
        IrExpr::CloneFree(inner, _) => {
            needs.malloc = true;
            needs.memcpy = true;
            needs.free = true;
            collect_expr(inner, strings, needs);
        }
        IrExpr::CloneChain { base, indices, .. } => {
            needs.malloc = true;
            needs.memcpy = true;
            needs.free = true;
            needs.bounds = true;
            collect_expr(base, strings, needs);
            for index in indices {
                collect_expr(index, strings, needs);
            }
        }
        IrExpr::Push { array, value, .. } => {
            needs.malloc = true;
            needs.memcpy = true;
            collect_expr(array, strings, needs);
            collect_expr(value, strings, needs);
        }
        IrExpr::Len { value, is_string } => {
            if *is_string {
                needs.strlen = true;
            }
            collect_expr(value, strings, needs);
        }
        _ => {}
    }
}

/// Collect every string literal in an instruction list, and what
/// the instructions need (see `Needs`). Recurses into nested
/// blocks, so a `print` inside an `if` or a `while` is not missed.
fn collect_instrs(
    instrs: &[IrInstr],
    strings: &mut std::collections::HashSet<String>,
    needs: &mut Needs,
) {
    for instr in instrs {
        match instr {
            IrInstr::Decl { .. } => {}
            IrInstr::Drop { .. } | IrInstr::DropOld { .. } => needs.free = true,
            IrInstr::NullSlot { .. } | IrInstr::NullSlotIf { .. } => {}
            IrInstr::Store { value, .. } => collect_expr(value, strings, needs),
            IrInstr::IndexAssign { index, value, .. } => {
                needs.bounds = true;
                collect_expr(index, strings, needs);
                collect_expr(value, strings, needs);
            }
            IrInstr::Print { value } => {
                collect_expr(value, strings, needs);
                match value.ty() {
                    IrType::Int => needs.fmt_int = true,
                    IrType::Bool => needs.bool_strs = true,
                    IrType::Array(elem) => {
                        needs.putchar = true;
                        match *elem {
                            IrType::Int => needs.fmt_int_bare = true,
                            IrType::Str => needs.fmt_str_bare = true,
                            IrType::Bool => {
                                needs.fmt_str_bare = true;
                                needs.bool_strs = true;
                            }
                            IrType::Array(_) | IrType::Unknown => {}
                        }
                    }
                    IrType::Str | IrType::Unknown => {}
                }
            }
            IrInstr::If {
                cond,
                then_body,
                else_body,
            } => {
                collect_expr(cond, strings, needs);
                collect_instrs(then_body, strings, needs);
                collect_instrs(else_body, strings, needs);
            }
            IrInstr::While {
                cond_instrs,
                cond,
                body,
            } => {
                collect_instrs(cond_instrs, strings, needs);
                collect_expr(cond, strings, needs);
                collect_instrs(body, strings, needs);
            }
            IrInstr::Break | IrInstr::Continue => {}
            IrInstr::Return { value } => collect_expr(value, strings, needs),
        }
    }
}

/// Define one read-only NUL-terminated data object for `text`.
fn define_string(
    module: &mut ObjectModule,
    name: &str,
    text: &str,
) -> Result<DataId, String> {
    let data_id = module
        .declare_data(name, Linkage::Local, false, false)
        .map_err(|e| format!("declare string data: {}", e))?;
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0); // NUL terminator for puts/printf
    let mut data_desc = DataDescription::new();
    data_desc.define(bytes.into_boxed_slice());
    module
        .define_data(data_id, &data_desc)
        .map_err(|e| format!("define string data: {}", e))?;
    Ok(data_id)
}

/// How many stack slots a function needs: one past the highest slot
/// index mentioned anywhere in its IR (v0.6 creates them all at
/// entry, zeroed).
fn slot_count(func: &crate::ir::IrFunction) -> usize {
    fn expr_max(expr: &IrExpr, max: &mut usize) {
        match expr {
            IrExpr::Var { slot, .. } | IrExpr::MoveVar { slot, .. } => {
                *max = (*max).max(slot + 1);
            }
            IrExpr::Neg(inner) => expr_max(inner, max),
            IrExpr::Bin { left, right, .. } => {
                expr_max(left, max);
                expr_max(right, max);
            }
            IrExpr::Call { args, .. } => {
                for a in args {
                    expr_max(a, max);
                }
            }
            IrExpr::ArrayLit { elems, .. } => {
                for e in elems {
                    expr_max(e, max);
                }
            }
            IrExpr::Index { array, index, .. } => {
                expr_max(array, max);
                expr_max(index, max);
            }
            IrExpr::Len { value, .. } => expr_max(value, max),
            IrExpr::Clone(inner, _) | IrExpr::CloneFree(inner, _) => expr_max(inner, max),
            IrExpr::CloneChain { base, indices, .. } => {
                expr_max(base, max);
                for index in indices {
                    expr_max(index, max);
                }
            }
            IrExpr::Push { array, value, .. } => {
                expr_max(array, max);
                expr_max(value, max);
            }
            _ => {}
        }
    }
    fn instrs_max(instrs: &[IrInstr], max: &mut usize) {
        for instr in instrs {
            match instr {
                IrInstr::Decl { slot, .. }
                | IrInstr::Drop { slot }
                | IrInstr::NullSlot { slot } => {
                    *max = (*max).max(slot + 1);
                }
                IrInstr::NullSlotIf { slot, other } => {
                    *max = (*max).max(slot + 1).max(other + 1);
                }
                IrInstr::DropOld { slot, new_slot } => {
                    *max = (*max).max(slot + 1).max(new_slot + 1);
                }
                IrInstr::Store { slot, value } => {
                    *max = (*max).max(slot + 1);
                    expr_max(value, max);
                }
                IrInstr::IndexAssign { slot, index, value } => {
                    *max = (*max).max(slot + 1);
                    expr_max(index, max);
                    expr_max(value, max);
                }
                IrInstr::Print { value } => expr_max(value, max),
                IrInstr::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    expr_max(cond, max);
                    instrs_max(then_body, max);
                    instrs_max(else_body, max);
                }
                IrInstr::While {
                    cond_instrs,
                    cond,
                    body,
                } => {
                    instrs_max(cond_instrs, max);
                    expr_max(cond, max);
                    instrs_max(body, max);
                }
                IrInstr::Break | IrInstr::Continue => {}
                IrInstr::Return { value } => expr_max(value, max),
            }
        }
    }
    let mut max = 0;
    for slot in &func.params {
        max = max.max(slot + 1);
    }
    instrs_max(&func.body, &mut max);
    if let Some(ret) = &func.ret {
        expr_max(ret, &mut max);
    }
    max
}

/// Lower the IR module to a Cranelift object file at `obj_path`.
pub fn emit_object(ir: &IrModule, obj_path: &Path) -> Result<(), String> {
    let isa = host_isa()?;
    let call_conv = isa.default_call_conv();
    let pointer_ty = isa.pointer_type();

    let builder = ObjectBuilder::new(isa, "grass", cranelift_module::default_libcall_names())
        .map_err(|e| format!("cranelift object builder: {}", e))?;
    let mut module = ObjectModule::new(builder);

    // --- Scan the IR first: which strings exist, and what the
    // program needs from libc (see `Needs`). A function's return
    // expression can hold strings and arrays too.
    let mut string_set: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut needs = Needs::default();
    for func in &ir.functions {
        collect_instrs(&func.body, &mut string_set, &mut needs);
        if let Some(ret) = &func.ret {
            collect_expr(ret, &mut string_set, &mut needs);
        }
    }

    // --- Declare the libc functions we call. They live in libc, so
    // they are Imports: the linker resolves them, we never implement
    // them. `puts` prints a string plus a newline: exactly what
    // `print` of a string means.
    let mut puts_sig = Signature::new(call_conv);
    puts_sig.params.push(AbiParam::new(pointer_ty));
    puts_sig.returns.push(AbiParam::new(types::I32));
    let puts_id = module
        .declare_function("puts", Linkage::Import, &puts_sig)
        .map_err(|e| format!("declare puts: {}", e))?;

    // `printf` prints a number: `printf("%lld\n", value)`. It is a
    // variadic libc function; Cranelift calls it with the fixed
    // signature for the arguments actually passed, which is the
    // standard way to call it from generated code.
    let mut printf_sig = Signature::new(call_conv);
    printf_sig.params.push(AbiParam::new(pointer_ty));
    printf_sig.params.push(AbiParam::new(types::I64));
    printf_sig.returns.push(AbiParam::new(types::I32));
    let printf_id = module
        .declare_function("printf", Linkage::Import, &printf_sig)
        .map_err(|e| format!("declare printf: {}", e))?;

    // The v0.5 libc functions, declared only when the program needs
    // them: `malloc` builds arrays, `strlen` measures strings,
    // `putchar` prints array brackets, `exit` ends the process from
    // the bounds-error helper.
    let declare_libc = |module: &mut ObjectModule,
                        name: &str,
                        params: &[Type],
                        returns: &[Type]|
     -> Result<cranelift_module::FuncId, String> {
        let mut sig = Signature::new(call_conv);
        for p in params {
            sig.params.push(AbiParam::new(*p));
        }
        for r in returns {
            sig.returns.push(AbiParam::new(*r));
        }
        module
            .declare_function(name, Linkage::Import, &sig)
            .map_err(|e| format!("declare {}: {}", name, e))
    };
    let malloc_id = if needs.malloc {
        Some(declare_libc(&mut module, "malloc", &[types::I64], &[pointer_ty])?)
    } else {
        None
    };
    let free_id = if needs.free {
        Some(declare_libc(&mut module, "free", &[pointer_ty], &[])?)
    } else {
        None
    };
    let strlen_id = if needs.strlen {
        Some(declare_libc(&mut module, "strlen", &[pointer_ty], &[types::I64])?)
    } else {
        None
    };
    let putchar_id = if needs.putchar {
        Some(declare_libc(&mut module, "putchar", &[types::I32], &[types::I32])?)
    } else {
        None
    };
    let memcpy_id = if needs.memcpy {
        Some(declare_libc(
            &mut module,
            "memcpy",
            &[pointer_ty, pointer_ty, types::I64],
            &[pointer_ty],
        )?)
    } else {
        None
    };
    let exit_id = if needs.bounds || needs.malloc {
        Some(declare_libc(&mut module, "exit", &[types::I32], &[])?)
    } else {
        None
    };
    // The bounds-error helper (defined below, once the strings
    // exist): `grass.bounds_error(index, length)` prints the index
    // and the array length, then exits with code 1.
    let mut bounds_sig = Signature::new(call_conv);
    bounds_sig.params.push(AbiParam::new(types::I64));
    bounds_sig.params.push(AbiParam::new(types::I64));
    let bounds_id = if needs.bounds {
        Some(
            module
                .declare_function("grass.bounds_error", Linkage::Local, &bounds_sig)
                .map_err(|e| format!("declare bounds helper: {}", e))?,
        )
    } else {
        None
    };

    // The out-of-memory helper: `grass.oom()` prints and exits 1.
    let oom_sig = Signature::new(call_conv);
    let oom_id = if needs.malloc {
        Some(
            module
                .declare_function("grass.oom", Linkage::Local, &oom_sig)
                .map_err(|e| format!("declare oom helper: {}", e))?,
        )
    } else {
        None
    };

    // --- Declare every Grass function BEFORE defining any of them,
    // so calls work in every direction: recursion, mutual recursion,
    // and calls to functions defined later in the file. `main` is the
    // exported entry point (returns i32); every other function is
    // local, takes i64 parameters, and returns i64.
    let mut func_ids: HashMap<String, cranelift_module::FuncId> = HashMap::new();
    let mut func_sigs: HashMap<String, Signature> = HashMap::new();
    for func in &ir.functions {
        let mut sig = Signature::new(call_conv);
        if func.name == "main" {
            sig.returns.push(AbiParam::new(types::I32));
        } else {
            for _ in &func.params {
                sig.params.push(AbiParam::new(types::I64));
            }
            sig.returns.push(AbiParam::new(types::I64));
        }
        let linkage = if func.name == "main" {
            Linkage::Export
        } else {
            Linkage::Local
        };
        let id = module
            .declare_function(&func.name, linkage, &sig)
            .map_err(|e| format!("declare function '{}': {}", func.name, e))?;
        func_ids.insert(func.name.clone(), id);
        func_sigs.insert(func.name.clone(), sig);
    }

    // --- One data object per distinct string literal, plus the
    // helper strings printing and the bounds helper need.
    // Collection is by content, so the order codegen emits in does
    // not matter — every use looks its string up by value.
    if needs.fmt_int {
        string_set.insert("%lld\n".to_string());
    }
    if needs.fmt_int_bare {
        string_set.insert("%lld".to_string());
    }
    if needs.fmt_str_bare {
        string_set.insert("%s".to_string());
    }
    if needs.bool_strs {
        string_set.insert("true".to_string());
        string_set.insert("false".to_string());
    }
    if needs.bounds {
        string_set.insert("grass: index %lld out of bounds".to_string());
        string_set.insert(" (array length %lld)\n".to_string());
    }
    if needs.malloc {
        string_set.insert("grass: out of memory".to_string());
    }
    let mut string_names: Vec<String> = string_set.into_iter().collect();
    string_names.sort();
    let mut defined: HashMap<String, DataId> = HashMap::new();
    for (i, text) in string_names.iter().enumerate() {
        let id = define_string(&mut module, &format!("grass.str.{}", i), text)?;
        defined.insert(text.clone(), id);
    }

    // --- Define the bounds-error helper, if the program indexes.
    // It prints to stdout (the same stream as `print`, so output
    // before the error stays in order) and exits with code 1.
    let frontend_config = module.target_config();
    let mut ctx = module.make_context();
    if let (Some(bounds_id), Some(exit_id)) = (bounds_id, exit_id) {
        ctx.func.signature = bounds_sig.clone();
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let printf_ref = module.declare_func_in_func(printf_id, builder.func);
            let exit_ref = module.declare_func_in_func(exit_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            let (index, len) = (args[0], args[1]);
            for (fmt, value) in [
                ("grass: index %lld out of bounds", index),
                (" (array length %lld)\n", len),
            ] {
                let data_id = defined[fmt];
                let local = module.declare_data_in_func(data_id, builder.func);
                let fmt_ptr = builder.ins().symbol_value(pointer_ty, local);
                builder.ins().call(printf_ref, &[fmt_ptr, value]);
            }
            let one = builder.ins().iconst(types::I32, 1);
            builder.ins().call(exit_ref, &[one]);
            // `exit` never returns; the return exists because the
            // block needs a terminator.
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(bounds_id, &mut ctx)
            .map_err(|e| format!("define bounds helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // --- Define the out-of-memory helper, if the program allocates.
    if let (Some(oom_id), Some(exit_id)) = (oom_id, exit_id) {
        ctx.func.signature = oom_sig.clone();
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let puts_ref = module.declare_func_in_func(puts_id, builder.func);
            let exit_ref = module.declare_func_in_func(exit_id, builder.func);
            let entry = builder.create_block();
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let data_id = defined["grass: out of memory"];
            let local = module.declare_data_in_func(data_id, builder.func);
            let msg_ptr = builder.ins().symbol_value(pointer_ty, local);
            builder.ins().call(puts_ref, &[msg_ptr]);
            let one = builder.ins().iconst(types::I32, 1);
            builder.ins().call(exit_ref, &[one]);
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(oom_id, &mut ctx)
            .map_err(|e| format!("define oom helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // --- Define each function: parameters into slots, body, return.
    for ir_func in &ir.functions {
        ctx.func.signature = func_sigs[&ir_func.name].clone();
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let puts_ref = module.declare_func_in_func(puts_id, builder.func);
            let printf_ref = module.declare_func_in_func(printf_id, builder.func);
            let mut func_refs: HashMap<String, FuncRef> = HashMap::new();
            for (name, id) in &func_ids {
                func_refs.insert(name.clone(), module.declare_func_in_func(*id, builder.func));
            }
            let mut emitter = Emitter {
                slots: Vec::new(),
                funcs: func_refs,
                puts_ref,
                printf_ref: Some(printf_ref),
                malloc_ref: malloc_id.map(|id| module.declare_func_in_func(id, builder.func)),
                free_ref: free_id.map(|id| module.declare_func_in_func(id, builder.func)),
                strlen_ref: strlen_id.map(|id| module.declare_func_in_func(id, builder.func)),
                putchar_ref: putchar_id
                    .map(|id| module.declare_func_in_func(id, builder.func)),
                bounds_ref: bounds_id.map(|id| module.declare_func_in_func(id, builder.func)),
                oom_ref: oom_id.map(|id| module.declare_func_in_func(id, builder.func)),
                memcpy_ref: memcpy_id.map(|id| module.declare_func_in_func(id, builder.func)),
                strings: defined.clone(),
                pointer_ty,
                loops: Vec::new(),
            };
            let entry = builder.create_block();
            // Parameters arrive as block parameters of the entry
            // block; store each into its stack slot before the body.
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            emitter.create_slots(&mut builder, slot_count(ir_func));
            for (i, slot) in ir_func.params.iter().enumerate() {
                emitter.define_param_slot(&mut builder, *slot, args[i]);
            }
            emitter.emit_block(&mut builder, &mut module, &ir_func.body);
            match &ir_func.ret {
                Some(ret_expr) => {
                    let v = emitter.emit_expr(&mut builder, &mut module, ret_expr);
                    builder.ins().return_(&[v]);
                }
                None if ir_func.name != "main" => {
                    // Block-bodied function fallthrough (unreachable
                    // when every path returns): i64 zero.
                    let zero = builder.ins().iconst(types::I64, 0);
                    builder.ins().return_(&[zero]);
                }
                None => {
                    let zero = builder.ins().iconst(types::I32, 0);
                    builder.ins().return_(&[zero]);
                }
            }
            builder.finalize(frontend_config);
        }
        module
            .define_function(func_ids[&ir_func.name], &mut ctx)
            .map_err(|e| format!("define function '{}': {}", ir_func.name, e))?;
        module.clear_context(&mut ctx);
    }

    let product = module.finish();
    let obj_bytes = product
        .emit()
        .map_err(|e| format!("emit object file: {}", e))?;
    std::fs::write(obj_path, obj_bytes)
        .map_err(|e| format!("write {}: {}", obj_path.display(), e))?;
    Ok(())
}

/// Link an object file into an executable with the system C compiler.
///
/// WHY link with `cc` instead of linking ourselves: the system compiler
/// already knows the host's libc, startup files and linker flags
/// (glibc on Linux, Bionic on Android). Reimplementing that per platform
/// would be a second toolchain. `CC` can override which compiler is used.
pub fn link(obj_path: &Path, output: &Path) -> Result<(), String> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let out = Command::new(&cc)
        .arg(obj_path)
        .arg("-o")
        .arg(output)
        .output()
        .map_err(|e| format!("could not run linker '{}': {} (is a C compiler installed? on Termux: pkg install clang)", cc, e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "linker '{}' failed:\n{}{}",
            cc,
            stdout.trim(),
            stderr.trim()
        ));
    }
    Ok(())
}
