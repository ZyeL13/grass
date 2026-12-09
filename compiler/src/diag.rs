//! Diagnostics: how `grassc` reports a problem.
//!
//! WHY this file exists: a compiler that panics with a Rust stack trace
//! is useless to a human. Every error in v0 is one `Diagnostic` — a file,
//! a line, a column and a plain-language message — and it is printed
//! either as JSON (for the Go CLI to parse) or as one human-readable line.

/// One compiler error. `line`/`column` are 1-based; 0 means "no position"
/// (for example a linker failure, which has no source location).
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl Diagnostic {
    pub fn new(file: &str, line: usize, column: usize, message: impl Into<String>) -> Self {
        Diagnostic {
            file: file.to_string(),
            line,
            column,
            message: message.into(),
        }
    }

    /// `examples/hello.grass:2:10: error: unterminated string literal`
    pub fn to_human(&self) -> String {
        if self.line == 0 {
            format!("{}: error: {}", self.file, self.message)
        } else {
            format!(
                "{}:{}:{}: error: {}",
                self.file, self.line, self.column, self.message
            )
        }
    }
}

/// Escape a string for embedding in JSON. Hand-rolled on purpose: the
/// compiler has no JSON dependency, and this is the only place JSON is
/// produced, so a tiny escaper is easier to audit than a whole crate.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `{"diagnostics":[{"file":...,"line":...,"column":...,"severity":"error","message":...}]}`
pub fn diagnostics_to_json(diags: &[Diagnostic]) -> String {
    let mut out = String::from("{\"diagnostics\":[");
    for (i, d) in diags.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"file\":\"{}\",\"line\":{},\"column\":{},\"severity\":\"error\",\"message\":\"{}\"}}",
            json_escape(&d.file),
            d.line,
            d.column,
            json_escape(&d.message)
        ));
    }
    out.push_str("]}");
    out
}

/// Print diagnostics the way the caller asked: JSON on stdout when
/// `--diagnostics-json` was passed (the Go CLI parses this), otherwise
/// one human-readable line per diagnostic on stderr.
pub fn emit(diags: &[Diagnostic], as_json: bool) {
    if as_json {
        println!("{}", diagnostics_to_json(diags));
    } else {
        for d in diags {
            eprintln!("{}", d.to_human());
        }
    }
}
