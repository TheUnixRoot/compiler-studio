//! Intérprete de referencia: ejecuta el AST tipado directamente.
//!
//! Es el oráculo de la suite: trabaja con árboles de valores y referencias simbólicas, sin
//! compartir nada con la bajada a IR ni con la disposición en memoria de los *backends*.

use crate::ast::BinOp;
use crate::devices::{Devices, Outcome, Platform, PrintKind, Trap, TrapKind};
use crate::sema::{fold_binary, fold_unary};
use crate::tast::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Llamadas anidadas como máximo.
const MAX_CALLS: usize = 50_000;
/// Pila simulada, igual que la de `rv32-studio`.
const STACK_WORDS: u64 = (1 << 20) / 4;
/// Pila real que puede gastar el intérprete, que es recursivo.
const HOST_STACK: usize = 256 << 20;
const HOST_LIMIT: usize = HOST_STACK - (16 << 20);
/// Cada cuántos pasos se mira si hay que parar.
const CHECK_EVERY: u64 = 4096;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Int(u32),
    Unit,
    Str(Arc<str>),
    /// Array o struct.
    Agg(Vec<Value>),
    /// Discriminante y dato (0 si la variante no lleva).
    Enum(u32, Box<Value>),
    Ref(Box<Pointer>),
    /// Hueco de una variable sin inicializar o ya movida.
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Base {
    /// Marco y variable.
    Local(usize, LocalId),
    Const(ConstId),
}

/// Referencia simbólica: dónde empieza y qué camino seguir.
#[derive(Clone, Debug, PartialEq)]
struct Pointer {
    base: Base,
    path: Vec<usize>,
}

/// Lo que interrumpe la evaluación normal.
enum Stop {
    Break(Value),
    Continue,
    Return(Value),
    Trap(Trap),
}

type R<T> = Result<T, Stop>;

struct Interp<'p> {
    p: &'p TProgram,
    stop: &'p AtomicBool,
    consts: Vec<Value>,
    frames: Vec<Vec<Value>>,
    /// Palabras de pila que ocupa cada función.
    frame_words: Vec<u64>,
    stack: u64,
    steps: u64,
    max_steps: u64,
    /// Paso en que toca volver a mirar `stop`.
    next_check: u64,
    dev: Devices,
    /// Dirección de una variable local al empezar: mide la pila real consumida.
    anchor: usize,
    line: u32,
}

/// Ejecuta el programa con un máximo de `max_steps` pasos.
pub fn run(p: &TProgram, platform: Platform, max_steps: u64) -> Outcome {
    run_until(p, platform, max_steps, &AtomicBool::new(false))
}

/// Como `run`, pero se detiene con `TimeLimit` poco después de que `stop` valga `true`.
pub fn run_until(p: &TProgram, platform: Platform, max_steps: u64, stop: &AtomicBool) -> Outcome {
    let failed = || Outcome {
        ret: 0,
        trap: Some(Trap::new(TrapKind::StackOverflow)),
        steps: 0,
        devices: Devices::new(platform),
    };
    std::thread::scope(|s| {
        let t = std::thread::Builder::new()
            .stack_size(HOST_STACK)
            .spawn_scoped(s, || run_here(p, platform, max_steps, stop));
        match t {
            Ok(h) => h.join().unwrap_or_else(|_| failed()),
            Err(_) => failed(),
        }
    })
}

fn from_const(v: &ConstVal) -> Value {
    match v {
        ConstVal::Int(v) => Value::Int(*v),
        ConstVal::Str(s) => Value::Str(s.clone()),
        ConstVal::Agg(v) => Value::Agg(v.iter().map(from_const).collect()),
        ConstVal::Enum(t, p) => Value::Enum(*t, Box::new(Value::Int(*p))),
        ConstVal::Unit => Value::Unit,
    }
}

fn run_here(p: &TProgram, platform: Platform, max_steps: u64, stop: &AtomicBool) -> Outcome {
    let anchor = 0u8;
    let words = |f: &TFn| -> u64 {
        let locals = f.locals.iter().map(|l| p.types.weight(&l.ty));
        locals.sum::<u64>() + 2
    };
    let mut it = Interp {
        p,
        stop,
        consts: p.consts.iter().map(|c| from_const(&c.value)).collect(),
        frames: Vec::new(),
        frame_words: p.fns.iter().map(words).collect(),
        stack: 0,
        steps: 0,
        max_steps,
        next_check: 0,
        dev: Devices::new(platform),
        anchor: std::ptr::addr_of!(anchor) as usize,
        line: 0,
    };
    let (ret, trap) = match it.call(p.main, Vec::new()) {
        Ok(Value::Int(v)) => (v as i32, None),
        Ok(_) => (0, None),
        Err(Stop::Trap(t)) => {
            if matches!(
                t.kind,
                TrapKind::IndexOutOfBounds | TrapKind::DivisionByZero
            ) {
                it.dev.panic(t.kind);
            }
            let line = it.line;
            (0, Some(t.on_line(line)))
        }
        Err(_) => (0, None),
    };
    Outcome {
        ret,
        trap,
        steps: it.steps,
        devices: it.dev,
    }
}

impl<'p> Interp<'p> {
    fn trap<T>(&self, kind: TrapKind) -> R<T> {
        Err(Stop::Trap(Trap::new(kind)))
    }

    fn tick(&mut self, n: u64) -> R<()> {
        self.steps += n;
        if self.steps > self.max_steps {
            return self.trap(TrapKind::StepLimit);
        }
        if self.steps >= self.next_check {
            self.next_check = self.steps + CHECK_EVERY;
            if self.stop.load(Ordering::Relaxed) {
                return self.trap(TrapKind::TimeLimit);
            }
        }
        Ok(())
    }

    fn call(&mut self, f: FnId, args: Vec<Value>) -> R<Value> {
        let here = 0u8;
        let used = self.anchor.abs_diff(std::ptr::addr_of!(here) as usize);
        self.stack += self.frame_words[f];
        if self.frames.len() >= MAX_CALLS || self.stack > STACK_WORDS || used > HOST_LIMIT {
            return self.trap(TrapKind::StackOverflow);
        }
        let func = &self.p.fns[f];
        let mut frame = vec![Value::Empty; func.locals.len()];
        for (p, v) in func.params.iter().zip(args) {
            frame[*p] = v;
        }
        self.frames.push(frame);
        let r = self.block(&func.body);
        self.frames.pop();
        self.stack -= self.frame_words[f];
        match r {
            Err(Stop::Return(v)) => Ok(v),
            r => r,
        }
    }

    // --- Lugares -------------------------------------------------------------

    fn set_local(&mut self, l: LocalId, v: Value) {
        if let Some(slot) = self.frames.last_mut().and_then(|f| f.get_mut(l)) {
            *slot = v;
        }
    }

    /// Resuelve un lugar a un puntero simbólico, evaluando sus índices.
    fn locate(&mut self, p: &'p Place) -> R<Pointer> {
        let frame = self.frames.len().wrapping_sub(1);
        let mut ptr = Pointer {
            base: match &p.root {
                Root::Local(l) => Base::Local(frame, *l),
                Root::Const(c) => Base::Const(*c),
                Root::Temp(l, e) => {
                    let v = self.expr(e)?;
                    self.set_local(*l, v);
                    Base::Local(frame, *l)
                }
            },
            path: Vec::new(),
        };
        for proj in &p.proj {
            match &proj.kind {
                ProjKind::Field(i) => ptr.path.push(*i),
                ProjKind::Deref(_) => match self.get(&ptr) {
                    Some(Value::Ref(p)) => ptr = (**p).clone(),
                    _ => return self.trap(TrapKind::MemoryFault),
                },
                ProjKind::Index(i, len) => {
                    let v = self.int(i)?;
                    if v >= *len {
                        self.line = i.span.line;
                        return self.trap(TrapKind::IndexOutOfBounds);
                    }
                    ptr.path.push(v as usize);
                }
            }
        }
        Ok(ptr)
    }

    fn get(&self, p: &Pointer) -> Option<&Value> {
        let mut v = match p.base {
            Base::Local(f, l) => self.frames.get(f)?.get(l)?,
            Base::Const(c) => self.consts.get(c)?,
        };
        for i in &p.path {
            v = match v {
                Value::Agg(items) => items.get(*i)?,
                Value::Enum(_, payload) => payload,
                _ => return None,
            };
        }
        Some(v)
    }

    fn get_mut(&mut self, p: &Pointer) -> Option<&mut Value> {
        let Base::Local(f, l) = p.base else {
            return None;
        };
        let mut v = self.frames.get_mut(f)?.get_mut(l)?;
        for i in &p.path {
            v = match v {
                Value::Agg(items) => items.get_mut(*i)?,
                Value::Enum(_, payload) => payload,
                _ => return None,
            };
        }
        Some(v)
    }

    fn read(&mut self, p: &'p Place) -> R<Value> {
        let ptr = self.locate(p)?;
        // Copiar un valor grande cuesta más que leer una palabra.
        self.tick(self.p.types.weight(&p.ty) / 4)?;
        match self.get(&ptr) {
            Some(Value::Empty) | None => self.trap(TrapKind::MemoryFault),
            Some(v) => Ok(v.clone()),
        }
    }

    fn store(&mut self, ptr: &Pointer, v: Value) -> R<()> {
        match self.get_mut(ptr) {
            Some(slot) => {
                *slot = v;
                Ok(())
            }
            None => self.trap(TrapKind::MemoryFault),
        }
    }

    // --- Expresiones ---------------------------------------------------------

    fn int(&mut self, e: &'p TExpr) -> R<u32> {
        match self.expr(e)? {
            Value::Int(v) => Ok(v),
            _ => self.trap(TrapKind::MemoryFault),
        }
    }

    fn block(&mut self, b: &'p TBlock) -> R<Value> {
        for s in &b.stmts {
            match s {
                TStmt::Let(l, e) => {
                    let v = self.expr(e)?;
                    self.set_local(*l, v);
                }
                TStmt::Expr(e) => {
                    self.expr(e)?;
                }
            }
        }
        match &b.tail {
            Some(e) => self.expr(e),
            None => Ok(Value::Unit),
        }
    }

    fn arith(&mut self, op: BinOp, ty: &Ty, a: u32, b: u32) -> R<u32> {
        match fold_binary(op, *ty != Ty::U32, a, b) {
            Some(v) => Ok(v),
            None => self.trap(TrapKind::DivisionByZero),
        }
    }

    /// Ejecuta el cuerpo de un bucle. `Some` si hay que salir de él.
    fn iteration(&mut self, b: &'p TBlock) -> R<Option<Value>> {
        self.tick(1)?;
        match self.block(b) {
            Ok(_) | Err(Stop::Continue) => Ok(None),
            Err(Stop::Break(v)) => Ok(Some(v)),
            Err(e) => Err(e),
        }
    }

    fn expr(&mut self, e: &'p TExpr) -> R<Value> {
        self.tick(1)?;
        self.line = e.span.line;
        Ok(match &e.kind {
            TExprKind::Int(v) => Value::Int(*v),
            TExprKind::Len(p, n) => {
                self.locate(p)?;
                Value::Int(*n)
            }
            TExprKind::Str(s) => Value::Str(s.clone()),
            TExprKind::Unit => Value::Unit,
            TExprKind::Read(p) => self.read(p)?,
            TExprKind::Discard(p) => {
                self.locate(p)?;
                Value::Unit
            }
            TExprKind::Unary(op, a) => Value::Int(fold_unary(*op, self.int(a)?)),
            TExprKind::Binary(op, a, b) => {
                let (x, y) = (self.int(a)?, self.int(b)?);
                self.line = e.span.line;
                Value::Int(self.arith(*op, &a.ty, x, y)?)
            }
            TExprKind::And(a, b) => match self.int(a)? {
                0 => Value::Int(0),
                _ => self.expr(b)?,
            },
            TExprKind::Or(a, b) => match self.int(a)? {
                0 => self.expr(b)?,
                _ => Value::Int(1),
            },
            TExprKind::Cast(a) => match self.expr(a)? {
                Value::Enum(tag, _) => Value::Int(tag),
                v => v,
            },
            TExprKind::Assign(p, v) => {
                let v = self.expr(v)?;
                let ptr = self.locate(p)?;
                self.store(&ptr, v)?;
                Value::Unit
            }
            TExprKind::AssignOp(op, p, v) => {
                let y = self.int(v)?;
                let ptr = self.locate(p)?;
                let Some(Value::Int(x)) = self.get(&ptr) else {
                    return self.trap(TrapKind::MemoryFault);
                };
                let x = *x;
                self.line = e.span.line;
                let r = self.arith(*op, &p.ty, x, y)?;
                self.store(&ptr, Value::Int(r))?;
                Value::Unit
            }
            TExprKind::Call(f, args) => {
                let args = self.all(args)?;
                self.call(*f, args)?
            }
            TExprKind::Intrinsic(i, args) => {
                let args = self.all(args)?;
                self.line = e.span.line;
                self.intrinsic(*i, &args)?
            }
            TExprKind::Array(v) => Value::Agg(self.all(v)?),
            TExprKind::Repeat(v, n) => {
                let v = self.expr(v)?;
                self.tick(self.p.types.weight(&e.ty) / 4)?;
                Value::Agg(vec![v; *n as usize])
            }
            TExprKind::Struct(_, fields) => {
                let mut out = vec![Value::Empty; fields.len()];
                for (i, e) in fields {
                    let v = self.expr(e)?;
                    if let Some(slot) = out.get_mut(*i) {
                        *slot = v;
                    }
                }
                Value::Agg(out)
            }
            TExprKind::Enum(_, tag, payload) => {
                let p = match payload {
                    Some(p) => self.int(p)?,
                    None => 0,
                };
                Value::Enum(*tag as u32, Box::new(Value::Int(p)))
            }
            TExprKind::Ref(_, p) => Value::Ref(Box::new(self.locate(p)?)),
            TExprKind::If(c, t, f) => match (self.int(c)?, f) {
                (0, Some(f)) => self.expr(f)?,
                (0, None) => Value::Unit,
                _ => self.block(t)?,
            },
            TExprKind::While(c, b) => {
                while self.int(c)? != 0 {
                    if self.iteration(b)?.is_some() {
                        break;
                    }
                }
                Value::Unit
            }
            TExprKind::Loop(b) => loop {
                if let Some(v) = self.iteration(b)? {
                    break v;
                }
            },
            TExprKind::For {
                var,
                lo,
                hi,
                inclusive,
                body,
            } => {
                let signed = lo.ty != Ty::U32;
                let (lo, hi) = (self.int(lo)?, self.int(hi)?);
                let wide = |v: u32| if signed { v as i32 as i64 } else { v as i64 };
                let end = wide(hi) + *inclusive as i64;
                let mut i = wide(lo);
                while i < end {
                    self.set_local(*var, Value::Int(i as u32));
                    if self.iteration(body)?.is_some() {
                        break;
                    }
                    i += 1;
                }
                Value::Unit
            }
            TExprKind::Match(s, arms) => self.match_expr(s, arms)?,
            TExprKind::Block(b) => self.block(b)?,
            TExprKind::Break(v) => {
                let v = match v {
                    Some(v) => self.expr(v)?,
                    None => Value::Unit,
                };
                return Err(Stop::Break(v));
            }
            TExprKind::Continue => return Err(Stop::Continue),
            TExprKind::Return(v) => {
                let v = match v {
                    Some(v) => self.expr(v)?,
                    None => Value::Unit,
                };
                return Err(Stop::Return(v));
            }
        })
    }

    fn all(&mut self, args: &'p [TExpr]) -> R<Vec<Value>> {
        args.iter().map(|a| self.expr(a)).collect()
    }

    fn intrinsic(&mut self, i: Intrinsic, args: &[Value]) -> R<Value> {
        let int = |n: usize| match args.get(n) {
            Some(Value::Int(v)) => *v,
            _ => 0,
        };
        match i {
            Intrinsic::PrintI32 => self.dev.print(PrintKind::Int, int(0)),
            Intrinsic::PrintHex => self.dev.print(PrintKind::Hex, int(0)),
            Intrinsic::PrintChar => self.dev.print(PrintKind::Char, int(0)),
            Intrinsic::PrintStr => {
                if let Some(Value::Str(s)) = args.first() {
                    self.dev.print_bytes(s.as_bytes());
                    self.tick(s.len() as u64 / 4)?;
                }
            }
            Intrinsic::MmioRead => {
                return self.dev.read(int(0)).map(Value::Int).map_err(Stop::Trap)
            }
            Intrinsic::MmioWrite => self.dev.write(int(0), int(1)).map_err(Stop::Trap)?,
        }
        Ok(Value::Unit)
    }

    fn match_expr(&mut self, s: &'p Scrutinee, arms: &'p [TArm]) -> R<Value> {
        let (ptr, value, ty) = match s {
            Scrutinee::Value(e) => (None, self.expr(e)?, &e.ty),
            Scrutinee::Place(p, _) => {
                let ptr = self.locate(p)?;
                let v = self.get(&ptr).cloned().unwrap_or(Value::Empty);
                (Some(ptr), v, &p.ty)
            }
        };
        'arms: for a in arms {
            for pat in &a.pats {
                if !self.matches(pat, &value, ty, ptr.as_ref()) {
                    continue;
                }
                if let Some(g) = &a.guard {
                    if self.int(g)? == 0 {
                        if pat.has_bindings() {
                            continue;
                        }
                        // Con otra alternativa la guarda valdría lo mismo.
                        continue 'arms;
                    }
                }
                return self.expr(&a.body);
            }
        }
        self.trap(TrapKind::MemoryFault)
    }

    fn matches(&mut self, pat: &TPat, v: &Value, ty: &'p Ty, ptr: Option<&Pointer>) -> bool {
        match (pat, v) {
            (TPat::Wild, _) => true,
            (TPat::Bind(l), v) => {
                self.set_local(*l, v.clone());
                true
            }
            (TPat::BindRef(l, _), _) => {
                if let Some(p) = ptr {
                    let mut p = p.clone();
                    p.path.push(0);
                    self.set_local(*l, Value::Ref(Box::new(p)));
                }
                true
            }
            (TPat::Range(lo, hi), Value::Int(v)) => {
                let v = if *ty == Ty::I32 {
                    *v as i32 as i64
                } else {
                    *v as i64
                };
                (*lo..=*hi).contains(&v)
            }
            (TPat::Variant(i, inner), Value::Enum(tag, payload)) => {
                if *tag as usize != *i {
                    return false;
                }
                let Some(inner) = inner else { return true };
                let def = match ty {
                    Ty::Enum(id) => self.p.types.enums.get(*id),
                    _ => None,
                };
                let ty = def.and_then(|d| d.variants.get(*i)?.1.as_ref());
                self.matches(inner, payload, ty.unwrap_or(&Ty::I32), ptr)
            }
            _ => false,
        }
    }
}
