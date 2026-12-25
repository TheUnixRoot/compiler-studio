//! Pases locales a una función. Cada uno devuelve cuántas transformaciones ha hecho.

use super::flow::*;
use crate::devices::TrapKind;
use crate::ir::*;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

// --- Propagación de copias y direcciones -------------------------------------

/// Copias disponibles: `r` vale lo mismo que el operando.
type Copies = BTreeMap<Reg, Operand>;

fn kill(c: &mut Copies, d: Reg) {
    c.remove(&d);
    c.retain(|_, v| *v != Operand::Reg(d));
}

fn copies_step(c: &mut Copies, i: &Inst) {
    if let Some(d) = i.def() {
        kill(c, d);
        if let Inst::Copy { src, .. } = i {
            if *src != Operand::Reg(d) {
                c.insert(d, *src);
            }
        }
    }
}

/// Copias que se propagan como mucho en un análisis.
const MAX_COPIES: usize = 1_000_000;

/// Copias que se cumplen a la entrada de cada bloque, llegue por donde llegue. Si la función tiene
/// demasiadas variables y bloques, no se da ninguna por cierta.
fn available_copies(f: &Func) -> Vec<Copies> {
    let live = liveness(f);
    let mut at: Vec<Option<Copies>> = vec![None; f.blocks.len()];
    at[0] = Some(Copies::new());
    let mut queue: VecDeque<BlockId> = f.rpo().into();
    let mut queued = vec![true; f.blocks.len()];
    let mut spent = 0;
    while let Some(b) = queue.pop_front() {
        queued[b] = false;
        let Some(mut c) = at[b].clone() else { continue };
        spent += c.len();
        if spent > MAX_COPIES {
            return vec![Copies::new(); f.blocks.len()];
        }
        for i in &f.blocks[b].insts {
            copies_step(&mut c, &i.inst);
        }
        for s in f.blocks[b].term.succs() {
            let alive = |r: &Reg, v: &Operand| {
                live.live_in[s].has(*r) && v.reg().is_none_or(|v| live.live_in[s].has(v))
            };
            let changed = match &mut at[s] {
                None => {
                    let new = c.iter().filter(|(r, v)| alive(r, v));
                    at[s] = Some(new.map(|(r, v)| (*r, *v)).collect());
                    true
                }
                Some(old) => {
                    let n = old.len();
                    old.retain(|r, v| c.get(r) == Some(v));
                    n != old.len()
                }
            };
            if changed && !std::mem::replace(&mut queued[s], true) {
                queue.push_back(s);
            }
        }
    }
    at.into_iter().map(Option::unwrap_or_default).collect()
}

/// Lo que se sabe de un registro de asignación única.
#[derive(Clone, Copy)]
enum Known {
    Same(Operand),
    /// Dirección de una variable o constante.
    Address(Addr),
    /// Otro registro de asignación única más una constante.
    Plus(Reg, u32),
}

pub fn propagate(f: &mut Func) -> u32 {
    let mut n = 0;
    let defs = def_counts(f);
    let single = |r: Reg| defs[r as usize] == 1;
    let mut known: HashMap<Reg, Known> = HashMap::new();
    for i in f.insts() {
        let k = match &i.inst {
            Inst::Copy { dst, src } if single(*dst) && src.reg().is_none_or(single) => {
                (*dst, Known::Same(*src))
            }
            Inst::Lea { dst, addr } if single(*dst) => match addr.base {
                Base::Reg(r) if !single(r) => continue,
                Base::Reg(r) => (*dst, Known::Plus(r, addr.off)),
                _ => (*dst, Known::Address(*addr)),
            },
            Inst::Bin {
                op: Op::Add,
                dst,
                a: Operand::Reg(r),
                b: Operand::Imm(v),
            } if single(*dst) && single(*r) => (*dst, Known::Plus(*r, *v)),
            _ => continue,
        };
        known.insert(k.0, k.1);
    }
    let resolve = |mut o: Operand| {
        // Las cadenas son acíclicas: cada asignación domina a la siguiente.
        for _ in 0..64 {
            match o {
                Operand::Reg(r) => match known.get(&r) {
                    Some(Known::Same(s)) => o = *s,
                    _ => break,
                },
                Operand::Imm(_) => break,
            }
        }
        o
    };
    let at = available_copies(f);
    for (b, mut copies) in f.blocks.iter_mut().zip(at) {
        let value = |copies: &Copies, o: &mut Operand, n: &mut u32| {
            let mut new = resolve(*o);
            if let Operand::Reg(r) = new {
                if let Some(v) = copies.get(&r) {
                    new = resolve(*v);
                }
            }
            if new != *o {
                *o = new;
                *n += 1;
            }
        };
        for x in &mut b.insts {
            x.inst.operands_mut(|o| value(&copies, o, &mut n));
            if let Some(a) = x.inst.addr_mut() {
                for _ in 0..64 {
                    let Base::Reg(r) = a.base else { break };
                    let mut o = Operand::Reg(r);
                    value(&copies, &mut o, &mut n);
                    let new = match o {
                        Operand::Imm(v) => Addr::new(Base::Abs, v).plus(a.off),
                        Operand::Reg(r) => match known.get(&r) {
                            Some(Known::Address(k)) => k.plus(a.off),
                            Some(Known::Plus(s, v)) => Addr::new(Base::Reg(*s), *v).plus(a.off),
                            _ => Addr::new(Base::Reg(r), a.off),
                        },
                    };
                    if new == *a {
                        break;
                    }
                    n += 1;
                    *a = new;
                }
            }
            // Suma de una dirección o de otra suma y una constante.
            if let Inst::Bin {
                op: Op::Add,
                dst,
                a: Operand::Reg(r),
                b: Operand::Imm(v),
            } = x.inst
            {
                let new = match known.get(&r) {
                    Some(Known::Address(k)) => Inst::Lea {
                        dst,
                        addr: k.plus(v),
                    },
                    Some(Known::Plus(s, w)) if *s != dst => Inst::Bin {
                        op: Op::Add,
                        dst,
                        a: Operand::Reg(*s),
                        b: Operand::Imm(v.wrapping_add(*w)),
                    },
                    _ => {
                        copies_step(&mut copies, &x.inst);
                        continue;
                    }
                };
                n += 1;
                x.inst = new;
            }
            // `p + 0` es una copia; una dirección absoluta, una constante.
            if let Inst::Lea { dst, addr } = x.inst {
                let src = match addr.base {
                    Base::Reg(r) if addr.off == 0 => Some(Operand::Reg(r)),
                    Base::Abs => Some(Operand::Imm(addr.off)),
                    _ => None,
                };
                if let Some(src) = src {
                    n += 1;
                    x.inst = Inst::Copy { dst, src };
                }
            }
            copies_step(&mut copies, &x.inst);
        }
        b.term.operands_mut(|o| value(&copies, o, &mut n));
    }
    n + coalesce(f)
}

/// `t = a + b; …; x = t` → `x = a + b`, si `t` no se usa en ningún otro sitio.
fn coalesce(f: &mut Func) -> u32 {
    let defs = def_counts(f);
    let mut uses = vec![0u32; f.regs.len()];
    for b in &f.blocks {
        b.insts
            .iter()
            .for_each(|i| i.inst.uses(|r| uses[r as usize] += 1));
        b.term.uses(|r| uses[r as usize] += 1);
    }
    let mut n = 0;
    for b in &mut f.blocks {
        for j in 0..b.insts.len() {
            let Inst::Copy {
                dst: x,
                src: Operand::Reg(t),
            } = b.insts[j].inst
            else {
                continue;
            };
            if x == t || defs[t as usize] != 1 || uses[t as usize] != 1 {
                continue;
            }
            let mut found = None;
            for i in (0..j).rev() {
                let inst = &b.insts[i].inst;
                if inst.def() == Some(t) {
                    found = Some(i);
                    break;
                }
                let mut touched = inst.def() == Some(x);
                inst.uses(|r| touched |= r == x);
                if touched {
                    break;
                }
            }
            if let Some(i) = found {
                if let Some(d) = b.insts[i].inst.def_mut() {
                    *d = x;
                }
                // Queda `x = x`, que se borra a continuación.
                b.insts[j].inst = Inst::Copy {
                    dst: x,
                    src: Operand::Reg(x),
                };
                n += 1;
            }
        }
        b.insts
            .retain(|i| !matches!(i.inst, Inst::Copy { dst, src } if src == Operand::Reg(dst)));
    }
    n
}

// --- Plegado de constantes y álgebra -----------------------------------------

type Simplify = fn(Op, Operand, Operand) -> Option<Simpler>;

/// Nueva forma de una operación.
enum Simpler {
    Value(Operand),
    Op(Op, Operand, Operand),
}

fn simplify(op: Op, a: Operand, b: Operand) -> Option<Simpler> {
    use Operand::{Imm, Reg};
    use Simpler::Value;
    let zero = Value(Imm(0));
    if let (Imm(x), Imm(y)) = (a, b) {
        return op.eval(x, y).map(|v| Value(Imm(v)));
    }
    if let (Imm(_), Reg(_)) = (a, b) {
        if op.commutes() {
            return Some(Simpler::Op(op, b, a));
        }
        return match (op, a) {
            (Op::Shl | Op::Shr | Op::Sar | Op::Div | Op::DivU | Op::Rem | Op::RemU, Imm(0)) => {
                Some(zero)
            }
            (Op::Set(Cond::GeU), Imm(0)) => Some(Simpler::Op(Op::Set(Cond::Eq), b, a)),
            (Op::Set(Cond::LtU), Imm(0)) => Some(Simpler::Op(Op::Set(Cond::Ne), b, a)),
            _ => None,
        };
    }
    if a == b {
        return match op {
            Op::Sub | Op::Xor => Some(zero),
            Op::And | Op::Or => Some(Value(a)),
            Op::Set(c) => Some(Value(Imm(c.eval(0, 0) as u32))),
            _ => None,
        };
    }
    let Imm(v) = b else { return None };
    let log = v.is_power_of_two().then(|| Imm(v.trailing_zeros()));
    Some(match (op, v) {
        (Op::Add | Op::Sub | Op::Or | Op::Xor | Op::Shl | Op::Shr | Op::Sar, 0) => Value(a),
        (Op::Set(Cond::GeU), 0) => Value(Imm(1)),
        (Op::Set(Cond::LtU), 0) | (Op::Mul | Op::And, 0) => zero,
        (Op::Set(Cond::LtU), 1) => Simpler::Op(Op::Set(Cond::Eq), a, Imm(0)),
        (Op::Set(Cond::GeU), 1) => Simpler::Op(Op::Set(Cond::Ne), a, Imm(0)),
        (Op::Mul | Op::Div | Op::DivU, 1) | (Op::And, u32::MAX) => Value(a),
        (Op::Rem | Op::RemU, 1) | (Op::Rem, u32::MAX) => zero,
        (Op::Or, u32::MAX) => Value(b),
        (Op::Mul | Op::Div, u32::MAX) => Simpler::Op(Op::Sub, Imm(0), a),
        (Op::Sub, v) => Simpler::Op(Op::Add, a, Imm(v.wrapping_neg())),
        (Op::Shl | Op::Shr | Op::Sar, v) if v > 31 => Simpler::Op(op, a, Imm(v & 31)),
        (Op::Mul, _) => Simpler::Op(Op::Shl, a, log?),
        (Op::DivU, _) => Simpler::Op(Op::Shr, a, log?),
        (Op::RemU, _) => {
            log?;
            Simpler::Op(Op::And, a, Imm(v - 1))
        }
        _ => return None,
    })
}

/// Comparación que calcula `r`, si sigue siendo válida en `block[at]`.
fn comparison(
    b: &Block,
    at: usize,
    r: Reg,
    defs: &[u32],
    global: &HashMap<Reg, (Cond, Operand, Operand)>,
) -> Option<(Cond, Operand, Operand)> {
    let single = |o: Operand| o.reg().is_none_or(|r| defs[r as usize] == 1);
    for i in (0..at).rev() {
        let inst = &b.insts[i].inst;
        if inst.def() != Some(r) {
            continue;
        }
        let Inst::Bin {
            op: Op::Set(c),
            a,
            b: y,
            ..
        } = *inst
        else {
            return None;
        };
        // Sus operandos no pueden haber cambiado desde entonces.
        let changed = |o: Operand| {
            o.reg()
                .is_some_and(|r| b.insts[i..at].iter().any(|x| x.inst.def() == Some(r)))
        };
        return (!changed(a) && !changed(y)).then_some((c, a, y));
    }
    if defs[r as usize] != 1 {
        return None;
    }
    let (c, a, y) = *global.get(&r)?;
    (single(a) && single(y)).then_some((c, a, y))
}

pub fn fold(f: &mut Func) -> u32 {
    fold_with(f, simplify)
}

/// Igual que `fold`, pero solo con operaciones de los soft-cores.
pub fn fold_legal(f: &mut Func) -> u32 {
    fold_with(f, |op, a, b| match simplify(op, a, b) {
        Some(Simpler::Op(Op::Add | Op::Sub | Op::And | Op::Or | Op::Set(Cond::Lt), ..))
        | Some(Simpler::Value(_)) => simplify(op, a, b),
        _ => None,
    })
}

fn fold_with(f: &mut Func, simplify: Simplify) -> u32 {
    let mut n = 0;
    let defs = def_counts(f);
    let mut sets = HashMap::new();
    for i in f.insts() {
        if let Inst::Bin {
            op: Op::Set(c),
            dst,
            a,
            b,
        } = i.inst
        {
            sets.insert(dst, (c, a, b));
        }
    }
    for b in &mut f.blocks {
        for i in 0..b.insts.len() {
            // Varias simplificaciones pueden encadenarse.
            for _ in 0..4 {
                let Inst::Bin { op, dst, a, b: y } = b.insts[i].inst else {
                    break;
                };
                let mut new = simplify(op, a, y);
                if new.is_none() {
                    // `(a < b) == 0`, `(a < b) ^ 1`, `(a < b) != 0`.
                    let invert = match (op, y) {
                        (Op::Set(Cond::Eq), Operand::Imm(0)) | (Op::Xor, Operand::Imm(1)) => true,
                        (Op::Set(Cond::Ne), Operand::Imm(0)) => false,
                        _ => break,
                    };
                    let Some(r) = a.reg() else { break };
                    let Some((c, x, y)) = comparison(b, i, r, &defs, &sets) else {
                        break;
                    };
                    let c = if invert { c.negate() } else { c };
                    new = Some(Simpler::Op(Op::Set(c), x, y));
                }
                b.insts[i].inst = match new {
                    Some(Simpler::Value(src)) => Inst::Copy { dst, src },
                    Some(Simpler::Op(op, a, b)) => Inst::Bin { op, dst, a, b },
                    None => break,
                };
                n += 1;
            }
        }
        // Comprobaciones con operandos constantes.
        let mut stop = None;
        b.insts.retain(|i| {
            let (ok, kind) = match &i.inst {
                Inst::Bounds {
                    idx: Operand::Imm(v),
                    len,
                } => (v < len, TrapKind::IndexOutOfBounds),
                Inst::NonZero {
                    src: Operand::Imm(v),
                } => (*v != 0, TrapKind::DivisionByZero),
                _ => return true,
            };
            n += 1;
            if !ok && stop.is_none() {
                stop = Some((kind, i.line));
            }
            // La que falla se conserva para localizarla.
            !ok
        });
        if let Some((kind, line)) = stop {
            let bad = |i: &Instr| {
                matches!(
                    i.inst,
                    Inst::Bounds {
                        idx: Operand::Imm(_),
                        ..
                    } | Inst::NonZero {
                        src: Operand::Imm(_)
                    }
                )
            };
            let at = b.insts.iter().position(bad).unwrap_or(0);
            b.insts.truncate(at);
            b.term = Term::Trap(kind);
            b.term_line = line;
        }
        n += fold_branch(b, &defs, &sets);
    }
    n
}

fn fold_branch(b: &mut Block, defs: &[u32], sets: &HashMap<Reg, (Cond, Operand, Operand)>) -> u32 {
    let mut n = 0;
    for _ in 0..4 {
        let Term::Br {
            cond,
            a,
            b: y,
            then,
            els,
        } = b.term
        else {
            break;
        };
        let new = match simplify(Op::Set(cond), a, y) {
            _ if then == els => Term::Jump(then),
            Some(Simpler::Value(Operand::Imm(v))) => Term::Jump(if v != 0 { then } else { els }),
            Some(Simpler::Op(Op::Set(cond), a, b)) => Term::Br {
                cond,
                a,
                b,
                then,
                els,
            },
            _ => {
                let (Operand::Reg(r), Operand::Imm(0), Cond::Eq | Cond::Ne) = (a, y, cond) else {
                    break;
                };
                let Some((c, a, y)) = comparison(b, b.insts.len(), r, defs, sets) else {
                    break;
                };
                Term::Br {
                    cond: if cond == Cond::Ne { c } else { c.negate() },
                    a,
                    b: y,
                    then,
                    els,
                }
            }
        };
        b.term = new;
        n += 1;
    }
    n
}

/// Lectura de una posición fija de un array constante.
pub fn load_globals(m: &mut Module) -> u32 {
    let mut n = 0;
    for i in m
        .fns
        .iter_mut()
        .flat_map(|f| &mut f.blocks)
        .flat_map(|b| &mut b.insts)
    {
        let Inst::Load {
            dst,
            addr: Addr {
                base: Base::Global(g),
                off,
            },
        } = i.inst
        else {
            continue;
        };
        let word = m.globals[g].words.get(off as usize / 4);
        i.inst = match word {
            Some(Word::Int(v)) => Inst::Copy {
                dst,
                src: Operand::Imm(*v),
            },
            Some(Word::Str(id)) => Inst::Str { dst, id: *id },
            None => continue,
        };
        n += 1;
    }
    n
}

// --- Variables a registros ---------------------------------------------------

/// Sustituye por registros las variables en memoria cuya dirección no se usa.
pub fn promote(f: &mut Func) -> u32 {
    let escaped = escaped_slots(f);
    let mut regs: HashMap<(SlotId, u32), Reg> = HashMap::new();
    let mut names: Vec<Arc<str>> = std::mem::take(&mut f.regs);
    let mut n = 0;
    for x in f.blocks.iter_mut().flat_map(|b| &mut b.insts) {
        let Some(Addr {
            base: Base::Slot(s),
            off,
        }) = x.inst.addr().copied()
        else {
            continue;
        };
        if escaped[s] {
            continue;
        }
        let slot = &f.slots[s];
        let r = *regs.entry((s, off)).or_insert_with(|| {
            names.push(if slot.words == 1 || slot.name.is_empty() {
                slot.name.clone()
            } else {
                format!("{}_{}", slot.name, off / 4).into()
            });
            names.len() as Reg - 1
        });
        x.inst = match x.inst {
            Inst::Load { dst, .. } => Inst::Copy {
                dst,
                src: Operand::Reg(r),
            },
            Inst::Store { src, .. } => Inst::Copy { dst: r, src },
            _ => continue,
        };
        n += 1;
    }
    f.regs = names;
    n
}

// --- Subexpresiones comunes --------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Bin(Op, Operand, Operand),
    Lea(Addr),
    Str(StrId),
    Mem(Addr),
}

impl Key {
    fn regs(&self) -> [Option<Reg>; 2] {
        match self {
            Key::Bin(_, a, b) => [a.reg(), b.reg()],
            Key::Lea(a) | Key::Mem(a) => match a.base {
                Base::Reg(r) => [Some(r), None],
                _ => [None, None],
            },
            Key::Str(_) => [None, None],
        }
    }
}

/// Contenido de memoria que se recuerda como mucho.
const MAX_MEMORY: usize = 256;

/// Expresiones disponibles y dónde está su valor.
#[derive(Default)]
struct Table {
    values: HashMap<Key, Operand>,
    memory: HashMap<Key, Operand>,
    /// Entradas en las que interviene cada registro; puede contener alguna ya olvidada.
    users: HashMap<Reg, Vec<Key>>,
    /// Lo que había antes de cada cambio, para volver al estado de un bloque anterior.
    undo: Vec<(Key, Option<Operand>)>,
}

impl Table {
    fn map(&mut self, k: &Key) -> &mut HashMap<Key, Operand> {
        match k {
            Key::Mem(_) => &mut self.memory,
            _ => &mut self.values,
        }
    }
    fn get(&mut self, k: &Key) -> Option<Operand> {
        self.map(k).get(k).copied()
    }
    fn set(&mut self, k: Key, v: Operand) -> Option<Operand> {
        for r in k.regs().into_iter().chain([v.reg()]).flatten() {
            self.users.entry(r).or_default().push(k);
        }
        self.map(&k).insert(k, v)
    }
    fn insert(&mut self, k: Key, v: Operand) {
        if self.memory.len() >= MAX_MEMORY {
            self.forget_memory(|_| true);
        }
        let old = self.set(k, v);
        self.undo.push((k, old));
    }
    fn forget_reg(&mut self, r: Reg) {
        for k in self.users.remove(&r).unwrap_or_default() {
            let mentions = k.regs().contains(&Some(r));
            if mentions || self.get(&k) == Some(Operand::Reg(r)) {
                let old = self.map(&k).remove(&k);
                self.undo.extend(old.map(|v| (k, Some(v))));
            }
        }
    }
    fn forget_memory(&mut self, lost: impl Fn(&Addr) -> bool) {
        let undo = &mut self.undo;
        self.memory.retain(|k, v| {
            let lost = matches!(k, Key::Mem(a) if lost(a));
            if lost {
                undo.push((*k, Some(*v)));
            }
            !lost
        });
    }
    /// Deshace los cambios posteriores a `mark`.
    fn rollback(&mut self, mark: usize) {
        while self.undo.len() > mark {
            match self.undo.pop() {
                Some((k, Some(v))) => {
                    self.set(k, v);
                }
                Some((k, None)) => {
                    self.map(&k).remove(&k);
                }
                None => break,
            }
        }
    }
}

/// Olvida lo que pudo cambiar al escribir en `to` (o en cualquier sitio accesible, si es `None`).
fn forget_memory(t: &mut Table, to: Option<Addr>, escaped: &[bool]) {
    t.forget_memory(|a| match (a.base, to.map(|t| t.base)) {
        (Base::Global(_), _) => true,
        (Base::Slot(s), Some(Base::Slot(d))) => s == d && Some(a.off) == to.map(|t| t.off),
        (Base::Slot(s), _) => escaped[s],
        (Base::Reg(r), Some(Base::Reg(d))) if r == d => Some(a.off) == to.map(|t| t.off),
        (Base::Reg(_), Some(Base::Slot(d))) => escaped[d],
        (Base::Abs, Some(Base::Abs)) => Some(a.off) == to.map(|t| t.off),
        _ => true,
    });
}

pub fn cse(f: &mut Func) -> u32 {
    let escaped = escaped_slots(f);
    let preds = f.preds();
    // Con un único predecesor, lo que valía a su salida sigue valiendo aquí: esos bloques forman
    // árboles que se recorren con una sola tabla, deshaciendo lo de cada rama al dejarla.
    let mut children: Vec<Vec<BlockId>> = vec![Vec::new(); f.blocks.len()];
    let mut n = 0;
    let mut roots = Vec::new();
    for b in f.rpo() {
        match preds[b][..] {
            [p] => children[p].push(b),
            _ => roots.push(b),
        }
    }
    for root in roots {
        let mut t = Table::default();
        let mut todo = vec![(root, 0)];
        while let Some((b, mark)) = todo.pop() {
            t.rollback(mark);
            n += cse_block(&mut f.blocks[b], &mut t, &escaped);
            let mark = t.undo.len();
            todo.extend(children[b].iter().map(|c| (*c, mark)));
        }
    }
    n
}

fn cse_block(b: &mut Block, t: &mut Table, escaped: &[bool]) -> u32 {
    let mut n = 0;
    for x in &mut b.insts {
        let key = match &x.inst {
            Inst::Bin { op, a, b, .. } => Some(Key::Bin(*op, *a, *b)),
            // Volver a sumar a `sp` cuesta menos que conservar el puntero.
            Inst::Lea { addr, .. } if !matches!(addr.base, Base::Slot(_)) => Some(Key::Lea(*addr)),
            Inst::Str { id, .. } => Some(Key::Str(*id)),
            Inst::Load { addr, .. } => Some(Key::Mem(*addr)),
            _ => None,
        };
        if let (Some(k), Some(dst)) = (key, x.inst.def()) {
            if let Some(src) = t.get(&k) {
                x.inst = Inst::Copy { dst, src };
                t.forget_reg(dst);
                n += 1;
            } else {
                t.forget_reg(dst);
                if !k.regs().contains(&Some(dst)) {
                    t.insert(k, Operand::Reg(dst));
                }
            }
            continue;
        }
        match &x.inst {
            Inst::Store { addr, src } => {
                forget_memory(t, Some(*addr), escaped);
                t.insert(Key::Mem(*addr), *src);
            }
            Inst::Call { .. } => forget_memory(t, None, escaped),
            _ => {}
        }
        if let Some(d) = x.inst.def() {
            t.forget_reg(d);
        }
    }
    n
}

// --- Rangos ------------------------------------------------------------------

pub fn use_ranges(f: &mut Func) -> u32 {
    let entry = ranges(f);
    let mut n = 0;
    for (b, s) in f.blocks.iter_mut().zip(entry) {
        let Some(mut s) = s else { continue };
        b.insts.retain_mut(|x| {
            let mut keep = true;
            match &mut x.inst {
                Inst::Bounds { idx, len } => {
                    let r = s.get(*idx);
                    keep = !(r.lo >= 0 && r.hi < *len as i64);
                    if idx.reg().is_some() && (r.hi < 0 || r.lo >= *len as i64) {
                        // Falla siempre: con un índice constante, el plegado corta aquí el bloque.
                        *idx = Operand::Imm(r.lo as i32 as u32);
                        n += 1;
                    }
                }
                Inst::NonZero { src } => keep = s.get(*src).contains(0),
                Inst::Bin { op, a, b, .. } => {
                    let positive = s.get(*a).non_negative();
                    let new = match (*op, b.imm()) {
                        (Op::Div, Some(v)) if positive && v.is_power_of_two() => Op::DivU,
                        (Op::Rem, Some(v)) if positive && v.is_power_of_two() => Op::RemU,
                        (Op::Sar, _) if positive => Op::Shr,
                        (Op::Set(Cond::LtU), _) if positive && s.get(*b).non_negative() => {
                            Op::Set(Cond::Lt)
                        }
                        (Op::Set(Cond::GeU), _) if positive && s.get(*b).non_negative() => {
                            Op::Set(Cond::Ge)
                        }
                        (op, _) => op,
                    };
                    if new != *op {
                        *op = new;
                        n += 1;
                    }
                }
                _ => {}
            }
            s.step(&x.inst);
            if let Inst::Bin { dst, .. } = x.inst {
                if let Some(v) = s.get(Operand::Reg(dst)).value() {
                    x.inst = Inst::Copy {
                        dst,
                        src: Operand::Imm(v),
                    };
                    n += 1;
                }
            }
            n += !keep as u32;
            keep
        });
        if let Term::Br {
            cond,
            a,
            b: y,
            then,
            els,
        } = &mut b.term
        {
            if let Some(v) = s.decide(*cond, *a, *y) {
                b.term = Term::Jump(if v { *then } else { *els });
                n += 1;
            } else if s.get(*a).non_negative() && s.get(*y).non_negative() {
                let new = match *cond {
                    Cond::LtU => Cond::Lt,
                    Cond::GeU => Cond::Ge,
                    c => c,
                };
                n += (new != *cond) as u32;
                *cond = new;
            }
        }
    }
    n
}

// --- Código muerto y grafo de flujo ------------------------------------------

pub fn dead_code(f: &mut Func) -> u32 {
    let mut n = 0;
    // Escrituras en variables que nadie lee.
    let mut read = escaped_slots(f);
    for i in f.insts() {
        if let Inst::Load {
            addr: Addr {
                base: Base::Slot(s),
                ..
            },
            ..
        } = i.inst
        {
            read[s] = true;
        }
    }
    let live = liveness(f);
    for b in &mut f.blocks {
        let mut live = live.live_out(&b.term);
        b.term.uses(|r| live.add(r));
        let mut keep = vec![true; b.insts.len()];
        for (i, x) in b.insts.iter_mut().enumerate().rev() {
            let dead = x.inst.def().is_some_and(|d| !live.has(d));
            let lost = matches!(&x.inst, Inst::Store { addr: Addr { base: Base::Slot(s), .. }, .. }
                if !read[*s]);
            if lost || dead && x.inst.is_pure() {
                keep[i] = false;
                n += 1;
                continue;
            }
            if let (true, Inst::Call { dst, .. }) = (dead, &mut x.inst) {
                *dst = None;
                n += 1;
            }
            if let Some(d) = x.inst.def() {
                live.remove(d);
            }
            x.inst.uses(|r| live.add(r));
        }
        let mut it = keep.iter();
        b.insts.retain(|_| *it.next().unwrap_or(&true));
    }
    n
}

pub fn simplify_cfg(f: &mut Func) -> u32 {
    let mut n = 0;
    // Saltar directamente al final de una cadena de bloques vacíos.
    // Se anota el final de cada tramo recorrido para no repetirlo: puede haber miles en cadena.
    let mut forward: Vec<Option<BlockId>> = vec![None; f.blocks.len()];
    for b in 0..f.blocks.len() {
        let mut path = Vec::new();
        let mut t = b;
        loop {
            if let Some(end) = forward[t] {
                t = end;
                break;
            }
            forward[t] = Some(t);
            match &f.blocks[t] {
                Block {
                    insts,
                    term: Term::Jump(next),
                    ..
                } if insts.is_empty() => {
                    path.push(t);
                    t = *next;
                }
                _ => break,
            }
        }
        for p in path {
            forward[p] = Some(t);
        }
    }
    let forward: Vec<BlockId> = forward.into_iter().flatten().collect();
    for b in &mut f.blocks {
        b.term.map_succs(|t| {
            n += (forward[t] != t) as u32;
            forward[t]
        });
        if let Term::Br { then, els, .. } = b.term {
            if then == els {
                b.term = Term::Jump(then);
                n += 1;
            }
        }
    }
    // Unir cada bloque con su único sucesor si este no tiene más predecesores.
    let mut preds: Vec<usize> = f.preds().iter().map(Vec::len).collect();
    let mut reachable = vec![false; f.blocks.len()];
    for b in f.rpo() {
        reachable[b] = true;
    }
    for (b, r) in reachable.iter().enumerate() {
        if !r {
            f.blocks[b].term.succs().for_each(|s| preds[s] -= 1);
        }
    }
    for b in 0..f.blocks.len() {
        if !reachable[b] {
            continue;
        }
        while let Term::Jump(t) = f.blocks[b].term {
            if t == b || preds[t] != 1 {
                break;
            }
            let next = std::mem::replace(
                &mut f.blocks[t],
                Block {
                    insts: Vec::new(),
                    term: Term::Ret(None),
                    term_line: 0,
                },
            );
            reachable[t] = false;
            let cur = &mut f.blocks[b];
            cur.insts.extend(next.insts);
            cur.term = next.term;
            cur.term_line = next.term_line;
            n += 1;
        }
    }
    // Quitar los inalcanzables y ordenar: cada bloque, a ser posible, tras quien salta a él.
    let order = layout(f);
    let mut map = vec![0; f.blocks.len()];
    for (new, old) in order.iter().enumerate() {
        map[*old] = new;
    }
    let mut old: Vec<Option<Block>> = std::mem::take(&mut f.blocks)
        .into_iter()
        .map(Some)
        .collect();
    f.blocks = order.iter().filter_map(|b| old[*b].take()).collect();
    for b in &mut f.blocks {
        b.term.map_succs(|t| map[t]);
    }
    n
}

/// Orden de los bloques alcanzables. Prefiere que el sucesor vaya justo detrás, pero solo si ya están
/// colocados todos los que llevan a él: un bloque lejos de los suyos alarga la vida de los registros
/// que usa. Los que solo abortan van al final.
fn layout(f: &Func) -> Vec<BlockId> {
    let rpo = f.rpo();
    // Bloques sin colocar que llevan a cada uno, aparte de los saltos hacia atrás.
    let mut rank = vec![usize::MAX; f.blocks.len()];
    for (i, b) in rpo.iter().enumerate() {
        rank[*b] = i;
    }
    let mut waiting = vec![0usize; f.blocks.len()];
    for &b in &rpo {
        for s in f.blocks[b].term.succs().filter(|s| rank[*s] > rank[b]) {
            waiting[s] += 1;
        }
    }
    let mut placed = vec![false; f.blocks.len()];
    let mut out = Vec::with_capacity(rpo.len());
    let mut last = Vec::new();
    for &start in &rpo {
        let mut b = start;
        while !placed[b] {
            placed[b] = true;
            if b != 0 && matches!(f.blocks[b].term, Term::Trap(_)) {
                last.push(b);
                break;
            }
            out.push(b);
            for s in f.blocks[b].term.succs().filter(|s| rank[*s] > rank[b]) {
                waiting[s] -= 1;
            }
            let free = |t: &BlockId| {
                !placed[*t] && waiting[*t] == 0 && !matches!(f.blocks[*t].term, Term::Trap(_))
            };
            let next = match f.blocks[b].term {
                Term::Jump(t) => Some(t).filter(free),
                Term::Br { then, els, .. } => [then, els].into_iter().find(free),
                _ => None,
            };
            match next {
                Some(t) => b = t,
                None => break,
            }
        }
    }
    out.extend(last);
    out
}

/// Repite la condición al final del bucle: ahorra un salto por vuelta. Con `compact`, solo si la
/// primera comprobación va a desaparecer.
pub fn rotate_loops(f: &mut Func, compact: bool) -> u32 {
    const MAX_HEADER: usize = 4;
    let mut n = 0;
    let states = if compact { ranges(f) } else { Vec::new() };
    let preds = f.preds();
    let rpo = f.rpo();
    let mut rank = vec![usize::MAX; f.blocks.len()];
    for (i, b) in rpo.iter().enumerate() {
        rank[*b] = i;
    }
    for &h in &rpo {
        let head = &f.blocks[h];
        let Term::Br { cond, a, b, .. } = head.term else {
            continue;
        };
        if head.insts.len() > MAX_HEADER {
            continue;
        }
        let back: Vec<BlockId> = preds[h]
            .iter()
            .copied()
            .filter(|p| *p != h && rank[*p] > rank[h] && rank[*p] != usize::MAX)
            .filter(|p| f.blocks[*p].term == Term::Jump(h))
            .collect();
        if back.is_empty() {
            continue;
        }
        if compact {
            // ¿Se sabe el resultado de la primera comprobación?
            let decided = preds[h].iter().filter(|p| !back.contains(p)).all(|p| {
                let Some(mut s) = states[*p].clone() else {
                    return true;
                };
                for i in &f.blocks[*p].insts {
                    s.step(&i.inst);
                }
                for i in &head.insts {
                    s.step(&i.inst);
                }
                s.decide(cond, a, b).is_some()
            });
            if !decided || back.len() > 1 {
                continue;
            }
        }
        let head = head.clone();
        for p in back {
            f.blocks[p].insts.extend(head.insts.iter().cloned());
            f.blocks[p].term = head.term.clone();
            f.blocks[p].term_line = head.term_line;
            n += 1;
        }
    }
    n
}
