//! Compilador de Mini-Rust (`#![no_std]`) con tres destinos: RV32IM, Mini-MIPS32 y Mini-ARM32.
//!
//! La biblioteca es determinista y no hace E/S. Ninguna entrada debe provocar un `panic`.

pub mod ast;
pub mod astview;
pub mod backend;
pub mod devices;
pub mod diag;
pub mod eval;
pub mod examples;
pub mod ir;
pub mod lexer;
pub mod lower;
pub mod opt;
pub mod parser;
pub mod regalloc;
pub mod sema;
pub mod span;
pub mod tast;
pub mod vm;

use backend::{CompiledOutput, TargetArch};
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
            ))
            .hint("reduce el programa: suele deberse a tablas o código repetido"),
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

/// Resultado de todas las fases.
pub struct Compilation {
    pub target: TargetArch,
    pub level: u8,
    pub program: Option<tast::TProgram>,
    pub diagnostics: Vec<Diagnostic>,
    pub borrow: sema::BorrowReport,
    pub ast: astview::Summary,
    /// IR recién generada y tras optimizar.
    pub ir_before: Option<ir::Module>,
    pub ir_after: Option<ir::Module>,
    pub opt: opt::OptStats,
    pub output: Option<CompiledOutput>,
}

/// Compila `source` para `target` con nivel de optimización 0, 1 o 2.
pub fn compile(source: &str, target: TargetArch, level: u8) -> Compilation {
    let level = level.min(2);
    let empty = |diagnostics| Compilation {
        target,
        level,
        program: None,
        diagnostics,
        borrow: sema::BorrowReport::default(),
        ast: astview::Summary::default(),
        ir_before: None,
        ir_after: None,
        opt: opt::OptStats::default(),
        output: None,
    };
    let done = on_big_stack(|| {
        let c = check_here(source);
        let mut out = empty(c.diagnostics);
        out.borrow = c.borrow;
        if let Some(p) = c.program {
            out.ast = astview::summary(&p);
            let before = lower::lower(&p);
            let mut after = before.clone();
            let no_calls = target.is_soft();
            out.opt = opt::optimize(&mut after, opt::Config { level, no_calls });
            match backend::generate(&after, &p, target, level) {
                Ok(o) => {
                    out.diagnostics.extend(o.diagnostics.iter().cloned());
                    out.output = Some(o);
                }
                Err(e) => {
                    out.diagnostics
                        .extend(e.into_iter().map(Diagnostic::complete));
                    out.diagnostics.sort_by_key(|d| !d.is_error());
                }
            }
            out.ir_before = Some(before);
            out.ir_after = Some(after);
            out.program = Some(p);
        }
        out
    });
    done.unwrap_or_else(|| empty(vec![internal_error()]))
}

/// Código sin optimizar de un programa ya compilado, para medir el ahorro. Parte de su IR: no
/// repite el análisis del fuente.
pub fn baseline(c: &Compilation) -> Option<CompiledOutput> {
    let (p, ir) = (c.program.as_ref()?, c.ir_before.as_ref()?);
    let config = opt::Config {
        level: 0,
        no_calls: c.target.is_soft(),
    };
    on_big_stack(|| {
        let mut m = ir.clone();
        opt::optimize(&mut m, config);
        backend::generate(&m, p, c.target, 0).ok()
    })?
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
    .complete()
}
