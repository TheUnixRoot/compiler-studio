//! Representación intermedia: código de tres direcciones sobre un grafo de bloques básicos.
//!
//! No es SSA: un registro virtual puede asignarse varias veces. Invariante que respetan la bajada y
//! todos los pases: cualquier camino desde la entrada hasta un uso pasa por alguna asignación. Por
//! eso, si un registro se asigna en un único punto, esa asignación domina todos sus usos.
//!
//! La memoria se direcciona en bytes y se accede por palabras de 32 bits.

use crate::devices::{Devices, Outcome, Platform, PrintKind, Trap, TrapKind};
use std::fmt::{self, Write};
use std::ops::Range;
use std::sync::Arc;

pub type Reg = u32;
pub type BlockId = usize;
pub type SlotId = usize;
pub type GlobalId = usize;
pub type StrId = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cond {
    Eq,
    Ne,
    Lt,
    Ge,
    LtU,
    GeU,
}

impl Cond {
    pub fn negate(self) -> Cond {
        match self {
            Cond::Eq => Cond::Ne,
            Cond::Ne => Cond::Eq,
            Cond::Lt => Cond::Ge,
            Cond::Ge => Cond::Lt,
            Cond::LtU => Cond::GeU,
            Cond::GeU => Cond::LtU,
        }
    }
    pub fn eval(self, a: u32, b: u32) -> bool {
        match self {
            Cond::Eq => a == b,
            Cond::Ne => a != b,
            Cond::Lt => (a as i32) < b as i32,
            Cond::Ge => a as i32 >= b as i32,
            Cond::LtU => a < b,
            Cond::GeU => a >= b,
        }
    }
    fn symbol(self) -> &'static str {
        match self {
            Cond::Eq => "==",
            Cond::Ne => "!=",
            Cond::Lt => "<",
            Cond::Ge => ">=",
            Cond::LtU => "<u",
            Cond::GeU => ">=u",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    DivU,
    Rem,
    RemU,
    And,
    Or,
    Xor,
    Shl,
    /// Desplazamiento lógico a la derecha.
    Shr,
    /// Desplazamiento aritmético a la derecha.
    Sar,
    /// 1 si se cumple la condición; 0 si no.
    Set(Cond),
}

impl Op {
    pub fn commutes(self) -> bool {
        use Op::*;
        matches!(
            self,
            Add | Mul | And | Or | Xor | Set(Cond::Eq) | Set(Cond::Ne)
        )
    }
    /// Resultado, o `None` si se divide por cero.
    pub fn eval(self, a: u32, b: u32) -> Option<u32> {
        let (x, y) = (a as i32, b as i32);
        Some(match self {
            Op::Add => a.wrapping_add(b),
            Op::Sub => a.wrapping_sub(b),
            Op::Mul => a.wrapping_mul(b),
            Op::Div | Op::DivU | Op::Rem | Op::RemU if b == 0 => return None,
            Op::Div => x.wrapping_div(y) as u32,
            Op::DivU => a / b,
            Op::Rem => x.wrapping_rem(y) as u32,
            Op::RemU => a % b,
            Op::And => a & b,
            Op::Or => a | b,
            Op::Xor => a ^ b,
            Op::Shl => a.wrapping_shl(b),
            Op::Shr => a.wrapping_shr(b),
            Op::Sar => x.wrapping_shr(b) as u32,
            Op::Set(c) => c.eval(a, b) as u32,
        })
    }
    fn symbol(self) -> &'static str {
        match self {
            Op::Add => "+",
            Op::Sub => "-",
            Op::Mul => "*",
            Op::Div => "/",
            Op::DivU => "/u",
            Op::Rem => "%",
            Op::RemU => "%u",
            Op::And => "&",
            Op::Or => "|",
            Op::Xor => "^",
            Op::Shl => "<<",
            Op::Shr => ">>u",
            Op::Sar => ">>",
            Op::Set(c) => c.symbol(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operand {
    Reg(Reg),
    Imm(u32),
}

impl Operand {
    pub fn reg(self) -> Option<Reg> {
        match self {
            Operand::Reg(r) => Some(r),
            Operand::Imm(_) => None,
        }
    }
    pub fn imm(self) -> Option<u32> {
        match self {
            Operand::Imm(v) => Some(v),
            Operand::Reg(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Base {
    Reg(Reg),
    /// Variable local en la pila.
    Slot(SlotId),
    /// Constante en memoria de solo lectura.
    Global(GlobalId),
    /// Dirección fija (memoria estática de los *soft-cores*).
    Abs,
}

/// Dirección `base + off`, con `off` en bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Addr {
    pub base: Base,
    pub off: u32,
}

impl Addr {
    pub fn new(base: Base, off: u32) -> Self {
        Addr { base, off }
    }
    pub fn plus(self, off: u32) -> Self {
        Addr {
            off: self.off.wrapping_add(off),
            ..self
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Inst {
    Copy {
        dst: Reg,
        src: Operand,
    },
    Bin {
        op: Op,
        dst: Reg,
        a: Operand,
        b: Operand,
    },
    /// Dirección de una variable o constante.
    Lea {
        dst: Reg,
        addr: Addr,
    },
    /// Dirección de una cadena.
    Str {
        dst: Reg,
        id: StrId,
    },
    Load {
        dst: Reg,
        addr: Addr,
    },
    Store {
        addr: Addr,
        src: Operand,
    },
    Call {
        dst: Option<Reg>,
        f: usize,
        args: Vec<Operand>,
        /// Instante en el que ocurre; ver `Slot::life`.
        at: u64,
    },
    Print {
        kind: PrintKind,
        src: Operand,
    },
    PrintStr {
        src: Operand,
    },
    MmioRead {
        dst: Reg,
        addr: Operand,
    },
    MmioWrite {
        addr: Operand,
        src: Operand,
    },
    /// Aborta si `idx >= len` sin signo.
    Bounds {
        idx: Operand,
        len: u32,
    },
    /// Aborta si `src == 0`: divisor.
    NonZero {
        src: Operand,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Instr {
    pub inst: Inst,
    /// Línea del fuente que la origina.
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Term {
    Jump(BlockId),
    Br {
        cond: Cond,
        a: Operand,
        b: Operand,
        then: BlockId,
        els: BlockId,
    },
    Ret(Option<Operand>),
    Trap(TrapKind),
}

impl Term {
    pub fn succs(&self) -> impl Iterator<Item = BlockId> {
        let (a, b) = match *self {
            Term::Jump(t) => (Some(t), None),
            Term::Br { then, els, .. } => (Some(then), Some(els)),
            Term::Ret(_) | Term::Trap(_) => (None, None),
        };
        a.into_iter().chain(b)
    }
    pub fn map_succs(&mut self, mut f: impl FnMut(BlockId) -> BlockId) {
        match self {
            Term::Jump(t) => *t = f(*t),
            Term::Br { then, els, .. } => {
                *then = f(*then);
                *els = f(*els);
            }
            Term::Ret(_) | Term::Trap(_) => {}
        }
    }
    pub fn operands_mut(&mut self, mut f: impl FnMut(&mut Operand)) {
        match self {
            Term::Br { a, b, .. } => {
                f(a);
                f(b);
            }
            Term::Ret(Some(v)) => f(v),
            _ => {}
        }
    }
    pub fn uses(&self, mut f: impl FnMut(Reg)) {
        let mut on = |o: &Operand| {
            if let Operand::Reg(r) = o {
                f(*r);
            }
        };
        match self {
            Term::Br { a, b, .. } => {
                on(a);
                on(b);
            }
            Term::Ret(Some(v)) => on(v),
            _ => {}
        }
    }
}

impl Inst {
    pub fn def(&self) -> Option<Reg> {
        match self {
            Inst::Copy { dst, .. }
            | Inst::Bin { dst, .. }
            | Inst::Lea { dst, .. }
            | Inst::Str { dst, .. }
            | Inst::Load { dst, .. }
            | Inst::MmioRead { dst, .. } => Some(*dst),
            Inst::Call { dst, .. } => *dst,
            _ => None,
        }
    }
    pub fn def_mut(&mut self) -> Option<&mut Reg> {
        match self {
            Inst::Copy { dst, .. }
            | Inst::Bin { dst, .. }
            | Inst::Lea { dst, .. }
            | Inst::Str { dst, .. }
            | Inst::Load { dst, .. }
            | Inst::MmioRead { dst, .. } => Some(dst),
            Inst::Call { dst, .. } => dst.as_mut(),
            _ => None,
        }
    }
    pub fn addr(&self) -> Option<&Addr> {
        match self {
            Inst::Lea { addr, .. } | Inst::Load { addr, .. } | Inst::Store { addr, .. } => {
                Some(addr)
            }
            _ => None,
        }
    }
    pub fn addr_mut(&mut self) -> Option<&mut Addr> {
        match self {
            Inst::Lea { addr, .. } | Inst::Load { addr, .. } | Inst::Store { addr, .. } => {
                Some(addr)
            }
            _ => None,
        }
    }
    /// Operandos leídos, sin contar la base de la dirección.
    pub fn operands_mut(&mut self, mut f: impl FnMut(&mut Operand)) {
        match self {
            Inst::Copy { src, .. }
            | Inst::Store { src, .. }
            | Inst::Print { src, .. }
            | Inst::PrintStr { src }
            | Inst::NonZero { src } => f(src),
            Inst::Bin { a, b, .. } => {
                f(a);
                f(b);
            }
            Inst::Call { args, .. } => args.iter_mut().for_each(f),
            Inst::MmioRead { addr, .. } => f(addr),
            Inst::MmioWrite { addr, src } => {
                f(addr);
                f(src);
            }
            Inst::Bounds { idx, .. } => f(idx),
            Inst::Lea { .. } | Inst::Str { .. } | Inst::Load { .. } => {}
        }
    }
    /// Registros leídos, incluida la base de la dirección.
    pub fn uses(&self, mut f: impl FnMut(Reg)) {
        if let Some(Addr {
            base: Base::Reg(r), ..
        }) = self.addr()
        {
            f(*r);
        }
        let mut on = |o: &Operand| {
            if let Operand::Reg(r) = o {
                f(*r);
            }
        };
        match self {
            Inst::Copy { src, .. }
            | Inst::Store { src, .. }
            | Inst::Print { src, .. }
            | Inst::PrintStr { src }
            | Inst::NonZero { src } => on(src),
            Inst::Bin { a, b, .. } => {
                on(a);
                on(b);
            }
            Inst::Call { args, .. } => args.iter().for_each(on),
            Inst::MmioRead { addr, .. } => on(addr),
            Inst::MmioWrite { addr, src } => {
                on(addr);
                on(src);
            }
            Inst::Bounds { idx, .. } => on(idx),
            Inst::Lea { .. } | Inst::Str { .. } | Inst::Load { .. } => {}
        }
    }
    /// Sin más efecto que escribir su destino: se puede borrar si nadie lo lee.
    pub fn is_pure(&self) -> bool {
        matches!(
            self,
            Inst::Copy { .. }
                | Inst::Bin { .. }
                | Inst::Lea { .. }
                | Inst::Str { .. }
                | Inst::Load { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub insts: Vec<Instr>,
    pub term: Term,
    pub term_line: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub name: Arc<str>,
    pub words: u32,
    /// Instantes en los que empieza y acaba su ámbito, contados según el orden del fuente. Dos
    /// variables cuyos ámbitos no se solapan pueden ocupar el mismo sitio.
    pub life: (u64, u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Func {
    pub name: Arc<str>,
    pub params: Vec<Reg>,
    /// Devuelve un valor en un registro.
    pub returns: bool,
    /// Nombre de cada registro; vacío en los temporales.
    pub regs: Vec<Arc<str>>,
    pub slots: Vec<Slot>,
    /// El bloque 0 es la entrada y nadie salta a él.
    pub blocks: Vec<Block>,
    pub line: u32,
}

impl Func {
    pub fn new_reg(&mut self) -> Reg {
        self.named_reg("".into())
    }
    pub fn named_reg(&mut self, name: Arc<str>) -> Reg {
        self.regs.push(name);
        self.regs.len() as Reg - 1
    }
    /// Instrucciones, contando un terminador por bloque.
    pub fn size(&self) -> usize {
        self.blocks.iter().map(|b| b.insts.len() + 1).sum()
    }
    pub fn insts(&self) -> impl Iterator<Item = &Instr> {
        self.blocks.iter().flat_map(|b| &b.insts)
    }
    /// Variables que aparecen en alguna instrucción, tantas veces como lo hagan.
    pub fn used_slots(&self) -> impl Iterator<Item = SlotId> + '_ {
        self.insts().filter_map(|i| match i.inst.addr()?.base {
            Base::Slot(s) => Some(s),
            _ => None,
        })
    }
    /// Predecesores de cada bloque.
    pub fn preds(&self) -> Vec<Vec<BlockId>> {
        let mut out = vec![Vec::new(); self.blocks.len()];
        for (i, b) in self.blocks.iter().enumerate() {
            for s in b.term.succs() {
                out[s].push(i);
            }
        }
        out
    }
    /// Bloques alcanzables en postorden inverso.
    pub fn rpo(&self) -> Vec<BlockId> {
        let mut seen = vec![false; self.blocks.len()];
        let mut post = Vec::new();
        let mut stack = vec![(0, false)];
        while let Some((b, done)) = stack.pop() {
            if done {
                post.push(b);
            } else if !std::mem::replace(&mut seen[b], true) {
                stack.push((b, true));
                for s in self.blocks[b].term.succs() {
                    if !seen[s] {
                        stack.push((s, false));
                    }
                }
            }
        }
        post.reverse();
        post
    }
}

/// Palabra de una constante global.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    Int(u32),
    Str(StrId),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Global {
    pub name: Arc<str>,
    /// Línea del `const`.
    pub line: u32,
    pub words: Vec<Word>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Module {
    pub fns: Vec<Func>,
    pub main: usize,
    pub globals: Vec<Global>,
    pub strs: Vec<Arc<str>>,
}

impl Module {
    pub fn size(&self) -> usize {
        self.fns.iter().map(Func::size).sum()
    }
}

// --- Reparto de memoria --------------------------------------------------------

/// Vive durante todo el programa.
pub const FOREVER: (u64, u64) = (0, u64::MAX);

/// ¿Hay algún instante común? Si no, las dos variables pueden compartir sitio.
fn coincide(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

#[derive(Clone)]
struct Placed {
    at: u32,
    words: u32,
    life: (u64, u64),
}

/// Memoria repartida entre variables, por orden de dirección. Las que nunca coinciden comparten sitio.
#[derive(Clone, Default)]
pub struct Layout(Vec<Placed>);

impl Layout {
    /// Primera dirección de `space` con `words` palabras libres durante `life`.
    pub fn place(&mut self, words: u32, life: (u64, u64), space: Range<u32>) -> Option<u32> {
        let mut at = space.start;
        for p in &self.0 {
            if p.at >= at.saturating_add(words) {
                break;
            }
            if coincide(p.life, life) {
                at = at.max(p.at + p.words);
            }
        }
        if at.checked_add(words)? > space.end {
            return None;
        }
        let i = self.0.partition_point(|p| p.at <= at);
        self.0.insert(i, Placed { at, words, life });
        Some(at)
    }
    /// Palabras que ocupa algo.
    pub fn used(&self) -> u32 {
        let (mut n, mut end) = (0, 0);
        for p in &self.0 {
            let to = p.at + p.words;
            n += to.saturating_sub(end.max(p.at));
            end = end.max(to);
        }
        n
    }
}

// --- Presentación ------------------------------------------------------------

struct Show<'a, T>(&'a Module, &'a Func, &'a T);

impl fmt::Display for Show<'_, Reg> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.1.regs.get(*self.2 as usize) {
            Some(n) if !n.is_empty() => write!(f, "{n}.{}", self.2),
            _ => write!(f, "t{}", self.2),
        }
    }
}

impl fmt::Display for Show<'_, Operand> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.2 {
            Operand::Reg(r) => Show(self.0, self.1, r).fmt(f),
            Operand::Imm(v) if *v >= 0x4000_0000 && *v < 0x4005_0000 => write!(f, "{v:#010x}"),
            Operand::Imm(v) => write!(f, "{}", *v as i32),
        }
    }
}

impl fmt::Display for Show<'_, Addr> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Addr { base, off } = self.2;
        match base {
            Base::Reg(r) => Show(self.0, self.1, r).fmt(f)?,
            Base::Slot(s) => {
                let name = self.1.slots.get(*s).map_or("?", |s| &s.name);
                write!(f, "&{}#{s}", if name.is_empty() { "tmp" } else { name })?
            }
            Base::Global(g) => write!(f, "@{}", self.0.globals.get(*g).map_or("?", |g| &g.name))?,
            Base::Abs => return write!(f, "{off:#x}"),
        }
        match *off as i32 {
            0 => Ok(()),
            v if v < 0 => write!(f, " - {}", v.unsigned_abs()),
            v => write!(f, " + {v}"),
        }
    }
}

impl fmt::Display for Show<'_, Inst> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Show(m, func, inst) = self;
        let r = |r| Show(m, func, r);
        let o = |v| Show(m, func, v);
        let a = |v| Show(m, func, v);
        match inst {
            Inst::Copy { dst, src } => write!(f, "{} = {}", r(dst), o(src)),
            Inst::Bin { op, dst, a, b } => {
                write!(f, "{} = {} {} {}", r(dst), o(a), op.symbol(), o(b))
            }
            Inst::Lea { dst, addr } => write!(f, "{} = {}", r(dst), a(addr)),
            Inst::Str { dst, id } => write!(f, "{} = str#{id}", r(dst)),
            Inst::Load { dst, addr } => write!(f, "{} = load [{}]", r(dst), a(addr)),
            Inst::Store { addr, src } => write!(f, "store [{}], {}", a(addr), o(src)),
            Inst::Call {
                dst, f: id, args, ..
            } => {
                if let Some(d) = dst {
                    write!(f, "{} = ", r(d))?;
                }
                let name = m.fns.get(*id).map_or("?", |f| &f.name);
                write!(f, "call {name}(")?;
                for (i, v) in args.iter().enumerate() {
                    write!(f, "{}{}", if i > 0 { ", " } else { "" }, o(v))?;
                }
                f.write_char(')')
            }
            Inst::Print { kind, src } => {
                let k = match kind {
                    PrintKind::Int => "print_i32",
                    PrintKind::Hex => "print_hex",
                    PrintKind::Char => "print_char",
                    PrintKind::Raw => "out",
                };
                write!(f, "{k} {}", o(src))
            }
            Inst::PrintStr { src } => write!(f, "print_str {}", o(src)),
            Inst::MmioRead { dst, addr } => write!(f, "{} = mmio [{}]", r(dst), o(addr)),
            Inst::MmioWrite { addr, src } => write!(f, "mmio [{}], {}", o(addr), o(src)),
            Inst::Bounds { idx, len } => write!(f, "check {} < {len}", o(idx)),
            Inst::NonZero { src } => write!(f, "check {} != 0", o(src)),
        }
    }
}

/// Texto de la IR y línea del fuente de cada línea (0 si no corresponde a ninguna).
pub fn dump(m: &Module) -> (String, Vec<u32>) {
    let mut out = String::new();
    let mut lines = Vec::new();
    let mut put = |s: String, line: u32| {
        out.push_str(&s);
        out.push('\n');
        lines.push(line);
    };
    for g in &m.globals {
        let words: Vec<String> = g
            .words
            .iter()
            .take(32)
            .map(|w| match w {
                Word::Int(v) => (*v as i32).to_string(),
                Word::Str(id) => format!("str#{id}"),
            })
            .collect();
        let more = if g.words.len() > 32 { ", …" } else { "" };
        put(
            format!("@{} = [{}{more}]", g.name, words.join(", ")),
            g.line,
        );
    }
    for (i, s) in m.strs.iter().enumerate() {
        put(format!("str#{i} = {s:?}"), 0);
    }
    for f in &m.fns {
        let params: Vec<String> = f.params.iter().map(|p| Show(m, f, p).to_string()).collect();
        put(format!("fn {}({}) {{", f.name, params.join(", ")), f.line);
        for (i, b) in f.blocks.iter().enumerate() {
            put(format!("bb{i}:"), 0);
            for x in &b.insts {
                put(format!("    {}", Show(m, f, &x.inst)), x.line);
            }
            let t = match &b.term {
                Term::Jump(t) => format!("jump bb{t}"),
                Term::Br {
                    cond,
                    a,
                    b,
                    then,
                    els,
                } => format!(
                    "if {} {} {} → bb{then} else bb{els}",
                    Show(m, f, a),
                    cond.symbol(),
                    Show(m, f, b)
                ),
                Term::Ret(Some(v)) => format!("ret {}", Show(m, f, v)),
                Term::Ret(None) => "ret".to_owned(),
                Term::Trap(k) => format!("panic \"{}\"", k.message()),
            };
            put(format!("    {t}"), b.term_line);
        }
        put("}".to_owned(), 0);
    }
    (out, lines)
}

/// Comprueba la coherencia interna; solo se usa en los tests.
pub fn verify(m: &Module) -> Result<(), String> {
    for f in &m.fns {
        let check = |ok: bool, what: &str| {
            ok.then_some(())
                .ok_or_else(|| format!("{} en `{}`:\n{}", what, f.name, dump(m).0))
        };
        check(!f.blocks.is_empty(), "sin bloques")?;
        for b in &f.blocks {
            check(b.term.succs().all(|s| s < f.blocks.len()), "salto perdido")?;
            check(b.term.succs().all(|s| s != 0), "salto a la entrada")?;
        }
        // Asignación definitiva en todos los caminos.
        let words = f.regs.len().div_ceil(64);
        let mut at: Vec<Option<Vec<u64>>> = vec![None; f.blocks.len()];
        let mut entry = vec![0u64; words];
        for p in &f.params {
            entry[*p as usize / 64] |= 1 << (p % 64);
        }
        at[0] = Some(entry);
        let mut changed = true;
        let order = f.rpo();
        while changed {
            changed = false;
            for &b in &order {
                let Some(mut s) = at[b].clone() else { continue };
                for i in &f.blocks[b].insts {
                    if let Some(d) = i.inst.def() {
                        s[d as usize / 64] |= 1 << (d % 64);
                    }
                }
                for t in f.blocks[b].term.succs() {
                    match &mut at[t] {
                        None => {
                            at[t] = Some(s.clone());
                            changed = true;
                        }
                        Some(old) => {
                            for (o, n) in old.iter_mut().zip(&s) {
                                changed |= *o & !n != 0;
                                *o &= n;
                            }
                        }
                    }
                }
            }
        }
        for &b in &order {
            let Some(mut s) = at[b].clone() else { continue };
            let mut bad = None;
            for i in &f.blocks[b].insts {
                i.inst.uses(|r| {
                    if s[r as usize / 64] >> (r % 64) & 1 == 0 {
                        bad = Some(r);
                    }
                });
                if let Some(d) = i.inst.def() {
                    s[d as usize / 64] |= 1 << (d % 64);
                }
            }
            f.blocks[b].term.uses(|r| {
                if s[r as usize / 64] >> (r % 64) & 1 == 0 {
                    bad = Some(r);
                }
            });
            check(bad.is_none(), &format!("t{bad:?} sin definir en bb{b}"))?;
        }
    }
    Ok(())
}

// --- Intérprete --------------------------------------------------------------

const GLOBALS: u32 = 0x1000_0000;
const STACK: u32 = 0x2000_0000;
const STACK_WORDS: usize = (1 << 20) / 4;
const MAX_CALLS: usize = 50_000;

struct Frame {
    f: usize,
    block: BlockId,
    pc: usize,
    regs: Vec<u32>,
    base: usize,
    ret: Option<Reg>,
}

/// Variable de un marco activo.
struct Var {
    life: (u64, u64),
    /// Cuándo se escribió por última vez.
    written: u64,
    /// Variables de su marco.
    frame: Range<usize>,
}

struct Machine<'m> {
    m: &'m Module,
    /// Desplazamiento en palabras de cada variable en su marco.
    layout: Vec<(Vec<u32>, usize)>,
    globals: Vec<u32>,
    global_at: Vec<u32>,
    stack: Vec<u32>,
    /// De quién es cada palabra de la pila y cuándo se escribió.
    owner: Vec<(usize, u64)>,
    vars: Vec<Var>,
    writes: u64,
    dev: Devices,
}

/// Ejecuta la IR con un máximo de `max_steps` instrucciones; solo se usa en los tests.
///
/// Cada variable tiene aquí su propio sitio, pero leer una después de escribir en otra con la que
/// podría compartirlo (ver `Slot::life`) es un error: en un destino real se habría perdido su valor.
pub fn run(m: &Module, platform: Platform, max_steps: u64) -> Outcome {
    let mut vm = Machine {
        m,
        layout: Vec::new(),
        globals: Vec::new(),
        global_at: Vec::new(),
        stack: Vec::new(),
        owner: Vec::new(),
        vars: Vec::new(),
        writes: 0,
        dev: Devices::new(platform),
    };
    for f in &m.fns {
        let mut at = 0;
        let mut offs = Vec::new();
        for s in &f.slots {
            offs.push(at);
            at += s.words;
        }
        vm.layout.push((offs, at as usize));
    }
    for g in &m.globals {
        vm.global_at.push(GLOBALS + 4 * vm.globals.len() as u32);
        vm.globals.extend(g.words.iter().map(|w| match w {
            Word::Int(v) => *v,
            Word::Str(id) => *id as u32,
        }));
    }
    let mut steps = 0;
    let (ret, trap) = match vm.exec(max_steps, &mut steps) {
        Ok(v) => (v as i32, None),
        Err(t) => {
            if matches!(
                t.kind,
                TrapKind::IndexOutOfBounds | TrapKind::DivisionByZero
            ) {
                vm.dev.panic(t.kind);
            }
            (0, Some(t))
        }
    };
    Outcome {
        ret,
        trap,
        steps,
        devices: vm.dev,
    }
}

impl Machine<'_> {
    fn frame(&mut self, f: usize, args: &[u32], ret: Option<Reg>) -> Result<Frame, Trap> {
        let base = self.stack.len();
        let size = self.layout[f].1;
        if base + size + 2 > STACK_WORDS {
            return Err(Trap::new(TrapKind::StackOverflow));
        }
        // Basura visible: leer memoria sin inicializar tiene que notarse en los tests.
        self.stack.resize(base + size, 0xDEAD_BEEF);
        let func = &self.m.fns[f];
        let first = self.vars.len();
        for (i, s) in func.slots.iter().enumerate() {
            self.owner
                .resize(self.owner.len() + s.words as usize, (first + i, 0));
            self.vars.push(Var {
                life: s.life,
                written: 0,
                frame: first..first + func.slots.len(),
            });
        }
        let mut regs = vec![0; func.regs.len()];
        for (p, v) in func.params.iter().zip(args) {
            regs[*p as usize] = *v;
        }
        Ok(Frame {
            f,
            block: 0,
            pc: 0,
            regs,
            base,
            ret,
        })
    }

    fn addr(&self, fr: &Frame, a: &Addr) -> u32 {
        let base = match a.base {
            Base::Reg(r) => fr.regs[r as usize],
            Base::Slot(s) => STACK + 4 * (fr.base as u32 + self.layout[fr.f].0[s]),
            Base::Global(g) => self.global_at[g],
            Base::Abs => 0,
        };
        base.wrapping_add(a.off)
    }

    fn cell(&mut self, addr: u32, write: bool) -> Result<&mut u32, Trap> {
        let word = (addr / 4) as usize;
        let cell = if addr % 4 != 0 {
            None
        } else if addr >= STACK {
            let at = word - STACK as usize / 4;
            let kept = write || self.kept(at);
            if let (true, Some((var, time))) = (write, self.owner.get_mut(at)) {
                self.writes += 1;
                *time = self.writes;
                self.vars[*var].written = self.writes;
            }
            self.stack.get_mut(at).filter(|_| kept)
        } else if addr >= GLOBALS && !write {
            self.globals.get_mut(word - GLOBALS as usize / 4)
        } else {
            None
        };
        cell.ok_or_else(|| Trap::at(TrapKind::MemoryFault, addr))
    }

    /// ¿Conservaría la palabra `at` su valor si las variables compartieran sitio?
    fn kept(&self, at: usize) -> bool {
        self.owner.get(at).is_none_or(|(var, time)| {
            let own = &self.vars[*var];
            let mut others = self.vars[own.frame.clone()].iter();
            !others.any(|v| v.written > *time && !coincide(v.life, own.life))
        })
    }

    fn exec(&mut self, max_steps: u64, steps: &mut u64) -> Result<u32, Trap> {
        let m = self.m;
        let mut calls: Vec<Frame> = Vec::new();
        let mut fr = self.frame(m.main, &[], None)?;
        loop {
            *steps += 1;
            if *steps > max_steps {
                return Err(Trap::new(TrapKind::StepLimit));
            }
            let block = &m.fns[fr.f].blocks[fr.block];
            let val = |fr: &Frame, o: &Operand| match o {
                Operand::Reg(r) => fr.regs[*r as usize],
                Operand::Imm(v) => *v,
            };
            let Some(i) = block.insts.get(fr.pc) else {
                fr.pc = 0;
                match &block.term {
                    Term::Jump(t) => fr.block = *t,
                    Term::Br {
                        cond,
                        a,
                        b,
                        then,
                        els,
                    } => {
                        let taken = cond.eval(val(&fr, a), val(&fr, b));
                        fr.block = if taken { *then } else { *els };
                    }
                    Term::Ret(v) => {
                        let v = v.as_ref().map_or(0, |v| val(&fr, v));
                        self.stack.truncate(fr.base);
                        self.owner.truncate(fr.base);
                        self.vars
                            .truncate(self.vars.len() - m.fns[fr.f].slots.len());
                        let Some(caller) = calls.pop() else {
                            return Ok(v);
                        };
                        let dst = fr.ret;
                        fr = caller;
                        if let Some(d) = dst {
                            fr.regs[d as usize] = v;
                        }
                    }
                    Term::Trap(k) => return Err(Trap::new(*k)),
                }
                continue;
            };
            fr.pc += 1;
            let fault = |t: Trap| t.on_line(i.line);
            match &i.inst {
                Inst::Copy { dst, src } => fr.regs[*dst as usize] = val(&fr, src),
                Inst::Bin { op, dst, a, b } => {
                    let v = op.eval(val(&fr, a), val(&fr, b));
                    // La IR divide solo tras `NonZero`.
                    fr.regs[*dst as usize] =
                        v.ok_or_else(|| fault(Trap::new(TrapKind::IllegalInstruction)))?;
                }
                Inst::Lea { dst, addr } => fr.regs[*dst as usize] = self.addr(&fr, addr),
                Inst::Str { dst, id } => fr.regs[*dst as usize] = *id as u32,
                Inst::Load { dst, addr } => {
                    let a = self.addr(&fr, addr);
                    fr.regs[*dst as usize] = *self.cell(a, false).map_err(fault)?;
                }
                Inst::Store { addr, src } => {
                    let a = self.addr(&fr, addr);
                    *self.cell(a, true).map_err(fault)? = val(&fr, src);
                }
                Inst::Call { dst, f, args, .. } => {
                    let args: Vec<u32> = args.iter().map(|a| val(&fr, a)).collect();
                    if calls.len() >= MAX_CALLS {
                        return Err(fault(Trap::new(TrapKind::StackOverflow)));
                    }
                    let next = self.frame(*f, &args, *dst).map_err(fault)?;
                    calls.push(std::mem::replace(&mut fr, next));
                }
                Inst::Print { kind, src } => self.dev.print(*kind, val(&fr, src)),
                Inst::PrintStr { src } => {
                    if let Some(s) = m.strs.get(val(&fr, src) as usize) {
                        self.dev.print_bytes(s.as_bytes());
                    }
                }
                Inst::MmioRead { dst, addr } => {
                    fr.regs[*dst as usize] = self.dev.read(val(&fr, addr)).map_err(fault)?;
                }
                Inst::MmioWrite { addr, src } => {
                    self.dev
                        .write(val(&fr, addr), val(&fr, src))
                        .map_err(fault)?;
                }
                Inst::Bounds { idx, len } => {
                    if val(&fr, idx) >= *len {
                        return Err(fault(Trap::new(TrapKind::IndexOutOfBounds)));
                    }
                }
                Inst::NonZero { src } => {
                    if val(&fr, src) == 0 {
                        return Err(fault(Trap::new(TrapKind::DivisionByZero)));
                    }
                }
            }
        }
    }
}
