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
//! booleans are i64 0/1, strings are pointers to NUL-terminated data.
//! The IR carries each value's type, so codegen always knows which
//! one it is looking at — it never guesses from the bits.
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
use cranelift_codegen::ir::{types, AbiParam, FuncRef, InstBuilder, Signature, StackSlot, StackSlotData, StackSlotKind, Type, Value};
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
    /// Data objects for every string literal, by content — including
    /// the helper strings "%lld\n", "true" and "false" when they are
    /// needed. Sharing one object per distinct string keeps the
    /// lookup order-independent.
    strings: HashMap<String, DataId>,
    pointer_ty: Type,
}

impl Emitter {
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
            IrExpr::Neg(inner) => {
                let v = self.emit_expr(builder, module, inner);
                builder.ins().ineg(v)
            }
            IrExpr::Bin {
                op, left, right, ..
            } => {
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
        }
    }

    /// Create the stack slot for `slot` (zero-initialised) and
    /// remember it. Used by `Decl` and by parameter setup; slots are
    /// always created in increasing order, so a resize is safe.
    fn create_slot(&mut self, builder: &mut FunctionBuilder, slot: usize) -> StackSlot {
        let stack_slot =
            builder.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 0));
        if self.slots.len() <= slot {
            self.slots.resize(slot + 1, stack_slot);
        }
        self.slots[slot] = stack_slot;
        let zero = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .stack_store(types::I64, zero, stack_slot, 0);
        stack_slot
    }

    /// Store an incoming argument into a parameter's stack slot.
    /// Called once per parameter, before the function body runs.
    fn define_param_slot(
        &mut self,
        builder: &mut FunctionBuilder,
        slot: usize,
        arg: Value,
    ) {
        let stack_slot = self.create_slot(builder, slot);
        builder
            .ins()
            .stack_store(types::I64, arg, stack_slot, 0);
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
            IrType::Unknown => {
                // Unreachable: the typechecker rejects printing a
                // value of unknown type before codegen ever runs.
                unreachable!("typechecker must reject printing an unknown-typed value")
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
                IrInstr::Decl { slot, .. } => {
                    self.create_slot(builder, *slot);
                }
                IrInstr::Store { slot, value } => {
                    let v = self.emit_expr(builder, module, value);
                    let stack_slot = self.slots[*slot];
                    builder
                        .ins()
                        .stack_store(types::I64, v, stack_slot, 0);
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
                    self.emit_block(builder, module, body);
                    builder.ins().jump(header, &[]);
                    // The header has a back-edge predecessor (the jump
                    // just emitted), so it can only be sealed now.
                    builder.seal_block(header);
                    builder.seal_block(body_block);
                    builder.switch_to_block(exit);
                    builder.seal_block(exit);
                }
            }
        }
    }
}

/// Collect the string literals inside an expression (recursing into
/// sub-expressions) into `strings`.
fn collect_expr_strings(expr: &IrExpr, strings: &mut std::collections::HashSet<String>) {
    match expr {
        IrExpr::Str(s) => {
            strings.insert(s.clone());
        }
        IrExpr::Neg(inner) => collect_expr_strings(inner, strings),
        IrExpr::Bin { left, right, .. } => {
            collect_expr_strings(left, strings);
            collect_expr_strings(right, strings);
        }
        IrExpr::Call { args, .. } => {
            for a in args {
                collect_expr_strings(a, strings);
            }
        }
        _ => {}
    }
}

/// Collect every string literal in an instruction list, and whether
/// any `print` prints a number (`need_fmt`) or a boolean (`need_bool`)
/// — those two decide which helper strings ("%lld\n", "true",
/// "false") get data objects. Recurses into nested blocks, so a
/// `print` inside an `if` or a `while` is not missed.
fn collect_strings_and_prints(
    instrs: &[IrInstr],
    strings: &mut std::collections::HashSet<String>,
    need_fmt: &mut bool,
    need_bool: &mut bool,
) {
    for instr in instrs {
        match instr {
            IrInstr::Decl { .. } => {}
            IrInstr::Store { value, .. } => collect_expr_strings(value, strings),
            IrInstr::Print { value } => {
                collect_expr_strings(value, strings);
                match value.ty() {
                    IrType::Int => *need_fmt = true,
                    IrType::Bool => *need_bool = true,
                    IrType::Str | IrType::Unknown => {}
                }
            }
            IrInstr::If {
                cond,
                then_body,
                else_body,
            } => {
                collect_expr_strings(cond, strings);
                collect_strings_and_prints(then_body, strings, need_fmt, need_bool);
                collect_strings_and_prints(else_body, strings, need_fmt, need_bool);
            }
            IrInstr::While {
                cond_instrs,
                cond,
                body,
            } => {
                collect_strings_and_prints(cond_instrs, strings, need_fmt, need_bool);
                collect_expr_strings(cond, strings);
                collect_strings_and_prints(body, strings, need_fmt, need_bool);
            }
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

/// Lower the IR module to a Cranelift object file at `obj_path`.
pub fn emit_object(ir: &IrModule, obj_path: &Path) -> Result<(), String> {
    let isa = host_isa()?;
    let call_conv = isa.default_call_conv();
    let pointer_ty = isa.pointer_type();

    let builder = ObjectBuilder::new(isa, "grass", cranelift_module::default_libcall_names())
        .map_err(|e| format!("cranelift object builder: {}", e))?;
    let mut module = ObjectModule::new(builder);

    // --- Declare the libc functions we call.
    // `puts` prints a string plus a newline: exactly what v0's
    // `print` of a string means. It lives in libc, so it is an
    // Import: the linker resolves it, we never implement it.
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
    // helper strings printing needs ("%lld\n", "true", "false").
    // Collection is by content, so the order codegen emits in does
    // not matter — every use looks its string up by value. A
    // function's return expression can hold strings too.
    let mut string_set: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut need_fmt = false;
    let mut need_bool = false;
    for func in &ir.functions {
        collect_strings_and_prints(&func.body, &mut string_set, &mut need_fmt, &mut need_bool);
        if let Some(ret) = &func.ret {
            collect_expr_strings(ret, &mut string_set);
        }
    }
    if need_fmt {
        string_set.insert("%lld\n".to_string());
    }
    if need_bool {
        string_set.insert("true".to_string());
        string_set.insert("false".to_string());
    }
    let mut string_names: Vec<String> = string_set.into_iter().collect();
    string_names.sort();
    let mut defined: HashMap<String, DataId> = HashMap::new();
    for (i, text) in string_names.iter().enumerate() {
        let id = define_string(&mut module, &format!("grass.str.{}", i), text)?;
        defined.insert(text.clone(), id);
    }

    // --- Define each function: parameters into slots, body, return.
    // The frontend needs to know the target's calling convention and
    // pointer width; the module already knows both.
    let frontend_config = module.target_config();
    let mut ctx = module.make_context();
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
                strings: defined.clone(),
                pointer_ty,
            };
            let entry = builder.create_block();
            // Parameters arrive as block parameters of the entry
            // block; store each into its stack slot before the body.
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            for (i, slot) in ir_func.params.iter().enumerate() {
                emitter.define_param_slot(&mut builder, *slot, args[i]);
            }
            emitter.emit_block(&mut builder, &mut module, &ir_func.body);
            match &ir_func.ret {
                Some(ret_expr) => {
                    let v = emitter.emit_expr(&mut builder, &mut module, ret_expr);
                    builder.ins().return_(&[v]);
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
