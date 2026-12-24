//! Análisis semántico: nombres, tipos, constantes, exhaustividad y préstamos.

mod borrow;
mod check;
mod consteval;
mod finish;
mod patterns;

pub use borrow::{BorrowReport, Event, EventKind, FnReport, VarReport};
pub use consteval::{fold_binary, fold_unary};

use crate::ast::{self, Expr, ExprKind, Item, TypeExpr, TypeKind};
use crate::diag::{Diagnostic, Diagnostics};
use crate::span::Span;
use crate::tast::*;
use std::collections::HashMap;
use std::sync::Arc;

/// Constantes: palabras que pueden ocupar en total.
const MAX_CONST_WORDS: u64 = 64 * 1024;
/// Constantes que dependen unas de otras en cadena.
const MAX_CONST_DEPTH: u32 = 64;
/// Parámetros de una función.
const MAX_PARAMS: usize = 32;
/// Funciones por programa.
const MAX_FNS: usize = 2000;

/// Firma de una función.
pub(crate) struct Sig {
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub span: Span,
}

#[derive(Clone, Copy, PartialEq)]
enum ConstState {
    Pending,
    Busy,
    Done,
    Failed,
}

/// Contexto global: todo lo que se declara en el nivel superior.
pub(crate) struct Sema<'a> {
    pub types: Types,
    pub type_names: HashMap<Arc<str>, Ty>,
    pub fn_names: HashMap<Arc<str>, FnId>,
    pub const_names: HashMap<Arc<str>, ConstId>,
    pub sigs: Vec<Sig>,
    pub const_types: Vec<Ty>,
    pub const_values: Vec<Option<ConstVal>>,
    const_state: Vec<ConstState>,
    const_decls: Vec<&'a ast::ConstDecl>,
    const_depth: u32,
    pub used_fns: Vec<bool>,
    pub diags: &'a mut Diagnostics,
}

/// Comprueba el programa. Solo devuelve el AST tipado si no hay errores.
pub fn analyze(
    ast: &ast::Program,
    diags: &mut Diagnostics,
) -> (Option<TProgram>, Option<BorrowReport>) {
    let mut s = Sema {
        types: Types::default(),
        type_names: HashMap::new(),
        fn_names: HashMap::new(),
        const_names: HashMap::new(),
        sigs: Vec::new(),
        const_types: Vec::new(),
        const_values: Vec::new(),
        const_state: Vec::new(),
        const_decls: Vec::new(),
        const_depth: 0,
        used_fns: Vec::new(),
        diags,
    };
    let fns = s.declare(ast);
    s.resolve_types(ast);
    s.resolve_signatures(&fns);
    s.eval_constants();
    let mut bodies = Vec::new();
    for (id, f) in fns.iter().enumerate() {
        if s.diags.full() {
            break;
        }
        bodies.push(check::check_fn(&mut s, id, f));
    }
    let main = s.check_main(&fns);
    let ok = !s.diags.has_errors() && bodies.len() == fns.len();
    if ok {
        s.warn_unused(&fns, main);
    }
    let report = borrow::check(&s.types, &s.sigs, &bodies, s.diags);
    if s.diags.has_errors() {
        return (None, Some(report));
    }
    let consts = s
        .const_decls
        .iter()
        .zip(s.const_types)
        .zip(s.const_values)
        .map(|((d, ty), value)| ConstDef {
            name: d.name.name.clone(),
            ty,
            value: value.unwrap_or(ConstVal::Unit),
            span: d.name.span,
        })
        .collect();
    let program = TProgram {
        types: s.types,
        consts,
        fns: bodies,
        main,
    };
    (Some(program), Some(report))
}

/// Nombre más parecido entre los candidatos, para «¿querías decir…?».
pub(crate) fn closest<'n>(name: &str, all: impl Iterator<Item = &'n Arc<str>>) -> Option<Arc<str>> {
    fn distance(a: &str, b: &str) -> usize {
        let b: Vec<char> = b.chars().collect();
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.chars().enumerate() {
            let mut diag = row[0];
            row[0] = i + 1;
            for (j, cb) in b.iter().enumerate() {
                let cost = diag + (ca != *cb) as usize;
                diag = row[j + 1];
                row[j + 1] = cost.min(diag + 1).min(row[j] + 1);
            }
        }
        row[b.len()]
    }
    all.take(500)
        .map(|n| (distance(name, n), n))
        .filter(|(d, n)| *d <= 2 && *d < name.chars().count().min(n.chars().count()))
        .min_by_key(|(d, n)| (*d, (*n).clone()))
        .map(|(_, n)| n.clone())
}

impl<'a> Sema<'a> {
    fn duplicate(&mut self, name: &ast::Ident, first: Option<Span>) {
        let mut d = Diagnostic::error(
            "E0428",
            name.span,
            format!("el nombre `{}` está definido varias veces", name.name),
        )
        .label("se vuelve a definir aquí");
        if let Some(f) = first {
            d = d.also(f, "primera definición");
        }
        self.diags.push(d);
    }

    /// Registra los nombres de nivel superior y devuelve las funciones.
    fn declare(&mut self, ast: &'a ast::Program) -> Vec<&'a ast::FnDecl> {
        let mut fns: Vec<&ast::FnDecl> = Vec::new();
        let mut spans: HashMap<Arc<str>, Span> = HashMap::new();
        for item in &ast.items {
            let name = match item {
                Item::Fn(f) => &f.name,
                Item::Struct(s) => &s.name,
                Item::Enum(e) => &e.name,
                Item::Const(c) => &c.name,
            };
            if Intrinsic::ALL.iter().any(|i| i.name() == &*name.name) || &*name.name == "str" {
                self.diags.push(
                    Diagnostic::error(
                        "E0428",
                        name.span,
                        format!("`{}` es un nombre reservado del compilador", name.name),
                    )
                    .label("ya existe como intrínseco o tipo incorporado")
                    .hint("elige otro nombre"),
                );
                continue;
            }
            // Los tipos y los valores comparten espacio de nombres: simplifica los mensajes.
            if let Some(first) = spans.insert(name.name.clone(), name.span) {
                self.duplicate(name, Some(first));
                spans.insert(name.name.clone(), first);
                continue;
            }
            let key = name.name.clone();
            match item {
                Item::Fn(f) => {
                    if fns.len() == MAX_FNS {
                        self.diags.push(Diagnostic::error(
                            "S0001",
                            name.span,
                            format!("demasiadas funciones: el máximo son {MAX_FNS}"),
                        ));
                        break;
                    }
                    self.fn_names.insert(key, fns.len());
                    fns.push(f);
                }
                Item::Struct(d) => {
                    self.type_names
                        .insert(key.clone(), Ty::Struct(self.types.structs.len()));
                    self.types.structs.push(StructDef {
                        name: key,
                        fields: Vec::new(),
                        copy: d.copy,
                        words: 0,
                        span: d.name.span,
                    });
                }
                Item::Enum(d) => {
                    self.type_names
                        .insert(key.clone(), Ty::Enum(self.types.enums.len()));
                    self.types.enums.push(EnumDef {
                        name: key,
                        variants: Vec::new(),
                        copy: d.copy,
                        span: d.name.span,
                    });
                }
                Item::Const(c) => {
                    self.const_names.insert(key, self.const_decls.len());
                    self.const_decls.push(c);
                }
            }
        }
        let n = self.const_decls.len();
        self.const_state = vec![ConstState::Pending; n];
        self.const_values = vec![None; n];
        self.const_types = self
            .const_decls
            .iter()
            .map(|c| match c.ty.kind {
                TypeKind::I32 => Ty::I32,
                TypeKind::U32 => Ty::U32,
                TypeKind::Bool => Ty::Bool,
                _ => Ty::Error,
            })
            .collect();
        self.used_fns = vec![false; fns.len()];
        fns
    }

    // --- Tipos ---------------------------------------------------------------

    fn resolve_types(&mut self, ast: &'a ast::Program) {
        // Los enums primero: su tamaño no depende de nadie.
        for item in &ast.items {
            let Item::Enum(d) = item else { continue };
            let Some(Ty::Enum(id)) = self.type_names.get(&d.name.name).cloned() else {
                continue;
            };
            if self.types.enums[id].span != d.name.span {
                continue;
            }
            let mut variants: Vec<(Arc<str>, Option<Ty>)> = Vec::new();
            let mut seen: HashMap<&str, Span> = HashMap::new();
            for v in &d.variants {
                if let Some(first) = seen.insert(&v.name.name, v.name.span) {
                    self.duplicate(&v.name, Some(first));
                    continue;
                }
                let payload = v.payload.as_ref().map(|t| self.enum_payload(t));
                variants.push((v.name.name.clone(), payload));
            }
            if variants.is_empty() {
                self.diags.push(
                    Diagnostic::error(
                        "S0002",
                        d.name.span,
                        format!("el enum `{}` no tiene variantes", d.name.name),
                    )
                    .label("no se podría crear ningún valor"),
                );
            }
            self.types.enums[id].variants = variants;
        }
        // Los structs, en orden de dependencia.
        let decls: HashMap<usize, &ast::StructDecl> = ast
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Struct(d) => match self.type_names.get(&d.name.name) {
                    Some(Ty::Struct(id)) if self.types.structs[*id].span == d.name.span => {
                        Some((*id, d))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        let mut state = vec![0u8; self.types.structs.len()];
        for id in 0..state.len() {
            self.resolve_struct(id, &decls, &mut state, 0);
        }
    }

    fn enum_payload(&mut self, t: &TypeExpr) -> Ty {
        match t.kind {
            TypeKind::I32 => Ty::I32,
            TypeKind::U32 => Ty::U32,
            TypeKind::Bool => Ty::Bool,
            _ => {
                self.diags.push(
                    Diagnostic::error("S0003", t.span, "dato de variante no admitido")
                        .label("solo `i32`, `u32` o `bool`")
                        .hint("guarda los datos grandes en un array y lleva su índice en el enum"),
                );
                Ty::Error
            }
        }
    }

    fn resolve_struct(
        &mut self,
        id: usize,
        decls: &HashMap<usize, &'a ast::StructDecl>,
        state: &mut [u8],
        depth: u32,
    ) {
        if state[id] != 0 {
            return;
        }
        state[id] = 1;
        let Some(d) = decls.get(&id).copied() else {
            return;
        };
        let mut fields: Vec<(Arc<str>, Ty)> = Vec::new();
        let mut seen: HashMap<&str, Span> = HashMap::new();
        let mut words = 0u64;
        for (name, texpr) in &d.fields {
            if let Some(first) = seen.insert(&name.name, name.span) {
                self.duplicate(name, Some(first));
                continue;
            }
            // Antes de medir este campo hay que conocer los structs que contiene.
            if let Some(dep) = self.named_struct(texpr) {
                if state[dep] == 1 || depth > 100 {
                    let other = self.types.structs[dep].name.clone();
                    self.diags.push(
                        Diagnostic::error(
                            "E0072",
                            texpr.span,
                            format!("el tipo `{}` tiene tamaño infinito", d.name.name),
                        )
                        .label(format!("`{other}` se contiene a sí mismo"))
                        .hint(
                            "sin memoria dinámica no hay tipos recursivos: usa índices a un array",
                        ),
                    );
                    fields.push((name.name.clone(), Ty::Error));
                    continue;
                }
                self.resolve_struct(dep, decls, state, depth + 1);
            }
            let ty = self.resolve_ty(texpr, false);
            if d.copy && !self.types.is_copy(&ty) && ty != Ty::Error {
                self.diags.push(
                    Diagnostic::error(
                        "E0204",
                        texpr.span,
                        format!("`{}` no puede ser `Copy`", d.name.name),
                    )
                    .label(format!("`{}` no es `Copy`", self.types.show(&ty)))
                    .hint("en Mini-Rust los arrays siempre se mueven; quita `Copy` del derive"),
                );
            }
            words += self.types.words(&ty) as u64;
            fields.push((name.name.clone(), ty));
        }
        if words > MAX_TYPE_WORDS {
            self.too_big(d.name.span, words);
        }
        self.types.structs[id].words = words.min(MAX_TYPE_WORDS) as u32;
        self.types.structs[id].fields = fields;
        state[id] = 2;
    }

    /// Struct que aparece por valor dentro de un tipo.
    fn named_struct(&self, t: &TypeExpr) -> Option<usize> {
        match &t.kind {
            TypeKind::Array(e, _) => self.named_struct(e),
            TypeKind::Named(n) => match self.type_names.get(n) {
                Some(Ty::Struct(id)) => Some(*id),
                _ => None,
            },
            _ => None,
        }
    }

    fn too_big(&mut self, span: Span, words: u64) {
        let bytes = words.saturating_mul(4);
        let max = MAX_TYPE_WORDS * 4;
        self.diags.push(
            Diagnostic::error("S0004", span, "tipo demasiado grande")
                .label(format!("ocupa {bytes} bytes y el máximo son {max}"))
                .hint("no hay memoria dinámica: todo vive en la pila o en `.rodata`"),
        );
    }

    /// Convierte un tipo escrito. `refs` indica si aquí se admiten `&T` y `&mut T`.
    pub(crate) fn resolve_ty(&mut self, t: &TypeExpr, refs: bool) -> Ty {
        match &t.kind {
            TypeKind::I32 => Ty::I32,
            TypeKind::U32 => Ty::U32,
            TypeKind::Bool => Ty::Bool,
            TypeKind::Unit => Ty::Unit,
            TypeKind::Str => Ty::Str,
            TypeKind::Named(n) => self.named_ty(n, t.span),
            TypeKind::Array(elem, len) => {
                let e = self.resolve_ty(elem, false);
                let n = self.array_len(len);
                let (true, Some(n)) = (e != Ty::Error, n) else {
                    return Ty::Error;
                };
                if e == Ty::Unit {
                    self.diags.push(
                        Diagnostic::error("S0003", elem.span, "array de elementos vacíos")
                            .label("`()` no ocupa memoria"),
                    );
                    return Ty::Error;
                }
                let words = self.types.words(&e) as u64 * n as u64;
                if words > MAX_TYPE_WORDS {
                    self.too_big(t.span, words);
                    return Ty::Error;
                }
                Ty::Array(Arc::new(e), n)
            }
            TypeKind::Ref(mutable, inner) => {
                if !refs {
                    self.diags.push(
                        Diagnostic::error("E0106", t.span, "aquí no puede haber una referencia")
                            .label("necesitaría un lifetime explícito")
                            .hint(
                                "las referencias solo se usan en parámetros y variables; \
                                 guarda el valor o su índice",
                            ),
                    );
                    return Ty::Error;
                }
                let inner = self.resolve_ty(inner, false);
                if inner == Ty::Error {
                    return Ty::Error;
                }
                if matches!(inner, Ty::Unit | Ty::Str) {
                    self.diags.push(
                        Diagnostic::error("S0003", t.span, "referencia no admitida")
                            .label("pasa el valor directamente"),
                    );
                    return Ty::Error;
                }
                Ty::Ref(*mutable, Arc::new(inner))
            }
        }
    }

    fn named_ty(&mut self, n: &Arc<str>, span: Span) -> Ty {
        if let Some(t) = self.type_names.get(n) {
            return t.clone();
        }
        let mut d = Diagnostic::error("E0412", span, format!("no existe el tipo `{n}`"))
            .label("tipo desconocido");
        let hint = match &**n {
            "usize" | "u8" | "u16" | "u64" | "u128" => {
                Some("los enteros son `i32` y `u32`; ambos sirven como índice".to_owned())
            }
            "isize" | "i8" | "i16" | "i64" | "i128" => {
                Some("los enteros son `i32` y `u32`".to_owned())
            }
            "f32" | "f64" => Some("no hay coma flotante: usa enteros".to_owned()),
            "char" => Some("usa `u32` con el código del carácter: `'A' as u32`".to_owned()),
            "str" => Some("las cadenas se usan como `&str`".to_owned()),
            "String" | "Vec" | "Box" | "Option" | "Result" => {
                Some("no hay biblioteca estándar ni memoria dinámica".to_owned())
            }
            _ => closest(n, self.type_names.keys()).map(|c| format!("¿querías decir `{c}`?")),
        };
        if let Some(h) = hint {
            d = d.hint(h);
        }
        self.diags.push(d);
        Ty::Error
    }

    /// Evalúa la longitud de un array.
    pub(crate) fn array_len(&mut self, e: &Expr) -> Option<u32> {
        if !self.only_scalars(e) {
            self.diags.push(
                Diagnostic::error(
                    "E0435",
                    e.span,
                    "la longitud de un array debe ser constante",
                )
                .label("no es una expresión constante entera")
                .hint("usa un número o `const N: i32 = …;`"),
            );
            return None;
        }
        let v = check::const_expr(self, e, None).ok()?;
        let n = match v {
            (Ty::I32 | Ty::IntVar(_), ConstVal::Int(v)) => v as i32 as i64,
            (Ty::U32, ConstVal::Int(v)) => v as i64,
            (Ty::Error, _) => return None,
            _ => {
                self.diags.push(
                    Diagnostic::error("E0308", e.span, "la longitud debe ser un entero")
                        .label("se esperaba un entero"),
                );
                return None;
            }
        };
        if n < 1 {
            self.diags.push(
                Diagnostic::error("S0004", e.span, format!("longitud de array no válida: {n}"))
                    .label("debe ser al menos 1"),
            );
            return None;
        }
        if n as u64 > MAX_TYPE_WORDS {
            self.too_big(e.span, n as u64);
            return None;
        }
        Some(n as u32)
    }

    fn resolve_signatures(&mut self, fns: &[&'a ast::FnDecl]) {
        for (i, c) in self.const_decls.clone().iter().enumerate() {
            self.const_types[i] = self.resolve_ty(&c.ty, false);
        }
        for f in fns {
            if f.params.len() > MAX_PARAMS {
                self.diags.push(
                    Diagnostic::error("S0001", f.name.span, "demasiados parámetros")
                        .label(format!("el máximo son {MAX_PARAMS}"))
                        .hint("agrúpalos en un `struct`"),
                );
            }
            let mut params = Vec::new();
            for p in &f.params {
                let ty = self.resolve_ty(&p.ty, true);
                if ty == Ty::Unit {
                    self.diags.push(
                        Diagnostic::error("S0003", p.ty.span, "parámetro de tipo `()`")
                            .label("no lleva información: quítalo"),
                    );
                }
                params.push(ty);
            }
            let ret = match &f.ret {
                None => Ty::Unit,
                Some(TypeExpr {
                    kind: TypeKind::Ref(..),
                    span,
                }) => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0106",
                            *span,
                            "una función no puede devolver referencias",
                        )
                        .label("necesitaría un lifetime explícito")
                        .hint("devuelve el valor, o recibe un `&mut` y escribe en él"),
                    );
                    Ty::Error
                }
                Some(t) => self.resolve_ty(t, false),
            };
            self.sigs.push(Sig {
                params,
                ret,
                span: f.name.span,
            });
        }
    }

    // --- Constantes ----------------------------------------------------------

    /// La expresión solo usa literales y constantes escalares: se puede evaluar antes de
    /// conocer los structs.
    fn only_scalars(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Bool(_) | ExprKind::Char(_) => true,
            ExprKind::Path(n) => self
                .const_names
                .get(n)
                .is_some_and(|id| self.const_types[*id].is_scalar()),
            ExprKind::Unary(_, a) => self.only_scalars(a),
            ExprKind::Cast(a, t) => {
                matches!(t.kind, TypeKind::I32 | TypeKind::U32) && self.only_scalars(a)
            }
            ExprKind::Binary(_, a, b) | ExprKind::AndAnd(a, b) | ExprKind::OrOr(a, b) => {
                self.only_scalars(a) && self.only_scalars(b)
            }
            _ => false,
        }
    }

    fn eval_constants(&mut self) {
        let mut total = 0u64;
        for id in 0..self.const_decls.len() {
            total += self.types.words(&self.const_types[id]) as u64;
            if total > MAX_CONST_WORDS {
                let span = self.const_decls[id].name.span;
                self.too_big(span, total);
                return;
            }
            self.const_value(id, self.const_decls[id].name.span);
        }
    }

    /// Valor de una constante, que se evalúa la primera vez que se necesita.
    pub(crate) fn const_value(&mut self, id: ConstId, used_at: Span) -> Option<&ConstVal> {
        match self.const_state[id] {
            ConstState::Done => return self.const_values[id].as_ref(),
            ConstState::Failed => return None,
            ConstState::Busy => {
                let name = self.const_decls[id].name.clone();
                self.diags.push(
                    Diagnostic::error(
                        "E0391",
                        used_at,
                        format!("la constante `{}` depende de sí misma", name.name),
                    )
                    .label("ciclo")
                    .also(name.span, "se define aquí"),
                );
                return None;
            }
            ConstState::Pending => {}
        }
        if self.const_depth >= MAX_CONST_DEPTH {
            self.diags.push(Diagnostic::error(
                "E0391",
                used_at,
                format!("más de {MAX_CONST_DEPTH} constantes encadenadas"),
            ));
            return None;
        }
        self.const_state[id] = ConstState::Busy;
        self.const_depth += 1;
        let decl = self.const_decls[id];
        let ty = self.const_types[id].clone();
        let value = check::const_expr(self, &decl.value, Some(&ty));
        self.const_depth -= 1;
        self.const_state[id] = match value {
            Ok((_, v)) => {
                self.const_values[id] = Some(v);
                ConstState::Done
            }
            Err(()) => ConstState::Failed,
        };
        self.const_values[id].as_ref()
    }

    // --- Comprobaciones globales ----------------------------------------------

    fn check_main(&mut self, fns: &[&ast::FnDecl]) -> FnId {
        let Some(&id) = self.fn_names.get("main") else {
            let at = Span {
                line: 1,
                col: 1,
                start: 0,
                end: 0,
            };
            self.diags.push(
                Diagnostic::error("E0601", at, "falta la función `main`")
                    .label("el programa no tiene punto de entrada")
                    .hint("añade `fn main() -> i32 { 0 }`"),
            );
            return 0;
        };
        let f = fns[id];
        if !f.params.is_empty() {
            self.diags.push(
                Diagnostic::error("E0580", f.name.span, "`main` no lleva parámetros")
                    .label("debe ser `fn main()` o `fn main() -> i32`"),
            );
        }
        if let Some(t) = &f.ret {
            if !matches!(self.sigs[id].ret, Ty::I32 | Ty::Unit | Ty::Error) {
                self.diags.push(
                    Diagnostic::error("E0277", t.span, "tipo de retorno de `main` no válido")
                        .label("debe ser `i32` o nada")
                    .hint("devuelve un `i32`, o escribe `fn main()` y muestra el resultado con `print_i32`"),
                );
            }
        }
        id
    }

    fn warn_unused(&mut self, fns: &[&ast::FnDecl], main: FnId) {
        for (i, f) in fns.iter().enumerate() {
            if i != main && !self.used_fns[i] && !f.name.name.starts_with('_') {
                self.diags.push(
                    Diagnostic::warning(
                        "dead_code",
                        f.name.span,
                        format!("la función `{}` no se usa", f.name.name),
                    )
                    .label("nadie la llama"),
                );
            }
        }
    }
}
