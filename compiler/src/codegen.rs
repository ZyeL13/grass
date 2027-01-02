//! Codegen: Grass IR -> native executable, via Cranelift.
//!
//! Containers are heap blocks `[refcount][length][shape]...`
//! (v2.0.0 reference counting; v2.1.0 maps — see ir.rs for the
//! array/map layouts and the shape encoding). Retain is an inline
//! increment; release is a recursive helper (`grass.release`) that
//! decrements and, at zero, releases counted children (array
//! elements or map values), frees map key copies and the entries
//! buffer and hash index, and frees the block. Map
//! lookup/insert/update/has are generated helpers
//! (`grass.map_*`) over insertion-ordered entries: a linear
//! scan below 16 entries, a seeded-hash open-addressing index
//! at or above (average O(1)); delete shifts entries and
//! rebuilds the index, O(n) and stated. Push appends in place
//! when the refcount proves the block unaliased and spare
//! capacity exists, else copies into a doubled capacity
//! (amortized O(1) for `a = push(a, v)`). Iterated keys are interned
//! (`grass.intern`) so a key string may escape its map. Values are
//! uniformly i64 words; unproven (polymorphic) values carry a
//! second shape-tag word in slots/arguments/returns, placed by
//! `rc.rs`. Indexing is bounds-checked, missing keys are a clean
//! message + exit 1, malloc failure is a clean out-of-memory exit.
//! Linking uses the system `cc` (glibc on Linux, Bionic on Termux).

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    types, AbiParam, Block, BlockArg, FuncRef, InstBuilder, MemFlagsData, Signature, StackSlot,
    StackSlotData, StackSlotKind, Type, Value,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataDescription, DataId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};

use crate::ir::{HttpOp, IrBinOp, IrExpr, IrInstr, IrModule, IrType, JsonOp, ShapeSpec, SysOp};
use crate::runtime_cache::{self, RuntimeSpec};

/// The embedded C runtimes (v3.26.0: compiled through the
/// runtime object cache, runtime_cache.rs). Link order is
/// the historical one: json, http, sys, float, clone.
static JSON_RUNTIME: RuntimeSpec = RuntimeSpec {
    name: "json_runtime",
    source: include_str!("json_runtime.c"),
};
static HTTP_RUNTIME: RuntimeSpec = RuntimeSpec {
    name: "http_runtime",
    source: include_str!("http_runtime.c"),
};
static SYS_RUNTIME: RuntimeSpec = RuntimeSpec {
    name: "sys_runtime",
    source: include_str!("sys_runtime.c"),
};
static FLOAT_RUNTIME: RuntimeSpec = RuntimeSpec {
    name: "float_runtime",
    source: include_str!("float_runtime.c"),
};
static CLONE_RUNTIME: RuntimeSpec = RuntimeSpec {
    name: "clone_runtime",
    source: include_str!("clone_runtime.c"),
};

fn host_isa() -> Result<std::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>, String> {
    let isa_builder = cranelift_native::builder().map_err(|e| e.to_string())?;
    let mut flag_builder = settings::builder();
    flag_builder
        .set("is_pic", "true")
        .map_err(|e| e.to_string())?;
    flag_builder
        .set("opt_level", "none")
        .map_err(|e| e.to_string())?;
    let flags = settings::Flags::new(flag_builder);
    isa_builder.finish(flags).map_err(|e| e.to_string())
}

/// fflush(stdout) (v3.4): print flushes after each line and
/// every fatal path flushes before writing stderr, so a
/// merged 2>&1 pipe keeps program output ahead of the fatal
/// message that follows it (buffered stdout used to lose).
fn emit_flush_stdout(
    builder: &mut FunctionBuilder,
    module: &mut ObjectModule,
    fflush_id: cranelift_module::FuncId,
    stdout_id: DataId,
    pointer_ty: Type,
) {
    let fflush_ref = module.declare_func_in_func(fflush_id, builder.func);
    let stdout_local = module.declare_data_in_func(stdout_id, builder.func);
    let stdout_addr = builder.ins().symbol_value(pointer_ty, stdout_local);
    let stdout_ptr = builder
        .ins()
        .load(pointer_ty, MemFlagsData::new(), stdout_addr, 0);
    builder.ins().call(fflush_ref, &[stdout_ptr]);
}

/// splitmix64 finalizer (the mix64 of json_runtime.c), emitted
/// inline: avalanche so the low bits a power-of-two index mask
/// consumes are as strong as the high bits (CP4).
fn emit_mix64(builder: &mut FunctionBuilder, mut x: Value) -> Value {
    for (shift, mul) in [
        (30i64, 0xbf58_476d_1ce4_e5b9u64),
        (27, 0x94d0_49bb_1331_11eb),
    ] {
        let shifted = builder.ins().ushr_imm_u(x, shift);
        x = builder.ins().bxor(x, shifted);
        let mul_v = builder.ins().iconst(types::I64, mul as i64);
        x = builder.ins().imul(x, mul_v);
    }
    let shifted = builder.ins().ushr_imm_u(x, 31);
    builder.ins().bxor(x, shifted)
}

struct Emitter {
    slots: Vec<StackSlot>,
    funcs: HashMap<String, FuncRef>,
    puts_ref: FuncRef,
    printf_ref: FuncRef,
    fflush_ref: FuncRef,
    stdout_id: DataId,
    malloc_ref: Option<FuncRef>,
    release_ref: Option<FuncRef>,
    strlen_ref: Option<FuncRef>,
    putchar_ref: Option<FuncRef>,
    bounds_ref: Option<FuncRef>,
    oom_ref: Option<FuncRef>,
    memcpy_ref: Option<FuncRef>,
    map_get_ref: Option<FuncRef>,
    map_has_ref: Option<FuncRef>,
    map_del_ref: Option<FuncRef>,
    map_put_ref: Option<FuncRef>,
    intern_ref: Option<FuncRef>,
    print_key_ref: Option<FuncRef>,
    /// JSON runtime helpers by op (v2.2), imported from the
    /// embedded C runtime linked in when a program uses json_*.
    json_refs: HashMap<JsonOp, FuncRef>,
    /// HTTP runtime helpers by op (v2.3), imported from the
    /// embedded C runtime linked in when a program uses http_*.
    http_refs: HashMap<HttpOp, FuncRef>,
    /// Usable-pack runtime helpers by op (v2.4), imported
    /// from the embedded C runtime (sys_runtime.c).
    sys_refs: HashMap<SysOp, FuncRef>,
    /// Float runtime helpers (v3.10, CP5): deterministic
    /// printing and fmod, from the embedded float_runtime.c.
    /// Declared only when a program prints a float or uses
    /// float `%`; plain float arithmetic is native code.
    float_print_ref: Option<FuncRef>,
    float_mod_ref: Option<FuncRef>,
    float_str_ref: Option<FuncRef>,
    /// Math builtin helpers (v1.2) in float_runtime.c.
    math_refs: HashMap<SysOp, FuncRef>,
    json_stringify_ref: Option<FuncRef>,
    /// clone(x) deep copy (v3.16): embedded clone_runtime.c,
    /// declared only when a program clones.
    clone_ref: Option<FuncRef>,
    stack_base: Option<DataId>,
    stack_budget: Option<DataId>,
    stack_overflow_ref: Option<FuncRef>,
    /// Estimated frame size per user function (slots * 8 +
    /// slack), for the pre-call stack check in CallStore.
    frame_estimates: HashMap<String, i64>,
    strings: HashMap<String, DataId>,
    pointer_ty: Type,
    loops: Vec<(Block, Block)>,
}

impl Emitter {
    fn load_slot(&mut self, builder: &mut FunctionBuilder, slot: usize) -> Value {
        builder
            .ins()
            .stack_load(types::I64, types::I64, self.slots[slot], 0)
    }

    fn store_slot(&mut self, builder: &mut FunctionBuilder, slot: usize, v: Value) {
        let s = self.slots[slot];
        builder.ins().stack_store(types::I64, v, s, 0);
    }

    /// malloc with OOM check; returns the block pointer.
    fn emit_malloc(&mut self, builder: &mut FunctionBuilder, size: Value) -> Value {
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
        ptr
    }

    /// Header shape value for a container being built or updated:
    /// `kind + 2` when the child tag proves counted children,
    /// `kind` for scalar children (see ir.rs). Bounded 0..=3 at
    /// any depth — the pre-v2.1.2 exponential encoding overflowed
    /// at ~62 nesting levels and leaked inner blocks (audit F2).
    fn emit_shape(&mut self, builder: &mut FunctionBuilder, spec: &ShapeSpec) -> Value {
        match spec {
            ShapeSpec::Const(s) => builder.ins().iconst(types::I64, *s),
            ShapeSpec::FromTag { tag, is_map } => {
                let tag_v = self.load_slot(builder, *tag);
                let counted = builder
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, tag_v, 0);
                let kind = if *is_map { 1 } else { 0 };
                let with_counted = builder.ins().iconst(types::I64, kind + 2);
                let scalar = builder.ins().iconst(types::I64, kind);
                builder.ins().select(counted, with_counted, scalar)
            }
        }
    }

    fn emit_retain(&mut self, builder: &mut FunctionBuilder, ptr: Value) {
        let null = builder.ins().icmp_imm_s(IntCC::Equal, ptr, 0);
        let skip = builder.create_block();
        let do_block = builder.create_block();
        builder.ins().brif(null, skip, &[], do_block, &[]);
        builder.switch_to_block(do_block);
        builder.seal_block(do_block);
        let rc = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 0);
        let next = builder.ins().iadd_imm_s(rc, 1);
        builder.ins().store(MemFlagsData::new(), next, ptr, 0);
        builder.ins().jump(skip, &[]);
        builder.switch_to_block(skip);
        builder.seal_block(skip);
    }

    fn emit_expr(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        expr: &IrExpr,
    ) -> Value {
        match expr {
            IrExpr::Int(n) => builder.ins().iconst(types::I64, *n),
            // A float rides in the scalar word as its f64 bit
            // pattern (CP5); only float operations reinterpret.
            IrExpr::Float(x) => builder.ins().iconst(types::I64, x.to_bits() as i64),
            IrExpr::Str(s) => {
                let data_id = self.strings[s];
                let local = module.declare_data_in_func(data_id, builder.func);
                builder.ins().symbol_value(self.pointer_ty, local)
            }
            IrExpr::Bool(b) => builder.ins().iconst(types::I64, *b as i64),
            IrExpr::Var { slot, .. } => self.load_slot(builder, *slot),
            IrExpr::Neg { value, is_float } => {
                let v = self.emit_expr(builder, module, value);
                if *is_float {
                    let f = builder.ins().bitcast(types::F64, MemFlagsData::new(), v);
                    let neg = builder.ins().fneg(f);
                    builder.ins().bitcast(types::I64, MemFlagsData::new(), neg)
                } else {
                    builder.ins().ineg(v)
                }
            }
            IrExpr::Bin {
                op,
                left,
                right,
                is_float,
                ..
            } => {
                let l = self.emit_expr(builder, module, left);
                let r = self.emit_expr(builder, module, right);
                if *is_float {
                    // IEEE f64 arithmetic/comparisons (CP5):
                    // division by zero is inf/NaN, NaN
                    // comparisons are false (except !=), and
                    // -0.0 == 0.0. `%` is C fmod via the float
                    // runtime (Cranelift has no frem).
                    let lf = builder.ins().bitcast(types::F64, MemFlagsData::new(), l);
                    let rf = builder.ins().bitcast(types::F64, MemFlagsData::new(), r);
                    let arith = match op {
                        IrBinOp::Add => Some(builder.ins().fadd(lf, rf)),
                        IrBinOp::Sub => Some(builder.ins().fsub(lf, rf)),
                        IrBinOp::Mul => Some(builder.ins().fmul(lf, rf)),
                        IrBinOp::Div => Some(builder.ins().fdiv(lf, rf)),
                        IrBinOp::Mod => {
                            let call = builder
                                .ins()
                                .call(self.float_mod_ref.expect("float runtime declared"), &[l, r]);
                            return builder.inst_results(call)[0];
                        }
                        _ => None,
                    };
                    if let Some(result) = arith {
                        return builder
                            .ins()
                            .bitcast(types::I64, MemFlagsData::new(), result);
                    }
                    let cc = match op {
                        IrBinOp::Eq => FloatCC::Equal,
                        IrBinOp::Ne => FloatCC::NotEqual,
                        IrBinOp::Lt => FloatCC::LessThan,
                        IrBinOp::Le => FloatCC::LessThanOrEqual,
                        IrBinOp::Gt => FloatCC::GreaterThan,
                        IrBinOp::Ge => FloatCC::GreaterThanOrEqual,
                        _ => unreachable!("and/or lowered by rc pass"),
                    };
                    let b = builder.ins().fcmp(cc, lf, rf);
                    return self.bool_to_i64(builder, b);
                }
                match op {
                    IrBinOp::Add => builder.ins().iadd(l, r),
                    IrBinOp::Sub => builder.ins().isub(l, r),
                    IrBinOp::Mul => builder.ins().imul(l, r),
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
                        let b = builder.ins().icmp(IntCC::SignedLessThanOrEqual, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    IrBinOp::Gt => {
                        let b = builder.ins().icmp(IntCC::SignedGreaterThan, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    IrBinOp::Ge => {
                        let b = builder.ins().icmp(IntCC::SignedGreaterThanOrEqual, l, r);
                        self.bool_to_i64(builder, b)
                    }
                    // Short-circuit is lowered to If by rc.rs.
                    IrBinOp::And | IrBinOp::Or => unreachable!("and/or lowered by rc pass"),
                }
            }
            IrExpr::Index { array, index, .. } => {
                let ptr = self.emit_expr(builder, module, array);
                let idx = self.emit_expr(builder, module, index);
                self.emit_bounds_check(builder, ptr, idx);
                let offset = builder.ins().imul_imm_s(idx, 8);
                let addr = builder.ins().iadd(ptr, offset);
                builder
                    .ins()
                    .load(types::I64, MemFlagsData::new(), addr, 32)
            }
            IrExpr::MapGet {
                map_slot, key_slot, ..
            } => {
                let map = self.load_slot(builder, *map_slot);
                let key = self.load_slot(builder, *key_slot);
                let call = builder.ins().call(
                    self.map_get_ref.expect("map_get helper declared"),
                    &[map, key],
                );
                builder.inst_results(call)[0]
            }
            IrExpr::MapHas { map_slot, key_slot } => {
                let map = self.load_slot(builder, *map_slot);
                let key = self.load_slot(builder, *key_slot);
                let call = builder.ins().call(
                    self.map_has_ref.expect("map_has helper declared"),
                    &[map, key],
                );
                builder.inst_results(call)[0]
            }
            IrExpr::MapDel { map_slot, key_slot } => {
                let map = self.load_slot(builder, *map_slot);
                let key = self.load_slot(builder, *key_slot);
                let call = builder.ins().call(
                    self.map_del_ref.expect("map_del helper declared"),
                    &[map, key],
                );
                builder.inst_results(call)[0]
            }
            IrExpr::Len { value, is_string } => {
                let v = self.emit_expr(builder, module, value);
                if *is_string {
                    let call = builder
                        .ins()
                        .call(self.strlen_ref.expect("strlen declared"), &[v]);
                    builder.inst_results(call)[0]
                } else {
                    builder.ins().load(types::I64, MemFlagsData::new(), v, 8)
                }
            }
            IrExpr::Clone { slot, tag_slot, .. } => {
                let value = self.load_slot(builder, *slot);
                let tag = self.load_slot(builder, *tag_slot);
                let call = builder.ins().call(
                    self.clone_ref.expect("clone runtime declared"),
                    &[value, tag],
                );
                builder.inst_results(call)[0]
            }
            IrExpr::TagFromShape { container_slot } => {
                // Child tag: counted children (shape >= 2) give a
                // container tag (shape - 2, i.e. 0 or 1), scalar
                // children give -1. Only counted-ness travels in
                // the tag; the child's own header carries its kind.
                let ptr = self.load_slot(builder, *container_slot);
                let shape = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 16);
                let child = builder.ins().iadd_imm_s(shape, -2);
                let neg = builder.ins().iconst(types::I64, -1);
                let cond = builder
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, shape, 2);
                builder.ins().select(cond, child, neg)
            }
            IrExpr::ShapeOf { slot } => {
                let ptr = self.load_slot(builder, *slot);
                builder.ins().load(types::I64, MemFlagsData::new(), ptr, 16)
            }
            IrExpr::JsonCall { op, args, .. } => {
                let arg_vals: Vec<Value> = args
                    .iter()
                    .map(|slot| self.load_slot(builder, *slot))
                    .collect();
                let func_ref = self.json_refs[op];
                let call = builder.ins().call(func_ref, &arg_vals);
                builder.inst_results(call)[0]
            }
            IrExpr::HttpCall { op, args, .. } => {
                let arg_vals: Vec<Value> = args
                    .iter()
                    .map(|slot| self.load_slot(builder, *slot))
                    .collect();
                let func_ref = self.http_refs[op];
                let call = builder.ins().call(func_ref, &arg_vals);
                builder.inst_results(call)[0]
            }
            IrExpr::SysCall { op, args, ty } => {
                // Math (v1.2): PI/E are constants; int
                // abs/min/max are inline (abs(i64::MIN) wraps,
                // like Grass integer overflow); float math
                // calls float_runtime/libm.
                match op {
                    SysOp::MathPi => {
                        return builder
                            .ins()
                            .iconst(types::I64, std::f64::consts::PI.to_bits() as i64)
                    }
                    SysOp::MathE => {
                        return builder
                            .ins()
                            .iconst(types::I64, std::f64::consts::E.to_bits() as i64)
                    }
                    SysOp::Abs if *ty == IrType::Int => {
                        let v = self.load_slot(builder, args[0]);
                        let neg = builder.ins().ineg(v);
                        let zero = builder.ins().iconst(types::I64, 0);
                        let is_neg = builder.ins().icmp(IntCC::SignedLessThan, v, zero);
                        return builder.ins().select(is_neg, neg, v);
                    }
                    SysOp::Min | SysOp::Max if *ty == IrType::Int => {
                        let a = self.load_slot(builder, args[0]);
                        let b = self.load_slot(builder, args[1]);
                        let cc = if matches!(op, SysOp::Min) {
                            IntCC::SignedLessThanOrEqual
                        } else {
                            IntCC::SignedGreaterThanOrEqual
                        };
                        let take_a = builder.ins().icmp(cc, a, b);
                        return builder.ins().select(take_a, a, b);
                    }
                    SysOp::Pow
                    | SysOp::Sqrt
                    | SysOp::Log
                    | SysOp::Exp
                    | SysOp::Floor
                    | SysOp::Ceil
                    | SysOp::Round
                    | SysOp::Abs
                    | SysOp::Min
                    | SysOp::Max
                    | SysOp::Sin
                    | SysOp::Cos
                    | SysOp::Tan
                    | SysOp::Atan2 => {
                        let arg_vals: Vec<Value> = args
                            .iter()
                            .map(|slot| self.load_slot(builder, *slot))
                            .collect();
                        let call = builder.ins().call(self.math_refs[op], &arg_vals);
                        return builder.inst_results(call)[0];
                    }
                    _ => {}
                }
                // Float conversions (CP5) are native fcvt, not
                // sys-runtime calls: to_float rounds to nearest
                // (integers above 2^53 may lose precision);
                // float_to_int truncates toward zero and
                // saturates (NaN -> 0, overflow -> i64 bounds).
                if matches!(op, SysOp::FloatToString) {
                    let v = self.load_slot(builder, args[0]);
                    let call = builder
                        .ins()
                        .call(self.float_str_ref.expect("float runtime declared"), &[v]);
                    return builder.inst_results(call)[0];
                }
                if matches!(op, SysOp::ToFloat | SysOp::FloatToInt) {
                    let v = self.load_slot(builder, args[0]);
                    return if matches!(op, SysOp::ToFloat) {
                        let f = builder.ins().fcvt_from_sint(types::F64, v);
                        builder.ins().bitcast(types::I64, MemFlagsData::new(), f)
                    } else {
                        let f = builder.ins().bitcast(types::F64, MemFlagsData::new(), v);
                        builder.ins().fcvt_to_sint_sat(types::I64, f)
                    };
                }
                let arg_vals: Vec<Value> = args
                    .iter()
                    .map(|slot| self.load_slot(builder, *slot))
                    .collect();
                let func_ref = self.sys_refs[op];
                let call = builder.ins().call(func_ref, &arg_vals);
                builder.inst_results(call)[0]
            }
        }
    }

    fn emit_bounds_check(&mut self, builder: &mut FunctionBuilder, ptr: Value, idx: Value) {
        let len = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 8);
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

    fn create_slots(&mut self, builder: &mut FunctionBuilder, count: usize) {
        // Creation only, no stores: the stack guard runs before
        // zero_slots so a frame larger than the remaining stack
        // trips the guard instead of faulting on the first
        // zeroing store into unmapped stack (audit221
        // big-frame). stack_addr does not touch memory.
        for _ in 0..count {
            let stack_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                0,
            ));
            self.slots.push(stack_slot);
        }
    }

    fn zero_slots(&mut self, builder: &mut FunctionBuilder) {
        let zero = builder.ins().iconst(types::I64, 0);
        for slot in &self.slots {
            builder.ins().stack_store(types::I64, zero, *slot, 0);
        }
    }

    /// Lowest explicit-slot address in this frame. Slot layout
    /// order is target-dependent (slot 0 is the frame bottom on
    /// x86_64; do not assume it elsewhere), so take the min of
    /// the first and last slot addresses — the explicit slots
    /// form one contiguous region, so its extremes are the
    /// first/last created. Spill/outgoing areas may sit a few
    /// words below this; the budget headroom covers that.
    fn frame_bottom(&mut self, builder: &mut FunctionBuilder) -> Value {
        let first = builder.ins().stack_addr(self.pointer_ty, self.slots[0], 0);
        if self.slots.len() == 1 {
            return first;
        }
        let last_slot = *self.slots.last().expect("slots created");
        let last = builder.ins().stack_addr(self.pointer_ty, last_slot, 0);
        let first_lower = builder.ins().icmp(IntCC::SignedLessThan, first, last);
        builder.ins().select(first_lower, first, last)
    }

    /// Recursion guard (audit v2.1.2 residual, audit221
    /// big-frame): unbounded recursion segfaulted with no
    /// diagnostic. The wrapper (inline fallback) or the
    /// dedicated-stack thread function records its own frame
    /// address in `grass.stack_base` before calling grass.main,
    /// so main's frame counts against the budget too; every
    /// function entry — main included — compares its frame
    /// bottom against the stack budget below that base and
    /// stops cleanly (message + exit 1) instead of running off
    /// the stack. A byte budget, not a call-depth count, so
    /// functions with many locals (large frames) trip it sooner
    /// and small frames may recurse deeper. The budget leaves
    /// headroom under the thread/host stack for libc calls made
    /// at the deepest point. `main` runs on a dedicated-stack
    /// thread (see the wrapper below) so the limit does not
    /// depend on the host main-thread stack (8 MiB typical,
    /// smaller on some Android setups); if no thread can be
    /// created — or GRASS_NO_DEDICATED_STACK forces it — the
    /// program runs inline with a budget derived from the
    /// actual host stack limit.
    ///
    /// `extra` is the estimated frame size of a callee about to
    /// be called (0 at function entry): the check trips when
    /// used + extra exceeds the budget. The pre-call form is
    /// what keeps the overflow transfer safe: return_call is
    /// unavailable here (Cranelift only allows it under
    /// CallConv::Tail, not SystemV/AAPCS), and a plain call
    /// pushes a return address at SP-8, which faults past the
    /// growable stack when a single frame jumps far beyond the
    /// budget. Checking in the caller, whose frame is mapped,
    /// means the entry guard only ever trips by the estimate's
    /// small undercount, with ample stack left for the helper.
    fn emit_stack_guard(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        extra: i64,
    ) {
        let Some(base_id) = self.stack_base else {
            return;
        };
        let local = module.declare_data_in_func(base_id, builder.func);
        let base_ptr = builder.ins().symbol_value(self.pointer_ty, local);
        let base = builder
            .ins()
            .load(types::I64, MemFlagsData::new(), base_ptr, 0);
        let bottom = self.frame_bottom(builder);
        let used = builder.ins().isub(base, bottom);
        let budget_local = module.declare_data_in_func(
            self.stack_budget.expect("stack budget declared"),
            builder.func,
        );
        let budget_ptr = builder.ins().symbol_value(self.pointer_ty, budget_local);
        let budget = builder
            .ins()
            .load(types::I64, MemFlagsData::new(), budget_ptr, 0);
        let threshold = builder.ins().iadd_imm_s(budget, -extra);
        let over = builder
            .ins()
            .icmp(IntCC::SignedGreaterThan, used, threshold);
        let over_block = builder.create_block();
        let ok_block = builder.create_block();
        builder.ins().brif(over, over_block, &[], ok_block, &[]);
        builder.switch_to_block(over_block);
        builder.seal_block(over_block);
        builder
            .ins()
            .call(self.stack_overflow_ref.expect("stack helper declared"), &[]);
        builder.ins().jump(ok_block, &[]);
        builder.switch_to_block(ok_block);
        builder.seal_block(ok_block);
    }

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
                let fmt_ptr = self.string_ptr(builder, module, "%lld\n");
                builder.ins().call(self.printf_ref, &[fmt_ptr, value]);
            }
            IrType::Float => {
                // Deterministic shortest-round-trip printing
                // via the float runtime (CP5): variadic printf
                // with an f64 cannot be emitted safely through
                // Cranelift's fixed signatures (x86_64 AL).
                let newline = builder.ins().iconst(types::I64, 1);
                builder.ins().call(
                    self.float_print_ref.expect("float runtime declared"),
                    &[value, newline],
                );
            }
            IrType::Bool => {
                let cond = builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0);
                let true_ptr = self.string_ptr(builder, module, "true");
                let false_ptr = self.string_ptr(builder, module, "false");
                let ptr = builder.ins().select(cond, true_ptr, false_ptr);
                builder.ins().call(self.puts_ref, &[ptr]);
            }
            IrType::Array(elem) => {
                let len = builder
                    .ins()
                    .load(types::I64, MemFlagsData::new(), value, 8);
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
                let sep_block = builder.create_block();
                let elem_block = builder.create_block();
                let not_first = builder.ins().icmp_imm_s(IntCC::NotEqual, i, 0);
                builder
                    .ins()
                    .brif(not_first, sep_block, &[], elem_block, &[]);
                builder.switch_to_block(sep_block);
                builder.seal_block(sep_block);
                self.emit_putchar(builder, ',' as i64);
                self.emit_putchar(builder, ' ' as i64);
                builder.ins().jump(elem_block, &[]);
                builder.switch_to_block(elem_block);
                builder.seal_block(elem_block);
                let offset = builder.ins().imul_imm_s(i, 8);
                let addr = builder.ins().iadd(value, offset);
                let elem_val = builder
                    .ins()
                    .load(types::I64, MemFlagsData::new(), addr, 32);
                self.emit_print_elem(builder, module, elem_val, &elem);
                let next = builder.ins().iadd_imm_s(i, 1);
                builder.ins().jump(header, &[BlockArg::Value(next)]);
                builder.seal_block(header);
                builder.switch_to_block(exit);
                builder.seal_block(exit);
                self.emit_putchar(builder, ']' as i64);
                self.emit_putchar(builder, '\n' as i64);
            }
            IrType::Map(elem) => {
                // {"a": 1, "b": 2} in insertion order; keys quoted
                // and escaped by the print-key helper, values one
                // level like array elements.
                let len = builder
                    .ins()
                    .load(types::I64, MemFlagsData::new(), value, 8);
                let entries = builder
                    .ins()
                    .load(types::I64, MemFlagsData::new(), value, 32);
                self.emit_putchar(builder, '{' as i64);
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
                let sep_block = builder.create_block();
                let elem_block = builder.create_block();
                let not_first = builder.ins().icmp_imm_s(IntCC::NotEqual, i, 0);
                builder
                    .ins()
                    .brif(not_first, sep_block, &[], elem_block, &[]);
                builder.switch_to_block(sep_block);
                builder.seal_block(sep_block);
                self.emit_putchar(builder, ',' as i64);
                self.emit_putchar(builder, ' ' as i64);
                builder.ins().jump(elem_block, &[]);
                builder.switch_to_block(elem_block);
                builder.seal_block(elem_block);
                let offset = builder.ins().imul_imm_s(i, 16);
                let addr = builder.ins().iadd(entries, offset);
                let key_val = builder.ins().load(types::I64, MemFlagsData::new(), addr, 0);
                builder.ins().call(
                    self.print_key_ref.expect("print-key helper declared"),
                    &[key_val],
                );
                self.emit_putchar(builder, ':' as i64);
                self.emit_putchar(builder, ' ' as i64);
                let elem_val = builder.ins().load(types::I64, MemFlagsData::new(), addr, 8);
                self.emit_print_elem(builder, module, elem_val, &elem);
                let next = builder.ins().iadd_imm_s(i, 1);
                builder.ins().jump(header, &[BlockArg::Value(next)]);
                builder.seal_block(header);
                builder.switch_to_block(exit);
                builder.seal_block(exit);
                self.emit_putchar(builder, '}' as i64);
                self.emit_putchar(builder, '\n' as i64);
            }
            IrType::Json => {
                // print(json) is the compact stringify form.
                let call = builder.ins().call(
                    self.json_stringify_ref.expect("json runtime declared"),
                    &[value],
                );
                let text = builder.inst_results(call)[0];
                builder.ins().call(self.puts_ref, &[text]);
            }
            IrType::Unknown => {
                unreachable!("typechecker must reject printing an unknown-typed value")
            }
        }
        // Flush after each print (v3.4): merged-pipe ordering
        // against a later fatal/eprint, and a long-running
        // monitor's lines reach a pipe/cron log promptly
        // instead of sitting in the stdio buffer.
        let stdout_local = module.declare_data_in_func(self.stdout_id, builder.func);
        let stdout_addr = builder.ins().symbol_value(self.pointer_ty, stdout_local);
        let stdout_ptr = builder
            .ins()
            .load(self.pointer_ty, MemFlagsData::new(), stdout_addr, 0);
        builder.ins().call(self.fflush_ref, &[stdout_ptr]);
    }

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
                builder.ins().call(self.printf_ref, &[fmt_ptr, value]);
            }
            IrType::Float => {
                let newline = builder.ins().iconst(types::I64, 0);
                builder.ins().call(
                    self.float_print_ref.expect("float runtime declared"),
                    &[value, newline],
                );
            }
            IrType::Str => {
                let fmt_ptr = self.string_ptr(builder, module, "%s");
                builder.ins().call(self.printf_ref, &[fmt_ptr, value]);
            }
            IrType::Bool => {
                let cond = builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0);
                let true_ptr = self.string_ptr(builder, module, "true");
                let false_ptr = self.string_ptr(builder, module, "false");
                let ptr = builder.ins().select(cond, true_ptr, false_ptr);
                let fmt_ptr = self.string_ptr(builder, module, "%s");
                builder.ins().call(self.printf_ref, &[fmt_ptr, ptr]);
            }
            IrType::Json => {
                let call = builder.ins().call(
                    self.json_stringify_ref.expect("json runtime declared"),
                    &[value],
                );
                let text = builder.inst_results(call)[0];
                let fmt_ptr = self.string_ptr(builder, module, "%s");
                builder.ins().call(self.printf_ref, &[fmt_ptr, text]);
            }
            IrType::Array(_) | IrType::Map(_) | IrType::Unknown => {
                unreachable!("typechecker must reject printing nested or unknown-typed containers")
            }
        }
    }

    fn emit_block(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        instrs: &[IrInstr],
    ) {
        for instr in instrs {
            match instr {
                IrInstr::Store { slot, value } => {
                    let v = self.emit_expr(builder, module, value);
                    self.store_slot(builder, *slot, v);
                }
                IrInstr::Retain { slot } => {
                    let ptr = self.load_slot(builder, *slot);
                    self.emit_retain(builder, ptr);
                }
                IrInstr::Release { slot } => {
                    let ptr = self.load_slot(builder, *slot);
                    builder
                        .ins()
                        .call(self.release_ref.expect("release helper declared"), &[ptr]);
                    // Null the slot: a later release of the same
                    // slot (loop re-entry) must be a no-op.
                    let zero = builder.ins().iconst(types::I64, 0);
                    self.store_slot(builder, *slot, zero);
                }
                IrInstr::RetainCond { slot, tag } => {
                    let tag_v = self.load_slot(builder, *tag);
                    let cond = builder
                        .ins()
                        .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, tag_v, 0);
                    let do_block = builder.create_block();
                    let skip = builder.create_block();
                    builder.ins().brif(cond, do_block, &[], skip, &[]);
                    builder.switch_to_block(do_block);
                    builder.seal_block(do_block);
                    let ptr = self.load_slot(builder, *slot);
                    self.emit_retain(builder, ptr);
                    builder.ins().jump(skip, &[]);
                    builder.switch_to_block(skip);
                    builder.seal_block(skip);
                }
                IrInstr::ReleaseCond { slot, tag } => {
                    let tag_v = self.load_slot(builder, *tag);
                    let cond = builder
                        .ins()
                        .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, tag_v, 0);
                    let do_block = builder.create_block();
                    let skip = builder.create_block();
                    builder.ins().brif(cond, do_block, &[], skip, &[]);
                    builder.switch_to_block(do_block);
                    builder.seal_block(do_block);
                    let ptr = self.load_slot(builder, *slot);
                    builder
                        .ins()
                        .call(self.release_ref.expect("release helper declared"), &[ptr]);
                    let zero = builder.ins().iconst(types::I64, 0);
                    self.store_slot(builder, *slot, zero);
                    builder.ins().jump(skip, &[]);
                    builder.switch_to_block(skip);
                    builder.seal_block(skip);
                }
                IrInstr::CallStore {
                    slot,
                    tag,
                    name,
                    args,
                } => {
                    // Pre-call stack check with the callee's
                    // estimated frame (plus stack-passed args):
                    // trips in this mapped frame instead of in a
                    // callee whose frame may extend past the
                    // growable stack. See emit_stack_guard.
                    let est = self.frame_estimates.get(name).copied().unwrap_or(0)
                        + (args.len() as i64) * 8;
                    self.emit_stack_guard(builder, module, est);
                    let func_ref = self.funcs[name];
                    let arg_vals: Vec<Value> = args
                        .iter()
                        .map(|a| self.emit_expr(builder, module, a))
                        .collect();
                    let call = builder.ins().call(func_ref, &arg_vals);
                    let results = builder.inst_results(call).to_vec();
                    self.store_slot(builder, *slot, results[0]);
                    if let Some(ts) = tag {
                        self.store_slot(builder, *ts, results[1]);
                    }
                }
                IrInstr::ArrayLit { slot, elems, shape } => {
                    let values: Vec<Value> = elems
                        .iter()
                        .map(|e| self.emit_expr(builder, module, e))
                        .collect();
                    let shape_v = self.emit_shape(builder, shape);
                    // [rc][len][shape][capacity][elem...]; a
                    // literal is exact-size (capacity = length),
                    // push copies carry spare capacity (CP4).
                    let size = builder
                        .ins()
                        .iconst(types::I64, ((elems.len() + 4) * 8) as i64);
                    let ptr = self.emit_malloc(builder, size);
                    let one = builder.ins().iconst(types::I64, 1);
                    builder.ins().store(MemFlagsData::new(), one, ptr, 0);
                    let len_val = builder.ins().iconst(types::I64, elems.len() as i64);
                    builder.ins().store(MemFlagsData::new(), len_val, ptr, 8);
                    builder.ins().store(MemFlagsData::new(), shape_v, ptr, 16);
                    builder.ins().store(MemFlagsData::new(), len_val, ptr, 24);
                    for (i, v) in values.iter().enumerate() {
                        builder
                            .ins()
                            .store(MemFlagsData::new(), *v, ptr, ((i + 4) * 8) as i32);
                    }
                    self.store_slot(builder, *slot, ptr);
                }
                IrInstr::Push {
                    slot,
                    base,
                    value,
                    shape,
                    reuse_rc,
                } => {
                    let src = self.emit_expr(builder, module, base);
                    let val = self.emit_expr(builder, module, value);
                    let shape_v = self.emit_shape(builder, shape);
                    let len = builder.ins().load(types::I64, MemFlagsData::new(), src, 8);
                    let base_shape = builder.ins().load(types::I64, MemFlagsData::new(), src, 16);
                    let cap = builder.ins().load(types::I64, MemFlagsData::new(), src, 24);
                    // CP4: in-place append only when the placement
                    // pass accounted for every reference
                    // (reuse_rc, see ir.rs) and the runtime count
                    // matches exactly with spare capacity; the
                    // result reference retains the block once, so
                    // the base temporary's release (and, for
                    // `a = push(a, v)`, the target slot's release)
                    // still land on the exact count. Every other
                    // case copies, preserving functional semantics
                    // and alias visibility.
                    let reuse_block = builder.create_block();
                    let copy_block = builder.create_block();
                    let merge_block = builder.create_block();
                    builder.append_block_param(merge_block, types::I64);
                    if *reuse_rc != 0 {
                        let rc = builder.ins().load(types::I64, MemFlagsData::new(), src, 0);
                        let unaliased = builder.ins().icmp_imm_s(IntCC::Equal, rc, *reuse_rc);
                        let spare = builder.ins().icmp(IntCC::SignedLessThan, len, cap);
                        let can_reuse = builder.ins().band(unaliased, spare);
                        builder
                            .ins()
                            .brif(can_reuse, reuse_block, &[], copy_block, &[]);
                    } else {
                        builder.ins().jump(copy_block, &[]);
                    }
                    builder.switch_to_block(reuse_block);
                    builder.seal_block(reuse_block);
                    let offset = builder.ins().imul_imm_s(len, 8);
                    let addr = builder.ins().iadd(src, offset);
                    builder.ins().store(MemFlagsData::new(), val, addr, 32);
                    let new_len = builder.ins().iadd_imm_s(len, 1);
                    builder.ins().store(MemFlagsData::new(), new_len, src, 8);
                    builder.ins().store(MemFlagsData::new(), shape_v, src, 16);
                    self.emit_retain(builder, src);
                    builder.ins().jump(merge_block, &[BlockArg::Value(src)]);
                    // Copy path: capacity doubles the new length
                    // (at least 4), so repeated self-assignment
                    // push is amortized O(1) per append instead
                    // of O(n) copying each time.
                    builder.switch_to_block(copy_block);
                    builder.seal_block(copy_block);
                    let new_len = builder.ins().iadd_imm_s(len, 1);
                    let doubled = builder.ins().imul_imm_s(new_len, 2);
                    let small = builder.ins().icmp_imm_s(IntCC::SignedLessThan, doubled, 4);
                    let four = builder.ins().iconst(types::I64, 4);
                    let new_cap = builder.ins().select(small, four, doubled);
                    let words = builder.ins().iadd_imm_s(new_cap, 4);
                    let size = builder.ins().imul_imm_s(words, 8);
                    let dst = self.emit_malloc(builder, size);
                    let old_words = builder.ins().iadd_imm_s(len, 4);
                    let old_size = builder.ins().imul_imm_s(old_words, 8);
                    builder.ins().call(
                        self.memcpy_ref.expect("memcpy declared"),
                        &[dst, src, old_size],
                    );
                    let one = builder.ins().iconst(types::I64, 1);
                    builder.ins().store(MemFlagsData::new(), one, dst, 0);
                    builder.ins().store(MemFlagsData::new(), new_len, dst, 8);
                    builder.ins().store(MemFlagsData::new(), shape_v, dst, 16);
                    builder.ins().store(MemFlagsData::new(), new_cap, dst, 24);
                    // Retain copied elements when they are counted
                    // references (base shape >= 2).
                    let header = builder.create_block();
                    builder.append_block_param(header, types::I64);
                    let body = builder.create_block();
                    builder.append_block_param(body, types::I64);
                    let exit = builder.create_block();
                    let zero = builder.ins().iconst(types::I64, 0);
                    builder.ins().jump(header, &[BlockArg::Value(zero)]);
                    builder.switch_to_block(header);
                    let i = builder.block_params(header)[0];
                    let cond = builder.ins().icmp(IntCC::SignedLessThan, i, len);
                    let counted =
                        builder
                            .ins()
                            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, base_shape, 2);
                    let both = builder.ins().band(cond, counted);
                    builder
                        .ins()
                        .brif(both, body, &[BlockArg::Value(i)], exit, &[]);
                    builder.switch_to_block(body);
                    let i = builder.block_params(body)[0];
                    let offset = builder.ins().imul_imm_s(i, 8);
                    let addr = builder.ins().iadd(dst, offset);
                    let elem = builder
                        .ins()
                        .load(types::I64, MemFlagsData::new(), addr, 32);
                    self.emit_retain(builder, elem);
                    let next = builder.ins().iadd_imm_s(i, 1);
                    builder.ins().jump(header, &[BlockArg::Value(next)]);
                    builder.seal_block(header);
                    builder.seal_block(body);
                    builder.switch_to_block(exit);
                    builder.seal_block(exit);
                    let offset = builder.ins().imul_imm_s(len, 8);
                    let addr = builder.ins().iadd(dst, offset);
                    builder.ins().store(MemFlagsData::new(), val, addr, 32);
                    builder.ins().jump(merge_block, &[BlockArg::Value(dst)]);
                    builder.switch_to_block(merge_block);
                    builder.seal_block(merge_block);
                    let result = builder.block_params(merge_block)[0];
                    self.store_slot(builder, *slot, result);
                }
                IrInstr::BoundsCheck { slot, index } => {
                    let ptr = self.load_slot(builder, *slot);
                    let idx = self.emit_expr(builder, module, index);
                    self.emit_bounds_check(builder, ptr, idx);
                }
                IrInstr::IndexStore {
                    slot,
                    index,
                    value,
                    shape,
                } => {
                    let ptr = self.load_slot(builder, *slot);
                    let idx = self.emit_expr(builder, module, index);
                    let v = self.emit_expr(builder, module, value);
                    let new_shape = self.emit_shape(builder, shape);
                    let old_shape = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 16);
                    // Release the old element when elements are
                    // counted references (shape >= 2). The new value
                    // was already retained by the placement pass,
                    // so storing an element into itself is safe.
                    let offset = builder.ins().imul_imm_s(idx, 8);
                    let addr = builder.ins().iadd(ptr, offset);
                    let old = builder
                        .ins()
                        .load(types::I64, MemFlagsData::new(), addr, 32);
                    let counted =
                        builder
                            .ins()
                            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, old_shape, 2);
                    let rel_block = builder.create_block();
                    let ok_block = builder.create_block();
                    builder.ins().brif(counted, rel_block, &[], ok_block, &[]);
                    builder.switch_to_block(rel_block);
                    builder.seal_block(rel_block);
                    builder
                        .ins()
                        .call(self.release_ref.expect("release helper declared"), &[old]);
                    builder.ins().jump(ok_block, &[]);
                    builder.switch_to_block(ok_block);
                    builder.seal_block(ok_block);
                    let offset = builder.ins().imul_imm_s(idx, 8);
                    let addr = builder.ins().iadd(ptr, offset);
                    builder.ins().store(MemFlagsData::new(), v, addr, 32);
                    builder.ins().store(MemFlagsData::new(), new_shape, ptr, 16);
                }
                IrInstr::MapLit {
                    slot,
                    entries,
                    shape,
                } => {
                    let entry_values: Vec<(Value, Value)> = entries
                        .iter()
                        .map(|(k, v)| {
                            (
                                self.emit_expr(builder, module, k),
                                self.emit_expr(builder, module, v),
                            )
                        })
                        .collect();
                    let shape_v = self.emit_shape(builder, shape);
                    // Header block
                    // [rc][len][shape][capacity][entries][index]
                    // plus an entries buffer sized for the literal
                    // (at least 4, so the first inserts do not grow).
                    // The hash index starts null; map_put builds it
                    // at 16 entries (CP4).
                    let capacity = entries.len().max(4) as i64;
                    let header_size = builder.ins().iconst(types::I64, 48);
                    let ptr = self.emit_malloc(builder, header_size);
                    let entries_size = builder.ins().iconst(types::I64, capacity * 16);
                    let entries_ptr = self.emit_malloc(builder, entries_size);
                    let one = builder.ins().iconst(types::I64, 1);
                    builder.ins().store(MemFlagsData::new(), one, ptr, 0);
                    let zero = builder.ins().iconst(types::I64, 0);
                    builder.ins().store(MemFlagsData::new(), zero, ptr, 8);
                    builder.ins().store(MemFlagsData::new(), shape_v, ptr, 16);
                    let cap_val = builder.ins().iconst(types::I64, capacity);
                    builder.ins().store(MemFlagsData::new(), cap_val, ptr, 24);
                    builder
                        .ins()
                        .store(MemFlagsData::new(), entries_ptr, ptr, 32);
                    builder.ins().store(MemFlagsData::new(), zero, ptr, 40);
                    self.store_slot(builder, *slot, ptr);
                    // One put per entry: keys are copied, duplicate
                    // keys update (releasing the old value) and keep
                    // their first insertion position.
                    for (key, value) in entry_values {
                        builder.ins().call(
                            self.map_put_ref.expect("map_put helper declared"),
                            &[ptr, key, value, shape_v],
                        );
                    }
                }
                IrInstr::MapPut {
                    map_slot,
                    key,
                    value,
                    shape,
                } => {
                    let map = self.load_slot(builder, *map_slot);
                    let key_v = self.emit_expr(builder, module, key);
                    let value_v = self.emit_expr(builder, module, value);
                    let shape_v = self.emit_shape(builder, shape);
                    builder.ins().call(
                        self.map_put_ref.expect("map_put helper declared"),
                        &[map, key_v, value_v, shape_v],
                    );
                }
                IrInstr::MapKeyAt {
                    slot,
                    map_slot,
                    index_slot,
                } => {
                    let map = self.load_slot(builder, *map_slot);
                    let idx = self.load_slot(builder, *index_slot);
                    let entries = builder.ins().load(types::I64, MemFlagsData::new(), map, 32);
                    let offset = builder.ins().imul_imm_s(idx, 16);
                    let addr = builder.ins().iadd(entries, offset);
                    let key = builder.ins().load(types::I64, MemFlagsData::new(), addr, 0);
                    let call = builder
                        .ins()
                        .call(self.intern_ref.expect("intern helper declared"), &[key]);
                    let interned = builder.inst_results(call)[0];
                    self.store_slot(builder, *slot, interned);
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
                    self.emit_block(builder, module, cond_instrs);
                    let cond_val = self.emit_expr(builder, module, cond);
                    builder.ins().brif(cond_val, body_block, &[], exit, &[]);
                    builder.switch_to_block(body_block);
                    self.loops.push((exit, header));
                    self.emit_block(builder, module, body);
                    self.loops.pop();
                    builder.ins().jump(header, &[]);
                    builder.seal_block(header);
                    builder.seal_block(body_block);
                    builder.switch_to_block(exit);
                    builder.seal_block(exit);
                }
                IrInstr::Break => {
                    let (exit, _) = *self.loops.last().expect("break inside a loop");
                    builder.ins().jump(exit, &[]);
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
                IrInstr::Return { value, tag } => {
                    let v = self.emit_expr(builder, module, value);
                    match tag {
                        Some(tag_expr) => {
                            let t = self.emit_expr(builder, module, tag_expr);
                            builder.ins().return_(&[v, t]);
                        }
                        None => {
                            builder.ins().return_(&[v]);
                        }
                    }
                    let dead = builder.create_block();
                    builder.switch_to_block(dead);
                    builder.seal_block(dead);
                }
            }
        }
    }
}

#[derive(Default)]
struct Needs {
    fmt_int: bool,
    fmt_int_bare: bool,
    fmt_str_bare: bool,
    bool_strs: bool,
    malloc: bool,
    release: bool,
    strlen: bool,
    putchar: bool,
    bounds: bool,
    memcpy: bool,
    /// Any map operation: map helpers + their libc needs.
    map: bool,
    /// For-loop over map keys: the intern helper + its table.
    intern: bool,
    /// Printing a map: the quoted/escaped key helper.
    print_key: bool,
    /// Any json_* builtin or printing a JSON value: the embedded
    /// C JSON runtime is written out and linked in.
    json: bool,
    /// Any http_* builtin: the embedded C HTTP runtime is
    /// written out and linked with -lssl -lcrypto.
    http: bool,
    /// Any usable-pack builtin: the embedded C sys runtime
    /// is written out and linked in (libc only).
    sys: bool,
    /// Printing a float (or float array/map elements) or
    /// float `%`: the embedded C float runtime (CP5) is
    /// written out and linked with -lm. Plain float
    /// arithmetic/conversions/comparisons need none of it.
    float: bool,
    /// Any clone(...): the embedded C clone runtime is
    /// written out and linked in, with the JSON runtime
    /// alongside for JSON children (v3.16).
    clone: bool,
}

fn collect_expr(expr: &IrExpr, strings: &mut std::collections::HashSet<String>, needs: &mut Needs) {
    match expr {
        IrExpr::Str(s) => {
            strings.insert(s.clone());
        }
        IrExpr::Neg { value, .. } => collect_expr(value, strings, needs),
        IrExpr::Bin {
            op,
            left,
            right,
            is_float,
            ..
        } => {
            if *is_float && matches!(op, IrBinOp::Mod) {
                needs.float = true;
            }
            collect_expr(left, strings, needs);
            collect_expr(right, strings, needs);
        }
        IrExpr::Index { array, index, .. } => {
            needs.bounds = true;
            collect_expr(array, strings, needs);
            collect_expr(index, strings, needs);
        }
        IrExpr::Len { value, is_string } => {
            if *is_string {
                needs.strlen = true;
            }
            collect_expr(value, strings, needs);
        }
        IrExpr::Clone { .. } => {
            needs.clone = true;
            needs.json = true;
            needs.malloc = true;
            needs.release = true;
        }
        IrExpr::MapGet { .. } | IrExpr::MapHas { .. } | IrExpr::MapDel { .. } => {
            needs.map = true;
            needs.malloc = true;
            needs.release = true;
        }
        IrExpr::JsonCall { .. } => {
            needs.json = true;
            needs.malloc = true;
            needs.release = true;
        }
        IrExpr::HttpCall { .. } => {
            needs.http = true;
            needs.malloc = true;
            needs.release = true;
        }
        IrExpr::SysCall { op, ty, .. } => {
            // Float conversions are native fcvt (CP5): they
            // must not drag in the sys runtime. Math (v1.2)
            // drags in the float runtime, except int
            // abs/min/max and the PI/E constants.
            if matches!(
                op,
                SysOp::Pow
                    | SysOp::Sqrt
                    | SysOp::Log
                    | SysOp::Exp
                    | SysOp::Floor
                    | SysOp::Ceil
                    | SysOp::Round
                    | SysOp::Sin
                    | SysOp::Cos
                    | SysOp::Tan
                    | SysOp::Atan2
            ) || (matches!(op, SysOp::Abs | SysOp::Min | SysOp::Max) && *ty == IrType::Float)
            {
                needs.float = true;
            } else if matches!(op, SysOp::FloatToString) {
                needs.float = true;
                needs.malloc = true;
                needs.release = true;
            } else if !matches!(
                op,
                SysOp::ToFloat
                    | SysOp::FloatToInt
                    | SysOp::MathPi
                    | SysOp::MathE
                    | SysOp::Abs
                    | SysOp::Min
                    | SysOp::Max
            ) {
                needs.sys = true;
                needs.malloc = true;
                needs.release = true;
            }
        }
        _ => {}
    }
}

fn collect_instrs(
    instrs: &[IrInstr],
    strings: &mut std::collections::HashSet<String>,
    needs: &mut Needs,
) {
    for instr in instrs {
        match instr {
            IrInstr::Retain { .. } | IrInstr::RetainCond { .. } => {}
            IrInstr::Release { .. } | IrInstr::ReleaseCond { .. } => needs.release = true,
            IrInstr::Store { value, .. } => collect_expr(value, strings, needs),
            IrInstr::CallStore { args, .. } => {
                for a in args {
                    collect_expr(a, strings, needs);
                }
            }
            IrInstr::ArrayLit { elems, .. } => {
                needs.malloc = true;
                needs.release = true;
                for e in elems {
                    collect_expr(e, strings, needs);
                }
            }
            IrInstr::MapLit { entries, .. } => {
                needs.malloc = true;
                needs.release = true;
                needs.map = true;
                for (k, v) in entries {
                    collect_expr(k, strings, needs);
                    collect_expr(v, strings, needs);
                }
            }
            IrInstr::Push { base, value, .. } => {
                needs.malloc = true;
                needs.memcpy = true;
                needs.release = true;
                collect_expr(base, strings, needs);
                collect_expr(value, strings, needs);
            }
            IrInstr::BoundsCheck { index, .. } => {
                needs.bounds = true;
                collect_expr(index, strings, needs);
            }
            IrInstr::IndexStore { index, value, .. } => {
                needs.bounds = true;
                needs.release = true;
                collect_expr(index, strings, needs);
                collect_expr(value, strings, needs);
            }
            IrInstr::MapPut { key, value, .. } => {
                needs.malloc = true;
                needs.release = true;
                needs.map = true;
                collect_expr(key, strings, needs);
                collect_expr(value, strings, needs);
            }
            IrInstr::MapKeyAt { .. } => {
                needs.malloc = true;
                needs.intern = true;
            }
            IrInstr::Print { value } => {
                collect_expr(value, strings, needs);
                match value.ty() {
                    IrType::Int => needs.fmt_int = true,
                    IrType::Float => needs.float = true,
                    IrType::Bool => needs.bool_strs = true,
                    IrType::Array(elem) | IrType::Map(elem) => {
                        needs.putchar = true;
                        if matches!(value.ty(), IrType::Map(_)) {
                            needs.print_key = true;
                        }
                        match *elem {
                            IrType::Int => needs.fmt_int_bare = true,
                            IrType::Float => needs.float = true,
                            IrType::Str => needs.fmt_str_bare = true,
                            IrType::Bool => {
                                needs.fmt_str_bare = true;
                                needs.bool_strs = true;
                            }
                            IrType::Array(_) | IrType::Map(_) | IrType::Json | IrType::Unknown => {}
                        }
                    }
                    IrType::Json => {
                        needs.json = true;
                        needs.malloc = true;
                        needs.release = true;
                    }
                    IrType::Str | IrType::Unknown => {}
                }
                // Array/map elements that are JSON values print
                // via stringify too.
                if let IrType::Array(elem) | IrType::Map(elem) = value.ty() {
                    if matches!(*elem, IrType::Json) {
                        needs.json = true;
                        needs.malloc = true;
                        needs.release = true;
                        needs.fmt_str_bare = true;
                    }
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
            IrInstr::Return { value, tag } => {
                collect_expr(value, strings, needs);
                if let Some(t) = tag {
                    collect_expr(t, strings, needs);
                }
            }
        }
    }
}

fn define_string(module: &mut ObjectModule, name: &str, text: &str) -> Result<DataId, String> {
    let data_id = module
        .declare_data(name, Linkage::Local, false, false)
        .map_err(|e| format!("declare string data: {}", e))?;
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let mut data_desc = DataDescription::new();
    data_desc.define(bytes.into_boxed_slice());
    module
        .define_data(data_id, &data_desc)
        .map_err(|e| format!("define string data: {}", e))?;
    Ok(data_id)
}

fn slot_count(func: &crate::ir::IrFunction) -> usize {
    fn expr_max(expr: &IrExpr, max: &mut usize) {
        match expr {
            IrExpr::Var { slot, .. } => *max = (*max).max(slot + 1),
            IrExpr::Neg { value, .. } => expr_max(value, max),
            IrExpr::Bin { left, right, .. } => {
                expr_max(left, max);
                expr_max(right, max);
            }
            IrExpr::Index { array, index, .. } => {
                expr_max(array, max);
                expr_max(index, max);
            }
            IrExpr::Len { value, .. } => expr_max(value, max),
            IrExpr::MapGet {
                map_slot, key_slot, ..
            }
            | IrExpr::MapHas { map_slot, key_slot }
            | IrExpr::MapDel { map_slot, key_slot } => {
                *max = (*max).max(map_slot + 1).max(key_slot + 1);
            }
            IrExpr::JsonCall { args, .. }
            | IrExpr::HttpCall { args, .. }
            | IrExpr::SysCall { args, .. } => {
                for slot in args {
                    *max = (*max).max(slot + 1);
                }
            }
            IrExpr::Clone { slot, tag_slot, .. } => {
                *max = (*max).max(slot + 1).max(tag_slot + 1);
            }
            IrExpr::TagFromShape { container_slot } => *max = (*max).max(container_slot + 1),
            IrExpr::ShapeOf { slot } => *max = (*max).max(slot + 1),
            _ => {}
        }
    }
    fn shape_max(spec: &ShapeSpec, max: &mut usize) {
        if let ShapeSpec::FromTag { tag, .. } = spec {
            *max = (*max).max(tag + 1);
        }
    }
    fn instrs_max(instrs: &[IrInstr], max: &mut usize) {
        for instr in instrs {
            match instr {
                IrInstr::Retain { slot }
                | IrInstr::Release { slot }
                | IrInstr::BoundsCheck { slot, .. } => {
                    *max = (*max).max(slot + 1);
                    if let IrInstr::BoundsCheck { index, .. } = instr {
                        expr_max(index, max);
                    }
                }
                IrInstr::RetainCond { slot, tag } | IrInstr::ReleaseCond { slot, tag } => {
                    *max = (*max).max(slot + 1).max(tag + 1);
                }
                IrInstr::Store { slot, value } => {
                    *max = (*max).max(slot + 1);
                    expr_max(value, max);
                }
                IrInstr::CallStore {
                    slot, tag, args, ..
                } => {
                    *max = (*max).max(slot + 1);
                    if let Some(ts) = tag {
                        *max = (*max).max(ts + 1);
                    }
                    for a in args {
                        expr_max(a, max);
                    }
                }
                IrInstr::ArrayLit { slot, elems, shape } => {
                    *max = (*max).max(slot + 1);
                    for e in elems {
                        expr_max(e, max);
                    }
                    shape_max(shape, max);
                }
                IrInstr::MapLit {
                    slot,
                    entries,
                    shape,
                } => {
                    *max = (*max).max(slot + 1);
                    for (k, v) in entries {
                        expr_max(k, max);
                        expr_max(v, max);
                    }
                    shape_max(shape, max);
                }
                IrInstr::Push {
                    slot,
                    base,
                    value,
                    shape,
                    reuse_rc: _,
                } => {
                    *max = (*max).max(slot + 1);
                    expr_max(base, max);
                    expr_max(value, max);
                    shape_max(shape, max);
                }
                IrInstr::IndexStore {
                    slot,
                    index,
                    value,
                    shape,
                } => {
                    *max = (*max).max(slot + 1);
                    expr_max(index, max);
                    expr_max(value, max);
                    shape_max(shape, max);
                }
                IrInstr::MapPut {
                    map_slot,
                    key,
                    value,
                    shape,
                } => {
                    *max = (*max).max(map_slot + 1);
                    expr_max(key, max);
                    expr_max(value, max);
                    shape_max(shape, max);
                }
                IrInstr::MapKeyAt {
                    slot,
                    map_slot,
                    index_slot,
                } => {
                    *max = (*max).max(slot + 1).max(map_slot + 1).max(index_slot + 1);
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
                IrInstr::Return { value, tag } => {
                    expr_max(value, max);
                    if let Some(t) = tag {
                        expr_max(t, max);
                    }
                }
            }
        }
    }
    let mut max = 0;
    for p in &func.params {
        max = max.max(p.slot + 1);
        if let Some(ts) = p.tag {
            max = max.max(ts + 1);
        }
    }
    instrs_max(&func.body, &mut max);
    max
}

/// Estimated stack-frame size of a user function, for the
/// pre-call stack check: explicit slots plus slack for the
/// return address, saved frame pointer/registers, alignment,
/// spill and outgoing-argument areas. Deliberately an
/// overestimate — tripping a few hundred bytes early is
/// harmless, underestimating a huge frame is the segfault
/// this check exists to prevent.
fn frame_estimate(func: &crate::ir::IrFunction) -> i64 {
    (slot_count(func).max(1) as i64) * 8 + 1024
}

/// Lower the IR module to a Cranelift object file at `obj_path`.
pub fn emit_object(ir: &IrModule, obj_path: &Path) -> Result<Vec<&'static RuntimeSpec>, String> {
    let isa = host_isa()?;
    let call_conv = isa.default_call_conv();
    let pointer_ty = isa.pointer_type();

    let builder = ObjectBuilder::new(isa, "grass", cranelift_module::default_libcall_names())
        .map_err(|e| format!("cranelift object builder: {}", e))?;
    let mut module = ObjectModule::new(builder);

    let mut string_set: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut needs = Needs::default();
    // The wrapper/guard is unconditional (audit v2.2.2): gating
    // it on "any function besides main" left a bare main with a
    // huge frame unguarded — 60k locals segfaulted at -s 512
    // instead of tripping cleanly. Every program runs main on
    // the dedicated-stack thread (or the inline fallback).
    let guarded = true;
    for func in &ir.functions {
        collect_instrs(&func.body, &mut string_set, &mut needs);
    }

    let mut puts_sig = Signature::new(call_conv);
    puts_sig.params.push(AbiParam::new(pointer_ty));
    puts_sig.returns.push(AbiParam::new(types::I32));
    let puts_id = module
        .declare_function("puts", Linkage::Import, &puts_sig)
        .map_err(|e| format!("declare puts: {}", e))?;

    let mut printf_sig = Signature::new(call_conv);
    printf_sig.params.push(AbiParam::new(pointer_ty));
    printf_sig.params.push(AbiParam::new(types::I64));
    printf_sig.returns.push(AbiParam::new(types::I32));
    let printf_id = module
        .declare_function("printf", Linkage::Import, &printf_sig)
        .map_err(|e| format!("declare printf: {}", e))?;
    // Fatal runtime messages go to stderr (v3.3.1), never
    // polluting program stdout.
    let mut fprintf_sig = Signature::new(call_conv);
    fprintf_sig.params.push(AbiParam::new(pointer_ty));
    fprintf_sig.params.push(AbiParam::new(pointer_ty));
    fprintf_sig.params.push(AbiParam::new(types::I64));
    fprintf_sig.returns.push(AbiParam::new(types::I32));
    let fprintf_id = module
        .declare_function("fprintf", Linkage::Import, &fprintf_sig)
        .map_err(|e| format!("declare fprintf: {}", e))?;
    let stderr_data_id = module
        .declare_data("stderr", Linkage::Import, true, false)
        .map_err(|e| format!("declare stderr: {}", e))?;
    // fflush(stdout) after each print and before fatal
    // stderr (v3.4 merged-pipe ordering).
    let mut fflush_sig = Signature::new(call_conv);
    fflush_sig.params.push(AbiParam::new(pointer_ty));
    fflush_sig.returns.push(AbiParam::new(types::I32));
    let fflush_id = module
        .declare_function("fflush", Linkage::Import, &fflush_sig)
        .map_err(|e| format!("declare fflush: {}", e))?;
    let stdout_data_id = module
        .declare_data("stdout", Linkage::Import, true, false)
        .map_err(|e| format!("declare stdout: {}", e))?;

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
    // Map index build/rebuild allocates even in a program that
    // only deletes from a parameter map (CP4).
    let malloc_id = if needs.malloc || needs.map {
        Some(declare_libc(
            &mut module,
            "malloc",
            &[types::I64],
            &[pointer_ty],
        )?)
    } else {
        None
    };
    let free_id = if needs.release || needs.map || needs.json || needs.sys {
        Some(declare_libc(&mut module, "free", &[pointer_ty], &[])?)
    } else {
        None
    };
    let strlen_id = if needs.strlen || needs.map || needs.intern {
        Some(declare_libc(
            &mut module,
            "strlen",
            &[pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let putchar_id = if needs.putchar || needs.print_key {
        Some(declare_libc(
            &mut module,
            "putchar",
            &[types::I32],
            &[types::I32],
        )?)
    } else {
        None
    };
    let memcpy_id = if needs.memcpy || needs.map || needs.intern {
        Some(declare_libc(
            &mut module,
            "memcpy",
            &[pointer_ty, pointer_ty, types::I64],
            &[pointer_ty],
        )?)
    } else {
        None
    };
    let memmove_id = if needs.map {
        Some(declare_libc(
            &mut module,
            "memmove",
            &[pointer_ty, pointer_ty, types::I64],
            &[pointer_ty],
        )?)
    } else {
        None
    };
    let strcmp_id = if needs.map || needs.intern {
        Some(declare_libc(
            &mut module,
            "strcmp",
            &[pointer_ty, pointer_ty],
            &[types::I32],
        )?)
    } else {
        None
    };
    // Map hash index (CP4): memset zeroes a fresh index;
    // fopen/fread/fclose draw the per-process hash seed from
    // /dev/urandom with a getpid/time/clock fallback, mirroring
    // json_runtime.c's seeded hashing.
    let memset_id = if needs.map {
        Some(declare_libc(
            &mut module,
            "memset",
            &[pointer_ty, types::I32, types::I64],
            &[pointer_ty],
        )?)
    } else {
        None
    };
    let fopen_id = if needs.map {
        Some(declare_libc(
            &mut module,
            "fopen",
            &[pointer_ty, pointer_ty],
            &[pointer_ty],
        )?)
    } else {
        None
    };
    let fread_id = if needs.map {
        Some(declare_libc(
            &mut module,
            "fread",
            &[pointer_ty, types::I64, types::I64, pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let fclose_id = if needs.map {
        Some(declare_libc(
            &mut module,
            "fclose",
            &[pointer_ty],
            &[types::I32],
        )?)
    } else {
        None
    };
    let getpid_id = if needs.map {
        Some(declare_libc(&mut module, "getpid", &[], &[types::I32])?)
    } else {
        None
    };
    let time_id = if needs.map {
        Some(declare_libc(
            &mut module,
            "time",
            &[pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let clock_id = if needs.map {
        Some(declare_libc(&mut module, "clock", &[], &[types::I64])?)
    } else {
        None
    };
    let exit_id = if needs.bounds || needs.malloc || needs.map || needs.json || guarded {
        Some(declare_libc(&mut module, "exit", &[types::I32], &[])?)
    } else {
        None
    };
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
    let oom_sig = Signature::new(call_conv);
    let oom_id = if needs.malloc || needs.map {
        Some(
            module
                .declare_function("grass.oom", Linkage::Local, &oom_sig)
                .map_err(|e| format!("declare oom helper: {}", e))?,
        )
    } else {
        None
    };
    // Recursion guard: grass.stack_overflow() prints and exits;
    // grass.stack_base holds the wrapper/thread frame address
    // recorded before grass.main runs (main's frame included).
    let stack_overflow_id = if guarded {
        Some(
            module
                .declare_function("grass.stack_overflow", Linkage::Local, &oom_sig)
                .map_err(|e| format!("declare stack_overflow helper: {}", e))?,
        )
    } else {
        None
    };
    let stack_budget_id = if guarded {
        let data_id = module
            .declare_data("grass.stack_budget", Linkage::Local, true, false)
            .map_err(|e| format!("declare stack budget: {}", e))?;
        let mut data_desc = DataDescription::new();
        // Initial budget value; the wrapper always overwrites
        // it (dedicated-thread budget, or inline budget from
        // the host stack limit) before grass.main runs.
        data_desc.define(
            (15i64 * 1024 * 1024 / 2)
                .to_le_bytes()
                .to_vec()
                .into_boxed_slice(),
        );
        module
            .define_data(data_id, &data_desc)
            .map_err(|e| format!("define stack budget: {}", e))?;
        Some(data_id)
    } else {
        None
    };
    let stack_base_id = if guarded {
        let data_id = module
            .declare_data("grass.stack_base", Linkage::Local, true, false)
            .map_err(|e| format!("declare stack base: {}", e))?;
        let mut data_desc = DataDescription::new();
        data_desc.define(vec![0u8; 8].into_boxed_slice());
        module
            .define_data(data_id, &data_desc)
            .map_err(|e| format!("define stack base: {}", e))?;
        Some(data_id)
    } else {
        None
    };
    // Recursive release helper: grass.release(ptr).
    let mut release_sig = Signature::new(call_conv);
    release_sig.params.push(AbiParam::new(pointer_ty));
    let release_id = if needs.release {
        Some(
            module
                .declare_function("grass.release", Linkage::Local, &release_sig)
                .map_err(|e| format!("declare release helper: {}", e))?,
        )
    } else {
        None
    };
    // Map helpers over insertion-ordered entries (CP4):
    // grass.map_find(map, key) -> entry index or -1 (linear scan
    // below 16 entries, seeded-hash index at or above), and
    // get/has/del/put built on it; grass.map_hash(key) is the
    // seeded key hash, grass.map_index_add(map, entry) inserts
    // one entry position into an existing index, and
    // grass.map_index_build(map) (re)builds the index for the
    // current entries (or drops it below the threshold).
    // grass.intern(key) -> process-lifetime key copy for
    // for-loop keys. grass.print_map_key(key) quoted/escaped.
    let declare_helper = |module: &mut ObjectModule,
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
            .declare_function(name, Linkage::Local, &sig)
            .map_err(|e| format!("declare {} helper: {}", name, e))
    };
    let map_find_id = if needs.map {
        Some(declare_helper(
            &mut module,
            "grass.map_find",
            &[pointer_ty, pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let map_get_id = if needs.map {
        Some(declare_helper(
            &mut module,
            "grass.map_get",
            &[pointer_ty, pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let map_has_id = if needs.map {
        Some(declare_helper(
            &mut module,
            "grass.map_has",
            &[pointer_ty, pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let map_del_id = if needs.map {
        Some(declare_helper(
            &mut module,
            "grass.map_del",
            &[pointer_ty, pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let map_put_id = if needs.map {
        Some(declare_helper(
            &mut module,
            "grass.map_put",
            &[pointer_ty, pointer_ty, types::I64, types::I64],
            &[],
        )?)
    } else {
        None
    };
    let map_hash_id = if needs.map {
        Some(declare_helper(
            &mut module,
            "grass.map_hash",
            &[pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let map_index_add_id = if needs.map {
        Some(declare_helper(
            &mut module,
            "grass.map_index_add",
            &[pointer_ty, types::I64],
            &[],
        )?)
    } else {
        None
    };
    let map_index_build_id = if needs.map {
        Some(declare_helper(
            &mut module,
            "grass.map_index_build",
            &[pointer_ty],
            &[],
        )?)
    } else {
        None
    };
    let intern_id = if needs.intern {
        Some(declare_helper(
            &mut module,
            "grass.intern",
            &[pointer_ty],
            &[pointer_ty],
        )?)
    } else {
        None
    };
    let print_key_id = if needs.print_key {
        Some(declare_helper(
            &mut module,
            "grass.print_map_key",
            &[pointer_ty],
            &[],
        )?)
    } else {
        None
    };
    // JSON runtime helpers (v2.2): imported from the embedded C
    // runtime (json_runtime.c), written next to the object and
    // compiled by the same cc invocation at link time, only when
    // the program uses a json_* builtin or prints a JSON value.
    let json_ids: HashMap<JsonOp, cranelift_module::FuncId> = if needs.json {
        let mut ids = HashMap::new();
        for (op, symbol, params) in [
            (JsonOp::Parse, "grass_json_parse", vec![pointer_ty]),
            (JsonOp::Stringify, "grass_json_stringify", vec![pointer_ty]),
            (JsonOp::Kind, "grass_json_kind", vec![pointer_ty]),
            (JsonOp::Get, "grass_json_get", vec![pointer_ty, pointer_ty]),
            (JsonOp::At, "grass_json_at", vec![pointer_ty, types::I64]),
            (JsonOp::Len, "grass_json_len", vec![pointer_ty]),
            (JsonOp::Has, "grass_json_has", vec![pointer_ty, pointer_ty]),
            (JsonOp::AsInt, "grass_json_as_int", vec![pointer_ty]),
            (JsonOp::AsFloat, "grass_json_as_float", vec![pointer_ty]),
            (JsonOp::AsString, "grass_json_as_string", vec![pointer_ty]),
            (JsonOp::AsBool, "grass_json_as_bool", vec![pointer_ty]),
            (JsonOp::IsNull, "grass_json_is_null", vec![pointer_ty]),
            (JsonOp::IsError, "grass_is_error", vec![pointer_ty]),
            (
                JsonOp::ErrorMessage,
                "grass_error_message",
                vec![pointer_ty],
            ),
            (
                JsonOp::WithContext,
                "grass_with_context",
                vec![pointer_ty, pointer_ty],
            ),
            (
                JsonOp::ExpectOk,
                "grass_expect_ok",
                vec![pointer_ty, pointer_ty],
            ),
            (JsonOp::Obj, "grass_json_obj", vec![]),
            (JsonOp::Arr, "grass_json_arr", vec![]),
            (JsonOp::Null, "grass_json_null", vec![]),
            (
                JsonOp::FromString,
                "grass_json_from_string",
                vec![pointer_ty],
            ),
            (JsonOp::FromInt, "grass_json_from_int", vec![types::I64]),
            (JsonOp::FromFloat, "grass_json_from_float", vec![types::I64]),
            (JsonOp::FromBool, "grass_json_from_bool", vec![types::I64]),
            (
                JsonOp::Set,
                "grass_json_set",
                vec![pointer_ty, pointer_ty, pointer_ty],
            ),
            (
                JsonOp::Push,
                "grass_json_push",
                vec![pointer_ty, pointer_ty],
            ),
            (JsonOp::Del, "grass_json_del", vec![pointer_ty, pointer_ty]),
        ] {
            let id = declare_libc(&mut module, symbol, &params, &[types::I64])?;
            ids.insert(op, id);
        }
        ids
    } else {
        HashMap::new()
    };
    // HTTP runtime helpers (v2.3): same embedded-C pattern,
    // linked with -lssl -lcrypto, only for http_* programs.
    let http_ids: HashMap<HttpOp, cranelift_module::FuncId> = if needs.http {
        let mut ids = HashMap::new();
        for (op, symbol, params) in [
            (HttpOp::Get, "grass_http_get", vec![pointer_ty]),
            (
                HttpOp::PostJson,
                "grass_http_post_json",
                vec![pointer_ty, pointer_ty],
            ),
            (
                HttpOp::GetH,
                "grass_http_get_h",
                vec![pointer_ty, pointer_ty],
            ),
            (
                HttpOp::PostJsonH,
                "grass_http_post_json_h",
                vec![pointer_ty, pointer_ty, pointer_ty],
            ),
        ] {
            let id = declare_libc(&mut module, symbol, &params, &[types::I64])?;
            ids.insert(op, id);
        }
        ids
    } else {
        HashMap::new()
    };
    // Usable-pack runtime helpers (v2.4): same embedded-C
    // pattern, libc only, only for programs using them.
    let sys_ids: HashMap<SysOp, cranelift_module::FuncId> = if needs.sys {
        let mut ids = HashMap::new();
        for (op, symbol, params) in [
            (SysOp::Args, "grass_args", vec![]),
            (SysOp::Env, "grass_env", vec![pointer_ty]),
            (SysOp::ReadFile, "grass_read_file", vec![pointer_ty]),
            (
                SysOp::WriteFile,
                "grass_write_file",
                vec![pointer_ty, pointer_ty],
            ),
            (SysOp::SleepMs, "grass_sleep_ms", vec![types::I64]),
            (SysOp::Concat, "grass_concat", vec![pointer_ty, pointer_ty]),
            (
                SysOp::Contains,
                "grass_contains",
                vec![pointer_ty, pointer_ty],
            ),
            (
                SysOp::StartsWith,
                "grass_starts_with",
                vec![pointer_ty, pointer_ty],
            ),
            (SysOp::Trim, "grass_trim", vec![pointer_ty]),
            (SysOp::ToInt, "grass_to_int", vec![pointer_ty]),
            (SysOp::ExitCode, "grass_exit_code", vec![types::I64]),
            (SysOp::Eprint, "grass_eprint", vec![pointer_ty]),
            (SysOp::NowMs, "grass_now_ms", vec![]),
            (SysOp::ToString, "grass_to_string", vec![types::I64]),
            (SysOp::Split, "grass_split", vec![pointer_ty, pointer_ty]),
            (SysOp::Join, "grass_join", vec![pointer_ty, pointer_ty]),
            (SysOp::ListDir, "grass_list_dir", vec![pointer_ty]),
            (
                SysOp::Substring,
                "grass_substring",
                vec![pointer_ty, types::I64, types::I64],
            ),
            (
                SysOp::Replace,
                "grass_replace",
                vec![pointer_ty, pointer_ty, pointer_ty],
            ),
            (
                SysOp::PathJoin,
                "grass_path_join",
                vec![pointer_ty, pointer_ty],
            ),
            (SysOp::FileExists, "grass_file_exists", vec![pointer_ty]),
            (SysOp::Mkdir, "grass_mkdir", vec![pointer_ty]),
            (SysOp::RemoveFile, "grass_remove_file", vec![pointer_ty]),
            (
                SysOp::AppendFile,
                "grass_append_file",
                vec![pointer_ty, pointer_ty],
            ),
            (SysOp::ReadStdin, "grass_read_stdin", vec![]),
            (SysOp::FormatMs, "grass_format_ms", vec![types::I64]),
            (SysOp::StrEq, "grass_str_eq", vec![pointer_ty, pointer_ty]),
            (
                SysOp::Assert,
                "grass_assert",
                vec![types::I64, pointer_ty, pointer_ty],
            ),
            (SysOp::Exec, "grass_exec", vec![pointer_ty, pointer_ty]),
            (SysOp::RngSeed, "grass_rng_seed", vec![types::I64]),
            (SysOp::RngNext, "grass_rng_next", vec![]),
            (SysOp::RngRange, "grass_rng_range", vec![types::I64]),
            (SysOp::RngFloat, "grass_rng_float", vec![]),
        ] {
            let id = declare_libc(&mut module, symbol, &params, &[types::I64])?;
            ids.insert(op, id);
        }
        ids
    } else {
        HashMap::new()
    };
    // Float runtime helpers (v3.10, CP5): same embedded-C
    // pattern, linked with -lm (fmod), only when a program
    // prints a float or uses float `%`. Both take/return the
    // f64 bit pattern in an i64 word, like every scalar.
    let math_ids: HashMap<SysOp, cranelift_module::FuncId> = if needs.float {
        let mut ids = HashMap::new();
        for (op, symbol, arity) in [
            (SysOp::Pow, "grass_math_pow", 2),
            (SysOp::Sqrt, "grass_math_sqrt", 1),
            (SysOp::Log, "grass_math_log", 1),
            (SysOp::Exp, "grass_math_exp", 1),
            (SysOp::Floor, "grass_math_floor", 1),
            (SysOp::Ceil, "grass_math_ceil", 1),
            (SysOp::Round, "grass_math_round", 1),
            (SysOp::Abs, "grass_math_abs", 1),
            (SysOp::Min, "grass_math_min", 2),
            (SysOp::Max, "grass_math_max", 2),
            (SysOp::Sin, "grass_math_sin", 1),
            (SysOp::Cos, "grass_math_cos", 1),
            (SysOp::Tan, "grass_math_tan", 1),
            (SysOp::Atan2, "grass_math_atan2", 2),
        ] {
            let params = vec![types::I64; arity];
            let id = declare_libc(&mut module, symbol, &params, &[types::I64])?;
            ids.insert(op, id);
        }
        ids
    } else {
        HashMap::new()
    };
    let (float_print_id, float_mod_id, float_str_id) = if needs.float {
        (
            Some(declare_libc(
                &mut module,
                "grass_print_float",
                &[types::I64, types::I64],
                &[],
            )?),
            Some(declare_libc(
                &mut module,
                "grass_float_mod",
                &[types::I64, types::I64],
                &[types::I64],
            )?),
            Some(declare_libc(
                &mut module,
                "grass_float_to_string",
                &[types::I64],
                &[types::I64],
            )?),
        )
    } else {
        (None, None, None)
    };
    // clone(x) deep copy (v3.16): embedded clone_runtime.c,
    // libc only; needs.json is set alongside so JSON children
    // clone through grass_json_clone.
    let clone_id = if needs.clone {
        Some(declare_libc(
            &mut module,
            "grass_clone",
            &[types::I64, types::I64],
            &[types::I64],
        )?)
    } else {
        None
    };
    // Program arguments for args() (v2.4): the wrapper stores
    // argc/argv here before grass.main runs; sys_runtime.c
    // reads them. Only declared for sys programs.
    let sys_argc_id = if needs.sys {
        let data_id = module
            .declare_data("grass_sys_argc", Linkage::Export, true, false)
            .map_err(|e| format!("declare sys argc: {}", e))?;
        let mut data_desc = DataDescription::new();
        data_desc.define(vec![0u8; 8].into_boxed_slice());
        module
            .define_data(data_id, &data_desc)
            .map_err(|e| format!("define sys argc: {}", e))?;
        Some(data_id)
    } else {
        None
    };
    let sys_argv_id = if needs.sys {
        let data_id = module
            .declare_data("grass_sys_argv", Linkage::Export, true, false)
            .map_err(|e| format!("declare sys argv: {}", e))?;
        let mut data_desc = DataDescription::new();
        data_desc.define(vec![0u8; 8].into_boxed_slice());
        module
            .define_data(data_id, &data_desc)
            .map_err(|e| format!("define sys argv: {}", e))?;
        Some(data_id)
    } else {
        None
    };
    // Head of the interned-key list, zero-initialized writable data.
    // Per-process map hash seed, zero until first use (CP4).
    let map_seed_id = if needs.map {
        let data_id = module
            .declare_data("grass.map_seed", Linkage::Local, true, false)
            .map_err(|e| format!("declare map seed: {}", e))?;
        let mut data_desc = DataDescription::new();
        data_desc.define(vec![0u8; 8].into_boxed_slice());
        module
            .define_data(data_id, &data_desc)
            .map_err(|e| format!("define map seed: {}", e))?;
        Some(data_id)
    } else {
        None
    };
    let intern_head_id = if needs.intern {
        let data_id = module
            .declare_data("grass.intern_head", Linkage::Local, true, false)
            .map_err(|e| format!("declare intern table: {}", e))?;
        let mut data_desc = DataDescription::new();
        data_desc.define(vec![0u8; 8].into_boxed_slice());
        module
            .define_data(data_id, &data_desc)
            .map_err(|e| format!("define intern table: {}", e))?;
        Some(data_id)
    } else {
        None
    };

    let mut func_ids: HashMap<String, cranelift_module::FuncId> = HashMap::new();
    let mut func_sigs: HashMap<String, Signature> = HashMap::new();
    for func in &ir.functions {
        let mut sig = Signature::new(call_conv);
        if func.name == "main" {
            sig.returns.push(AbiParam::new(types::I32));
        } else {
            for p in &func.params {
                sig.params.push(AbiParam::new(types::I64));
                if p.tag.is_some() {
                    sig.params.push(AbiParam::new(types::I64));
                }
            }
            sig.returns.push(AbiParam::new(types::I64));
            if func.ret_tag {
                sig.returns.push(AbiParam::new(types::I64));
            }
        }
        // `main` is the wrapper below (dedicated-stack thread +
        // recursion guard, unconditional since v2.2.3); the
        // Grass main body is `grass.main`.
        let (linkage, symbol) = if func.name == "main" && !guarded {
            (Linkage::Export, "main")
        } else if func.name == "main" {
            (Linkage::Local, "grass.main")
        } else {
            (Linkage::Local, func.name.as_str())
        };
        let id = module
            .declare_function(symbol, linkage, &sig)
            .map_err(|e| format!("declare function '{}': {}", func.name, e))?;
        func_ids.insert(func.name.clone(), id);
        func_sigs.insert(func.name.clone(), sig);
    }

    // Wrapper + pthread imports for the dedicated-stack main.
    let (main_wrapper_id, main_thread_id, pthread_ids) = if guarded {
        let mut wrapper_sig = Signature::new(call_conv);
        wrapper_sig.params.push(AbiParam::new(types::I32));
        wrapper_sig.params.push(AbiParam::new(pointer_ty));
        wrapper_sig.returns.push(AbiParam::new(types::I32));
        let wrapper_id = module
            .declare_function("main", Linkage::Export, &wrapper_sig)
            .map_err(|e| format!("declare main wrapper: {}", e))?;
        let mut thread_sig = Signature::new(call_conv);
        thread_sig.params.push(AbiParam::new(pointer_ty));
        thread_sig.returns.push(AbiParam::new(pointer_ty));
        let thread_id = module
            .declare_function("grass.main_thread", Linkage::Local, &thread_sig)
            .map_err(|e| format!("declare main thread: {}", e))?;
        let create = declare_libc(
            &mut module,
            "pthread_create",
            &[pointer_ty, pointer_ty, pointer_ty, pointer_ty],
            &[types::I32],
        )?;
        let join = declare_libc(
            &mut module,
            "pthread_join",
            &[types::I64, pointer_ty],
            &[types::I32],
        )?;
        let attr_init = declare_libc(
            &mut module,
            "pthread_attr_init",
            &[pointer_ty],
            &[types::I32],
        )?;
        let attr_setstacksize = declare_libc(
            &mut module,
            "pthread_attr_setstacksize",
            &[pointer_ty, types::I64],
            &[types::I32],
        )?;
        let attr_destroy = declare_libc(
            &mut module,
            "pthread_attr_destroy",
            &[pointer_ty],
            &[types::I32],
        )?;
        // Inline-fallback budget comes from the actual host
        // stack limit (v2.1.6), not an assumed 8 MiB.
        let getrlimit = declare_libc(
            &mut module,
            "getrlimit",
            &[types::I32, pointer_ty],
            &[types::I32],
        )?;
        // Runtime diagnostics go to stderr (v2.1.6).
        let fputs = declare_libc(
            &mut module,
            "fputs",
            &[pointer_ty, pointer_ty],
            &[types::I32],
        )?;
        let stderr_id = module
            .declare_data("stderr", Linkage::Import, true, false)
            .map_err(|e| format!("declare stderr: {}", e))?;
        (
            Some(wrapper_id),
            Some(thread_id),
            Some((
                create,
                join,
                attr_init,
                attr_setstacksize,
                attr_destroy,
                getrlimit,
                fputs,
                stderr_id,
            )),
        )
    } else {
        (None, None, None)
    };
    // GRASS_NO_DEDICATED_STACK forces the inline fallback
    // (see the wrapper definition for the exact semantics).
    let getenv_id = if guarded {
        Some(declare_libc(
            &mut module,
            "getenv",
            &[pointer_ty],
            &[pointer_ty],
        )?)
    } else {
        None
    };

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
    if needs.malloc || needs.map {
        string_set.insert("grass: out of memory\n".to_string());
    }
    if needs.map {
        string_set.insert("grass: key not found: \"%s\"\n".to_string());
        string_set.insert("/dev/urandom".to_string());
        string_set.insert("rb".to_string());
    }
    if guarded {
        string_set.insert("GRASS_NO_DEDICATED_STACK".to_string());
        // fputs to stderr: the message carries its own newline.
        string_set.insert(
            "grass: recursion too deep (stack budget exceeded; split the recursion or use a loop)\n"
                .to_string(),
        );
        string_set.insert(
            "grass: could not wait for the main thread (pthread_join failed)\n".to_string(),
        );
    }
    let mut string_names: Vec<String> = string_set.into_iter().collect();
    string_names.sort();
    let mut defined: HashMap<String, DataId> = HashMap::new();
    for (i, text) in string_names.iter().enumerate() {
        let id = define_string(&mut module, &format!("grass.str.{}", i), text)?;
        defined.insert(text.clone(), id);
    }

    let frontend_config = module.target_config();
    let mut ctx = module.make_context();
    if let (Some(bounds_id), Some(exit_id)) = (bounds_id, exit_id) {
        ctx.func.signature = bounds_sig.clone();
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let fprintf_ref = module.declare_func_in_func(fprintf_id, builder.func);
            let exit_ref = module.declare_func_in_func(exit_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            let (index, len) = (args[0], args[1]);
            let stderr_local = module.declare_data_in_func(stderr_data_id, builder.func);
            let stderr_addr = builder.ins().symbol_value(pointer_ty, stderr_local);
            let stderr_ptr = builder
                .ins()
                .load(pointer_ty, MemFlagsData::new(), stderr_addr, 0);
            emit_flush_stdout(
                &mut builder,
                &mut module,
                fflush_id,
                stdout_data_id,
                pointer_ty,
            );
            for (fmt, value) in [
                ("grass: index %lld out of bounds", index),
                (" (array length %lld)\n", len),
            ] {
                let data_id = defined[fmt];
                let local = module.declare_data_in_func(data_id, builder.func);
                let fmt_ptr = builder.ins().symbol_value(pointer_ty, local);
                builder
                    .ins()
                    .call(fprintf_ref, &[stderr_ptr, fmt_ptr, value]);
            }
            let one = builder.ins().iconst(types::I32, 1);
            builder.ins().call(exit_ref, &[one]);
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(bounds_id, &mut ctx)
            .map_err(|e| format!("define bounds helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    if let (Some(oom_id), Some(exit_id)) = (oom_id, exit_id) {
        ctx.func.signature = oom_sig.clone();
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let fprintf_ref = module.declare_func_in_func(fprintf_id, builder.func);
            let exit_ref = module.declare_func_in_func(exit_id, builder.func);
            let entry = builder.create_block();
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let data_id = defined["grass: out of memory\n"];
            let local = module.declare_data_in_func(data_id, builder.func);
            let msg_ptr = builder.ins().symbol_value(pointer_ty, local);
            let stderr_local = module.declare_data_in_func(stderr_data_id, builder.func);
            let stderr_addr = builder.ins().symbol_value(pointer_ty, stderr_local);
            let stderr_ptr = builder
                .ins()
                .load(pointer_ty, MemFlagsData::new(), stderr_addr, 0);
            let dummy = builder.ins().iconst(types::I64, 0);
            emit_flush_stdout(
                &mut builder,
                &mut module,
                fflush_id,
                stdout_data_id,
                pointer_ty,
            );
            builder
                .ins()
                .call(fprintf_ref, &[stderr_ptr, msg_ptr, dummy]);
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

    // Define grass.stack_overflow(): message to stderr + exit 1
    // (v2.1.6: diagnostics do not pollute program stdout).
    // Called from a function entry whose frame is past the stack
    // budget; never returns (exit), the return_ is for the
    // verifier.
    if let (Some(stack_overflow_id), Some(exit_id), Some((_, _, _, _, _, _, fputs_id, stderr_id))) =
        (stack_overflow_id, exit_id, pthread_ids)
    {
        ctx.func.signature = oom_sig.clone();
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let fputs_ref = module.declare_func_in_func(fputs_id, builder.func);
            let exit_ref = module.declare_func_in_func(exit_id, builder.func);
            let entry = builder.create_block();
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let data_id = defined
                ["grass: recursion too deep (stack budget exceeded; split the recursion or use a loop)\n"];
            let local = module.declare_data_in_func(data_id, builder.func);
            let msg_ptr = builder.ins().symbol_value(pointer_ty, local);
            let stderr_local = module.declare_data_in_func(stderr_id, builder.func);
            let stderr_addr = builder.ins().symbol_value(pointer_ty, stderr_local);
            let stderr_ptr = builder
                .ins()
                .load(pointer_ty, MemFlagsData::new(), stderr_addr, 0);
            emit_flush_stdout(
                &mut builder,
                &mut module,
                fflush_id,
                stdout_data_id,
                pointer_ty,
            );
            builder.ins().call(fputs_ref, &[msg_ptr, stderr_ptr]);
            let one = builder.ins().iconst(types::I32, 1);
            builder.ins().call(exit_ref, &[one]);
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(stack_overflow_id, &mut ctx)
            .map_err(|e| format!("define stack_overflow helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.release(ptr): null-safe, decrement, at zero
    // release counted children (shape >= 2; array elements or map
    // values, plus map key copies) then free. The shape kind bit
    // says which container this block is.
    if let (Some(release_id), Some(free_id)) = (release_id, free_id) {
        ctx.func.signature = release_sig.clone();
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let self_ref = module.declare_func_in_func(release_id, builder.func);
            let free_ref = module.declare_func_in_func(free_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let ptr = builder.block_params(entry)[0];
            let null = builder.ins().icmp_imm_s(IntCC::Equal, ptr, 0);
            let done = builder.create_block();
            let dec_block = builder.create_block();
            builder.ins().brif(null, done, &[], dec_block, &[]);
            builder.switch_to_block(dec_block);
            builder.seal_block(dec_block);
            let rc = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 0);
            let next = builder.ins().iadd_imm_s(rc, -1);
            builder.ins().store(MemFlagsData::new(), next, ptr, 0);
            let zero_rc = builder.ins().icmp_imm_s(IntCC::Equal, next, 0);
            let free_block = builder.create_block();
            builder.ins().brif(zero_rc, free_block, &[], done, &[]);
            builder.switch_to_block(free_block);
            builder.seal_block(free_block);
            let shape = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 16);
            let len = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 8);
            // JSON node (shape >= 4, v2.2; even = branch with
            // depth (shape - 4) / 2, odd 5 = leaf, v3.7):
            // dispatch before the array/map kind-bit logic
            // below, whose counted/kind reading only covers
            // shapes 0..=3.
            let is_json = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, shape, 4);
            let json_block = builder.create_block();
            let container_block = builder.create_block();
            builder
                .ins()
                .brif(is_json, json_block, &[], container_block, &[]);
            builder.switch_to_block(container_block);
            builder.seal_block(container_block);
            let counted = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, shape, 2);
            let one = builder.ins().iconst(types::I64, 1);
            let kind = builder.ins().band(shape, one);
            let is_map = builder.ins().icmp_imm_s(IntCC::Equal, kind, 1);
            let array_block = builder.create_block();
            let map_block = builder.create_block();
            builder.ins().brif(is_map, map_block, &[], array_block, &[]);
            // Array: release counted elements, free the block.
            builder.switch_to_block(array_block);
            builder.seal_block(array_block);
            let header = builder.create_block();
            builder.append_block_param(header, types::I64);
            let body = builder.create_block();
            builder.append_block_param(body, types::I64);
            let exit = builder.create_block();
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(header, &[BlockArg::Value(zero)]);
            builder.switch_to_block(header);
            let i = builder.block_params(header)[0];
            let cond = builder.ins().icmp(IntCC::SignedLessThan, i, len);
            let both = builder.ins().band(cond, counted);
            builder
                .ins()
                .brif(both, body, &[BlockArg::Value(i)], exit, &[]);
            builder.switch_to_block(body);
            let i = builder.block_params(body)[0];
            let offset = builder.ins().imul_imm_s(i, 8);
            let addr = builder.ins().iadd(ptr, offset);
            let elem = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), addr, 32);
            builder.ins().call(self_ref, &[elem]);
            let next_i = builder.ins().iadd_imm_s(i, 1);
            builder.ins().jump(header, &[BlockArg::Value(next_i)]);
            builder.seal_block(header);
            builder.seal_block(body);
            builder.switch_to_block(exit);
            builder.seal_block(exit);
            builder.ins().call(free_ref, &[ptr]);
            builder.ins().jump(done, &[]);
            // JSON node: leaf string payload freed; branch children
            // released (object keys freed first), branch payload
            // freed (object hash index, or 0 for arrays), then the
            // node. Leaf int/bool/null payloads are values, never
            // freed. Layout: [rc][len][shape][kind][payload]
            // [children...]
            builder.switch_to_block(json_block);
            builder.seal_block(json_block);
            let jkind = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 24);
            let is_string = builder.ins().icmp_imm_s(IntCC::Equal, jkind, 3);
            let jstr_block = builder.create_block();
            let jbranch_check = builder.create_block();
            builder
                .ins()
                .brif(is_string, jstr_block, &[], jbranch_check, &[]);
            builder.switch_to_block(jstr_block);
            builder.seal_block(jstr_block);
            let payload = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 32);
            builder.ins().call(free_ref, &[payload]);
            builder.ins().call(free_ref, &[ptr]);
            builder.ins().jump(done, &[]);
            builder.switch_to_block(jbranch_check);
            builder.seal_block(jbranch_check);
            let shape_parity = builder.ins().band_imm_s(shape, 1);
            let is_branch = builder.ins().icmp_imm_s(IntCC::Equal, shape_parity, 0);
            let jloop_header = builder.create_block();
            builder.append_block_param(jloop_header, types::I64);
            let jfree_block = builder.create_block();
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().brif(
                is_branch,
                jloop_header,
                &[BlockArg::Value(zero)],
                jfree_block,
                &[],
            );
            builder.switch_to_block(jloop_header);
            let ji = builder.block_params(jloop_header)[0];
            let jcond = builder.ins().icmp(IntCC::SignedLessThan, ji, len);
            let jbody = builder.create_block();
            builder.append_block_param(jbody, types::I64);
            builder
                .ins()
                .brif(jcond, jbody, &[BlockArg::Value(ji)], jfree_block, &[]);
            builder.switch_to_block(jbody);
            let ji = builder.block_params(jbody)[0];
            let is_object = builder.ins().icmp_imm_s(IntCC::Equal, jkind, 5);
            let jobject_block = builder.create_block();
            let jarray_block = builder.create_block();
            builder
                .ins()
                .brif(is_object, jobject_block, &[], jarray_block, &[]);
            builder.switch_to_block(jobject_block);
            builder.seal_block(jobject_block);
            let joffset = builder.ins().imul_imm_s(ji, 16);
            let jaddr = builder.ins().iadd(ptr, joffset);
            let jkey = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), jaddr, 40);
            builder.ins().call(free_ref, &[jkey]);
            let jchild = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), jaddr, 48);
            builder.ins().call(self_ref, &[jchild]);
            let jnext = builder.ins().iadd_imm_s(ji, 1);
            builder.ins().jump(jloop_header, &[BlockArg::Value(jnext)]);
            builder.switch_to_block(jarray_block);
            builder.seal_block(jarray_block);
            let joffset = builder.ins().imul_imm_s(ji, 8);
            let jaddr = builder.ins().iadd(ptr, joffset);
            let jchild = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), jaddr, 40);
            builder.ins().call(self_ref, &[jchild]);
            let jnext = builder.ins().iadd_imm_s(ji, 1);
            builder.ins().jump(jloop_header, &[BlockArg::Value(jnext)]);
            builder.seal_block(jloop_header);
            builder.seal_block(jbody);
            builder.switch_to_block(jfree_block);
            builder.seal_block(jfree_block);
            // Branch payload is heap-owned (object hash index;
            // 0 for arrays, free(NULL) is a no-op). Gate on
            // shape: leaf int/bool/null nodes also reach here
            // and their payload is a plain value.
            let jpayload = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 32);
            let jzero = builder.ins().iconst(types::I64, 0);
            let j_shape_parity = builder.ins().band_imm_s(shape, 1);
            let j_is_branch = builder.ins().icmp_imm_s(IntCC::Equal, j_shape_parity, 0);
            let jto_free = builder.ins().select(j_is_branch, jpayload, jzero);
            builder.ins().call(free_ref, &[jto_free]);
            builder.ins().call(free_ref, &[ptr]);
            builder.ins().jump(done, &[]);
            // Map: free every key copy, release counted values,
            // free the entries buffer, then the header block.
            builder.switch_to_block(map_block);
            builder.seal_block(map_block);
            let entries = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 32);
            let m_header = builder.create_block();
            builder.append_block_param(m_header, types::I64);
            let m_body = builder.create_block();
            builder.append_block_param(m_body, types::I64);
            let m_exit = builder.create_block();
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(m_header, &[BlockArg::Value(zero)]);
            builder.switch_to_block(m_header);
            let i = builder.block_params(m_header)[0];
            let cond = builder.ins().icmp(IntCC::SignedLessThan, i, len);
            builder
                .ins()
                .brif(cond, m_body, &[BlockArg::Value(i)], m_exit, &[]);
            builder.switch_to_block(m_body);
            let i = builder.block_params(m_body)[0];
            let offset = builder.ins().imul_imm_s(i, 16);
            let addr = builder.ins().iadd(entries, offset);
            let key = builder.ins().load(types::I64, MemFlagsData::new(), addr, 0);
            builder.ins().call(free_ref, &[key]);
            let rel_block = builder.create_block();
            let skip_block = builder.create_block();
            builder.ins().brif(counted, rel_block, &[], skip_block, &[]);
            builder.switch_to_block(rel_block);
            builder.seal_block(rel_block);
            let value = builder.ins().load(types::I64, MemFlagsData::new(), addr, 8);
            builder.ins().call(self_ref, &[value]);
            builder.ins().jump(skip_block, &[]);
            builder.switch_to_block(skip_block);
            builder.seal_block(skip_block);
            let next_i = builder.ins().iadd_imm_s(i, 1);
            builder.ins().jump(m_header, &[BlockArg::Value(next_i)]);
            builder.seal_block(m_header);
            builder.seal_block(m_body);
            builder.switch_to_block(m_exit);
            builder.seal_block(m_exit);
            builder.ins().call(free_ref, &[entries]);
            // Hash index (CP4): one allocation, null below the
            // threshold; free(NULL) is a no-op. It holds entry
            // positions only, no counted references.
            let index = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 40);
            builder.ins().call(free_ref, &[index]);
            builder.ins().call(free_ref, &[ptr]);
            builder.ins().jump(done, &[]);
            builder.switch_to_block(done);
            builder.seal_block(done);
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(release_id, &mut ctx)
            .map_err(|e| format!("define release helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.map_hash(key) -> i64: seeded FNV-1a over the
    // key bytes with a splitmix64 finalizer, mirroring
    // json_runtime.c's hash_bytes so externally supplied keys
    // cannot be precomputed to collide in one bucket. The seed
    // is drawn once per process from /dev/urandom, with the
    // same pointer/time/pid/clock fallback as the JSON runtime.
    if let (
        Some(map_hash_id),
        Some(map_seed_id),
        Some(strlen_id),
        Some(fopen_id),
        Some(fread_id),
        Some(fclose_id),
        Some(getpid_id),
        Some(time_id),
        Some(clock_id),
    ) = (
        map_hash_id,
        map_seed_id,
        strlen_id,
        fopen_id,
        fread_id,
        fclose_id,
        getpid_id,
        time_id,
        clock_id,
    ) {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        sig.returns.push(AbiParam::new(types::I64));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let strlen_ref = module.declare_func_in_func(strlen_id, builder.func);
            let fopen_ref = module.declare_func_in_func(fopen_id, builder.func);
            let fread_ref = module.declare_func_in_func(fread_id, builder.func);
            let fclose_ref = module.declare_func_in_func(fclose_id, builder.func);
            let getpid_ref = module.declare_func_in_func(getpid_id, builder.func);
            let time_ref = module.declare_func_in_func(time_id, builder.func);
            let clock_ref = module.declare_func_in_func(clock_id, builder.func);
            let seed_local = module.declare_data_in_func(map_seed_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let key = builder.block_params(entry)[0];
            let seed_ptr = builder.ins().symbol_value(pointer_ty, seed_local);
            let seed = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), seed_ptr, 0);
            let init_block = builder.create_block();
            let hash_block = builder.create_block();
            builder.append_block_param(hash_block, types::I64);
            let seeded = builder.ins().icmp_imm_s(IntCC::NotEqual, seed, 0);
            builder.ins().brif(
                seeded,
                hash_block,
                &[BlockArg::Value(seed)],
                init_block,
                &[],
            );
            // Draw the seed: /dev/urandom first.
            builder.switch_to_block(init_block);
            builder.seal_block(init_block);
            let buf_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                0,
            ));
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().stack_store(types::I64, zero, buf_slot, 0);
            let path_local = module.declare_data_in_func(defined["/dev/urandom"], builder.func);
            let path_ptr = builder.ins().symbol_value(pointer_ty, path_local);
            let mode_local = module.declare_data_in_func(defined["rb"], builder.func);
            let mode_ptr = builder.ins().symbol_value(pointer_ty, mode_local);
            let call = builder.ins().call(fopen_ref, &[path_ptr, mode_ptr]);
            let file = builder.inst_results(call)[0];
            let read_block = builder.create_block();
            let fallback_block = builder.create_block();
            let opened = builder.ins().icmp_imm_s(IntCC::NotEqual, file, 0);
            builder
                .ins()
                .brif(opened, read_block, &[], fallback_block, &[]);
            builder.switch_to_block(read_block);
            builder.seal_block(read_block);
            let buf_addr = builder.ins().stack_addr(pointer_ty, buf_slot, 0);
            let one = builder.ins().iconst(types::I64, 1);
            let eight = builder.ins().iconst(types::I64, 8);
            let call = builder.ins().call(fread_ref, &[buf_addr, one, eight, file]);
            let got = builder.inst_results(call)[0];
            builder.ins().call(fclose_ref, &[file]);
            let drawn = builder
                .ins()
                .stack_load(types::I64, types::I64, buf_slot, 0);
            let store_seed_block = builder.create_block();
            builder.append_block_param(store_seed_block, types::I64);
            let full_read = builder.ins().icmp_imm_s(IntCC::Equal, got, 8);
            let nonzero = builder.ins().icmp_imm_s(IntCC::NotEqual, drawn, 0);
            let usable = builder.ins().band(full_read, nonzero);
            builder.ins().brif(
                usable,
                store_seed_block,
                &[BlockArg::Value(drawn)],
                fallback_block,
                &[],
            );
            // Fallback seed: address/time/pid/clock, as in the
            // JSON runtime.
            builder.switch_to_block(fallback_block);
            builder.seal_block(fallback_block);
            let null = builder.ins().iconst(types::I64, 0);
            let call = builder.ins().call(time_ref, &[null]);
            let now = builder.inst_results(call)[0];
            let call = builder.ins().call(getpid_ref, &[]);
            let pid32 = builder.inst_results(call)[0];
            let pid = builder.ins().uextend(types::I64, pid32);
            let call = builder.ins().call(clock_ref, &[]);
            let ticks = builder.inst_results(call)[0];
            let mut raw = seed_ptr;
            for (value, mul) in [
                (now, 0x9e37_79b9_7f4a_7c15u64),
                (pid, 0xbf58_476d_1ce4_e5b9),
                (ticks, 0x94d0_49bb_1331_11eb),
            ] {
                let mul_v = builder.ins().iconst(types::I64, mul as i64);
                let term = builder.ins().imul(value, mul_v);
                raw = builder.ins().bxor(raw, term);
            }
            builder
                .ins()
                .jump(store_seed_block, &[BlockArg::Value(raw)]);
            builder.switch_to_block(store_seed_block);
            builder.seal_block(store_seed_block);
            let raw = builder.block_params(store_seed_block)[0];
            let golden = builder
                .ins()
                .iconst(types::I64, 0x9e37_79b9_7f4a_7c15u64 as i64);
            let mixed_in = builder.ins().bxor(raw, golden);
            let mixed = emit_mix64(&mut builder, mixed_in);
            // A zero seed would re-draw on every call and make
            // the index inconsistent; pin it to the constant.
            let is_zero = builder.ins().icmp_imm_s(IntCC::Equal, mixed, 0);
            let seed = builder.ins().select(is_zero, golden, mixed);
            builder.ins().store(MemFlagsData::new(), seed, seed_ptr, 0);
            builder.ins().jump(hash_block, &[BlockArg::Value(seed)]);
            // Hash the key bytes.
            builder.switch_to_block(hash_block);
            builder.seal_block(hash_block);
            let seed = builder.block_params(hash_block)[0];
            let call = builder.ins().call(strlen_ref, &[key]);
            let key_len = builder.inst_results(call)[0];
            let golden = builder
                .ins()
                .iconst(types::I64, 0x9e37_79b9_7f4a_7c15u64 as i64);
            let len_term = builder.ins().imul(key_len, golden);
            let h0 = builder.ins().bxor(seed, len_term);
            let header = builder.create_block();
            builder.append_block_param(header, types::I64);
            builder.append_block_param(header, types::I64);
            let body = builder.create_block();
            builder.append_block_param(body, types::I64);
            builder.append_block_param(body, types::I64);
            let done = builder.create_block();
            builder.append_block_param(done, types::I64);
            let zero = builder.ins().iconst(types::I64, 0);
            builder
                .ins()
                .jump(header, &[BlockArg::Value(zero), BlockArg::Value(h0)]);
            builder.switch_to_block(header);
            let i = builder.block_params(header)[0];
            let h = builder.block_params(header)[1];
            let cond = builder.ins().icmp(IntCC::SignedLessThan, i, key_len);
            builder.ins().brif(
                cond,
                body,
                &[BlockArg::Value(i), BlockArg::Value(h)],
                done,
                &[BlockArg::Value(h)],
            );
            builder.switch_to_block(body);
            builder.seal_block(body);
            let i = builder.block_params(body)[0];
            let h = builder.block_params(body)[1];
            let addr = builder.ins().iadd(key, i);
            let byte = builder.ins().load(types::I8, MemFlagsData::new(), addr, 0);
            let byte64 = builder.ins().uextend(types::I64, byte);
            let h = builder.ins().bxor(h, byte64);
            let prime = builder.ins().iconst(types::I64, 1099511628211);
            let h = builder.ins().imul(h, prime);
            let next_i = builder.ins().iadd_imm_s(i, 1);
            builder
                .ins()
                .jump(header, &[BlockArg::Value(next_i), BlockArg::Value(h)]);
            builder.seal_block(header);
            builder.switch_to_block(done);
            builder.seal_block(done);
            let h = builder.block_params(done)[0];
            let result = emit_mix64(&mut builder, h);
            builder.ins().return_(&[result]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(map_hash_id, &mut ctx)
            .map_err(|e| format!("define map_hash helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.map_index_add(map, entry): insert one entry
    // position into the map's existing hash index (linear
    // probing; the caller guarantees the index exists, has an
    // empty slot, and does not already hold this entry).
    if let (Some(map_index_add_id), Some(map_hash_id)) = (map_index_add_id, map_hash_id) {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        sig.params.push(AbiParam::new(types::I64));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let hash_ref = module.declare_func_in_func(map_hash_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            let (map, entry_idx) = (args[0], args[1]);
            let entries = builder.ins().load(types::I64, MemFlagsData::new(), map, 32);
            let offset = builder.ins().imul_imm_s(entry_idx, 16);
            let addr = builder.ins().iadd(entries, offset);
            let key = builder.ins().load(types::I64, MemFlagsData::new(), addr, 0);
            let call = builder.ins().call(hash_ref, &[key]);
            let hash = builder.inst_results(call)[0];
            let index = builder.ins().load(types::I64, MemFlagsData::new(), map, 40);
            let cap = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), index, 0);
            let mask = builder.ins().iadd_imm_s(cap, -1);
            let slot0 = builder.ins().band(hash, mask);
            let header = builder.create_block();
            builder.append_block_param(header, types::I64);
            let store_block = builder.create_block();
            builder.append_block_param(store_block, types::I64);
            builder.ins().jump(header, &[BlockArg::Value(slot0)]);
            builder.switch_to_block(header);
            let slot = builder.block_params(header)[0];
            let offset = builder.ins().imul_imm_s(slot, 8);
            let addr = builder.ins().iadd(index, offset);
            let cur = builder.ins().load(types::I64, MemFlagsData::new(), addr, 8);
            let empty = builder.ins().icmp_imm_s(IntCC::Equal, cur, 0);
            let next_block = builder.create_block();
            builder.ins().brif(
                empty,
                store_block,
                &[BlockArg::Value(slot)],
                next_block,
                &[],
            );
            builder.switch_to_block(next_block);
            builder.seal_block(next_block);
            let next_slot = builder.ins().iadd_imm_s(slot, 1);
            let next_slot = builder.ins().band(next_slot, mask);
            builder.ins().jump(header, &[BlockArg::Value(next_slot)]);
            builder.seal_block(header);
            builder.switch_to_block(store_block);
            builder.seal_block(store_block);
            let slot = builder.block_params(store_block)[0];
            let offset = builder.ins().imul_imm_s(slot, 8);
            let addr = builder.ins().iadd(index, offset);
            let stored = builder.ins().iadd_imm_s(entry_idx, 1);
            builder.ins().store(MemFlagsData::new(), stored, addr, 8);
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(map_index_add_id, &mut ctx)
            .map_err(|e| format!("define map_index_add helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.map_index_build(map): (re)build the hash
    // index over the current entries in insertion order, or
    // drop it when fewer than 16 entries remain (linear scan
    // wins there and keeps small maps allocation-light, the
    // JSON runtime's threshold). Capacity is a power of two
    // grown before load passes 0.7. The old index is freed;
    // entry positions do not move, so iteration order and the
    // entries buffer are untouched.
    if let (
        Some(map_index_build_id),
        Some(map_index_add_id),
        Some(malloc_id),
        Some(free_id),
        Some(memset_id),
        Some(oom_id),
    ) = (
        map_index_build_id,
        map_index_add_id,
        malloc_id,
        free_id,
        memset_id,
        oom_id,
    ) {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let add_ref = module.declare_func_in_func(map_index_add_id, builder.func);
            let malloc_ref = module.declare_func_in_func(malloc_id, builder.func);
            let free_ref = module.declare_func_in_func(free_id, builder.func);
            let memset_ref = module.declare_func_in_func(memset_id, builder.func);
            let oom_ref = module.declare_func_in_func(oom_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let map = builder.block_params(entry)[0];
            let len = builder.ins().load(types::I64, MemFlagsData::new(), map, 8);
            let old_index = builder.ins().load(types::I64, MemFlagsData::new(), map, 40);
            let drop_block = builder.create_block();
            let size_header = builder.create_block();
            builder.append_block_param(size_header, types::I64);
            let small = builder.ins().icmp_imm_s(IntCC::SignedLessThan, len, 16);
            let cap32 = builder.ins().iconst(types::I64, 32);
            builder.ins().brif(
                small,
                drop_block,
                &[],
                size_header,
                &[BlockArg::Value(cap32)],
            );
            builder.switch_to_block(drop_block);
            builder.seal_block(drop_block);
            builder.ins().call(free_ref, &[old_index]);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().store(MemFlagsData::new(), zero, map, 40);
            builder.ins().return_(&[]);
            // Smallest power-of-two capacity with load <= 0.7.
            builder.switch_to_block(size_header);
            let cap = builder.block_params(size_header)[0];
            let len10 = builder.ins().imul_imm_s(len, 10);
            let cap7 = builder.ins().imul_imm_s(cap, 7);
            let too_small = builder.ins().icmp(IntCC::SignedGreaterThan, len10, cap7);
            let grow_block = builder.create_block();
            let alloc_block = builder.create_block();
            builder.append_block_param(alloc_block, types::I64);
            builder.ins().brif(
                too_small,
                grow_block,
                &[],
                alloc_block,
                &[BlockArg::Value(cap)],
            );
            builder.switch_to_block(grow_block);
            builder.seal_block(grow_block);
            let doubled = builder.ins().imul_imm_s(cap, 2);
            builder.ins().jump(size_header, &[BlockArg::Value(doubled)]);
            builder.seal_block(size_header);
            builder.switch_to_block(alloc_block);
            builder.seal_block(alloc_block);
            let cap = builder.block_params(alloc_block)[0];
            let words = builder.ins().iadd_imm_s(cap, 1);
            let size = builder.ins().imul_imm_s(words, 8);
            let call = builder.ins().call(malloc_ref, &[size]);
            let index = builder.inst_results(call)[0];
            let null = builder.ins().icmp_imm_s(IntCC::Equal, index, 0);
            let oom_block = builder.create_block();
            let init_block = builder.create_block();
            builder.ins().brif(null, oom_block, &[], init_block, &[]);
            builder.switch_to_block(oom_block);
            builder.seal_block(oom_block);
            builder.ins().call(oom_ref, &[]);
            builder.ins().jump(init_block, &[]);
            builder.switch_to_block(init_block);
            builder.seal_block(init_block);
            let zero32 = builder.ins().iconst(types::I32, 0);
            builder.ins().call(memset_ref, &[index, zero32, size]);
            builder.ins().store(MemFlagsData::new(), cap, index, 0);
            builder.ins().store(MemFlagsData::new(), index, map, 40);
            builder.ins().call(free_ref, &[old_index]);
            let header = builder.create_block();
            builder.append_block_param(header, types::I64);
            let body = builder.create_block();
            builder.append_block_param(body, types::I64);
            let done = builder.create_block();
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(header, &[BlockArg::Value(zero)]);
            builder.switch_to_block(header);
            let i = builder.block_params(header)[0];
            let cond = builder.ins().icmp(IntCC::SignedLessThan, i, len);
            builder
                .ins()
                .brif(cond, body, &[BlockArg::Value(i)], done, &[]);
            builder.switch_to_block(body);
            builder.seal_block(body);
            let i = builder.block_params(body)[0];
            builder.ins().call(add_ref, &[map, i]);
            let next_i = builder.ins().iadd_imm_s(i, 1);
            builder.ins().jump(header, &[BlockArg::Value(next_i)]);
            builder.seal_block(header);
            builder.switch_to_block(done);
            builder.seal_block(done);
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(map_index_build_id, &mut ctx)
            .map_err(|e| format!("define map_index_build helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.map_find(map, key) -> entry index or -1.
    // Below 16 entries (no index) a linear scan in insertion
    // order; at or above, probe the seeded-hash index (CP4).
    // Either way the result is the entry's insertion-order
    // position, so get/has/del/put and iteration are unchanged.
    if let (Some(map_find_id), Some(strcmp_id), Some(map_hash_id)) =
        (map_find_id, strcmp_id, map_hash_id)
    {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        sig.params.push(AbiParam::new(pointer_ty));
        sig.returns.push(AbiParam::new(types::I64));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let strcmp_ref = module.declare_func_in_func(strcmp_id, builder.func);
            let hash_ref = module.declare_func_in_func(map_hash_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            let (map, key) = (args[0], args[1]);
            let len = builder.ins().load(types::I64, MemFlagsData::new(), map, 8);
            let entries = builder.ins().load(types::I64, MemFlagsData::new(), map, 32);
            let index = builder.ins().load(types::I64, MemFlagsData::new(), map, 40);
            let linear_block = builder.create_block();
            let indexed_block = builder.create_block();
            let has_index = builder.ins().icmp_imm_s(IntCC::NotEqual, index, 0);
            builder
                .ins()
                .brif(has_index, indexed_block, &[], linear_block, &[]);
            // Indexed probe: empty slot means absent (load is
            // kept at or below 0.7, so an empty slot exists).
            builder.switch_to_block(indexed_block);
            builder.seal_block(indexed_block);
            let call = builder.ins().call(hash_ref, &[key]);
            let hash = builder.inst_results(call)[0];
            let cap = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), index, 0);
            let mask = builder.ins().iadd_imm_s(cap, -1);
            let slot0 = builder.ins().band(hash, mask);
            let probe = builder.create_block();
            builder.append_block_param(probe, types::I64);
            let check_block = builder.create_block();
            builder.append_block_param(check_block, types::I64);
            builder.append_block_param(check_block, types::I64);
            let missing = builder.create_block();
            builder.ins().jump(probe, &[BlockArg::Value(slot0)]);
            builder.switch_to_block(probe);
            let slot = builder.block_params(probe)[0];
            let offset = builder.ins().imul_imm_s(slot, 8);
            let addr = builder.ins().iadd(index, offset);
            let cur = builder.ins().load(types::I64, MemFlagsData::new(), addr, 8);
            let empty = builder.ins().icmp_imm_s(IntCC::Equal, cur, 0);
            builder.ins().brif(
                empty,
                missing,
                &[],
                check_block,
                &[BlockArg::Value(slot), BlockArg::Value(cur)],
            );
            builder.switch_to_block(check_block);
            builder.seal_block(check_block);
            let slot = builder.block_params(check_block)[0];
            let cur = builder.block_params(check_block)[1];
            let entry_idx = builder.ins().iadd_imm_s(cur, -1);
            let offset = builder.ins().imul_imm_s(entry_idx, 16);
            let addr = builder.ins().iadd(entries, offset);
            let entry_key = builder.ins().load(types::I64, MemFlagsData::new(), addr, 0);
            let call = builder.ins().call(strcmp_ref, &[entry_key, key]);
            let cmp = builder.inst_results(call)[0];
            let eq = builder.ins().icmp_imm_s(IntCC::Equal, cmp, 0);
            let found = builder.create_block();
            builder.append_block_param(found, types::I64);
            let next_block = builder.create_block();
            builder
                .ins()
                .brif(eq, found, &[BlockArg::Value(entry_idx)], next_block, &[]);
            builder.switch_to_block(next_block);
            builder.seal_block(next_block);
            let next_slot = builder.ins().iadd_imm_s(slot, 1);
            let next_slot = builder.ins().band(next_slot, mask);
            builder.ins().jump(probe, &[BlockArg::Value(next_slot)]);
            builder.seal_block(probe);
            // Linear scan (small maps, no index).
            builder.switch_to_block(linear_block);
            builder.seal_block(linear_block);
            let header = builder.create_block();
            builder.append_block_param(header, types::I64);
            let body = builder.create_block();
            builder.append_block_param(body, types::I64);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(header, &[BlockArg::Value(zero)]);
            builder.switch_to_block(header);
            let i = builder.block_params(header)[0];
            let cond = builder.ins().icmp(IntCC::SignedLessThan, i, len);
            builder
                .ins()
                .brif(cond, body, &[BlockArg::Value(i)], missing, &[]);
            builder.switch_to_block(body);
            builder.seal_block(body);
            let i = builder.block_params(body)[0];
            let offset = builder.ins().imul_imm_s(i, 16);
            let addr = builder.ins().iadd(entries, offset);
            let entry_key = builder.ins().load(types::I64, MemFlagsData::new(), addr, 0);
            let call = builder.ins().call(strcmp_ref, &[entry_key, key]);
            let cmp = builder.inst_results(call)[0];
            let eq = builder.ins().icmp_imm_s(IntCC::Equal, cmp, 0);
            let next_block = builder.create_block();
            builder
                .ins()
                .brif(eq, found, &[BlockArg::Value(i)], next_block, &[]);
            builder.switch_to_block(next_block);
            builder.seal_block(next_block);
            let next_i = builder.ins().iadd_imm_s(i, 1);
            builder.ins().jump(header, &[BlockArg::Value(next_i)]);
            builder.seal_block(header);
            builder.switch_to_block(found);
            builder.seal_block(found);
            let i = builder.block_params(found)[0];
            builder.ins().return_(&[i]);
            builder.switch_to_block(missing);
            builder.seal_block(missing);
            let neg = builder.ins().iconst(types::I64, -1);
            builder.ins().return_(&[neg]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(map_find_id, &mut ctx)
            .map_err(|e| format!("define map_find helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.map_get(map, key) -> value; missing key prints
    // the key-not-found message and exits 1, like array OOB.
    if let (Some(map_get_id), Some(map_find_id), Some(exit_id)) = (map_get_id, map_find_id, exit_id)
    {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        sig.params.push(AbiParam::new(pointer_ty));
        sig.returns.push(AbiParam::new(types::I64));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let find_ref = module.declare_func_in_func(map_find_id, builder.func);
            let fprintf_ref = module.declare_func_in_func(fprintf_id, builder.func);
            let exit_ref = module.declare_func_in_func(exit_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            let (map, key) = (args[0], args[1]);
            let call = builder.ins().call(find_ref, &[map, key]);
            let idx = builder.inst_results(call)[0];
            let missing = builder.ins().icmp_imm_s(IntCC::SignedLessThan, idx, 0);
            let err_block = builder.create_block();
            let ok_block = builder.create_block();
            builder.ins().brif(missing, err_block, &[], ok_block, &[]);
            builder.switch_to_block(err_block);
            builder.seal_block(err_block);
            let data_id = defined["grass: key not found: \"%s\"\n"];
            let local = module.declare_data_in_func(data_id, builder.func);
            let fmt_ptr = builder.ins().symbol_value(pointer_ty, local);
            let stderr_local = module.declare_data_in_func(stderr_data_id, builder.func);
            let stderr_addr = builder.ins().symbol_value(pointer_ty, stderr_local);
            let stderr_ptr = builder
                .ins()
                .load(pointer_ty, MemFlagsData::new(), stderr_addr, 0);
            emit_flush_stdout(
                &mut builder,
                &mut module,
                fflush_id,
                stdout_data_id,
                pointer_ty,
            );
            builder.ins().call(fprintf_ref, &[stderr_ptr, fmt_ptr, key]);
            let one = builder.ins().iconst(types::I32, 1);
            builder.ins().call(exit_ref, &[one]);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().return_(&[zero]);
            builder.switch_to_block(ok_block);
            builder.seal_block(ok_block);
            let entries = builder.ins().load(types::I64, MemFlagsData::new(), map, 32);
            let offset = builder.ins().imul_imm_s(idx, 16);
            let addr = builder.ins().iadd(entries, offset);
            let value = builder.ins().load(types::I64, MemFlagsData::new(), addr, 8);
            builder.ins().return_(&[value]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(map_get_id, &mut ctx)
            .map_err(|e| format!("define map_get helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.map_has(map, key) -> 0/1.
    if let (Some(map_has_id), Some(map_find_id)) = (map_has_id, map_find_id) {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        sig.params.push(AbiParam::new(pointer_ty));
        sig.returns.push(AbiParam::new(types::I64));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let find_ref = module.declare_func_in_func(map_find_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            let call = builder.ins().call(find_ref, &[args[0], args[1]]);
            let idx = builder.inst_results(call)[0];
            let present = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, idx, 0);
            let result = builder.ins().uextend(types::I64, present);
            builder.ins().return_(&[result]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(map_has_id, &mut ctx)
            .map_err(|e| format!("define map_has helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.map_del(map, key) -> 1 if an entry was removed,
    // else 0. Removing frees the key copy, releases a counted
    // value, and shifts later entries left (insertion order of
    // the rest is preserved). The shift moves entry positions,
    // so an existing hash index is rebuilt over the shifted
    // entries (dropped below 16); delete stays O(n), stated.
    if let (
        Some(map_del_id),
        Some(map_find_id),
        Some(map_index_build_id),
        Some(free_id),
        Some(release_id),
        Some(memmove_id),
    ) = (
        map_del_id,
        map_find_id,
        map_index_build_id,
        free_id,
        release_id,
        memmove_id,
    ) {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        sig.params.push(AbiParam::new(pointer_ty));
        sig.returns.push(AbiParam::new(types::I64));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let find_ref = module.declare_func_in_func(map_find_id, builder.func);
            let free_ref = module.declare_func_in_func(free_id, builder.func);
            let release_ref = module.declare_func_in_func(release_id, builder.func);
            let memmove_ref = module.declare_func_in_func(memmove_id, builder.func);
            let build_ref = module.declare_func_in_func(map_index_build_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            let (map, key) = (args[0], args[1]);
            let call = builder.ins().call(find_ref, &[map, key]);
            let idx = builder.inst_results(call)[0];
            let missing = builder.ins().icmp_imm_s(IntCC::SignedLessThan, idx, 0);
            let miss_block = builder.create_block();
            let hit_block = builder.create_block();
            builder.ins().brif(missing, miss_block, &[], hit_block, &[]);
            builder.switch_to_block(miss_block);
            builder.seal_block(miss_block);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().return_(&[zero]);
            builder.switch_to_block(hit_block);
            builder.seal_block(hit_block);
            let entries = builder.ins().load(types::I64, MemFlagsData::new(), map, 32);
            let offset = builder.ins().imul_imm_s(idx, 16);
            let addr = builder.ins().iadd(entries, offset);
            let entry_key = builder.ins().load(types::I64, MemFlagsData::new(), addr, 0);
            builder.ins().call(free_ref, &[entry_key]);
            let shape = builder.ins().load(types::I64, MemFlagsData::new(), map, 16);
            let counted = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, shape, 2);
            let rel_block = builder.create_block();
            let shift_block = builder.create_block();
            builder
                .ins()
                .brif(counted, rel_block, &[], shift_block, &[]);
            builder.switch_to_block(rel_block);
            builder.seal_block(rel_block);
            let value = builder.ins().load(types::I64, MemFlagsData::new(), addr, 8);
            builder.ins().call(release_ref, &[value]);
            builder.ins().jump(shift_block, &[]);
            builder.switch_to_block(shift_block);
            builder.seal_block(shift_block);
            let len = builder.ins().load(types::I64, MemFlagsData::new(), map, 8);
            let rest = builder.ins().isub(len, idx);
            let rest = builder.ins().iadd_imm_s(rest, -1);
            let bytes = builder.ins().imul_imm_s(rest, 16);
            let src = builder.ins().iadd_imm_s(addr, 16);
            builder.ins().call(memmove_ref, &[addr, src, bytes]);
            let new_len = builder.ins().iadd_imm_s(len, -1);
            builder.ins().store(MemFlagsData::new(), new_len, map, 8);
            let index = builder.ins().load(types::I64, MemFlagsData::new(), map, 40);
            let has_index = builder.ins().icmp_imm_s(IntCC::NotEqual, index, 0);
            let rebuild_block = builder.create_block();
            let done_block = builder.create_block();
            builder
                .ins()
                .brif(has_index, rebuild_block, &[], done_block, &[]);
            builder.switch_to_block(rebuild_block);
            builder.seal_block(rebuild_block);
            builder.ins().call(build_ref, &[map]);
            builder.ins().jump(done_block, &[]);
            builder.switch_to_block(done_block);
            builder.seal_block(done_block);
            let one = builder.ins().iconst(types::I64, 1);
            builder.ins().return_(&[one]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(map_del_id, &mut ctx)
            .map_err(|e| format!("define map_del helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.map_put(map, key, value, shape): insert or
    // update. The value arrives already retained/transferred by
    // the placement pass; updating releases the old counted value
    // (by the header's old shape) and keeps the entry's position
    // and its original key copy. Inserting copies the key bytes
    // into map-owned storage and appends; the entries buffer
    // doubles when full (the header block aliases point at never
    // moves, so write-through insert is safe). The hash index is
    // built when the map reaches 16 entries, extended by one
    // slot per insert, and rebuilt before its load passes 0.7
    // (CP4); updates touch no index state.
    if let (
        Some(map_put_id),
        Some(map_find_id),
        Some(map_index_add_id),
        Some(map_index_build_id),
        Some(malloc_id),
        Some(free_id),
        Some(release_id),
        Some(strlen_id),
        Some(memcpy_id),
        Some(oom_id),
    ) = (
        map_put_id,
        map_find_id,
        map_index_add_id,
        map_index_build_id,
        malloc_id,
        free_id,
        release_id,
        strlen_id,
        memcpy_id,
        oom_id,
    ) {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        sig.params.push(AbiParam::new(pointer_ty));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let find_ref = module.declare_func_in_func(map_find_id, builder.func);
            let index_add_ref = module.declare_func_in_func(map_index_add_id, builder.func);
            let index_build_ref = module.declare_func_in_func(map_index_build_id, builder.func);
            let malloc_ref = module.declare_func_in_func(malloc_id, builder.func);
            let free_ref = module.declare_func_in_func(free_id, builder.func);
            let release_ref = module.declare_func_in_func(release_id, builder.func);
            let strlen_ref = module.declare_func_in_func(strlen_id, builder.func);
            let memcpy_ref = module.declare_func_in_func(memcpy_id, builder.func);
            let oom_ref = module.declare_func_in_func(oom_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            let (map, key, value, shape) = (args[0], args[1], args[2], args[3]);
            let call = builder.ins().call(find_ref, &[map, key]);
            let idx = builder.inst_results(call)[0];
            let present = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, idx, 0);
            let upd_block = builder.create_block();
            let ins_block = builder.create_block();
            builder.ins().brif(present, upd_block, &[], ins_block, &[]);
            // Update in place.
            builder.switch_to_block(upd_block);
            builder.seal_block(upd_block);
            let entries = builder.ins().load(types::I64, MemFlagsData::new(), map, 32);
            let offset = builder.ins().imul_imm_s(idx, 16);
            let addr = builder.ins().iadd(entries, offset);
            let old_shape = builder.ins().load(types::I64, MemFlagsData::new(), map, 16);
            let counted = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, old_shape, 2);
            let rel_block = builder.create_block();
            let store_block = builder.create_block();
            builder
                .ins()
                .brif(counted, rel_block, &[], store_block, &[]);
            builder.switch_to_block(rel_block);
            builder.seal_block(rel_block);
            let old = builder.ins().load(types::I64, MemFlagsData::new(), addr, 8);
            builder.ins().call(release_ref, &[old]);
            builder.ins().jump(store_block, &[]);
            builder.switch_to_block(store_block);
            builder.seal_block(store_block);
            builder.ins().store(MemFlagsData::new(), value, addr, 8);
            builder.ins().store(MemFlagsData::new(), shape, map, 16);
            builder.ins().return_(&[]);
            // Insert: grow the entries buffer first if full.
            builder.switch_to_block(ins_block);
            builder.seal_block(ins_block);
            let len = builder.ins().load(types::I64, MemFlagsData::new(), map, 8);
            let cap = builder.ins().load(types::I64, MemFlagsData::new(), map, 24);
            let full = builder.ins().icmp(IntCC::Equal, len, cap);
            let grow_block = builder.create_block();
            let room_block = builder.create_block();
            builder.ins().brif(full, grow_block, &[], room_block, &[]);
            builder.switch_to_block(grow_block);
            builder.seal_block(grow_block);
            let cap_zero = builder.ins().icmp_imm_s(IntCC::Equal, cap, 0);
            let doubled = builder.ins().imul_imm_s(cap, 2);
            let four = builder.ins().iconst(types::I64, 4);
            let new_cap = builder.ins().select(cap_zero, four, doubled);
            let size = builder.ins().imul_imm_s(new_cap, 16);
            let call = builder.ins().call(malloc_ref, &[size]);
            let new_entries = builder.inst_results(call)[0];
            let null = builder.ins().icmp_imm_s(IntCC::Equal, new_entries, 0);
            let oom_block = builder.create_block();
            let copy_block = builder.create_block();
            builder.ins().brif(null, oom_block, &[], copy_block, &[]);
            builder.switch_to_block(oom_block);
            builder.seal_block(oom_block);
            builder.ins().call(oom_ref, &[]);
            builder.ins().jump(copy_block, &[]);
            builder.switch_to_block(copy_block);
            builder.seal_block(copy_block);
            let old_entries = builder.ins().load(types::I64, MemFlagsData::new(), map, 32);
            let has_entries = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, len, 0);
            let memcpy_block = builder.create_block();
            let grown_block = builder.create_block();
            builder
                .ins()
                .brif(has_entries, memcpy_block, &[], grown_block, &[]);
            builder.switch_to_block(memcpy_block);
            builder.seal_block(memcpy_block);
            let bytes = builder.ins().imul_imm_s(len, 16);
            builder
                .ins()
                .call(memcpy_ref, &[new_entries, old_entries, bytes]);
            builder.ins().jump(grown_block, &[]);
            builder.switch_to_block(grown_block);
            builder.seal_block(grown_block);
            builder.ins().call(free_ref, &[old_entries]);
            builder.ins().store(MemFlagsData::new(), new_cap, map, 24);
            builder
                .ins()
                .store(MemFlagsData::new(), new_entries, map, 32);
            builder.ins().jump(room_block, &[]);
            // Room guaranteed: copy the key, append the entry.
            builder.switch_to_block(room_block);
            builder.seal_block(room_block);
            let entries = builder.ins().load(types::I64, MemFlagsData::new(), map, 32);
            let call = builder.ins().call(strlen_ref, &[key]);
            let key_len = builder.inst_results(call)[0];
            let key_size = builder.ins().iadd_imm_s(key_len, 1);
            let call = builder.ins().call(malloc_ref, &[key_size]);
            let key_copy = builder.inst_results(call)[0];
            let null = builder.ins().icmp_imm_s(IntCC::Equal, key_copy, 0);
            let oom_block = builder.create_block();
            let append_block = builder.create_block();
            builder.ins().brif(null, oom_block, &[], append_block, &[]);
            builder.switch_to_block(oom_block);
            builder.seal_block(oom_block);
            builder.ins().call(oom_ref, &[]);
            builder.ins().jump(append_block, &[]);
            builder.switch_to_block(append_block);
            builder.seal_block(append_block);
            builder.ins().call(memcpy_ref, &[key_copy, key, key_size]);
            let offset = builder.ins().imul_imm_s(len, 16);
            let addr = builder.ins().iadd(entries, offset);
            builder.ins().store(MemFlagsData::new(), key_copy, addr, 0);
            builder.ins().store(MemFlagsData::new(), value, addr, 8);
            let new_len = builder.ins().iadd_imm_s(len, 1);
            builder.ins().store(MemFlagsData::new(), new_len, map, 8);
            builder.ins().store(MemFlagsData::new(), shape, map, 16);
            // Index maintenance: build at the 16-entry
            // threshold, rebuild before load passes 0.7,
            // otherwise add just the new entry position.
            let index = builder.ins().load(types::I64, MemFlagsData::new(), map, 40);
            let has_index = builder.ins().icmp_imm_s(IntCC::NotEqual, index, 0);
            let indexed_block = builder.create_block();
            let maybe_build_block = builder.create_block();
            let done_block = builder.create_block();
            builder
                .ins()
                .brif(has_index, indexed_block, &[], maybe_build_block, &[]);
            builder.switch_to_block(maybe_build_block);
            builder.seal_block(maybe_build_block);
            let at_threshold =
                builder
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, new_len, 16);
            let build_block = builder.create_block();
            builder
                .ins()
                .brif(at_threshold, build_block, &[], done_block, &[]);
            builder.switch_to_block(indexed_block);
            builder.seal_block(indexed_block);
            let index_cap = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), index, 0);
            let len10 = builder.ins().imul_imm_s(new_len, 10);
            let cap7 = builder.ins().imul_imm_s(index_cap, 7);
            let overloaded = builder.ins().icmp(IntCC::SignedGreaterThan, len10, cap7);
            let add_block = builder.create_block();
            builder
                .ins()
                .brif(overloaded, build_block, &[], add_block, &[]);
            builder.switch_to_block(add_block);
            builder.seal_block(add_block);
            builder.ins().call(index_add_ref, &[map, len]);
            builder.ins().jump(done_block, &[]);
            builder.switch_to_block(build_block);
            builder.seal_block(build_block);
            builder.ins().call(index_build_ref, &[map]);
            builder.ins().jump(done_block, &[]);
            builder.switch_to_block(done_block);
            builder.seal_block(done_block);
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(map_put_id, &mut ctx)
            .map_err(|e| format!("define map_put helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.intern(key) -> a process-lifetime copy of the
    // key bytes, deduplicated. For-loop keys come from here so a
    // key stored or returned out of the loop never dangles when
    // the map is mutated or dropped. Nodes are [next][pad][bytes]
    // and are never freed; distinct iterated keys are bounded by
    // the string literals in the program today (no string
    // construction or input yet), so the table cannot grow
    // without bound from program data.
    if let (
        Some(intern_id),
        Some(intern_head_id),
        Some(malloc_id),
        Some(strlen_id),
        Some(memcpy_id),
        Some(strcmp_id),
        Some(oom_id),
    ) = (
        intern_id,
        intern_head_id,
        malloc_id,
        strlen_id,
        memcpy_id,
        strcmp_id,
        oom_id,
    ) {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        sig.returns.push(AbiParam::new(pointer_ty));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let malloc_ref = module.declare_func_in_func(malloc_id, builder.func);
            let strlen_ref = module.declare_func_in_func(strlen_id, builder.func);
            let memcpy_ref = module.declare_func_in_func(memcpy_id, builder.func);
            let strcmp_ref = module.declare_func_in_func(strcmp_id, builder.func);
            let oom_ref = module.declare_func_in_func(oom_id, builder.func);
            let head_local = module.declare_data_in_func(intern_head_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let key = builder.block_params(entry)[0];
            let head_ptr = builder.ins().symbol_value(pointer_ty, head_local);
            let head = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), head_ptr, 0);
            let header = builder.create_block();
            builder.append_block_param(header, types::I64);
            let check_block = builder.create_block();
            builder.append_block_param(check_block, types::I64);
            let hit_block = builder.create_block();
            builder.append_block_param(hit_block, types::I64);
            let insert_block = builder.create_block();
            builder.ins().jump(header, &[BlockArg::Value(head)]);
            builder.switch_to_block(header);
            let node = builder.block_params(header)[0];
            let null = builder.ins().icmp_imm_s(IntCC::Equal, node, 0);
            builder.ins().brif(
                null,
                insert_block,
                &[],
                check_block,
                &[BlockArg::Value(node)],
            );
            builder.switch_to_block(check_block);
            builder.seal_block(check_block);
            let node = builder.block_params(check_block)[0];
            let bytes = builder.ins().iadd_imm_s(node, 16);
            let call = builder.ins().call(strcmp_ref, &[bytes, key]);
            let cmp = builder.inst_results(call)[0];
            let eq = builder.ins().icmp_imm_s(IntCC::Equal, cmp, 0);
            let next_block = builder.create_block();
            builder
                .ins()
                .brif(eq, hit_block, &[BlockArg::Value(node)], next_block, &[]);
            builder.switch_to_block(next_block);
            builder.seal_block(next_block);
            let next_node = builder.ins().load(types::I64, MemFlagsData::new(), node, 0);
            builder.ins().jump(header, &[BlockArg::Value(next_node)]);
            builder.seal_block(header);
            builder.switch_to_block(hit_block);
            builder.seal_block(hit_block);
            let node = builder.block_params(hit_block)[0];
            let bytes = builder.ins().iadd_imm_s(node, 16);
            builder.ins().return_(&[bytes]);
            builder.switch_to_block(insert_block);
            builder.seal_block(insert_block);
            let call = builder.ins().call(strlen_ref, &[key]);
            let key_len = builder.inst_results(call)[0];
            let key_size = builder.ins().iadd_imm_s(key_len, 1);
            let node_size = builder.ins().iadd_imm_s(key_len, 17);
            let call = builder.ins().call(malloc_ref, &[node_size]);
            let node = builder.inst_results(call)[0];
            let null = builder.ins().icmp_imm_s(IntCC::Equal, node, 0);
            let oom_block = builder.create_block();
            let store_block = builder.create_block();
            builder.ins().brif(null, oom_block, &[], store_block, &[]);
            builder.switch_to_block(oom_block);
            builder.seal_block(oom_block);
            builder.ins().call(oom_ref, &[]);
            builder.ins().jump(store_block, &[]);
            builder.switch_to_block(store_block);
            builder.seal_block(store_block);
            let cur_head = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), head_ptr, 0);
            builder.ins().store(MemFlagsData::new(), cur_head, node, 0);
            let bytes = builder.ins().iadd_imm_s(node, 16);
            builder.ins().call(memcpy_ref, &[bytes, key, key_size]);
            builder.ins().store(MemFlagsData::new(), node, head_ptr, 0);
            builder.ins().return_(&[bytes]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(intern_id, &mut ctx)
            .map_err(|e| format!("define intern helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    // Define grass.print_map_key(key): the key in double quotes,
    // escaping quote, backslash, newline, and tab; other bytes
    // print raw. Map printing is a display format, not JSON.
    if let (Some(print_key_id), Some(putchar_id)) = (print_key_id, putchar_id) {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(pointer_ty));
        ctx.func.signature = sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let putchar_ref = module.declare_func_in_func(putchar_id, builder.func);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let key = builder.block_params(entry)[0];
            let quote = builder.ins().iconst(types::I32, '"' as i64);
            builder.ins().call(putchar_ref, &[quote]);
            let header = builder.create_block();
            builder.append_block_param(header, types::I64);
            let body = builder.create_block();
            builder.append_block_param(body, types::I64);
            let done = builder.create_block();
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(header, &[BlockArg::Value(zero)]);
            builder.switch_to_block(header);
            let i = builder.block_params(header)[0];
            let addr = builder.ins().iadd(key, i);
            let byte = builder.ins().load(types::I8, MemFlagsData::new(), addr, 0);
            let byte32 = builder.ins().uextend(types::I32, byte);
            let is_zero = builder.ins().icmp_imm_s(IntCC::Equal, byte32, 0);
            builder
                .ins()
                .brif(is_zero, done, &[], body, &[BlockArg::Value(i)]);
            builder.switch_to_block(body);
            builder.seal_block(body);
            let i = builder.block_params(body)[0];
            let addr = builder.ins().iadd(key, i);
            let byte = builder.ins().load(types::I8, MemFlagsData::new(), addr, 0);
            let byte32 = builder.ins().uextend(types::I32, byte);
            let next_block = builder.create_block();
            let esc_block = builder.create_block();
            let check_nl = builder.create_block();
            let is_quote = builder.ins().icmp_imm_s(IntCC::Equal, byte32, '"' as i64);
            let is_backslash = builder.ins().icmp_imm_s(IntCC::Equal, byte32, '\\' as i64);
            let needs_escape = builder.ins().bor(is_quote, is_backslash);
            builder
                .ins()
                .brif(needs_escape, esc_block, &[], check_nl, &[]);
            builder.switch_to_block(esc_block);
            builder.seal_block(esc_block);
            let backslash = builder.ins().iconst(types::I32, '\\' as i64);
            builder.ins().call(putchar_ref, &[backslash]);
            builder.ins().call(putchar_ref, &[byte32]);
            builder.ins().jump(next_block, &[]);
            builder.switch_to_block(check_nl);
            builder.seal_block(check_nl);
            let nl_block = builder.create_block();
            let check_tab = builder.create_block();
            let is_nl = builder.ins().icmp_imm_s(IntCC::Equal, byte32, '\n' as i64);
            builder.ins().brif(is_nl, nl_block, &[], check_tab, &[]);
            builder.switch_to_block(nl_block);
            builder.seal_block(nl_block);
            let backslash = builder.ins().iconst(types::I32, '\\' as i64);
            builder.ins().call(putchar_ref, &[backslash]);
            let n_char = builder.ins().iconst(types::I32, 'n' as i64);
            builder.ins().call(putchar_ref, &[n_char]);
            builder.ins().jump(next_block, &[]);
            builder.switch_to_block(check_tab);
            builder.seal_block(check_tab);
            let tab_block = builder.create_block();
            let plain_block = builder.create_block();
            let is_tab = builder.ins().icmp_imm_s(IntCC::Equal, byte32, '\t' as i64);
            builder.ins().brif(is_tab, tab_block, &[], plain_block, &[]);
            builder.switch_to_block(tab_block);
            builder.seal_block(tab_block);
            let backslash = builder.ins().iconst(types::I32, '\\' as i64);
            builder.ins().call(putchar_ref, &[backslash]);
            let t_char = builder.ins().iconst(types::I32, 't' as i64);
            builder.ins().call(putchar_ref, &[t_char]);
            builder.ins().jump(next_block, &[]);
            builder.switch_to_block(plain_block);
            builder.seal_block(plain_block);
            builder.ins().call(putchar_ref, &[byte32]);
            builder.ins().jump(next_block, &[]);
            builder.switch_to_block(next_block);
            builder.seal_block(next_block);
            let next_i = builder.ins().iadd_imm_s(i, 1);
            builder.ins().jump(header, &[BlockArg::Value(next_i)]);
            builder.seal_block(header);
            builder.switch_to_block(done);
            builder.seal_block(done);
            let quote = builder.ins().iconst(types::I32, '"' as i64);
            builder.ins().call(putchar_ref, &[quote]);
            builder.ins().return_(&[]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(print_key_id, &mut ctx)
            .map_err(|e| format!("define print_map_key helper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    for ir_func in &ir.functions {
        ctx.func.signature = func_sigs[&ir_func.name].clone();
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let puts_ref = module.declare_func_in_func(puts_id, builder.func);
            let printf_ref = module.declare_func_in_func(printf_id, builder.func);
            let fflush_ref = module.declare_func_in_func(fflush_id, builder.func);
            let mut func_refs: HashMap<String, FuncRef> = HashMap::new();
            for (name, id) in &func_ids {
                func_refs.insert(name.clone(), module.declare_func_in_func(*id, builder.func));
            }
            let mut emitter = Emitter {
                slots: Vec::new(),
                funcs: func_refs,
                puts_ref,
                printf_ref,
                fflush_ref,
                stdout_id: stdout_data_id,
                malloc_ref: malloc_id.map(|id| module.declare_func_in_func(id, builder.func)),
                release_ref: release_id.map(|id| module.declare_func_in_func(id, builder.func)),
                strlen_ref: strlen_id.map(|id| module.declare_func_in_func(id, builder.func)),
                putchar_ref: putchar_id.map(|id| module.declare_func_in_func(id, builder.func)),
                bounds_ref: bounds_id.map(|id| module.declare_func_in_func(id, builder.func)),
                oom_ref: oom_id.map(|id| module.declare_func_in_func(id, builder.func)),
                memcpy_ref: memcpy_id.map(|id| module.declare_func_in_func(id, builder.func)),
                map_get_ref: map_get_id.map(|id| module.declare_func_in_func(id, builder.func)),
                map_has_ref: map_has_id.map(|id| module.declare_func_in_func(id, builder.func)),
                map_del_ref: map_del_id.map(|id| module.declare_func_in_func(id, builder.func)),
                map_put_ref: map_put_id.map(|id| module.declare_func_in_func(id, builder.func)),
                intern_ref: intern_id.map(|id| module.declare_func_in_func(id, builder.func)),
                print_key_ref: print_key_id.map(|id| module.declare_func_in_func(id, builder.func)),
                json_refs: json_ids
                    .iter()
                    .map(|(op, id)| (*op, module.declare_func_in_func(*id, builder.func)))
                    .collect(),
                http_refs: http_ids
                    .iter()
                    .map(|(op, id)| (*op, module.declare_func_in_func(*id, builder.func)))
                    .collect(),
                sys_refs: sys_ids
                    .iter()
                    .map(|(op, id)| (*op, module.declare_func_in_func(*id, builder.func)))
                    .collect(),
                float_print_ref: float_print_id
                    .map(|id| module.declare_func_in_func(id, builder.func)),
                float_mod_ref: float_mod_id.map(|id| module.declare_func_in_func(id, builder.func)),
                float_str_ref: float_str_id.map(|id| module.declare_func_in_func(id, builder.func)),
                math_refs: math_ids
                    .iter()
                    .map(|(op, id)| (*op, module.declare_func_in_func(*id, builder.func)))
                    .collect(),
                json_stringify_ref: json_ids
                    .get(&JsonOp::Stringify)
                    .map(|id| module.declare_func_in_func(*id, builder.func)),
                clone_ref: clone_id.map(|id| module.declare_func_in_func(id, builder.func)),
                stack_base: stack_base_id,
                stack_budget: stack_budget_id,
                stack_overflow_ref: stack_overflow_id
                    .map(|id| module.declare_func_in_func(id, builder.func)),
                frame_estimates: ir
                    .functions
                    .iter()
                    .map(|f| (f.name.clone(), frame_estimate(f)))
                    .collect(),
                strings: defined.clone(),
                pointer_ty,
                loops: Vec::new(),
            };
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            emitter.create_slots(&mut builder, slot_count(ir_func).max(1));
            // Guard before zeroing: zeroing a frame larger than
            // the remaining stack faults before the guard could
            // trip (audit221 big-frame). Main is guarded too;
            // the base was recorded by the wrapper/thread.
            emitter.emit_stack_guard(&mut builder, &mut module, 0);
            emitter.zero_slots(&mut builder);
            let mut arg_i = 0;
            for p in &ir_func.params {
                emitter.store_slot(&mut builder, p.slot, args[arg_i]);
                arg_i += 1;
                if let Some(ts) = p.tag {
                    emitter.store_slot(&mut builder, ts, args[arg_i]);
                    arg_i += 1;
                }
            }
            emitter.emit_block(&mut builder, &mut module, &ir_func.body);
            if ir_func.name == "main" {
                let zero = builder.ins().iconst(types::I32, 0);
                builder.ins().return_(&[zero]);
            } else {
                // Every path returns via IrInstr::Return; this is
                // the dead fallthrough block after the last return.
                let zero = builder.ins().iconst(types::I64, 0);
                if ir_func.ret_tag {
                    let neg = builder.ins().iconst(types::I64, -1);
                    builder.ins().return_(&[zero, neg]);
                } else {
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

    // Define grass.main_thread(arg) -> (void*)(long)grass.main()
    // and the exported main wrapper: run Grass main on a thread
    // with a dedicated stack so recursion depth is bounded by
    // the guard budget, not the host main-thread stack.
    // One 64 MiB attempt (56 MiB budget): smaller dedicated
    // stacks were tried and rejected — under the leak gate's
    // 48 MiB address-space cap a 16 MiB thread stack succeeds
    // but starves the heap arena, so every malloc mmaps and
    // 2M-iteration leak shapes crawl (4 suite timeouts). If
    // the pthread attempt fails, main runs inline with a
    // budget derived from the actual host stack limit
    // (getrlimit RLIMIT_STACK: an eighth of the limit, capped at
    // 7.5 MiB, no floor) instead of the assumed-8-MiB budget
    // that segfaulted on small host stacks (audit v2.1.5
    // residual; the old 32 KiB floor segfaulted the same way
    // below a 64 KiB host stack — audit221). Setting
    // GRASS_NO_DEDICATED_STACK to any value except "" or "0"
    // skips the pthread attempt and forces the inline path:
    // a portable way to exercise the fallback (ulimit -v
    // prevents exec on bionic, so tests cannot force it that
    // way on the phone). Whichever path runs grass.main
    // first records its frame address in grass.stack_base
    // and pre-checks main's estimated frame against the
    // budget, so main itself is guarded. Exit code is
    // preserved; a failed pthread_join is a loud stderr
    // error, never ignored.
    if let (
        Some(wrapper_id),
        Some(thread_id),
        Some((
            create_id,
            join_id,
            attr_init_id,
            attr_ss_id,
            attr_destroy_id,
            getrlimit_id,
            fputs_id,
            stderr_id,
        )),
    ) = (main_wrapper_id, main_thread_id, pthread_ids)
    {
        let main_frame_est = ir
            .functions
            .iter()
            .find(|f| f.name == "main")
            .map(frame_estimate)
            .unwrap_or(0);
        let mut thread_sig = Signature::new(call_conv);
        thread_sig.params.push(AbiParam::new(pointer_ty));
        thread_sig.returns.push(AbiParam::new(pointer_ty));
        ctx.func.signature = thread_sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let main_ref = module.declare_func_in_func(func_ids["main"], builder.func);
            let overflow_ref = module.declare_func_in_func(
                stack_overflow_id.expect("stack helper declared"),
                builder.func,
            );
            let base_local = module
                .declare_data_in_func(stack_base_id.expect("stack base declared"), builder.func);
            let budget_local = module.declare_data_in_func(
                stack_budget_id.expect("stack budget declared"),
                builder.func,
            );
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            // Record this frame as the guard base (main's frame
            // counts against the budget) and pre-check main's
            // estimated frame: a main larger than the budget
            // trips here, on the mapped thread stack, instead
            // of faulting inside its own frame.
            let base_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                0,
            ));
            let base_addr = builder.ins().stack_addr(pointer_ty, base_slot, 0);
            let base_ptr = builder.ins().symbol_value(pointer_ty, base_local);
            builder
                .ins()
                .store(MemFlagsData::new(), base_addr, base_ptr, 0);
            let budget_ptr = builder.ins().symbol_value(pointer_ty, budget_local);
            let budget = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), budget_ptr, 0);
            let est = builder.ins().iconst(types::I64, main_frame_est);
            let over = builder.ins().icmp(IntCC::SignedGreaterThan, est, budget);
            let over_block = builder.create_block();
            let ok_block = builder.create_block();
            builder.ins().brif(over, over_block, &[], ok_block, &[]);
            builder.switch_to_block(over_block);
            builder.seal_block(over_block);
            builder.ins().call(overflow_ref, &[]);
            builder.ins().jump(ok_block, &[]);
            builder.switch_to_block(ok_block);
            builder.seal_block(ok_block);
            let call = builder.ins().call(main_ref, &[]);
            let code = builder.inst_results(call)[0];
            let code64 = builder.ins().sextend(types::I64, code);
            builder.ins().return_(&[code64]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(thread_id, &mut ctx)
            .map_err(|e| format!("define main thread: {}", e))?;
        module.clear_context(&mut ctx);

        let mut wrapper_sig = Signature::new(call_conv);
        wrapper_sig.params.push(AbiParam::new(types::I32));
        wrapper_sig.params.push(AbiParam::new(pointer_ty));
        wrapper_sig.returns.push(AbiParam::new(types::I32));
        ctx.func.signature = wrapper_sig;
        let mut func_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
            let main_ref = module.declare_func_in_func(func_ids["main"], builder.func);
            let thread_ref = module.declare_func_in_func(thread_id, builder.func);
            let create_ref = module.declare_func_in_func(create_id, builder.func);
            let join_ref = module.declare_func_in_func(join_id, builder.func);
            let attr_init_ref = module.declare_func_in_func(attr_init_id, builder.func);
            let attr_ss_ref = module.declare_func_in_func(attr_ss_id, builder.func);
            let attr_destroy_ref = module.declare_func_in_func(attr_destroy_id, builder.func);
            let getrlimit_ref = module.declare_func_in_func(getrlimit_id, builder.func);
            let fputs_ref = module.declare_func_in_func(fputs_id, builder.func);
            let exit_ref = module.declare_func_in_func(
                exit_id.expect("exit declared for the wrapper"),
                builder.func,
            );
            let budget_local = module.declare_data_in_func(
                stack_budget_id.expect("stack budget declared"),
                builder.func,
            );
            let base_local = module
                .declare_data_in_func(stack_base_id.expect("stack base declared"), builder.func);
            let getenv_ref = module.declare_func_in_func(
                getenv_id.expect("getenv declared for the wrapper"),
                builder.func,
            );
            let overflow_ref = module.declare_func_in_func(
                stack_overflow_id.expect("stack helper declared"),
                builder.func,
            );
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            // args() (v2.4): record argc/argv for the sys
            // runtime before anything runs grass.main.
            if let (Some(argc_id), Some(argv_id)) = (sys_argc_id, sys_argv_id) {
                let params = builder.block_params(entry).to_vec();
                let argc64 = builder.ins().sextend(types::I64, params[0]);
                let argc_local = module.declare_data_in_func(argc_id, builder.func);
                let argc_ptr = builder.ins().symbol_value(pointer_ty, argc_local);
                builder
                    .ins()
                    .store(MemFlagsData::new(), argc64, argc_ptr, 0);
                let argv_local = module.declare_data_in_func(argv_id, builder.func);
                let argv_ptr = builder.ins().symbol_value(pointer_ty, argv_local);
                builder
                    .ins()
                    .store(MemFlagsData::new(), params[1], argv_ptr, 0);
            }
            // pthread_attr_t is opaque; 256 bytes covers glibc
            // (56) and bionic with room to spare. align_shift 4
            // (16 bytes): pthread_attr_t/pthread_t require at
            // least pointer alignment; do not rely on the frame
            // layout happening to provide it (v2.1.4 hardening
            // while diagnosing the phone test hang).
            let attr_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                256,
                4,
            ));
            let tid_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                4,
            ));
            let retval_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                4,
            ));
            // struct rlimit { rlim_t cur, max; } — 16 bytes.
            let rlimit_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                16,
                4,
            ));
            // Guard base for the inline path: this slot's
            // address is recorded in grass.stack_base before
            // grass.main runs inline.
            let base_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                0,
            ));
            let attr_ptr = builder.ins().stack_addr(pointer_ty, attr_slot, 0);
            let tid_ptr = builder.ins().stack_addr(pointer_ty, tid_slot, 0);
            let retval_ptr = builder.ins().stack_addr(pointer_ty, retval_slot, 0);
            let inline_block = builder.create_block();
            let inline_destroy_block = builder.create_block();
            let join_block = builder.create_block();
            // GRASS_NO_DEDICATED_STACK: set to any value except
            // "" or "0" forces the inline fallback, skipping
            // the pthread attempt entirely (portable fallback
            // forcing for tests; see the header comment above).
            let env_name_id = defined["GRASS_NO_DEDICATED_STACK"];
            let env_name_local = module.declare_data_in_func(env_name_id, builder.func);
            let env_name_ptr = builder.ins().symbol_value(pointer_ty, env_name_local);
            let call = builder.ins().call(getenv_ref, &[env_name_ptr]);
            let env_value = builder.inst_results(call)[0];
            let env_null = builder.ins().icmp_imm_s(IntCC::Equal, env_value, 0);
            let attr_block = builder.create_block();
            let env_check_block = builder.create_block();
            builder
                .ins()
                .brif(env_null, attr_block, &[], env_check_block, &[]);
            builder.switch_to_block(env_check_block);
            builder.seal_block(env_check_block);
            let byte0 = builder
                .ins()
                .load(types::I8, MemFlagsData::new(), env_value, 0);
            let empty = builder.ins().icmp_imm_s(IntCC::Equal, byte0, 0);
            let env_check2_block = builder.create_block();
            builder
                .ins()
                .brif(empty, attr_block, &[], env_check2_block, &[]);
            builder.switch_to_block(env_check2_block);
            builder.seal_block(env_check2_block);
            // byte0 is not NUL here, so byte1 is in bounds.
            let byte1 = builder
                .ins()
                .load(types::I8, MemFlagsData::new(), env_value, 1);
            let is_zero_digit = builder.ins().icmp_imm_s(IntCC::Equal, byte0, '0' as i64);
            let second_nul = builder.ins().icmp_imm_s(IntCC::Equal, byte1, 0);
            let is_off_value = builder.ins().band(is_zero_digit, second_nul);
            builder
                .ins()
                .brif(is_off_value, attr_block, &[], inline_block, &[]);
            builder.switch_to_block(attr_block);
            builder.seal_block(attr_block);
            let call = builder.ins().call(attr_init_ref, &[attr_ptr]);
            let rc = builder.inst_results(call)[0];
            let bad = builder.ins().icmp_imm_s(IntCC::NotEqual, rc, 0);
            let first_attempt = builder.create_block();
            builder
                .ins()
                .brif(bad, inline_block, &[], first_attempt, &[]);
            // Dedicated-stack attempt. The budget is
            // stored before pthread_create so the new thread can
            // never observe a stale larger budget; failure
            // falls through to the inline path, which
            // overwrites the budget from the host stack limit.
            let mut attempt_block = first_attempt;
            for (i, (stack_mib, budget_mib)) in [(64i64, 56i64)].iter().enumerate() {
                builder.switch_to_block(attempt_block);
                builder.seal_block(attempt_block);
                let next_block = if i == 0 {
                    inline_destroy_block
                } else {
                    builder.create_block()
                };
                let stack_size = builder.ins().iconst(types::I64, stack_mib * 1024 * 1024);
                let call = builder.ins().call(attr_ss_ref, &[attr_ptr, stack_size]);
                let rc = builder.inst_results(call)[0];
                let bad = builder.ins().icmp_imm_s(IntCC::NotEqual, rc, 0);
                let create_block = builder.create_block();
                builder.ins().brif(bad, next_block, &[], create_block, &[]);
                builder.switch_to_block(create_block);
                builder.seal_block(create_block);
                let budget_ptr = builder.ins().symbol_value(pointer_ty, budget_local);
                let budget = builder.ins().iconst(types::I64, budget_mib * 1024 * 1024);
                builder
                    .ins()
                    .store(MemFlagsData::new(), budget, budget_ptr, 0);
                let thread_fn = builder.ins().func_addr(pointer_ty, thread_ref);
                let null = builder.ins().iconst(types::I64, 0);
                let call = builder
                    .ins()
                    .call(create_ref, &[tid_ptr, attr_ptr, thread_fn, null]);
                let rc = builder.inst_results(call)[0];
                let bad = builder.ins().icmp_imm_s(IntCC::NotEqual, rc, 0);
                builder.ins().brif(bad, next_block, &[], join_block, &[]);
                attempt_block = next_block;
            }
            builder.switch_to_block(join_block);
            builder.seal_block(join_block);
            builder.ins().call(attr_destroy_ref, &[attr_ptr]);
            let tid = builder
                .ins()
                .stack_load(types::I64, types::I64, tid_slot, 0);
            let call = builder.ins().call(join_ref, &[tid, retval_ptr]);
            let rc = builder.inst_results(call)[0];
            let bad = builder.ins().icmp_imm_s(IntCC::NotEqual, rc, 0);
            let join_fail_block = builder.create_block();
            let join_ok_block = builder.create_block();
            builder
                .ins()
                .brif(bad, join_fail_block, &[], join_ok_block, &[]);
            builder.switch_to_block(join_fail_block);
            builder.seal_block(join_fail_block);
            // The thread's result is unknowable; say so loudly
            // on stderr and exit 1 rather than inventing a code.
            let data_id =
                defined["grass: could not wait for the main thread (pthread_join failed)\n"];
            let local = module.declare_data_in_func(data_id, builder.func);
            let msg_ptr = builder.ins().symbol_value(pointer_ty, local);
            let stderr_local = module.declare_data_in_func(stderr_id, builder.func);
            let stderr_addr = builder.ins().symbol_value(pointer_ty, stderr_local);
            let stderr_ptr = builder
                .ins()
                .load(pointer_ty, MemFlagsData::new(), stderr_addr, 0);
            emit_flush_stdout(
                &mut builder,
                &mut module,
                fflush_id,
                stdout_data_id,
                pointer_ty,
            );
            builder.ins().call(fputs_ref, &[msg_ptr, stderr_ptr]);
            let one = builder.ins().iconst(types::I32, 1);
            builder.ins().call(exit_ref, &[one]);
            builder.ins().jump(join_ok_block, &[]);
            builder.switch_to_block(join_ok_block);
            builder.seal_block(join_ok_block);
            let retval = builder
                .ins()
                .stack_load(types::I64, types::I64, retval_slot, 0);
            let code = builder.ins().ireduce(types::I32, retval);
            builder.ins().return_(&[code]);
            builder.switch_to_block(inline_destroy_block);
            builder.seal_block(inline_destroy_block);
            builder.ins().call(attr_destroy_ref, &[attr_ptr]);
            builder.ins().jump(inline_block, &[]);
            builder.switch_to_block(inline_block);
            builder.seal_block(inline_block);
            // Inline fallback: budget from the actual host stack
            // limit. RLIMIT_STACK is 3 on Linux and Android/
            // bionic (Grass's targets). An eighth of the limit:
            // the rest is headroom for libc startup + argv/env
            // above the guard base and for the overflow helper
            // below the trip point — at half, a 32 KiB host
            // stack (dash exec) still segfaulted in the helper
            // (audit221, measured), and at a quarter the phone
            // (bionic startup is heavier) died by signal with
            // no output at 32 KiB (v2.2.1 phone gate red
            // 217/218, measured); an eighth trips earlier and
            // leaves the helper more room. Below the platform
            // startup floor (argv/env + libc init alone exceed
            // the stack) no in-program guard can report — that
            // floor is platform- and environment-dependent and
            // outside the claim (see README);
            // capped at the old 7.5 MiB. No floor: the old
            // 32 KiB floor let recursion run past a smaller
            // host stack and segfault (audit221) — a tiny host
            // stack now yields a tiny budget and a clean
            // recursion-too-deep exit instead. RLIM_INFINITY
            // (-1, huge as unsigned, so the cap wins) or a
            // getrlimit failure keeps the 7.5 MiB cap: an
            // unbounded stack cannot be outrun by 7.5 MiB of
            // guarded recursion, and getrlimit does not fail on
            // Linux/bionic for a valid resource.
            let rlimit_ptr = builder.ins().stack_addr(pointer_ty, rlimit_slot, 0);
            let resource = builder.ins().iconst(types::I32, 3);
            let call = builder.ins().call(getrlimit_ref, &[resource, rlimit_ptr]);
            let rc = builder.inst_results(call)[0];
            let cur = builder
                .ins()
                .stack_load(types::I64, types::I64, rlimit_slot, 0);
            let eighth = builder.ins().ushr_imm_u(cur, 3);
            let cap = builder.ins().iconst(types::I64, 15 * 1024 * 1024 / 2);
            let over_cap = builder.ins().icmp(IntCC::UnsignedGreaterThan, eighth, cap);
            let capped = builder.ins().select(over_cap, cap, eighth);
            let failed = builder.ins().icmp_imm_s(IntCC::NotEqual, rc, 0);
            let budget = builder.ins().select(failed, cap, capped);
            let budget_ptr = builder.ins().symbol_value(pointer_ty, budget_local);
            builder
                .ins()
                .store(MemFlagsData::new(), budget, budget_ptr, 0);
            // Record this frame as the guard base (main's frame
            // counts against the budget) and pre-check main's
            // estimated frame, as in the thread function.
            let base_addr = builder.ins().stack_addr(pointer_ty, base_slot, 0);
            let base_ptr = builder.ins().symbol_value(pointer_ty, base_local);
            builder
                .ins()
                .store(MemFlagsData::new(), base_addr, base_ptr, 0);
            let est = builder.ins().iconst(types::I64, main_frame_est);
            let over = builder.ins().icmp(IntCC::SignedGreaterThan, est, budget);
            let over_block = builder.create_block();
            let ok_block = builder.create_block();
            builder.ins().brif(over, over_block, &[], ok_block, &[]);
            builder.switch_to_block(over_block);
            builder.seal_block(over_block);
            builder.ins().call(overflow_ref, &[]);
            builder.ins().jump(ok_block, &[]);
            builder.switch_to_block(ok_block);
            builder.seal_block(ok_block);
            let call = builder.ins().call(main_ref, &[]);
            let code = builder.inst_results(call)[0];
            builder.ins().return_(&[code]);
            builder.finalize(frontend_config);
        }
        module
            .define_function(wrapper_id, &mut ctx)
            .map_err(|e| format!("define main wrapper: {}", e))?;
        module.clear_context(&mut ctx);
    }

    let product = module.finish();
    let obj_bytes = product
        .emit()
        .map_err(|e| format!("emit object file: {}", e))?;
    std::fs::write(obj_path, obj_bytes)
        .map_err(|e| format!("write {}: {}", obj_path.display(), e))?;
    // The C runtimes this program needs, in link order. They
    // are compiled (or reused from the object cache) by
    // link(), which owns the cc invocation.
    let mut runtimes: Vec<&'static RuntimeSpec> = Vec::new();
    if needs.json {
        runtimes.push(&JSON_RUNTIME);
    }
    if needs.http {
        runtimes.push(&HTTP_RUNTIME);
    }
    if needs.sys {
        runtimes.push(&SYS_RUNTIME);
    }
    if needs.float {
        runtimes.push(&FLOAT_RUNTIME);
    }
    if needs.clone {
        runtimes.push(&CLONE_RUNTIME);
    }
    Ok(runtimes)
}

/// Link an object file into an executable with the system C compiler.
/// Bounded (v2.1.5): output goes to a temp file (no pipe to
/// deadlock on) and the wait has a 120s deadline, so a hung
/// linker is a named error instead of a silent infinite wait.
/// The embedded C runtimes are compiled first, through the
/// object cache (v3.26.0, runtime_cache.rs): a verified cached
/// object is copied beside the program object, anything else
/// compiles fresh. The final link always runs.
pub fn link(
    obj_path: &Path,
    output: &Path,
    runtimes: &[&'static RuntimeSpec],
) -> Result<(), String> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let config = runtime_cache::CacheConfig::from_env();
    // Probe the compiler identity once for every runtime in
    // this link. A failed probe disables caching for this
    // build only; the fresh compile names the real error.
    let scratch_dir = obj_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let compiler = if runtimes.is_empty() || config.dir.is_none() {
        None
    } else {
        runtime_cache::compiler_identity(&cc, scratch_dir)
    };
    let env_digest = runtime_cache::driver_env_digest(&cc);
    let mut runtime_objects: Vec<std::path::PathBuf> = Vec::new();
    for spec in runtimes {
        match runtime_cache::runtime_object(
            spec,
            obj_path,
            &cc,
            &config,
            compiler.as_deref(),
            &env_digest,
        ) {
            Ok(object) => runtime_objects.push(object),
            Err(message) => {
                for object in &runtime_objects {
                    let _ = std::fs::remove_file(object);
                }
                return Err(message);
            }
        }
    }
    let has_http_runtime = runtimes.iter().any(|spec| spec.name == "http_runtime");
    let has_float_runtime = runtimes.iter().any(|spec| spec.name == "float_runtime");
    let result = link_objects(
        obj_path,
        output,
        &cc,
        &runtime_objects,
        has_float_runtime,
        has_http_runtime,
    );
    for object in &runtime_objects {
        let _ = std::fs::remove_file(object);
    }
    result
}

fn link_objects(
    obj_path: &Path,
    output: &Path,
    cc: &str,
    runtime_objects: &[std::path::PathBuf],
    has_float_runtime: bool,
    has_http_runtime: bool,
) -> Result<(), String> {
    let log_path = obj_path.with_extension("link.log");
    let log = std::fs::File::create(&log_path)
        .map_err(|e| format!("could not create linker log {}: {}", log_path.display(), e))?;
    let log_err = log
        .try_clone()
        .map_err(|e| format!("could not clone linker log handle: {}", e))?;
    let mut cmd = Command::new(cc);
    cmd.arg(obj_path);
    for object in runtime_objects {
        cmd.arg(object);
    }
    cmd.arg("-o").arg(output);
    if has_float_runtime {
        // fmod lives in libm on glibc/Bionic (CP5).
        cmd.arg("-lm");
    }
    if has_http_runtime {
        // System OpenSSL (v2.3): Termux `pkg install openssl`.
        cmd.arg("-lssl").arg("-lcrypto");
    }
    let mut child = cmd
        .stdout(log)
        .stderr(log_err)
        .spawn()
        .map_err(|e| format!("could not run linker '{}': {} (is a C compiler installed? on Termux: pkg install clang)", cc, e))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&log_path);
                    return Err(format!("linker '{}' timed out after 120s (killed)", cc));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(format!("could not wait for linker '{}': {}", cc, e)),
        }
    };
    let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_file(&log_path);
    if !status.success() {
        let hint = if has_http_runtime {
            "\n(this program uses http_*: it needs the system OpenSSL; on Termux: pkg install openssl ca-certificates)"
        } else {
            ""
        };
        return Err(format!(
            "linker '{}' failed:\n{}{}",
            cc,
            log_text.trim(),
            hint
        ));
    }
    Ok(())
}
