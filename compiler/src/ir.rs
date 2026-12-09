//! Grass IR: the compiler's own intermediate representation.
//!
//! WHY a separate IR instead of lowering the AST straight to Cranelift:
//! the AST is syntax (how the programmer wrote it); the IR is meaning
//! (what the program does). When v0 grows — variables, then ownership —
//! the new checks and optimisations will live here, and the Cranelift
//! backend will not have to learn about syntax at all. In v0 the IR is
//! deliberately tiny: one function, one instruction kind.

use crate::ast::{Program, Stmt};

/// One IR instruction. v0 has exactly one: print a constant string.
#[derive(Debug, Clone)]
pub enum IrInstr {
    /// Print `text` followed by a newline (via libc `puts`).
    PrintStr { text: String },
}

/// One IR function: a name and a flat list of instructions.
/// No control flow in v0, so a flat list is the whole truth.
// `name` is kept so IR dumps stay readable in later versions.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct IrFunction {
    pub name: String,
    pub body: Vec<IrInstr>,
}

/// A whole IR module: the functions of one program.
#[derive(Debug, Clone)]
pub struct IrModule {
    pub functions: Vec<IrFunction>,
}

/// Lower an AST program to Grass IR. This is also where the v0
/// "typecheck" lives: it is a stub that accepts exactly the shape the
/// parser already enforced (one `main`, only `print` of a string
/// literal), and rejects anything else rather than guessing.
///
/// WHY a stub, stated plainly: a real type checker needs variables and
/// types, which v0 does not have yet. A fake one that pretended to check
/// would be worse than an honest stub.
pub fn typecheck_and_lower(prog: &Program) -> Result<IrModule, String> {
    if prog.main_fn.name != "main" {
        return Err("internal error: expected fn main".to_string());
    }
    let mut body = Vec::new();
    for stmt in &prog.main_fn.body {
        match stmt {
            // The parser already proved this is a string literal, so
            // the stub has nothing left to prove — it just records it.
            Stmt::Print { text, .. } => body.push(IrInstr::PrintStr { text: text.clone() }),
        }
    }
    Ok(IrModule {
        functions: vec![IrFunction {
            name: "main".to_string(),
            body,
        }],
    })
}
