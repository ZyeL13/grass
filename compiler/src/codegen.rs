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

use std::path::Path;
use std::process::Command;

use cranelift_codegen::ir::{types, AbiParam, InstBuilder, Signature};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataDescription, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};

use crate::ir::{IrInstr, IrModule};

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
    // is one print; there is nothing worth optimising yet, and on a
    // phone compile speed matters more than a few saved cycles.
    flag_builder
        .set("opt_level", "none")
        .map_err(|e| e.to_string())?;
    let flags = settings::Flags::new(flag_builder);
    isa_builder.finish(flags).map_err(|e| e.to_string())
}

/// Lower the IR module to a Cranelift object file at `obj_path`.
pub fn emit_object(ir: &IrModule, obj_path: &Path) -> Result<(), String> {
    let isa = host_isa()?;
    let call_conv = isa.default_call_conv();
    let pointer_ty = isa.pointer_type();

    let builder = ObjectBuilder::new(isa, "grass", cranelift_module::default_libcall_names())
        .map_err(|e| format!("cranelift object builder: {}", e))?;
    let mut module = ObjectModule::new(builder);

    // --- Declare the libc function we call: `int puts(const char *)`.
    // `puts` prints the string plus a newline, which is exactly what
    // v0's `print` means. It lives in libc, so it is an Import: the
    // linker resolves it, we never implement it.
    let mut puts_sig = Signature::new(call_conv);
    puts_sig.params.push(AbiParam::new(pointer_ty));
    puts_sig.returns.push(AbiParam::new(types::I32));
    let puts_id = module
        .declare_function("puts", Linkage::Import, &puts_sig)
        .map_err(|e| format!("declare puts: {}", e))?;

    // --- Declare `main`, the program entry point.
    let mut main_sig = Signature::new(call_conv);
    main_sig.returns.push(AbiParam::new(types::I32));
    let main_id = module
        .declare_function("main", Linkage::Export, &main_sig)
        .map_err(|e| format!("declare main: {}", e))?;

    // --- One data object per printed string. Each string is stored
    // NUL-terminated (C strings end at the first zero byte), read-only.
    let mut string_datas = Vec::new();
    for (idx, func) in ir.functions.iter().enumerate() {
        let _ = idx; // v0 has one function; the loop keeps this honest later
        for instr in &func.body {
            // IrInstr has exactly one variant in v0, so this always
            // matches; a plain `let` says so instead of pretending
            // there is a case to miss.
            let IrInstr::PrintStr { text } = instr;
            let name = format!("grass.str.{}", string_datas.len());
            let data_id = module
                .declare_data(&name, Linkage::Local, false, false)
                .map_err(|e| format!("declare string data: {}", e))?;
            let mut bytes = text.clone().into_bytes();
            bytes.push(0); // NUL terminator for puts
            let mut data_desc = DataDescription::new();
            data_desc.define(bytes.into_boxed_slice());
            module
                .define_data(data_id, &data_desc)
                .map_err(|e| format!("define string data: {}", e))?;
            string_datas.push(data_id);
        }
    }

    // --- Define `main`: for each print, call puts(pointer to string),
    // then return 0.
    let mut ctx = module.make_context();
    ctx.func.signature = main_sig;
    let mut func_ctx = FunctionBuilderContext::new();
    // The frontend needs to know the target's calling convention and
    // pointer width; the module already knows both.
    let frontend_config = module.target_config();
    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
        let puts_ref = module.declare_func_in_func(puts_id, builder.func);
        let entry = builder.create_block();
        builder.switch_to_block(entry);
        builder.seal_block(entry);

        let mut data_idx = 0usize;
        for func in &ir.functions {
            for _instr in &func.body {
                // One data object per print, in the same order they were
                // declared above.
                let data_id = string_datas[data_idx];
                data_idx += 1;
                let local = module.declare_data_in_func(data_id, builder.func);
                let ptr = builder.ins().symbol_value(pointer_ty, local);
                builder.ins().call(puts_ref, &[ptr]);
            }
        }
        let zero = builder.ins().iconst(types::I32, 0);
        builder.ins().return_(&[zero]);
        builder.finalize(frontend_config);
    }
    module
        .define_function(main_id, &mut ctx)
        .map_err(|e| format!("define main: {}", e))?;
    module.clear_context(&mut ctx);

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
