//! Análisis de flujo que comparten los pases y el asignador de registros.

use crate::ir::*;
use std::collections::VecDeque;

/// Conjunto de registros: palabras de 64 bits con su posición, por orden y sin las vacías. Con miles
/// de bloques y registros, un mapa de bits completo por bloque ocuparía gigabytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RegSet(Vec<(u32, u64)>);

impl RegSet {
    fn find(&self, r: Reg) -> Result<usize, usize> {
        self.0.binary_search_by_key(&(r / 64), |w| w.0)
    }
    pub fn has(&self, r: Reg) -> bool {
        self.find(r).is_ok_and(|i| self.0[i].1 >> (r % 64) & 1 == 1)
    }
    pub fn add(&mut self, r: Reg) {
        match self.find(r) {
            Ok(i) => self.0[i].1 |= 1 << (r % 64),
            Err(i) => self.0.insert(i, (r / 64, 1 << (r % 64))),
        }
    }
    pub fn remove(&mut self, r: Reg) {
        if let Ok(i) = self.find(r) {
            self.0[i].1 &= !(1 << (r % 64));
            if self.0[i].1 == 0 {
                self.0.remove(i);
            }
        }
    }
    /// Une `other`.
    pub fn union(&mut self, other: &RegSet) {
        if self.0.is_empty() {
            return self.0.clone_from(&other.0);
        }
        let mut new = Vec::new();
        let mut i = 0;
        for &(at, bits) in &other.0 {
            while self.0.get(i).is_some_and(|w| w.0 < at) {
                i += 1;
            }
            match self.0.get_mut(i) {
                Some(w) if w.0 == at => w.1 |= bits,
                _ => new.push((at, bits)),
            }
        }
        if !new.is_empty() {
            self.0.append(&mut new);
            self.0.sort_unstable_by_key(|w| w.0);
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = Reg> + '_ {
        self.0.iter().flat_map(|&(at, mut w)| {
            std::iter::from_fn(move || {
                if w == 0 {
                    return None;
                }
                let bit = w.trailing_zeros();
                w &= w - 1;
                Some(at * 64 + bit)
            })
        })
    }
}

/// Registros vivos a la entrada de cada bloque.
pub struct Liveness {
    pub live_in: Vec<RegSet>,
}

impl Liveness {
    /// Registros vivos a la salida de un bloque que termina en `t`.
    pub fn live_out(&self, t: &Term) -> RegSet {
        let mut out = RegSet::default();
        t.succs().for_each(|s| out.union(&self.live_in[s]));
        out
    }
}

pub fn liveness(f: &Func) -> Liveness {
    let mut l = Liveness {
        live_in: vec![RegSet::default(); f.blocks.len()],
    };
    let preds = f.preds();
    let mut queue: VecDeque<BlockId> = f.rpo().into_iter().rev().collect();
    let mut queued = vec![true; f.blocks.len()];
    while let Some(b) = queue.pop_front() {
        queued[b] = false;
        let block = &f.blocks[b];
        let mut live = l.live_out(&block.term);
        block.term.uses(|r| live.add(r));
        for i in block.insts.iter().rev() {
            if let Some(d) = i.inst.def() {
                live.remove(d);
            }
            i.inst.uses(|r| live.add(r));
        }
        if l.live_in[b] != live {
            l.live_in[b] = live;
            for &p in &preds[b] {
                if !std::mem::replace(&mut queued[p], true) {
                    queue.push_back(p);
                }
            }
        }
    }
    l
}

/// Veces que se asigna cada registro; los parámetros cuentan una.
pub fn def_counts(f: &Func) -> Vec<u32> {
    let mut n = vec![0; f.regs.len()];
    for p in &f.params {
        n[*p as usize] += 1;
    }
    for i in f.insts() {
        if let Some(d) = i.inst.def() {
            n[d as usize] += 1;
        }
    }
    n
}

/// Variables cuya dirección se guarda en un registro.
pub fn escaped_slots(f: &Func) -> Vec<bool> {
    let mut out = vec![false; f.slots.len()];
    for i in f.insts() {
        if let Inst::Lea {
            addr: Addr {
                base: Base::Slot(s),
                ..
            },
            ..
        } = i.inst
        {
            out[s] = true;
        }
    }
    out
}

// --- Rangos ------------------------------------------------------------------

/// Intervalo de valores posibles, interpretados como `i32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub lo: i64,
    pub hi: i64,
}

const MIN: i64 = i32::MIN as i64;
const MAX: i64 = i32::MAX as i64;

impl Range {
    pub const FULL: Range = Range { lo: MIN, hi: MAX };
    /// El intervalo exacto, o todo si se sale de `i32`.
    fn of(lo: i64, hi: i64) -> Range {
        if lo < MIN || hi > MAX {
            Range::FULL
        } else {
            Range { lo, hi }
        }
    }
    fn just(v: u32) -> Range {
        Range::of(v as i32 as i64, v as i32 as i64)
    }
    pub fn non_negative(self) -> bool {
        self.lo >= 0
    }
    pub fn value(self) -> Option<u32> {
        (self.lo == self.hi).then_some(self.lo as i32 as u32)
    }
    pub fn contains(self, v: i64) -> bool {
        (self.lo..=self.hi).contains(&v)
    }
}

/// Rangos conocidos, por orden de registro; los que faltan son `Range::FULL`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ranges(Vec<(Reg, Range)>);

impl Ranges {
    pub fn get(&self, o: Operand) -> Range {
        match o {
            Operand::Imm(v) => Range::just(v),
            Operand::Reg(r) => self.find(r).map_or(Range::FULL, |i| self.0[i].1),
        }
    }
    fn find(&self, r: Reg) -> Result<usize, usize> {
        self.0.binary_search_by_key(&r, |x| x.0)
    }
    fn set(&mut self, r: Reg, v: Range) {
        match self.find(r) {
            Ok(i) if v == Range::FULL => {
                self.0.remove(i);
            }
            Ok(i) => self.0[i].1 = v,
            Err(_) if v == Range::FULL => {}
            Err(i) => self.0.insert(i, (r, v)),
        }
    }
    /// ¿`a - b` cabe siempre en `i32`?
    pub fn sub_fits(&self, a: Operand, b: Operand) -> bool {
        let (a, b) = (self.get(a), self.get(b));
        a.lo - b.hi >= MIN && a.hi - b.lo <= MAX
    }

    /// Resultado de una comparación, si está decidido.
    pub fn decide(&self, c: Cond, a: Operand, b: Operand) -> Option<bool> {
        if a == b {
            return Some(c.eval(0, 0));
        }
        let (x, y) = (self.get(a), self.get(b));
        let same_sign = x.non_negative() && y.non_negative() || x.hi < 0 && y.hi < 0;
        let less = if x.hi < y.lo {
            Some(true)
        } else if x.lo >= y.hi {
            Some(false)
        } else {
            None
        };
        // Sin signo, los negativos son los mayores.
        let less_u = if same_sign {
            less
        } else if x.non_negative() && y.hi < 0 {
            Some(true)
        } else if x.hi < 0 && y.non_negative() {
            Some(false)
        } else {
            None
        };
        match c {
            Cond::Lt => less,
            Cond::Ge => less.map(|v| !v),
            Cond::LtU => less_u,
            Cond::GeU => less_u.map(|v| !v),
            Cond::Eq | Cond::Ne => {
                let equal = if x.hi < y.lo || y.hi < x.lo {
                    Some(false)
                } else if x.value().is_some() && x == y {
                    Some(true)
                } else {
                    None
                };
                equal.map(|v| v == (c == Cond::Eq))
            }
        }
    }

    fn limit(&mut self, o: Operand, lo: i64, hi: i64) {
        if let Operand::Reg(r) = o {
            let old = self.get(o);
            let new = Range {
                lo: old.lo.max(lo),
                hi: old.hi.min(hi),
            };
            if new.lo <= new.hi {
                self.set(r, new);
            }
        }
    }

    /// Lo que se sabe cuando `a c b` es cierto.
    fn assume(&mut self, c: Cond, a: Operand, b: Operand) {
        let (x, y) = (self.get(a), self.get(b));
        match c {
            Cond::Lt => {
                self.limit(a, MIN, y.hi - 1);
                self.limit(b, x.lo + 1, MAX);
            }
            Cond::Ge => {
                self.limit(a, y.lo, MAX);
                self.limit(b, MIN, x.hi);
            }
            Cond::Eq => {
                self.limit(a, y.lo, y.hi);
                self.limit(b, x.lo, x.hi);
            }
            Cond::Ne => {
                for (r, own, other) in [(a, x, y), (b, y, x)] {
                    if let Some(v) = other.value() {
                        let v = v as i32 as i64;
                        let lo = if own.lo == v { v + 1 } else { MIN };
                        let hi = if own.hi == v { v - 1 } else { MAX };
                        self.limit(r, lo, hi);
                    }
                }
            }
            Cond::LtU if y.non_negative() => {
                self.limit(a, 0, y.hi - 1);
                if x.non_negative() {
                    self.limit(b, x.lo + 1, MAX);
                }
            }
            Cond::GeU if x.non_negative() => {
                self.limit(b, 0, x.hi);
                if y.non_negative() {
                    self.limit(a, y.lo, MAX);
                }
            }
            Cond::LtU | Cond::GeU => {}
        }
    }

    fn bin(&self, op: Op, a: Operand, b: Operand) -> Range {
        let (x, y) = (self.get(a), self.get(b));
        let both = x.non_negative() && y.non_negative();
        let k = y.value();
        let corners = |f: &dyn Fn(i64, i64) -> i64| {
            let v = [f(x.lo, y.lo), f(x.lo, y.hi), f(x.hi, y.lo), f(x.hi, y.hi)];
            let (mut lo, mut hi) = (v[0], v[0]);
            for v in v {
                lo = lo.min(v);
                hi = hi.max(v);
            }
            Range::of(lo, hi)
        };
        match op {
            Op::Add => Range::of(x.lo + y.lo, x.hi + y.hi),
            Op::Sub => Range::of(x.lo - y.hi, x.hi - y.lo),
            Op::Mul => corners(&|a, b| a * b),
            Op::And if x.non_negative() || y.non_negative() => {
                let hi = match (x.non_negative(), y.non_negative()) {
                    (true, true) => x.hi.min(y.hi),
                    (true, false) => x.hi,
                    _ => y.hi,
                };
                Range::of(0, hi)
            }
            Op::Or | Op::Xor if both => {
                let top = (x.hi.max(y.hi) as u64 + 1).next_power_of_two() as i64 - 1;
                Range::of(0, top)
            }
            Op::Shl => match k {
                Some(k) if k < 31 => corners(&|a, _| a << k),
                _ => Range::FULL,
            },
            Op::Shr => match k {
                Some(k) if k & 31 != 0 && !x.non_negative() => {
                    Range::of(0, (u32::MAX >> (k & 31)) as i64)
                }
                Some(k) if x.non_negative() => corners(&|a, _| a >> (k & 31)),
                _ if x.non_negative() => Range::of(0, x.hi),
                _ => Range::FULL,
            },
            Op::Sar => match k {
                Some(k) => corners(&|a, _| a >> (k & 31)),
                None => Range::of(x.lo.min(0), x.hi.max(0)),
            },
            Op::Div if y.lo > 0 => corners(&|a, b| a / b),
            Op::DivU if both && y.lo > 0 => corners(&|a, b| a / b),
            Op::Rem if y.lo > 0 => Range::of(
                if x.non_negative() { 0 } else { 1 - y.hi },
                if x.hi <= 0 { 0 } else { x.hi.min(y.hi - 1) },
            ),
            Op::RemU if y.lo > 0 => {
                let hi = if x.non_negative() {
                    x.hi.min(y.hi - 1)
                } else {
                    y.hi - 1
                };
                Range::of(0, hi)
            }
            Op::Set(c) => match self.decide(c, a, b) {
                Some(v) => Range::just(v as u32),
                None => Range::of(0, 1),
            },
            _ => Range::FULL,
        }
    }

    /// Efecto de una instrucción.
    pub fn step(&mut self, i: &Inst) {
        match i {
            Inst::Copy { dst, src } => {
                let v = self.get(*src);
                self.set(*dst, v);
            }
            Inst::Bin { op, dst, a, b } => {
                let v = self.bin(*op, *a, *b);
                self.set(*dst, v);
            }
            Inst::Bounds { idx, len } => self.limit(*idx, 0, *len as i64 - 1),
            _ => {
                if let Some(d) = i.def() {
                    self.set(d, Range::FULL);
                }
            }
        }
    }

    /// Une `other`; `widen` elige hasta dónde ensanchar los extremos que crecen.
    fn join(&mut self, other: &Ranges, widen: &dyn Fn(Range, Range) -> Range) -> bool {
        let mut changed = false;
        let mut rest = other.0.iter().peekable();
        self.0.retain_mut(|(r, v)| {
            while rest.next_if(|o| o.0 < *r).is_some() {}
            let new = match rest.next_if(|o| o.0 == *r).map(|o| o.1) {
                Some(o) if o.lo >= v.lo && o.hi <= v.hi => return true,
                Some(o) => widen(
                    *v,
                    Range {
                        lo: v.lo.min(o.lo),
                        hi: v.hi.max(o.hi),
                    },
                ),
                None => Range::FULL,
            };
            changed = true;
            *v = new;
            new != Range::FULL
        });
        changed
    }
}

/// Rangos que se propagan como mucho en un análisis.
const MAX_RANGES: usize = 4_000_000;

/// Estado a la entrada de cada bloque; `None` si no se llega nunca. Si la función tiene demasiadas
/// variables y bloques, no se sabe nada de ninguno.
pub fn ranges(f: &Func) -> Vec<Option<Ranges>> {
    let live = liveness(f);
    // Los extremos crecen hasta la siguiente constante del programa y, si insisten, sin límite.
    let mut steps: Vec<i64> = vec![MIN, -1, 0, 1, MAX];
    let mut note = |o: &Operand| {
        if let Operand::Imm(v) = o {
            let v = *v as i32 as i64;
            steps.extend([v - 1, v, v + 1]);
        }
    };
    for b in &f.blocks {
        for i in &b.insts {
            if let Inst::Bin { a, b, .. } = &i.inst {
                note(a);
                note(b);
            }
        }
        if let Term::Br { a, b, .. } = &b.term {
            note(a);
            note(b);
        }
    }
    steps.sort_unstable();
    steps.dedup();
    let mut entry: Vec<Option<Ranges>> = vec![None; f.blocks.len()];
    entry[0] = Some(Ranges::default());
    let mut visits = vec![0u32; f.blocks.len()];
    let order = f.rpo();
    let mut rank = vec![0; f.blocks.len()];
    for (i, b) in order.iter().enumerate() {
        rank[*b] = i;
    }
    let mut work: std::collections::BTreeSet<usize> = [0].into();
    let mut spent = 0;
    while let Some(i) = work.pop_first() {
        let b = order[i];
        visits[b] += 1;
        let Some(mut s) = entry[b].clone() else {
            continue;
        };
        for i in &f.blocks[b].insts {
            s.step(&i.inst);
        }
        for (t, mut out) in edges(&f.blocks[b].term, s) {
            spent += out.0.len();
            if spent > MAX_RANGES {
                return vec![Some(Ranges::default()); f.blocks.len()];
            }
            out.0.retain(|(r, _)| live.live_in[t].has(*r));
            let n = visits[t];
            let widen = |old: Range, new: Range| {
                if n < 3 {
                    return new;
                }
                let up = |v: i64| steps[steps.partition_point(|s| *s < v).min(steps.len() - 1)];
                let down = |v: i64| steps[steps.partition_point(|s| *s <= v).saturating_sub(1)];
                Range {
                    lo: match new.lo == old.lo {
                        true => old.lo,
                        false if n > 12 => MIN,
                        false => down(new.lo).max(MIN),
                    },
                    hi: match new.hi == old.hi {
                        true => old.hi,
                        false if n > 12 => MAX,
                        false => up(new.hi).min(MAX),
                    },
                }
            };
            let changed = match &mut entry[t] {
                None => {
                    entry[t] = Some(out);
                    true
                }
                Some(old) => old.join(&out, &widen),
            };
            if changed {
                work.insert(rank[t]);
            }
        }
    }
    entry
}

/// Estado que llega a cada sucesor. Los caminos imposibles no aparecen.
fn edges(term: &Term, s: Ranges) -> Vec<(BlockId, Ranges)> {
    match *term {
        Term::Jump(t) => vec![(t, s)],
        Term::Br {
            cond,
            a,
            b,
            then,
            els,
        } => {
            let known = s.decide(cond, a, b);
            let mut out = Vec::new();
            for (t, c, taken) in [(then, cond, true), (els, cond.negate(), false)] {
                if known.is_none_or(|k| k == taken) {
                    let mut s = s.clone();
                    s.assume(c, a, b);
                    out.push((t, s));
                }
            }
            out
        }
        _ => Vec::new(),
    }
}
