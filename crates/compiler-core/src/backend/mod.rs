//! Generadores de código.

mod constants;
pub mod legalize;
pub mod mini_arm;
pub mod mini_mips;
pub mod rv32im;
mod soft;

use crate::devices::{Platform, PrintKind};
use crate::diag::Diagnostic;
use crate::ir::Module;
use crate::tast::TProgram;
use serde::{Deserialize, Serialize};

/// Palabras de instrucciones de los *soft-cores* de `fpga-studio`.
pub const IMEM_WORDS: usize = 256;
/// Tamaño de los programas de ejemplo que acompañan a los *soft-cores*.
pub const IMEM_SMALL: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TargetArch {
    #[serde(rename = "rv32im")]
    Rv32im,
    #[serde(rename = "mini-mips")]
    MiniMips,
    #[serde(rename = "mini-arm")]
    MiniArm,
}

impl TargetArch {
    pub const ALL: [TargetArch; 3] = [
        TargetArch::Rv32im,
        TargetArch::MiniMips,
        TargetArch::MiniArm,
    ];
    pub fn id(self) -> &'static str {
        match self {
            TargetArch::Rv32im => "rv32im",
            TargetArch::MiniMips => "mini-mips",
            TargetArch::MiniArm => "mini-arm",
        }
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id() == s)
    }
    pub fn name(self) -> &'static str {
        match self {
            TargetArch::Rv32im => "RV32IM (rv32-studio)",
            TargetArch::MiniMips => "Mini-MIPS32 (fpga-studio)",
            TargetArch::MiniArm => "Mini-ARM32 (fpga-studio)",
        }
    }
    pub fn platform(self) -> Platform {
        match self {
            TargetArch::Rv32im => Platform::Soc,
            _ => Platform::SoftCore,
        }
    }
    /// Sin pila ni llamadas y con el programa en BRAM.
    pub fn is_soft(self) -> bool {
        self != TargetArch::Rv32im
    }
    /// Instrucciones que puede contener el código generado.
    pub fn instruction_set(self) -> &'static [&'static str] {
        match self {
            TargetArch::Rv32im => &["RV32I", "RV32M", "ecall"],
            TargetArch::MiniMips => &[
                "ADD", "SUB", "AND", "OR", "SLT", "ADDI", "LW", "SW", "BEQ", "J", "NOP",
            ],
            TargetArch::MiniArm => &[
                "ADD", "SUB", "AND", "ORR", "MOV", "CMP", "LDR", "STR", "B", "BEQ", "BNE",
            ],
        }
    }
}

/// Línea de ensamblador con su procedencia.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AsmLine {
    pub text: String,
    /// Línea del fuente; 0 si no corresponde a ninguna.
    pub src: u32,
    /// Palabras de máquina que ocupa.
    pub words: u32,
    /// Escritura en el puerto de salida: cómo se muestra en la consola.
    pub print: Option<PrintKind>,
    /// Acceso a un periférico pedido con `mmio_read` o `mmio_write`.
    pub mmio: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CodeStats {
    /// Instrucciones de máquina.
    pub instructions: u32,
    /// Registros físicos distintos que usa el programa.
    pub registers: u32,
    pub register_names: Vec<String>,
    /// Marco de pila más grande, en bytes.
    pub stack_bytes: u32,
    /// Palabras de memoria de datos estática (soft-cores).
    pub data_words: u32,
    /// Bytes de constantes en `.rodata`.
    pub rodata_bytes: u32,
    /// Palabras de `imem` ocupadas (soft-cores).
    pub bram_words: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct CompiledOutput {
    pub target: TargetArch,
    pub lines: Vec<AsmLine>,
    /// Código máquina (soft-cores).
    pub words: Option<Vec<u32>>,
    pub stats: CodeStats,
    /// `main` devuelve un valor.
    pub returns: bool,
    pub diagnostics: Vec<Diagnostic>,
}

impl CompiledOutput {
    /// Ensamblador listo para pegar en el simulador.
    pub fn assembly(&self) -> String {
        let mut out = String::new();
        for l in &self.lines {
            out.push_str(&l.text);
            out.push('\n');
        }
        out
    }
    /// Línea del fuente de cada línea de ensamblador (0 si ninguna).
    pub fn line_map(&self) -> Vec<u32> {
        self.lines.iter().map(|l| l.src).collect()
    }
    /// Volcado para cargar en BRAM: una palabra hexadecimal por línea.
    pub fn hex(&self) -> Option<String> {
        let words = self.words.as_ref()?;
        Some(words.iter().map(|w| format!("{w:08x}\n")).collect())
    }
}

/// Genera código para `target`. La IR ya debe estar optimizada.
pub fn generate(
    m: &Module,
    p: &TProgram,
    target: TargetArch,
    level: u8,
) -> Result<CompiledOutput, Vec<Diagnostic>> {
    match target {
        TargetArch::Rv32im => rv32im::generate(m, p),
        _ => soft::generate(m, p, target, level),
    }
}

/// Texto en construcción.
#[derive(Default)]
pub(crate) struct Asm {
    pub lines: Vec<AsmLine>,
}

impl Asm {
    pub fn comment(&mut self, text: &str) {
        self.data(0, text);
    }
    /// Línea sin código máquina, con su procedencia.
    pub fn data(&mut self, src: u32, text: &str) {
        self.lines.push(AsmLine {
            text: text.to_owned(),
            src,
            ..Default::default()
        });
    }
    pub fn label(&mut self, name: &str, src: u32) {
        self.lines.push(AsmLine {
            text: format!("{name}:"),
            src,
            ..Default::default()
        });
    }
    pub fn op(&mut self, words: u32, src: u32, text: String) {
        self.lines.push(AsmLine {
            text: format!("    {text}"),
            src,
            words,
            ..Default::default()
        });
    }
}

/// Mnemónico y operandos alineados.
pub(crate) fn ins(name: &str, args: std::fmt::Arguments) -> String {
    format!("{name:<7} {args}")
}
