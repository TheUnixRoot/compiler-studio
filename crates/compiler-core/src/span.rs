//! Posiciones en el código fuente.

use serde::Serialize;

/// Tramo del fuente. `start`/`end` son bytes; `line`/`col` empiezan en 1 y `col` cuenta caracteres.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub struct Span {
    pub line: u32,
    pub col: u32,
    pub start: u32,
    pub end: u32,
}

impl Span {
    /// Tramo que va desde el principio de `self` hasta el final de `other`.
    pub fn to(self, other: Span) -> Span {
        Span {
            end: self.end.max(other.end),
            ..self
        }
    }

    /// Posición vacía justo al final del tramo (para «falta un `;` aquí»). Solo es exacta si el
    /// tramo cabe en una línea y es ASCII, que es el caso de todos los tokens que la usan.
    pub fn after(self) -> Span {
        Span {
            col: self.col + (self.end - self.start),
            start: self.end,
            ..self
        }
    }
}
