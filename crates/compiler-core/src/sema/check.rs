//! Comprobación de tipos de expresiones, con inferencia de literales enteros.

use super::patterns::{domain, Coverage};
use super::{closest, Sema};
use crate::ast::{self, BinOp, Expr, ExprKind, PatKind, Stmt, UnOp};
use crate::diag::Diagnostic;
use crate::lexer::IntSuffix;
use crate::span::Span;
use crate::tast::*;
use std::collections::HashMap;
use std::sync::Arc;

/// Bucle abierto durante la comprobación.
struct LoopCx {
    /// Tipo de los `break` de un `loop`; `None` en `while` y `for`.
    result: Option<Ty>,
    has_break: bool,
    /// Se está comprobando la condición de un `while`, no su cuerpo.
    condition: bool,
}

/// `match` pendiente de saber si cubre todos los valores.
struct MatchCheck {
    ty: Ty,
    span: Span,
    /// Patrones de cada brazo y si lleva guarda.
    arms: Vec<(Vec<(Span, TPat)>, bool)>,
}

pub(super) struct FnCx<'s, 'a> {
    pub s: &'s mut Sema<'a>,
    pub locals: Vec<LocalInfo>,
    /// Variables visibles, de la más antigua a la más reciente.
    names: HashMap<Arc<str>, Vec<LocalId>>,
    scopes: Vec<Vec<Arc<str>>>,
    pub used: Vec<bool>,
    ret: Ty,
    ret_span: Span,
    loops: Vec<LoopCx>,
    /// `Some(t)`: la variable de tipo entera equivale a `t`.
    pub ints: Vec<Option<Ty>>,
    /// Dentro de una `const`: no hay variables ni función.
    pub in_const: bool,
    /// Lo que se está cerrando no llega a ejecutarse, o es una constante y falla al evaluarla:
    /// una división por cero no es un error.
    pub quiet: bool,
    /// Lo último comprobado no termina nunca: lo que siga es inalcanzable.
    diverges: bool,
    matches: Vec<MatchCheck>,
    /// Errores que ya había al empezar.
    errors: usize,
}

pub(super) fn check_fn(s: &mut Sema, id: FnId, f: &ast::FnDecl) -> TFn {
    let (param_tys, ret) = (s.sigs[id].params.clone(), s.sigs[id].ret.clone());
    let ret_span = f.ret.as_ref().map_or(f.name.span, |t| t.span);
    let mut cx = FnCx::new(s, ret.clone(), ret_span, false);
    cx.scopes.push(Vec::new());
    let mut params: Vec<LocalId> = Vec::new();
    for (p, ty) in f.params.iter().zip(param_tys) {
        if let Some(prev) = cx.lookup(&p.name.name) {
            let first = cx.locals[prev].span;
            cx.s.diags.push(
                Diagnostic::error(
                    "E0415",
                    p.name.span,
                    format!("el parámetro `{}` está repetido", p.name.name),
                )
                .label("ya hay otro con este nombre")
                .also(first, "primer uso"),
            );
        }
        let l = cx.declare(&p.name, ty, p.mutable);
        cx.locals[l].param = true;
        params.push(l);
    }
    let body = cx.block(&f.body, Some(&ret));
    let body = cx.finish_body(body, &f.body);
    let mut tf = TFn {
        name: f.name.name.clone(),
        params,
        ret,
        locals: Vec::new(),
        body,
        span: f.name.span,
    };
    cx.finish(&mut tf);
    tf
}

/// Comprueba y evalúa una expresión constante.
pub(super) fn const_expr(
    s: &mut Sema,
    e: &Expr,
    expected: Option<&Ty>,
) -> Result<(Ty, ConstVal), ()> {
    let mut cx = FnCx::new(s, Ty::Error, e.span, true);
    cx.scopes.push(Vec::new());
    let mut t = cx.expr(e, expected);
    if let Some(ty) = expected {
        t = cx.coerce(t, ty, "la constante");
    }
    let ok = cx.finish_const(&mut t);
    if !ok || t.ty == Ty::Error {
        return Err(());
    }
    let v = s.const_eval(&t)?;
    Ok((t.ty, v))
}

fn unit(span: Span) -> TExpr {
    TExpr {
        kind: TExprKind::Unit,
        ty: Ty::Unit,
        span,
    }
}

fn error(span: Span) -> TExpr {
    TExpr {
        kind: TExprKind::Unit,
        ty: Ty::Error,
        span,
    }
}

impl<'s, 'a> FnCx<'s, 'a> {
    fn new(s: &'s mut Sema<'a>, ret: Ty, ret_span: Span, in_const: bool) -> Self {
        let errors = s.diags.errors();
        FnCx {
            s,
            locals: Vec::new(),
            names: HashMap::new(),
            scopes: Vec::new(),
            used: Vec::new(),
            ret,
            ret_span,
            loops: Vec::new(),
            ints: Vec::new(),
            in_const,
            quiet: in_const,
            diverges: false,
            matches: Vec::new(),
            errors,
        }
    }

    /// ¿Ha aparecido algún error desde que se empezó con esta función o constante?
    pub fn failed(&self) -> bool {
        self.s.diags.errors() > self.errors
    }

    // --- Variables y ámbitos -------------------------------------------------

    fn declare(&mut self, name: &ast::Ident, ty: Ty, mutable: bool) -> LocalId {
        let id = self.locals.len();
        self.locals.push(LocalInfo {
            name: name.name.clone(),
            ty,
            mutable,
            param: false,
            addr_taken: false,
            span: name.span,
        });
        self.used.push(false);
        // `_` descarta el valor: no se puede leer después.
        if &*name.name == "_" {
            return id;
        }
        // Los patrones de `match` no llegan aquí: en ellos el nombre es la constante.
        if let Some(&c) = self.s.const_names.get(&name.name) {
            let first = self.s.const_decls[c].name.span;
            self.s.diags.push(
                Diagnostic::error(
                    "E0005",
                    name.span,
                    format!("`{}` ya es el nombre de una constante", name.name),
                )
                .label("aquí sería el valor de la constante, no una variable nueva")
                .also(first, "la constante se declara aquí")
                .hint("usa otro nombre; los de las variables van en minúsculas"),
            );
        }
        self.names.entry(name.name.clone()).or_default().push(id);
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(name.name.clone());
        }
        id
    }

    fn hidden(&mut self, ty: Ty, span: Span) -> LocalId {
        self.locals.push(LocalInfo {
            name: "".into(),
            ty,
            mutable: true,
            param: false,
            addr_taken: true,
            span,
        });
        self.used.push(true);
        self.locals.len() - 1
    }

    fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.scopes.push(Vec::new());
        let r = f(self);
        for name in self.scopes.pop().unwrap_or_default() {
            if let Some(v) = self.names.get_mut(&name) {
                v.pop();
            }
        }
        r
    }

    fn lookup(&self, name: &str) -> Option<LocalId> {
        self.names.get(name)?.last().copied()
    }

    // --- Unificación ---------------------------------------------------------

    /// Tipo tras seguir las variables enteras ya decididas (solo en el nivel exterior).
    pub fn shallow(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        while let Ty::IntVar(v) = t {
            match self.ints.get(v).and_then(|b| b.clone()) {
                Some(next) => t = next,
                None => break,
            }
        }
        t
    }

    pub fn deep(&self, t: &Ty) -> Ty {
        match self.shallow(t) {
            Ty::Array(e, n) => Ty::Array(Arc::new(self.deep(&e)), n),
            Ty::Ref(m, e) => Ty::Ref(m, Arc::new(self.deep(&e))),
            other => other,
        }
    }

    pub fn show(&self, t: &Ty) -> String {
        self.s.types.show(&self.deep(t)).to_string()
    }

    fn int_var(&mut self) -> Ty {
        self.ints.push(None);
        Ty::IntVar(self.ints.len() - 1)
    }

    /// Hace iguales dos tipos si es posible.
    fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        match (&a, &b) {
            _ if a == b => true,
            (Ty::Error, _) | (_, Ty::Error) => true,
            (Ty::IntVar(v), t) | (t, Ty::IntVar(v)) if t.is_int() => {
                self.ints[*v] = Some(t.clone());
                true
            }
            (Ty::Array(x, n), Ty::Array(y, m)) => n == m && self.unify(x, y),
            (Ty::Ref(m, x), Ty::Ref(n, y)) => m == n && self.unify(x, y),
            _ => false,
        }
    }

    fn mismatch(&mut self, span: Span, expected: &Ty, found: &Ty, what: &str) {
        let (e, f) = (self.show(expected), self.show(found));
        let mut d = Diagnostic::error("E0308", span, format!("tipos incompatibles en {what}"))
            .label(format!("se esperaba `{e}` y se encontró `{f}`"));
        let (x, y) = (self.shallow(expected), self.shallow(found));
        d = match (&x, &y) {
            (a, b) if a.is_int() && (b.is_int() || *b == Ty::Bool) => {
                // Un entero sin decidir acabará siendo `i32`.
                let to = if *a == Ty::U32 { "u32" } else { "i32" };
                d.hint(format!("convierte de forma explícita: `… as {to}`"))
            }
            (Ty::Bool, b) if b.is_int() => d.hint("compara con cero: `… != 0`"),
            (Ty::Ref(m, inner), b) if **inner == *b => d.hint(format!(
                "pasa una referencia: `&{}…`",
                if *m { "mut " } else { "" }
            )),
            (a, Ty::Ref(_, inner)) if *a == **inner || a.is_int() && inner.is_int() => {
                d.hint("sigue la referencia con `*`")
            }
            (Ty::Ref(true, _), Ty::Ref(false, _)) => {
                d.hint("hace falta un préstamo mutable: `&mut …`")
            }
            _ => d,
        };
        self.s.diags.push(d);
    }

    /// Ajusta `e` al tipo esperado o informa del error.
    fn coerce(&mut self, mut e: TExpr, want: &Ty, what: &str) -> TExpr {
        let (have, want) = (self.shallow(&e.ty), self.shallow(want));
        if have == Ty::Never {
            self.coerce_dead(&mut e, &want, what);
            return e;
        }
        if have == Ty::Error || want == Ty::Error {
            return e;
        }
        if let (Ty::Ref(wm, wt), Ty::Ref(true, ht)) = (&want, &have) {
            if self.unify(wt, ht) {
                return self.reborrow(e, *wm);
            }
        }
        if self.unify(&have, &want) {
            return e;
        }
        self.mismatch(e.span, &want, &have, what);
        error(e.span)
    }

    /// Un bloque que nunca llega a su final sirve como cualquier tipo, pero el valor que tenga
    /// escrito allí debe ser del tipo pedido, como en Rust.
    fn coerce_dead(&mut self, e: &mut TExpr, want: &Ty, what: &str) {
        if self.shallow(&e.ty) != Ty::Never {
            return;
        }
        match &mut e.kind {
            TExprKind::Block(b) => self.coerce_tail(b, want, what),
            TExprKind::If(_, t, Some(f)) => {
                self.coerce_tail(t, want, what);
                self.coerce_dead(f, want, what);
            }
            TExprKind::Match(_, arms) => {
                for a in arms {
                    self.coerce_dead(&mut a.body, want, what);
                }
            }
            _ => {}
        }
    }

    /// Tipo que debe tener el valor final inalcanzable de una rama. Si ninguna termina, manda el que
    /// se espera fuera y, si no se sabe, el del primer valor escrito.
    fn dead_type(
        &self,
        joined: &Ty,
        expected: Option<&Ty>,
        first: impl FnOnce() -> Option<Ty>,
    ) -> Option<Ty> {
        match self.shallow(joined) {
            Ty::Never => expected.cloned().or_else(first),
            t => Some(t),
        }
    }

    /// Tipo del primer valor inalcanzable de una expresión que no termina.
    fn dead_value(&self, e: &TExpr) -> Option<Ty> {
        match (&e.kind, self.shallow(&e.ty)) {
            (TExprKind::Block(b), Ty::Never) => self.dead_tail(b),
            (TExprKind::If(_, t, Some(f)), Ty::Never) => {
                self.dead_tail(t).or_else(|| self.dead_value(f))
            }
            (TExprKind::Match(_, arms), Ty::Never) => {
                arms.iter().find_map(|a| self.dead_value(&a.body))
            }
            (_, Ty::Never) => None,
            (_, t) => Some(t),
        }
    }

    fn dead_tail(&self, b: &TBlock) -> Option<Ty> {
        b.tail.as_ref().and_then(|t| self.dead_value(t))
    }

    fn coerce_tail(&mut self, b: &mut TBlock, want: &Ty, what: &str) {
        if let Some(t) = b.tail.take() {
            b.tail = Some(Box::new(self.coerce(*t, want, what)));
        }
    }

    /// Un `&mut T` vale donde se espera un `&T`, también en cada rama de un `if` o un `match`.
    fn share(&mut self, e: TExpr, want: Option<&Ty>) -> TExpr {
        match (want.map(|w| self.shallow(w)), self.shallow(&e.ty)) {
            (Some(Ty::Ref(false, w)), Ty::Ref(true, h)) if self.unify(&w, &h) => {
                self.reborrow(e, false)
            }
            _ => e,
        }
    }

    /// Un `&mut T` guardado en una variable se vuelve a prestar en lugar de moverse.
    fn reborrow(&mut self, e: TExpr, mutable: bool) -> TExpr {
        let span = e.span;
        let Ty::Ref(_, inner) = self.shallow(&e.ty) else {
            return e;
        };
        let ty = Ty::Ref(mutable, inner.clone());
        match e.kind {
            TExprKind::Read(mut p) => {
                p.proj.push(Proj {
                    kind: ProjKind::Deref(true),
                    ty: (*inner).clone(),
                });
                p.ty = (*inner).clone();
                TExpr {
                    kind: TExprKind::Ref(mutable, p),
                    ty,
                    span,
                }
            }
            TExprKind::Block(mut b) => {
                if let Some(t) = b.tail.take() {
                    b.tail = Some(Box::new(self.reborrow(*t, mutable)));
                }
                b.ty = ty.clone();
                let kind = TExprKind::Block(b);
                TExpr { kind, ty, span }
            }
            kind => TExpr { kind, ty, span },
        }
    }

    fn check(&mut self, e: &Expr, want: &Ty, what: &str) -> TExpr {
        let t = self.expr(e, Some(want));
        self.coerce(t, want, what)
    }

    // --- Bloques y sentencias ------------------------------------------------

    fn block(&mut self, b: &ast::Block, expected: Option<&Ty>) -> TBlock {
        self.scoped(|cx| {
            let before = std::mem::replace(&mut cx.diverges, false);
            let stmts = b.stmts.iter().map(|s| cx.stmt(s)).collect();
            let tail = b.tail.as_ref().map(|e| Box::new(cx.expr(e, expected)));
            let ty = match &tail {
                _ if cx.diverges => Ty::Never,
                Some(e) => e.ty.clone(),
                None => Ty::Unit,
            };
            cx.diverges |= before;
            TBlock {
                stmts,
                tail,
                ty,
                span: b.span,
            }
        })
    }

    fn stmt(&mut self, s: &Stmt) -> TStmt {
        match s {
            Stmt::Let {
                mutable,
                name,
                ty,
                init,
            } => {
                let want = ty.as_ref().map(|t| self.s.resolve_ty(t, true));
                let mut e = self.expr(init, want.as_ref());
                if let Some(w) = &want {
                    e = self.coerce(e, w, &format!("`{}`", name.name));
                }
                if &*name.name == "_" {
                    // `let _ = x` no lee ni mueve `x`, pero `let _ = a[f()]` llama a `f`.
                    if let TExprKind::Read(p) = e.kind {
                        e = TExpr {
                            kind: TExprKind::Discard(p),
                            ty: Ty::Unit,
                            span: e.span,
                        };
                    }
                    return TStmt::Expr(e);
                }
                let t = want.unwrap_or_else(|| e.ty.clone());
                let shown = self.shallow(&t);
                if shown == Ty::Unit {
                    self.s.diags.push(
                        Diagnostic::error(
                            "S0005",
                            name.span,
                            format!("la variable `{}` sería de tipo `()`", name.name),
                        )
                        .label("no guardaría ningún valor")
                        .hint("¿sobra un `;` al final del bloque?"),
                    );
                }
                let id = self.declare(name, t, *mutable);
                TStmt::Let(id, e)
            }
            Stmt::Expr(e, semi) => {
                let want = if *semi { None } else { Some(&Ty::Unit) };
                let mut t = self.expr(e, want);
                if !*semi {
                    let ty = self.shallow(&t.ty);
                    if !matches!(ty, Ty::Unit | Ty::Never | Ty::Error) {
                        let shown = self.show(&ty);
                        self.s.diags.push(
                            Diagnostic::error("E0308", e.span, "este valor se pierde")
                                .label(format!("se esperaba `()` y se encontró `{shown}`"))
                                .hint("añade `;` para descartarlo o ponlo al final del bloque"),
                        );
                        t.ty = Ty::Error;
                    }
                    self.coerce_dead(&mut t, &Ty::Unit, "esta sentencia");
                }
                // `x;` sobre un valor no `Copy` lo movería: se conserva tal cual.
                TStmt::Expr(t)
            }
        }
    }

    /// Ajusta el cuerpo de la función al tipo de retorno.
    fn finish_body(&mut self, mut body: TBlock, src: &ast::Block) -> TBlock {
        let ret = self.ret.clone();
        if self.shallow(&body.ty) == Ty::Never {
            self.coerce_tail(&mut body, &ret, "el valor de retorno");
            return body;
        }
        if let Some(tail) = body.tail.take() {
            let t = self.coerce(*tail, &ret, "el valor de retorno");
            body.ty = t.ty.clone();
            body.tail = Some(Box::new(t));
            return body;
        }
        if !matches!(ret, Ty::Unit | Ty::Error) {
            let shown = self.show(&ret);
            let mut d = Diagnostic::error("E0308", self.ret_span, "la función no devuelve nada")
                .label(format!("se esperaba que devolviera `{shown}`"));
            if let Some(Stmt::Expr(e, true)) = src.stmts.last() {
                d = d
                    .also(e.span, "el valor de esta expresión se descarta")
                    .hint("quita el `;` final para devolverla");
            } else {
                d = d.hint("añade una expresión al final o un `return`");
            }
            self.s.diags.push(d);
        }
        body
    }

    // --- Expresiones ---------------------------------------------------------

    pub(super) fn expr(&mut self, e: &Expr, expected: Option<&Ty>) -> TExpr {
        let t = self.any_expr(e, expected);
        self.diverges |= self.shallow(&t.ty) == Ty::Never;
        t
    }

    /// Comprueba algo que quizá no se ejecute: si no termina, lo que siga aún es alcanzable.
    fn maybe<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let before = self.diverges;
        let r = f(self);
        self.diverges = before;
        r
    }

    fn any_expr(&mut self, e: &Expr, expected: Option<&Ty>) -> TExpr {
        let span = e.span;
        let mk = |kind, ty| TExpr { kind, ty, span };
        if self.s.diags.full() {
            return error(span);
        }
        match &e.kind {
            ExprKind::Int(v, suffix) => {
                let ty = match suffix {
                    Some(IntSuffix::I32) => Ty::I32,
                    Some(IntSuffix::U32) => Ty::U32,
                    None => match expected.map(|t| self.shallow(t)) {
                        Some(t) if t.is_int() => t,
                        _ => self.int_var(),
                    },
                };
                mk(TExprKind::Int(*v), ty)
            }
            ExprKind::Bool(b) => mk(TExprKind::Int(*b as u32), Ty::Bool),
            ExprKind::Unit => unit(span),
            ExprKind::Str(s) => mk(TExprKind::Str(s.clone()), Ty::Str),
            ExprKind::Char(_) => {
                self.s.diags.push(
                    Diagnostic::error("S0006", span, "no existe el tipo `char`")
                        .label("un carácter solo se puede convertir a número")
                        .hint("escribe `'A' as u32`"),
                );
                error(span)
            }
            ExprKind::Path(_) | ExprKind::Index(..) | ExprKind::Field(..) | ExprKind::Deref(_) => {
                match self.place(e, false) {
                    Ok(p) => {
                        let ty = p.ty.clone();
                        mk(TExprKind::Read(p), ty)
                    }
                    Err(v) => *v,
                }
            }
            ExprKind::Variant(en, v, args) => self.variant(span, en, v, args.as_deref()),
            ExprKind::Unary(op, a) => self.unary(span, *op, a, expected),
            ExprKind::Binary(op, a, b) => self.binary(span, *op, a, b, expected),
            ExprKind::AndAnd(a, b) | ExprKind::OrOr(a, b) => {
                let x = Box::new(self.check(a, &Ty::Bool, "un operando lógico"));
                let y = self.maybe(|cx| cx.check(b, &Ty::Bool, "un operando lógico"));
                let y = Box::new(y);
                if let ExprKind::AndAnd(..) = e.kind {
                    mk(TExprKind::And(x, y), Ty::Bool)
                } else {
                    mk(TExprKind::Or(x, y), Ty::Bool)
                }
            }
            ExprKind::Assign(lhs, rhs) => {
                let p = match self.target(lhs) {
                    Ok(p) => p,
                    Err(v) => {
                        self.expr(rhs, None);
                        return *v;
                    }
                };
                let want = p.ty.clone();
                let v = self.check(rhs, &want, "la asignación");
                mk(TExprKind::Assign(p, Box::new(v)), Ty::Unit)
            }
            ExprKind::AssignOp(op, lhs, rhs) => {
                let mut p = match self.target(lhs) {
                    Ok(p) => p,
                    Err(v) => {
                        self.expr(rhs, None);
                        return *v;
                    }
                };
                // `r += 1` con `r: &mut i32` es un error habitual: se explica aparte.
                if let Ty::Ref(..) = self.shallow(&p.ty) {
                    let shown = self.show(&p.ty);
                    self.s.diags.push(
                        Diagnostic::error(
                            "E0368",
                            lhs.span,
                            format!("no se puede aplicar `{}=` a `{shown}`", op.symbol()),
                        )
                        .label("es una referencia")
                        .hint("modifica el valor apuntado con `*`"),
                    );
                    self.expr(rhs, None);
                    return error(span);
                }
                let ty = p.ty.clone();
                let shift = matches!(op, BinOp::Shl | BinOp::Shr);
                let v = self.expr(rhs, (!shift).then_some(&ty));
                if self.changes_operand(&p, &v) {
                    return error(span);
                }
                let v = self.operand(v);
                let deref = self.deref_hint(&v);
                if !self.operands(span, *op, &ty, &v, deref) {
                    return error(span);
                }
                p.ty = ty;
                mk(TExprKind::AssignOp(*op, p, Box::new(v)), Ty::Unit)
            }
            ExprKind::Cast(a, ty) => self.cast(span, a, ty),
            ExprKind::Call(name, args) => self.call(span, name, args),
            ExprKind::Len(a) => {
                let mut p = match self.place(a, false) {
                    Ok(p) => p,
                    Err(v) => return *v,
                };
                self.auto_deref(&mut p);
                match (self.shallow(&p.ty), &p.root) {
                    (Ty::Error, _) => error(span),
                    (Ty::Array(_, n), Root::Local(_) | Root::Const(_)) => {
                        let ty = match expected.map(|t| self.shallow(t)) {
                            Some(t) if t.is_int() => t,
                            _ => self.int_var(),
                        };
                        mk(TExprKind::Len(p, n), ty)
                    }
                    (Ty::Array(..), _) => {
                        self.s.diags.push(
                            Diagnostic::error("S0009", span, "`.len()` sobre un array temporal")
                                .label("el array todavía no está en ninguna variable")
                                .hint("guárdalo antes: `let a = …;` y después `a.len()`"),
                        );
                        error(span)
                    }
                    (t, _) => {
                        let shown = self.show(&t);
                        self.s.diags.push(
                            Diagnostic::error("E0599", span, "`.len()` solo existe en arrays")
                                .label(format!("esto es `{shown}`"))
                                .hint("solo los arrays tienen longitud"),
                        );
                        error(span)
                    }
                }
            }
            ExprKind::Array(items) => self.array(span, items, expected),
            ExprKind::Repeat(v, n) => {
                let want = self.elem_hint(expected);
                let v = self.expr(v, want.as_ref());
                let v = match &want {
                    Some(w) => self.coerce(v, w, "un elemento del array"),
                    None => v,
                };
                let Some(n) = self.s.array_len(n) else {
                    return error(span);
                };
                let ty = self.shallow(&v.ty);
                if matches!(ty, Ty::Error | Ty::Never) {
                    return v;
                }
                if !self.storable(&ty, span) {
                    return error(span);
                }
                if !self.s.array_ok(&ty, n, v.span, span) {
                    return error(span);
                }
                if n > 1 && !self.s.types.is_copy(&ty) && !self.is_repeatable(&v) {
                    let shown = self.show(&ty);
                    self.s.diags.push(
                        Diagnostic::error("E0277", v.span, "`[valor; N]` necesita un valor `Copy`")
                            .label(format!("`{shown}` se mueve y no se puede repetir"))
                            .hint("repite una constante (`const`) o escribe cada elemento"),
                    );
                    return error(span);
                }
                let ty = Ty::Array(Arc::new(v.ty.clone()), n);
                mk(TExprKind::Repeat(Box::new(v), n), ty)
            }
            ExprKind::StructLit(name, fields) => self.struct_lit(span, name, fields),
            ExprKind::Ref(mutable, inner) => self.reference(span, *mutable, inner, expected),
            ExprKind::If(c, t, f) => self.if_expr(span, c, t, f.as_deref(), expected),
            ExprKind::While(c, b) => {
                self.loops.push(LoopCx {
                    result: None,
                    has_break: false,
                    condition: true,
                });
                let c = self.check(c, &Ty::Bool, "la condición del `while`");
                self.loops.pop();
                let b = self.loop_body(b, None);
                mk(TExprKind::While(Box::new(c), b.0), Ty::Unit)
            }
            ExprKind::Loop(b) => {
                let result = expected.cloned().unwrap_or(Ty::Never);
                let (b, cx) = self.loop_body(b, Some(result));
                let ty = match cx {
                    Some(l) if l.has_break => l.result.unwrap_or(Ty::Unit),
                    _ => Ty::Never,
                };
                mk(TExprKind::Loop(b), ty)
            }
            ExprKind::For {
                var,
                lo,
                hi,
                inclusive,
                body,
            } => self.for_expr(span, var, lo, hi, *inclusive, body),
            ExprKind::Match(s, arms) => self.match_expr(span, s, arms, expected),
            ExprKind::Block(b) => {
                let b = self.block(b, expected);
                let ty = b.ty.clone();
                mk(TExprKind::Block(b), ty)
            }
            ExprKind::Break(v) => self.break_expr(span, v.as_deref()),
            ExprKind::Continue => {
                self.inside_loop(span, "continue");
                mk(TExprKind::Continue, Ty::Never)
            }
            ExprKind::Return(v) => {
                if self.in_const {
                    self.s.diags.push(
                        Diagnostic::error("E0572", span, "`return` fuera de una función")
                            .label("una constante no tiene de dónde volver"),
                    );
                    return mk(TExprKind::Return(None), Ty::Never);
                }
                let ret = self.ret.clone();
                let v = match v {
                    Some(v) => Some(Box::new(self.check(v, &ret, "el valor de retorno"))),
                    None => {
                        if !matches!(ret, Ty::Unit | Ty::Error) {
                            self.mismatch(span, &ret, &Ty::Unit, "el `return`");
                        }
                        None
                    }
                };
                mk(TExprKind::Return(v), Ty::Never)
            }
        }
    }

    /// Exige que haya un bucle del que salir con `break` o `continue`.
    fn inside_loop(&mut self, span: Span, kw: &str) {
        let d = match self.loops.last() {
            Some(l) if !l.condition => return,
            // Rust lo prohíbe: no se vería a qué bucle se refiere.
            Some(_) => Diagnostic::error(
                "E0590",
                span,
                format!("`{kw}` en la condición de un `while`"),
            )
            .label("aquí todavía no se está dentro del bucle")
            .hint("usa `loop { … }` y sal de él con un `if` en el cuerpo"),
            None => Diagnostic::error("E0268", span, format!("`{kw}` fuera de un bucle"))
                .label("no hay ningún bucle que lo contenga"),
        };
        self.s.diags.push(d);
    }

    fn break_expr(&mut self, span: Span, v: Option<&Expr>) -> TExpr {
        let mk = |v| TExpr {
            kind: TExprKind::Break(v),
            ty: Ty::Never,
            span,
        };
        self.inside_loop(span, "break");
        let Some(l) = self.loops.last().filter(|l| !l.condition) else {
            return mk(None);
        };
        let Some(guess) = l.result.clone() else {
            if let Some(v) = v {
                self.s.diags.push(
                    Diagnostic::error("E0571", v.span, "`break` con valor fuera de un `loop`")
                        .label("`while` y `for` no producen ningún valor")
                        .hint("usa `loop { … }` o una variable `let mut`"),
                );
            }
            return mk(None);
        };
        let found = match v {
            Some(v) => self.expr(v, Some(&guess).filter(|t| **t != Ty::Never)),
            None => unit(span),
        };
        // El valor puede contener otro `break` de este bucle, que cuenta antes que este.
        let Some(l) = self.loops.last_mut() else {
            return mk(None);
        };
        let first = !std::mem::replace(&mut l.has_break, true);
        let want = l.result.clone().unwrap_or(guess);
        // El primer `break` fija el tipo si el contexto no lo ha hecho.
        let free = want == Ty::Never;
        let want = if first && v.is_none() {
            Ty::Unit
        } else if free {
            found.ty.clone()
        } else {
            want
        };
        l.result = Some(want.clone());
        // Sin un tipo que lo exija, un `&mut T` se mueve en lugar de volver a prestarse.
        let found = if free {
            found
        } else {
            self.coerce(found, &want, "el valor del `break`")
        };
        mk(v.is_some().then(|| Box::new(found)))
    }

    fn loop_body(&mut self, b: &ast::Block, result: Option<Ty>) -> (TBlock, Option<LoopCx>) {
        self.loops.push(LoopCx {
            result,
            has_break: false,
            condition: false,
        });
        let mut t = self.maybe(|cx| cx.block(b, Some(&Ty::Unit)));
        // El cuerpo no debe producir ningún valor.
        self.coerce_tail(&mut t, &Ty::Unit, "el cuerpo del bloque");
        if self.shallow(&t.ty) != Ty::Never {
            t.ty = Ty::Unit;
        }
        (t, self.loops.pop())
    }

    // --- Lugares -------------------------------------------------------------

    /// Lugar que designa `e`. Si `e` es un valor, se guarda en un temporal.
    ///
    /// `Err` si no hay lugar: lleva la expresión que ocupa su puesto, que tiene un error o nunca
    /// termina, como en `(return 1).x`.
    fn place(&mut self, e: &Expr, quiet_use: bool) -> Result<Place, Box<TExpr>> {
        match &e.kind {
            ExprKind::Path(name) => self.path(name, e.span, quiet_use),
            ExprKind::Deref(inner) => {
                let mut p = self.place(inner, false)?;
                match self.shallow(&p.ty) {
                    Ty::Ref(m, t) => {
                        p.proj.push(Proj {
                            kind: ProjKind::Deref(m),
                            ty: (*t).clone(),
                        });
                        p.ty = (*t).clone();
                        p.span = e.span;
                        Ok(p)
                    }
                    Ty::Error => Err(Box::new(error(e.span))),
                    t => {
                        let shown = self.show(&t);
                        self.s.diags.push(
                            Diagnostic::error(
                                "E0614",
                                e.span,
                                format!("no se puede seguir con `*` un valor `{shown}`"),
                            )
                            .label("no es una referencia"),
                        );
                        Err(Box::new(error(e.span)))
                    }
                }
            }
            ExprKind::Field(inner, field) => {
                let mut p = self.place(inner, false)?;
                self.auto_deref(&mut p);
                let ty = self.shallow(&p.ty);
                if ty == Ty::Error {
                    return Err(Box::new(error(e.span)));
                }
                let Ty::Struct(id) = ty else {
                    let shown = self.show(&ty);
                    self.s.diags.push(
                        Diagnostic::error(
                            "E0610",
                            field.span,
                            format!("`{shown}` no tiene campos"),
                        )
                        .label("solo los `struct` tienen campos"),
                    );
                    return Err(Box::new(error(e.span)));
                };
                let def = &self.s.types.structs[id];
                let Some(i) = def.fields.iter().position(|(n, _)| *n == field.name) else {
                    let near = closest(&field.name, def.fields.iter().map(|(n, _)| n));
                    let names: Vec<&str> = def.fields.iter().map(|(n, _)| &**n).take(12).collect();
                    let hint = match near {
                        Some(n) => format!("¿querías decir `{n}`?"),
                        None => format!("los campos son: {}", names.join(", ")),
                    };
                    let d = Diagnostic::error(
                        "E0609",
                        field.span,
                        format!("`{}` no tiene el campo `{}`", def.name, field.name),
                    )
                    .label("campo desconocido")
                    .hint(hint);
                    self.s.diags.push(d);
                    return Err(Box::new(error(e.span)));
                };
                let ty = def.fields[i].1.clone();
                p.proj.push(Proj {
                    kind: ProjKind::Field(i),
                    ty: ty.clone(),
                });
                p.ty = ty;
                p.span = e.span;
                Ok(p)
            }
            ExprKind::Index(inner, idx) => {
                let p = self.place(inner, false);
                let i = self.expr(idx, None);
                let mut p = p?;
                self.auto_deref(&mut p);
                let ity = self.shallow(&i.ty);
                if !ity.is_int() && !matches!(ity, Ty::Error | Ty::Never) {
                    let shown = self.show(&ity);
                    let mut d = Diagnostic::error("E0277", idx.span, "índice de tipo no válido")
                        .label(format!("se esperaba `i32` o `u32` y se encontró `{shown}`"));
                    if let Some(h) = self.deref_hint(&i) {
                        d = d.hint(h);
                    }
                    self.s.diags.push(d);
                    return Err(Box::new(error(e.span)));
                }
                match self.shallow(&p.ty) {
                    Ty::Array(t, n) => {
                        p.proj.push(Proj {
                            kind: ProjKind::Index(Box::new(i), n),
                            ty: (*t).clone(),
                        });
                        p.ty = (*t).clone();
                        p.span = e.span;
                        Ok(p)
                    }
                    Ty::Error => Err(Box::new(error(e.span))),
                    t => {
                        let shown = self.show(&t);
                        self.s.diags.push(
                            Diagnostic::error(
                                "E0608",
                                inner.span,
                                format!("no se puede indexar un valor `{shown}`"),
                            )
                            .label("no es un array"),
                        );
                        Err(Box::new(error(e.span)))
                    }
                }
            }
            _ => {
                let v = self.expr(e, None);
                let ty = self.shallow(&v.ty);
                if matches!(ty, Ty::Error | Ty::Never) {
                    return Err(Box::new(v));
                }
                let l = self.hidden(v.ty.clone(), e.span);
                Ok(Place {
                    ty: v.ty.clone(),
                    root: Root::Temp(l, Box::new(v)),
                    proj: Vec::new(),
                    span: e.span,
                })
            }
        }
    }

    fn path(&mut self, name: &Arc<str>, span: Span, quiet_use: bool) -> Result<Place, Box<TExpr>> {
        if let Some(l) = self.lookup(name) {
            self.used[l] |= !quiet_use;
            let ty = self.locals[l].ty.clone();
            let p = Place {
                root: Root::Local(l),
                proj: Vec::new(),
                ty: ty.clone(),
                span,
            };
            // Tras `let x = return 1;` todo lo que use `x` es inalcanzable.
            return if ty == Ty::Never {
                let kind = TExprKind::Read(p);
                Err(Box::new(TExpr { kind, ty, span }))
            } else {
                Ok(p)
            };
        }
        if let Some(&id) = self.s.const_names.get(name) {
            let ty = self.s.const_ty(id, span);
            return Ok(Place {
                root: Root::Const(id),
                proj: Vec::new(),
                ty,
                span,
            });
        }
        if &**name == "_" {
            self.s.diags.push(
                Diagnostic::error("E0425", span, "`_` no es una expresión")
                    .label("no guarda ningún valor")
                    .hint("da un nombre a la variable para leerla; para descartar: `let _ = …`"),
            );
            return Err(Box::new(error(span)));
        }
        let mut d = Diagnostic::error("E0425", span, format!("no existe `{name}` en este ámbito"))
            .label("nombre desconocido");
        if self.s.fn_names.contains_key(name) || is_intrinsic(name) {
            d = d.hint(format!("es una función: llámala con `{name}(…)`"));
        } else if self.in_const {
            d = d.hint("una constante solo puede usar otras constantes");
        } else {
            let visible = self.names.iter().filter(|(_, v)| !v.is_empty());
            let all = visible.map(|(n, _)| n).chain(self.s.const_names.keys());
            if let Some(c) = closest(name, all) {
                d = d.hint(format!("¿querías decir `{c}`?"));
            }
        }
        self.s.diags.push(d);
        Err(Box::new(error(span)))
    }

    /// Sigue las referencias, como hace Rust en `r.campo` y `r[i]`.
    fn auto_deref(&mut self, p: &mut Place) {
        if let Ty::Ref(m, t) = self.shallow(&p.ty) {
            p.proj.push(Proj {
                kind: ProjKind::Deref(m),
                ty: (*t).clone(),
            });
            p.ty = (*t).clone();
        }
    }

    /// Lado izquierdo de una asignación.
    fn target(&mut self, e: &Expr) -> Result<Place, Box<TExpr>> {
        let p = self.place(e, true)?;
        let bad = match &p.root {
            Root::Temp(..) => "esto es un valor temporal, no una variable",
            Root::Const(_) => "las constantes no se pueden modificar",
            Root::Local(_) => return Ok(p),
        };
        self.s.diags.push(
            Diagnostic::error("E0070", e.span, "no se puede asignar a esta expresión").label(bad),
        );
        Err(Box::new(error(e.span)))
    }

    /// Cómo leer el escalar al que apunta `e`, para los sitios donde hay que escribir el `*`.
    fn deref_hint(&self, e: &TExpr) -> Option<String> {
        let Ty::Ref(_, t) = self.shallow(&e.ty) else {
            return None;
        };
        if !t.is_number() {
            return None;
        }
        Some(match &e.kind {
            TExprKind::Read(Place {
                root: Root::Local(l),
                proj,
                ..
            }) if proj.is_empty() => {
                format!("es una referencia: escribe `*{}`", self.locals[*l].name)
            }
            TExprKind::Ref(..) => "quita el `&`: aquí hace falta el valor".to_owned(),
            _ => "es una referencia: escribe `*` delante para leer su valor".to_owned(),
        })
    }

    /// Valor de un operando: Rust admite `r + 1` y `-r` con `r: &i32`, pero no con `r: &mut i32`.
    fn operand(&self, e: TExpr) -> TExpr {
        let Ty::Ref(false, t) = self.shallow(&e.ty) else {
            return e;
        };
        if !t.is_number() {
            return e;
        }
        let (ty, span) = ((*t).clone(), e.span);
        // El préstamo de `&x + f()` duraría hasta sumar: en ese caso se pide el valor.
        let TExprKind::Read(mut p) = e.kind else {
            return e;
        };
        p.proj.push(Proj {
            kind: ProjKind::Deref(false),
            ty: ty.clone(),
        });
        p.ty = ty.clone();
        TExpr {
            kind: TExprKind::Read(p),
            ty,
            span,
        }
    }

    /// En `a[i] += r` con `r: &i32` Rust calcula antes el lugar que `r`, al revés que con `*r`.
    /// Solo se nota si el índice cambia `r`, y en ese caso se rechaza.
    fn changes_operand(&mut self, target: &Place, v: &TExpr) -> bool {
        let TExprKind::Read(Place {
            root: Root::Local(r),
            ..
        }) = &v.kind
        else {
            return false;
        };
        if !matches!(self.shallow(&v.ty), Ty::Ref(false, _)) {
            return false;
        }
        let mut found = false;
        target.visit(&mut |e| {
            if let TExprKind::Assign(p, _) = &e.kind {
                found |= p.proj.is_empty() && matches!(&p.root, Root::Local(l) if l == r);
            }
        });
        if found {
            let name = &self.locals[*r].name;
            self.s.diags.push(
                Diagnostic::error(
                    "S0010",
                    v.span,
                    format!("el índice de la izquierda cambia `{name}`"),
                )
                .label("no está claro qué valor se usa")
                .hint("calcula antes el índice en una variable"),
            );
        }
        found
    }

    // --- Operadores ----------------------------------------------------------

    fn unary(&mut self, span: Span, op: UnOp, a: &Expr, expected: Option<&Ty>) -> TExpr {
        let v = self.expr(a, expected);
        let v = self.operand(v);
        let ty = self.shallow(&v.ty);
        let kind = match (op, &ty) {
            (_, Ty::Error | Ty::Never) => return v,
            // Con un `u32` esperado, `-1` es un error de Rust que se detecta al terminar.
            (UnOp::Neg, Ty::I32 | Ty::U32 | Ty::IntVar(_)) => TUnOp::Neg,
            (UnOp::Not, Ty::Bool) => TUnOp::BoolNot,
            (UnOp::Not, t) if t.is_int() => TUnOp::BitNot,
            _ => {
                let shown = self.show(&ty);
                let sym = if op == UnOp::Neg { "-" } else { "!" };
                let mut d = Diagnostic::error(
                    "E0600",
                    span,
                    format!("no se puede aplicar `{sym}` a un valor `{shown}`"),
                )
                .label("operador no válido para este tipo");
                if let Some(h) = self.deref_hint(&v) {
                    d = d.hint(h);
                }
                self.s.diags.push(d);
                return error(span);
            }
        };
        TExpr {
            ty: v.ty.clone(),
            kind: TExprKind::Unary(kind, Box::new(v)),
            span,
        }
    }

    /// Comprueba que `a op b` tiene sentido, unificando los tipos. `deref` es la pista si alguno
    /// es una referencia.
    fn operands(
        &mut self,
        span: Span,
        op: BinOp,
        a: &Ty,
        b: &TExpr,
        deref: Option<String>,
    ) -> bool {
        let (x, y) = (self.shallow(a), self.shallow(&b.ty));
        if matches!(x, Ty::Error | Ty::Never) || matches!(y, Ty::Error | Ty::Never) {
            return x != Ty::Error && y != Ty::Error;
        }
        let shift = matches!(op, BinOp::Shl | BinOp::Shr);
        let ok_type = |t: &Ty| match op {
            BinOp::And | BinOp::Or | BinOp::Xor | BinOp::Eq | BinOp::Ne => t.is_number(),
            _ => t.is_int(),
        };
        if !ok_type(&x) || (shift && !y.is_int()) || deref.is_some() {
            let (sx, sy) = (self.show(&x), self.show(&y));
            let mut d = Diagnostic::error(
                "E0369",
                span,
                format!("no se puede aplicar `{}` a `{sx}` y `{sy}`", op.symbol()),
            )
            .label("operación no definida para estos tipos");
            if let Some(h) = deref {
                d = d.hint(h);
            } else if let Ty::Enum(_) = x {
                d = d.hint("los enums se comparan con `match`");
            } else if let Ty::Ref(..) = x {
                d = d.hint("sigue la referencia con `*`");
            } else if x.is_aggregate() {
                d = d.hint("opera sobre cada campo o elemento");
            }
            self.s.diags.push(d);
            return false;
        }
        if !shift && !self.unify(&x, &y) {
            self.mismatch(b.span, &x, &y, &format!("el operador `{}`", op.symbol()));
            return false;
        }
        true
    }

    fn binary(
        &mut self,
        span: Span,
        op: BinOp,
        a: &Expr,
        b: &Expr,
        expected: Option<&Ty>,
    ) -> TExpr {
        let cmp = op.is_comparison();
        let shift = matches!(op, BinOp::Shl | BinOp::Shr);
        let hint = if cmp { None } else { expected };
        let mut x = self.expr(a, hint);
        if !cmp {
            x = self.operand(x);
        }
        let mut y = self.expr(b, (!shift).then_some(&x.ty));
        // Dos referencias se comparan por el valor apuntado; una referencia y un entero, no.
        let is_ref = |e: &TExpr| matches!(self.shallow(&e.ty), Ty::Ref(..));
        let both = cmp && is_ref(&x) && is_ref(&y);
        let explicit = |e: &TExpr| matches!(e.kind, TExprKind::Ref(..));
        let mut deref = None;
        if both && (explicit(&x) || explicit(&y)) {
            deref =
                Some("compara los valores: sin `&`, y con `*` delante de las referencias".into());
        } else if !cmp || both {
            (x, y) = (self.operand(x), self.operand(y));
        }
        let xt = x.ty.clone();
        let deref = deref
            .or_else(|| self.deref_hint(&x))
            .or_else(|| self.deref_hint(&y));
        if !self.operands(span, op, &xt, &y, deref) {
            return error(span);
        }
        let ty = if cmp { Ty::Bool } else { xt };
        TExpr {
            kind: TExprKind::Binary(op, Box::new(x), Box::new(y)),
            ty,
            span,
        }
    }

    fn cast(&mut self, span: Span, a: &Expr, ty: &ast::TypeExpr) -> TExpr {
        let to = self.s.resolve_ty(ty, false);
        if let ExprKind::Char(c) = a.kind {
            if to == Ty::U32 {
                return TExpr {
                    kind: TExprKind::Int(c as u32),
                    ty: Ty::U32,
                    span,
                };
            }
        }
        // `3000000000 as u32` y `!0 as u32`: el literal toma el tipo de destino.
        let v = self.expr(a, is_int_literal(a).then_some(&to));
        let from = self.shallow(&v.ty);
        if to == Ty::Error {
            return error(span);
        }
        if matches!(from, Ty::Error | Ty::Never) {
            return v;
        }
        let plain_enum = match &from {
            Ty::Enum(id) => !self.s.types.enums[*id].has_payload(),
            _ => false,
        };
        let ok = to.is_int() && (from.is_int() || from == Ty::Bool || plain_enum)
            || to == Ty::Bool && from == Ty::Bool;
        if !ok {
            let (f, t) = (self.show(&from), self.show(&to));
            let mut d = Diagnostic::error(
                "E0605",
                span,
                format!("no se puede convertir `{f}` en `{t}`"),
            )
            .label("conversión no válida");
            if to == Ty::Bool {
                d = d.hint("compara con cero: `… != 0`");
            } else if let Ty::Enum(_) = from {
                d = d.hint("tiene variantes con datos: usa `match`");
            } else if let Some(h) = self.deref_hint(&v) {
                d = d.hint(h);
            }
            self.s.diags.push(d);
            return error(span);
        }
        TExpr {
            kind: TExprKind::Cast(Box::new(v)),
            ty: to,
            span,
        }
    }

    // --- Llamadas y valores compuestos ---------------------------------------

    fn call(&mut self, span: Span, name: &ast::Ident, args: &[Expr]) -> TExpr {
        let intrinsic = Intrinsic::ALL.iter().find(|i| i.name() == &*name.name);
        let user = self.s.fn_names.get(&name.name).copied();
        let (params, ret, decl) = match (intrinsic, user) {
            _ if self.in_const => {
                self.s.diags.push(
                    Diagnostic::error("E0015", span, "no se pueden llamar funciones aquí")
                        .label("una constante se calcula al compilar"),
                );
                return error(span);
            }
            _ if self.lookup(&name.name).is_some() => {
                self.s.diags.push(
                    Diagnostic::error(
                        "E0618",
                        name.span,
                        format!("`{}` es una variable, no una función", name.name),
                    )
                    .label("no se puede llamar")
                    .hint("cambia el nombre de la variable, que tapa el de la función"),
                );
                for a in args {
                    self.expr(a, None);
                }
                return error(span);
            }
            (Some(i), _) => {
                let (p, r) = i.signature();
                (p.to_vec(), r, None)
            }
            (_, Some(id)) => {
                self.s.used_fns[id] = true;
                let sig = &self.s.sigs[id];
                (sig.params.clone(), sig.ret.clone(), Some(sig.span))
            }
            _ => {
                let mut d = Diagnostic::error(
                    "E0425",
                    name.span,
                    format!("no existe la función `{}`", name.name),
                )
                .label("función desconocida");
                let known: Vec<Arc<str>> = Intrinsic::ALL.iter().map(|i| i.name().into()).collect();
                if let Some(c) = closest(&name.name, self.s.fn_names.keys().chain(&known)) {
                    d = d.hint(format!("¿querías decir `{c}`?"));
                }
                self.s.diags.push(d);
                for a in args {
                    self.expr(a, None);
                }
                return error(span);
            }
        };
        if params.len() != args.len() {
            let mut d = Diagnostic::error(
                "E0061",
                span,
                format!(
                    "`{}` recibe {} argumento{} y se le pasan {}",
                    name.name,
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    args.len()
                ),
            )
            .label("número de argumentos incorrecto");
            if let Some(s) = decl {
                d = d.also(s, "definida aquí");
            }
            self.s.diags.push(d);
        }
        let mut out = Vec::new();
        for (i, a) in args.iter().enumerate() {
            match params.get(i) {
                Some(t) => {
                    let what = format!("el argumento {} de `{}`", i + 1, name.name);
                    out.push(self.check(a, t, &what));
                }
                None => {
                    self.expr(a, None);
                }
            }
        }
        if params.len() != args.len() {
            return error(span);
        }
        let kind = match (intrinsic, user) {
            (Some(i), _) => TExprKind::Intrinsic(*i, out),
            (_, Some(id)) => TExprKind::Call(id, out),
            _ => return error(span),
        };
        TExpr {
            kind,
            ty: ret,
            span,
        }
    }

    fn elem_hint(&self, expected: Option<&Ty>) -> Option<Ty> {
        match expected.map(|t| self.shallow(t)) {
            Some(Ty::Array(t, _)) => Some((*t).clone()),
            _ => None,
        }
    }

    /// ¿Se puede guardar este tipo dentro de un array?
    fn storable(&mut self, ty: &Ty, span: Span) -> bool {
        match ty {
            Ty::Error => false,
            Ty::Ref(..) => {
                let shown = self.show(ty);
                self.s.diags.push(
                    Diagnostic::error("S0003", span, format!("no hay arrays de `{shown}`"))
                        .label("elemento no admitido")
                        .hint("las referencias solo se usan en parámetros y variables"),
                );
                false
            }
            _ => true,
        }
    }

    /// Valor que se puede repetir aunque no sea `Copy`: una constante, como en Rust, o un array
    /// constante de elementos `Copy`, que aquí se mueve pero en Rust se copia.
    fn is_repeatable(&self, e: &TExpr) -> bool {
        match &e.kind {
            TExprKind::Read(p) if matches!(p.root, Root::Const(_)) && p.proj.is_empty() => true,
            _ => self.s.types.is_rust_copy(&e.ty) && self.is_const_value(e),
        }
    }

    /// Literales y constantes.
    fn is_const_value(&self, e: &TExpr) -> bool {
        match &e.kind {
            TExprKind::Int(_) | TExprKind::Str(_) => true,
            TExprKind::Read(p) => {
                matches!(p.root, Root::Const(_))
                    && !p.proj.iter().any(|p| matches!(p.kind, ProjKind::Index(..)))
            }
            TExprKind::Unary(_, a) | TExprKind::Cast(a) | TExprKind::Repeat(a, _) => {
                self.is_const_value(a)
            }
            TExprKind::Array(v) => v.iter().all(|e| self.is_const_value(e)),
            TExprKind::Struct(_, f) => f.iter().all(|(_, e)| self.is_const_value(e)),
            TExprKind::Enum(_, _, p) => p.as_ref().is_none_or(|e| self.is_const_value(e)),
            _ => false,
        }
    }

    fn array(&mut self, span: Span, items: &[Expr], expected: Option<&Ty>) -> TExpr {
        if items.is_empty() {
            self.s.diags.push(
                Diagnostic::error("S0004", span, "array vacío")
                    .label("debe tener al menos un elemento"),
            );
            return error(span);
        }
        let mut want = self.elem_hint(expected);
        let mut out: Vec<TExpr> = Vec::new();
        let mut ok = true;
        for e in items {
            let v = match &want {
                Some(w) => self.check(e, w, "un elemento del array"),
                None => {
                    let v = self.expr(e, None);
                    // Un `return` o un `break` no dice de qué tipo son los demás.
                    want = (self.shallow(&v.ty) != Ty::Never).then(|| v.ty.clone());
                    v
                }
            };
            ok &= self.shallow(&v.ty) != Ty::Error;
            out.push(v);
        }
        let elem = want.unwrap_or(Ty::Never);
        let elem_ty = self.shallow(&elem);
        let n = out.len() as u32;
        let ty = if elem_ty == Ty::Never {
            Ty::Never
        } else {
            ok = ok
                && self.storable(&elem_ty, span)
                && self.s.array_ok(&elem_ty, n, items[0].span, span);
            Ty::Array(Arc::new(elem), n)
        };
        if !ok {
            return error(span);
        }
        TExpr {
            ty,
            kind: TExprKind::Array(out),
            span,
        }
    }

    fn struct_lit(
        &mut self,
        span: Span,
        name: &ast::Ident,
        fields: &[(ast::Ident, Expr)],
    ) -> TExpr {
        let Some(Ty::Struct(id)) = self.s.type_names.get(&name.name).cloned() else {
            let mut d = Diagnostic::error(
                "E0422",
                name.span,
                format!("no existe el struct `{}`", name.name),
            )
            .label("struct desconocido");
            if let Some(c) = closest(&name.name, self.s.type_names.keys()) {
                d = d.hint(format!("¿querías decir `{c}`?"));
            }
            self.s.diags.push(d);
            for (_, e) in fields {
                self.expr(e, None);
            }
            return error(span);
        };
        if !self.s.struct_ready(id, name.span) {
            return error(span);
        }
        let defs = self.s.types.structs[id].fields.clone();
        let mut seen: Vec<Option<Span>> = vec![None; defs.len()];
        let mut out = Vec::new();
        let mut ok = true;
        for (f, e) in fields {
            let Some(i) = defs.iter().position(|(n, _)| *n == f.name) else {
                let near = closest(&f.name, defs.iter().map(|(n, _)| n));
                let mut d = Diagnostic::error(
                    "E0560",
                    f.span,
                    format!("`{}` no tiene el campo `{}`", name.name, f.name),
                )
                .label("campo desconocido");
                if let Some(n) = near {
                    d = d.hint(format!("¿querías decir `{n}`?"));
                }
                self.s.diags.push(d);
                self.expr(e, None);
                ok = false;
                continue;
            };
            if let Some(first) = seen[i].replace(f.span) {
                self.s.diags.push(
                    Diagnostic::error(
                        "E0062",
                        f.span,
                        format!("el campo `{}` se indica dos veces", f.name),
                    )
                    .label("repetido")
                    .also(first, "primer valor"),
                );
                ok = false;
            }
            let v = self.check(e, &defs[i].1, &format!("el campo `{}`", f.name));
            out.push((i, v));
        }
        let missing: Vec<String> = defs
            .iter()
            .zip(&seen)
            .filter(|(_, s)| s.is_none())
            .map(|((n, _), _)| format!("`{n}`"))
            .collect();
        if !missing.is_empty() {
            self.s.diags.push(
                Diagnostic::error(
                    "E0063",
                    span,
                    format!("faltan campos de `{}`: {}", name.name, missing.join(", ")),
                )
                .label("hay que dar valor a todos los campos"),
            );
            ok = false;
        }
        if !ok {
            return error(span);
        }
        TExpr {
            kind: TExprKind::Struct(id, out),
            ty: Ty::Struct(id),
            span,
        }
    }

    /// Busca `Enum::Variante`.
    fn find_variant(&mut self, en: &ast::Ident, v: &ast::Ident) -> Option<(usize, usize)> {
        let Some(Ty::Enum(id)) = self.s.type_names.get(&en.name).cloned() else {
            let mut d =
                Diagnostic::error("E0433", en.span, format!("no existe el enum `{}`", en.name))
                    .label("enum desconocido");
            if let "i32" | "u32" | "core" | "std" | "Some" | "None" = &*en.name {
                d = d.hint("no hay biblioteca estándar en Mini-Rust");
            } else if let Some(c) = closest(&en.name, self.s.type_names.keys()) {
                d = d.hint(format!("¿querías decir `{c}`?"));
            }
            self.s.diags.push(d);
            return None;
        };
        let def = &self.s.types.enums[id];
        if let Some(i) = def.variants.iter().position(|(n, _)| *n == v.name) {
            return Some((id, i));
        }
        let near = closest(&v.name, def.variants.iter().map(|(n, _)| n));
        let mut d = Diagnostic::error(
            "E0599",
            v.span,
            format!("`{}` no tiene la variante `{}`", en.name, v.name),
        )
        .label("variante desconocida")
        .also(def.span, "enum definido aquí");
        if let Some(n) = near {
            d = d.hint(format!("¿querías decir `{}::{n}`?", en.name));
        }
        self.s.diags.push(d);
        None
    }

    fn variant(
        &mut self,
        span: Span,
        en: &ast::Ident,
        v: &ast::Ident,
        args: Option<&[Expr]>,
    ) -> TExpr {
        let Some((id, i)) = self.find_variant(en, v) else {
            for a in args.unwrap_or(&[]) {
                self.expr(a, None);
            }
            return error(span);
        };
        let payload = self.s.types.enums[id].variants[i].1.clone();
        let value = match (&payload, args) {
            (None, None) => None,
            (Some(t), Some([a])) => Some(Box::new(self.check(
                a,
                t,
                &format!("`{}::{}`", en.name, v.name),
            ))),
            _ => {
                let msg = match payload {
                    Some(t) => format!("lleva un dato `{}`", self.show(&t)),
                    None => "no lleva datos".to_owned(),
                };
                self.s.diags.push(
                    Diagnostic::error(
                        "E0061",
                        span,
                        format!("uso incorrecto de `{}::{}`", en.name, v.name),
                    )
                    .label(msg),
                );
                return error(span);
            }
        };
        TExpr {
            kind: TExprKind::Enum(id, i, value),
            ty: Ty::Enum(id),
            span,
        }
    }

    fn reference(
        &mut self,
        span: Span,
        mutable: bool,
        inner: &Expr,
        expected: Option<&Ty>,
    ) -> TExpr {
        // El tipo esperado ayuda a tipar `&[1, 2, 3]` como `&[u32; 3]`.
        let want = match expected.map(|t| self.shallow(t)) {
            Some(Ty::Ref(_, t)) => Some((*t).clone()),
            _ => None,
        };
        let is_place = matches!(
            inner.kind,
            ExprKind::Path(_) | ExprKind::Index(..) | ExprKind::Field(..) | ExprKind::Deref(_)
        );
        let p = if is_place {
            match self.place(inner, false) {
                Ok(p) => p,
                Err(v) => return *v,
            }
        } else {
            let v = self.expr(inner, want.as_ref());
            if matches!(self.shallow(&v.ty), Ty::Error | Ty::Never) {
                return v;
            }
            let l = self.hidden(v.ty.clone(), inner.span);
            Place {
                ty: v.ty.clone(),
                root: Root::Temp(l, Box::new(v)),
                proj: Vec::new(),
                span: inner.span,
            }
        };
        let ty = self.shallow(&p.ty);
        match ty {
            Ty::Error => return error(span),
            Ty::Ref(..) => {
                self.s.diags.push(
                    Diagnostic::error("S0003", span, "no hay referencias a referencias")
                        .label("esto ya es una referencia")
                        .hint("pásala directamente, sin `&`"),
                );
                return error(span);
            }
            Ty::Str | Ty::Unit => {
                let shown = self.show(&ty);
                self.s.diags.push(
                    Diagnostic::error("S0003", span, format!("no se puede prestar un `{shown}`"))
                        .label("pasa el valor directamente"),
                );
                return error(span);
            }
            _ => {}
        }
        if let (Root::Const(_), true) = (&p.root, mutable) {
            self.s.diags.push(
                Diagnostic::error(
                    "E0764",
                    span,
                    "no se puede prestar una constante como `&mut`",
                )
                .label("las constantes no cambian")
                .hint("cópiala antes: `let mut x = CONSTANTE;`"),
            );
            return error(span);
        }
        if let (Root::Local(l), true) = (&p.root, p.proj.is_empty()) {
            self.locals[*l].addr_taken = true;
        }
        TExpr {
            ty: Ty::Ref(mutable, Arc::new(p.ty.clone())),
            kind: TExprKind::Ref(mutable, p),
            span,
        }
    }

    // --- Control de flujo ----------------------------------------------------

    /// Tipo común de dos ramas; `None` si son incompatibles.
    fn join(&mut self, a: &Ty, b: &Ty) -> Option<Ty> {
        match (self.shallow(a), self.shallow(b)) {
            (Ty::Never, t) | (t, Ty::Never) => Some(t),
            (Ty::Error, _) | (_, Ty::Error) => Some(Ty::Error),
            (x, y) => self.unify(&x, &y).then_some(x),
        }
    }

    fn if_expr(
        &mut self,
        span: Span,
        c: &Expr,
        t: &ast::Block,
        f: Option<&Expr>,
        expected: Option<&Ty>,
    ) -> TExpr {
        let cond = self.check(c, &Ty::Bool, "la condición del `if`");
        let expected = if f.is_some() { expected } else { None };
        let before = std::mem::take(&mut self.diverges);
        let mut then = self.block(t, expected);
        let first_diverges = std::mem::replace(&mut self.diverges, before);
        let Some(f) = f else {
            let ty = self.shallow(&then.ty);
            if !matches!(ty, Ty::Unit | Ty::Never | Ty::Error) {
                let shown = self.show(&ty);
                self.s.diags.push(
                    Diagnostic::error("E0317", span, "`if` sin `else` no puede dar un valor")
                        .label(format!("la rama produce `{shown}`"))
                        .hint("añade una rama `else` o un `;` al final del bloque"),
                );
                return error(span);
            }
            if ty == Ty::Never {
                self.coerce_tail(&mut then, &Ty::Unit, "un `if` sin `else`");
            } else {
                then.ty = Ty::Unit;
            }
            return TExpr {
                kind: TExprKind::If(Box::new(cond), then, None),
                ty: Ty::Unit,
                span,
            };
        };
        if let Some(tail) = then.tail.take() {
            let tail = self.share(*tail, expected);
            if self.shallow(&then.ty) != Ty::Never {
                then.ty = tail.ty.clone();
            }
            then.tail = Some(Box::new(tail));
        }
        let first = then.ty.clone();
        let want = match self.shallow(&first) {
            Ty::Never | Ty::Error => expected.cloned(),
            t => Some(t),
        };
        self.diverges = false;
        let other = self.expr(f, want.as_ref());
        let mut other = self.share(other, want.as_ref());
        self.diverges = before || first_diverges && self.diverges;
        let Some(ty) = self.join(&first, &other.ty) else {
            let at = then.tail.as_ref().map_or(t.span, |e| e.span);
            let (a, b) = (self.show(&first), self.show(&other.ty));
            let end = match &f.kind {
                ExprKind::Block(b) => b.tail.as_ref().map_or(f.span, |e| e.span),
                _ => f.span,
            };
            self.s.diags.push(
                Diagnostic::error("E0308", end, "las ramas del `if` tienen tipos distintos")
                    .label(format!("se esperaba `{a}` y se encontró `{b}`"))
                    .also(at, format!("esta rama es `{a}`")),
            );
            return error(span);
        };
        let dead = self.dead_type(&ty, expected, || {
            self.dead_tail(&then).or_else(|| self.dead_value(&other))
        });
        if let Some(ty) = dead {
            if self.shallow(&first) == Ty::Never {
                self.coerce_tail(&mut then, &ty, "una rama del `if`");
            }
            self.coerce_dead(&mut other, &ty, "una rama del `if`");
        }
        TExpr {
            kind: TExprKind::If(Box::new(cond), then, Some(Box::new(other))),
            ty,
            span,
        }
    }

    fn for_expr(
        &mut self,
        span: Span,
        var: &ast::Ident,
        lo: &Expr,
        hi: &Expr,
        inclusive: bool,
        body: &ast::Block,
    ) -> TExpr {
        let a = self.expr(lo, None);
        let b = self.expr(hi, Some(&a.ty));
        let (x, y) = (self.shallow(&a.ty), self.shallow(&b.ty));
        let mut ty = x.clone();
        for (t, e) in [(&x, &a), (&y, &b)] {
            if !t.is_int() && !matches!(t, Ty::Error | Ty::Never) {
                let shown = self.show(t);
                let mut d =
                    Diagnostic::error("E0277", e.span, "el rango de un `for` debe ser de enteros")
                        .label(format!("se encontró `{shown}`"));
                if let Some(h) = self.deref_hint(e) {
                    d = d.hint(h);
                }
                self.s.diags.push(d);
                ty = Ty::Error;
            }
        }
        if ty != Ty::Error {
            ty = self.join(&x, &y).unwrap_or_else(|| {
                self.mismatch(b.span, &x, &y, "el rango del `for`");
                Ty::Error
            });
        }
        let (id, block) = self.scoped(|cx| {
            let id = cx.declare(var, ty, false);
            (id, cx.loop_body(body, None).0)
        });
        TExpr {
            kind: TExprKind::For {
                var: id,
                lo: Box::new(a),
                hi: Box::new(b),
                inclusive,
                body: block,
            },
            ty: Ty::Unit,
            span,
        }
    }

    fn match_expr(
        &mut self,
        span: Span,
        s: &Expr,
        arms: &[ast::Arm],
        expected: Option<&Ty>,
    ) -> TExpr {
        let scrut = self.expr(s, None);
        let mut ty = self.shallow(&scrut.ty);
        // `match` sobre `&Enum` o `&mut Enum`: los datos se capturan por referencia.
        let mut by_ref = None;
        if let Ty::Ref(m, inner) = &ty {
            if let Ty::Enum(_) = **inner {
                by_ref = Some(*m);
                ty = (**inner).clone();
            }
        }
        if matches!(ty, Ty::Error | Ty::Never) {
            self.loose_arms(arms, &ty, expected);
            return scrut;
        }
        let scrut = match (&ty, scrut.kind) {
            (Ty::Enum(_), kind) => {
                let mut borrow = None;
                let mut p = match kind {
                    TExprKind::Read(p) => p,
                    TExprKind::Ref(m, p) if by_ref.is_some() => {
                        borrow = Some(m);
                        p
                    }
                    kind => {
                        let l = self.hidden(scrut.ty.clone(), s.span);
                        let v = TExpr {
                            kind,
                            ty: scrut.ty.clone(),
                            span: s.span,
                        };
                        Place {
                            root: Root::Temp(l, Box::new(v)),
                            proj: Vec::new(),
                            ty: scrut.ty.clone(),
                            span: s.span,
                        }
                    }
                };
                self.auto_deref(&mut p);
                if by_ref.is_none() {
                    // Se mira el valor en su sitio: capturar el dato lo copia.
                    p.ty = ty.clone();
                }
                Scrutinee::Place(p, borrow)
            }
            (Ty::Bool | Ty::I32 | Ty::U32 | Ty::IntVar(_), kind) => {
                Scrutinee::Value(Box::new(TExpr { kind, ..scrut }))
            }
            _ => {
                let shown = self.show(&ty);
                self.s.diags.push(
                    Diagnostic::error(
                        "S0007",
                        s.span,
                        format!("no se puede usar `match` sobre `{shown}`"),
                    )
                    .label("solo enums, enteros y `bool`")
                    .hint("si es una referencia a un entero, usa `match *r`"),
                );
                self.loose_arms(arms, &Ty::Error, expected);
                return error(span);
            }
        };
        let mut result = Ty::Never;
        let mut first_arm: Option<Span> = None;
        let mut out: Vec<TArm> = Vec::new();
        let mut patterns = Some(Vec::new());
        let before = self.diverges;
        let mut diverges = true;
        for a in arms {
            let want = match self.shallow(&result) {
                Ty::Never | Ty::Error => expected.cloned(),
                t => Some(t),
            };
            self.diverges = false;
            let (arm, ok) = self.scoped(|cx| cx.arm(a, &ty, by_ref, want.as_ref()));
            diverges &= self.diverges;
            patterns = patterns.filter(|_| ok);
            if let Some(p) = &mut patterns {
                let spans = a.pats.iter().map(|p| p.span);
                p.push((spans.zip(arm.pats.clone()).collect(), arm.guard.is_some()));
            }
            match self.join(&result, &arm.body.ty) {
                Some(t) => result = t,
                None => {
                    let (x, y) = (self.show(&result), self.show(&arm.body.ty));
                    let mut d = Diagnostic::error(
                        "E0308",
                        a.body.span,
                        "los brazos del `match` tienen tipos distintos",
                    )
                    .label(format!("se esperaba `{x}` y se encontró `{y}`"));
                    if let Some(f) = first_arm {
                        d = d.also(f, format!("este brazo es `{x}`"));
                    }
                    self.s.diags.push(d);
                    result = Ty::Error;
                }
            }
            if first_arm.is_none() && self.shallow(&arm.body.ty) != Ty::Never {
                first_arm = Some(a.body.span);
            }
            out.push(arm);
        }
        self.diverges = before || diverges;
        let dead = self.dead_type(&result, expected, || {
            out.iter().find_map(|a| self.dead_value(&a.body))
        });
        if let Some(ty) = dead {
            for a in &mut out {
                self.coerce_dead(&mut a.body, &ty, "un brazo del `match`");
            }
        }
        // Con patrones erróneos no se sabe qué valores faltan.
        if let Some(arms) = patterns {
            let span = s.span;
            self.matches.push(MatchCheck { ty, span, arms });
        }
        TExpr {
            kind: TExprKind::Match(scrut, out),
            ty: result,
            span,
        }
    }

    /// Comprueba los brazos de un `match` cuyo valor es erróneo o no llega a existir.
    fn loose_arms(&mut self, arms: &[ast::Arm], ty: &Ty, expected: Option<&Ty>) {
        for a in arms {
            if self.s.diags.full() {
                break;
            }
            self.maybe(|cx| {
                cx.scoped(|cx| {
                    for p in &a.pats {
                        cx.bind_loose(p, ty);
                    }
                    if let Some(g) = &a.guard {
                        cx.check(g, &Ty::Bool, "la guarda del `match`");
                    }
                    cx.expr(&a.body, expected);
                });
            });
        }
    }

    /// Declara las variables de un patrón que no se puede comprobar, para no decir después que
    /// no existen.
    fn bind_loose(&mut self, p: &ast::Pat, ty: &Ty) {
        match &p.kind {
            PatKind::Name(n) if !self.s.const_names.contains_key(n) => {
                let id = ast::Ident {
                    name: n.clone(),
                    span: p.span,
                };
                let l = self.declare(&id, ty.clone(), false);
                self.used[l] = true;
            }
            PatKind::Variant(_, _, Some(q)) => self.bind_loose(q, ty),
            _ => {}
        }
    }

    /// Revisa los `match` de la función. Va al final porque el tipo del valor puede decidirse
    /// después: `match n { 1 => …, _ => … } let u: u32 = n;`.
    pub(super) fn check_matches(&mut self) {
        for m in std::mem::take(&mut self.matches) {
            let ty = self.settled(&m.ty);
            let mut ok = true;
            for (span, p) in m.arms.iter().flat_map(|a| &a.0) {
                if let TPat::Range(lo, hi) = p {
                    ok &= self.range_fits(*span, &ty, *lo, *hi);
                }
            }
            if ok {
                self.exhaustive(m.span, &ty, &m.arms);
            }
        }
    }

    fn exhaustive(&mut self, span: Span, ty: &Ty, arms: &[(Vec<(Span, TPat)>, bool)]) {
        let mut unreachable = Vec::new();
        let mut cover = Coverage::new(&self.s.types, ty);
        for (pats, guarded) in arms {
            for (at, p) in pats {
                let useful = if *guarded {
                    cover.useful(p)
                } else {
                    cover.add(p)
                };
                if !useful {
                    unreachable.push(*at);
                }
            }
        }
        let missing = cover.missing();
        for s in unreachable {
            self.s.diags.push(
                Diagnostic::warning("unreachable_patterns", s, "patrón inalcanzable")
                    .label("los brazos anteriores ya cubren estos valores"),
            );
        }
        if missing.is_empty() {
            return;
        }
        let shown: Vec<String> = missing.iter().take(4).map(|m| format!("`{m}`")).collect();
        let more = missing.len().saturating_sub(4);
        let list = shown.join(", ")
            + &if more > 0 {
                format!(" y {more} más")
            } else {
                String::new()
            };
        self.s.diags.push(
            Diagnostic::error(
                "E0004",
                span,
                format!("`match` no exhaustivo: falta {list}"),
            )
            .label("hay valores sin ningún brazo")
            .hint("añade los brazos que faltan o un comodín `_ => …`"),
        );
    }

    /// El `bool` es `false` si algún patrón tiene errores.
    fn arm(
        &mut self,
        a: &ast::Arm,
        ty: &Ty,
        by_ref: Option<bool>,
        want: Option<&Ty>,
    ) -> (TArm, bool) {
        let mut pats = Vec::new();
        let mut ok = true;
        for p in &a.pats {
            let t = self.pattern(p, ty, by_ref, false);
            if t.is_none() {
                self.bind_loose(p, &Ty::Error);
                ok = false;
            }
            pats.push(t.unwrap_or(TPat::Wild));
        }
        let binds = |p: &TPat| match p {
            TPat::Bind(_) | TPat::BindRef(..) => true,
            TPat::Variant(_, Some(i)) => matches!(**i, TPat::Bind(_) | TPat::BindRef(..)),
            _ => false,
        };
        if pats.len() > 1 {
            if let Some(i) = pats.iter().position(binds) {
                self.s.diags.push(
                    Diagnostic::error("E0408", a.pats[i].span, "variable en un patrón con `|`")
                        .label("no estaría definida en las otras alternativas")
                        .hint("separa las alternativas en brazos distintos"),
                );
            }
        }
        let guard = a
            .guard
            .as_ref()
            .map(|g| self.check(g, &Ty::Bool, "la guarda del `match`"));
        let body = self.expr(&a.body, want);
        let body = self.share(body, want);
        (TArm { pats, guard, body }, ok)
    }

    /// `None` si el patrón tiene errores.
    fn pattern(
        &mut self,
        p: &ast::Pat,
        ty: &Ty,
        by_ref: Option<bool>,
        nested: bool,
    ) -> Option<TPat> {
        let ty = self.shallow(ty);
        let wrong = |cx: &mut Self, found: &str| {
            let shown = cx.show(&ty);
            cx.s.diags.push(
                Diagnostic::error("E0308", p.span, "el patrón no corresponde al valor")
                    .label(format!("se esperaba un patrón de `{shown}` y es {found}")),
            );
            None
        };
        Some(match &p.kind {
            PatKind::Wild => TPat::Wild,
            PatKind::Bool(b) => match ty {
                Ty::Bool => TPat::Range(*b as i64, *b as i64),
                _ => return wrong(self, "un `bool`"),
            },
            PatKind::Int(lo, hi, suffixes) => {
                if !ty.is_int() {
                    return wrong(self, "un entero");
                }
                for s in suffixes.iter().flatten() {
                    let want = match s {
                        IntSuffix::I32 => Ty::I32,
                        IntSuffix::U32 => Ty::U32,
                    };
                    if !self.unify(&ty, &want) {
                        let shown = self.show(&want);
                        return wrong(self, &format!("un `{shown}`"));
                    }
                }
                // Si el tipo aún no se conoce, el rango se comprueba al terminar la función.
                if !matches!(ty, Ty::IntVar(_)) {
                    self.range_fits(p.span, &ty, *lo, *hi).then_some(())?;
                }
                TPat::Range(*lo, *hi)
            }
            PatKind::Name(n) => {
                if let Some(&id) = self.s.const_names.get(n) {
                    let cty = self.s.const_ty(id, p.span);
                    if cty == Ty::Error {
                        return None;
                    }
                    let scalar = cty.is_int() || cty == Ty::Bool;
                    if !scalar || !self.unify(&cty, &ty) {
                        return wrong(self, &format!("la constante `{n}`"));
                    }
                    let v = match self.s.const_value(id, p.span) {
                        Some(ConstVal::Int(v)) => *v,
                        _ => return None,
                    };
                    let v = if cty == Ty::I32 {
                        v as i32 as i64
                    } else {
                        v as i64
                    };
                    return Some(TPat::Range(v, v));
                }
                let id = ast::Ident {
                    name: n.clone(),
                    span: p.span,
                };
                if let (true, Some(m)) = (nested, by_ref) {
                    let l = self.declare(&id, Ty::Ref(m, Arc::new(ty)), false);
                    return Some(TPat::BindRef(l, m));
                }
                if let (false, Some(_), Ty::Enum(_)) = (nested, by_ref, &ty) {
                    self.s.diags.push(
                        Diagnostic::error(
                            "S0007",
                            p.span,
                            "no se puede capturar aquí el enum entero",
                        )
                        .label("usa `_` y la referencia original"),
                    );
                    return None;
                }
                TPat::Bind(self.declare(&id, ty, false))
            }
            PatKind::Variant(en, v, inner) => {
                let (id, i) = self.find_variant(en, v)?;
                if ty != Ty::Enum(id) {
                    return wrong(self, &format!("una variante de `{}`", en.name));
                }
                let payload = self.s.types.enums[id].variants[i].1.clone();
                match (payload, inner) {
                    (None, None) => TPat::Variant(i, None),
                    (Some(t), Some(q)) => {
                        let inner = self.pattern(q, &t, by_ref, true)?;
                        TPat::Variant(i, Some(Box::new(inner)))
                    }
                    (payload, _) => {
                        let msg = if payload.is_some() {
                            format!("lleva un dato: escribe `{}::{}(_)`", en.name, v.name)
                        } else {
                            "no lleva datos".to_owned()
                        };
                        self.s.diags.push(
                            Diagnostic::error("E0023", p.span, "patrón de variante incorrecto")
                                .label(msg),
                        );
                        return None;
                    }
                }
            }
        })
    }

    fn range_fits(&mut self, span: Span, ty: &Ty, lo: i64, hi: i64) -> bool {
        let (min, max) = domain(ty);
        let fits = min <= lo && hi <= max;
        if !fits {
            let shown = self.show(ty);
            self.s.diags.push(
                Diagnostic::error("L0006", span, format!("el patrón no cabe en `{shown}`"))
                    .label("fuera de rango"),
            );
        }
        fits
    }
}

/// Literal sin sufijo, quizá con `-` o `!` delante o al final de un bloque.
fn is_int_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_, None) => true,
        ExprKind::Unary(_, a) => is_int_literal(a),
        ExprKind::Block(b) => b.tail.as_ref().is_some_and(|e| is_int_literal(e)),
        _ => false,
    }
}

fn is_intrinsic(name: &str) -> bool {
    Intrinsic::ALL.iter().any(|i| i.name() == name)
}
