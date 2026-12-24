//! Reescribe `main` con las operaciones que tienen los *soft-cores*.
//!
//! Quedan solo sumas, restas, `&`, `|` y, en MIPS, `<` con signo; los saltos comparan igualdad (y
//! `<` en MIPS). Multiplicar, dividir, desplazar o comparar sin signo se convierte en bucles o
//! secuencias cortas. Cada variable en memoria recibe una dirección fija de `dmem`.

use super::constants::{small, Plans, Step};
use crate::devices::{check_address, Platform, TrapKind, SOFT_IO};
use crate::diag::Diagnostic;
use crate::ir::*;
use crate::opt::flow::{ranges, Range, Ranges};
use crate::regalloc::loop_depth;
use crate::tast::{Intrinsic, TProgram};
use std::collections::{BTreeMap, HashMap};

const SIGN: Operand = Operand::Imm(0x8000_0000);
const ZERO: Operand = Operand::Imm(0);
const ONE: Operand = Operand::Imm(1);

/// Duplicaciones seguidas a partir de las cuales compensa un bucle.
const MAX_DOUBLES: u32 = 8;
/// Sumas como máximo al multiplicar por una constante sin bucle.
const MAX_HORNER: u32 = 12;

/// Reparto de `dmem`: 256 palabras menos la ventana de E/S.
#[derive(Clone, Default)]
pub struct Dmem(Layout);

const IO_FIRST: u32 = *SOFT_IO.start() / 4;
const IO_END: u32 = (*SOFT_IO.end() + 1) / 4;
const DMEM_WORDS: u32 = 256;

impl Dmem {
    /// Dirección en bytes de `words` palabras seguidas durante `life`.
    pub fn alloc(&mut self, words: u32, life: (u64, u64)) -> Option<u32> {
        let mut place = |space| self.0.place(words, life, space);
        let at = place(0..IO_FIRST).or_else(|| place(IO_END..DMEM_WORDS))?;
        Some(4 * at)
    }
    pub fn used(&self) -> u32 {
        self.0.used()
    }
    pub fn free(&self) -> u32 {
        DMEM_WORDS - (IO_END - IO_FIRST) - self.used()
    }
}

/// Operación de división cuyo resultado ya se ha calculado junto a otra.
struct Pending {
    at: usize,
    value: Operand,
}

struct Legalizer<'a> {
    mips: bool,
    f: Func,
    cur: BlockId,
    line: u32,
    /// Lo que se sabe de los registros originales en este punto.
    s: Ranges,
    traps: BTreeMap<bool, BlockId>,
    globals: HashMap<GlobalId, u32>,
    slots: HashMap<SlotId, u32>,
    p: &'a TProgram,
    errors: Vec<Diagnostic>,
}

pub fn legalize(
    m: &Module,
    p: &TProgram,
    mips: bool,
    level: u8,
) -> Result<(Func, Dmem), Vec<Diagnostic>> {
    let src = &m.fns[m.main];
    let main_span = p.fns[p.main].span;
    let states = if level > 0 {
        ranges(src)
    } else {
        vec![Some(Ranges::default()); src.blocks.len()]
    };
    let mut dmem = Dmem::default();
    let mut slots = HashMap::new();
    let mut globals = HashMap::new();
    for i in src.insts() {
        let (at, words, life) = match i.inst.addr().map(|a| a.base) {
            Some(Base::Slot(s)) if !slots.contains_key(&s) => {
                let Slot { words, life, .. } = src.slots[s];
                (slots.entry(s).or_insert(0), words, life)
            }
            Some(Base::Global(g)) if !globals.contains_key(&g) => (
                globals.entry(g).or_insert(0),
                m.globals[g].words.len() as u32,
                FOREVER,
            ),
            _ => continue,
        };
        match dmem.alloc(words, life) {
            Some(a) => *at = a,
            None => return Err(vec![no_room(main_span)]),
        }
    }
    let empty = || Block {
        insts: Vec::new(),
        term: Term::Ret(None),
        term_line: 0,
    };
    let mut l = Legalizer {
        mips,
        f: Func {
            blocks: src.blocks.iter().map(|_| empty()).collect(),
            slots: Vec::new(),
            ..src.clone()
        },
        cur: 0,
        line: src.line,
        s: Ranges::default(),
        traps: BTreeMap::new(),
        globals,
        slots,
        p,
        errors: Vec::new(),
    };
    // No hay `.rodata`: las tablas constantes se escriben en `dmem` al empezar.
    let mut tables: Vec<(GlobalId, u32)> = l.globals.iter().map(|(g, a)| (*g, *a)).collect();
    tables.sort_unstable();
    for (g, at) in tables {
        l.line = m.globals[g].line;
        for (i, w) in m.globals[g].words.iter().enumerate() {
            match w {
                Word::Int(v) => l.emit(Inst::Store {
                    addr: Addr::new(Base::Abs, at + 4 * i as u32),
                    src: Operand::Imm(*v),
                }),
                Word::Str(_) => {
                    return Err(vec![no_strings(main_span)]);
                }
            }
        }
    }
    l.line = src.line;
    for (b, state) in states.into_iter().enumerate() {
        l.cur = b;
        let Some(state) = state else {
            l.end(Term::Trap(TrapKind::MemoryFault));
            continue;
        };
        l.s = state;
        l.block(&src.blocks[b]);
    }
    if l.errors.is_empty() {
        Ok((l.f, dmem))
    } else {
        Err(l.errors)
    }
}

fn no_room(span: crate::span::Span) -> Diagnostic {
    Diagnostic::error(
        "T0002",
        span,
        "los datos no caben en la memoria del soft-core",
    )
    .label(
        "`dmem` tiene 60 palabras antes de la ventana de E/S (0xF0-0xFF) y 192 después, \
         y cada array va en un solo tramo",
    )
    .hint("reduce los arrays o compila para RV32IM, que tiene 1 MiB de pila")
}

pub(super) fn no_strings(span: crate::span::Span) -> Diagnostic {
    Diagnostic::error(
        "T0006",
        span,
        "las cadenas solo están disponibles en RV32IM",
    )
    .label("no hay dónde guardar el texto")
    .hint(
        "los soft-cores cargan el programa en BRAM, sin sección `.rodata`, y solo pueden \
             mostrar números: usa `print_i32` o `print_hex`, o compila para RV32IM",
    )
}

impl Legalizer<'_> {
    // --- Construcción --------------------------------------------------------

    fn new_block(&mut self) -> BlockId {
        self.f.blocks.push(Block {
            insts: Vec::new(),
            term: Term::Ret(None),
            term_line: 0,
        });
        self.f.blocks.len() - 1
    }
    fn emit(&mut self, inst: Inst) {
        let line = self.line;
        self.f.blocks[self.cur].insts.push(Instr { inst, line });
    }
    fn end(&mut self, term: Term) {
        let b = &mut self.f.blocks[self.cur];
        b.term = term;
        b.term_line = self.line;
    }
    fn jump_to(&mut self, b: BlockId) {
        self.end(Term::Jump(b));
        self.cur = b;
    }
    fn copy(&mut self, dst: Reg, src: Operand) {
        self.emit(Inst::Copy { dst, src });
    }
    /// Copia a un registro nuevo que se puede modificar.
    fn var(&mut self, src: Operand) -> Reg {
        let r = self.f.new_reg();
        self.copy(r, src);
        r
    }
    fn op_to(&mut self, dst: Reg, op: Op, a: Operand, b: Operand) {
        // Los inmediatos, siempre a la derecha si se puede.
        let (a, b) = if op.commutes() && a.imm().is_some() {
            (b, a)
        } else {
            (a, b)
        };
        self.emit(Inst::Bin { op, dst, a, b });
    }
    fn op(&mut self, op: Op, a: Operand, b: Operand) -> Operand {
        let dst = self.f.new_reg();
        self.op_to(dst, op, a, b);
        Operand::Reg(dst)
    }
    fn trap(&mut self, division: bool) -> BlockId {
        if let Some(b) = self.traps.get(&division) {
            return *b;
        }
        let b = self.new_block();
        self.f.blocks[b].term = Term::Trap(if division {
            TrapKind::DivisionByZero
        } else {
            TrapKind::IndexOutOfBounds
        });
        self.traps.insert(division, b);
        b
    }

    // --- Comparaciones -------------------------------------------------------

    fn range(&self, o: Operand) -> Range {
        self.s.get(o)
    }

    /// Salta a `t` si `a c b`; si no, a `f`.
    fn branch(&mut self, c: Cond, a: Operand, b: Operand, t: BlockId, f: BlockId) {
        if let Some(v) = self.s.decide(c, a, b) {
            return self.end(Term::Jump(if v { t } else { f }));
        }
        let (x, y) = (self.range(a), self.range(b));
        match c {
            Cond::Ge => self.branch(Cond::Lt, a, b, f, t),
            Cond::GeU => self.branch(Cond::LtU, a, b, f, t),
            Cond::Eq | Cond::Ne => {
                let (a, b) = if a.imm().is_some() { (b, a) } else { (a, b) };
                self.end(Term::Br {
                    cond: c,
                    a,
                    b,
                    then: t,
                    els: f,
                });
            }
            // En el extremo del rango basta comprobar la igualdad: `i < 8` con `i <= 8`.
            Cond::Lt if y.value().is_some() && x.hi <= y.lo => self.branch(Cond::Ne, a, b, t, f),
            Cond::Lt if x.value().is_some() && y.lo >= x.hi => self.branch(Cond::Ne, a, b, t, f),
            Cond::Lt if self.mips => self.end(Term::Br {
                cond: c,
                a,
                b,
                then: t,
                els: f,
            }),
            Cond::Lt if self.s.sub_fits(a, b) => self.branch_less(a, b, t, f),
            Cond::Lt if y.non_negative() || x.non_negative() => {
                // Si quien puede ser negativo lo es, está decidido; si no, la resta cabe.
                let (unknown, negative) = if y.non_negative() { (a, t) } else { (b, f) };
                let rest = self.new_block();
                self.branch_negative(unknown, negative, rest);
                self.cur = rest;
                self.branch_less(a, b, t, f);
            }
            Cond::Lt | Cond::LtU if !self.mips && !(x.non_negative() && y.non_negative()) => {
                if c == Cond::LtU && (x.non_negative() || y.non_negative()) {
                    let (unknown, negative) = if y.non_negative() { (a, f) } else { (b, t) };
                    let rest = self.new_block();
                    self.branch_negative(unknown, negative, rest);
                    self.cur = rest;
                    return self.branch_less(a, b, t, f);
                }
                // Con signos distintos decide el signo; con signos iguales, la resta cabe.
                let (sa, sb) = (self.op(Op::And, a, SIGN), self.op(Op::And, b, SIGN));
                let (differ, same) = (self.new_block(), self.new_block());
                self.end(Term::Br {
                    cond: Cond::Ne,
                    a: sa,
                    b: sb,
                    then: differ,
                    els: same,
                });
                self.cur = differ;
                let decides = if c == Cond::Lt { sa } else { sb };
                self.end(Term::Br {
                    cond: Cond::Ne,
                    a: decides,
                    b: ZERO,
                    then: t,
                    els: f,
                });
                self.cur = same;
                self.branch_less(a, b, t, f);
            }
            Cond::Lt => self.branch_less(a, b, t, f),
            Cond::LtU if x.non_negative() && y.non_negative() => {
                self.branch(Cond::Lt, a, b, t, f);
            }
            Cond::LtU if y.non_negative() => {
                // `a <u b` ⇔ `a < b` y `a >= 0`: ambas pruebas valen lo mismo si no se cumple.
                let less = self.op(Op::Set(Cond::Lt), a, b);
                let negative = self.op(Op::Set(Cond::Lt), a, ZERO);
                self.end(Term::Br {
                    cond: Cond::Eq,
                    a: less,
                    b: negative,
                    then: f,
                    els: t,
                });
            }
            Cond::LtU => {
                let v = self.less_unsigned(a, b);
                self.end(Term::Br {
                    cond: Cond::Ne,
                    a: v,
                    b: ZERO,
                    then: t,
                    els: f,
                });
            }
        }
    }

    /// `a < b` cuando `a - b` no se desborda: lo dice el signo de la resta.
    fn branch_less(&mut self, a: Operand, b: Operand, t: BlockId, f: BlockId) {
        let d = match b {
            Operand::Imm(0) => a,
            _ => self.op(Op::Sub, a, b),
        };
        self.branch_negative(d, t, f);
    }

    fn branch_negative(&mut self, a: Operand, t: BlockId, f: BlockId) {
        let (cond, x) = if self.mips {
            (Cond::Lt, a)
        } else {
            (Cond::Ne, self.op(Op::And, a, SIGN))
        };
        self.end(Term::Br {
            cond,
            a: x,
            b: ZERO,
            then: t,
            els: f,
        });
    }

    /// `a <u b` como 0 o 1, solo con `SLT`: (a < b) − (a < 0) + (b < 0).
    fn less_unsigned(&mut self, a: Operand, b: Operand) -> Operand {
        let mut v = self.op(Op::Set(Cond::Lt), a, b);
        if !self.range(a).non_negative() {
            let na = self.op(Op::Set(Cond::Lt), a, ZERO);
            v = self.op(Op::Sub, v, na);
        }
        if !self.range(b).non_negative() {
            let nb = self.op(Op::Set(Cond::Lt), b, ZERO);
            v = self.op(Op::Add, v, nb);
        }
        v
    }

    fn set(&mut self, dst: Reg, c: Cond, a: Operand, b: Operand) {
        if let Some(v) = self.s.decide(c, a, b) {
            return self.copy(dst, Operand::Imm(v as u32));
        }
        if self.mips {
            match c {
                Cond::Lt => return self.op_to(dst, Op::Set(Cond::Lt), a, b),
                Cond::LtU => {
                    let v = self.less_unsigned(a, b);
                    return self.copy(dst, v);
                }
                Cond::Ge | Cond::GeU => {
                    let v = if c == Cond::Ge {
                        self.op(Op::Set(Cond::Lt), a, b)
                    } else {
                        self.less_unsigned(a, b)
                    };
                    return self.op_to(dst, Op::Sub, ONE, v);
                }
                Cond::Eq | Cond::Ne => {}
            }
        }
        let (t, f, end) = (self.new_block(), self.new_block(), self.new_block());
        self.branch(c, a, b, t, f);
        for (b, v) in [(t, 1), (f, 0)] {
            self.cur = b;
            self.copy(dst, Operand::Imm(v));
            self.end(Term::Jump(end));
        }
        self.cur = end;
    }

    // --- Aritmética ----------------------------------------------------------

    /// `r <<= n`.
    fn double(&mut self, r: Reg, n: u32) {
        let v = Operand::Reg(r);
        if n <= MAX_DOUBLES {
            for _ in 0..n {
                self.op_to(r, Op::Add, v, v);
            }
            return;
        }
        self.repeat(Operand::Imm(n), |l| l.op_to(r, Op::Add, v, v));
    }

    /// Repite `body` `n` veces, con `n > 0`.
    fn repeat(&mut self, n: Operand, body: impl FnOnce(&mut Self)) {
        let c = self.var(n);
        let (head, done) = (self.new_block(), self.new_block());
        self.jump_to(head);
        body(self);
        self.op_to(c, Op::Sub, Operand::Reg(c), ONE);
        self.end(Term::Br {
            cond: Cond::Ne,
            a: Operand::Reg(c),
            b: ZERO,
            then: head,
            els: done,
        });
        self.cur = done;
    }

    fn mul(&mut self, dst: Reg, a: Operand, b: Operand) {
        let (x, y) = match (a, b) {
            (Operand::Imm(_), _) => (b, a),
            // Las vueltas dependen de los bits del multiplicador: mejor uno no negativo.
            _ if self.range(a).non_negative()
                && (!self.range(b).non_negative() || self.range(a).hi < self.range(b).hi) =>
            {
                (b, a)
            }
            _ => (a, b),
        };
        if let Operand::Imm(k) = y {
            let cost = |k: u32| match k {
                0 | 1 => 0,
                _ => 31 - k.leading_zeros() + k.count_ones() - 1,
            };
            let negated = k.wrapping_neg();
            let (k, negate) = if cost(negated) + 1 < cost(k) {
                (negated, true)
            } else {
                (k, false)
            };
            if cost(k) <= MAX_HORNER || k.is_power_of_two() {
                let v = self.mul_const(x, k);
                return if negate {
                    self.op_to(dst, Op::Sub, ZERO, v);
                } else {
                    self.copy(dst, v);
                };
            }
        }
        // Suma `x·2^i` por cada bit `i` de `y`, hasta que no quedan bits.
        let r = self.var(ZERO);
        let (x, y, bit) = (self.var(x), self.var(y), self.var(ONE));
        let [r_, x_, y_, bit_] = [r, x, y, bit].map(Operand::Reg);
        let (head, add, next, done) = (
            self.new_block(),
            self.new_block(),
            self.new_block(),
            self.new_block(),
        );
        let test = |l: &mut Self| {
            l.end(Term::Br {
                cond: Cond::Ne,
                a: y_,
                b: ZERO,
                then: head,
                els: done,
            })
        };
        test(self);
        self.cur = head;
        let t = self.op(Op::And, y_, bit_);
        self.end(Term::Br {
            cond: Cond::Ne,
            a: t,
            b: ZERO,
            then: add,
            els: next,
        });
        self.cur = add;
        self.op_to(r, Op::Add, r_, x_);
        self.op_to(y, Op::Sub, y_, bit_);
        self.jump_to(next);
        self.op_to(x, Op::Add, x_, x_);
        self.op_to(bit, Op::Add, bit_, bit_);
        test(self);
        self.cur = done;
        self.copy(dst, r_);
    }

    /// `x * k` por el método de Horner, con `k > 0`.
    fn mul_const(&mut self, x: Operand, k: u32) -> Operand {
        if k == 0 {
            return ZERO;
        }
        let low = k.trailing_zeros();
        let odd = k >> low;
        let mut v = x;
        for i in (0..31 - odd.leading_zeros()).rev() {
            v = self.op(Op::Add, v, v);
            if odd >> i & 1 == 1 {
                v = self.op(Op::Add, v, x);
            }
        }
        if low > MAX_DOUBLES {
            let r = self.var(v);
            self.double(r, low);
            return Operand::Reg(r);
        }
        for _ in 0..low {
            v = self.op(Op::Add, v, v);
        }
        v
    }

    /// Los `n` bits altos de `x`, metidos por la derecha en `r`, con `n > 0`.
    fn take_top_bits(&mut self, r: Reg, x: Operand, n: Operand) {
        let x = self.var(x);
        let (r_, x_) = (Operand::Reg(r), Operand::Reg(x));
        self.repeat(n, |l| {
            l.op_to(r, Op::Add, r_, r_);
            l.add_sign(r, x_);
            l.op_to(x, Op::Add, x_, x_);
        });
    }

    /// `r += (x < 0)`.
    fn add_sign(&mut self, r: Reg, x: Operand) {
        if self.mips {
            let s = self.op(Op::Set(Cond::Lt), x, ZERO);
            return self.op_to(r, Op::Add, Operand::Reg(r), s);
        }
        let (one, next) = (self.new_block(), self.new_block());
        self.branch_negative(x, one, next);
        self.cur = one;
        self.op_to(r, Op::Add, Operand::Reg(r), ONE);
        self.jump_to(next);
    }

    fn shift(&mut self, dst: Reg, op: Op, x: Operand, n: Operand) {
        if op == Op::Shl {
            match n {
                Operand::Imm(n) => {
                    let r = self.var(x);
                    self.double(r, n & 31);
                    self.copy(dst, Operand::Reg(r));
                }
                _ => {
                    let c = self.op(Op::And, n, Operand::Imm(31));
                    let r = self.var(x);
                    let (go, done) = (self.new_block(), self.new_block());
                    self.end(Term::Br {
                        cond: Cond::Ne,
                        a: c,
                        b: ZERO,
                        then: go,
                        els: done,
                    });
                    self.cur = go;
                    let v = Operand::Reg(r);
                    self.repeat(c, |l| l.op_to(r, Op::Add, v, v));
                    self.jump_to(done);
                    self.copy(dst, v);
                }
            }
            return;
        }
        let arithmetic = op == Op::Sar && !self.range(x).non_negative();
        let count = match n {
            Operand::Imm(n) if n & 31 == 0 => return self.copy(dst, x),
            Operand::Imm(n) => Operand::Imm(32 - (n & 31)),
            _ => {
                let k = self.op(Op::And, n, Operand::Imm(31));
                self.op(Op::Sub, Operand::Imm(32), k)
            }
        };
        let r = self.var(ZERO);
        if arithmetic {
            // Los bits que entran por la izquierda son copias del signo.
            let (minus, next) = (self.new_block(), self.new_block());
            self.branch_negative(x, minus, next);
            self.cur = minus;
            self.copy(r, Operand::Imm(u32::MAX));
            self.jump_to(next);
        }
        self.take_top_bits(r, x, count);
        self.copy(dst, Operand::Reg(r));
    }

    /// `v = -v` si `x < 0`.
    fn negate_if(&mut self, v: Reg, x: Operand) {
        if self.range(x).non_negative() {
            return;
        }
        let (minus, next) = (self.new_block(), self.new_block());
        if self.range(x).hi < 0 {
            self.end(Term::Jump(minus));
        } else {
            self.branch_negative(x, minus, next);
        }
        self.cur = minus;
        self.op_to(v, Op::Sub, ZERO, Operand::Reg(v));
        self.jump_to(next);
    }

    /// Cociente y resto de `a / b`, con `b != 0` ya comprobado.
    fn div_rem(&mut self, a: Operand, b: Operand, signed: bool) -> (Operand, Operand) {
        // Los signos se consultan al final, cuando `a` y `b` podrían haberse reescrito.
        let (x, y) = (self.var(a), self.var(b));
        let (na, nb) = (self.range(a), self.range(b));
        if signed {
            self.negate_if(x, a);
            self.negate_if(y, b);
        }
        let magnitude = b.imm().map(|v| match signed {
            true => (v as i32).unsigned_abs(),
            false => v,
        });
        let (q, r) = match magnitude {
            Some(v) if v.is_power_of_two() => {
                let v_ = Operand::Reg(x);
                let r = self.op(Op::And, v_, Operand::Imm(v - 1));
                let q = self.f.new_reg();
                self.shift(q, Op::Shr, v_, Operand::Imm(v.trailing_zeros()));
                (q, self.var(r))
            }
            _ => {
                // Con un divisor pequeño, el resto parcial nunca llega al bit de signo.
                let small = nb.non_negative() && nb.hi <= 1 << 30
                    || magnitude.is_some_and(|v| v <= 1 << 30);
                self.divide(Operand::Reg(x), Operand::Reg(y), small)
            }
        };
        if signed {
            if !nb.non_negative() {
                self.negate_if(q, b);
            }
            if !na.non_negative() {
                self.negate_if(q, a);
                self.negate_if(r, a);
            }
        }
        (Operand::Reg(q), Operand::Reg(r))
    }

    /// División sin signo con restauración: un bit del cociente por vuelta.
    fn divide(&mut self, n: Operand, d: Operand, small: bool) -> (Reg, Reg) {
        let q = self.var(n);
        let r = self.var(ZERO);
        let (q_, r_) = (Operand::Reg(q), Operand::Reg(r));
        self.repeat(Operand::Imm(32), |l| {
            // El bit alto de `q` pasa a `r`; el del cociente entra por la derecha.
            l.op_to(r, Op::Add, r_, r_);
            l.add_sign(r, q_);
            l.op_to(q, Op::Add, q_, q_);
            let (sub, next) = (l.new_block(), l.new_block());
            if small {
                if l.mips {
                    l.branch(Cond::Lt, r_, d, next, sub);
                } else {
                    l.branch_less(r_, d, next, sub);
                }
            } else {
                l.branch(Cond::LtU, r_, d, next, sub);
            }
            l.cur = sub;
            l.op_to(r, Op::Sub, r_, d);
            l.op_to(q, Op::Add, q_, ONE);
            l.jump_to(next);
        });
        (q, r)
    }

    // --- Recorrido -----------------------------------------------------------

    fn address(&self, a: Addr) -> Addr {
        let at = match a.base {
            Base::Slot(s) => self.slots.get(&s),
            Base::Global(g) => self.globals.get(&g),
            _ => return a,
        };
        Addr::new(Base::Abs, at.copied().unwrap_or(0)).plus(a.off)
    }

    fn block(&mut self, b: &Block) {
        let mut pending: Vec<Pending> = Vec::new();
        for (i, x) in b.insts.iter().enumerate() {
            self.line = x.line;
            if let (Some(p), Some(dst)) = (pending.iter().find(|p| p.at == i), x.inst.def()) {
                let v = p.value;
                self.copy(dst, v);
            } else {
                self.inst(&x.inst, &b.insts[i + 1..], i, &mut pending);
            }
            self.s.step(&x.inst);
        }
        self.line = b.term_line;
        match b.term {
            Term::Br {
                cond,
                a,
                b,
                then,
                els,
            } => self.branch(cond, a, b, then, els),
            ref t => self.end(t.clone()),
        }
    }

    fn inst(&mut self, i: &Inst, rest: &[Instr], at: usize, pending: &mut Vec<Pending>) {
        match i {
            Inst::Bin { op, dst, a, b } => match *op {
                Op::Add | Op::Sub | Op::And | Op::Or => self.op_to(*dst, *op, *a, *b),
                Op::Xor => {
                    // a ^ b = (a | b) − (a & b)
                    match b {
                        Operand::Imm(u32::MAX) => self.op_to(*dst, Op::Sub, *b, *a),
                        Operand::Imm(1) if self.range(*a).lo >= 0 && self.range(*a).hi <= 1 => {
                            self.op_to(*dst, Op::Sub, ONE, *a);
                        }
                        _ => {
                            let (or, and) = (self.op(Op::Or, *a, *b), self.op(Op::And, *a, *b));
                            self.op_to(*dst, Op::Sub, or, and);
                        }
                    }
                }
                Op::Mul => self.mul(*dst, *a, *b),
                Op::Shl | Op::Shr | Op::Sar => self.shift(*dst, *op, *a, *b),
                Op::Set(c) => self.set(*dst, c, *a, *b),
                Op::Div | Op::DivU | Op::Rem | Op::RemU => {
                    let signed = matches!(op, Op::Div | Op::Rem);
                    let (q, r) = self.div_rem(*a, *b, signed);
                    let quotient = matches!(op, Op::Div | Op::DivU);
                    self.copy(*dst, if quotient { q } else { r });
                    // `x / 10` y `x % 10` salen de la misma división.
                    let partner = match op {
                        Op::Div => Op::Rem,
                        Op::Rem => Op::Div,
                        Op::DivU => Op::RemU,
                        _ => Op::DivU,
                    };
                    let changes = |o: &Operand, d: Option<Reg>| o.reg().is_some() && o.reg() == d;
                    let mut last = Some(*dst);
                    for (k, x) in rest.iter().enumerate() {
                        if changes(a, last) || changes(b, last) {
                            break;
                        }
                        last = x.inst.def();
                        let Inst::Bin {
                            op: o,
                            a: a2,
                            b: b2,
                            ..
                        } = &x.inst
                        else {
                            continue;
                        };
                        if *o == partner && a2 == a && b2 == b {
                            pending.push(Pending {
                                at: at + 1 + k,
                                value: if quotient { r } else { q },
                            });
                            break;
                        }
                    }
                }
            },
            Inst::Copy { .. } | Inst::Print { .. } => self.emit(i.clone()),
            Inst::Lea { dst, addr } => {
                let a = self.address(*addr);
                match a.base {
                    Base::Reg(r) => {
                        self.op_to(*dst, Op::Add, Operand::Reg(r), Operand::Imm(a.off));
                    }
                    _ => self.copy(*dst, Operand::Imm(a.off)),
                }
            }
            Inst::Load { dst, addr } => {
                let addr = self.address(*addr);
                self.emit(Inst::Load { dst: *dst, addr });
            }
            Inst::Store { addr, src } => {
                let addr = self.address(*addr);
                self.emit(Inst::Store { addr, src: *src });
            }
            Inst::Bounds { idx, len } => {
                let (bad, ok) = (self.trap(false), self.new_block());
                self.branch(Cond::LtU, *idx, Operand::Imm(*len), ok, bad);
                self.cur = ok;
            }
            Inst::NonZero { src } => {
                let (bad, ok) = (self.trap(true), self.new_block());
                self.branch(Cond::Ne, *src, ZERO, ok, bad);
                self.cur = ok;
            }
            Inst::MmioRead { addr, .. } => {
                if self.port(*addr, Intrinsic::MmioRead) {
                    self.emit(i.clone());
                }
            }
            Inst::MmioWrite { addr, .. } => {
                if self.port(*addr, Intrinsic::MmioWrite) {
                    self.emit(i.clone());
                }
            }
            Inst::Str { .. } | Inst::PrintStr { .. } => {
                let span = self.p.intrinsic_on_line(Intrinsic::PrintStr, self.line);
                self.errors.push(no_strings(span));
            }
            // `soft::generate` ya ha comprobado que no quedan.
            Inst::Call { .. } => {}
        }
    }

    /// Comprueba la dirección de un puerto.
    fn port(&mut self, addr: Operand, what: Intrinsic) -> bool {
        let span = self.p.intrinsic_on_line(what, self.line);
        let d = match addr {
            Operand::Imm(v) => {
                let write = what == Intrinsic::MmioWrite;
                match check_address(Platform::SoftCore, v, write) {
                    Ok(()) => return true,
                    Err(why) => {
                        let title = format!("la dirección 0x{v:08x} no existe en los soft-cores");
                        let hint = match check_address(Platform::Soc, v, write) {
                            Ok(()) => "la pantalla, los LED y el resto del SoC requieren RV32IM".into(),
                            Err(why) => format!("cambiar de destino no basta: {why}"),
                        };
                        Diagnostic::error("T0003", span, title)
                            .label(why)
                            .hint(hint)
                    }
                }
            }
            Operand::Reg(_) => Diagnostic::error(
                "T0003",
                span,
                "la dirección de E/S debe ser constante en los soft-cores",
            )
            .label("se calcula al ejecutar")
            .hint("usa una `const` (con -O1 o -O2 también sirve una variable que no cambia) o compila para RV32IM"),
        };
        self.errors.push(d);
        false
    }
}

// --- Constantes ----------------------------------------------------------------

/// Dónde puede codificarse un inmediato.
#[derive(Clone, Copy, PartialEq)]
enum Use {
    /// Segundo operando de una suma o resta.
    AddSub,
    /// Segundo operando de `&`, `|` o `CMP`.
    Logic,
    /// Origen de una copia: se construye en el propio destino.
    Move,
    /// Tiene que estar en un registro.
    Register,
}

/// ¿Puede ir `v` dentro de la instrucción? El cero siempre está en un registro.
fn encodable(v: u32, how: Use, mips: bool) -> bool {
    let s = v as i32;
    v == 0
        || match how {
            Use::AddSub if mips => (-32767..=32767).contains(&s),
            Use::AddSub => (-255..=255).contains(&s),
            Use::Logic => !mips && v <= 255,
            Use::Move => small(v, mips),
            Use::Register => false,
        }
}

/// Visita los inmediatos de una instrucción con su contexto.
fn immediates(i: &mut Inst, f: &mut dyn FnMut(&mut Operand, Use)) {
    match i {
        Inst::Bin { op, a, b, .. } => {
            f(a, Use::Register);
            f(
                b,
                match op {
                    Op::Add | Op::Sub => Use::AddSub,
                    Op::And | Op::Or => Use::Logic,
                    _ => Use::Register,
                },
            );
        }
        Inst::Copy { src, .. } => f(src, Use::Move),
        // Las direcciones de E/S van en el desplazamiento.
        Inst::MmioRead { .. } => {}
        Inst::MmioWrite { src, .. } => f(src, Use::Register),
        _ => i.operands_mut(|o| f(o, Use::Register)),
    }
}

/// Lleva a la entrada las constantes que no caben en las instrucciones, si compensa.
pub fn hoist_constants(f: &mut Func, mips: bool, level: u8) {
    let depth = loop_depth(f);
    let mut uses: BTreeMap<u32, (u32, bool)> = BTreeMap::new();
    for (b, block) in f.blocks.iter_mut().enumerate() {
        let mut note = |o: &mut Operand, how: Use| {
            if let Operand::Imm(v) = o {
                if !encodable(*v, how, mips) {
                    let u = uses.entry(*v).or_default();
                    u.0 += 1;
                    u.1 |= depth[b] > 0;
                }
            }
        };
        for x in &mut block.insts {
            immediates(&mut x.inst, &mut note);
        }
        term_immediates(&mut block.term, &mut note);
    }
    let chosen = uses
        .into_iter()
        .filter(|(v, (n, in_loop))| !small(*v, mips) || level > 0 && (*n > 1 || *in_loop));
    let regs: Vec<(u32, Reg)> = chosen.map(|(v, _)| (v, f.new_reg())).collect();
    if regs.is_empty() {
        return;
    }
    for block in &mut f.blocks {
        let mut replace = |o: &mut Operand, how: Use| {
            if let Operand::Imm(v) = o {
                if !encodable(*v, how, mips) {
                    if let Ok(k) = regs.binary_search_by_key(v, |r| r.0) {
                        *o = Operand::Reg(regs[k].1);
                    }
                }
            }
        };
        for x in &mut block.insts {
            immediates(&mut x.inst, &mut replace);
        }
        term_immediates(&mut block.term, &mut replace);
    }
    // Un bloque nuevo delante de la entrada, que podría ser la cabecera de un bucle.
    let line = f.line;
    let mut insts = Vec::new();
    let mut plans = Plans::default();
    for (v, r) in regs {
        for step in plans.plan(v, mips) {
            let twice = Operand::Reg(r);
            let inst = match step {
                Step::Set(k) => Inst::Copy {
                    dst: r,
                    src: Operand::Imm(k as u32),
                },
                Step::Add(k) => add_to(r, Operand::Imm(k as u32)),
                Step::Double => add_to(r, twice),
            };
            insts.push(Instr { inst, line });
        }
    }
    for x in &mut f.blocks {
        x.term.map_succs(|t| t + 1);
    }
    let entry = Block {
        insts,
        term: Term::Jump(1),
        term_line: line,
    };
    f.blocks.insert(0, entry);
}

fn add_to(r: Reg, b: Operand) -> Inst {
    Inst::Bin {
        op: Op::Add,
        dst: r,
        a: Operand::Reg(r),
        b,
    }
}

fn term_immediates(t: &mut Term, f: &mut dyn FnMut(&mut Operand, Use)) {
    match t {
        Term::Br { a, b, .. } => {
            f(a, Use::Register);
            f(b, Use::Logic);
        }
        Term::Ret(Some(v)) => f(v, Use::Move),
        _ => {}
    }
}
