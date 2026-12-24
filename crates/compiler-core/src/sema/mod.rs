//! Análisis semántico: nombres, tipos, constantes, exhaustividad y préstamos.

mod borrow;
mod check;
mod consteval;
mod finish;
mod patterns;

pub(crate) use borrow::is_literal;
pub use borrow::{BorrowReport, Event, EventKind, FnReport, VarReport};
pub use consteval::{fold_binary, fold_unary};

use crate::ast::{self, Expr, ExprKind, Item, TypeExpr, TypeKind};
use crate::diag::{Diagnostic, Diagnostics};
use crate::parser::MAX_NESTING;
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

/// Dato de una constante, que se calcula la primera vez que hace falta.
#[derive(Clone)]
enum Lazy<T> {
    Pending,
    Busy,
    Done(T),
}

#[derive(Clone, Copy, PartialEq)]
enum StructState {
    Pending,
    /// A medias, con las constantes que estaban abiertas al empezar.
    Busy(u32),
    Done,
}

/// Contexto global: todo lo que se declara en el nivel superior.
pub(crate) struct Sema<'a> {
    pub types: Types,
    pub type_names: HashMap<Arc<str>, Ty>,
    pub fn_names: HashMap<Arc<str>, FnId>,
    pub const_names: HashMap<Arc<str>, ConstId>,
    pub sigs: Vec<Sig>,
    const_decls: Vec<&'a ast::ConstDecl>,
    const_types: Vec<Lazy<Ty>>,
    /// `None` si la constante tiene errores.
    const_values: Vec<Lazy<Option<ConstVal>>>,
    /// Constantes que se están calculando ahora.
    const_depth: u32,
    /// Palabras que ocupan las ya calculadas.
    const_words: u64,
    struct_decls: Vec<&'a ast::StructDecl>,
    struct_state: Vec<StructState>,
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
        const_decls: Vec::new(),
        const_types: Vec::new(),
        const_values: Vec::new(),
        const_depth: 0,
        const_words: 0,
        struct_decls: Vec::new(),
        struct_state: Vec::new(),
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
    let consts: Vec<ConstDef> = s
        .const_decls
        .iter()
        .zip(s.const_types)
        .zip(s.const_values)
        .filter_map(|((d, ty), value)| match (ty, value) {
            (Lazy::Done(ty), Lazy::Done(Some(value))) => Some(ConstDef {
                name: d.name.name.clone(),
                ty,
                value,
                span: d.name.span,
            }),
            _ => None,
        })
        .collect();
    let complete = consts.len() == s.const_decls.len();
    let program = TProgram {
        types: s.types,
        consts,
        fns: bodies,
        main,
    };
    // Sin errores no puede faltar nada; si falta, mejor avisar que generar código incorrecto.
    if !complete || !program.is_typed() {
        s.diags.push(crate::internal_error());
        return (None, Some(report));
    }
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
            // `const _` se comprueba, pero no da nombre a nada.
            if let (Item::Const(c), "_") = (item, &*name.name) {
                self.const_decls.push(c);
                continue;
            }
            if &*name.name == "_" {
                self.diags.push(
                    Diagnostic::error("E0428", name.span, "`_` no sirve como nombre")
                        .label("no se podría usar")
                        .hint("elige otro nombre"),
                );
                continue;
            }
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
                        cells: 0,
                        span: d.name.span,
                    });
                    self.struct_decls.push(d);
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
        self.const_types = vec![Lazy::Pending; n];
        self.const_values = vec![Lazy::Pending; n];
        self.struct_state = vec![StructState::Pending; self.struct_decls.len()];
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
        for id in 0..self.struct_decls.len() {
            self.resolve_struct(id);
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

    /// Calcula los campos y el tamaño de un struct la primera vez que hacen falta.
    fn resolve_struct(&mut self, id: usize) {
        if self.struct_state[id] != StructState::Pending {
            return;
        }
        let busy = StructState::Busy(self.const_depth);
        self.struct_state[id] = busy;
        let d = self.struct_decls[id];
        let mut fields: Vec<(Arc<str>, Ty)> = Vec::new();
        let mut seen: HashMap<&str, Span> = HashMap::new();
        let (mut words, mut cells) = (0u64, 1u64);
        for (name, texpr) in &d.fields {
            if let Some(first) = seen.insert(&name.name, name.span) {
                self.duplicate(name, Some(first));
                continue;
            }
            let dep = self.named_struct(texpr);
            if let Some(dep) = dep.filter(|dep| self.struct_state[*dep] == busy) {
                let other = self.types.structs[dep].name.clone();
                self.diags.push(
                    Diagnostic::error(
                        "E0072",
                        texpr.span,
                        format!("el tipo `{}` tiene tamaño infinito", d.name.name),
                    )
                    .label(format!("`{other}` se contiene a sí mismo"))
                    .hint("sin memoria dinámica no hay tipos recursivos: usa índices a un array"),
                );
                fields.push((name.name.clone(), Ty::Error));
                words += 1;
                continue;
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
            // Un campo erróneo cuenta algo para que el struct no parezca vacío.
            words += match ty {
                Ty::Error => 1,
                _ => self.types.words(&ty) as u64,
            };
            cells += self.types.cells(&ty) as u64;
            fields.push((name.name.clone(), ty));
        }
        self.fits(d.name.span, words, cells);
        let def = &mut self.types.structs[id];
        def.words = words.min(MAX_TYPE_WORDS) as u32;
        def.cells = cells.min(MAX_TYPE_CELLS) as u32;
        def.fields = fields;
        self.struct_state[id] = StructState::Done;
    }

    /// Asegura que ya se conocen los campos de un struct. `false` si están a medias.
    pub(crate) fn struct_ready(&mut self, id: usize, used_at: Span) -> bool {
        self.resolve_struct(id);
        if self.struct_state[id] == StructState::Done {
            return true;
        }
        // La dependencia directa es E0072; aquí se llega a través de una constante.
        let def = &self.types.structs[id];
        self.diags.push(
            Diagnostic::error(
                "E0391",
                used_at,
                format!("el tipo `{}` depende de sí mismo", def.name),
            )
            .label("ciclo a través de una constante")
            .also(def.span, "se define aquí")
            .hint("da a la constante un valor que no use este tipo"),
        );
        false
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

    /// Comprueba que un tipo de ese tamaño se puede manejar.
    fn fits(&mut self, span: Span, words: u64, cells: u64) -> bool {
        if words > MAX_TYPE_WORDS {
            self.too_big(span, words);
        } else if cells > MAX_TYPE_CELLS {
            self.diags.push(
                Diagnostic::error("S0004", span, "tipo demasiado grande")
                    .label(format!(
                        "contiene {cells} valores, contando los structs, y el máximo son {MAX_TYPE_CELLS}"
                    ))
                    .hint("reduce los structs anidados o vacíos"),
            );
        } else {
            return true;
        }
        false
    }

    /// Comprueba que se puede formar `[elem; n]`.
    pub(crate) fn array_ok<'t>(
        &mut self,
        elem: &'t Ty,
        n: u32,
        elem_span: Span,
        span: Span,
    ) -> bool {
        let (words, cells) = (self.types.words(elem), self.types.cells(elem));
        if words == 0 {
            let shown = self.types.show(elem).to_string();
            self.diags.push(
                Diagnostic::error("S0003", elem_span, "array de elementos vacíos")
                    .label(format!("`{shown}` no ocupa memoria"))
                    .hint("si solo importa cuántos hay, basta un entero"),
            );
            return false;
        }
        // Un tipo escrito ya está acotado, pero `let a = [a];` repetido anida sin fin.
        let inner = |t: &&'t Ty| match t {
            Ty::Array(e, _) => Some(&**e),
            _ => None,
        };
        if std::iter::successors(Some(elem), inner).count() > MAX_NESTING as usize {
            self.diags.push(
                Diagnostic::error("S0004", span, "demasiados arrays anidados")
                    .label(format!("el máximo son {MAX_NESTING} niveles"))
                    .hint("usa un solo array y calcula el índice: `a[fila * ancho + columna]`"),
            );
            return false;
        }
        let n = n as u64;
        self.fits(span, words as u64 * n, cells as u64 * n + 1)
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
                if !self.array_ok(&e, n, elem.span, t.span) {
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
        match self.type_names.get(n).cloned() {
            Some(Ty::Struct(id)) if !self.struct_ready(id, span) => return Ty::Error,
            Some(t) => return t,
            None => {}
        }
        let mut d = Diagnostic::error("E0412", span, format!("no existe el tipo `{n}`"))
            .label("tipo desconocido");
        let hint = match &**n {
            "usize" | "u8" | "u16" | "u64" | "u128" => Some(
                "los enteros son `i32` y `u32`; ambos sirven como índice y como longitud"
                    .to_owned(),
            ),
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
        if !self.only_constants(e) {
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
        for i in 0..self.const_decls.len() {
            self.const_ty(i, self.const_decls[i].name.span);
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

    /// ¿Está formada solo por literales y constantes? Distingue «no es constante» de los demás
    /// errores que pueda tener una longitud.
    fn only_constants(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Bool(_) | ExprKind::Char(_) => true,
            ExprKind::Path(n) => self.const_names.contains_key(n),
            ExprKind::Unary(_, a)
            | ExprKind::Cast(a, _)
            | ExprKind::Len(a)
            | ExprKind::Field(a, _) => self.only_constants(a),
            ExprKind::Binary(_, a, b)
            | ExprKind::AndAnd(a, b)
            | ExprKind::OrOr(a, b)
            | ExprKind::Index(a, b) => self.only_constants(a) && self.only_constants(b),
            _ => false,
        }
    }

    fn eval_constants(&mut self) {
        for id in 0..self.const_decls.len() {
            self.const_value(id, self.const_decls[id].name.span);
            if self.const_words > MAX_CONST_WORDS {
                return;
            }
        }
    }

    fn const_cycle(&mut self, id: ConstId, used_at: Span) {
        let name = &self.const_decls[id].name;
        self.diags.push(
            Diagnostic::error(
                "E0391",
                used_at,
                format!("la constante `{}` depende de sí misma", name.name),
            )
            .label("ciclo")
            .also(name.span, "se define aquí"),
        );
    }

    /// Empieza a calcular una constante, si no hay ya demasiadas esperando.
    fn open_const(&mut self, used_at: Span) -> bool {
        if self.const_depth >= MAX_CONST_DEPTH {
            self.diags.push(
                Diagnostic::error(
                    "E0391",
                    used_at,
                    format!("más de {MAX_CONST_DEPTH} constantes encadenadas"),
                )
                .label("esta ya no se calcula"),
            );
            return false;
        }
        self.const_depth += 1;
        true
    }

    /// Tipo de una constante. Puede depender del valor de otras: `[i32; N]`.
    pub(crate) fn const_ty(&mut self, id: ConstId, used_at: Span) -> Ty {
        match &self.const_types[id] {
            Lazy::Done(t) => return t.clone(),
            Lazy::Busy => {
                self.const_cycle(id, used_at);
                return Ty::Error;
            }
            Lazy::Pending => {}
        }
        if !self.open_const(used_at) {
            return Ty::Error;
        }
        self.const_types[id] = Lazy::Busy;
        let ty = self.resolve_ty(&self.const_decls[id].ty, false);
        self.const_depth -= 1;
        self.const_types[id] = Lazy::Done(ty.clone());
        ty
    }

    /// Valor de una constante; `None` si tiene errores, ya notificados.
    pub(crate) fn const_value(&mut self, id: ConstId, used_at: Span) -> Option<&ConstVal> {
        if let Lazy::Pending = self.const_values[id] {
            let ty = self.const_ty(id, used_at);
            if !self.open_const(used_at) {
                return None;
            }
            self.const_values[id] = Lazy::Busy;
            let value = self.eval_const(id, &ty);
            self.const_depth -= 1;
            self.const_values[id] = Lazy::Done(value);
        }
        if let Lazy::Busy = self.const_values[id] {
            self.const_cycle(id, used_at);
        }
        match &self.const_values[id] {
            Lazy::Done(v) => v.as_ref(),
            _ => None,
        }
    }

    fn eval_const(&mut self, id: ConstId, ty: &Ty) -> Option<ConstVal> {
        let decl = self.const_decls[id];
        let full = self.const_words > MAX_CONST_WORDS;
        self.const_words += self.types.weight(ty);
        if self.const_words > MAX_CONST_WORDS {
            if !full {
                self.too_big(decl.name.span, self.const_words);
            }
            return None;
        }
        let value = check::const_expr(self, &decl.value, Some(ty));
        value.ok().map(|(_, v)| v)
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
