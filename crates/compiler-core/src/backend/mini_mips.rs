//! Mini-MIPS32: `ADD SUB AND OR SLT ADDI LW SW BEQ J`, sin retardos ni pila.

use super::constants::Step;
use super::ins;
use super::soft::{block_label, Code, Fix, Homes};
use crate::devices::{PrintKind, TrapKind, SOFT_OUTPUT};
use crate::ir::*;

pub const NAMES: [&str; 32] = [
    "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5", "t6",
    "t7", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1", "gp", "sp", "fp",
    "ra",
];
pub const POOL: [u8; 24] = [
    8, 9, 10, 11, 12, 13, 14, 15, 24, 25, 16, 17, 18, 19, 20, 21, 22, 23, 4, 5, 6, 7, 3, 2,
];
const V0: u8 = 2;
/// Auxiliares que no se asignan.
const AT: u8 = 1;
const K0: u8 = 26;
const K1: u8 = 27;

const ADD: u32 = 0x20;
const SUB: u32 = 0x22;
const AND: u32 = 0x24;
const OR: u32 = 0x25;
const SLT: u32 = 0x2A;

struct Emit<'a> {
    c: Code,
    h: &'a Homes,
}

pub(super) fn emit(f: &Func, h: &Homes) -> Code {
    let mut e = Emit {
        c: Code::default(),
        h,
    };
    e.c.label("main");
    for (i, b) in f.blocks.iter().enumerate() {
        if i > 0 {
            e.c.label(&block_label(i));
        }
        for x in &b.insts {
            e.c.line = x.line;
            e.inst(&x.inst);
        }
        e.c.line = b.term_line;
        e.term(&b.term, i + 1, f);
    }
    e.c
}

impl Emit<'_> {
    fn r(&mut self, r: u8) -> &'static str {
        self.c.used |= 1 << r;
        NAMES[r as usize & 31]
    }

    fn rrr(&mut self, funct: u32, d: u8, s: u8, t: u8) {
        let name = match funct {
            ADD => "add",
            SUB => "sub",
            AND => "and",
            OR => "or",
            _ => "slt",
        };
        let word = (s as u32) << 21 | (t as u32) << 16 | (d as u32) << 11 | funct;
        let (d, s, t) = (self.r(d), self.r(s), self.r(t));
        self.c.op(word, ins(name, format_args!("${d}, ${s}, ${t}")));
    }

    fn addi(&mut self, d: u8, s: u8, v: i32) {
        let word = 0x08 << 26 | (s as u32) << 21 | (d as u32) << 16 | v as u32 & 0xFFFF;
        let (d, s) = (self.r(d), self.r(s));
        self.c
            .op(word, ins("addi", format_args!("${d}, ${s}, {v}")));
    }

    fn mem(&mut self, load: bool, t: u8, base: u8, off: i32) {
        let (op, name) = if load { (0x23, "lw") } else { (0x2B, "sw") };
        let word = op << 26 | (base as u32) << 21 | (t as u32) << 16 | off as u32 & 0xFFFF;
        let (t, base) = (self.r(t), self.r(base));
        self.c
            .op(word, ins(name, format_args!("${t}, {off}(${base})")));
    }

    fn beq(&mut self, a: u8, b: u8, to: &str) {
        let word = 0x04 << 26 | (a as u32) << 21 | (b as u32) << 16;
        let (a, b) = (self.r(a), self.r(b));
        let text = ins("beq", format_args!("${a}, ${b}, {to}"));
        self.c.jump(word, text, Fix::Mips16, to);
    }

    fn j(&mut self, to: &str) {
        let text = ins("j", format_args!("{to}"));
        self.c.jump(0x02 << 26, text, Fix::Mips26, to);
    }

    fn li(&mut self, d: u8, v: u32) {
        for step in self.c.plans.plan(v, true) {
            match step {
                Step::Set(k) => self.addi(d, 0, k),
                Step::Add(k) => self.addi(d, d, k),
                Step::Double => self.rrr(ADD, d, d, d),
            }
        }
    }

    fn get(&mut self, o: Operand, tmp: u8) -> u8 {
        match o {
            Operand::Imm(0) => 0,
            Operand::Imm(v) => {
                self.li(tmp, v);
                tmp
            }
            Operand::Reg(r) => match self.h.get(r) {
                Ok(p) => p,
                Err(addr) => {
                    self.mem(true, tmp, 0, addr as i32);
                    tmp
                }
            },
        }
    }

    fn dst(&self, r: Reg) -> u8 {
        self.h.get(r).unwrap_or(K0)
    }

    fn put(&mut self, r: Reg) {
        if let Err(addr) = self.h.get(r) {
            self.mem(false, K0, 0, addr as i32);
        }
    }

    fn address(&mut self, a: Addr) -> (u8, i32) {
        let base = match a.base {
            Base::Reg(r) => self.get(Operand::Reg(r), K1),
            _ => 0,
        };
        let off = a.off as i32;
        if (-32768..=32767).contains(&off) {
            return (base, off);
        }
        self.li(AT, a.off);
        self.rrr(ADD, K1, AT, base);
        (K1, 0)
    }

    fn copy_to(&mut self, d: u8, src: Operand) {
        match src {
            Operand::Imm(v) => self.li(d, v),
            r => {
                let s = self.get(r, d);
                if s != d {
                    self.rrr(ADD, d, s, 0);
                }
            }
        }
    }

    fn inst(&mut self, i: &Inst) {
        match i {
            Inst::Copy { dst, src } => {
                // De registro a memoria basta una escritura.
                if let (Err(addr), Operand::Reg(s)) = (self.h.get(*dst), *src) {
                    let s = self.get(Operand::Reg(s), K0);
                    return self.mem(false, s, 0, addr as i32);
                }
                let d = self.dst(*dst);
                self.copy_to(d, *src);
                self.put(*dst);
            }
            Inst::Bin { op, dst, a, b } => {
                let d = self.dst(*dst);
                let fits = |v: i32| (-32768..=32767).contains(&v);
                match (op, b) {
                    (Op::Add, Operand::Imm(v)) if fits(*v as i32) => {
                        let a = self.get(*a, K0);
                        self.addi(d, a, *v as i32);
                    }
                    (Op::Sub, Operand::Imm(v)) if fits((*v as i32).wrapping_neg()) => {
                        let a = self.get(*a, K0);
                        self.addi(d, a, (*v as i32).wrapping_neg());
                    }
                    _ => {
                        let funct = match op {
                            Op::Add => ADD,
                            Op::Sub => SUB,
                            Op::And => AND,
                            Op::Or => OR,
                            _ => SLT,
                        };
                        let x = self.get(*a, K0);
                        let y = self.get(*b, K1);
                        self.rrr(funct, d, x, y);
                    }
                }
                self.put(*dst);
            }
            Inst::Load { dst, addr } => {
                let d = self.dst(*dst);
                let (base, off) = self.address(*addr);
                self.mem(true, d, base, off);
                self.put(*dst);
            }
            Inst::Store { addr, src } => {
                let s = self.get(*src, K0);
                let (base, off) = self.address(*addr);
                self.mem(false, s, base, off);
            }
            Inst::Print { kind, src } => {
                let s = self.get(*src, K0);
                self.mem(false, s, 0, SOFT_OUTPUT as i32);
                self.c.tag(*kind);
            }
            Inst::MmioWrite { addr, src } => {
                let s = self.get(*src, K0);
                self.mem(false, s, 0, addr.imm().unwrap_or(SOFT_OUTPUT) as i32);
                self.c.tag(PrintKind::Raw);
            }
            Inst::MmioRead { dst, addr } => {
                let d = self.dst(*dst);
                self.mem(true, d, 0, addr.imm().unwrap_or(0) as i32);
                self.put(*dst);
            }
            // La legalización no deja ninguna otra.
            _ => {}
        }
    }

    fn term(&mut self, t: &Term, next: BlockId, f: &Func) {
        match t {
            Term::Jump(t) if *t == next => {}
            Term::Jump(t) => self.j(&block_label(*t)),
            Term::Br {
                cond,
                a,
                b,
                then,
                els,
            } => {
                // `beq` salta si la condición es la contraria a `Ne` o a `Lt`.
                let (x, y, equal, other) = match cond {
                    Cond::Lt | Cond::Ge | Cond::LtU | Cond::GeU => {
                        let x = self.get(*a, K0);
                        let y = self.get(*b, K1);
                        self.rrr(SLT, AT, x, y);
                        if *cond == Cond::Lt {
                            (AT, 0, *els, *then)
                        } else {
                            (AT, 0, *then, *els)
                        }
                    }
                    _ => {
                        let x = self.get(*a, K0);
                        let y = self.get(*b, K1);
                        if *cond == Cond::Eq {
                            (x, y, *then, *els)
                        } else {
                            (x, y, *els, *then)
                        }
                    }
                };
                self.beq(x, y, &block_label(equal));
                if other != next {
                    self.j(&block_label(other));
                }
            }
            Term::Ret(v) => {
                if let Some(v) = v {
                    self.copy_to(V0, *v);
                }
                // El único `ret` es el de `main`: el procesador se detiene saltando a sí mismo.
                let label = format!("fin{}", if next == f.blocks.len() { 0 } else { next });
                self.c.label(&label);
                self.j(&label);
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
        self.j(name);
    }
}
