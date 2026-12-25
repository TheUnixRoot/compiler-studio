//! AST tipado: nombres resueltos, tipos concretos y desreferencias explícitas.
//!
//! Lo produce `sema`; lo consumen el intérprete de referencia (`eval`) y la bajada a IR (`lower`).

use crate::ast::BinOp;
use crate::span::Span;
use std::fmt;
use std::sync::Arc;

pub type LocalId = usize;
pub type FnId = usize;
pub type ConstId = usize;

/// Tamaño máximo de un tipo, en palabras de 32 bits.
pub const MAX_TYPE_WORDS: u64 = 16 * 1024;
/// Valores que puede contener un tipo, contando cada struct y cada array. Los vacíos no ocupan
/// palabras, pero el compilador y el intérprete sí gastan memoria en ellos.
pub const MAX_TYPE_CELLS: u64 = 4 * MAX_TYPE_WORDS;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    I32,
    U32,
    Bool,
    Unit,
    /// `&str`: dirección de una cadena en `.rodata`.
    Str,
    Array(Arc<Ty>, u32),
    Struct(usize),
    Enum(usize),
    /// `&T` o `&mut T` (`true`).
    Ref(bool, Arc<Ty>),
    /// Tipo de lo que nunca termina (`return`, `break`, `loop {}`).
    Never,
    /// Entero aún sin decidir entre `i32` y `u32`. No sobrevive a `sema`.
    IntVar(usize),
    /// Hubo un error: compatible con todo para no encadenar mensajes.
    Error,
}

impl Ty {
    pub fn is_int(&self) -> bool {
        matches!(self, Ty::I32 | Ty::U32 | Ty::IntVar(_))
    }
    /// Entero o `bool`: admite operadores.
    pub fn is_number(&self) -> bool {
        self.is_int() || *self == Ty::Bool
    }
    /// Cabe en un registro.
    pub fn is_scalar(&self) -> bool {
        matches!(
            self,
            Ty::I32 | Ty::U32 | Ty::Bool | Ty::Str | Ty::Ref(..) | Ty::IntVar(_)
        )
    }
    pub fn is_aggregate(&self) -> bool {
        matches!(self, Ty::Array(..) | Ty::Struct(_) | Ty::Enum(_))
    }
    fn has_error(&self) -> bool {
        match self {
            Ty::Array(t, _) | Ty::Ref(_, t) => t.has_error(),
            t => *t == Ty::Error,
        }
    }
}

#[derive(Debug)]
pub struct StructDef {
    pub name: Arc<str>,
    pub fields: Vec<(Arc<str>, Ty)>,
    pub copy: bool,
    pub words: u32,
    /// Valores que contiene, incluido él mismo.
    pub cells: u32,
    pub span: Span,
}

impl StructDef {
    /// Desplazamiento en palabras del campo `i`.
    pub fn offset(&self, i: usize, types: &Types) -> u32 {
        self.fields[..i].iter().map(|(_, t)| types.words(t)).sum()
    }
}

#[derive(Debug)]
pub struct EnumDef {
    pub name: Arc<str>,
    pub variants: Vec<(Arc<str>, Option<Ty>)>,
    pub copy: bool,
    pub span: Span,
}

impl EnumDef {
    pub fn has_payload(&self) -> bool {
        self.variants.iter().any(|(_, p)| p.is_some())
    }
    /// Discriminante y, si alguna variante lleva dato, una palabra más.
    pub fn words(&self) -> u32 {
        1 + self.has_payload() as u32
    }
}

#[derive(Debug, Default)]
pub struct Types {
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
}

impl Types {
    /// Tamaño en palabras de 32 bits.
    pub fn words(&self, t: &Ty) -> u32 {
        match t {
            Ty::Unit | Ty::Never | Ty::Error => 0,
            Ty::Array(e, n) => self.words(e).saturating_mul(*n),
            Ty::Struct(id) => self.structs.get(*id).map_or(0, |s| s.words),
            Ty::Enum(id) => self.enums.get(*id).map_or(0, EnumDef::words),
            _ => 1,
        }
    }
    /// Valores que contiene, incluido él mismo.
    pub fn cells(&self, t: &Ty) -> u32 {
        match t {
            Ty::Array(e, n) => self.cells(e).saturating_mul(*n).saturating_add(1),
            Ty::Struct(id) => self.structs.get(*id).map_or(1, |s| s.cells),
            _ => 1,
        }
    }
    /// Lo que cuesta guardar un valor fuera de la máquina: sus palabras, o más si tiene muchos
    /// structs vacíos o anidados.
    pub fn weight(&self, t: &Ty) -> u64 {
        self.words(t).max(self.cells(t).div_ceil(4)) as u64
    }
    pub fn is_copy(&self, t: &Ty) -> bool {
        match t {
            Ty::Array(..) | Ty::Ref(true, _) => false,
            Ty::Struct(id) => self.structs.get(*id).is_some_and(|s| s.copy),
            Ty::Enum(id) => self.enums.get(*id).is_some_and(|e| e.copy),
            _ => true,
        }
    }
    /// Tipos `Copy` en Rust: aquí los arrays se mueven siempre.
    pub fn is_rust_copy(&self, t: &Ty) -> bool {
        match t {
            Ty::Array(elem, _) => self.is_rust_copy(elem),
            _ => self.is_copy(t),
        }
    }
    pub fn show<'a>(&'a self, ty: &'a Ty) -> ShowTy<'a> {
        ShowTy { types: self, ty }
    }
}

pub struct ShowTy<'a> {
    types: &'a Types,
    ty: &'a Ty,
}

impl fmt::Display for ShowTy<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.ty {
            Ty::I32 => f.write_str("i32"),
            Ty::U32 => f.write_str("u32"),
            Ty::Bool => f.write_str("bool"),
            Ty::Unit => f.write_str("()"),
            Ty::Str => f.write_str("&str"),
            Ty::Array(e, n) => write!(f, "[{}; {n}]", self.types.show(e)),
            Ty::Struct(id) => f.write_str(self.types.structs.get(*id).map_or("?", |s| &s.name)),
            Ty::Enum(id) => f.write_str(self.types.enums.get(*id).map_or("?", |e| &e.name)),
            Ty::Ref(true, t) => write!(f, "&mut {}", self.types.show(t)),
            Ty::Ref(false, t) => write!(f, "&{}", self.types.show(t)),
            Ty::Never => f.write_str("!"),
            Ty::IntVar(_) => f.write_str("entero"),
            Ty::Error => f.write_str("{error}"),
        }
    }
}

/// Valor de una constante.
#[derive(Clone, Debug, PartialEq)]
pub enum ConstVal {
    /// `i32`, `u32` o `bool`, como patrón de bits.
    Int(u32),
    Str(Arc<str>),
    /// Array o struct.
    Agg(Vec<ConstVal>),
    Enum(u32, u32),
    Unit,
}

#[derive(Debug)]
pub struct ConstDef {
    pub name: Arc<str>,
    pub ty: Ty,
    pub value: ConstVal,
    pub span: Span,
}

#[derive(Debug)]
pub struct LocalInfo {
    /// Vacío en los temporales del compilador.
    pub name: Arc<str>,
    pub ty: Ty,
    pub mutable: bool,
    pub param: bool,
    /// Se toma su dirección: tiene que vivir en memoria.
    pub addr_taken: bool,
    pub span: Span,
}

#[derive(Debug)]
pub struct TFn {
    pub name: Arc<str>,
    pub params: Vec<LocalId>,
    pub ret: Ty,
    pub locals: Vec<LocalInfo>,
    pub body: TBlock,
    pub span: Span,
}

#[derive(Debug, Default)]
pub struct TProgram {
    pub types: Types,
    pub consts: Vec<ConstDef>,
    pub fns: Vec<TFn>,
    pub main: FnId,
}

#[derive(Debug)]
pub struct TBlock {
    pub stmts: Vec<TStmt>,
    pub tail: Option<Box<TExpr>>,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Debug)]
pub enum TStmt {
    Let(LocalId, TExpr),
    Expr(TExpr),
}

#[derive(Debug)]
pub struct TExpr {
    pub kind: TExprKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TUnOp {
    /// `-x`
    Neg,
    /// `!x` sobre enteros
    BitNot,
    /// `!x` sobre `bool`
    BoolNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intrinsic {
    PrintI32,
    PrintHex,
    PrintChar,
    PrintStr,
    MmioRead,
    MmioWrite,
}

impl Intrinsic {
    pub const ALL: [Intrinsic; 6] = [
        Intrinsic::PrintI32,
        Intrinsic::PrintHex,
        Intrinsic::PrintChar,
        Intrinsic::PrintStr,
        Intrinsic::MmioRead,
        Intrinsic::MmioWrite,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Intrinsic::PrintI32 => "print_i32",
            Intrinsic::PrintHex => "print_hex",
            Intrinsic::PrintChar => "print_char",
            Intrinsic::PrintStr => "print_str",
            Intrinsic::MmioRead => "mmio_read",
            Intrinsic::MmioWrite => "mmio_write",
        }
    }
    /// Tipos de los parámetros y del resultado.
    pub fn signature(self) -> (&'static [Ty], Ty) {
        match self {
            Intrinsic::PrintI32 => (&[Ty::I32], Ty::Unit),
            Intrinsic::PrintHex | Intrinsic::PrintChar => (&[Ty::U32], Ty::Unit),
            Intrinsic::PrintStr => (&[Ty::Str], Ty::Unit),
            Intrinsic::MmioRead => (&[Ty::U32], Ty::U32),
            Intrinsic::MmioWrite => (&[Ty::U32, Ty::U32], Ty::Unit),
        }
    }
}

#[derive(Debug)]
pub enum TExprKind {
    /// `i32`, `u32` o `bool`, como patrón de bits.
    Int(u32),
    Str(Arc<str>),
    Unit,
    /// Leer un lugar: copia o, si el tipo no es `Copy`, movimiento.
    Read(Place),
    /// `let _ = a[f()];`: evalúa el lugar sin leerlo ni moverlo.
    Discard(Place),
    Unary(TUnOp, Box<TExpr>),
    /// Operandos del mismo tipo, salvo en los desplazamientos.
    Binary(BinOp, Box<TExpr>, Box<TExpr>),
    And(Box<TExpr>, Box<TExpr>),
    Or(Box<TExpr>, Box<TExpr>),
    /// Conversión entre `i32`, `u32`, `bool` y enums sin datos.
    Cast(Box<TExpr>),
    Assign(Place, Box<TExpr>),
    AssignOp(BinOp, Place, Box<TExpr>),
    Call(FnId, Vec<TExpr>),
    Intrinsic(Intrinsic, Vec<TExpr>),
    Array(Vec<TExpr>),
    Repeat(Box<TExpr>, u32),
    /// Campos en el orden en que se escribieron.
    Struct(usize, Vec<(usize, TExpr)>),
    Enum(usize, usize, Option<Box<TExpr>>),
    /// `a.len()`: solo cuenta como uso de `a`.
    Len(Place, u32),
    Ref(bool, Place),
    If(Box<TExpr>, TBlock, Option<Box<TExpr>>),
    While(Box<TExpr>, TBlock),
    Loop(TBlock),
    For {
        var: LocalId,
        lo: Box<TExpr>,
        hi: Box<TExpr>,
        inclusive: bool,
        body: TBlock,
    },
    Match(Scrutinee, Vec<TArm>),
    Block(TBlock),
    Break(Option<Box<TExpr>>),
    Continue,
    Return(Option<Box<TExpr>>),
}

/// Lugar de memoria: raíz y camino hasta la parte designada.
#[derive(Debug)]
pub struct Place {
    pub root: Root,
    pub proj: Vec<Proj>,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Debug)]
pub enum Root {
    Local(LocalId),
    Const(ConstId),
    /// Valor temporal que se guarda en una variable oculta antes de usarlo.
    Temp(LocalId, Box<TExpr>),
}

#[derive(Debug)]
pub struct Proj {
    pub kind: ProjKind,
    /// Tipo tras aplicar la proyección.
    pub ty: Ty,
}

#[derive(Debug)]
pub enum ProjKind {
    /// Seguir una referencia; `true` si es `&mut`.
    Deref(bool),
    Field(usize),
    /// Índice y longitud del array.
    Index(Box<TExpr>, u32),
}

#[derive(Debug)]
pub enum Scrutinee {
    /// Entero o `bool`.
    Value(Box<TExpr>),
    /// Enum, inspeccionado sin moverlo. Con `match &x` o `match &mut x`, qué préstamo se pidió.
    Place(Place, Option<bool>),
}

#[derive(Debug)]
pub struct TArm {
    pub pats: Vec<TPat>,
    pub guard: Option<TExpr>,
    pub body: TExpr,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TPat {
    Wild,
    /// Captura el valor (copia, o movimiento si es un enum no `Copy`).
    Bind(LocalId),
    /// Captura una referencia al dato de la variante.
    BindRef(LocalId, bool),
    /// Rango inclusivo; con `bool`, 0 y 1. El valor se interpreta según el tipo.
    Range(i64, i64),
    Variant(usize, Option<Box<TPat>>),
}

impl TPat {
    pub fn has_bindings(&self) -> bool {
        match self {
            TPat::Bind(_) | TPat::BindRef(..) => true,
            TPat::Variant(_, Some(p)) => p.has_bindings(),
            _ => false,
        }
    }
}

impl TProgram {
    /// ¿Tiene tipo todo lo que contiene? Un `Ty::Error` sin diagnóstico daría código incorrecto.
    pub fn is_typed(&self) -> bool {
        let fields = self.types.structs.iter().flat_map(|s| &s.fields);
        let locals = self.fns.iter().flat_map(|f| &f.locals);
        let mut ok = self.consts.iter().all(|c| !c.ty.has_error())
            && fields.map(|(_, t)| t).all(|t| !t.has_error())
            && locals.map(|l| &l.ty).all(|t| !t.has_error());
        for f in &self.fns {
            ok &= !f.ret.has_error();
            f.body.visit(&mut |e| ok &= !e.ty.has_error());
        }
        ok
    }
    /// Posición de la llamada al intrínseco `what` de una línea, o el principio de esa línea.
    pub fn intrinsic_on_line(&self, what: Intrinsic, line: u32) -> Span {
        self.find_on_line(
            line,
            |e| matches!(&e.kind, TExprKind::Intrinsic(i, _) if *i == what),
        )
    }
    /// Posición de la llamada a `callee` de una línea.
    pub fn call_on_line(&self, callee: FnId, line: u32) -> Span {
        self.find_on_line(
            line,
            |e| matches!(&e.kind, TExprKind::Call(f, _) if *f == callee),
        )
    }

    fn find_on_line(&self, line: u32, wanted: impl Fn(&TExpr) -> bool) -> Span {
        let mut found = None;
        for f in &self.fns {
            f.body.visit(&mut |e| {
                if found.is_none() && e.span.line == line && wanted(e) {
                    found = Some(e.span);
                }
            });
        }
        found.unwrap_or(self.fns[self.main].span)
    }
}

impl TBlock {
    /// Recorre todas las expresiones, de fuera adentro.
    pub fn visit(&self, f: &mut dyn FnMut(&TExpr)) {
        for s in &self.stmts {
            let (TStmt::Let(_, e) | TStmt::Expr(e)) = s;
            e.visit(f);
        }
        if let Some(e) = &self.tail {
            e.visit(f);
        }
    }
}

impl Place {
    pub fn visit(&self, f: &mut dyn FnMut(&TExpr)) {
        if let Root::Temp(_, e) = &self.root {
            e.visit(f);
        }
        for p in &self.proj {
            if let ProjKind::Index(e, _) = &p.kind {
                e.visit(f);
            }
        }
    }
}

impl TExpr {
    pub fn visit(&self, f: &mut dyn FnMut(&TExpr)) {
        f(self);
        match &self.kind {
            TExprKind::Int(_) | TExprKind::Str(_) | TExprKind::Unit | TExprKind::Continue => {}
            TExprKind::Read(p)
            | TExprKind::Discard(p)
            | TExprKind::Len(p, _)
            | TExprKind::Ref(_, p) => p.visit(f),
            TExprKind::Unary(_, a) | TExprKind::Cast(a) | TExprKind::Repeat(a, _) => a.visit(f),
            TExprKind::Binary(_, a, b) | TExprKind::And(a, b) | TExprKind::Or(a, b) => {
                a.visit(f);
                b.visit(f);
            }
            TExprKind::Assign(p, v) | TExprKind::AssignOp(_, p, v) => {
                p.visit(f);
                v.visit(f);
            }
            TExprKind::Call(_, v) | TExprKind::Intrinsic(_, v) | TExprKind::Array(v) => {
                v.iter().for_each(|e| e.visit(f));
            }
            TExprKind::Struct(_, v) => v.iter().for_each(|(_, e)| e.visit(f)),
            TExprKind::Enum(_, _, v) | TExprKind::Break(v) | TExprKind::Return(v) => {
                v.iter().for_each(|e| e.visit(f));
            }
            TExprKind::If(c, t, e) => {
                c.visit(f);
                t.visit(f);
                e.iter().for_each(|e| e.visit(f));
            }
            TExprKind::While(c, b) => {
                c.visit(f);
                b.visit(f);
            }
            TExprKind::Loop(b) | TExprKind::Block(b) => b.visit(f),
            TExprKind::For { lo, hi, body, .. } => {
                lo.visit(f);
                hi.visit(f);
                body.visit(f);
            }
            TExprKind::Match(s, arms) => {
                match s {
                    Scrutinee::Value(e) => e.visit(f),
                    Scrutinee::Place(p, _) => p.visit(f),
                }
                for a in arms {
                    a.guard.iter().for_each(|g| g.visit(f));
                    a.body.visit(f);
                }
            }
        }
    }
}
