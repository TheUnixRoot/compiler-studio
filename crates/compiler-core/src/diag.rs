//! Diagnósticos con el formato de `rustc`.

use crate::span::Span;
use serde::Serialize;
use std::fmt::Write;

/// Errores que se conservan como máximo por compilación.
pub const MAX_ERRORS: usize = 50;
/// Avisos que se conservan como máximo por compilación.
pub const MAX_WARNINGS: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Label {
    pub span: Span,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    /// Código de `rustc` equivalente (`E0382`) o propio (`T0001` para límites del destino).
    pub code: String,
    pub message: String,
    pub span: Span,
    /// Texto junto al subrayado `^^^`.
    pub label: String,
    /// Otros puntos relacionados, subrayados con `---`.
    pub secondary: Vec<Label>,
    pub hint: Option<String>,
}

impl Diagnostic {
    pub fn error(code: &str, span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Error,
            code: code.to_owned(),
            message: message.into(),
            span,
            label: String::new(),
            secondary: Vec::new(),
            hint: None,
        }
    }
    pub fn warning(code: &str, span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Warning,
            ..Self::error(code, span, message)
        }
    }
    pub fn label(mut self, text: impl Into<String>) -> Self {
        self.label = text.into();
        self
    }
    pub fn also(mut self, span: Span, text: impl Into<String>) -> Self {
        self.secondary.push(Label {
            span,
            message: text.into(),
        });
        self
    }
    pub fn hint(mut self, text: impl Into<String>) -> Self {
        self.hint = Some(text.into());
        self
    }
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// Acumulador de diagnósticos sin repetidos y con límite.
#[derive(Debug, Default)]
pub struct Diagnostics {
    list: Vec<Diagnostic>,
    errors: usize,
    warnings: usize,
}

impl Diagnostics {
    pub fn push(&mut self, d: Diagnostic) {
        let (count, max) = if d.is_error() {
            (&mut self.errors, MAX_ERRORS)
        } else {
            (&mut self.warnings, MAX_WARNINGS)
        };
        if *count >= max {
            return;
        }
        let seen = |o: &Diagnostic| o.span == d.span && o.code == d.code && o.message == d.message;
        if self.list.iter().any(seen) {
            return;
        }
        *count += 1;
        self.list.push(d);
    }
    pub fn has_errors(&self) -> bool {
        self.errors > 0
    }
    /// Ya no se guardarán más errores: no merece la pena seguir analizando.
    pub fn full(&self) -> bool {
        self.errors >= MAX_ERRORS
    }
    /// Lista ordenada por posición, con los errores delante de los avisos.
    pub fn into_vec(mut self) -> Vec<Diagnostic> {
        self.list
            .sort_by_key(|d| (!d.is_error(), d.span.start, d.span.end));
        self.list
    }
}

/// Ancho máximo de fuente que se muestra por línea.
const MAX_WIDTH: usize = 160;

/// Presenta los diagnósticos como texto, igual que `rustc`.
pub fn render(diags: &[Diagnostic], source: &str, file: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = String::new();
    for d in diags {
        render_one(&mut out, d, &lines, file);
        out.push('\n');
    }
    let count = |s: Severity| diags.iter().filter(|d| d.severity == s).count();
    let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
    let plural = |n: usize, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    if errors > 0 {
        let e = plural(errors, "error", "errores");
        let w = match warnings {
            0 => String::new(),
            n => format!("; {}", plural(n, "aviso", "avisos")),
        };
        let _ = writeln!(out, "error: no se pudo compilar por {e}{w}");
    } else if warnings > 0 {
        let w = plural(warnings, "aviso", "avisos");
        let _ = writeln!(out, "aviso: compilado con {w}");
    }
    out
}

fn render_one(out: &mut String, d: &Diagnostic, lines: &[&str], file: &str) {
    let kind = match d.severity {
        Severity::Error => "error",
        Severity::Warning => "aviso",
        Severity::Note => "nota",
    };
    let _ = writeln!(out, "{kind}[{}]: {}", d.code, d.message);

    // Marcas: (línea, columna, longitud, principal, texto).
    let mut marks: Vec<(u32, u32, usize, bool, &str)> = d
        .secondary
        .iter()
        .map(|l| (&l.span, false, l.message.as_str()))
        .chain([(&d.span, true, d.label.as_str())])
        .map(|(s, main, text)| (s.line, s.col, underline_len(s, lines), main, text))
        .collect();
    marks.sort_by_key(|m| (m.0, std::cmp::Reverse(m.1)));
    let last = marks.iter().map(|m| m.0).max().unwrap_or(1);
    let pad = last.to_string().len();
    let blank = " ".repeat(pad);

    let _ = writeln!(out, "{blank}--> {file}:{}:{}", d.span.line, d.span.col);
    let _ = writeln!(out, "{blank} |");
    let mut previous = 0;
    for (i, m) in marks.iter().enumerate() {
        let (line, col, len, main, text) = *m;
        if line != previous {
            if i > 0 && line > previous + 1 {
                out.push_str("...\n");
            }
            let src = lines.get(line as usize - 1).copied().unwrap_or("");
            let shown = window(src, 0, MAX_WIDTH);
            let _ = writeln!(out, "{line:>pad$} | {shown}");
        }
        previous = line;
        let col = col.max(1) as usize;
        if col > MAX_WIDTH {
            let _ = writeln!(out, "{blank} | (columna {col}) {text}");
            continue;
        }
        let len = len.min(MAX_WIDTH + 1 - col).max(1);
        let tick = if main { "^" } else { "-" };
        let row = format!("{}{} {text}", " ".repeat(col - 1), tick.repeat(len));
        let _ = writeln!(out, "{blank} | {}", row.trim_end());
    }
    if let Some(h) = &d.hint {
        let _ = writeln!(out, "{blank} |");
        let mut parts = h.lines();
        let _ = writeln!(out, "{blank} = pista: {}", parts.next().unwrap_or(""));
        for p in parts {
            let _ = writeln!(out, "{blank}          {p}");
        }
    }
}

/// Parte visible de una línea; las tabulaciones ocupan una columna para no descuadrar.
fn window(src: &str, from: usize, width: usize) -> String {
    let mut chars = src.chars().skip(from);
    let mut text: String = chars
        .by_ref()
        .take(width)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

/// Caracteres que subraya un tramo dentro de su primera línea.
fn underline_len(s: &Span, lines: &[&str]) -> usize {
    let bytes = s.end.saturating_sub(s.start) as usize;
    let Some(line) = lines.get((s.line as usize).wrapping_sub(1)) else {
        return 1;
    };
    let from = s.col.saturating_sub(1) as usize;
    let mut used = 0;
    let mut n = 0;
    for c in line.chars().skip(from) {
        if used >= bytes {
            break;
        }
        used += c.len_utf8();
        n += 1;
    }
    n.max(1)
}
