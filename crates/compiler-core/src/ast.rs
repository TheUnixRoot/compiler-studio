//! Árbol sintáctico tal y como sale del parser, sin tipos.

use crate::lexer::IntSuffix;
use crate::span::Span;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: Arc<str>,
    pub span: Span,
}

#[derive(Debug, Default)]
pub struct Program {
    pub items: Vec<Item>,
}

#[derive(Debug)]
pub enum Item {
    Fn(FnDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Const(ConstDecl),
}

#[derive(Debug)]
pub struct FnDecl {
    pub name: Ident,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub body: Block,
}

#[derive(Debug)]
pub struct Param {
    pub mutable: bool,
    pub name: Ident,
    pub ty: TypeExpr,
}

#[derive(Debug)]
pub struct StructDecl {
    pub name: Ident,
    pub fields: Vec<(Ident, TypeExpr)>,
    /// Lleva `#[derive(Clone, Copy)]`.
    pub copy: bool,
}

#[derive(Debug)]
pub struct Variant {
    pub name: Ident,
    pub payload: Option<TypeExpr>,
}

#[derive(Debug)]
pub struct EnumDecl {
    pub name: Ident,
    pub variants: Vec<Variant>,
    pub copy: bool,
}

#[derive(Debug)]
pub struct ConstDecl {
    pub name: Ident,
    pub ty: TypeExpr,
    pub value: Expr,
}

#[derive(Debug)]
pub struct TypeExpr {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Debug)]
pub enum TypeKind {
    I32,
    U32,
    Bool,
    Unit,
    Str,
    Named(Arc<str>),
    Array(Box<TypeExpr>, Box<Expr>),
    Ref(bool, Box<TypeExpr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::And => "&",
            BinOp::Or => "|",
            BinOp::Xor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
        }
    }
    pub fn is_comparison(self) -> bool {
        use BinOp::*;
        matches!(self, Eq | Ne | Lt | Le | Gt | Ge)
    }
}

#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
    /// Altura del subárbol: acota la recursión de todas las fases posteriores.
    pub height: u32,
}

#[derive(Debug)]
pub enum ExprKind {
    Int(u32, Option<IntSuffix>),
    Bool(bool),
    Str(Arc<str>),
    Char(char),
    Unit,
    Path(Arc<str>),
    /// `Enum::Variante`, con argumentos si los hay.
    Variant(Ident, Ident, Option<Vec<Expr>>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    AndAnd(Box<Expr>, Box<Expr>),
    OrOr(Box<Expr>, Box<Expr>),
    Assign(Box<Expr>, Box<Expr>),
    AssignOp(BinOp, Box<Expr>, Box<Expr>),
    Cast(Box<Expr>, TypeExpr),
    Call(Ident, Vec<Expr>),
    /// `expr.len()`.
    Len(Box<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Field(Box<Expr>, Ident),
    Array(Vec<Expr>),
    Repeat(Box<Expr>, Box<Expr>),
    StructLit(Ident, Vec<(Ident, Expr)>),
    Ref(bool, Box<Expr>),
    Deref(Box<Expr>),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    While(Box<Expr>, Block),
    Loop(Block),
    For {
        var: Ident,
        lo: Box<Expr>,
        hi: Box<Expr>,
        inclusive: bool,
        body: Block,
    },
    Match(Box<Expr>, Vec<Arm>),
    Block(Block),
    Break(Option<Box<Expr>>),
    Continue,
    Return(Option<Box<Expr>>),
}

#[derive(Debug)]
pub struct Arm {
    pub pats: Vec<Pat>,
    pub guard: Option<Expr>,
    pub body: Expr,
}

#[derive(Debug)]
pub struct Pat {
    pub kind: PatKind,
    pub span: Span,
}

#[derive(Debug)]
pub enum PatKind {
    Wild,
    /// Nombre que captura el valor; en `sema` puede resultar ser una constante.
    Name(Arc<str>),
    /// Extremos incluidos, cada uno con su sufijo.
    Int(i64, i64, [Option<IntSuffix>; 2]),
    Bool(bool),
    Variant(Ident, Ident, Option<Box<Pat>>),
}

#[derive(Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub span: Span,
    pub height: u32,
}

#[derive(Debug)]
pub enum Stmt {
    Let {
        mutable: bool,
        name: Ident,
        ty: Option<TypeExpr>,
        init: Expr,
    },
    /// Expresión terminada en `;` o de tipo bloque; el `bool` indica si llevaba `;`.
    Expr(Expr, bool),
}

impl Block {
    pub fn new(stmts: Vec<Stmt>, tail: Option<Box<Expr>>, span: Span) -> Self {
        let of = |s: &Stmt| match s {
            Stmt::Let { init: e, .. } | Stmt::Expr(e, _) => e.height,
        };
        let inner = stmts.iter().map(of).max().unwrap_or(0);
        let height = 1 + inner.max(tail.as_ref().map_or(0, |e| e.height));
        Block {
            stmts,
            tail,
            span,
            height,
        }
    }
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        let height = 1 + kind.child_height();
        Expr { kind, span, height }
    }
    /// Expresión que acaba en `}` y no necesita `;` como sentencia.
    pub fn is_block_like(&self) -> bool {
        use ExprKind::*;
        matches!(
            self.kind,
            If(..) | While(..) | Loop(..) | For { .. } | Match(..) | Block(..)
        )
    }
}

impl ExprKind {
    fn child_height(&self) -> u32 {
        use ExprKind::*;
        let all = |v: &[Expr]| v.iter().map(|e| e.height).max().unwrap_or(0);
        match self {
            Int(..) | Bool(_) | Str(_) | Char(_) | Unit | Path(_) | Continue => 0,
            Variant(_, _, args) => args.as_deref().map_or(0, all),
            Unary(_, e) | Cast(e, _) | Len(e) | Field(e, _) | Ref(_, e) | Deref(e) => e.height,
            Binary(_, a, b)
            | AndAnd(a, b)
            | OrOr(a, b)
            | Assign(a, b)
            | AssignOp(_, a, b)
            | Index(a, b)
            | Repeat(a, b) => a.height.max(b.height),
            Call(_, v) | Array(v) => all(v),
            StructLit(_, f) => f.iter().map(|(_, e)| e.height).max().unwrap_or(0),
            If(c, t, e) => c
                .height
                .max(t.height)
                .max(e.as_ref().map_or(0, |e| e.height)),
            While(c, b) => c.height.max(b.height),
            Loop(b) | Block(b) => b.height,
            For { lo, hi, body, .. } => lo.height.max(hi.height).max(body.height),
            Match(s, arms) => arms
                .iter()
                .map(|a| {
                    let guard = a.guard.as_ref().map_or(0, |g| g.height);
                    a.body.height.max(guard)
                })
                .fold(s.height, u32::max),
            Break(e) | Return(e) => e.as_ref().map_or(0, |e| e.height),
        }
    }
}
