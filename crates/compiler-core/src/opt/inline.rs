//! Integración de funciones y grafo de llamadas.

use super::MAX_IR;
use crate::ir::*;
use std::collections::BTreeSet;

/// Palabras de pila que puede aportar una función al integrarla en otra recursiva, donde se
/// reservan en cada nivel.
const RECURSIVE_WORDS: u32 = 16;

/// Una función se integra si tiene como mucho este tamaño, o si solo se llama una vez.
const SMALL: usize = 24;
const ONCE: usize = 200;

fn callees(f: &Func) -> impl Iterator<Item = (usize, u32)> + '_ {
    f.insts().filter_map(|i| match &i.inst {
        Inst::Call { f, .. } => Some((*f, i.line)),
        _ => None,
    })
}

/// Llamada que cierra un ciclo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recursion {
    pub caller: usize,
    pub callee: usize,
    pub line: u32,
}

/// Orden con las funciones llamadas delante, y las llamadas que forman ciclos alcanzables.
fn bottom_up(m: &Module) -> (Vec<usize>, Vec<Recursion>) {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Open,
        Done,
    }
    let mut mark = vec![Mark::New; m.fns.len()];
    let (mut order, mut cycles) = (Vec::new(), Vec::new());
    let calls: Vec<BTreeSet<(usize, u32)>> = m.fns.iter().map(|f| callees(f).collect()).collect();
    let mut stack = vec![(m.main, calls[m.main].iter())];
    mark[m.main] = Mark::Open;
    while let Some((f, it)) = stack.last_mut() {
        let f = *f;
        match it.next() {
            Some(&(g, line)) => match mark[g] {
                Mark::New => {
                    mark[g] = Mark::Open;
                    stack.push((g, calls[g].iter()));
                }
                Mark::Open => cycles.push(Recursion {
                    caller: f,
                    callee: g,
                    line,
                }),
                Mark::Done => {}
            },
            None => {
                mark[f] = Mark::Done;
                order.push(f);
                stack.pop();
            }
        }
    }
    (order, cycles)
}

/// Primera llamada recursiva que queda, si hay alguna.
pub fn find_recursion(m: &Module) -> Option<Recursion> {
    bottom_up(m).1.into_iter().next()
}

/// Integra todas las llamadas en `main`. Con recursión o si el código crece demasiado, deja
/// alguna sin integrar.
pub fn inline_all(m: &mut Module) -> u32 {
    if find_recursion(m).is_some() {
        return 0;
    }
    inline(m, |_, _, _| true)
}

pub fn inline_small(m: &mut Module) -> u32 {
    let mut sites = vec![0u32; m.fns.len()];
    for f in &m.fns {
        for (g, _) in callees(f) {
            sites[g] += 1;
        }
    }
    let repeats = in_cycles(m);
    inline(m, move |f, g, callee| {
        let size = callee.size();
        (size <= SMALL || sites[g] == 1 && size <= ONCE)
            && !(repeats[f] && slot_words(callee) > RECURSIVE_WORDS)
    })
}

/// Funciones que pueden volver a llamarse a sí mismas, directamente o a través de otras.
fn in_cycles(m: &Module) -> Vec<bool> {
    let mut callers = vec![Vec::new(); m.fns.len()];
    let mut out = vec![false; m.fns.len()];
    for (f, func) in m.fns.iter().enumerate() {
        for (g, _) in callees(func) {
            callers[g].push(f);
            out[g] |= g == f;
        }
    }
    // Dos funciones se alcanzan mutuamente si, recorriendo las llamadas al revés desde la última en
    // terminar, una lleva a la otra (Kosaraju).
    let order = bottom_up(m).0;
    // Las que no se alcanzan desde `main` no cuentan.
    let mut seen = vec![true; m.fns.len()];
    order.iter().for_each(|f| seen[*f] = false);
    for root in order.into_iter().rev() {
        let mut group = Vec::new();
        let mut work = vec![root];
        while let Some(f) = work.pop() {
            if !std::mem::replace(&mut seen[f], true) {
                group.push(f);
                work.extend(&callers[f]);
            }
        }
        if group.len() > 1 {
            group.iter().for_each(|f| out[*f] = true);
        }
    }
    out
}

/// Palabras de las variables que la función sigue teniendo en memoria.
fn slot_words(f: &Func) -> u32 {
    let used: BTreeSet<SlotId> = f.used_slots().collect();
    used.iter().map(|s| f.slots[*s].words).sum()
}

/// Integra las llamadas de `f` a `g` para las que `wanted(f, g, cuerpo de g)`.
fn inline(m: &mut Module, wanted: impl Fn(usize, usize, &Func) -> bool) -> u32 {
    let (order, cycles) = bottom_up(m);
    // Basta con no integrar las funciones a las que apunta una arista de retroceso.
    let recursive: BTreeSet<usize> = cycles.iter().map(|c| c.callee).collect();
    let mut total = m.size();
    let mut count = 0;
    for f in order {
        let mut at = 0;
        // Los bloques nuevos se añaden al final y también se revisan. En cada uno se empieza por la
        // última llamada: así lo que sigue se mueve una sola vez.
        while at < m.fns[f].blocks.len() {
            let site = m.fns[f].blocks[at].insts.iter().rposition(|i| {
                matches!(&i.inst, Inst::Call { f: g, .. }
                    if *g != f && !recursive.contains(g) && wanted(f, *g, &m.fns[*g]))
            });
            let Some(i) = site else {
                at += 1;
                continue;
            };
            let Inst::Call { f: g, .. } = m.fns[f].blocks[at].insts[i].inst else {
                break;
            };
            let callee = m.fns[g].clone();
            total += callee.size();
            if total > MAX_IR {
                return count;
            }
            splice(&mut m.fns[f], at, i, callee);
            count += 1;
        }
    }
    count
}

/// Sustituye la llamada `block[i]` por el cuerpo de `callee`.
fn splice(f: &mut Func, block: BlockId, i: usize, callee: Func) {
    let reg0 = f.regs.len() as Reg;
    let slot0 = f.slots.len();
    // Continuación y, detrás, los bloques de la función llamada.
    let cont = f.blocks.len();
    let first = cont + 1;
    let mut rest = f.blocks[block].insts.split_off(i);
    let call = rest.remove(0);
    let line = call.line;
    let Inst::Call { dst, args, at, .. } = call.inst else {
        return;
    };
    let old = &mut f.blocks[block];
    let after = Block {
        insts: rest,
        term: std::mem::replace(&mut old.term, Term::Jump(first)),
        term_line: std::mem::replace(&mut old.term_line, line),
    };
    for (p, a) in callee.params.iter().zip(args) {
        old.insts.push(Instr {
            inst: Inst::Copy {
                dst: p + reg0,
                src: a,
            },
            line,
        });
    }
    f.blocks.push(after);
    // También cuentan las llamadas que quedan: si se integran luego, sus variables irán ahí.
    let time = duration(&callee);
    if time > 0 {
        delay(f, at, time);
    }
    f.regs.extend(callee.regs);
    f.slots.extend(callee.slots.into_iter().map(|s| Slot {
        life: (s.life.0 + at, s.life.1 + at),
        ..s
    }));
    let shift = |o: &mut Operand| {
        if let Operand::Reg(r) = o {
            *r += reg0;
        }
    };
    for mut b in callee.blocks {
        for x in &mut b.insts {
            if let Some(d) = x.inst.def_mut() {
                *d += reg0;
            }
            if let Some(a) = x.inst.addr_mut() {
                match &mut a.base {
                    Base::Reg(r) => *r += reg0,
                    Base::Slot(s) => *s += slot0,
                    _ => {}
                }
            }
            if let Inst::Call { at: t, .. } = &mut x.inst {
                *t += at;
            }
            x.inst.operands_mut(shift);
        }
        b.term.operands_mut(shift);
        b.term.map_succs(|t| t + first);
        if let Term::Ret(v) = b.term {
            if let (Some(d), Some(v)) = (dst, v) {
                b.insts.push(Instr {
                    inst: Inst::Copy { dst: d, src: v },
                    line: b.term_line,
                });
            }
            b.term = Term::Jump(cont);
        }
        f.blocks.push(b);
    }
}

/// Duración de una función.
fn duration(f: &Func) -> u64 {
    let calls = f.insts().filter_map(|i| match i.inst {
        Inst::Call { at, .. } => Some(at),
        _ => None,
    });
    calls
        .chain(f.slots.iter().map(|s| s.life.1))
        .max()
        .unwrap_or(0)
}

/// Hace sitio en `f`, detrás del instante `at`, para una llamada que dura `time`.
fn delay(f: &mut Func, at: u64, time: u64) {
    let shift = |t: &mut u64| *t += if *t > at { time } else { 0 };
    for s in &mut f.slots {
        shift(&mut s.life.0);
        shift(&mut s.life.1);
    }
    for i in f.blocks.iter_mut().flat_map(|b| &mut b.insts) {
        if let Inst::Call { at, .. } = &mut i.inst {
            shift(at);
        }
    }
}

/// Quita las funciones a las que ya no se llama.
pub fn prune(m: &mut Module) -> u32 {
    let mut keep = vec![false; m.fns.len()];
    let mut work = vec![m.main];
    while let Some(f) = work.pop() {
        if !std::mem::replace(&mut keep[f], true) {
            work.extend(callees(&m.fns[f]).map(|c| c.0));
        }
    }
    let mut map = Vec::new();
    let mut n = 0;
    for k in &keep {
        map.push(n);
        n += *k as usize;
    }
    let removed = (m.fns.len() - n) as u32;
    let mut it = keep.iter();
    m.fns.retain(|_| *it.next().unwrap_or(&true));
    m.main = map[m.main];
    for f in &mut m.fns {
        for i in f.blocks.iter_mut().flat_map(|b| &mut b.insts) {
            if let Inst::Call { f, .. } = &mut i.inst {
                *f = map[*f];
            }
        }
    }
    removed
}
