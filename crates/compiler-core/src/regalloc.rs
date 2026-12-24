//! Asignación de registros por barrido lineal, común a los tres destinos.

use crate::ir::*;
use crate::opt::flow::liveness;
use std::collections::HashMap;

/// Dónde vive un registro virtual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    /// No se usa.
    None,
    Phys(u8),
    /// Hueco de derrame, en palabras.
    Spill(u32),
}

pub struct Request<'a> {
    pub f: &'a Func,
    /// Registros disponibles, por orden de preferencia.
    pub pool: &'a [u8],
    /// Registros que destruye una instrucción, como máscara.
    pub clobbers: &'a dyn Fn(&Inst) -> u64,
    /// Preferencias: el registro virtual va o viene de ese registro físico.
    pub hints: &'a [(Reg, u8)],
}

pub struct Allocation {
    pub loc: Vec<Loc>,
    /// Palabras de derrame.
    pub spills: u32,
    /// Máscara de registros físicos usados.
    pub used: u64,
}

#[derive(Clone, Copy)]
struct Interval {
    reg: Reg,
    start: u32,
    end: u32,
    weight: f32,
}

/// Bucles que contienen a cada bloque, contando los saltos hacia atrás de la disposición actual.
pub fn loop_depth(f: &Func) -> Vec<u32> {
    let mut depth = vec![0; f.blocks.len()];
    let mut from: Vec<Option<usize>> = vec![None; f.blocks.len()];
    for (i, b) in f.blocks.iter().enumerate() {
        for s in b.term.succs().filter(|s| *s <= i) {
            from[s] = from[s].max(Some(i));
        }
    }
    for (head, last) in from.iter().enumerate() {
        if let Some(last) = last {
            depth[head..=*last].iter_mut().for_each(|d| *d += 1);
        }
    }
    depth
}

pub fn allocate(rq: &Request) -> Allocation {
    let f = rq.f;
    let n = f.regs.len();
    let live = liveness(f);
    let depth = loop_depth(f);
    let mut span: Vec<Option<(u32, u32)>> = vec![None; n];
    let mut weight = vec![0f32; n];
    let mut clobbers: HashMap<u64, Vec<u32>> = HashMap::new();
    // Cada instrucción lee en `2i` y escribe en `2i + 1`.
    let mut pos = 1u32;
    let mut touch = |r: Reg, p: u32| {
        let s = span[r as usize].get_or_insert((p, p));
        s.0 = s.0.min(p);
        s.1 = s.1.max(p);
    };
    for p in &f.params {
        touch(*p, 0);
    }
    let mut friends: Vec<Vec<Reg>> = vec![Vec::new(); n];
    for (b, block) in f.blocks.iter().enumerate() {
        let w = 10f32.powi(depth[b].min(6) as i32);
        live.live_in[b].iter().for_each(|r| touch(r, 2 * pos - 1));
        for i in &block.insts {
            i.inst.uses(|r| {
                touch(r, 2 * pos);
                weight[r as usize] += w;
            });
            let mask = (rq.clobbers)(&i.inst);
            if mask != 0 {
                clobbers.entry(mask).or_default().push(2 * pos);
            }
            if let Some(d) = i.inst.def() {
                touch(d, 2 * pos + 1);
                weight[d as usize] += w;
            }
            if let Inst::Copy {
                dst,
                src: Operand::Reg(s),
            } = i.inst
            {
                friends[dst as usize].push(s);
                friends[s as usize].push(dst);
            }
            pos += 1;
        }
        block.term.uses(|r| {
            touch(r, 2 * pos);
            weight[r as usize] += w;
        });
        pos += 1;
        live.live_out(&block.term)
            .iter()
            .for_each(|r| touch(r, 2 * pos - 1));
    }
    let mut fixed: Vec<Vec<u8>> = vec![Vec::new(); n];
    for (r, p) in rq.hints {
        fixed[*r as usize].push(*p);
    }
    let mut todo: Vec<Interval> = span
        .iter()
        .enumerate()
        .filter_map(|(r, s)| {
            let (start, end) = (*s)?;
            Some(Interval {
                reg: r as Reg,
                start,
                end,
                weight: weight[r] / (end - start + 2) as f32,
            })
        })
        .collect();
    todo.sort_by_key(|i| (i.start, i.reg));

    // Registros destruidos mientras el intervalo sigue vivo.
    let forbidden = |i: &Interval| {
        clobbers.iter().fold(0, |m, (mask, at)| {
            let k = at.partition_point(|p| *p < i.start);
            let crosses = at.get(k).is_some_and(|p| *p < i.end);
            m | if crosses { *mask } else { 0 }
        })
    };
    let mut loc = vec![Loc::None; n];
    let mut active: Vec<(Interval, u8)> = Vec::new();
    let mut spilled: Vec<Interval> = Vec::new();
    let mut used = 0u64;
    for i in todo {
        active.retain(|(a, _)| a.end >= i.start);
        let busy = active.iter().fold(0u64, |m, (_, p)| m | 1 << p);
        let banned = forbidden(&i);
        let free = |p: u8| (busy | banned) >> p & 1 == 0;
        let wish = fixed[i.reg as usize].iter().copied();
        let near = friends[i.reg as usize].iter();
        let near = near.filter_map(|r| match loc[*r as usize] {
            Loc::Phys(p) => Some(p),
            _ => None,
        });
        // También el destino de sus copias futuras: `x = t` con `x` ya fijado a un registro.
        let later = friends[i.reg as usize]
            .iter()
            .flat_map(|r| fixed[*r as usize].iter().copied());
        let choice = wish
            .chain(near)
            .chain(later)
            .filter(|p| rq.pool.contains(p))
            .chain(rq.pool.iter().copied())
            .find(|p| free(*p));
        let choice = choice.or_else(|| {
            // Se derrama el intervalo menos usado de los que ocupan un registro útil.
            let (k, _) = active
                .iter()
                .enumerate()
                .filter(|(_, (_, p))| banned >> p & 1 == 0)
                .min_by(|(_, a), (_, b)| a.0.weight.total_cmp(&b.0.weight))?;
            if active[k].0.weight >= i.weight {
                return None;
            }
            let (victim, p) = active.swap_remove(k);
            spilled.push(victim);
            Some(p)
        });
        match choice {
            Some(p) => {
                loc[i.reg as usize] = Loc::Phys(p);
                used |= 1 << p;
                active.push((i, p));
            }
            None => spilled.push(i),
        }
    }
    // Los derrames que no coinciden en el tiempo comparten hueco.
    spilled.sort_by_key(|i| i.start);
    let mut ends: Vec<u32> = Vec::new();
    for i in spilled {
        let k = match ends.iter().position(|e| *e < i.start) {
            Some(k) => k,
            None => {
                ends.push(0);
                ends.len() - 1
            }
        };
        ends[k] = i.end;
        loc[i.reg as usize] = Loc::Spill(k as u32);
    }
    Allocation {
        loc,
        spills: ends.len() as u32,
        used,
    }
}

/// Ordena copias simultáneas para que ninguna pise un origen pendiente. Devuelve la secuencia;
/// los ciclos se rompen pasando por `scratch`.
pub fn parallel_moves<T: Copy + PartialEq>(moves: &[(T, T)], scratch: T) -> Vec<(T, T)> {
    let mut left: Vec<(T, T)> = moves.iter().copied().filter(|(d, s)| d != s).collect();
    let mut out = Vec::new();
    while !left.is_empty() {
        let ready = left
            .iter()
            .position(|(d, _)| !left.iter().any(|(_, s)| s == d));
        match ready {
            Some(k) => out.push(left.swap_remove(k)),
            None => {
                let (_, s) = left[0];
                out.push((scratch, s));
                for m in &mut left {
                    if m.1 == s {
                        m.1 = scratch;
                    }
                }
            }
        }
    }
    out
}
