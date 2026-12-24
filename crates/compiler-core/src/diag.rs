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
    /// Todo error lleva una pista: si no tiene una propia, la habitual para su código.
    pub fn complete(mut self) -> Self {
        if self.is_error() && self.hint.is_none() {
            self.hint = Some(usual_hint(&self.code).to_owned());
        }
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
    pub fn errors(&self) -> usize {
        self.errors
    }
    /// Ya no se guardarán más errores: no merece la pena seguir analizando.
    pub fn full(&self) -> bool {
        self.errors >= MAX_ERRORS
    }
    /// Lista ordenada por posición, con los errores delante de los avisos.
    pub fn into_vec(mut self) -> Vec<Diagnostic> {
        self.list
            .sort_by_key(|d| (!d.is_error(), d.span.start, d.span.end));
        self.list.into_iter().map(Diagnostic::complete).collect()
    }
}

fn usual_hint(code: &str) -> &'static str {
    match code {
        "E0015" => "escribe un literal o una operación entre constantes",
        "E0023" => "escribe la variante como en su definición: `A` o `B(x)`",
        "E0030" => "intercambia los extremos",
        "E0061" => "compara la llamada con la definición",
        "E0062" => "borra uno de los dos",
        "E0063" => "añade los que faltan con un valor inicial, por ejemplo `0`",
        "E0070" => "a la izquierda de `=` va una variable, un campo o un elemento de array",
        "E0080" => "corrige el valor: esta operación fallaría siempre",
        "E0268" => "usa `return` para salir de la función, o mete el código en un bucle",
        "E0277" => "convierte el valor con `as i32` o `as u32`",
        "E0308" => "cambia la expresión o el tipo; entre enteros puedes convertir con `as`",
        "E0369" => "los dos operandos deben ser del mismo tipo; entre enteros convierte uno con `as`",
        "E0382" => "usa el valor antes de moverlo, o pásalo por referencia con `&`",
        "E0384" | "E0594" | "E0596" => "declara la variable con `let mut` o recibe un `&mut`",
        "E0391" => "da a una de ellas un valor que no dependa de las demás",
        "E0412" => "los tipos básicos son `i32`, `u32` y `bool`; los demás se definen con `struct` o `enum`",
        "E0415" | "E0428" => "cambia el nombre de uno de los dos",
        "E0422" => "defínelo con `struct Nombre { campo: i32 }`",
        "E0425" => "comprueba cómo está escrito y que esté declarado en este bloque o en uno exterior",
        "E0433" => "defínelo con `enum Nombre { A, B }`",
        "E0435" => "usa un literal u otra `const`",
        "E0560" | "E0599" => "comprueba el nombre en la definición del tipo",
        "E0572" => "mueve el `return` dentro de una función",
        "E0580" => "para los datos de entrada usa constantes o `mmio_read`",
        "E0600" => "`-` es para `i32`; `!`, para enteros y `bool`",
        "E0605" => "`as` convierte entre `i32`, `u32`, `bool` y enums sin datos",
        "E0608" => "solo se indexan los arrays `[T; N]` y las referencias a arrays",
        "E0610" => "comprueba el tipo de la expresión de la izquierda",
        "E0614" => "quita el `*`",
        "E0618" => "escribe el nombre de una `fn` del programa",
        "E0762" => "un carácter se escribe `'a'`; para texto usa comillas dobles",
        "ICE" => "avísanos con el programa que lo provoca",
        "L0001" => "bórralo; a veces se cuela al copiar texto de otro sitio",
        "L0002" => "usa un nombre más corto",
        "L0006" => "usa un valor que quepa en el tipo",
        "P0001" => "revisa si antes falta un `;`, una coma, un operador o un paréntesis",
        "P0003" => "pon `#[derive(Clone, Copy)]` justo encima de un `struct` o de un `enum`",
        "P0005" => "por ejemplo, `const N: i32 = 8;`",
        "P0006" => "añade la `}` que falta",
        "S0001" => "agrupa funciones parecidas en una sola con un parámetro más",
        "S0002" => "añade al menos una variante",
        "S0003" => "usa `i32`, `u32`, `bool`, un array, un `struct` o un `enum`",
        "S0004" => "usa una longitud de 1 o más",
        "S0007" => "usa `_` y, dentro de la rama, la variable original",
        "T0004" => "reduce el programa: suele deberse a mucho código repetido",
        _ => "Mini-Rust es un subconjunto de Rust: consulta la referencia del lenguaje en el README",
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
    // Columnas ocultas a la izquierda: en las líneas muy largas se empieza un poco antes de la
    // marca principal o, si está en otra línea, de la primera.
    let mut from = 0;
    for (i, m) in marks.iter().enumerate() {
        let (line, col, len, main, text) = *m;
        if line != previous {
            if i > 0 && line > previous + 1 {
                out.push_str("...\n");
            }
            let src = lines.get(line as usize - 1).copied().unwrap_or("");
            let here = marks.iter().filter(|m| m.0 == line);
            let anchor = here.map(|m| (!m.3, m.1)).min().map_or(1, |m| m.1) as usize;
            from = if anchor + 20 > MAX_WIDTH {
                anchor - 40
            } else {
                0
            };
            let shown = window(src, from, MAX_WIDTH);
            let _ = writeln!(out, "{line:>pad$} | {shown}");
        }
        previous = line;
        // La elipsis inicial ocupa una columna.
        let hidden = from > 0 && col as usize <= from;
        let col = (col.max(1) as usize).saturating_sub(from) + (from > 0) as usize;
        if hidden || col > MAX_WIDTH {
            let _ = writeln!(out, "{blank} | (columna {}) {text}", m.1);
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
    let mut text = String::from(if from > 0 { "…" } else { "" });
    text.extend(
        chars
            .by_ref()
            .take(width)
            .map(|c| if c.is_control() { ' ' } else { c }),
    );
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
