//! Parser recursivo descendente, con Pratt para las expresiones binarias.

use crate::ast::*;
use crate::diag::{Diagnostic, Diagnostics};
use crate::lexer::{IntSuffix, Tok, Token};
use crate::span::Span;

/// Anidamiento máximo de paréntesis, bloques y tipos.
pub const MAX_NESTING: u32 = 96;
/// Altura máxima del árbol: acota también cadenas largas como `a + b + c + …`.
pub const MAX_HEIGHT: u32 = 256;

/// El error ya está en `diags`: solo queda recuperarse.
struct Failed;
type R<T> = Result<T, Failed>;

struct Parser<'a> {
    toks: &'a [Token],
    pos: usize,
    depth: u32,
    /// Llaves abiertas hasta aquí, para saber al recuperarse cuántas quedan por cerrar.
    braces: u32,
    /// Dentro de la condición de `if`/`while`/`match`, `Nombre {` abre el cuerpo y no un literal.
    no_struct: bool,
    diags: &'a mut Diagnostics,
}

pub fn parse(toks: &[Token], diags: &mut Diagnostics) -> Program {
    let mut p = Parser {
        toks,
        pos: 0,
        depth: 0,
        braces: 0,
        no_struct: false,
        diags,
    };
    let mut items = Vec::new();
    let mut broken = false;
    while !p.at_end() && !p.diags.full() {
        // Tras un elemento con errores, lo que quede suelto suele ser su resto.
        if broken && !p.at_item() {
            p.skip_to_item();
            continue;
        }
        let before = p.pos;
        p.depth = 0;
        p.braces = 0;
        p.no_struct = false;
        match p.item() {
            Ok(Some(i)) => items.push(i),
            Ok(None) => {}
            Err(Failed) => {
                broken = true;
                if p.pos == before {
                    p.pos += 1;
                }
                p.skip_to_item();
            }
        }
    }
    Program { items }
}

/// Precedencia y operador de un token binario. A mayor número, más ligadura.
fn binary_power(t: &Tok) -> Option<(u8, Infix)> {
    use BinOp::*;
    let Tok::P(p) = t else {
        return (*t == Tok::Kw("as")).then_some((12, Infix::Cast));
    };
    Some(match *p {
        "*" => (11, Infix::Bin(Mul)),
        "/" => (11, Infix::Bin(Div)),
        "%" => (11, Infix::Bin(Rem)),
        "+" => (10, Infix::Bin(Add)),
        "-" => (10, Infix::Bin(Sub)),
        "<<" => (9, Infix::Bin(Shl)),
        ">>" => (9, Infix::Bin(Shr)),
        "&" => (8, Infix::Bin(And)),
        "^" => (7, Infix::Bin(Xor)),
        "|" => (6, Infix::Bin(Or)),
        "==" => (5, Infix::Bin(Eq)),
        "!=" => (5, Infix::Bin(Ne)),
        "<" => (5, Infix::Bin(Lt)),
        "<=" => (5, Infix::Bin(Le)),
        ">" => (5, Infix::Bin(Gt)),
        ">=" => (5, Infix::Bin(Ge)),
        "&&" => (4, Infix::AndAnd),
        "||" => (3, Infix::OrOr),
        "=" => (1, Infix::Assign),
        "+=" => (1, Infix::AssignOp(Add)),
        "-=" => (1, Infix::AssignOp(Sub)),
        "*=" => (1, Infix::AssignOp(Mul)),
        "/=" => (1, Infix::AssignOp(Div)),
        "%=" => (1, Infix::AssignOp(Rem)),
        "&=" => (1, Infix::AssignOp(And)),
        "|=" => (1, Infix::AssignOp(Or)),
        "^=" => (1, Infix::AssignOp(Xor)),
        "<<=" => (1, Infix::AssignOp(Shl)),
        ">>=" => (1, Infix::AssignOp(Shr)),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Infix {
    Bin(BinOp),
    AndAnd,
    OrOr,
    Assign,
    AssignOp(BinOp),
    Cast,
}

impl Parser<'_> {
    // --- Utilidades ---------------------------------------------------------

    fn tok(&self) -> &Tok {
        self.toks.get(self.pos).map_or(&Tok::Eof, |t| &t.tok)
    }
    fn tok_at(&self, n: usize) -> &Tok {
        self.toks.get(self.pos + n).map_or(&Tok::Eof, |t| &t.tok)
    }
    fn span(&self) -> Span {
        let last = self.toks.last();
        self.toks
            .get(self.pos)
            .or(last)
            .map_or(Span::default(), |t| t.span)
    }
    fn prev_span(&self) -> Span {
        let i = self.pos.saturating_sub(1);
        self.toks.get(i).map_or(Span::default(), |t| t.span)
    }
    fn prev_end(&self) -> Span {
        let i = self.pos.saturating_sub(1);
        self.toks.get(i).map_or(Span::default(), |t| t.end)
    }
    fn at_end(&self) -> bool {
        *self.tok() == Tok::Eof
    }
    fn is(&self, p: &str) -> bool {
        matches!(self.tok(), Tok::P(q) if *q == p)
    }
    fn is_kw(&self, k: &str) -> bool {
        matches!(self.tok(), Tok::Kw(q) if *q == k)
    }
    fn eat(&mut self, p: &str) -> bool {
        let hit = self.is(p);
        if hit {
            self.count_brace();
        }
        self.pos += hit as usize;
        hit
    }
    fn count_brace(&mut self) {
        if self.is("{") {
            self.braces += 1;
        } else if self.is("}") {
            self.braces = self.braces.saturating_sub(1);
        }
    }
    fn eat_kw(&mut self, k: &str) -> bool {
        let hit = self.is_kw(k);
        self.pos += hit as usize;
        hit
    }
    fn fail<T>(&mut self, d: Diagnostic) -> R<T> {
        self.diags.push(d);
        Err(Failed)
    }
    fn unexpected<T>(&mut self, wanted: &str) -> R<T> {
        let found = self.tok().describe();
        let d = Diagnostic::error(
            "P0001",
            self.span(),
            format!("se esperaba {wanted} y se encontró {found}"),
        )
        .label(format!("se esperaba {wanted}"));
        self.fail(d)
    }
    fn expect(&mut self, p: &str) -> R<Span> {
        if self.eat(p) {
            return Ok(self.prev_span());
        }
        // Para un separador que falta es más claro señalar el final de lo anterior.
        if matches!(p, ";" | ")" | "]" | ",") && self.pos > 0 {
            let found = self.tok().describe();
            let next = self.span();
            let d = Diagnostic::error(
                "P0001",
                self.prev_end(),
                format!("se esperaba `{p}` y se encontró {found}"),
            )
            .label(format!("falta `{p}` aquí"))
            .also(next, "antes de este símbolo");
            return self.fail(d);
        }
        self.unexpected(&format!("`{p}`"))
    }
    /// Coma entre campos o variantes. Si lo que hay es otro nombre, lo que falta es la coma.
    fn comma(&mut self) -> R<bool> {
        if matches!(self.tok(), Tok::Ident(_) | Tok::Kw("pub")) {
            self.expect(",")?;
        }
        Ok(self.eat(","))
    }
    /// Abre un nivel de anidamiento; hay que cerrarlo con `self.depth -= 1`.
    fn enter(&mut self) -> R<()> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            let d = Diagnostic::error("P0002", self.span(), "código demasiado anidado")
                .label(format!("el máximo son {MAX_NESTING} niveles"))
                .hint("extrae parte de la expresión a variables o funciones");
            return self.fail(d);
        }
        Ok(())
    }
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        self.enter()?;
        let r = f(self);
        self.depth -= 1;
        r
    }
    fn mk(&mut self, kind: ExprKind, span: Span) -> R<Expr> {
        let e = Expr::new(kind, span);
        if e.height > MAX_HEIGHT {
            let d = Diagnostic::error("P0002", span, "expresión demasiado larga")
                .label(format!("supera {MAX_HEIGHT} operaciones encadenadas"))
                .hint("divídela en varias variables `let`");
            return self.fail(d);
        }
        Ok(e)
    }
    fn ident(&mut self, what: &str) -> R<Ident> {
        if let Tok::Ident(name) = self.tok() {
            let id = Ident {
                name: name.clone(),
                span: self.span(),
            };
            self.pos += 1;
            return Ok(id);
        }
        self.unexpected(what)
    }

    fn at_item(&self) -> bool {
        self.is("#")
            || matches!(
                self.tok(),
                Tok::Kw("pub" | "fn" | "struct" | "enum" | "const")
            )
    }

    /// Salta hasta el siguiente elemento de nivel superior.
    fn skip_to_item(&mut self) {
        while !self.at_end() {
            if let Tok::Kw("fn" | "struct" | "enum" | "const") = self.tok() {
                return;
            }
            self.pos += 1;
        }
    }

    /// Salta hasta después de la sentencia con errores: hasta su `;` o hasta cerrar la última de
    /// sus llaves. `open` son las llaves que había abiertas al empezarla.
    fn recover_stmt(&mut self, open: u32) {
        while !self.at_end() {
            let inside = self.braces > open;
            match self.tok() {
                Tok::P(";") if !inside => {
                    self.pos += 1;
                    return;
                }
                Tok::P("}") if !inside => return,
                Tok::Kw("fn" | "struct" | "enum") => return,
                _ => {}
            }
            self.count_brace();
            self.pos += 1;
            if inside && self.braces == open && !self.continues() {
                return;
            }
        }
    }

    /// El token no puede empezar una sentencia: continúa la anterior.
    fn continues(&self) -> bool {
        match self.tok() {
            Tok::P(p) => !matches!(*p, "{" | "}" | "(" | "[" | "-" | "!" | "*" | "&"),
            t => matches!(t, Tok::Kw("else" | "as")),
        }
    }

    // --- Elementos de nivel superior ----------------------------------------

    fn item(&mut self) -> R<Option<Item>> {
        let mut copy = false;
        while self.is("#") {
            copy |= self.attribute()?;
        }
        if self.at_end() {
            return Ok(None);
        }
        self.eat_kw("pub");
        let attr_misused = copy && !self.is_kw("struct") && !self.is_kw("enum");
        if attr_misused {
            let d = Diagnostic::error("P0003", self.span(), "`derive` solo se aplica a tipos")
                .label("se esperaba `struct` o `enum`");
            return self.fail(d);
        }
        if self.eat_kw("fn") {
            return self.function().map(|f| Some(Item::Fn(f)));
        }
        if self.eat_kw("struct") {
            return self.structure(copy).map(|s| Some(Item::Struct(s)));
        }
        if self.eat_kw("enum") {
            return self.enumeration(copy).map(|e| Some(Item::Enum(e)));
        }
        if self.eat_kw("const") {
            return self.constant().map(|c| Some(Item::Const(c)));
        }
        self.unexpected("`fn`, `struct`, `enum` o `const`")
    }

    /// Atributos: devuelve si es un `derive` que incluye `Copy`.
    fn attribute(&mut self) -> R<bool> {
        let start = self.span();
        self.expect("#")?;
        self.eat("!");
        self.expect("[")?;
        let name = self.ident("el nombre del atributo")?;
        let mut words: Vec<Ident> = Vec::new();
        if self.eat("(") {
            while !self.is(")") {
                words.push(self.ident("un nombre")?);
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(")")?;
        }
        let end = self.expect("]")?;
        match &*name.name {
            "no_std" | "no_main" | "no_mangle" | "inline" | "allow" | "panic_handler" => Ok(false),
            "derive" => {
                let bad = words
                    .iter()
                    .find(|w| !matches!(&*w.name, "Clone" | "Copy" | "Debug"));
                if let Some(w) = bad {
                    let d = Diagnostic::error(
                        "P0003",
                        w.span,
                        format!("no se puede derivar `{}`", w.name),
                    )
                    .label("solo se admiten `Clone`, `Copy` y `Debug`")
                    .hint("no hay traits: compara o recorre los campos a mano");
                    return self.fail(d);
                }
                Ok(words.iter().any(|w| &*w.name == "Copy"))
            }
            other => {
                let d = Diagnostic::error(
                    "P0003",
                    start.to(end),
                    format!("atributo desconocido: `{other}`"),
                )
                .label("Mini-Rust no lo admite")
                .hint("se admiten `#![no_std]`, `#![no_main]`, `#[inline]` y `#[derive(Clone, Copy)]`");
                self.fail(d)
            }
        }
    }

    fn no_generics(&mut self) -> R<()> {
        if self.is("<") {
            let d = Diagnostic::error("P0004", self.span(), "Mini-Rust no tiene genéricos")
                .label("quita los parámetros de tipo")
                .hint("escribe una versión para cada tipo concreto");
            return self.fail(d);
        }
        Ok(())
    }

    fn function(&mut self) -> R<FnDecl> {
        let name = self.ident("el nombre de la función")?;
        self.no_generics()?;
        self.expect("(")?;
        let mut params = Vec::new();
        while !self.is(")") {
            let mutable = self.eat_kw("mut");
            let name = self.ident("el nombre de un parámetro")?;
            self.expect(":")?;
            let ty = self.ty()?;
            params.push(Param { mutable, name, ty });
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;
        let ret = if self.eat("->") {
            Some(self.ty()?)
        } else {
            None
        };
        let body = self.block()?;
        Ok(FnDecl {
            name,
            params,
            ret,
            body,
        })
    }

    fn structure(&mut self, copy: bool) -> R<StructDecl> {
        let name = self.ident("el nombre del struct")?;
        self.no_generics()?;
        if self.is("(") || self.is(";") {
            let d = Diagnostic::error(
                "P0004",
                self.span(),
                "solo hay structs con campos con nombre",
            )
            .label("se esperaba `{`")
            .hint("escribe `struct Nombre { campo: i32 }`");
            return self.fail(d);
        }
        self.expect("{")?;
        let mut fields = Vec::new();
        while !self.is("}") {
            self.eat_kw("pub");
            let f = self.ident("el nombre de un campo")?;
            self.expect(":")?;
            fields.push((f, self.ty()?));
            if !self.comma()? {
                break;
            }
        }
        self.expect("}")?;
        Ok(StructDecl { name, fields, copy })
    }

    fn enumeration(&mut self, copy: bool) -> R<EnumDecl> {
        let name = self.ident("el nombre del enum")?;
        self.no_generics()?;
        self.expect("{")?;
        let mut variants = Vec::new();
        while !self.is("}") {
            let v = self.ident("el nombre de una variante")?;
            let mut payload = None;
            if self.eat("(") {
                payload = Some(self.ty()?);
                self.eat(",");
                if !self.is(")") {
                    let d = Diagnostic::error(
                        "P0004",
                        self.span(),
                        "una variante lleva como mucho un dato escalar",
                    )
                    .label("sobra este dato")
                    .hint("usa un `struct` aparte o empaqueta los valores en un `u32`");
                    return self.fail(d);
                }
                self.expect(")")?;
            } else if self.is("{") || self.is("=") {
                let d = Diagnostic::error(
                    "P0004",
                    self.span(),
                    "solo hay variantes simples `A` o con un dato `B(i32)`",
                )
                .label("no admitido en Mini-Rust")
                .hint("si necesitas más datos, guárdalos en un `struct` junto al enum");
                return self.fail(d);
            }
            variants.push(Variant { name: v, payload });
            if !self.comma()? {
                break;
            }
        }
        self.expect("}")?;
        Ok(EnumDecl {
            name,
            variants,
            copy,
        })
    }

    fn constant(&mut self) -> R<ConstDecl> {
        let name = self.ident("el nombre de la constante")?;
        if self.is("=") {
            let d = Diagnostic::error(
                "P0005",
                name.span,
                format!("falta el tipo de la constante `{}`", name.name),
            )
            .label("escribe `NOMBRE: tipo`");
            return self.fail(d);
        }
        self.expect(":")?;
        let ty = self.ty()?;
        self.expect("=")?;
        let value = self.expr()?;
        self.expect(";")?;
        Ok(ConstDecl { name, ty, value })
    }

    fn ty(&mut self) -> R<TypeExpr> {
        self.nested(|p| p.ty_inner())
    }

    fn ty_inner(&mut self) -> R<TypeExpr> {
        let start = self.span();
        let kind = if self.eat_kw("i32") {
            TypeKind::I32
        } else if self.eat_kw("u32") {
            TypeKind::U32
        } else if self.eat_kw("bool") {
            TypeKind::Bool
        } else if self.eat("(") {
            if !self.is(")") {
                let d = Diagnostic::error("P0004", self.span(), "Mini-Rust no tiene tuplas")
                    .label("solo existe el tipo unidad `()`")
                    .hint("agrupa los valores en un `struct`");
                return self.fail(d);
            }
            self.pos += 1;
            TypeKind::Unit
        } else if self.eat("[") {
            let elem = self.ty()?;
            if self.is("]") {
                let d = Diagnostic::error("P0004", self.span(), "no hay slices `[T]`")
                    .label("falta el tamaño")
                    .hint("los arrays tienen tamaño fijo: `[i32; 8]`");
                return self.fail(d);
            }
            self.expect(";")?;
            let len = self.expr()?;
            self.expect("]")?;
            TypeKind::Array(Box::new(elem), Box::new(len))
        } else if self.is("&") || self.is("&&") {
            if self.is("&&") {
                let d = Diagnostic::error("P0004", start, "no hay referencias a referencias")
                    .label("usa un solo `&`")
                    .hint("una referencia ya da acceso al valor: quita el `&` que sobra");
                return self.fail(d);
            }
            self.pos += 1;
            let mutable = self.eat_kw("mut");
            let inner = self.ty()?;
            if matches!(&inner.kind, TypeKind::Named(n) if &**n == "str") {
                TypeKind::Str
            } else {
                TypeKind::Ref(mutable, Box::new(inner))
            }
        } else {
            let name = self.ident("un tipo")?;
            self.no_generics()?;
            TypeKind::Named(name.name)
        };
        Ok(TypeExpr {
            kind,
            span: start.to(self.prev_span()),
        })
    }

    // --- Sentencias ----------------------------------------------------------

    fn block(&mut self) -> R<Block> {
        self.enter()?;
        let saved = std::mem::replace(&mut self.no_struct, false);
        let r = self.block_inner();
        self.no_struct = saved;
        self.depth -= 1;
        r
    }

    fn block_inner(&mut self) -> R<Block> {
        let start = self.expect("{")?;
        let open = self.braces;
        let mut stmts = Vec::new();
        let mut tail = None;
        while !self.is("}") {
            if self.at_end() {
                let d = Diagnostic::error("P0006", start, "bloque sin cerrar")
                    .label("esta llave no se cierra")
                    .also(self.span(), "el fichero termina aquí");
                return self.fail(d);
            }
            if let Tok::Kw(k @ ("fn" | "struct" | "enum")) = *self.tok() {
                self.only_top_level(k);
                return Err(Failed);
            }
            let depth = self.depth;
            match self.statement() {
                Ok(Some(StmtOrTail::Stmt(s))) => stmts.push(s),
                Ok(Some(StmtOrTail::Tail(e))) => {
                    tail = Some(Box::new(e));
                    break;
                }
                Ok(None) => {}
                Err(Failed) => {
                    if self.diags.full() {
                        return Err(Failed);
                    }
                    self.depth = depth;
                    self.no_struct = false;
                    self.recover_stmt(open);
                    if let Tok::Kw("fn" | "struct" | "enum") = self.tok() {
                        return Err(Failed);
                    }
                }
            }
        }
        let end = self.expect("}")?;
        Ok(Block::new(stmts, tail, start.to(end)))
    }

    fn only_top_level(&mut self, k: &str) {
        self.diags.push(
            Diagnostic::error(
                "P0007",
                self.span(),
                format!("`{k}` solo puede aparecer en el nivel superior del fichero"),
            )
            .label("dentro de una función no se admite")
            .hint("sácalo fuera; si no era tu intención, falta una `}` antes"),
        );
    }

    fn statement(&mut self) -> R<Option<StmtOrTail>> {
        if self.eat(";") {
            return Ok(None);
        }
        if self.is_kw("const") {
            self.only_top_level("const");
            self.pos += 1;
            return self.constant().map(|_| None);
        }
        if self.eat_kw("let") {
            return self.let_stmt().map(|s| Some(StmtOrTail::Stmt(s)));
        }
        let e = self.stmt_expr()?;
        if self.eat(";") {
            return Ok(Some(StmtOrTail::Stmt(Stmt::Expr(e, true))));
        }
        if self.is("}") {
            return Ok(Some(StmtOrTail::Tail(e)));
        }
        if e.is_block_like() {
            return Ok(Some(StmtOrTail::Stmt(Stmt::Expr(e, false))));
        }
        self.expect(";").map(|_| None)
    }

    /// Expresión al empezar una sentencia o tras el `=>` de un brazo. Como en Rust, si es un bloque
    /// o un `if … {}` no continúa con un operador, salvo que lo que siga sea un `.`.
    fn stmt_expr(&mut self) -> R<Expr> {
        let block_like = matches!(
            self.tok(),
            Tok::Kw("if" | "while" | "loop" | "for" | "match") | Tok::P("{")
        );
        if !block_like {
            return self.expr();
        }
        let e = self.primary()?;
        if !self.is(".") {
            return Ok(e);
        }
        let e = self.postfix(e)?;
        self.binary_from(e, 0)
    }

    fn let_stmt(&mut self) -> R<Stmt> {
        let mutable = self.eat_kw("mut");
        if self.is("(") || self.is("[") {
            let d = Diagnostic::error("P0004", self.span(), "no hay patrones en `let`")
                .label("se esperaba un nombre")
                .hint("declara cada variable con su propio `let`");
            return self.fail(d);
        }
        let name = if matches!(self.tok(), Tok::Ident(_)) {
            self.ident("un nombre")?
        } else {
            return self.unexpected("el nombre de la variable");
        };
        let ty = if self.eat(":") {
            Some(self.ty()?)
        } else {
            None
        };
        if self.is(";") {
            let d = Diagnostic::error(
                "P0008",
                name.span,
                format!("la variable `{}` no tiene valor inicial", name.name),
            )
            .label("se declara sin inicializar")
            .hint(format!("dale un valor: `let {} = …;`", name.name));
            return self.fail(d);
        }
        self.expect("=")?;
        let init = self.expr()?;
        self.expect(";")?;
        Ok(Stmt::Let {
            mutable,
            name,
            ty,
            init,
        })
    }

    // --- Expresiones ---------------------------------------------------------

    fn expr(&mut self) -> R<Expr> {
        self.expr_bp(0)
    }

    fn expr_no_struct(&mut self) -> R<Expr> {
        let saved = std::mem::replace(&mut self.no_struct, true);
        let r = self.expr();
        self.no_struct = saved;
        r
    }

    fn expr_bp(&mut self, min: u8) -> R<Expr> {
        self.nested(|p| {
            let lhs = p.unary()?;
            p.binary_from(lhs, min)
        })
    }

    fn binary_from(&mut self, mut lhs: Expr, min: u8) -> R<Expr> {
        while let Some((power, op)) = binary_power(self.tok()) {
            // La asignación asocia por la derecha; el resto, por la izquierda.
            if power < min || (power == min && power != 1) {
                break;
            }
            let op_span = self.span();
            self.pos += 1;
            if let Infix::Cast = op {
                let ty = self.ty()?;
                // Rust lee aquí el principio de unos argumentos genéricos.
                if self.is("<") || self.is("<<") {
                    let d = Diagnostic::error(
                        "P0004",
                        self.span(),
                        "un tipo tras `as` no puede ir seguido de `<`",
                    )
                    .label("parece el principio de unos argumentos genéricos")
                    .hint("pon la conversión entre paréntesis: `(x as u32) < y`");
                    return self.fail(d);
                }
                let span = lhs.span.to(ty.span);
                lhs = self.mk(ExprKind::Cast(Box::new(lhs), ty), span)?;
                continue;
            }
            let rhs = self.expr_bp(power)?;
            let span = lhs.span.to(rhs.span);
            if let (Infix::Bin(op), Tok::P(next)) = (op, self.tok()) {
                let chained = matches!(*next, "==" | "!=" | "<" | "<=" | ">" | ">=");
                if op.is_comparison() && chained {
                    let d = Diagnostic::error(
                        "P0009",
                        op_span,
                        "las comparaciones no se pueden encadenar",
                    )
                    .label("primera comparación")
                    .also(self.span(), "segunda comparación")
                    .hint("escribe `a < b && b < c`");
                    return self.fail(d);
                }
            }
            let (a, b) = (Box::new(lhs), Box::new(rhs));
            let kind = match op {
                Infix::Bin(op) => ExprKind::Binary(op, a, b),
                Infix::AndAnd => ExprKind::AndAnd(a, b),
                Infix::OrOr => ExprKind::OrOr(a, b),
                Infix::Assign => ExprKind::Assign(a, b),
                Infix::AssignOp(op) => ExprKind::AssignOp(op, a, b),
                Infix::Cast => return Err(Failed),
            };
            lhs = self.mk(kind, span)?;
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> R<Expr> {
        let start = self.span();
        let Tok::P(p) = *self.tok() else {
            let e = self.primary()?;
            return self.postfix(e);
        };
        if p == "&&" {
            let d = Diagnostic::error("P0004", start, "no hay referencias a referencias")
                .label("usa un solo `&`")
                .hint("una referencia ya da acceso al valor: quita el `&` que sobra");
            return self.fail(d);
        }
        if !matches!(p, "-" | "!" | "*" | "&") {
            let e = self.primary()?;
            return self.postfix(e);
        }
        self.pos += 1;
        let mutable = p == "&" && self.eat_kw("mut");
        let e = self.nested(|p| p.unary())?;
        let span = start.to(e.span);
        let e = Box::new(e);
        let kind = match p {
            "-" => ExprKind::Unary(UnOp::Neg, e),
            "!" => ExprKind::Unary(UnOp::Not, e),
            "*" => ExprKind::Deref(e),
            _ => ExprKind::Ref(mutable, e),
        };
        self.mk(kind, span)
    }

    fn postfix(&mut self, mut e: Expr) -> R<Expr> {
        loop {
            if self.eat("[") {
                let saved = std::mem::replace(&mut self.no_struct, false);
                let idx = self.expr();
                self.no_struct = saved;
                let idx = idx?;
                let end = self.expect("]")?;
                let span = e.span.to(end);
                e = self.mk(ExprKind::Index(Box::new(e), Box::new(idx)), span)?;
            } else if self.eat(".") {
                if let Tok::Int(..) = self.tok() {
                    return self.unexpected("el nombre de un campo (no hay tuplas)");
                }
                let field = self.ident("el nombre de un campo")?;
                if !self.is("(") {
                    let span = e.span.to(field.span);
                    e = self.mk(ExprKind::Field(Box::new(e), field), span)?;
                    continue;
                }
                if &*field.name != "len" {
                    let d = Diagnostic::error(
                        "P0004",
                        field.span,
                        format!("no existe el método `{}`", field.name),
                    )
                    .label("el único método es `.len()` sobre arrays")
                    .hint("usa una función libre: `f(&x)`");
                    return self.fail(d);
                }
                self.expect("(")?;
                let end = self.expect(")")?;
                let span = e.span.to(end);
                e = self.mk(ExprKind::Len(Box::new(e)), span)?;
            } else if self.is("(") {
                let d = Diagnostic::error("E0618", e.span, "esta expresión no es una función")
                    .label("solo se puede llamar a una función por su nombre");
                return self.fail(d);
            } else if self.is("?") {
                let d = Diagnostic::error("P0004", self.span(), "no existe el operador `?`")
                    .label("no hay `Result` ni `Option`")
                    .hint("define tu propio `enum` y usa `match`");
                return self.fail(d);
            } else {
                return Ok(e);
            }
        }
    }

    /// Expresiones separadas por comas hasta `close`, que también se consume.
    fn list(&mut self, close: &str) -> R<Vec<Expr>> {
        let saved = std::mem::replace(&mut self.no_struct, false);
        let r = self.list_inner(close);
        self.no_struct = saved;
        r
    }

    fn list_inner(&mut self, close: &str) -> R<Vec<Expr>> {
        let mut out = Vec::new();
        while !self.is(close) {
            out.push(self.expr()?);
            if !self.eat(",") {
                break;
            }
        }
        self.expect(close)?;
        Ok(out)
    }

    fn primary(&mut self) -> R<Expr> {
        let start = self.span();
        let tok = self.tok().clone();
        let kind = match tok {
            Tok::Int(v, s) => {
                self.pos += 1;
                ExprKind::Int(v, s)
            }
            Tok::Str(s) => {
                self.pos += 1;
                ExprKind::Str(s)
            }
            Tok::Char(c) => {
                self.pos += 1;
                ExprKind::Char(c)
            }
            Tok::Kw("true") | Tok::Kw("false") => {
                self.pos += 1;
                ExprKind::Bool(tok == Tok::Kw("true"))
            }
            Tok::Ident(_) => self.name_expr()?,
            Tok::P("(") => return self.paren(start),
            Tok::P("[") => self.array()?,
            Tok::P("{") => ExprKind::Block(self.block()?),
            Tok::P("|") | Tok::P("||") => {
                let d = Diagnostic::error("P0004", start, "Mini-Rust no tiene closures")
                    .label("se esperaba una expresión")
                    .hint("define una función con nombre");
                return self.fail(d);
            }
            Tok::Kw("if") => return self.if_expr(),
            Tok::Kw("while") => {
                self.pos += 1;
                self.no_let_pattern("while")?;
                let c = self.expr_no_struct()?;
                ExprKind::While(Box::new(c), self.block()?)
            }
            Tok::Kw("loop") => {
                self.pos += 1;
                ExprKind::Loop(self.block()?)
            }
            Tok::Kw("for") => self.for_expr()?,
            Tok::Kw("match") => self.match_expr()?,
            Tok::Kw("return") => {
                self.pos += 1;
                ExprKind::Return(self.optional_value()?)
            }
            Tok::Kw("break") => {
                self.pos += 1;
                ExprKind::Break(self.optional_value()?)
            }
            Tok::Kw("continue") => {
                self.pos += 1;
                ExprKind::Continue
            }
            _ => return self.unexpected("una expresión"),
        };
        let span = start.to(self.prev_span());
        self.mk(kind, span)
    }

    fn paren(&mut self, start: Span) -> R<Expr> {
        self.pos += 1;
        if self.eat(")") {
            let span = start.to(self.prev_span());
            return self.mk(ExprKind::Unit, span);
        }
        let saved = std::mem::replace(&mut self.no_struct, false);
        let e = self.expr();
        self.no_struct = saved;
        let mut e = e?;
        if self.is("..") || self.is("..=") {
            let d = Diagnostic::error("P0010", self.span(), "un rango no va entre paréntesis")
                .label("los rangos solo existen en la cabecera de un `for`")
                .hint("escribe el rango sin paréntesis: `for i in 0..8`");
            return self.fail(d);
        }
        if self.is(",") {
            let d = Diagnostic::error("P0004", self.span(), "Mini-Rust no tiene tuplas")
                .label("sobra esta coma")
                .hint("agrupa los valores en un `struct`");
            return self.fail(d);
        }
        let end = self.expect(")")?;
        // El tramo incluye los paréntesis, para subrayar bien `(a + b).x`.
        e.span = start.to(end);
        Ok(e)
    }

    fn array(&mut self) -> R<ExprKind> {
        self.expect("[")?;
        let saved = std::mem::replace(&mut self.no_struct, false);
        let r = (|| {
            if self.eat("]") {
                return Ok(ExprKind::Array(Vec::new()));
            }
            let first = self.expr()?;
            if self.eat(";") {
                let n = self.expr()?;
                self.expect("]")?;
                return Ok(ExprKind::Repeat(Box::new(first), Box::new(n)));
            }
            let mut all = vec![first];
            if self.eat(",") {
                all.extend(self.list_inner("]")?);
            } else {
                self.expect("]")?;
            }
            Ok(ExprKind::Array(all))
        })();
        self.no_struct = saved;
        r
    }

    /// Valor opcional de `return` y `break`.
    fn optional_value(&mut self) -> R<Option<Box<Expr>>> {
        if self.at_end() || matches!(self.tok(), Tok::P(";" | "}" | "," | ")" | "]" | "=>")) {
            return Ok(None);
        }
        self.expr().map(|e| Some(Box::new(e)))
    }

    fn name_expr(&mut self) -> R<ExprKind> {
        let name = self.ident("un nombre")?;
        if self.eat("::") {
            let variant = self.ident("el nombre de una variante")?;
            let args = if self.eat("(") {
                Some(self.list(")")?)
            } else {
                None
            };
            return Ok(ExprKind::Variant(name, variant, args));
        }
        if self.eat("(") {
            return Ok(ExprKind::Call(name, self.list(")")?));
        }
        if self.is("!") && matches!(self.tok_at(1), Tok::P("(" | "[" | "{")) {
            let d = Diagnostic::error(
                "P0004",
                name.span,
                format!("no existe la macro `{}!`", name.name),
            )
            .label("Mini-Rust no tiene macros")
            .hint("para imprimir usa `print_i32`, `print_hex`, `print_char` o `print_str`");
            return self.fail(d);
        }
        if self.is("{") && !self.no_struct {
            return self.struct_literal(name);
        }
        Ok(ExprKind::Path(name.name))
    }

    fn struct_literal(&mut self, name: Ident) -> R<ExprKind> {
        self.expect("{")?;
        let mut fields = Vec::new();
        while !self.is("}") {
            if self.is("..") {
                let d = Diagnostic::error("P0004", self.span(), "no hay sintaxis `..base`")
                    .label("escribe todos los campos")
                    .hint("repite los que no cambian: `S { a: x.a, b: 2 }`");
                return self.fail(d);
            }
            let f = self.ident("el nombre de un campo")?;
            let value = if self.eat(":") {
                self.expr()?
            } else {
                // Forma abreviada `Punto { x, y }`.
                self.mk(ExprKind::Path(f.name.clone()), f.span)?
            };
            fields.push((f, value));
            if !self.comma()? {
                break;
            }
        }
        self.expect("}")?;
        Ok(ExprKind::StructLit(name, fields))
    }

    fn no_let_pattern(&mut self, kw: &str) -> R<()> {
        if self.is_kw("let") {
            let d = Diagnostic::error("P0004", self.span(), format!("no existe `{kw} let`"))
                .label("no admitido en Mini-Rust")
                .hint("usa `match` con un brazo `_`");
            return self.fail(d);
        }
        Ok(())
    }

    /// `if … else if … else …`. La cadena se analiza con un bucle: solo cuenta para la altura.
    fn if_expr(&mut self) -> R<Expr> {
        let mut links: Vec<(Span, Expr, Block)> = Vec::new();
        let mut last = None;
        loop {
            let start = self.span();
            self.pos += 1;
            self.no_let_pattern("if")?;
            let cond = self.expr_no_struct()?;
            let then = self.block()?;
            links.push((start, cond, then));
            if !self.eat_kw("else") {
                break;
            }
            if !self.is_kw("if") {
                let b = self.block()?;
                let span = b.span;
                last = Some(self.mk(ExprKind::Block(b), span)?);
                break;
            }
        }
        let end = self.prev_span();
        let mut chain = last;
        while let Some((start, cond, then)) = links.pop() {
            let kind = ExprKind::If(Box::new(cond), then, chain.map(Box::new));
            chain = Some(self.mk(kind, start.to(end))?);
        }
        chain.ok_or(Failed)
    }

    fn for_expr(&mut self) -> R<ExprKind> {
        self.pos += 1;
        let var = self.ident("la variable del bucle")?;
        if !self.eat_kw("in") {
            return self.unexpected("`in`");
        }
        let saved = std::mem::replace(&mut self.no_struct, true);
        let r = self.range();
        self.no_struct = saved;
        let (lo, hi, inclusive) = r?;
        let body = self.block()?;
        Ok(ExprKind::For {
            var,
            lo: Box::new(lo),
            hi: Box::new(hi),
            inclusive,
            body,
        })
    }

    fn range(&mut self) -> R<(Expr, Expr, bool)> {
        let lo = self.expr()?;
        let inclusive = self.eat("..=");
        if !inclusive && !self.eat("..") {
            let span = lo.span;
            let d = Diagnostic::error("P0010", span, "un `for` recorre un rango `inicio..fin`")
                .label("esto no es un rango")
                .hint("recorre los índices: `for i in 0..8 { … a[i] … }`");
            return self.fail(d);
        }
        Ok((lo, self.expr()?, inclusive))
    }

    fn match_expr(&mut self) -> R<ExprKind> {
        self.pos += 1;
        let scrut = self.expr_no_struct()?;
        self.expect("{")?;
        let saved = std::mem::replace(&mut self.no_struct, false);
        let arms = self.arms();
        self.no_struct = saved;
        let arms = arms?;
        self.expect("}")?;
        Ok(ExprKind::Match(Box::new(scrut), arms))
    }

    fn arms(&mut self) -> R<Vec<Arm>> {
        let mut arms = Vec::new();
        while !self.is("}") && !self.at_end() {
            self.eat("|");
            let mut pats = vec![self.pattern()?];
            while self.eat("|") {
                pats.push(self.pattern()?);
            }
            let guard = if self.eat_kw("if") {
                Some(self.expr()?)
            } else {
                None
            };
            self.expect("=>")?;
            let body = self.nested(|p| p.stmt_expr())?;
            let ends_in_block = matches!(body.kind, ExprKind::Block(_)) || body.is_block_like();
            arms.push(Arm { pats, guard, body });
            if !self.eat(",") && !self.is("}") && !ends_in_block {
                return self.expect(",").map(|_| arms);
            }
        }
        Ok(arms)
    }

    fn pattern(&mut self) -> R<Pat> {
        let start = self.span();
        let kind = match self.tok().clone() {
            Tok::Ident(n) if &*n == "_" => {
                self.pos += 1;
                PatKind::Wild
            }
            Tok::Ident(_) => {
                let name = self.ident("un patrón")?;
                if self.eat("::") {
                    let v = self.ident("el nombre de una variante")?;
                    let mut inner = None;
                    if self.eat("(") {
                        inner = Some(Box::new(self.nested(|p| p.pattern())?));
                        self.eat(",");
                        self.expect(")")?;
                    }
                    PatKind::Variant(name, v, inner)
                } else {
                    PatKind::Name(name.name)
                }
            }
            Tok::Kw(k @ ("true" | "false")) => {
                self.pos += 1;
                PatKind::Bool(k == "true")
            }
            Tok::Int(..) | Tok::P("-") | Tok::Char(_) => {
                let (lo, from) = self.pattern_int()?;
                let (hi, to) = if self.eat("..=") {
                    self.pattern_int()?
                } else if self.is("..") {
                    let d = Diagnostic::error("P0004", self.span(), "rango de patrón no admitido")
                        .label("usa `..=`")
                        .hint("los rangos de `match` incluyen los dos extremos: `0..=9`");
                    return self.fail(d);
                } else {
                    (lo, from)
                };
                if lo > hi {
                    let d = Diagnostic::error("E0030", start.to(self.prev_span()), "rango vacío")
                        .label("el primer extremo es mayor que el segundo");
                    return self.fail(d);
                }
                PatKind::Int(lo, hi, [from, to])
            }
            _ => return self.unexpected("un patrón"),
        };
        Ok(Pat {
            kind,
            span: start.to(self.prev_span()),
        })
    }

    fn pattern_int(&mut self) -> R<(i64, Option<IntSuffix>)> {
        let neg = self.eat("-");
        match *self.tok() {
            Tok::Int(v, suffix) => {
                self.pos += 1;
                Ok((if neg { -(v as i64) } else { v as i64 }, suffix))
            }
            Tok::Char(c) if !neg => {
                self.pos += 1;
                Ok((c as i64, None))
            }
            _ => self.unexpected("un número"),
        }
    }
}

enum StmtOrTail {
    Stmt(Stmt),
    Tail(Expr),
}
