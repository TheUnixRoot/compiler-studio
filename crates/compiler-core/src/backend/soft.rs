//! Parte común de Mini-MIPS32 y Mini-ARM32: comprobaciones, asignación y ensamblado.

use super::legalize::{hoist_constants, legalize, no_room, no_strings, Dmem};
use super::{mini_arm, mini_mips, Asm, CodeStats, CompiledOutput, TargetArch};
use super::{IMEM_SMALL, IMEM_WORDS};
use crate::devices::PrintKind;
use crate::diag::Diagnostic;
use crate::ir::*;
use crate::opt::{self, find_recursion};
use crate::regalloc::{allocate, Allocation, Loc, Request};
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
    fn resolve(&mut self) {
        for (at, fix, label) in &self.fixes {
            let to = self.labels.get(label).copied().unwrap_or(*at) as i64;
            let at = *at as i64;
            self.words[at as usize] |= match fix {
                Fix::Mips16 => (to - at - 1) as u32 & 0xFFFF,
                Fix::Mips26 => to as u32 & 0x03FF_FFFF,
                Fix::Arm24 => (to - at - 2) as u32 & 0x00FF_FFFF,
            };
        }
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
    let (mut f, mut dmem) = legalize(m, p, mips, level)?;
    if level > 0 {
        opt::tidy(&mut f);
    } else {
        opt::reorder(&mut f);
    }
    // Llevar las constantes a la entrada puede agotar los registros y, con ellos, `dmem`:
    // en ese caso se construyen donde se usan.
    let mut plain = f.clone();
    let before = dmem.clone();
    hoist_constants(&mut f, mips, level);
    let mut fit = place(&mut f, &mut dmem, mips);
    if fit.is_none() {
        dmem = before;
        fit = place(&mut plain, &mut dmem, mips);
        f = plain;
    }
    let Some((alloc, spills)) = fit else {
        return Err(vec![no_room(main_span)]);
    };
    let returns = f.returns;
    let spilled = alloc.spills;
    let homes = Homes { alloc, spills };
    let mut code = if mips {
        mini_mips::emit(&f, &homes)
    } else {
        mini_arm::emit(&f, &homes)
    };
    code.resolve();
    let used = code.used;
    let words = code.words.len();
    let mut diagnostics = Vec::new();
    if words > IMEM_WORDS {
        diagnostics.push(
            Diagnostic::warning(
                "T0004",
                main_span,
                format!("el programa ocupa {words} palabras y la BRAM solo tiene {IMEM_WORDS}"),
            )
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

/// Reparte registros y reserva una palabra por derrame. `None` si no caben.
fn place(f: &mut Func, dmem: &mut Dmem, mips: bool) -> Option<(Allocation, Vec<u32>)> {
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
    let spills: Option<Vec<u32>> = (0..alloc.spills.max(1)).map(|_| dmem.alloc(1)).collect();
    Some((alloc, spills?))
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
        let who = if caller == callee {
            format!("`{callee}` se llama a sí misma y la llamada no está en posición de cola")
        } else {
            format!("`{caller}` y `{callee}` se llaman mutuamente")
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
