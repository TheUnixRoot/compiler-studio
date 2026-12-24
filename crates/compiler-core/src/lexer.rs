//! Análisis léxico de Mini-Rust.

use crate::diag::{Diagnostic, Diagnostics};
use crate::span::Span;
use std::sync::Arc;

/// Longitud máxima de un identificador.
pub const MAX_IDENT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntSuffix {
    I32,
    U32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(Arc<str>),
    /// Palabra reservada.
    Kw(&'static str),
    /// Signo de puntuación u operador.
    P(&'static str),
    Int(u32, Option<IntSuffix>),
    Str(Arc<str>),
    Char(char),
    Eof,
}

impl Tok {
    /// Cómo nombrar el token en un mensaje.
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(s) => format!("el identificador `{s}`"),
            Tok::Kw(s) => format!("la palabra reservada `{s}`"),
            Tok::P(s) => format!("`{s}`"),
            Tok::Int(v, _) => format!("el número `{v}`"),
            Tok::Str(_) => "una cadena".into(),
            Tok::Char(_) => "un carácter".into(),
            Tok::Eof => "el final del fichero".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

const KEYWORDS: &[&str] = &[
    "as", "bool", "break", "const", "continue", "else", "enum", "false", "fn", "for", "i32", "if",
    "in", "let", "loop", "match", "mut", "return", "struct", "true", "u32", "while", "pub",
];

/// Palabras de Rust que Mini-Rust no admite, con una alternativa.
const UNSUPPORTED: &[(&str, &str)] = &[
    (
        "impl",
        "Mini-Rust no tiene métodos: usa funciones libres que reciban `&Struct` o `&mut Struct`",
    ),
    (
        "trait",
        "Mini-Rust no tiene traits: usa un `enum` y `match`",
    ),
    (
        "use",
        "no hay módulos ni biblioteca estándar: todo va en un único fichero",
    ),
    ("mod", "no hay módulos: todo va en un único fichero"),
    (
        "static",
        "usa `const` para datos constantes o pasa el estado por `&mut`",
    ),
    (
        "unsafe",
        "no hace falta: `mmio_read` y `mmio_write` son funciones seguras",
    ),
    ("type", "no hay alias de tipos: escribe el tipo completo"),
    ("where", "no hay genéricos ni cláusulas `where`"),
    ("async", "no hay código asíncrono"),
    ("await", "no hay código asíncrono"),
    ("dyn", "no hay traits ni despacho dinámico: usa un `enum`"),
    ("move", "no hay closures"),
    ("ref", "usa `&` sobre la expresión del `match`"),
    ("self", "no hay métodos"),
    ("Self", "no hay métodos"),
    ("super", "no hay módulos"),
    ("crate", "no hay módulos"),
    ("extern", "no hay enlace con código externo"),
];

const PUNCT: &[&str] = &[
    "<<=", ">>=", "..=", "...", "&&", "||", "==", "!=", "<=", ">=", "<<", ">>", "+=", "-=", "*=",
    "/=", "%=", "&=", "|=", "^=", "->", "=>", "::", "..", "+", "-", "*", "/", "%", "&", "|", "^",
    "!", "=", "<", ">", "(", ")", "{", "}", "[", "]", ",", ";", ":", ".", "#", "?", "@",
];

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: u32,
    col: u32,
    diags: &'a mut Diagnostics,
}

/// Convierte el fuente en tokens. El último es siempre [`Tok::Eof`].
pub fn lex(src: &str, diags: &mut Diagnostics) -> Vec<Token> {
    let mut lx = Lexer {
        src,
        pos: 0,
        line: 1,
        col: 1,
        diags,
    };
    if src.starts_with('\u{feff}') {
        lx.pos = '\u{feff}'.len_utf8();
    }
    let mut out = Vec::new();
    while !lx.diags.full() {
        lx.skip_trivia();
        let start = lx.mark();
        if lx.peek().is_none() {
            break;
        }
        if let Some(tok) = lx.token(start) {
            out.push(Token {
                tok,
                span: lx.since(start),
            });
        }
    }
    let at = lx.mark();
    out.push(Token {
        tok: Tok::Eof,
        span: at,
    });
    out
}

impl Lexer<'_> {
    fn rest(&self) -> &str {
        self.src.get(self.pos..).unwrap_or("")
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn peek_at(&self, n: usize) -> Option<char> {
        self.rest().chars().nth(n)
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }
    fn mark(&self) -> Span {
        Span {
            line: self.line,
            col: self.col,
            start: self.pos as u32,
            end: self.pos as u32,
        }
    }
    fn since(&self, start: Span) -> Span {
        Span {
            end: self.pos as u32,
            ..start
        }
    }
    fn take_while(&mut self, f: impl Fn(char) -> bool) -> String {
        let mut s = String::new();
        while let Some(c) = self.peek().filter(|c| f(*c)) {
            s.push(c);
            self.bump();
        }
        s
    }

    fn skip_trivia(&mut self) {
        loop {
            match (self.peek(), self.peek_at(1)) {
                (Some(c), _) if c.is_whitespace() => {
                    self.bump();
                }
                (Some('/'), Some('/')) => {
                    self.take_while(|c| c != '\n');
                }
                (Some('/'), Some('*')) => self.block_comment(),
                _ => return,
            }
        }
    }

    /// Los comentarios `/* */` se anidan, como en Rust.
    fn block_comment(&mut self) {
        let start = self.mark();
        self.bump();
        self.bump();
        let open = self.since(start);
        let mut depth = 1u32;
        while depth > 0 {
            match (self.bump(), self.peek()) {
                (None, _) => {
                    self.diags.push(
                        Diagnostic::error("E0758", open, "comentario de bloque sin cerrar")
                            .label("se abre aquí")
                            .hint("cada `/*` necesita su `*/`"),
                    );
                    return;
                }
                (Some('*'), Some('/')) => {
                    self.bump();
                    depth -= 1;
                }
                (Some('/'), Some('*')) => {
                    self.bump();
                    depth += 1;
                }
                _ => {}
            }
        }
    }

    fn token(&mut self, start: Span) -> Option<Tok> {
        let c = self.peek()?;
        if c.is_ascii_digit() {
            return self.number(start);
        }
        if c.is_alphabetic() || c == '_' {
            return self.word(start);
        }
        if c == '"' {
            return self.string(start);
        }
        if c == '\'' {
            return self.char_or_lifetime(start);
        }
        if let Some(p) = PUNCT.iter().find(|p| self.rest().starts_with(**p)) {
            for _ in 0..p.len() {
                self.bump();
            }
            return Some(Tok::P(p));
        }
        self.bump();
        let shown = if c.is_control() { '\u{fffd}' } else { c };
        self.diags.push(
            Diagnostic::error(
                "L0001",
                self.since(start),
                format!("carácter inesperado: `{shown}`"),
            )
            .label("no forma parte de Mini-Rust"),
        );
        None
    }

    fn word(&mut self, start: Span) -> Option<Tok> {
        let w = self.take_while(|c| c.is_alphanumeric() || c == '_');
        let span = self.since(start);
        if w.chars().count() > MAX_IDENT {
            let head: String = w.chars().take(16).collect();
            self.diags.push(
                Diagnostic::error(
                    "L0002",
                    span,
                    format!("identificador demasiado largo: `{head}…`"),
                )
                .label(format!("el máximo son {MAX_IDENT} caracteres")),
            );
            return Some(Tok::Ident(head.into()));
        }
        if let Some(k) = KEYWORDS.iter().find(|k| **k == w) {
            return Some(Tok::Kw(k));
        }
        if let Some((_, hint)) = UNSUPPORTED.iter().find(|(k, _)| *k == w) {
            self.diags.push(
                Diagnostic::error("L0003", span, format!("`{w}` no existe en Mini-Rust"))
                    .label("palabra reservada de Rust sin soporte")
                    .hint(*hint),
            );
        }
        Some(Tok::Ident(w.into()))
    }

    fn number(&mut self, start: Span) -> Option<Tok> {
        let radix = match (self.peek(), self.peek_at(1)) {
            (Some('0'), Some('x')) => 16,
            (Some('0'), Some('b')) => 2,
            (Some('0'), Some('o')) => 8,
            _ => 10,
        };
        if radix != 10 {
            self.bump();
            self.bump();
        }
        let text = self.take_while(|c| c.is_ascii_alphanumeric() || c == '_');
        let (digits, suffix) = if let Some(d) = text.strip_suffix("i32") {
            (d, Some(IntSuffix::I32))
        } else if let Some(d) = text.strip_suffix("u32") {
            (d, Some(IntSuffix::U32))
        } else {
            (text.as_str(), None)
        };
        if radix == 10
            && self.peek() == Some('.')
            && self.peek_at(1).is_some_and(|c| c.is_ascii_digit())
        {
            self.bump();
            self.take_while(|c| c.is_ascii_alphanumeric() || c == '_');
            self.diags.push(
                Diagnostic::error(
                    "L0004",
                    self.since(start),
                    "no hay números en coma flotante",
                )
                .label("los tipos numéricos son `i32` y `u32`")
                .hint("usa aritmética entera o de coma fija"),
            );
            return Some(Tok::Int(0, None));
        }
        let span = self.since(start);
        let clean: String = digits.chars().filter(|c| *c != '_').collect();
        if clean.is_empty() || !clean.chars().all(|c| c.is_digit(radix)) {
            self.diags.push(
                Diagnostic::error("L0005", span, "literal numérico no válido")
                    .label(format!("dígitos no válidos en base {radix}"))
                    .hint("los únicos sufijos admitidos son `i32` y `u32`"),
            );
            return Some(Tok::Int(0, suffix));
        }
        match u32::from_str_radix(&clean, radix) {
            Ok(v) => Some(Tok::Int(v, suffix)),
            Err(_) => {
                self.diags.push(
                    Diagnostic::error("L0006", span, "el literal no cabe en 32 bits")
                        .label("fuera de rango para `i32` y `u32`")
                        .hint("`i32` llega a 2147483647 y `u32` a 4294967295"),
                );
                Some(Tok::Int(0, suffix))
            }
        }
    }

    /// Interpreta lo que sigue a una barra invertida.
    fn escape(&mut self, start: Span) -> Option<char> {
        let c = self.bump();
        let bad = |lx: &mut Self, msg: &str| {
            let span = lx.since(start);
            lx.diags.push(
                Diagnostic::error("L0007", span, msg)
                    .hint(r#"se admiten \n \r \t \\ \' \" \0 \x41 y \u{1F980}"#),
            );
            None
        };
        match c {
            Some('n') => Some('\n'),
            Some('r') => Some('\r'),
            Some('t') => Some('\t'),
            Some('0') => Some('\0'),
            Some(c @ ('\\' | '\'' | '"')) => Some(c),
            Some('x') => {
                let mut v = 0;
                for _ in 0..2 {
                    match self.peek().and_then(|c| c.to_digit(16)) {
                        Some(d) => {
                            v = v * 16 + d;
                            self.bump();
                        }
                        None => return bad(self, "`\\x` necesita dos dígitos hexadecimales"),
                    }
                }
                if v > 0x7F {
                    return bad(self, "`\\x` solo llega a 7F en cadenas y caracteres");
                }
                char::from_u32(v)
            }
            Some('u') if self.peek() == Some('{') => {
                self.bump();
                let hex = self.take_while(|c| c.is_ascii_hexdigit() || c == '_');
                let hex: String = hex.chars().filter(|c| *c != '_').collect();
                let closed = self.peek() == Some('}');
                if closed {
                    self.bump();
                }
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(c) if closed => Some(c),
                    _ => bad(self, "secuencia `\\u{…}` no válida"),
                }
            }
            _ => bad(self, "secuencia de escape desconocida"),
        }
    }

    fn string(&mut self, start: Span) -> Option<Tok> {
        self.bump();
        let open = self.since(start);
        let mut s = String::new();
        loop {
            let at = self.mark();
            match self.bump() {
                None => {
                    self.diags.push(
                        Diagnostic::error("E0765", open, "cadena sin cerrar")
                            .label("se abre aquí y no termina")
                            .hint("falta la comilla `\"` de cierre"),
                    );
                    break;
                }
                Some('"') => break,
                Some('\\') if matches!(self.peek(), Some('\n' | '\r')) => {
                    // Una barra al final de línea une con la siguiente, sin su sangría.
                    self.take_while(char::is_whitespace);
                }
                Some('\\') => match self.escape(at) {
                    Some('\0') => self.zero_in_string(at),
                    // Un fin de línea de Windows cuenta como uno solo.
                    Some('\r') if self.peek() == Some('\n') => {}
                    c => s.extend(c),
                },
                Some('\0') => self.zero_in_string(at),
                // Un fin de línea de Windows cuenta como uno solo.
                Some('\r') if self.peek() == Some('\n') => {}
                Some(c) => s.push(c),
            }
        }
        Some(Tok::Str(s.into()))
    }

    fn zero_in_string(&mut self, at: Span) {
        let span = self.since(at);
        self.diags.push(
            Diagnostic::error(
                "L0008",
                span,
                "una cadena no puede contener el carácter cero",
            )
            .label("las cadenas de `.rodata` terminan en el primer cero")
            .hint("quítalo de la cadena, o imprímelo aparte con `print_char(0)`"),
        );
    }

    fn char_or_lifetime(&mut self, start: Span) -> Option<Tok> {
        self.bump();
        let first = self.peek();
        let is_name = first.is_some_and(|c| c.is_alphabetic() || c == '_');
        if is_name && self.peek_at(1) != Some('\'') {
            self.take_while(|c| c.is_alphanumeric() || c == '_');
            self.diags.push(
                Diagnostic::error("L0009", self.since(start), "no hay lifetimes explícitos")
                    .label("quita esta anotación")
                    .hint("en Mini-Rust las referencias solo viven dentro de su ámbito léxico"),
            );
            return None;
        }
        let c = match self.bump() {
            Some('\\') => self.escape(start),
            Some(c) if c != '\'' && c != '\n' => Some(c),
            _ => None,
        };
        if self.peek() == Some('\'') {
            self.bump();
            if let Some(c) = c {
                return Some(Tok::Char(c));
            }
            return Some(Tok::Char(' '));
        }
        self.diags.push(
            Diagnostic::error("E0762", self.since(start), "literal de carácter sin cerrar")
                .label("falta la comilla `'` de cierre"),
        );
        Some(Tok::Char(' '))
    }
}
