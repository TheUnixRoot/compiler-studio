//! Optimizador de la IR.
//!
//! - `-O0`: nada, salvo lo que el destino exige (los *soft-cores* no tienen pila: TCO e integración).
//! - `-O1`: plegado de constantes, simplificación algebraica, propagación de copias, variables a
//!   registros, subexpresiones comunes, rangos y código muerto.
//! - `-O2`: además, llamadas de cola a bucles, integración de funciones y rotación de bucles.

pub mod flow;
mod inline;
mod passes;
mod tco;

use crate::ir::Module;
use serde::Serialize;

pub use inline::{find_recursion, Recursion};
pub(crate) use tco::in_tail_position;

/// Rondas de limpieza como máximo.
const MAX_ROUNDS: usize = 12;
/// Tamaño a partir del cual no se integran más funciones.
pub const MAX_IR: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// 0, 1 o 2.
    pub level: u8,
    /// El destino no tiene pila ni llamadas.
    pub no_calls: bool,
}

/// Métricas de un pase, sumadas todas sus ejecuciones.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PassStats {
    pub name: &'static str,
    /// Transformaciones aplicadas.
    pub changes: u32,
    /// Instrucciones de IR que ha quitado (negativo si ha añadido).
    pub removed: i64,
    pub runs: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OptStats {
    pub level: u8,
    pub before: usize,
    pub after: usize,
    pub passes: Vec<PassStats>,
}

impl OptStats {
    fn run(&mut self, m: &mut Module, name: &'static str, f: fn(&mut Module) -> u32) -> u32 {
        let before = m.size() as i64;
        let changes = f(m);
        let removed = before - m.size() as i64;
        let i = match self.passes.iter().position(|p| p.name == name) {
            Some(i) => i,
            None => {
                self.passes.push(PassStats {
                    name,
                    changes: 0,
                    removed: 0,
                    runs: 0,
                });
                self.passes.len() - 1
            }
        };
        let p = &mut self.passes[i];
        p.changes += changes;
        p.removed += removed;
        p.runs += 1;
        changes
    }
}

/// Repite los pases de limpieza hasta que ninguno cambie nada.
fn clean(m: &mut Module, s: &mut OptStats) {
    for _ in 0..MAX_ROUNDS {
        let mut n = 0;
        n += s.run(m, "Propagación de copias", |m| each(m, passes::propagate));
        n += s.run(m, "Plegado y álgebra", |m| each(m, passes::fold));
        n += s.run(m, "Lectura de constantes", passes::load_globals);
        n += s.run(m, "Variables a registros", |m| each(m, passes::promote));
        n += s.run(m, "Subexpresiones comunes", |m| each(m, passes::cse));
        n += s.run(m, "Análisis de rangos", |m| each(m, passes::use_ranges));
        n += s.run(m, "Código muerto", |m| {
            each(m, passes::dead_code) + each(m, passes::simplify_cfg)
        });
        if n == 0 {
            break;
        }
    }
}

fn each(m: &mut Module, f: fn(&mut crate::ir::Func) -> u32) -> u32 {
    m.fns.iter_mut().map(f).sum()
}

const TCO: &str = "Llamadas de cola (TCO)";
const INLINE: &str = "Integración (inlining)";

pub fn optimize(m: &mut Module, cfg: Config) -> OptStats {
    let mut s = OptStats {
        level: cfg.level,
        before: m.size(),
        ..Default::default()
    };
    if cfg.level >= 1 {
        clean(m, &mut s);
    }
    if cfg.level >= 2 || cfg.no_calls {
        s.run(m, TCO, |m| each_indexed(m, tco::tail_calls));
        if cfg.no_calls {
            s.run(m, INLINE, inline::inline_all);
        } else {
            s.run(m, INLINE, inline::inline_small);
        }
    }
    if cfg.level >= 1 {
        // Cada integración parte su bloque en varios: unirlos ya abarata los demás pases.
        s.run(m, "Código muerto", |m| {
            inline::prune(m) + each(m, passes::simplify_cfg)
        });
        clean(m, &mut s);
        if cfg.level >= 2 {
            let rotate = if cfg.no_calls {
                |m: &mut Module| each(m, |f| passes::rotate_loops(f, true))
            } else {
                |m: &mut Module| each(m, |f| passes::rotate_loops(f, false))
            };
            s.run(m, "Rotación de bucles", rotate);
            clean(m, &mut s);
        }
    } else if cfg.no_calls {
        inline::prune(m);
    }
    s.after = m.size();
    s
}

/// Limpieza de una función ya legalizada: no introduce operaciones nuevas.
pub(crate) fn tidy(f: &mut crate::ir::Func) {
    for _ in 0..MAX_ROUNDS {
        let n = passes::propagate(f)
            + passes::fold_legal(f)
            + passes::cse(f)
            + passes::dead_code(f)
            + passes::simplify_cfg(f);
        if n == 0 {
            break;
        }
    }
}

/// Quita los bloques vacíos y ordena los demás.
pub(crate) fn reorder(f: &mut crate::ir::Func) {
    passes::simplify_cfg(f);
}

fn each_indexed(m: &mut Module, f: fn(&mut crate::ir::Func, usize) -> u32) -> u32 {
    m.fns.iter_mut().enumerate().map(|(i, x)| f(x, i)).sum()
}
