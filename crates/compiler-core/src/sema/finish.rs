//! Cierre de la comprobación: decide los enteros pendientes y revisa los valores constantes.

use super::check::FnCx;
use super::consteval::{fold_binary, fold_unary, overflows};
use crate::ast::BinOp;
use crate::diag::Diagnostic;
use crate::span::Span;
use crate::tast::*;

impl FnCx<'_, '_> {
    /// Termina una función: fija los tipos de variables y expresiones.
    pub(super) fn finish(mut self, f: &mut TFn) {
        let mut locals = std::mem::take(&mut self.locals);
        for l in &mut locals {
            self.settle(&mut l.ty);
        }
        f.locals = locals;
        self.block_types(&mut f.body);
        self.check_matches();
        // Con errores, parte del cuerpo se descarta y no se sabe qué variables se usan.
        if self.failed() {
            return;
        }
        for (l, used) in f.locals.iter().zip(&self.used) {
            if !used && !l.name.starts_with('_') {
                let what = if l.param {
                    "el parámetro"
                } else {
                    "la variable"
                };
                self.s.diags.push(
                    Diagnostic::warning(
                        "unused_variables",
                        l.span,
                        format!("{what} `{}` no se usa", l.name),
                    )
                    .label("su valor no se lee nunca")
                    .hint(format!("si es intencionado, llámala `_{}`", l.name)),
                );
            }
        }
    }

    /// Termina una expresión constante. `false` si hubo errores.
    pub(super) fn finish_const(&mut self, e: &mut TExpr) -> bool {
        self.expr_types(e);
        !self.failed()
    }

    /// Tipo definitivo.
    pub(super) fn settled(&self, t: &Ty) -> Ty {
        default_ints(self.deep(t))
    }

    fn settle(&self, t: &mut Ty) {
        *t = self.settled(t);
    }

    /// Cierra algo que solo se ejecuta si `runs`.
    fn guarded<T>(&mut self, runs: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        let before = self.quiet;
        self.quiet |= !runs;
        let r = f(self);
        self.quiet = before;
        r
    }

    fn block_types(&mut self, b: &mut TBlock) {
        let before = self.quiet;
        for s in &mut b.stmts {
            let (TStmt::Let(_, e) | TStmt::Expr(e)) = s;
            self.expr_types(e);
            self.quiet |= e.ty == Ty::Never;
        }
        if let Some(e) = &mut b.tail {
            self.expr_types(e);
        }
        self.quiet = before;
        self.settle(&mut b.ty);
    }

    fn place_types(&mut self, p: &mut Place) {
        if let Root::Temp(_, e) = &mut p.root {
            self.expr_types(e);
        }
        for proj in &mut p.proj {
            self.settle(&mut proj.ty);
            let ProjKind::Index(i, len) = &mut proj.kind else {
                continue;
            };
            if let Some(v) = self.expr_types(i) {
                if v >= *len && !self.quiet {
                    let shown = if i.ty == Ty::I32 {
                        (v as i32).to_string()
                    } else {
                        v.to_string()
                    };
                    self.s.diags.push(
                        Diagnostic::error("E0080", i.span, "índice fuera de rango").label(format!(
                            "el índice es {shown} y el array tiene {len} elementos"
                        )),
                    );
                }
            }
        }
        self.settle(&mut p.ty);
    }

    fn literal(&mut self, v: u32, negative: bool, ty: &Ty, span: Span) {
        let max = 1u32 << 31;
        let fits = match ty {
            Ty::I32 if negative => v <= max,
            Ty::I32 => v < max,
            _ => true,
        };
        if !fits {
            let sign = if negative { "-" } else { "" };
            self.s.diags.push(
                Diagnostic::error(
                    "L0006",
                    span,
                    format!("el literal {sign}{v} no cabe en `i32`"),
                )
                .label("fuera de rango: `i32` va de -2147483648 a 2147483647")
                .hint(format!(
                    "usa `u32`, o escribe `{v}u32 as i32` para reinterpretar los bits"
                )),
            );
        }
    }

    /// Fija los tipos de `e` y devuelve su valor si es un escalar constante.
    fn expr_types(&mut self, e: &mut TExpr) -> Option<u32> {
        self.settle(&mut e.ty);
        let span = e.span;
        match &mut e.kind {
            TExprKind::Int(v) => {
                self.literal(*v, false, &e.ty, span);
                Some(*v)
            }
            TExprKind::Str(_) | TExprKind::Unit | TExprKind::Continue => None,
            TExprKind::Discard(p) => {
                self.place_types(p);
                None
            }
            TExprKind::Read(p) => {
                self.place_types(p);
                match p.root {
                    Root::Const(id) if p.proj.is_empty() => match self.s.const_value(id, p.span) {
                        Some(ConstVal::Int(v)) => Some(*v),
                        _ => None,
                    },
                    _ => None,
                }
            }
            TExprKind::Len(p, n) => {
                self.place_types(p);
                Some(*n)
            }
            TExprKind::Unary(op, a) => {
                if let (TUnOp::Neg, TExprKind::Int(v)) = (*op, &a.kind) {
                    let v = *v;
                    self.settle(&mut a.ty);
                    if a.ty == Ty::I32 {
                        self.literal(v, true, &Ty::I32, span);
                        return Some(v.wrapping_neg());
                    }
                }
                let v = self.expr_types(a);
                if *op == TUnOp::Neg && a.ty == Ty::U32 {
                    let hint = match a.kind {
                        TExprKind::Int(v) if v <= 1 << 31 => {
                            format!("si quieres los bits de un `i32`: `-{v}i32 as u32`")
                        }
                        _ => "usa `i32`, o `0 - x` si quieres aritmética módulo 2^32".to_owned(),
                    };
                    self.s.diags.push(
                        Diagnostic::error(
                            "E0600",
                            span,
                            "no se puede cambiar el signo de un `u32`",
                        )
                        .label("`u32` no tiene negativos")
                        .hint(hint),
                    );
                    return None;
                }
                if *op == TUnOp::Neg && v == Some(i32::MIN as u32) {
                    self.warn_overflow(span);
                }
                Some(fold_unary(*op, v?))
            }
            TExprKind::Binary(op, a, b) => {
                let (x, y) = (self.expr_types(a), self.expr_types(b));
                let signed = a.ty != Ty::U32;
                self.check_constant_op(*op, signed, x, y, span)
            }
            TExprKind::And(a, b) => self.logic_types(a, b, 0),
            TExprKind::Or(a, b) => self.logic_types(a, b, 1),
            TExprKind::Cast(a) => {
                let v = self.expr_types(a);
                if let Ty::Enum(_) = a.ty {
                    return None;
                }
                v
            }
            TExprKind::Assign(p, v) => {
                self.place_types(p);
                self.expr_types(v);
                None
            }
            TExprKind::AssignOp(op, p, v) => {
                self.place_types(p);
                let y = self.expr_types(v);
                self.check_constant_op(*op, p.ty != Ty::U32, None, y, span);
                None
            }
            TExprKind::Call(_, args) | TExprKind::Intrinsic(_, args) | TExprKind::Array(args) => {
                for a in args {
                    self.expr_types(a);
                }
                None
            }
            TExprKind::Repeat(v, _) => {
                self.expr_types(v);
                None
            }
            TExprKind::Struct(_, fields) => {
                for (_, v) in fields {
                    self.expr_types(v);
                }
                None
            }
            TExprKind::Enum(_, _, v) | TExprKind::Break(v) | TExprKind::Return(v) => {
                if let Some(v) = v {
                    self.expr_types(v);
                }
                None
            }
            TExprKind::Ref(_, p) => {
                self.place_types(p);
                None
            }
            TExprKind::If(c, t, f) => {
                let c = self.expr_types(c);
                self.guarded(c != Some(0), |cx| cx.block_types(t));
                if let Some(f) = f {
                    self.guarded(c != Some(1), |cx| cx.expr_types(f));
                }
                None
            }
            TExprKind::While(c, b) => {
                let c = self.expr_types(c);
                self.guarded(c != Some(0), |cx| cx.block_types(b));
                None
            }
            TExprKind::Loop(b) | TExprKind::Block(b) => {
                self.block_types(b);
                None
            }
            TExprKind::For { lo, hi, body, .. } => {
                self.expr_types(lo);
                self.expr_types(hi);
                self.block_types(body);
                None
            }
            TExprKind::Match(s, arms) => {
                match s {
                    Scrutinee::Value(v) => {
                        self.expr_types(v);
                    }
                    Scrutinee::Place(p, _) => self.place_types(p),
                }
                for a in arms {
                    if let Some(g) = &mut a.guard {
                        self.expr_types(g);
                    }
                    self.expr_types(&mut a.body);
                }
                None
            }
        }
    }

    /// `a && b` o `a || b`; con `a` igual a `decides`, `b` no se evalúa.
    fn logic_types(&mut self, a: &mut TExpr, b: &mut TExpr, decides: u32) -> Option<u32> {
        let x = self.expr_types(a);
        let y = self.guarded(x != Some(decides), |cx| cx.expr_types(b));
        if x == Some(decides) || y == Some(decides) {
            Some(decides)
        } else {
            x.and(y)
        }
    }

    /// Operaciones que fallarían siempre: `x / 0`, `x << 40`.
    fn check_constant_op(
        &mut self,
        op: BinOp,
        signed: bool,
        x: Option<u32>,
        y: Option<u32>,
        span: Span,
    ) -> Option<u32> {
        let y = y?;
        if self.quiet {
            return fold_binary(op, signed, x?, y);
        }
        if matches!(op, BinOp::Div | BinOp::Rem) && y == 0 {
            self.s.diags.push(
                Diagnostic::error("E0080", span, "división por cero")
                    .label("esta operación falla siempre")
                    .hint("comprueba el divisor antes de dividir"),
            );
            return None;
        }
        if matches!(op, BinOp::Shl | BinOp::Shr) && y >= 32 {
            self.s.diags.push(
                Diagnostic::error("E0080", span, "desplazamiento fuera de rango")
                    .label("un entero de 32 bits se desplaza de 0 a 31 posiciones"),
            );
            return None;
        }
        let x = x?;
        if overflows(op, signed, x, y) {
            self.warn_overflow(span);
        }
        fold_binary(op, signed, x, y)
    }

    fn warn_overflow(&mut self, span: Span) {
        if !self.quiet {
            self.s.diags.push(
                Diagnostic::warning("arithmetic_overflow", span, "la operación se desborda")
                    .label("el resultado se toma módulo 2^32"),
            );
        }
    }
}

/// Los enteros que nadie ha decidido son `i32`, como en Rust.
fn default_ints(t: Ty) -> Ty {
    match t {
        Ty::IntVar(_) => Ty::I32,
        Ty::Array(e, n) => Ty::Array(default_ints((*e).clone()).into(), n),
        Ty::Ref(m, e) => Ty::Ref(m, default_ints((*e).clone()).into()),
        t => t,
    }
}
