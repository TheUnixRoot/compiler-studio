//! RV32IM con el ABI estándar, para `rv32-studio`, RARS o GNU `as`.

use super::{ins, Asm, CodeStats, CompiledOutput, TargetArch};
use crate::devices::{check_address, panic_text, Platform, PrintKind, TrapKind};
use crate::diag::Diagnostic;
use crate::ir::*;
use crate::regalloc::{allocate, parallel_moves, Allocation, Loc, Request};
use crate::tast::{Intrinsic, TProgram};
use std::collections::{BTreeSet, HashSet};

const NAMES: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4",
    "a5", "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4",
    "t5", "t6",
];
const ZERO: u8 = 0;
const RA: u8 = 1;
const SP: u8 = 2;
const A0: u8 = 10;
const A7: u8 = 17;
/// Auxiliares que nunca se asignan: para derrames, inmediatos y direcciones largas.
const T4: u8 = 29;
const T5: u8 = 30;
const T6: u8 = 31;
/// Primero los temporales; luego los de argumentos y, al final, los que hay que preservar.
const POOL: [u8; 23] = [
    5, 6, 7, 28, 16, 15, 14, 13, 12, 11, 10, 8, 9, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
];
/// `s0`–`s11`.
const SAVED: u64 = 0b11 << 8 | 0x3FF << 18;
const CALLER_SAVED: u64 = !SAVED & 0xFFFF_FFFF;

/// Alcance de los saltos condicionales, con margen.
const SHORT_RANGE: u32 = 900;

pub fn generate(m: &Module, p: &TProgram) -> Result<CompiledOutput, Vec<Diagnostic>> {
    let diagnostics = warnings(m, p);
    let mut out = emit(m, false);
    if out.0.lines.iter().map(|l| l.words).sum::<u32>() > SHORT_RANGE {
        out = emit(m, true);
    }
    let (asm, mut stats) = out;
    stats.instructions = asm.lines.iter().map(|l| l.words).sum();
    const TEXT_MAX: u32 = 256 * 1024 / 4;
    if stats.instructions > TEXT_MAX {
        let span = p.fns[p.main].span;
        return Err(vec![Diagnostic::error(
            "T0004",
            span,
            "el programa no cabe en la memoria de código de rv32-studio",
        )
        .label(format!(
            "ocupa {} instrucciones y el máximo son {TEXT_MAX}",
            stats.instructions
        ))]);
    }
    Ok(CompiledOutput {
        target: TargetArch::Rv32im,
        lines: asm.lines,
        words: None,
        stats,
        returns: m.fns[m.main].returns,
        diagnostics,
    })
}

/// Avisos sobre direcciones constantes que el SoC no tiene.
fn warnings(m: &Module, p: &TProgram) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for i in m.fns.iter().flat_map(|f| f.insts()) {
        let (addr, write, what) = match i.inst {
            Inst::MmioRead { addr, .. } => (addr, false, Intrinsic::MmioRead),
            Inst::MmioWrite { addr, .. } => (addr, true, Intrinsic::MmioWrite),
            _ => continue,
        };
        let Operand::Imm(v) = addr else { continue };
        if let Err(why) = check_address(Platform::Soc, v, write) {
            let span = p.intrinsic_on_line(what, i.line);
            let title = format!("dirección MMIO 0x{v:08x} no válida en rv32-studio");
            out.push(Diagnostic::warning("T0003", span, title).label(why));
        }
    }
    out
}

/// Nombre de etiqueta que no choca con registros, mnemónicos ni etiquetas propias.
fn label_names(m: &Module) -> Vec<String> {
    let mut used: HashSet<String> = ["_start", "panic_indice", "panic_division"]
        .map(str::to_owned)
        .into();
    m.fns
        .iter()
        .enumerate()
        .map(|(i, f)| {
            if i == m.main {
                return "main".to_owned();
            }
            let plain = f
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
            let base = if plain { &*f.name } else { "f" };
            // Un guion bajo final nunca aparece en registros ni instrucciones.
            let mut name = format!("fn_{base}");
            let mut n = 1;
            while !used.insert(name.clone()) {
                n += 1;
                name = format!("fn_{base}_{n}");
            }
            name
        })
        .collect()
}

fn emit(m: &Module, far: bool) -> (Asm, CodeStats) {
    let mut asm = Asm::default();
    let names = label_names(m);
    let mut stats = CodeStats::default();
    let mut traps = BTreeSet::new();
    let mut used = 0u64;
    asm.comment("# compiler-studio · Mini-Rust → RV32IM");
    asm.comment("    .text");
    asm.comment("    .globl main");
    asm.comment("_start:");
    asm.op(2, 0, ins("call", format_args!("main")));
    if !m.fns[m.main].returns {
        asm.op(1, 0, ins("li", format_args!("a0, 0")));
    }
    asm.op(1, 0, ins("li", format_args!("a7, 10")));
    asm.op(1, 0, "ecall".into());
    for (i, f) in m.fns.iter().enumerate() {
        let mut cx = FnEmit::new(f, &names, i, far);
        cx.function();
        asm.lines.append(&mut cx.asm.lines);
        traps.append(&mut cx.traps);
        used |= cx.alloc.used | cx.scratch;
        stats.stack_bytes = stats.stack_bytes.max(cx.frame);
    }
    for (label, kind) in [
        ("panic_indice", TrapKind::IndexOutOfBounds),
        ("panic_division", TrapKind::DivisionByZero),
    ] {
        if !traps.contains(label) {
            continue;
        }
        asm.comment("");
        asm.label(label, 0);
        asm.op(2, 0, ins("la", format_args!("a0, {label}_msg")));
        asm.op(1, 0, ins("li", format_args!("a7, 4")));
        asm.op(1, 0, "ecall".into());
        asm.op(1, 0, ins("li", format_args!("a0, 101")));
        asm.op(1, 0, ins("li", format_args!("a7, 93")));
        asm.op(1, 0, "ecall".into());
        stats.rodata_bytes += panic_text(kind).len() as u32 + 1;
    }
    rodata(m, &mut asm, &traps, &mut stats);
    let names = (0..32).filter(|r| used >> r & 1 == 1 && *r != ZERO as usize);
    stats.register_names = names.map(|r| NAMES[r].to_owned()).collect();
    stats.registers = stats.register_names.len() as u32;
    (asm, stats)
}

fn rodata(m: &Module, asm: &mut Asm, traps: &BTreeSet<&'static str>, stats: &mut CodeStats) {
    // Solo lo que el código menciona.
    let mut strs = BTreeSet::new();
    let mut globals = BTreeSet::new();
    for i in m.fns.iter().flat_map(|f| f.insts()) {
        if let Inst::Str { id, .. } = i.inst {
            strs.insert(id);
        }
        if let Some(Addr {
            base: Base::Global(g),
            ..
        }) = i.inst.addr()
        {
            globals.insert(*g);
        }
    }
    for g in &globals {
        for w in &m.globals[*g].words {
            if let Word::Str(id) = w {
                strs.insert(*id);
            }
        }
    }
    if strs.is_empty() && globals.is_empty() && traps.is_empty() {
        return;
    }
    asm.comment("");
    asm.comment("    .section .rodata");
    if !globals.is_empty() {
        asm.comment("    .align  2");
    }
    for g in globals {
        let global = &m.globals[g];
        let title = format!("const_{g}:                      # {}", global.name);
        asm.data(global.line, &title);
        stats.rodata_bytes += 4 * global.words.len() as u32;
        for chunk in global.words.chunks(8) {
            let words: Vec<String> = chunk
                .iter()
                .map(|w| match w {
                    Word::Int(v) => (*v as i32).to_string(),
                    Word::Str(id) => format!("str_{id}"),
                })
                .collect();
            asm.data(global.line, &format!("    .word   {}", words.join(", ")));
        }
    }
    for s in strs {
        let text = &m.strs[s];
        stats.rodata_bytes += text.len() as u32 + 1;
        asm.comment(&format!("str_{s}:"));
        asm.comment(&format!("    .asciz  \"{}\"", escape(text)));
    }
    for (label, kind) in [
        ("panic_indice", TrapKind::IndexOutOfBounds),
        ("panic_division", TrapKind::DivisionByZero),
    ] {
        if traps.contains(label) {
            asm.comment(&format!("{label}_msg:"));
            asm.comment(&format!("    .asciz  \"{}\"", escape(&panic_text(kind))));
        }
    }
}

/// Cadena para `.asciz`: los caracteres de control van en octal.
fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\0'..='\x1f' | '\x7f' => out.push_str(&format!("\\{:03o}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

struct FnEmit<'a> {
    f: &'a Func,
    names: &'a [String],
    id: usize,
    /// Usar saltos de largo alcance.
    far: bool,
    alloc: Allocation,
    asm: Asm,
    /// Bytes del marco y dónde empieza cada zona, desde `sp`.
    frame: u32,
    spill_at: u32,
    slot_at: Vec<u32>,
    saves: Vec<(u8, u32)>,
    traps: BTreeSet<&'static str>,
    scratch: u64,
    line: u32,
    fresh: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Place {
    Loc(Loc),
    Imm(u32),
    /// Argumento en la pila: palabra desde `sp`.
    Out(u32),
}

fn fits12(v: u32) -> bool {
    (-2048..=2047).contains(&(v as i32))
}

fn li_words(v: u32) -> u32 {
    if fits12(v) || v & 0xFFF == 0 {
        1
    } else {
        2
    }
}

fn clobbers(i: &Inst) -> u64 {
    match i {
        Inst::Call { .. } => CALLER_SAVED,
        // El código de servicio va en `a7`, que no se asigna.
        Inst::Print { .. } | Inst::PrintStr { .. } => 1 << A0,
        _ => 0,
    }
}

impl<'a> FnEmit<'a> {
    fn new(f: &'a Func, names: &'a [String], id: usize, far: bool) -> Self {
        let mut hints: Vec<(Reg, u8)> = Vec::new();
        for (i, p) in f.params.iter().take(8).enumerate() {
            hints.push((*p, A0 + i as u8));
        }
        let mut calls = false;
        let mut out_args = 0;
        for b in &f.blocks {
            for i in &b.insts {
                match &i.inst {
                    Inst::Call { dst, args, .. } => {
                        calls = true;
                        out_args = out_args.max(args.len().saturating_sub(8) as u32);
                        for (k, a) in args.iter().take(8).enumerate() {
                            hints.extend(a.reg().map(|r| (r, A0 + k as u8)));
                        }
                        hints.extend(dst.map(|d| (d, A0)));
                    }
                    Inst::Print { src, .. } | Inst::PrintStr { src } => {
                        hints.extend(src.reg().map(|r| (r, A0)));
                    }
                    _ => {}
                }
            }
            if let Term::Ret(Some(Operand::Reg(r))) = b.term {
                hints.push((r, A0));
            }
        }
        let alloc = allocate(&Request {
            f,
            pool: &POOL,
            clobbers: &clobbers,
            hints: &hints,
        });
        // De abajo arriba: argumentos salientes, derrames, variables y registros preservados.
        let spill_at = 4 * out_args;
        let mut at = spill_at + 4 * alloc.spills;
        let used: HashSet<SlotId> = f
            .insts()
            .filter_map(|i| match i.inst.addr()?.base {
                Base::Slot(s) => Some(s),
                _ => None,
            })
            .collect();
        let mut slot_at = Vec::new();
        for (i, s) in f.slots.iter().enumerate() {
            slot_at.push(at);
            if used.contains(&i) {
                at += 4 * s.words;
            }
        }
        let mut saves = Vec::new();
        for r in (0..32u8).filter(|r| (alloc.used & SAVED) >> r & 1 == 1) {
            saves.push((r, at));
            at += 4;
        }
        if calls {
            saves.push((RA, at));
            at += 4;
        }
        FnEmit {
            f,
            names,
            id,
            far,
            alloc,
            asm: Asm::default(),
            frame: at.next_multiple_of(16),
            spill_at,
            slot_at,
            saves,
            traps: BTreeSet::new(),
            scratch: 0,
            line: f.line,
            fresh: 0,
        }
    }

    // --- Emisión -------------------------------------------------------------

    fn i(&mut self, name: &str, args: std::fmt::Arguments) {
        self.asm.op(1, self.line, ins(name, args));
    }

    fn mark(&mut self, r: u8) -> &'static str {
        self.scratch |= 1 << r;
        NAMES[r as usize & 31]
    }

    fn rrr(&mut self, name: &str, d: u8, a: u8, b: u8) {
        let (d, a, b) = (self.mark(d), self.mark(a), self.mark(b));
        self.i(name, format_args!("{d}, {a}, {b}"));
    }

    fn rri(&mut self, name: &str, d: u8, a: u8, imm: i32) {
        let (d, a) = (self.mark(d), self.mark(a));
        self.i(name, format_args!("{d}, {a}, {imm}"));
    }

    fn mv(&mut self, d: u8, s: u8) {
        if d != s {
            let (d, s) = (self.mark(d), self.mark(s));
            self.i("mv", format_args!("{d}, {s}"));
        }
    }

    fn li(&mut self, d: u8, v: u32) {
        let name = self.mark(d);
        let text = if v >= 0x4000_0000 && v as i32 > 0 {
            format!("{name}, 0x{v:08x}")
        } else {
            format!("{name}, {}", v as i32)
        };
        self.asm
            .op(li_words(v), self.line, ins("li", format_args!("{text}")));
    }

    fn mem(&mut self, name: &str, r: u8, base: u8, off: i32) {
        let (r, base) = (self.mark(r), self.mark(base));
        self.i(name, format_args!("{r}, {off}({base})"));
    }

    /// `lw`/`sw` con cualquier desplazamiento; usa `tmp` si no cabe en 12 bits.
    fn access(&mut self, name: &str, r: u8, base: u8, off: u32, tmp: u8) {
        if fits12(off) {
            return self.mem(name, r, base, off as i32);
        }
        let hi = off.wrapping_add(0x800) & !0xFFF;
        self.li(tmp, hi);
        self.rrr("add", tmp, tmp, base);
        self.mem(name, r, tmp, off.wrapping_sub(hi) as i32);
    }

    fn add_const(&mut self, d: u8, a: u8, v: u32, tmp: u8) {
        if v == 0 {
            self.mv(d, a);
        } else if fits12(v) {
            self.rri("addi", d, a, v as i32);
        } else {
            self.li(tmp, v);
            self.rrr("add", d, a, tmp);
        }
    }

    fn loc(&self, r: Reg) -> Loc {
        self.alloc.loc[r as usize]
    }

    /// Registro físico con el valor de `o`, cargándolo en `tmp` si hace falta.
    fn get(&mut self, o: Operand, tmp: u8) -> u8 {
        match o {
            Operand::Imm(0) => ZERO,
            Operand::Imm(v) => {
                self.li(tmp, v);
                tmp
            }
            Operand::Reg(r) => match self.loc(r) {
                Loc::Phys(p) => p,
                Loc::Spill(k) => {
                    self.access("lw", tmp, SP, self.spill_at + 4 * k, tmp);
                    tmp
                }
                Loc::None => ZERO,
            },
        }
    }

    /// Registro donde calcular `r`; si está derramado hay que llamar luego a `put`.
    fn dst(&self, r: Reg, tmp: u8) -> u8 {
        match self.loc(r) {
            Loc::Phys(p) => p,
            _ => tmp,
        }
    }

    fn put(&mut self, r: Reg, from: u8) {
        match self.loc(r) {
            Loc::Phys(p) => self.mv(p, from),
            Loc::Spill(k) => self.access("sw", from, SP, self.spill_at + 4 * k, T6),
            Loc::None => {}
        }
    }

    /// Base y desplazamiento de una dirección.
    fn address(&mut self, a: Addr, tmp: u8) -> (u8, u32) {
        match a.base {
            Base::Reg(r) => (self.get(Operand::Reg(r), tmp), a.off),
            Base::Slot(s) => (SP, self.slot_at[s].wrapping_add(a.off)),
            Base::Global(g) => {
                self.la(tmp, &format!("const_{g}"));
                (tmp, a.off)
            }
            Base::Abs => (ZERO, a.off),
        }
    }

    fn la(&mut self, d: u8, label: &str) {
        let d = self.mark(d);
        self.asm
            .op(2, self.line, ins("la", format_args!("{d}, {label}")));
    }

    fn move_places(&mut self, moves: &[(Place, Place)]) {
        let scratch = Place::Loc(Loc::Phys(T5));
        for (d, s) in parallel_moves(moves, scratch) {
            let to = match d {
                Place::Loc(Loc::Phys(p)) => p,
                _ => T4,
            };
            let from = match s {
                Place::Loc(Loc::Phys(p)) => p,
                Place::Loc(Loc::Spill(k)) => {
                    let off = self.spill_at + 4 * k;
                    self.access("lw", to, SP, off, to);
                    to
                }
                Place::Imm(0) if to == T4 => ZERO,
                Place::Imm(v) => {
                    self.li(to, v);
                    to
                }
                // Argumento recibido en la pila de quien llama.
                Place::Out(k) => {
                    self.access("lw", to, SP, self.frame + 4 * k, to);
                    to
                }
                Place::Loc(Loc::None) => ZERO,
            };
            match d {
                Place::Loc(Loc::Phys(p)) => self.mv(p, from),
                Place::Loc(Loc::Spill(k)) => {
                    let off = self.spill_at + 4 * k;
                    self.access("sw", from, SP, off, T6);
                }
                Place::Out(k) => self.access("sw", from, SP, 4 * k, T6),
                _ => {}
            }
        }
    }

    fn place(&self, o: Operand) -> Place {
        match o {
            Operand::Reg(r) => Place::Loc(self.loc(r)),
            Operand::Imm(v) => Place::Imm(v),
        }
    }

    // --- Función -------------------------------------------------------------

    fn block_label(&self, b: BlockId) -> String {
        format!(".L{}_{b}", self.id)
    }

    fn function(&mut self) {
        let f = self.f;
        self.asm.comment("");
        let name = self.names[self.id].clone();
        self.asm.label(&name, f.line);
        if self.frame > 0 {
            let down = self.frame.wrapping_neg();
            self.add_const(SP, SP, down, T6);
            for (r, off) in self.saves.clone() {
                self.access("sw", r, SP, off, T6);
            }
        }
        let moves: Vec<(Place, Place)> = f
            .params
            .iter()
            .enumerate()
            .filter(|(_, p)| self.loc(**p) != Loc::None)
            .map(|(i, p)| {
                let from = match i {
                    0..=7 => Place::Loc(Loc::Phys(A0 + i as u8)),
                    _ => Place::Out(i as u32 - 8),
                };
                (Place::Loc(self.loc(*p)), from)
            })
            .collect();
        // Los de la pila no participan en ciclos y van al final: su destino puede ser un `aN`.
        let (regs, stack): (Vec<_>, Vec<_>) = moves
            .into_iter()
            .partition(|(_, s)| matches!(s, Place::Loc(_)));
        self.move_places(&regs);
        self.move_places(&stack);

        let mut target = vec![false; f.blocks.len()];
        for (i, b) in f.blocks.iter().enumerate() {
            match b.term {
                Term::Jump(t) => target[t] |= t != i + 1,
                Term::Br { then, els, .. } => {
                    target[then] |= then != i + 1;
                    target[els] |= els != i + 1;
                }
                _ => {}
            }
        }
        let rets = |b: &Block| matches!(b.term, Term::Ret(_));
        let shared = self.frame > 0 && f.blocks.iter().filter(|b| rets(b)).count() > 1;
        for (i, b) in f.blocks.iter().enumerate() {
            if target[i] {
                let label = self.block_label(i);
                self.asm.label(&label, 0);
            }
            for x in &b.insts {
                self.line = x.line;
                self.inst(&x.inst);
            }
            self.line = b.term_line;
            self.term(&b.term, i + 1, shared);
        }
        if shared {
            let label = format!(".L{}_fin", self.id);
            self.asm.label(&label, 0);
            self.epilogue();
        }
    }

    fn epilogue(&mut self) {
        for (r, off) in self.saves.clone() {
            self.access("lw", r, SP, off, T6);
        }
        self.add_const(SP, SP, self.frame, T6);
        self.asm.op(1, self.line, "ret".into());
    }

    fn inst(&mut self, i: &Inst) {
        match i {
            Inst::Copy { dst, src } => match *src {
                Operand::Imm(v) => {
                    let d = self.dst(*dst, T5);
                    self.li(d, v);
                    self.put(*dst, d);
                }
                Operand::Reg(_) => {
                    let d = self.dst(*dst, T5);
                    let s = self.get(*src, d);
                    self.put(*dst, s);
                }
            },
            Inst::Bin { op, dst, a, b } => self.bin(*op, *dst, *a, *b),
            Inst::Lea { dst, addr } => {
                let d = self.dst(*dst, T5);
                let (base, off) = self.address(*addr, d);
                self.add_const(d, base, off, T6);
                self.put(*dst, d);
            }
            Inst::Str { dst, id } => {
                let d = self.dst(*dst, T5);
                self.la(d, &format!("str_{id}"));
                self.put(*dst, d);
            }
            Inst::Load { dst, addr } => {
                let d = self.dst(*dst, T5);
                let (base, off) = self.address(*addr, T6);
                self.access("lw", d, base, off, T4);
                self.put(*dst, d);
            }
            Inst::Store { addr, src } => {
                let s = self.get(*src, T5);
                let (base, off) = self.address(*addr, T6);
                self.access("sw", s, base, off, T4);
            }
            Inst::Call { dst, f, args } => {
                let moves: Vec<(Place, Place)> = args
                    .iter()
                    .enumerate()
                    .map(|(i, a)| {
                        let to = match i {
                            0..=7 => Place::Loc(Loc::Phys(A0 + i as u8)),
                            _ => Place::Out(i as u32 - 8),
                        };
                        (to, self.place(*a))
                    })
                    .collect();
                // Primero la pila, mientras todos los orígenes siguen intactos.
                let (regs, stack): (Vec<_>, Vec<_>) = moves
                    .into_iter()
                    .partition(|(d, _)| matches!(d, Place::Loc(_)));
                self.move_places(&stack);
                self.move_places(&regs);
                let name = self.names[*f].clone();
                self.asm
                    .op(2, self.line, ins("call", format_args!("{name}")));
                if let Some(d) = dst {
                    self.put(*d, A0);
                }
            }
            Inst::Print { kind, src } => {
                let service = match kind {
                    PrintKind::Int | PrintKind::Raw => 1,
                    PrintKind::Char => 11,
                    PrintKind::Hex => 34,
                };
                self.ecall(*src, service);
            }
            Inst::PrintStr { src } => self.ecall(*src, 4),
            Inst::MmioRead { dst, addr } => {
                let d = self.dst(*dst, T5);
                let (base, off) = self.mmio(*addr);
                self.mem("lw", d, base, off);
                self.tag_mmio();
                self.put(*dst, d);
            }
            Inst::MmioWrite { addr, src } => {
                let s = self.get(*src, T5);
                let (base, off) = self.mmio(*addr);
                self.mem("sw", s, base, off);
                self.tag_mmio();
            }
            Inst::Bounds { idx, len } => {
                let i = self.get(*idx, T5);
                self.li(T6, *len);
                self.traps.insert("panic_indice");
                self.branch(Cond::GeU, i, T6, "panic_indice");
            }
            Inst::NonZero { src } => {
                let s = self.get(*src, T5);
                self.traps.insert("panic_division");
                self.branch(Cond::Eq, s, ZERO, "panic_division");
            }
        }
    }

    fn mmio(&mut self, addr: Operand) -> (u8, i32) {
        match addr {
            Operand::Imm(v) => {
                let hi = v.wrapping_add(0x800) & !0xFFF;
                if hi == 0 {
                    return (ZERO, v as i32);
                }
                self.li(T6, hi);
                (T6, v.wrapping_sub(hi) as i32)
            }
            r => (self.get(r, T6), 0),
        }
    }

    fn tag_mmio(&mut self) {
        if let Some(l) = self.asm.lines.last_mut() {
            l.mmio = true;
        }
    }

    fn ecall(&mut self, arg: Operand, service: u32) {
        let s = match arg {
            Operand::Imm(v) => {
                self.li(A0, v);
                A0
            }
            r => self.get(r, A0),
        };
        self.mv(A0, s);
        self.li(A7, service);
        self.asm.op(1, self.line, "ecall".into());
    }

    fn bin(&mut self, op: Op, dst: Reg, a: Operand, b: Operand) {
        let d = self.dst(dst, T5);
        let imm = b.imm().map(|v| v as i32);
        let small = imm.filter(|v| (-2048..=2047).contains(v));
        // Formas con inmediato.
        let direct = match op {
            Op::Add => small.map(|v| ("addi", v)),
            Op::Sub => imm
                .filter(|v| (-2047..=2048).contains(v))
                .map(|v| ("addi", -v)),
            Op::And => small.map(|v| ("andi", v)),
            Op::Or => small.map(|v| ("ori", v)),
            Op::Xor => small.map(|v| ("xori", v)),
            Op::Shl => imm.map(|v| ("slli", v & 31)),
            Op::Shr => imm.map(|v| ("srli", v & 31)),
            Op::Sar => imm.map(|v| ("srai", v & 31)),
            Op::Set(Cond::Lt) => small.map(|v| ("slti", v)),
            Op::Set(Cond::LtU) => small.map(|v| ("sltiu", v)),
            _ => None,
        };
        if let Some((name, v)) = direct {
            let a = self.get(a, T5);
            self.rri(name, d, a, v);
            return self.put(dst, d);
        }
        if let Op::Set(c) = op {
            self.set(c, d, a, b);
            return self.put(dst, d);
        }
        let name = match op {
            Op::Add => "add",
            Op::Sub => "sub",
            Op::Mul => "mul",
            Op::Div => "div",
            Op::DivU => "divu",
            Op::Rem => "rem",
            Op::RemU => "remu",
            Op::And => "and",
            Op::Or => "or",
            Op::Xor => "xor",
            Op::Shl => "sll",
            Op::Shr => "srl",
            Op::Sar | Op::Set(_) => "sra",
        };
        let x = self.get(a, T5);
        let y = self.get(b, T6);
        self.rrr(name, d, x, y);
        self.put(dst, d);
    }

    fn set(&mut self, c: Cond, d: u8, a: Operand, b: Operand) {
        match c {
            Cond::Eq | Cond::Ne => {
                let x = self.get(a, T5);
                let diff = match b {
                    Operand::Imm(0) => x,
                    Operand::Imm(v) if fits12(v) => {
                        self.rri("xori", d, x, v as i32);
                        d
                    }
                    _ => {
                        let y = self.get(b, T6);
                        self.rrr("xor", d, x, y);
                        d
                    }
                };
                if c == Cond::Eq {
                    self.rri("sltiu", d, diff, 1);
                } else {
                    self.rrr("sltu", d, ZERO, diff);
                }
            }
            _ => {
                let name = if matches!(c, Cond::Lt | Cond::Ge) {
                    "slt"
                } else {
                    "sltu"
                };
                let x = self.get(a, T5);
                match b.imm() {
                    Some(v) if fits12(v) => {
                        let name = if name == "slt" { "slti" } else { "sltiu" };
                        self.rri(name, d, x, v as i32);
                    }
                    _ => {
                        let y = self.get(b, T6);
                        self.rrr(name, d, x, y);
                    }
                }
                if matches!(c, Cond::Ge | Cond::GeU) {
                    self.rri("xori", d, d, 1);
                }
            }
        }
    }

    fn branch(&mut self, c: Cond, a: u8, b: u8, to: &str) {
        let c = if self.far { c.negate() } else { c };
        let name = match c {
            Cond::Eq => "beq",
            Cond::Ne => "bne",
            Cond::Lt => "blt",
            Cond::Ge => "bge",
            Cond::LtU => "bltu",
            Cond::GeU => "bgeu",
        };
        let (x, y) = (self.mark(a), self.mark(b));
        if self.far {
            // El alcance de un salto condicional es de ±4 KiB.
            let skip = format!(".L{}_s{}", self.id, self.fresh);
            self.fresh += 1;
            self.i(name, format_args!("{x}, {y}, {skip}"));
            self.i("j", format_args!("{to}"));
            self.asm.label(&skip, 0);
        } else {
            self.i(name, format_args!("{x}, {y}, {to}"));
        }
    }

    fn term(&mut self, t: &Term, next: BlockId, shared: bool) {
        match t {
            Term::Jump(t) => {
                if *t != next {
                    let label = self.block_label(*t);
                    self.i("j", format_args!("{label}"));
                }
            }
            Term::Br {
                cond,
                a,
                b,
                then,
                els,
            } => {
                let x = self.get(*a, T5);
                let y = self.get(*b, T6);
                let (then_l, els_l) = (self.block_label(*then), self.block_label(*els));
                if *then == next {
                    self.branch(cond.negate(), x, y, &els_l);
                } else {
                    self.branch(*cond, x, y, &then_l);
                    if *els != next {
                        self.i("j", format_args!("{els_l}"));
                    }
                }
            }
            Term::Ret(v) => {
                if let Some(v) = v {
                    let s = match *v {
                        Operand::Imm(v) => {
                            self.li(A0, v);
                            A0
                        }
                        r => self.get(r, A0),
                    };
                    self.mv(A0, s);
                }
                if !shared {
                    self.epilogue();
                } else if next < self.f.blocks.len() {
                    let id = self.id;
                    self.i("j", format_args!(".L{id}_fin"));
                }
            }
            Term::Trap(k) => {
                let label = match k {
                    TrapKind::DivisionByZero => "panic_division",
                    _ => "panic_indice",
                };
                self.traps.insert(label);
                self.i("j", format_args!("{label}"));
            }
        }
    }
}
