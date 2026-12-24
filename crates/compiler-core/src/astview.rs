//! Árbol tipado en forma de lista, para mostrarlo en la interfaz.

use crate::tast::*;
use serde::Serialize;

/// Nodos que se muestran como mucho.
const MAX_NODES: usize = 4000;

/// Nodo en preorden; el árbol se reconstruye con `depth`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Node {
    pub depth: u32,
    /// Clase de nodo: `fn`, `let`, `call`...
    pub kind: &'static str,
    pub text: String,
    /// Tipo, vacío si no aporta nada.
    pub ty: String,
    pub line: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub functions: usize,
    pub structs: usize,
    pub enums: usize,
    pub consts: usize,
    /// Expresiones y sentencias del programa.
    pub total: usize,
    pub truncated: bool,
    pub nodes: Vec<Node>,
}

pub fn summary(p: &TProgram) -> Summary {
    let mut v = View {
        p,
        f: None,
        depth: 0,
        out: Vec::new(),
        total: 0,
    };
    for s in &p.types.structs {
        v.item("struct", s.name.to_string(), String::new(), s.span.line);
        v.nested(|v| {
            for (name, ty) in &s.fields {
                v.item("campo", name.to_string(), v.ty(ty), s.span.line);
            }
        });
    }
    for e in &p.types.enums {
        v.item("enum", e.name.to_string(), String::new(), e.span.line);
        v.nested(|v| {
            for (name, payload) in &e.variants {
                let ty = payload.as_ref().map(|t| v.ty(t)).unwrap_or_default();
                v.item("variante", name.to_string(), ty, e.span.line);
            }
        });
    }
    for c in &p.consts {
        v.item("const", c.name.to_string(), v.ty(&c.ty), c.span.line);
    }
    for f in &p.fns {
        v.f = Some(f);
        let params: Vec<String> = f
            .params
            .iter()
            .map(|l| format!("{}: {}", f.locals[*l].name, v.ty(&f.locals[*l].ty)))
            .collect();
        let text = format!("{}({})", f.name, params.join(", "));
        v.item("fn", text, v.ty(&f.ret), f.span.line);
        v.nested(|v| v.block(&f.body));
    }
    Summary {
        functions: p.fns.len(),
        structs: p.types.structs.len(),
        enums: p.types.enums.len(),
        consts: p.consts.len(),
        total: v.total,
        truncated: v.total > v.out.len(),
        nodes: v.out,
    }
}

struct View<'a> {
    p: &'a TProgram,
    f: Option<&'a TFn>,
    depth: u32,
    out: Vec<Node>,
    total: usize,
}

impl View<'_> {
    fn ty(&self, t: &Ty) -> String {
        match t {
            Ty::Unit | Ty::Never => String::new(),
            t => self.p.types.show(t).to_string(),
        }
    }

    fn item(&mut self, kind: &'static str, text: String, ty: String, line: u32) {
        self.total += 1;
        if self.out.len() < MAX_NODES {
            self.out.push(Node {
                depth: self.depth,
                kind,
                text,
                ty,
                line,
            });
        }
    }

    fn nested(&mut self, f: impl FnOnce(&mut Self)) {
        self.depth += 1;
        f(self);
        self.depth -= 1;
    }

    fn local(&self, l: LocalId) -> String {
        let info = self.f.and_then(|f| f.locals.get(l));
        match info {
            Some(i) if !i.name.is_empty() => i.name.to_string(),
            _ => "(temporal)".to_owned(),
        }
    }

    fn block(&mut self, b: &TBlock) {
        for s in &b.stmts {
            match s {
                TStmt::Let(l, e) => {
                    let info = self.f.and_then(|f| f.locals.get(*l));
                    let mutable = info.is_some_and(|i| i.mutable);
                    let ty = info.map(|i| self.ty(&i.ty)).unwrap_or_default();
                    let text = format!("{}{}", if mutable { "mut " } else { "" }, self.local(*l));
                    let line = info.map_or(e.span.line, |i| i.span.line);
                    self.item("let", text, ty, line);
                    self.nested(|v| v.expr(e));
                }
                TStmt::Expr(e) => self.expr(e),
            }
        }
        if let Some(e) = &b.tail {
            self.expr(e);
        }
    }

    /// Texto de un lugar; los índices se muestran aparte.
    fn place(&self, p: &Place) -> String {
        let (mut s, mut ty) = match &p.root {
            Root::Local(l) => (
                self.local(*l),
                self.f.and_then(|f| f.locals.get(*l)).map(|l| &l.ty),
            ),
            Root::Const(c) => {
                let c = &self.p.consts[*c];
                (c.name.to_string(), Some(&c.ty))
            }
            Root::Temp(_, e) => ("(…)".to_owned(), Some(&e.ty)),
        };
        for x in &p.proj {
            match &x.kind {
                ProjKind::Deref(_) => s = format!("(*{s})"),
                ProjKind::Index(e, _) => match &e.kind {
                    TExprKind::Int(v) => s += &format!("[{v}]"),
                    _ => s += "[…]",
                },
                ProjKind::Field(i) => {
                    let name = match ty {
                        Some(Ty::Struct(id)) => self.p.types.structs[*id].fields.get(*i),
                        _ => None,
                    };
                    s.push('.');
                    s += name.map_or("?", |f| &f.0);
                }
            }
            ty = Some(&x.ty);
        }
        s
    }

    fn place_parts(&mut self, p: &Place) {
        if let Root::Temp(_, e) = &p.root {
            self.expr(e);
        }
        for x in &p.proj {
            if let ProjKind::Index(e, _) = &x.kind {
                if !matches!(e.kind, TExprKind::Int(_)) {
                    self.expr(e);
                }
            }
        }
    }

    fn pat(&self, p: &TPat, ty: &Ty) -> String {
        match (p, ty) {
            (TPat::Wild, _) => "_".into(),
            (TPat::Bind(l), _) => self.local(*l),
            (TPat::BindRef(l, m), _) => {
                format!("{}{}", if *m { "ref mut " } else { "ref " }, self.local(*l))
            }
            (TPat::Range(a, b), Ty::Bool) if a == b => (*a != 0).to_string(),
            (TPat::Range(a, b), _) if a == b => a.to_string(),
            (TPat::Range(a, b), _) => format!("{a}..={b}"),
            (TPat::Variant(i, inner), Ty::Enum(id)) => {
                let e = &self.p.types.enums[*id];
                let Some((name, payload)) = e.variants.get(*i) else {
                    return "?".into();
                };
                match (inner, payload) {
                    (Some(q), Some(t)) => format!("{}::{name}({})", e.name, self.pat(q, t)),
                    _ => format!("{}::{name}", e.name),
                }
            }
            _ => "?".into(),
        }
    }

    fn expr(&mut self, e: &TExpr) {
        // Los bloques no añaden nada por sí mismos.
        if let TExprKind::Block(b) = &e.kind {
            self.item("bloque", String::new(), self.ty(&e.ty), e.span.line);
            return self.nested(|v| v.block(b));
        }
        let (kind, text) = match &e.kind {
            TExprKind::Int(v) => {
                let text = match e.ty {
                    Ty::Bool => (*v != 0).to_string(),
                    Ty::I32 => (*v as i32).to_string(),
                    _ => v.to_string(),
                };
                ("literal", text)
            }
            TExprKind::Str(s) => ("literal", format!("{s:?}")),
            TExprKind::Unit => ("literal", "()".to_owned()),
            TExprKind::Read(p) => ("leer", self.place(p)),
            TExprKind::Discard(p) => ("descartar", self.place(p)),
            TExprKind::Unary(op, _) => {
                let s = if *op == TUnOp::Neg { "-" } else { "!" };
                ("unario", s.to_owned())
            }
            TExprKind::Binary(op, ..) => ("binario", op.symbol().to_owned()),
            TExprKind::And(..) => ("binario", "&&".to_owned()),
            TExprKind::Or(..) => ("binario", "||".to_owned()),
            TExprKind::Cast(_) => ("as", String::new()),
            TExprKind::Assign(p, _) => ("asignar", format!("{} =", self.place(p))),
            TExprKind::AssignOp(op, p, _) => {
                ("asignar", format!("{} {}=", self.place(p), op.symbol()))
            }
            TExprKind::Call(f, _) => ("llamada", self.p.fns[*f].name.to_string()),
            TExprKind::Intrinsic(i, _) => ("intrínseco", i.name().to_owned()),
            TExprKind::Array(v) => ("array", format!("{} elementos", v.len())),
            TExprKind::Repeat(_, n) => ("array", format!("{n} copias")),
            TExprKind::Struct(id, _) => ("struct", self.p.types.structs[*id].name.to_string()),
            TExprKind::Enum(id, v, _) => {
                let e = &self.p.types.enums[*id];
                let name = e.variants.get(*v).map_or("?", |v| &v.0);
                ("variante", format!("{}::{name}", e.name))
            }
            TExprKind::Len(p, n) => ("len", format!("{}.len() = {n}", self.place(p))),
            TExprKind::Ref(m, p) => {
                let amp = if *m { "&mut " } else { "&" };
                ("préstamo", format!("{amp}{}", self.place(p)))
            }
            TExprKind::If(..) => ("if", String::new()),
            TExprKind::While(..) => ("while", String::new()),
            TExprKind::Loop(_) => ("loop", String::new()),
            TExprKind::For { var, inclusive, .. } => {
                let dots = if *inclusive { "..=" } else { ".." };
                ("for", format!("{} in {dots}", self.local(*var)))
            }
            TExprKind::Match(..) => ("match", String::new()),
            TExprKind::Block(_) => ("bloque", String::new()),
            TExprKind::Break(_) => ("break", String::new()),
            TExprKind::Continue => ("continue", String::new()),
            TExprKind::Return(_) => ("return", String::new()),
        };
        self.item(kind, text, self.ty(&e.ty), e.span.line);
        self.nested(|v| v.children(e));
    }

    fn part(&mut self, name: &'static str, line: u32, f: impl FnOnce(&mut Self)) {
        self.item(name, String::new(), String::new(), line);
        self.nested(f);
    }

    fn children(&mut self, e: &TExpr) {
        match &e.kind {
            TExprKind::Read(p)
            | TExprKind::Discard(p)
            | TExprKind::Len(p, _)
            | TExprKind::Ref(_, p) => self.place_parts(p),
            TExprKind::Assign(p, v) | TExprKind::AssignOp(_, p, v) => {
                self.place_parts(p);
                self.expr(v);
            }
            TExprKind::Unary(_, a) | TExprKind::Cast(a) | TExprKind::Repeat(a, _) => self.expr(a),
            TExprKind::Binary(_, a, b) | TExprKind::And(a, b) | TExprKind::Or(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            TExprKind::Call(_, v) | TExprKind::Intrinsic(_, v) | TExprKind::Array(v) => {
                v.iter().for_each(|e| self.expr(e));
            }
            TExprKind::Struct(_, v) => v.iter().for_each(|(_, e)| self.expr(e)),
            TExprKind::Enum(_, _, v) | TExprKind::Break(v) | TExprKind::Return(v) => {
                v.iter().for_each(|e| self.expr(e));
            }
            TExprKind::If(c, t, other) => {
                self.expr(c);
                self.part("entonces", t.span.line, |v| v.block(t));
                if let Some(o) = other {
                    self.part("si no", o.span.line, |v| match &o.kind {
                        TExprKind::Block(b) => v.block(b),
                        _ => v.expr(o),
                    });
                }
            }
            TExprKind::While(c, b) => {
                self.expr(c);
                self.part("cuerpo", b.span.line, |v| v.block(b));
            }
            TExprKind::Loop(b) => self.block(b),
            TExprKind::For { lo, hi, body, .. } => {
                self.expr(lo);
                self.expr(hi);
                self.part("cuerpo", body.span.line, |v| v.block(body));
            }
            TExprKind::Match(s, arms) => {
                let ty = match s {
                    Scrutinee::Value(e) => {
                        self.expr(e);
                        e.ty.clone()
                    }
                    Scrutinee::Place(p, _) => {
                        self.item("leer", self.place(p), self.ty(&p.ty), p.span.line);
                        self.nested(|v| v.place_parts(p));
                        p.ty.clone()
                    }
                };
                for a in arms {
                    let pats: Vec<String> = a.pats.iter().map(|p| self.pat(p, &ty)).collect();
                    self.item("rama", pats.join(" | "), String::new(), a.body.span.line);
                    self.nested(|v| {
                        if let Some(g) = &a.guard {
                            v.part("si", g.span.line, |v| v.expr(g));
                        }
                        v.expr(&a.body);
                    });
                }
            }
            TExprKind::Block(b) => self.block(b),
            TExprKind::Int(_) | TExprKind::Str(_) | TExprKind::Unit | TExprKind::Continue => {}
        }
    }
}
