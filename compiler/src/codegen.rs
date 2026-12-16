//! Codegen: Grass IR -> native executable, via Cranelift.
//!
//! Arrays are heap blocks `[refcount][length][depth][elem0]...`
//! (v2.0.0 reference counting). Retain is an inline increment;
//! release is a recursive helper (`grass.release`) that decrements,
//! releases elements when depth > 0, and frees at zero. Values are
//! uniformly i64 words; unproven (polymorphic) values carry a
//! second depth-tag word in slots/arguments/returns, placed by
//! `rc.rs`. Indexing is bounds-checked; malloc failure is a clean
//! out-of-memory exit. Linking uses the system `cc` (glibc on
//! Linux, Bionic on Termux).

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    types, AbiParam, Block, BlockArg, FuncRef, InstBuilder, MemFlagsData, Signature, StackSlot,
    StackSlotData, StackSlotKind, Type, Value,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataDescription, DataId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};

use crate::ir::{DepthSpec, IrBinOp, IrExpr, IrInstr, IrModule, IrType};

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

struct Emitter {
    slots: Vec<StackSlot>,
    funcs: HashMap<String, FuncRef>,
    puts_ref: FuncRef,
    printf_ref: FuncRef,
    malloc_ref: Option<FuncRef>,
    release_ref: Option<FuncRef>,
    strlen_ref: Option<FuncRef>,
    putchar_ref: Option<FuncRef>,
    bounds_ref: Option<FuncRef>,
    oom_ref: Option<FuncRef>,
    memcpy_ref: Option<FuncRef>,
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

    fn emit_depth(
        &mut self,
        builder: &mut FunctionBuilder,
        module: &mut ObjectModule,
        spec: &DepthSpec,
    ) -> Value {
        match spec {
            DepthSpec::Const(d) => builder.ins().iconst(types::I64, *d),
            DepthSpec::FromTag(tag_slot) => {
                let tag = self.load_slot(builder, *tag_slot);
                let plus = builder.ins().iadd_imm_s(tag, 1);
                let zero = builder.ins().iconst(types::I64, 0);
                let cond = builder
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, tag, 0);
                builder.ins().select(cond, plus, zero)
            }
            DepthSpec::MaxBaseTag { base, tag } => {
                let base_ptr = self.emit_expr(builder, module, base);
                let base_depth = builder
                    .ins()
                    .load(types::I64, MemFlagsData::new(), base_ptr, 16);
                let tag_v = self.load_slot(builder, *tag);
                let plus = builder.ins().iadd_imm_s(tag_v, 1);
                let zero = builder.ins().iconst(types::I64, 0);
                let cond = builder
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, tag_v, 0);
                let tag_depth = builder.ins().select(cond, plus, zero);
                let gt = builder
                    .ins()
                    .icmp(IntCC::SignedGreaterThan, base_depth, tag_depth);
                builder.ins().select(gt, base_depth, tag_depth)
            }
            DepthSpec::MaxOldTag(_) => {
                unreachable!("MaxOldTag is handled by IndexStore, which knows the old depth")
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
            IrExpr::Str(s) => {
                let data_id = self.strings[s];
                let local = module.declare_data_in_func(data_id, builder.func);
                builder.ins().symbol_value(self.pointer_ty, local)
            }
            IrExpr::Bool(b) => builder.ins().iconst(types::I64, *b as i64),
            IrExpr::Var { slot, .. } => self.load_slot(builder, *slot),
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
                    .load(types::I64, MemFlagsData::new(), addr, 24)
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
            IrExpr::TagFromDepth { array_slot } => {
                let ptr = self.load_slot(builder, *array_slot);
                let depth = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 16);
                let minus = builder.ins().iadd_imm_s(depth, -1);
                let neg = builder.ins().iconst(types::I64, -1);
                let cond = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, depth, 0);
                builder.ins().select(cond, minus, neg)
            }
            IrExpr::DepthOf { slot } => {
                let ptr = self.load_slot(builder, *slot);
                builder.ins().load(types::I64, MemFlagsData::new(), ptr, 16)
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
        let zero = builder.ins().iconst(types::I64, 0);
        for _ in 0..count {
            let stack_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                0,
            ));
            builder.ins().stack_store(types::I64, zero, stack_slot, 0);
            self.slots.push(stack_slot);
        }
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
                    .load(types::I64, MemFlagsData::new(), addr, 24);
                self.emit_print_elem(builder, module, elem_val, &elem);
                let next = builder.ins().iadd_imm_s(i, 1);
                builder.ins().jump(header, &[BlockArg::Value(next)]);
                builder.seal_block(header);
                builder.switch_to_block(exit);
                builder.seal_block(exit);
                self.emit_putchar(builder, ']' as i64);
                self.emit_putchar(builder, '\n' as i64);
            }
            IrType::Unknown => {
                unreachable!("typechecker must reject printing an unknown-typed value")
            }
        }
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
            IrType::Array(_) | IrType::Unknown => {
                unreachable!("typechecker must reject printing nested or unknown-typed arrays")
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
                IrInstr::ArrayLit { slot, elems, depth } => {
                    let values: Vec<Value> = elems
                        .iter()
                        .map(|e| self.emit_expr(builder, module, e))
                        .collect();
                    let depth_v = self.emit_depth(builder, module, depth);
                    let size = builder
                        .ins()
                        .iconst(types::I64, ((elems.len() + 3) * 8) as i64);
                    let ptr = self.emit_malloc(builder, size);
                    let one = builder.ins().iconst(types::I64, 1);
                    builder.ins().store(MemFlagsData::new(), one, ptr, 0);
                    let len_val = builder.ins().iconst(types::I64, elems.len() as i64);
                    builder.ins().store(MemFlagsData::new(), len_val, ptr, 8);
                    builder.ins().store(MemFlagsData::new(), depth_v, ptr, 16);
                    for (i, v) in values.iter().enumerate() {
                        builder
                            .ins()
                            .store(MemFlagsData::new(), *v, ptr, ((i + 3) * 8) as i32);
                    }
                    self.store_slot(builder, *slot, ptr);
                }
                IrInstr::Push {
                    slot,
                    base,
                    value,
                    depth,
                } => {
                    let src = self.emit_expr(builder, module, base);
                    let val = self.emit_expr(builder, module, value);
                    let depth_v = self.emit_depth(builder, module, depth);
                    let len = builder.ins().load(types::I64, MemFlagsData::new(), src, 8);
                    let base_depth = builder.ins().load(types::I64, MemFlagsData::new(), src, 16);
                    let words = builder.ins().iadd_imm_s(len, 4);
                    let size = builder.ins().imul_imm_s(words, 8);
                    let dst = self.emit_malloc(builder, size);
                    let old_words = builder.ins().iadd_imm_s(len, 3);
                    let old_size = builder.ins().imul_imm_s(old_words, 8);
                    builder.ins().call(
                        self.memcpy_ref.expect("memcpy declared"),
                        &[dst, src, old_size],
                    );
                    let one = builder.ins().iconst(types::I64, 1);
                    builder.ins().store(MemFlagsData::new(), one, dst, 0);
                    let new_len = builder.ins().iadd_imm_s(len, 1);
                    builder.ins().store(MemFlagsData::new(), new_len, dst, 8);
                    builder.ins().store(MemFlagsData::new(), depth_v, dst, 16);
                    // Retain copied elements when they are counted
                    // references (base depth > 0).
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
                    let depth_pos =
                        builder
                            .ins()
                            .icmp_imm_s(IntCC::SignedGreaterThan, base_depth, 0);
                    let both = builder.ins().band(cond, depth_pos);
                    builder
                        .ins()
                        .brif(both, body, &[BlockArg::Value(i)], exit, &[]);
                    builder.switch_to_block(body);
                    let i = builder.block_params(body)[0];
                    let offset = builder.ins().imul_imm_s(i, 8);
                    let addr = builder.ins().iadd(dst, offset);
                    let elem = builder
                        .ins()
                        .load(types::I64, MemFlagsData::new(), addr, 24);
                    self.emit_retain(builder, elem);
                    let next = builder.ins().iadd_imm_s(i, 1);
                    builder.ins().jump(header, &[BlockArg::Value(next)]);
                    builder.seal_block(header);
                    builder.seal_block(body);
                    builder.switch_to_block(exit);
                    builder.seal_block(exit);
                    let addr = builder.ins().iadd(dst, old_size);
                    builder.ins().store(MemFlagsData::new(), val, addr, 0);
                    self.store_slot(builder, *slot, dst);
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
                    depth,
                } => {
                    let ptr = self.load_slot(builder, *slot);
                    let idx = self.emit_expr(builder, module, index);
                    let v = self.emit_expr(builder, module, value);
                    let old_depth = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 16);
                    // Release the old element when elements are
                    // counted references (depth > 0). The new value
                    // was already retained by the placement pass,
                    // so storing an element into itself is safe.
                    let offset = builder.ins().imul_imm_s(idx, 8);
                    let addr = builder.ins().iadd(ptr, offset);
                    let old = builder
                        .ins()
                        .load(types::I64, MemFlagsData::new(), addr, 24);
                    let depth_pos =
                        builder
                            .ins()
                            .icmp_imm_s(IntCC::SignedGreaterThan, old_depth, 0);
                    let rel_block = builder.create_block();
                    let ok_block = builder.create_block();
                    builder.ins().brif(depth_pos, rel_block, &[], ok_block, &[]);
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
                    builder.ins().store(MemFlagsData::new(), v, addr, 24);
                    if let Some(spec) = depth {
                        let new_depth = match spec {
                            DepthSpec::MaxOldTag(tag_slot) => {
                                let tag_v = self.load_slot(builder, *tag_slot);
                                let plus = builder.ins().iadd_imm_s(tag_v, 1);
                                let zero = builder.ins().iconst(types::I64, 0);
                                let cond = builder.ins().icmp_imm_s(
                                    IntCC::SignedGreaterThanOrEqual,
                                    tag_v,
                                    0,
                                );
                                let tag_depth = builder.ins().select(cond, plus, zero);
                                let gt = builder.ins().icmp(
                                    IntCC::SignedGreaterThan,
                                    old_depth,
                                    tag_depth,
                                );
                                builder.ins().select(gt, old_depth, tag_depth)
                            }
                            other => self.emit_depth(builder, module, other),
                        };
                        builder.ins().store(MemFlagsData::new(), new_depth, ptr, 16);
                    }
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
}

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
        _ => {}
    }
}

fn collect_depth(
    spec: &DepthSpec,
    strings: &mut std::collections::HashSet<String>,
    needs: &mut Needs,
) {
    if let DepthSpec::MaxBaseTag { base, .. } = spec {
        collect_expr(base, strings, needs);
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
            IrInstr::ArrayLit { elems, depth, .. } => {
                needs.malloc = true;
                needs.release = true;
                for e in elems {
                    collect_expr(e, strings, needs);
                }
                collect_depth(depth, strings, needs);
            }
            IrInstr::Push {
                base, value, depth, ..
            } => {
                needs.malloc = true;
                needs.memcpy = true;
                needs.release = true;
                collect_expr(base, strings, needs);
                collect_expr(value, strings, needs);
                collect_depth(depth, strings, needs);
            }
            IrInstr::BoundsCheck { index, .. } => {
                needs.bounds = true;
                collect_expr(index, strings, needs);
            }
            IrInstr::IndexStore {
                index,
                value,
                depth,
                ..
            } => {
                needs.bounds = true;
                needs.release = true;
                collect_expr(index, strings, needs);
                collect_expr(value, strings, needs);
                if let Some(spec) = depth {
                    collect_depth(spec, strings, needs);
                }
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
            IrExpr::Neg(inner) => expr_max(inner, max),
            IrExpr::Bin { left, right, .. } => {
                expr_max(left, max);
                expr_max(right, max);
            }
            IrExpr::Index { array, index, .. } => {
                expr_max(array, max);
                expr_max(index, max);
            }
            IrExpr::Len { value, .. } => expr_max(value, max),
            IrExpr::TagFromDepth { array_slot } => *max = (*max).max(array_slot + 1),
            IrExpr::DepthOf { slot } => *max = (*max).max(slot + 1),
            _ => {}
        }
    }
    fn depth_max(spec: &DepthSpec, max: &mut usize) {
        match spec {
            DepthSpec::FromTag(ts) | DepthSpec::MaxOldTag(ts) => *max = (*max).max(ts + 1),
            DepthSpec::MaxBaseTag { base, tag } => {
                expr_max(base, max);
                *max = (*max).max(tag + 1);
            }
            DepthSpec::Const(_) => {}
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
                IrInstr::ArrayLit { slot, elems, depth } => {
                    *max = (*max).max(slot + 1);
                    for e in elems {
                        expr_max(e, max);
                    }
                    depth_max(depth, max);
                }
                IrInstr::Push {
                    slot,
                    base,
                    value,
                    depth,
                } => {
                    *max = (*max).max(slot + 1);
                    expr_max(base, max);
                    expr_max(value, max);
                    depth_max(depth, max);
                }
                IrInstr::IndexStore {
                    slot,
                    index,
                    value,
                    depth,
                } => {
                    *max = (*max).max(slot + 1);
                    expr_max(index, max);
                    expr_max(value, max);
                    if let Some(spec) = depth {
                        depth_max(spec, max);
                    }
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

/// Lower the IR module to a Cranelift object file at `obj_path`.
pub fn emit_object(ir: &IrModule, obj_path: &Path) -> Result<(), String> {
    let isa = host_isa()?;
    let call_conv = isa.default_call_conv();
    let pointer_ty = isa.pointer_type();

    let builder = ObjectBuilder::new(isa, "grass", cranelift_module::default_libcall_names())
        .map_err(|e| format!("cranelift object builder: {}", e))?;
    let mut module = ObjectModule::new(builder);

    let mut string_set: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut needs = Needs::default();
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
        Some(declare_libc(
            &mut module,
            "malloc",
            &[types::I64],
            &[pointer_ty],
        )?)
    } else {
        None
    };
    let free_id = if needs.release {
        Some(declare_libc(&mut module, "free", &[pointer_ty], &[])?)
    } else {
        None
    };
    let strlen_id = if needs.strlen {
        Some(declare_libc(
            &mut module,
            "strlen",
            &[pointer_ty],
            &[types::I64],
        )?)
    } else {
        None
    };
    let putchar_id = if needs.putchar {
        Some(declare_libc(
            &mut module,
            "putchar",
            &[types::I32],
            &[types::I32],
        )?)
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
    let oom_id = if needs.malloc {
        Some(
            module
                .declare_function("grass.oom", Linkage::Local, &oom_sig)
                .map_err(|e| format!("declare oom helper: {}", e))?,
        )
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

    // Define grass.release(ptr): null-safe, decrement, at zero
    // release elements (depth > 0) then free.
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
            let depth = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 16);
            let len = builder.ins().load(types::I64, MemFlagsData::new(), ptr, 8);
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
            let depth_pos = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, depth, 0);
            let both = builder.ins().band(cond, depth_pos);
            builder
                .ins()
                .brif(both, body, &[BlockArg::Value(i)], exit, &[]);
            builder.switch_to_block(body);
            let i = builder.block_params(body)[0];
            let offset = builder.ins().imul_imm_s(i, 8);
            let addr = builder.ins().iadd(ptr, offset);
            let elem = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), addr, 24);
            builder.ins().call(self_ref, &[elem]);
            let next_i = builder.ins().iadd_imm_s(i, 1);
            builder.ins().jump(header, &[BlockArg::Value(next_i)]);
            builder.seal_block(header);
            builder.seal_block(body);
            builder.switch_to_block(exit);
            builder.seal_block(exit);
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
                printf_ref,
                malloc_ref: malloc_id.map(|id| module.declare_func_in_func(id, builder.func)),
                release_ref: release_id.map(|id| module.declare_func_in_func(id, builder.func)),
                strlen_ref: strlen_id.map(|id| module.declare_func_in_func(id, builder.func)),
                putchar_ref: putchar_id.map(|id| module.declare_func_in_func(id, builder.func)),
                bounds_ref: bounds_id.map(|id| module.declare_func_in_func(id, builder.func)),
                oom_ref: oom_id.map(|id| module.declare_func_in_func(id, builder.func)),
                memcpy_ref: memcpy_id.map(|id| module.declare_func_in_func(id, builder.func)),
                strings: defined.clone(),
                pointer_ty,
                loops: Vec::new(),
            };
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);
            let args = builder.block_params(entry).to_vec();
            emitter.create_slots(&mut builder, slot_count(ir_func));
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

    let product = module.finish();
    let obj_bytes = product
        .emit()
        .map_err(|e| format!("emit object file: {}", e))?;
    std::fs::write(obj_path, obj_bytes)
        .map_err(|e| format!("write {}: {}", obj_path.display(), e))?;
    Ok(())
}

/// Link an object file into an executable with the system C compiler.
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
