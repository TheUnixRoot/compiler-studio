//! Emuladores de los tres destinos.
//!
//! Ejecutan lo que el compilador emite de verdad: el de RV32 ensambla el texto y los de los
//! *soft-cores* decodifican las palabras que se cargarían en BRAM. Cualquier instrucción fuera del
//! repertorio permitido es un error.

use crate::backend::{AsmLine, CompiledOutput, TargetArch};
use crate::devices::{Devices, Outcome, Platform, PrintKind, Trap, TrapKind, SOFT_IO, SOFT_OUTPUT};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// Estado final de un procesador.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Machine {
    pub registers: Vec<(String, u32)>,
    pub pc: u32,
}

pub struct RunResult {
    pub outcome: Outcome,
    pub machine: Machine,
}

/// Ejecuta un programa compilado con un máximo de `max_cycles` ciclos (uno por instrucción).
pub fn run(out: &CompiledOutput, max_cycles: u64) -> RunResult {
    run_until(out, max_cycles, &AtomicBool::new(false))
}

/// Como `run`, pero se detiene con `TimeLimit` poco después de que `stop` valga `true`.
pub fn run_until(out: &CompiledOutput, max_cycles: u64, stop: &AtomicBool) -> RunResult {
    let r = match out.target {
        TargetArch::Rv32im => Rv32Vm::new(&out.lines).map(|vm| vm.run(max_cycles, stop)),
        TargetArch::MiniMips => MiniMipsVm::new(out).map(|vm| vm.run(max_cycles, stop)),
        TargetArch::MiniArm => MiniArmVm::new(out).map(|vm| vm.run(max_cycles, stop)),
    };
    let mut r = r.unwrap_or_else(|message| RunResult {
        outcome: Outcome {
            ret: 0,
            trap: Some(Trap {
                message,
                ..Trap::new(TrapKind::IllegalInstruction)
            }),
            steps: 0,
            devices: Devices::new(out.target.platform()),
        },
        machine: Machine::default(),
    });
    if !out.returns {
        r.outcome.ret = 0;
    }
    r
}

/// Cada cuántos ciclos se mira si hay que parar.
const CHECK_EVERY: u64 = 4096;

struct Limits<'a> {
    max: u64,
    stop: &'a AtomicBool,
    next_check: u64,
}

impl<'a> Limits<'a> {
    fn new(max: u64, stop: &'a AtomicBool) -> Self {
        Limits {
            max,
            stop,
            next_check: 0,
        }
    }

    /// ¿Hay que parar antes de ejecutar la siguiente instrucción?
    fn reached(&mut self, cycles: u64) -> Option<Trap> {
        if cycles >= self.max {
            return Some(Trap::new(TrapKind::StepLimit));
        }
        if cycles >= self.next_check {
            self.next_check = cycles + CHECK_EVERY;
            if self.stop.load(Ordering::Relaxed) {
                return Some(Trap::new(TrapKind::TimeLimit));
            }
        }
        None
    }
}

// --- RV32IM --------------------------------------------------------------------

const TEXT: u32 = 0x0040_0000;
const DATA: u32 = 0x1000_0000;
const STACK_TOP: u32 = 0x8000_0000;
const STACK_SIZE: u32 = 1 << 20;
const RV_NAMES: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4",
    "a5", "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4",
    "t5", "t6",
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Alu {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Sll,
    Srl,
    Sra,
    Slt,
    Sltu,
    Mul,
    Div,
    Divu,
    Rem,
    Remu,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Rv {
    Reg(Alu, u8, u8, u8),
    Imm(Alu, u8, u8, u32),
    /// `rd = valor`; dos palabras si no cabe en una.
    Li(u8, u32),
    Lw(u8, u8, i32),
    Sw(u8, u8, i32),
    /// Condición como función de la ALU y si salta cuando vale cero.
    Branch(Test, u8, u8, u32),
    Jal(u8, u32),
    Ret,
    Ecall,
    /// Segunda palabra de una pseudoinstrucción.
    Skip,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Test {
    Eq,
    Ne,
    Lt,
    Ge,
    Ltu,
    Geu,
}

pub struct Rv32Vm {
    code: Vec<Rv>,
    /// Línea del fuente y si es un acceso MMIO, por palabra.
    info: Vec<(u32, bool)>,
    entry: u32,
    data: Vec<u8>,
    regs: [u32; 32],
    pc: u32,
    stack: Vec<u8>,
    dev: Devices,
    /// Dirección del mensaje de la rutina de división por cero, si el programa la lleva.
    division_msg: Option<u32>,
    /// Última cadena impresa.
    printed: u32,
}

type Parse<T> = Result<T, String>;

fn rv_reg(s: &str) -> Parse<u8> {
    let i = RV_NAMES.iter().position(|n| *n == s);
    i.map(|i| i as u8)
        .ok_or_else(|| format!("registro desconocido: {s}"))
}

fn rv_num(s: &str) -> Parse<i64> {
    let (neg, digits) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s),
    };
    let v = match digits.strip_prefix("0x") {
        Some(h) => i64::from_str_radix(h, 16),
        None => digits.parse(),
    };
    let v = v.map_err(|_| format!("número no válido: {s}"))?;
    Ok(if neg { -v } else { v })
}

fn in_range(v: i64, lo: i64, hi: i64) -> Parse<i64> {
    if (lo..=hi).contains(&v) {
        Ok(v)
    } else {
        Err(format!("inmediato {v} fuera de [{lo}, {hi}]"))
    }
}

/// `off(reg)`
fn rv_mem(s: &str) -> Parse<(i32, u8)> {
    let bad = || format!("operando de memoria no válido: {s}");
    let (off, rest) = s.split_once('(').ok_or_else(bad)?;
    let reg = rest.strip_suffix(')').ok_or_else(bad)?;
    Ok((in_range(rv_num(off)?, -2048, 2047)? as i32, rv_reg(reg)?))
}

/// Texto sin comentario; las almohadillas entre comillas no cuentan.
fn strip_comment(s: &str) -> &str {
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '#' if !quoted => return s[..i].trim(),
            _ => {}
        }
    }
    s.trim()
}

fn unescape(s: &str) -> Parse<Vec<u8>> {
    let mut out = Vec::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            let mut b = [0; 4];
            out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            continue;
        }
        out.push(match it.next() {
            Some('n') => b'\n',
            Some('t') => b'\t',
            Some(c @ ('"' | '\\')) => c as u8,
            Some(c @ '0'..='7') => {
                let digits: String = [c].into_iter().chain(it.by_ref().take(2)).collect();
                u8::from_str_radix(&digits, 8).map_err(|_| format!("octal: {digits}"))?
            }
            c => return Err(format!("escape desconocido: {c:?}")),
        });
    }
    Ok(out)
}

impl Rv32Vm {
    /// Ensambla el texto emitido por el *backend*.
    pub fn new(lines: &[AsmLine]) -> Parse<Self> {
        let mut labels: HashMap<&str, u32> = HashMap::new();
        let (mut text, mut data) = (TEXT, DATA);
        let mut in_data = false;
        // Primera pasada: direcciones.
        for l in lines {
            let mut s = strip_comment(&l.text);
            if let Some((name, rest)) = s.split_once(':') {
                if !name.contains(['"', ' ']) {
                    if labels
                        .insert(name, if in_data { data } else { text })
                        .is_some()
                    {
                        return Err(format!("etiqueta repetida: {name}"));
                    }
                    s = rest.trim();
                }
            }
            if let Some(d) = s.strip_prefix('.') {
                let (name, args) = d.split_once(char::is_whitespace).unwrap_or((d, ""));
                match name {
                    "text" => in_data = false,
                    "section" => in_data = args.trim() == ".rodata",
                    "globl" => {}
                    "align" => data = data.next_multiple_of(1 << rv_num(args.trim())?.min(8)),
                    "word" => data += 4 * args.split(',').count() as u32,
                    "asciz" => data += unescape(quoted(args)?)?.len() as u32 + 1,
                    _ => return Err(format!("directiva no soportada: .{name}")),
                }
            } else if !s.is_empty() {
                text += 4 * l.words;
            }
        }
        let mut vm = Rv32Vm {
            code: Vec::new(),
            info: Vec::new(),
            entry: labels.get("_start").copied().unwrap_or(TEXT),
            data: vec![0; (data - DATA) as usize],
            regs: [0; 32],
            pc: 0,
            stack: vec![0; STACK_SIZE as usize],
            dev: Devices::new(Platform::Soc),
            division_msg: labels.get("panic_division_msg").copied(),
            printed: 0,
        };
        // Segunda pasada: instrucciones y datos.
        let mut at = 0usize;
        for l in lines {
            let mut s = strip_comment(&l.text);
            if let Some((name, rest)) = s.split_once(':') {
                if !name.contains(['"', ' ']) {
                    s = rest.trim();
                }
            }
            if s.is_empty() {
                continue;
            }
            let (name, args) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
            let args = args.trim();
            match name {
                ".align" => at = at.next_multiple_of(1 << rv_num(args)?.min(8)),
                ".word" => {
                    for w in args.split(',') {
                        let w = w.trim();
                        let v = match labels.get(w) {
                            Some(a) => *a,
                            None => rv_num(w)? as u32,
                        };
                        vm.data[at..at + 4].copy_from_slice(&v.to_le_bytes());
                        at += 4;
                    }
                }
                ".asciz" => {
                    let bytes = unescape(quoted(args)?)?;
                    vm.data[at..at + bytes.len()].copy_from_slice(&bytes);
                    at += bytes.len() + 1;
                }
                _ if name.starts_with('.') => {}
                _ => {
                    let pc = TEXT + 4 * vm.code.len() as u32;
                    let ops: Vec<&str> = match args {
                        "" => Vec::new(),
                        a => a.split(',').map(str::trim).collect(),
                    };
                    let i = rv_parse(name, &ops, &labels, pc)
                        .map_err(|e| format!("`{}`: {e}", l.text.trim()))?;
                    let words = match i {
                        Rv::Li(_, v) => {
                            let short = (-2048..=2047).contains(&(v as i32)) || v & 0xFFF == 0;
                            if name == "li" && short {
                                1
                            } else {
                                2
                            }
                        }
                        Rv::Jal(..) if name == "call" => 2,
                        _ => 1,
                    };
                    if words != l.words {
                        return Err(format!(
                            "`{}` ocupa {words} palabras, no {}",
                            l.text.trim(),
                            l.words
                        ));
                    }
                    vm.code.push(i);
                    vm.code.resize(vm.code.len() + words as usize - 1, Rv::Skip);
                    vm.info.resize(vm.code.len(), (l.src, l.mmio));
                }
            }
        }
        Ok(vm)
    }

    fn mem(&mut self, addr: u32, mmio: bool) -> Result<&mut [u8], Trap> {
        let fault = |kind| Err(Trap::at(kind, addr));
        if mmio {
            return fault(TrapKind::BadMmio);
        }
        if addr % 4 != 0 {
            return fault(TrapKind::MemoryFault);
        }
        let stack = STACK_TOP - STACK_SIZE;
        if (stack..STACK_TOP).contains(&addr) {
            let i = (addr - stack) as usize;
            return Ok(&mut self.stack[i..i + 4]);
        }
        // Un marco enorme puede dejar `sp` muy por debajo de la pila, incluso sobre los datos.
        if !(stack..=STACK_TOP).contains(&self.regs[2]) {
            return fault(TrapKind::StackOverflow);
        }
        let i = addr.wrapping_sub(DATA) as usize;
        if i + 4 <= self.data.len() {
            return Ok(&mut self.data[i..i + 4]);
        }
        fault(TrapKind::MemoryFault)
    }

    fn load(&mut self, addr: u32, mmio: bool) -> Result<u32, Trap> {
        if mmio {
            return self.dev.read(addr);
        }
        let b = self.mem(addr, false)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Imprime la cadena terminada en cero que empieza en `addr`.
    fn print_string(&mut self, addr: u32) {
        let from = addr.wrapping_sub(DATA) as usize;
        let bytes = self.data.get(from..).unwrap_or(&[]);
        // Un byte más de los que caben basta para saber que se recorta. Con la consola llena
        // no se recorre la cadena: cuesta un solo ciclo, por larga que sea.
        let bytes = &bytes[..bytes.len().min(self.dev.console_room() + 1)];
        let len = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        self.dev.print_bytes(&bytes[..len]);
        self.printed = addr;
    }

    pub fn run(mut self, max_cycles: u64, stop: &AtomicBool) -> RunResult {
        self.pc = self.entry;
        self.regs[2] = STACK_TOP - 16;
        let mut limits = Limits::new(max_cycles, stop);
        let mut cycles = 0;
        let end = loop {
            if let Some(t) = limits.reached(cycles) {
                break Err(t);
            }
            cycles += 1;
            match self.step(&mut cycles) {
                Ok(None) => {}
                Ok(Some(v)) => break Ok(v),
                Err(t) => {
                    let i = (self.pc.wrapping_sub(TEXT) / 4) as usize;
                    let line = self.info.get(i).map_or(0, |x| x.0);
                    break Err(t.on_line(line));
                }
            }
        };
        let (ret, trap) = match end {
            Ok(v) => (v, None),
            Err(t) => (0, Some(t)),
        };
        let names = RV_NAMES.iter().map(|n| (*n).to_owned());
        RunResult {
            outcome: Outcome {
                ret,
                trap,
                steps: cycles,
                devices: self.dev,
            },
            machine: Machine {
                registers: names.zip(self.regs).collect(),
                pc: self.pc,
            },
        }
    }

    /// Una instrucción. Devuelve el valor de `main` al terminar.
    fn step(&mut self, cycles: &mut u64) -> Result<Option<i32>, Trap> {
        let at = (self.pc.wrapping_sub(TEXT) / 4) as usize;
        let Some(i) = self.code.get(at).copied() else {
            return Err(Trap::at(TrapKind::IllegalInstruction, self.pc));
        };
        let mmio = self.info[at].1;
        let r = |v: u8| self.regs[v as usize & 31];
        let mut next = self.pc.wrapping_add(4);
        let mut out = None;
        match i {
            Rv::Reg(op, d, a, b) => out = Some((d, alu(op, r(a), r(b)))),
            Rv::Imm(op, d, a, v) => out = Some((d, alu(op, r(a), v))),
            Rv::Li(d, v) => {
                out = Some((d, v));
                if self.code.get(at + 1) == Some(&Rv::Skip) {
                    next += 4;
                    *cycles += 1;
                }
            }
            Rv::Lw(d, b, off) => {
                let addr = r(b).wrapping_add(off as u32);
                out = Some((d, self.load(addr, mmio)?));
            }
            Rv::Sw(s, b, off) => {
                let (addr, v) = (r(b).wrapping_add(off as u32), r(s));
                if mmio {
                    self.dev.write(addr, v)?;
                } else {
                    self.mem(addr, false)?.copy_from_slice(&v.to_le_bytes());
                }
            }
            Rv::Branch(t, a, b, to) => {
                let (a, b) = (r(a), r(b));
                let taken = match t {
                    Test::Eq => a == b,
                    Test::Ne => a != b,
                    Test::Lt => (a as i32) < b as i32,
                    Test::Ge => a as i32 >= b as i32,
                    Test::Ltu => a < b,
                    Test::Geu => a >= b,
                };
                if taken {
                    next = to;
                }
            }
            Rv::Jal(d, to) => {
                let words = if self.code.get(at + 1) == Some(&Rv::Skip) {
                    *cycles += 1;
                    2
                } else {
                    1
                };
                out = Some((d, self.pc.wrapping_add(4 * words)));
                next = to;
            }
            Rv::Ret => next = r(1),
            Rv::Ecall => {
                let a0 = r(10);
                match r(17) {
                    1 => self.dev.print(PrintKind::Int, a0),
                    4 => self.print_string(a0),
                    10 => return Ok(Some(a0 as i32)),
                    11 => self.dev.print(PrintKind::Char, a0),
                    34 => self.dev.print(PrintKind::Hex, a0),
                    93 => {
                        // Solo lo usan las rutinas de pánico: su mensaje dice cuál. La consola no
                        // sirve para saberlo porque puede estar recortada.
                        return Err(Trap::new(if self.division_msg == Some(self.printed) {
                            TrapKind::DivisionByZero
                        } else {
                            TrapKind::IndexOutOfBounds
                        }));
                    }
                    n => {
                        return Err(Trap {
                            message: format!("ecall {n} no soportada"),
                            ..Trap::new(TrapKind::IllegalInstruction)
                        })
                    }
                }
            }
            Rv::Skip => return Err(Trap::at(TrapKind::IllegalInstruction, self.pc)),
        }
        if let Some((d, v)) = out {
            if d != 0 {
                self.regs[d as usize & 31] = v;
            }
        }
        self.pc = next;
        Ok(None)
    }
}

fn quoted(s: &str) -> Parse<&str> {
    s.trim()
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| format!("cadena no válida: {s}"))
}

fn alu(op: Alu, a: u32, b: u32) -> u32 {
    let (x, y) = (a as i32, b as i32);
    match op {
        Alu::Add => a.wrapping_add(b),
        Alu::Sub => a.wrapping_sub(b),
        Alu::And => a & b,
        Alu::Or => a | b,
        Alu::Xor => a ^ b,
        Alu::Sll => a << (b & 31),
        Alu::Srl => a >> (b & 31),
        Alu::Sra => (x >> (b & 31)) as u32,
        Alu::Slt => (x < y) as u32,
        Alu::Sltu => (a < b) as u32,
        Alu::Mul => a.wrapping_mul(b),
        // Dividir por cero no es un error en RV32M.
        Alu::Div if b == 0 => u32::MAX,
        Alu::Divu if b == 0 => u32::MAX,
        Alu::Rem | Alu::Remu if b == 0 => a,
        Alu::Div => x.wrapping_div(y) as u32,
        Alu::Divu => a / b,
        Alu::Rem => x.wrapping_rem(y) as u32,
        Alu::Remu => a % b,
    }
}

fn rv_parse(name: &str, ops: &[&str], labels: &HashMap<&str, u32>, pc: u32) -> Parse<Rv> {
    let label = |s: &str| {
        labels
            .get(s)
            .copied()
            .ok_or_else(|| format!("etiqueta sin definir: {s}"))
    };
    let reg3 = |op: Alu| match ops {
        [d, a, b] => Ok(Rv::Reg(op, rv_reg(d)?, rv_reg(a)?, rv_reg(b)?)),
        _ => Err("se esperaban tres registros".to_owned()),
    };
    let imm = |op: Alu, lo: i64, hi: i64| match ops {
        [d, a, v] => {
            let v = in_range(rv_num(v)?, lo, hi)?;
            Ok(Rv::Imm(op, rv_reg(d)?, rv_reg(a)?, v as u32))
        }
        _ => Err("se esperaban dos registros y un inmediato".to_owned()),
    };
    let branch = |t: Test| match ops {
        [a, b, to] => {
            let to = label(to)?;
            in_range(to as i64 - pc as i64, -4096, 4094)?;
            Ok(Rv::Branch(t, rv_reg(a)?, rv_reg(b)?, to))
        }
        _ => Err("se esperaban dos registros y una etiqueta".to_owned()),
    };
    match (name, ops) {
        ("add", _) => reg3(Alu::Add),
        ("sub", _) => reg3(Alu::Sub),
        ("and", _) => reg3(Alu::And),
        ("or", _) => reg3(Alu::Or),
        ("xor", _) => reg3(Alu::Xor),
        ("sll", _) => reg3(Alu::Sll),
        ("srl", _) => reg3(Alu::Srl),
        ("sra", _) => reg3(Alu::Sra),
        ("slt", _) => reg3(Alu::Slt),
        ("sltu", _) => reg3(Alu::Sltu),
        ("mul", _) => reg3(Alu::Mul),
        ("div", _) => reg3(Alu::Div),
        ("divu", _) => reg3(Alu::Divu),
        ("rem", _) => reg3(Alu::Rem),
        ("remu", _) => reg3(Alu::Remu),
        ("addi", _) => imm(Alu::Add, -2048, 2047),
        ("andi", _) => imm(Alu::And, -2048, 2047),
        ("ori", _) => imm(Alu::Or, -2048, 2047),
        ("xori", _) => imm(Alu::Xor, -2048, 2047),
        ("slti", _) => imm(Alu::Slt, -2048, 2047),
        ("sltiu", _) => imm(Alu::Sltu, -2048, 2047),
        ("slli", _) => imm(Alu::Sll, 0, 31),
        ("srli", _) => imm(Alu::Srl, 0, 31),
        ("srai", _) => imm(Alu::Sra, 0, 31),
        ("beq", _) => branch(Test::Eq),
        ("bne", _) => branch(Test::Ne),
        ("blt", _) => branch(Test::Lt),
        ("bge", _) => branch(Test::Ge),
        ("bltu", _) => branch(Test::Ltu),
        ("bgeu", _) => branch(Test::Geu),
        ("mv", [d, s]) => Ok(Rv::Imm(Alu::Add, rv_reg(d)?, rv_reg(s)?, 0)),
        ("li", [d, v]) => {
            let v = in_range(rv_num(v)?, i32::MIN as i64, u32::MAX as i64)?;
            Ok(Rv::Li(rv_reg(d)?, v as u32))
        }
        ("la", [d, l]) => Ok(Rv::Li(rv_reg(d)?, label(l)?)),
        ("lw", [d, m]) => {
            let (off, b) = rv_mem(m)?;
            Ok(Rv::Lw(rv_reg(d)?, b, off))
        }
        ("sw", [s, m]) => {
            let (off, b) = rv_mem(m)?;
            Ok(Rv::Sw(rv_reg(s)?, b, off))
        }
        ("j", [l]) => Ok(Rv::Jal(0, label(l)?)),
        ("call", [l]) => Ok(Rv::Jal(1, label(l)?)),
        ("ret", []) => Ok(Rv::Ret),
        ("ecall", []) => Ok(Rv::Ecall),
        _ => Err("instrucción no soportada".to_owned()),
    }
}

// --- Soft-cores ------------------------------------------------------------------

const DMEM: usize = 256;

/// Memorias y programa de un *soft-core*.
struct Soft {
    imem: Vec<u32>,
    /// Línea del fuente, presentación y rutina de pánico de cada palabra.
    info: Vec<(u32, Option<PrintKind>)>,
    panics: HashMap<u32, TrapKind>,
    /// Finales normales: `fin: j fin`.
    ends: Vec<u32>,
    dmem: Vec<u32>,
    dev: Devices,
    /// Dirección en bytes.
    pc: u32,
}

impl Soft {
    fn new(out: &CompiledOutput) -> Parse<Self> {
        let imem = out.words.clone().ok_or("falta el código máquina")?;
        let mut info = Vec::new();
        let mut panics = HashMap::new();
        let mut ends = Vec::new();
        for l in &out.lines {
            let kind = match l.text.as_str() {
                "panic_indice:" => Some(TrapKind::IndexOutOfBounds),
                "panic_division:" => Some(TrapKind::DivisionByZero),
                _ => None,
            };
            if l.text.starts_with("fin") {
                ends.push(4 * info.len() as u32);
            }
            if let Some(k) = kind {
                panics.insert(4 * info.len() as u32, k);
            }
            info.resize(info.len() + l.words as usize, (l.src, l.print));
        }
        if info.len() != imem.len() {
            return Err("el texto y las palabras no coinciden".into());
        }
        Ok(Soft {
            imem,
            info,
            panics,
            ends,
            dmem: vec![0xDEAD_BEEF; DMEM],
            dev: Devices::new(Platform::SoftCore),
            pc: 0,
        })
    }

    fn fetch(&self) -> Result<u32, Trap> {
        let word = self.imem.get(self.pc as usize / 4).copied();
        word.ok_or_else(|| Trap::at(TrapKind::IllegalInstruction, self.pc))
    }

    fn load(&mut self, addr: u32) -> Result<u32, Trap> {
        if SOFT_IO.contains(&addr) {
            return self.dev.read(addr);
        }
        let cell = self.dmem.get(addr as usize / 4).filter(|_| addr % 4 == 0);
        cell.copied()
            .ok_or_else(|| Trap::at(TrapKind::MemoryFault, addr))
    }

    fn store(&mut self, addr: u32, v: u32) -> Result<(), Trap> {
        if SOFT_IO.contains(&addr) {
            let kind = self.info[self.pc as usize / 4].1;
            if let (SOFT_OUTPUT, Some(kind)) = (addr, kind) {
                self.dev.print(kind, v);
                return Ok(());
            }
            return self.dev.write(addr, v);
        }
        let cell = self
            .dmem
            .get_mut(addr as usize / 4)
            .filter(|_| addr % 4 == 0);
        match cell {
            Some(c) => {
                *c = v;
                Ok(())
            }
            None => Err(Trap::at(TrapKind::MemoryFault, addr)),
        }
    }

    /// Ejecuta hasta que el programa salta a sí mismo. `step` devuelve la siguiente dirección.
    fn run(
        mut self,
        max: u64,
        stop: &AtomicBool,
        regs: &mut [u32],
        step: fn(&mut Soft, &mut [u32]) -> Result<u32, Trap>,
    ) -> (Option<Trap>, u64, Soft) {
        let mut limits = Limits::new(max, stop);
        let mut cycles = 0;
        let trap = loop {
            if let Some(t) = limits.reached(cycles) {
                break Some(t);
            }
            cycles += 1;
            let line = self.info.get(self.pc as usize / 4).map_or(0, |i| i.0);
            match step(&mut self, regs) {
                Ok(next) if next == self.pc => {
                    break match self.panics.get(&self.pc) {
                        Some(k) => {
                            self.dev.panic(*k);
                            Some(Trap::new(*k))
                        }
                        // `loop {}` del programa: también es un salto a sí mismo.
                        None if !self.is_end() => Some(Trap::new(TrapKind::StepLimit)),
                        None => None,
                    };
                }
                Ok(next) => self.pc = next,
                Err(t) => break Some(t.on_line(line)),
            }
        };
        (trap, cycles, self)
    }

    fn is_end(&self) -> bool {
        self.ends.contains(&self.pc)
    }
}

pub struct MiniMipsVm {
    s: Soft,
}

const MIPS_NAMES: [&str; 32] = crate::backend::mini_mips::NAMES;
const ARM_NAMES: [&str; 16] = crate::backend::mini_arm::NAMES;

impl MiniMipsVm {
    pub fn new(out: &CompiledOutput) -> Parse<Self> {
        Soft::new(out).map(|s| MiniMipsVm { s })
    }

    pub fn run(self, max_cycles: u64, stop: &AtomicBool) -> RunResult {
        let mut regs = [0; 32];
        let (trap, steps, s) = self.s.run(max_cycles, stop, &mut regs, Self::step);
        finish(trap, steps, s, &MIPS_NAMES, &regs, regs[2])
    }

    fn step(s: &mut Soft, r: &mut [u32]) -> Result<u32, Trap> {
        let w = s.fetch()?;
        let illegal = || Err(Trap::at(TrapKind::IllegalInstruction, w));
        let (rs, rt, rd) = (
            (w >> 21 & 31) as usize,
            (w >> 16 & 31) as usize,
            (w >> 11 & 31) as usize,
        );
        let imm = w as u16 as i16 as i32 as u32;
        let next = s.pc.wrapping_add(4);
        let (a, b) = (r[rs], r[rt]);
        let (d, v) = match w >> 26 {
            0 if w >> 6 & 31 == 0 => (
                rd,
                match w & 0x3F {
                    0x20 => a.wrapping_add(b),
                    0x22 => a.wrapping_sub(b),
                    0x24 => a & b,
                    0x25 => a | b,
                    0x2A => ((a as i32) < b as i32) as u32,
                    // NOP
                    0 if w == 0 => 0,
                    _ => return illegal(),
                },
            ),
            0x08 => (rt, a.wrapping_add(imm)),
            0x23 => (rt, s.load(a.wrapping_add(imm))?),
            0x2B => {
                s.store(a.wrapping_add(imm), b)?;
                (0, 0)
            }
            0x04 => {
                return Ok(if a == b {
                    next.wrapping_add(imm << 2)
                } else {
                    next
                })
            }
            0x02 => return Ok(next & 0xF000_0000 | (w & 0x03FF_FFFF) << 2),
            _ => return illegal(),
        };
        if d != 0 {
            r[d] = v;
        }
        Ok(next)
    }
}

pub struct MiniArmVm {
    s: Soft,
}

impl MiniArmVm {
    pub fn new(out: &CompiledOutput) -> Parse<Self> {
        Soft::new(out).map(|s| MiniArmVm { s })
    }

    pub fn run(self, max_cycles: u64, stop: &AtomicBool) -> RunResult {
        // El último hueco guarda el indicador Z.
        let mut regs = [0; 17];
        let (trap, steps, s) = self.s.run(max_cycles, stop, &mut regs, Self::step);
        regs[15] = s.pc;
        finish(trap, steps, s, &ARM_NAMES, &regs[..16], regs[0])
    }

    fn step(s: &mut Soft, r: &mut [u32]) -> Result<u32, Trap> {
        let w = s.fetch()?;
        let illegal = || Err(Trap::at(TrapKind::IllegalInstruction, w));
        let next = s.pc.wrapping_add(4);
        let cond = w >> 28;
        let z = r[16] != 0;
        let (rn, rd) = ((w >> 16 & 15) as usize, (w >> 12 & 15) as usize);
        match w >> 24 & 15 {
            0b1010 => {
                let taken = match cond {
                    0 => z,
                    1 => !z,
                    14 => true,
                    _ => return illegal(),
                };
                let off = ((w << 8) as i32 >> 6) as u32;
                Ok(if taken {
                    s.pc.wrapping_add(8).wrapping_add(off)
                } else {
                    next
                })
            }
            // Solo los saltos pueden ser condicionales, y nadie escribe en `pc`.
            _ if cond != 14 || rd == 15 || rn == 15 => illegal(),
            0b0101 if w >> 21 & 3 == 0 => {
                let off = w & 0xFFF;
                let addr = if w >> 23 & 1 == 1 {
                    r[rn].wrapping_add(off)
                } else {
                    r[rn].wrapping_sub(off)
                };
                if w >> 20 & 1 == 1 {
                    r[rd] = s.load(addr)?;
                } else {
                    s.store(addr, r[rd])?;
                }
                Ok(next)
            }
            0..=3 => {
                let b = if w >> 25 & 1 == 1 {
                    if w >> 8 & 15 != 0 {
                        return illegal();
                    }
                    w & 0xFF
                } else {
                    let rm = (w & 15) as usize;
                    if w >> 4 & 0xFF != 0 || rm == 15 {
                        return illegal();
                    }
                    r[rm]
                };
                let a = r[rn];
                let op = w >> 21 & 15;
                let v = match op {
                    0 => a & b,
                    2 | 10 => a.wrapping_sub(b),
                    4 => a.wrapping_add(b),
                    12 => a | b,
                    13 => b,
                    _ => return illegal(),
                };
                let flags = w >> 20 & 1 == 1;
                if flags != (op == 10) {
                    return illegal();
                }
                if flags {
                    r[16] = (v == 0) as u32;
                } else {
                    r[rd] = v;
                }
                Ok(next)
            }
            _ => illegal(),
        }
    }
}

fn finish(
    trap: Option<Trap>,
    steps: u64,
    s: Soft,
    names: &[&str],
    regs: &[u32],
    ret: u32,
) -> RunResult {
    let names = names.iter().map(|n| (*n).to_owned());
    RunResult {
        outcome: Outcome {
            ret: if trap.is_some() { 0 } else { ret as i32 },
            trap,
            steps,
            devices: s.dev,
        },
        machine: Machine {
            registers: names.zip(regs.iter().copied()).collect(),
            pc: s.pc,
        },
    }
}
