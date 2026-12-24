//! Mini-ARM32: `ADD SUB AND ORR MOV CMP LDR STR B BEQ BNE`, con inmediatos de 0 a 255.

use super::constants::Step;
use super::ins;
use super::soft::{block_label, Code, Fix, Homes};
use crate::devices::{PrintKind, TrapKind, SOFT_OUTPUT};
use crate::ir::*;

pub const NAMES: [&str; 16] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "sp", "lr",
    "pc",
];
pub const POOL: [u8; 11] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0];
/// Siempre vale cero: base de la memoria estática y origen de las negaciones.
const RZ: u8 = 11;
/// Auxiliares que no se asignan.
const R12: u8 = 12;
const LR: u8 = 14;

const AND: u32 = 0;
const SUB: u32 = 2;
const ADD: u32 = 4;
const CMP: u32 = 10;
const ORR: u32 = 12;
const MOV: u32 = 13;

const ALWAYS: u32 = 14;
const EQ: u32 = 0;
const NE: u32 = 1;

/// Segundo operando de una instrucción de proceso de datos.
#[derive(Clone, Copy, PartialEq)]
enum Op2 {
    Reg(u8),
    Imm(u8),
}

struct Emit<'a> {
    c: Code,
    h: &'a Homes,
}

pub(super) fn emit(f: &Func, h: &Homes) -> Code {
    // Solo se reserva la instrucción que pone `r11` a cero si hace falta.
    let mut e = Emit {
        c: Code::default(),
        h,
    };
    e.body(f);
    if e.c.used >> RZ & 1 == 0 {
        return e.c;
    }
    let mut e = Emit {
        c: Code::default(),
        h,
    };
    e.c.label("main");
    e.c.line = f.line;
    e.dp(MOV, RZ, 0, Op2::Imm(0));
    e.body(f);
    e.c
}

impl Emit<'_> {
    fn body(&mut self, f: &Func) {
        if self.c.words.is_empty() {
            self.c.label("main");
        }
        for (i, b) in f.blocks.iter().enumerate() {
            if i > 0 {
                self.c.label(&block_label(i));
            }
            for x in &b.insts {
                self.c.line = x.line;
                self.inst(&x.inst);
            }
            self.c.line = b.term_line;
            self.term(&b.term, i + 1, f);
        }
    }

    fn r(&mut self, r: u8) -> &'static str {
        self.c.used |= 1 << r;
        NAMES[r as usize & 15]
    }

    fn dp(&mut self, op: u32, d: u8, n: u8, o: Op2) {
        let name = match op {
            AND => "AND",
            SUB => "SUB",
            ADD => "ADD",
            CMP => "CMP",
            ORR => "ORR",
            _ => "MOV",
        };
        let (bits, text) = match o {
            Op2::Reg(m) => (m as u32, self.r(m).to_owned()),
            Op2::Imm(v) => (1 << 25 | v as u32, format!("#{v}")),
        };
        let flags = (op == CMP) as u32;
        let word =
            ALWAYS << 28 | bits | op << 21 | flags << 20 | (n as u32) << 16 | (d as u32) << 12;
        let text = match op {
            CMP => {
                let n = self.r(n);
                ins(name, format_args!("{n}, {text}"))
            }
            MOV => {
                let d = self.r(d);
                ins(name, format_args!("{d}, {text}"))
            }
            _ => {
                let (d, n) = (self.r(d), self.r(n));
                ins(name, format_args!("{d}, {n}, {text}"))
            }
        };
        self.c.op(word, text);
    }

    fn mem(&mut self, load: bool, t: u8, base: u8, off: i32) {
        let name = if load { "LDR" } else { "STR" };
        let up = (off >= 0) as u32;
        let word = ALWAYS << 28
            | 0b0101 << 24
            | up << 23
            | (load as u32) << 20
            | (base as u32) << 16
            | (t as u32) << 12
            | off.unsigned_abs() & 0xFFF;
        let (t, base) = (self.r(t), self.r(base));
        let text = if off == 0 {
            ins(name, format_args!("{t}, [{base}]"))
        } else {
            ins(name, format_args!("{t}, [{base}, #{off}]"))
        };
        self.c.op(word, text);
    }

    fn b(&mut self, cond: u32, to: &str) {
        let name = match cond {
            EQ => "BEQ",
            NE => "BNE",
            _ => "B",
        };
        let text = ins(name, format_args!("{to}"));
        self.c.jump(cond << 28 | 0b1010 << 24, text, Fix::Arm24, to);
    }

    /// Suma un inmediato de -255 a 255.
    fn add_imm(&mut self, d: u8, n: u8, k: i32) {
        let op = if k < 0 { SUB } else { ADD };
        self.dp(op, d, n, Op2::Imm(k.unsigned_abs() as u8));
    }

    fn li(&mut self, d: u8, v: u32) {
        for step in self.c.plans.plan(v, false) {
            match step {
                Step::Set(k) if k < 0 => self.add_imm(d, RZ, k),
                Step::Set(k) => self.dp(MOV, d, 0, Op2::Imm(k as u8)),
                Step::Add(k) => self.add_imm(d, d, k),
                Step::Double => self.dp(ADD, d, d, Op2::Reg(d)),
            }
        }
    }

    fn get(&mut self, o: Operand, tmp: u8) -> u8 {
        match o {
            Operand::Imm(0) => RZ,
            Operand::Imm(v) => {
                self.li(tmp, v);
                tmp
            }
            Operand::Reg(r) => match self.h.get(r) {
                Ok(p) => p,
                Err(addr) => {
                    self.mem(true, tmp, RZ, addr as i32);
                    tmp
                }
            },
        }
    }

    fn op2(&mut self, o: Operand, tmp: u8) -> Op2 {
        match o {
            Operand::Imm(v) if v <= 255 => Op2::Imm(v as u8),
            o => Op2::Reg(self.get(o, tmp)),
        }
    }

    fn dst(&self, r: Reg) -> u8 {
        self.h.get(r).unwrap_or(R12)
    }

    fn put(&mut self, r: Reg) {
        if let Err(addr) = self.h.get(r) {
            self.mem(false, R12, RZ, addr as i32);
        }
    }

    fn address(&mut self, a: Addr) -> (u8, i32) {
        let base = match a.base {
            Base::Reg(r) => self.get(Operand::Reg(r), LR),
            _ => RZ,
        };
        let off = a.off as i32;
        if (-4095..=4095).contains(&off) {
            return (base, off);
        }
        // No ocurre con direcciones de `dmem`; se resuelve sumando por tramos.
        let mut left = off;
        let mut from = base;
        while left != 0 {
            let step = left.clamp(-255, 255);
            self.add_imm(LR, from, step);
            from = LR;
            left -= step;
            if self.c.words.len() > 1 << 16 {
                break;
            }
        }
        (LR, 0)
    }

    fn copy_to(&mut self, d: u8, src: Operand) {
        match src {
            Operand::Imm(v) => self.li(d, v),
            r => {
                let s = self.get(r, d);
                if s != d {
                    self.dp(MOV, d, 0, Op2::Reg(s));
                }
            }
        }
    }

    fn inst(&mut self, i: &Inst) {
        match i {
            Inst::Copy { dst, src } => {
                if let (Err(addr), Operand::Reg(s)) = (self.h.get(*dst), *src) {
                    let s = self.get(Operand::Reg(s), R12);
                    return self.mem(false, s, RZ, addr as i32);
                }
                let d = self.dst(*dst);
                self.copy_to(d, *src);
                self.put(*dst);
            }
            Inst::Bin { op, dst, a, b } => {
                let d = self.dst(*dst);
                let mut code = match op {
                    Op::Add => ADD,
                    Op::Sub => SUB,
                    Op::And => AND,
                    _ => ORR,
                };
                let mut b = *b;
                // Sumar un negativo es restar su opuesto.
                if let (ADD | SUB, Operand::Imm(v)) = (code, b) {
                    if (-255..0).contains(&(v as i32)) {
                        code = if code == ADD { SUB } else { ADD };
                        b = Operand::Imm(v.wrapping_neg());
                    }
                }
                let x = self.get(*a, R12);
                let y = self.op2(b, LR);
                self.dp(code, d, x, y);
                self.put(*dst);
            }
            Inst::Load { dst, addr } => {
                let d = self.dst(*dst);
                let (base, off) = self.address(*addr);
                self.mem(true, d, base, off);
                self.put(*dst);
            }
            Inst::Store { addr, src } => {
                let s = self.get(*src, R12);
                let (base, off) = self.address(*addr);
                self.mem(false, s, base, off);
            }
            Inst::Print { kind, src } => {
                let s = self.get(*src, R12);
                self.mem(false, s, RZ, SOFT_OUTPUT as i32);
                self.c.tag(*kind);
            }
            Inst::MmioWrite { addr, src } => {
                let s = self.get(*src, R12);
                self.mem(false, s, RZ, addr.imm().unwrap_or(SOFT_OUTPUT) as i32);
                self.c.tag(PrintKind::Raw);
            }
            Inst::MmioRead { dst, addr } => {
                let d = self.dst(*dst);
                self.mem(true, d, RZ, addr.imm().unwrap_or(0) as i32);
                self.put(*dst);
            }
            // La legalización no deja ninguna otra.
            _ => {}
        }
    }

    fn term(&mut self, t: &Term, next: BlockId, f: &Func) {
        match t {
            Term::Jump(t) if *t == next => {}
            Term::Jump(t) => self.b(ALWAYS, &block_label(*t)),
            Term::Br {
                cond,
                a,
                b,
                then,
                els,
            } => {
                let x = self.get(*a, R12);
                let y = self.op2(*b, LR);
                self.dp(CMP, 0, x, y);
                let (yes, no) = if *cond == Cond::Eq {
                    (EQ, NE)
                } else {
                    (NE, EQ)
                };
                if *then == next {
                    self.b(no, &block_label(*els));
                } else {
                    self.b(yes, &block_label(*then));
                    if *els != next {
                        self.b(ALWAYS, &block_label(*els));
                    }
                }
            }
            Term::Ret(v) => {
                if let Some(v) = v {
                    self.copy_to(0, *v);
                }
                let label = format!("fin{}", if next == f.blocks.len() { 0 } else { next });
                self.c.label(&label);
                self.b(ALWAYS, &label);
            }
            Term::Trap(k) => self.trap(*k),
        }
    }

    fn trap(&mut self, k: TrapKind) {
        let name = match k {
            TrapKind::DivisionByZero => "panic_division",
            TrapKind::IndexOutOfBounds => "panic_indice",
            _ => "panic_interno",
        };
        if !self.c.has_label(name) {
            self.c.label(name);
        }
        self.b(ALWAYS, name);
    }
}
