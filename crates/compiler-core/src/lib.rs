//! Compilador de Mini-Rust (`#![no_std]`) con tres destinos: RV32IM, Mini-MIPS32 y Mini-ARM32.
//!
//! La biblioteca es determinista y no hace E/S. Ninguna entrada debe provocar un `panic`.

pub mod ast;
pub mod devices;
pub mod diag;
pub mod eval;
pub mod ir;
pub mod lexer;
pub mod lower;
pub mod opt;
pub mod parser;
pub mod sema;
pub mod span;
pub mod tast;

use diag::{Diagnostic, Diagnostics};

/// Tamaño máximo del fuente, en bytes.
pub const MAX_SOURCE: usize = 64 * 1024;
/// Pila de los hilos de compilación: las fases son recursivas sobre un árbol de altura acotada.
const COMPILE_STACK: usize = 64 << 20;

/// Resultado del *frontend*.
pub struct Checked {
    pub program: Option<tast::TProgram>,
    pub diagnostics: Vec<Diagnostic>,
    pub borrow: sema::BorrowReport,
}

/// Análisis léxico, sintáctico y semántico.
pub fn check(source: &str) -> Checked {
    on_big_stack(|| check_here(source)).unwrap_or_else(|| Checked {
        program: None,
        diagnostics: vec![internal_error()],
        borrow: sema::BorrowReport::default(),
    })
}

fn check_here(source: &str) -> Checked {
    let mut diags = Diagnostics::default();
    let mut out = (None, None);
    if source.len() > MAX_SOURCE {
        diags.push(
            Diagnostic::error(
                "L0010",
                span::Span {
                    line: 1,
                    col: 1,
                    start: 0,
                    end: 1,
                },
                "fuente demasiado grande",
            )
            .label(format!(
                "ocupa {} bytes y el máximo son {MAX_SOURCE}",
                source.len()
            )),
        );
    } else {
        let toks = lexer::lex(source, &mut diags);
        let ast = parser::parse(&toks, &mut diags);
        if !diags.has_errors() {
            out = sema::analyze(&ast, &mut diags);
        }
    }
    Checked {
        program: out.0,
        borrow: out.1.unwrap_or_default(),
        diagnostics: diags.into_vec(),
    }
}

/// Ejecuta `f` en un hilo con pila suficiente. `None` si el hilo no se pudo crear o falló.
pub(crate) fn on_big_stack<T: Send>(f: impl FnOnce() -> T + Send) -> Option<T> {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(COMPILE_STACK)
            .spawn_scoped(s, f)
            .ok()?
            .join()
            .ok()
    })
}

pub(crate) fn internal_error() -> Diagnostic {
    Diagnostic::error(
        "ICE",
        span::Span {
            line: 1,
            col: 1,
            start: 0,
            end: 1,
        },
        "error interno del compilador",
    )
    .label("esto es un fallo de compiler-studio, no de tu programa")
}
