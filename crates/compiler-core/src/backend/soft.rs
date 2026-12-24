//! Parte común de Mini-MIPS32 y Mini-ARM32: comprobaciones, asignación y ensamblado.

use super::constants::Plans;
use super::legalize::{hoist_constants, legalize, no_strings, Dmem};
use super::{mini_arm, mini_mips, Asm, CodeStats, CompiledOutput, TargetArch};
use super::{IMEM_SMALL, IMEM_WORDS};
use crate::devices::PrintKind;
use crate::diag::Diagnostic;
use crate::ir::*;
use crate::opt::{self, find_recursion, in_tail_position};
use crate::regalloc::{allocate, Allocation, Loc, Request};
use crate::span::Span;
use crate::tast::{Intrinsic, TProgram};
use std::collections::HashMap;

/// Campo de una instrucción que depende de la posición de una etiqueta.
#[derive(Clone, Copy, Debug)]
pub(super) enum Fix {
    /// `BEQ`: desplazamiento de 16 bits desde la siguiente instrucción.
    Mips16,
    /// `J`: dirección absoluta en palabras.
    Mips26,
    /// `B`: desplazamiento de 24 bits desde dos instrucciones después.
    Arm24,
}

/// Código en construcción, con texto y palabras a la vez.
#[derive(Default)]
pub(super) struct Code {
    pub asm: Asm,
    pub words: Vec<u32>,
    fixes: Vec<(usize, Fix, String)>,
    labels: HashMap<String, usize>,
    pub line: u32,
    /// Registros físicos mencionados.
    pub used: u64,
    pub plans: Plans,
}

impl Code {
    pub fn op(&mut self, word: u32, text: String) {
        self.words.push(word);
        self.asm.op(1, self.line, text);
    }
    pub fn jump(&mut self, word: u32, text: String, fix: Fix, label: &str) {
        self.fixes.push((self.words.len(), fix, label.to_owned()));
        self.op(word, text);
    }
    pub fn label(&mut self, name: &str) {
        self.labels.insert(name.to_owned(), self.words.len());
        self.asm.label(name, 0);
    }
    pub fn has_label(&self, name: &str) -> bool {
        self.labels.contains_key(name)
    }
    /// La última instrucción escribe en el puerto de salida.
    pub fn tag(&mut self, kind: PrintKind) {
        if let Some(l) = self.asm.lines.last_mut() {
            l.print = Some(kind);
        }
    }
    /// Rellena los saltos. `false` si alguno no alcanza su destino.
    fn resolve(&mut self) -> bool {
        for (at, fix, label) in &self.fixes {
            let to = self.labels.get(label).copied().unwrap_or(*at) as i64;
            let at = *at as i64;
            let (field, bits) = match fix {
                Fix::Mips16 => (to - at - 1, 16),
                Fix::Mips26 => (to, 27),
                Fix::Arm24 => (to - at - 2, 24),
            };
            let limit = 1i64 << (bits - 1);
            if !(-limit..limit).contains(&field) {
                return false;
            }
            self.words[at as usize] |= field as u32 & ((1u32 << bits) - 1);
        }
        true
    }
}

/// Registros virtuales resueltos: lo que ven los emisores.
pub(super) struct Homes {
    alloc: Allocation,
    /// Dirección de cada derrame.
    spills: Vec<u32>,
}

impl Homes {
    /// Registro físico, o dirección de `dmem` si está derramado.
    pub fn get(&self, r: Reg) -> Result<u8, u32> {
        match self.alloc.loc[r as usize] {
            Loc::Phys(p) => Ok(p),
            Loc::Spill(k) => Err(self.spills[k as usize]),
            // Solo los registros que no se leen nunca; `$zero` y `r11` no se escriben.
            Loc::None => Err(self.spills.first().copied().unwrap_or(0)),
        }
    }
}

pub(super) fn block_label(b: BlockId) -> String {
    format!("bb{b}")
}

pub(super) fn generate(
    m: &Module,
    p: &TProgram,
    target: TargetArch,
    level: u8,
) -> Result<CompiledOutput, Vec<Diagnostic>> {
    let mips = target == TargetArch::MiniMips;
    let main_span = p.fns[p.main].span;
    check_structure(m, p)?;
    let (mut f, dmem) = legalize(m, p, mips, level)?;
    if level > 0 {
        opt::tidy(&mut f);
    } else {
        opt::reorder(&mut f);
    }
    // Llevar las constantes a la entrada puede agotar los registros y, con ellos, `dmem`:
    // en ese caso se construyen donde se usan.
    let plain = f.clone();
    hoist_constants(&mut f, mips, level);
    let fit = place(&mut f, &dmem, mips).or_else(|_| {
        f = plain;
        place(&mut f, &dmem, mips)
    });
    let (alloc, spills, dmem) =
        fit.map_err(|needed| vec![no_registers(main_span, needed, dmem.free())])?;
    let returns = f.returns;
    let spilled = alloc.spills;
    let homes = Homes { alloc, spills };
    let mut code = if mips {
        mini_mips::emit(&f, &homes)
    } else {
        mini_arm::emit(&f, &homes)
    };
    let used = code.used;
    let words = code.words.len();
    let too_big = format!("el programa ocupa {words} palabras y la BRAM solo tiene {IMEM_WORDS}");
    if !code.resolve() {
        return Err(vec![Diagnostic::error("T0004", main_span, too_big)
            .label("un salto `beq` alcanza 32 767 instrucciones y alguno queda más lejos")
            .hint("simplifica el programa o usa RV32IM")]);
    }
    let mut diagnostics = Vec::new();
    if words > IMEM_WORDS {
        diagnostics.push(
            Diagnostic::warning("T0004", main_span, too_big)
                .label("no cabe en el soft-core")
                .hint(if level < 2 {
                    "prueba con -O2, simplifica el programa o usa RV32IM"
                } else {
                    "simplifica el programa o usa RV32IM"
                }),
        );
    }
    let names: Vec<String> = (0..32u8)
        .filter(|r| used >> r & 1 == 1)
        .map(|r| {
            if mips {
                format!("${}", mini_mips::NAMES[r as usize])
            } else {
                mini_arm::NAMES[r as usize & 15].to_owned()
            }
        })
        .collect();
    let stats = CodeStats {
        instructions: words as u32,
        registers: names.len() as u32,
        register_names: names,
        stack_bytes: 0,
        data_words: dmem.used() - (spilled == 0) as u32,
        rodata_bytes: 0,
        bram_words: Some(words as u32),
    };
    let mut lines = header(target, words);
    lines.append(&mut code.asm.lines);
    Ok(CompiledOutput {
        target,
        lines,
        words: Some(code.words),
        stats,
        returns,
        diagnostics,
    })
}

fn no_registers(span: Span, needed: u32, free: u32) -> Diagnostic {
    Diagnostic::error(
        "T0002",
        span,
        "el programa maneja demasiados valores a la vez para el soft-core",
    )
    .label(format!(
        "{needed} valores no caben en los registros y en `dmem` quedan {free} palabras libres"
    ))
    .hint("reduce las variables que se usan a la vez o compila para RV32IM")
}

/// Reparte registros y reserva una palabra por derrame. Si no caben, cuántas harían falta.
fn place(f: &mut Func, dmem: &Dmem, mips: bool) -> Result<(Allocation, Vec<u32>, Dmem), u32> {
    opt::reorder(f);
    let result = if mips { 2 } else { 0 };
    let hints: Vec<(Reg, u8)> = f
        .blocks
        .iter()
        .filter_map(|b| match b.term {
            Term::Ret(Some(Operand::Reg(r))) => Some((r, result)),
            _ => None,
        })
        .collect();
    let pool: &[u8] = if mips {
        &mini_mips::POOL
    } else {
        &mini_arm::POOL
    };
    let alloc = allocate(&Request {
        f,
        pool,
        clobbers: &|_| 0,
        hints: &hints,
    });
    let mut dmem = dmem.clone();
    let needed = alloc.spills.max(1);
    let spills: Option<Vec<u32>> = (0..needed).map(|_| dmem.alloc(1, FOREVER)).collect();
    Ok((alloc, spills.ok_or(needed)?, dmem))
}

fn header(target: TargetArch, words: usize) -> Vec<super::AsmLine> {
    let c = if target == TargetArch::MiniMips {
        '#'
    } else {
        ';'
    };
    let mut asm = Asm::default();
    let name = target.name();
    asm.comment(&format!("{c} compiler-studio - Mini-Rust a {name}"));
    let fits = if words <= IMEM_SMALL {
        format!("{words}/{IMEM_SMALL}")
    } else {
        format!("{words}/{IMEM_WORDS}")
    };
    asm.comment(&format!(
        "{c} imem: {fits} palabras. Salida: puerto 0xFC (LED y 7 segmentos)"
    ));
    asm.lines
}

/// Los soft-cores no tienen instrucciones de llamada ni pila.
fn check_structure(m: &Module, p: &TProgram) -> Result<(), Vec<Diagnostic>> {
    if let Some(r) = find_recursion(m) {
        let (caller, callee) = (&m.fns[r.caller].name, &m.fns[r.callee].name);
        let id = p.fns.iter().position(|f| f.name == *callee).unwrap_or(0);
        let who = if caller != callee {
            format!("`{caller}` y `{callee}` se llaman mutuamente")
        } else if in_tail_position(&m.fns[r.caller], r.callee, r.line) {
            let title = format!(
                "recursión no soportada en los soft-cores: `{callee}` se llama a sí misma con un \
                 array, un struct o una referencia a una variable local"
            );
            return Err(vec![Diagnostic::error(
                "T0001",
                p.call_on_line(id, r.line),
                title,
            )
            .label("está en posición de cola, pero ese dato vive en la vuelta anterior")
            .hint(
                "pasa los elementos como parámetros escalares, usa un bucle o compila para RV32IM",
            )]);
        } else {
            format!("`{callee}` se llama a sí misma y la llamada no está en posición de cola")
        };
        return Err(vec![Diagnostic::error(
            "T0001",
            p.call_on_line(id, r.line),
            format!("recursión no soportada en los soft-cores: {who}"),
        )
        .label("esta llamada necesitaría una pila")
        .hint(
            "estos procesadores no tienen `jal` ni pila: reescribe la función con recursión de cola \
             (la llamada recursiva es lo último que hace, con un acumulador), usa un bucle o compila \
             para RV32IM",
        )]);
    }
    for f in &m.fns {
        for i in f.insts() {
            match i.inst {
                Inst::PrintStr { .. } => {
                    let span = p.intrinsic_on_line(Intrinsic::PrintStr, i.line);
                    return Err(vec![no_strings(span)]);
                }
                Inst::Call { f: g, .. } if m.fns.len() > 1 && !m.fns[g].blocks.is_empty() => {
                    return Err(vec![Diagnostic::error(
                        "T0005",
                        p.fns[p.main].span,
                        "el programa es demasiado grande para los soft-cores",
                    )
                    .label("al integrar todas las funciones en `main` supera el límite")
                    .hint("reduce las llamadas anidadas o compila para RV32IM")]);
                }
                _ => {}
            }
        }
    }
    Ok(())
}
