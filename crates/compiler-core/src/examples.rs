//! Programas de ejemplo.

use crate::backend::TargetArch;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Example {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// Destinos para los que compila.
    pub targets: &'static [TargetArch],
    pub source: &'static str,
}

const ALL: &[TargetArch] = &TargetArch::ALL;
const RV32: &[TargetArch] = &[TargetArch::Rv32im];

macro_rules! example {
    ($name:literal, $title:literal, $description:literal, $targets:expr) => {
        Example {
            name: $name,
            title: $title,
            description: $description,
            targets: $targets,
            source: include_str!(concat!("../examples_rs/", $name, ".rs")),
        }
    };
}

pub const EXAMPLES: [Example; 7] = [
    example!(
        "01_fibonacci_tco",
        "Fibonacci con recursión de cola",
        "La recursión de cola se convierte en un bucle",
        ALL
    ),
    example!(
        "02_borrow_checker_lab",
        "Laboratorio del borrow checker",
        "Tres líneas comentadas que provocan errores de propiedad y préstamos",
        ALL
    ),
    example!(
        "03_array_stats",
        "Estadísticas de un array",
        "Suma, máximo y media con referencias y `for`",
        ALL
    ),
    example!(
        "04_ternary_gemv",
        "Matriz ternaria por vector",
        "Producto con pesos -1, 0 y +1 mediante un `enum`",
        ALL
    ),
    example!(
        "05_quicksort_rv32",
        "Quicksort recursivo",
        "Ordena un array in situ; necesita pila",
        RV32
    ),
    example!(
        "06_mini_vm_inception",
        "Máquina virtual de pila",
        "Un intérprete de 8 instrucciones que calcula 10!",
        RV32
    ),
    example!(
        "07_soc_screen_64x64",
        "Fractal en la pantalla del SoC",
        "Conjunto de Julia en el framebuffer de 64×64, con LED y 7 segmentos",
        RV32
    ),
];

/// Busca un ejemplo por su nombre completo, su número o una parte del nombre.
pub fn find(name: &str) -> Option<&'static Example> {
    let name = name.trim_end_matches(".rs");
    let exact = EXAMPLES.iter().find(|e| e.name == name);
    exact.or_else(|| {
        let hit = |e: &&Example| !name.is_empty() && e.name.contains(name);
        let mut hits = EXAMPLES.iter().filter(hit);
        hits.next().filter(|_| hits.next().is_none())
    })
}
