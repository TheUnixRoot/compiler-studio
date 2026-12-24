//! Llamadas de cola a la propia función → salto al principio.

use super::flow::RegSet;
use crate::ir::*;

/// ¿Lo que sigue a la llamada solo devuelve su resultado? Sigue copias y saltos hasta el `ret`.
fn returns_result(f: &Func, mut b: BlockId, mut at: usize, dst: Option<Reg>) -> bool {
    let mut same: Vec<Reg> = dst.into_iter().collect();
    for _ in 0..=f.blocks.len() {
        for i in &f.blocks[b].insts[at..] {
            let Inst::Copy { dst, src } = &i.inst else {
                return false;
            };
            same.retain(|r| r != dst);
            if src.reg().is_some_and(|r| same.contains(&r)) {
                same.push(*dst);
            }
        }
        match &f.blocks[b].term {
            Term::Jump(t) => b = *t,
            Term::Ret(None) => return true,
            Term::Ret(Some(Operand::Reg(r))) => return same.contains(r),
            _ => return false,
        }
        at = 0;
    }
    false
}

/// Registros que pueden contener la dirección de una variable de este marco.
fn local_pointers(f: &Func) -> RegSet {
    let mut set = RegSet::default();
    let mut stored = false;
    loop {
        let mut changed = false;
        for i in f.insts() {
            let mut tainted = false;
            match &i.inst {
                Inst::Lea {
                    addr: Addr { base, .. },
                    ..
                } => {
                    tainted = match base {
                        Base::Slot(_) => true,
                        Base::Reg(r) => set.has(*r),
                        _ => false,
                    }
                }
                Inst::Copy { .. } | Inst::Bin { .. } => i.inst.uses(|r| tainted |= set.has(r)),
                Inst::Store {
                    src: Operand::Reg(r),
                    ..
                } if set.has(*r) && !stored => {
                    stored = true;
                    changed = true;
                }
                Inst::Load { .. } => tainted = stored,
                _ => {}
            }
            if let Some(d) = i.inst.def() {
                if tainted && !set.has(d) {
                    set.add(d);
                    changed = true;
                }
            }
        }
        if !changed {
            return set;
        }
    }
}

/// ¿Están en posición de cola todas las llamadas de `f` a sí misma en esa línea? Tras el pase solo
/// quedan las que pasan la dirección de una variable local.
pub fn in_tail_position(f: &Func, id: usize, line: u32) -> bool {
    f.blocks.iter().enumerate().all(|(b, block)| {
        block.insts.iter().enumerate().all(|(i, x)| match &x.inst {
            Inst::Call { dst, f: g, .. } if *g == id && x.line == line => {
                returns_result(f, b, i + 1, *dst)
            }
            _ => true,
        })
    })
}

pub fn tail_calls(f: &mut Func, id: usize) -> u32 {
    let mut sites = Vec::new();
    let local = local_pointers(f);
    for (b, block) in f.blocks.iter().enumerate() {
        for (i, x) in block.insts.iter().enumerate() {
            let Inst::Call {
                dst, f: g, args, ..
            } = &x.inst
            else {
                continue;
            };
            let escapes = args.iter().any(|a| a.reg().is_some_and(|r| local.has(r)));
            if *g == id && !escapes && returns_result(f, b, i + 1, *dst) {
                sites.push((b, i));
                break;
            }
        }
    }
    if sites.is_empty() {
        return 0;
    }
    // La entrada no puede ser destino de un salto: se añade una nueva delante.
    f.blocks.insert(
        0,
        Block {
            insts: Vec::new(),
            term: Term::Jump(0),
            term_line: f.line,
        },
    );
    for b in &mut f.blocks {
        b.term.map_succs(|t| t + 1);
    }
    for (b, i) in &sites {
        let b = b + 1;
        let tail = f.blocks[b].insts.split_off(*i);
        let Some(Instr {
            inst: Inst::Call { args, .. },
            line,
        }) = tail.into_iter().next()
        else {
            continue;
        };
        // Asignación simultánea: primero todos los valores, luego todos los parámetros.
        let temps: Vec<Reg> = args.iter().map(|_| f.new_reg()).collect();
        let params = f.params.clone();
        let insts = &mut f.blocks[b].insts;
        for (t, a) in temps.iter().zip(args) {
            insts.push(Instr {
                inst: Inst::Copy { dst: *t, src: a },
                line,
            });
        }
        for (p, t) in params.iter().zip(&temps) {
            insts.push(Instr {
                inst: Inst::Copy {
                    dst: *p,
                    src: Operand::Reg(*t),
                },
                line,
            });
        }
        f.blocks[b].term = Term::Jump(1);
        f.blocks[b].term_line = line;
    }
    sites.len() as u32
}
