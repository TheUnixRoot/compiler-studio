//! Intérprete de referencia: ejecuta el AST tipado directamente.
//!
//! Es el oráculo de la suite: no comparte nada con la bajada a IR ni con los *backends*. Cada
//! variable guarda su valor aparte y una referencia dice a qué variable apunta, no una dirección.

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
/// Palabras de valores a medio usar (argumentos de una llamada, elementos de un array) como máximo.
const MAX_HELD: usize = 4 << 20;

#[derive(Clone, Copy, Debug)]
enum Word<'p> {
    Int(u32),
    Str(&'p Arc<str>),
    Ref(Pointer),
    /// Hueco de una variable sin inicializar.
    Empty,
}

/// Un valor es una tira de palabras: los campos y los elementos van seguidos, y un enum son su
/// discriminante y, si alguna variante lleva dato, otra palabra.
#[derive(Clone, Debug)]
enum Value<'p> {
    One(Word<'p>),
    Many(Vec<Word<'p>>),
}

const UNIT: Value = Value::Many(Vec::new());
const EMPTY: Value = Value::One(Word::Empty);

impl<'p> Value<'p> {
    fn int(v: u32) -> Self {
        Value::One(Word::Int(v))
    }
    fn words(&self) -> &[Word<'p>] {
        match self {
            Value::One(w) => std::slice::from_ref(w),
            Value::Many(v) => v,
        }
    }
    fn words_mut(&mut self) -> &mut [Word<'p>] {
        match self {
            Value::One(w) => std::slice::from_mut(w),
            Value::Many(v) => v,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Base {
    /// Posición en `Interp::vars`.
    Local(u32),
    Const(u32),
}

/// Referencia simbólica: a qué variable apunta y a partir de cuál de sus palabras.
#[derive(Clone, Copy, Debug)]
struct Pointer {
    base: Base,
    at: u32,
}

impl Pointer {
    fn plus(self, n: u32) -> Pointer {
        Pointer {
            at: self.at + n,
            ..self
        }
    }
}

/// Lo que examina un patrón: su primera palabra y, si está en memoria, dónde.
struct Subject<'p> {
    head: Word<'p>,
    ptr: Option<Pointer>,
    ty: &'p Ty,
}

/// Lo que interrumpe la evaluación normal.
enum Stop<'p> {
    Break(Value<'p>),
    Continue,
    Return(Value<'p>),
    Trap(Trap),
}

type R<'p, T> = Result<T, Stop<'p>>;

struct Frame {
    f: FnId,
    /// Posición de su primera variable en `Interp::vars`.
    first: usize,
}

struct Interp<'p> {
    p: &'p TProgram,
    stop: &'p AtomicBool,
    consts: Vec<Value<'p>>,
    /// Primera palabra de cada campo de cada struct.
    offsets: Vec<Vec<u32>>,
    frames: Vec<Frame>,
    /// Variables de todas las llamadas en curso.
    vars: Vec<Value<'p>>,
    /// Palabras de pila que ocupa cada función.
    frame_words: Vec<u64>,
    stack: u64,
    /// Palabras de los valores calculados que esperan al resto de su expresión.
    held: usize,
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

fn from_const<'p>(v: &'p ConstVal, ty: &Ty, types: &Types, out: &mut Vec<Word<'p>>) {
    match v {
        ConstVal::Int(v) => out.push(Word::Int(*v)),
        ConstVal::Str(s) => out.push(Word::Str(s)),
        ConstVal::Agg(items) => {
            for (i, v) in items.iter().enumerate() {
                let ty = match ty {
                    Ty::Struct(id) => &types.structs[*id].fields[i].1,
                    Ty::Array(t, _) => t,
                    _ => ty,
                };
                from_const(v, ty, types, out);
            }
        }
        ConstVal::Enum(tag, payload) => {
            let words = [Word::Int(*tag), Word::Int(*payload)];
            out.extend(&words[..types.words(ty) as usize]);
        }
        ConstVal::Unit => {}
    }
}

fn run_here<'p>(
    p: &'p TProgram,
    platform: Platform,
    max_steps: u64,
    stop: &'p AtomicBool,
) -> Outcome {
    let anchor = 0u8;
    let words = |f: &TFn| -> u64 {
        let locals = f.locals.iter().map(|l| p.types.words(&l.ty).max(1) as u64);
        locals.sum::<u64>() + 2
    };
    let constant = |c: &'p ConstDef| {
        let mut out = Vec::new();
        from_const(&c.value, &c.ty, &p.types, &mut out);
        Value::Many(out)
    };
    let offsets = |s: &StructDef| {
        let mut at = 0;
        let field = |f: &(Arc<str>, Ty)| {
            let start = at;
            at += p.types.words(&f.1);
            start
        };
        s.fields.iter().map(field).collect()
    };
    let mut it = Interp {
        p,
        stop,
        consts: p.consts.iter().map(constant).collect(),
        offsets: p.types.structs.iter().map(offsets).collect(),
        frames: Vec::new(),
        vars: vec![EMPTY; p.fns[p.main].locals.len()],
        frame_words: p.fns.iter().map(words).collect(),
        stack: 0,
        held: 0,
        steps: 0,
        max_steps,
        next_check: 0,
        dev: Devices::new(platform),
        anchor: std::ptr::addr_of!(anchor) as usize,
        line: 0,
    };
    let (ret, trap) = match it.call(p.main, 0) {
        Ok(Value::One(Word::Int(v))) => (v as i32, None),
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
    fn trap<T>(&self, kind: TrapKind) -> R<'p, T> {
        Err(Stop::Trap(Trap::new(kind)))
    }

    fn tick(&mut self, n: u64) -> R<'p, ()> {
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

    /// Reserva sitio para `words` palabras hasta que acabe la expresión actual.
    fn hold(&mut self, words: usize) -> R<'p, ()> {
        self.held += words;
        if self.held > MAX_HELD {
            return self.trap(TrapKind::StackOverflow);
        }
        Ok(())
    }

    fn words(&self, ty: &Ty) -> usize {
        self.p.types.words(ty) as usize
    }

    /// Ejecuta `f`, cuyas variables empiezan en `first` y ya contienen los argumentos.
    fn call(&mut self, f: FnId, first: usize) -> R<'p, Value<'p>> {
        let here = 0u8;
        let used = self.anchor.abs_diff(std::ptr::addr_of!(here) as usize);
        self.stack += self.frame_words[f];
        if self.frames.len() >= MAX_CALLS || self.stack > STACK_WORDS || used > HOST_LIMIT {
            return self.trap(TrapKind::StackOverflow);
        }
        self.frames.push(Frame { f, first });
        let r = self.block(&self.p.fns[f].body);
        self.frames.pop();
        self.stack -= self.frame_words[f];
        match r {
            Err(Stop::Return(v)) => Ok(v),
            r => r,
        }
    }

    // --- Lugares -------------------------------------------------------------

    /// Posición de una variable de la función actual.
    fn local(&self, l: LocalId) -> usize {
        self.frames.last().map_or(0, |f| f.first) + l
    }

    fn set_local(&mut self, l: LocalId, v: Value<'p>) {
        let at = self.local(l);
        self.vars[at] = v;
    }

    /// Resuelve un lugar a un puntero simbólico, evaluando sus índices.
    fn locate(&mut self, p: &'p Place) -> R<'p, Pointer> {
        let (base, mut ty) = match &p.root {
            Root::Const(c) => (Base::Const(*c as u32), &self.p.consts[*c].ty),
            Root::Local(l) => {
                let f = self.frames.last().map_or(self.p.main, |f| f.f);
                let base = Base::Local(self.local(*l) as u32);
                (base, &self.p.fns[f].locals[*l].ty)
            }
            Root::Temp(l, e) => {
                let v = self.expr(e)?;
                self.set_local(*l, v);
                (Base::Local(self.local(*l) as u32), &e.ty)
            }
        };
        let mut ptr = Pointer { base, at: 0 };
        for proj in &p.proj {
            match (&proj.kind, ty) {
                (ProjKind::Field(i), Ty::Struct(id)) => ptr = ptr.plus(self.offsets[*id][*i]),
                (ProjKind::Deref(_), _) => match self.get(ptr, 1) {
                    Some([Word::Ref(p)]) => ptr = *p,
                    _ => return self.trap(TrapKind::MemoryFault),
                },
                (ProjKind::Index(i, len), _) => {
                    let v = self.int(i)?;
                    if v >= *len {
                        self.line = i.span.line;
                        return self.trap(TrapKind::IndexOutOfBounds);
                    }
                    ptr = ptr.plus(v * self.p.types.words(&proj.ty));
                }
                _ => return self.trap(TrapKind::MemoryFault),
            }
            ty = &proj.ty;
        }
        Ok(ptr)
    }

    fn get(&self, p: Pointer, words: usize) -> Option<&[Word<'p>]> {
        let v = match p.base {
            Base::Local(l) => self.vars.get(l as usize)?,
            Base::Const(c) => self.consts.get(c as usize)?,
        };
        let at = p.at as usize;
        v.words().get(at..at + words)
    }

    /// Copia el valor de tipo `ty` que hay en `ptr`.
    fn copy(&mut self, ptr: Pointer, ty: &Ty) -> R<'p, Value<'p>> {
        let words = self.words(ty);
        // Copiar un valor grande cuesta más que leer una palabra.
        self.tick(words as u64 / 4)?;
        match self.get(ptr, words) {
            None | Some([Word::Empty]) => self.trap(TrapKind::MemoryFault),
            Some([w]) => Ok(Value::One(*w)),
            Some(v) => Ok(Value::Many(v.to_vec())),
        }
    }

    fn store(&mut self, ptr: Pointer, v: &Value<'p>) -> R<'p, ()> {
        let (at, from) = (ptr.at as usize, v.words());
        let to = match ptr.base {
            Base::Local(l) => {
                let var = self.vars.get_mut(l as usize);
                var.and_then(|v| v.words_mut().get_mut(at..at + from.len()))
            }
            Base::Const(_) => None,
        };
        match to {
            Some(to) => to.copy_from_slice(from),
            None => return self.trap(TrapKind::MemoryFault),
        }
        Ok(())
    }

    // --- Expresiones ---------------------------------------------------------

    fn int(&mut self, e: &'p TExpr) -> R<'p, u32> {
        match self.expr(e)? {
            Value::One(Word::Int(v)) => Ok(v),
            _ => self.trap(TrapKind::MemoryFault),
        }
    }

    fn block(&mut self, b: &'p TBlock) -> R<'p, Value<'p>> {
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
            None => Ok(UNIT),
        }
    }

    fn arith(&mut self, op: BinOp, ty: &Ty, a: u32, b: u32) -> R<'p, u32> {
        match fold_binary(op, *ty != Ty::U32, a, b) {
            Some(v) => Ok(v),
            None => self.trap(TrapKind::DivisionByZero),
        }
    }

    /// Ejecuta el cuerpo de un bucle. `Some` si hay que salir de él.
    fn iteration(&mut self, b: &'p TBlock) -> R<'p, Option<Value<'p>>> {
        self.tick(1)?;
        match self.block(b) {
            Ok(_) | Err(Stop::Continue) => Ok(None),
            Err(Stop::Break(v)) => Ok(Some(v)),
            Err(e) => Err(e),
        }
    }

    fn expr(&mut self, e: &'p TExpr) -> R<'p, Value<'p>> {
        // Al acabar, también con `break` o `return`, sobra lo que se reservó para calcularla.
        let (held, vars) = (self.held, self.vars.len());
        let r = self.eval(e);
        self.held = held;
        self.vars.truncate(vars);
        r
    }

    fn eval(&mut self, e: &'p TExpr) -> R<'p, Value<'p>> {
        self.tick(1)?;
        self.line = e.span.line;
        Ok(match &e.kind {
            TExprKind::Int(v) => Value::int(*v),
            TExprKind::Len(p, n) => {
                self.locate(p)?;
                Value::int(*n)
            }
            TExprKind::Str(s) => Value::One(Word::Str(s)),
            TExprKind::Unit => UNIT,
            TExprKind::Read(p) => {
                let ptr = self.locate(p)?;
                self.copy(ptr, &p.ty)?
            }
            TExprKind::Discard(p) => {
                self.locate(p)?;
                UNIT
            }
            TExprKind::Unary(op, a) => Value::int(fold_unary(*op, self.int(a)?)),
            TExprKind::Binary(op, a, b) => {
                let (x, y) = (self.int(a)?, self.int(b)?);
                self.line = e.span.line;
                Value::int(self.arith(*op, &a.ty, x, y)?)
            }
            TExprKind::And(a, b) => match self.int(a)? {
                0 => Value::int(0),
                _ => self.expr(b)?,
            },
            TExprKind::Or(a, b) => match self.int(a)? {
                0 => self.expr(b)?,
                _ => Value::int(1),
            },
            // Un enum convertible es solo su discriminante.
            TExprKind::Cast(a) => self.expr(a)?,
            TExprKind::Assign(p, v) => {
                let v = self.expr(v)?;
                self.hold(v.words().len())?;
                let ptr = self.locate(p)?;
                self.store(ptr, &v)?;
                UNIT
            }
            TExprKind::AssignOp(op, p, v) => {
                let y = self.int(v)?;
                let ptr = self.locate(p)?;
                let Some([Word::Int(x)]) = self.get(ptr, 1) else {
                    return self.trap(TrapKind::MemoryFault);
                };
                let x = *x;
                self.line = e.span.line;
                let r = self.arith(*op, &p.ty, x, y)?;
                self.store(ptr, &Value::int(r))?;
                UNIT
            }
            TExprKind::Call(f, args) => {
                let func = &self.p.fns[*f];
                let first = self.vars.len();
                self.hold(func.locals.len())?;
                self.vars.resize(first + func.locals.len(), EMPTY);
                for (p, a) in func.params.iter().zip(args) {
                    let v = self.expr(a)?;
                    self.hold(v.words().len())?;
                    self.vars[first + *p] = v;
                }
                self.call(*f, first)?
            }
            TExprKind::Intrinsic(i, args) => {
                let args: Vec<Value> = args.iter().map(|a| self.expr(a)).collect::<R<_>>()?;
                self.line = e.span.line;
                self.intrinsic(*i, &args)?
            }
            TExprKind::Array(items) => {
                let mut out = self.room(&e.ty)?;
                for i in items {
                    out.extend(self.expr(i)?.words());
                }
                Value::Many(out)
            }
            TExprKind::Repeat(v, n) => {
                let v = self.expr(v)?;
                let mut out = self.room(&e.ty)?;
                (0..*n).for_each(|_| out.extend(v.words()));
                Value::Many(out)
            }
            TExprKind::Struct(id, fields) => {
                let mut out = self.room(&e.ty)?;
                out.resize(self.words(&e.ty), Word::Empty);
                for (i, e) in fields {
                    let v = self.expr(e)?;
                    let at = self.offsets[*id][*i] as usize;
                    out[at..at + v.words().len()].copy_from_slice(v.words());
                }
                Value::Many(out)
            }
            TExprKind::Enum(_, tag, payload) => {
                let tag = Word::Int(*tag as u32);
                let payload = match payload {
                    Some(p) => self.int(p)?,
                    None => 0,
                };
                match self.words(&e.ty) {
                    1 => Value::One(tag),
                    _ => Value::Many(vec![tag, Word::Int(payload)]),
                }
            }
            TExprKind::Ref(_, p) => Value::One(Word::Ref(self.locate(p)?)),
            TExprKind::If(c, t, f) => match (self.int(c)?, f) {
                (0, Some(f)) => self.expr(f)?,
                (0, None) => UNIT,
                _ => self.block(t)?,
            },
            TExprKind::While(c, b) => {
                while self.int(c)? != 0 {
                    if self.iteration(b)?.is_some() {
                        break;
                    }
                }
                UNIT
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
                    self.set_local(*var, Value::int(i as u32));
                    if self.iteration(body)?.is_some() {
                        break;
                    }
                    i += 1;
                }
                UNIT
            }
            TExprKind::Match(s, arms) => self.match_expr(s, arms)?,
            TExprKind::Block(b) => self.block(b)?,
            TExprKind::Break(v) => {
                let v = match v {
                    Some(v) => self.expr(v)?,
                    None => UNIT,
                };
                return Err(Stop::Break(v));
            }
            TExprKind::Continue => return Err(Stop::Continue),
            TExprKind::Return(v) => {
                let v = match v {
                    Some(v) => self.expr(v)?,
                    None => UNIT,
                };
                return Err(Stop::Return(v));
            }
        })
    }

    /// Sitio para construir un valor de tipo `ty`.
    fn room(&mut self, ty: &Ty) -> R<'p, Vec<Word<'p>>> {
        let words = self.words(ty);
        self.tick(words as u64 / 4)?;
        self.hold(words)?;
        Ok(Vec::with_capacity(words))
    }

    fn intrinsic(&mut self, i: Intrinsic, args: &[Value<'p>]) -> R<'p, Value<'p>> {
        let int = |n: usize| match args.get(n) {
            Some(Value::One(Word::Int(v))) => *v,
            _ => 0,
        };
        match i {
            Intrinsic::PrintI32 => self.dev.print(PrintKind::Int, int(0)),
            Intrinsic::PrintHex => self.dev.print(PrintKind::Hex, int(0)),
            Intrinsic::PrintChar => self.dev.print(PrintKind::Char, int(0)),
            Intrinsic::PrintStr => {
                if let Some(Value::One(Word::Str(s))) = args.first() {
                    self.dev.print_bytes(s.as_bytes());
                    self.tick(s.len() as u64 / 4)?;
                }
            }
            Intrinsic::MmioRead => {
                return self.dev.read(int(0)).map(Value::int).map_err(Stop::Trap)
            }
            Intrinsic::MmioWrite => self.dev.write(int(0), int(1)).map_err(Stop::Trap)?,
        }
        Ok(UNIT)
    }

    fn match_expr(&mut self, s: &'p Scrutinee, arms: &'p [TArm]) -> R<'p, Value<'p>> {
        let subject = match s {
            Scrutinee::Value(e) => Subject {
                head: Word::Int(self.int(e)?),
                ptr: None,
                ty: &e.ty,
            },
            Scrutinee::Place(p, _) => {
                let ptr = self.locate(p)?;
                self.subject(ptr, &p.ty)
            }
        };
        for a in arms {
            for pat in &a.pats {
                if !self.matches(pat, &subject)? {
                    continue;
                }
                // Si la guarda falla, se prueba la siguiente alternativa del mismo brazo.
                let chosen = match &a.guard {
                    Some(g) => self.int(g)? != 0,
                    None => true,
                };
                if chosen {
                    return self.expr(&a.body);
                }
            }
        }
        self.trap(TrapKind::MemoryFault)
    }

    fn subject(&self, ptr: Pointer, ty: &'p Ty) -> Subject<'p> {
        let head = match self.get(ptr, 1) {
            Some([w]) => *w,
            _ => Word::Empty,
        };
        Subject {
            head,
            ptr: Some(ptr),
            ty,
        }
    }

    fn matches(&mut self, pat: &TPat, s: &Subject<'p>) -> R<'p, bool> {
        Ok(match (pat, s.head) {
            (TPat::Wild, _) => true,
            (TPat::Bind(l), head) => {
                let v = match s.ptr {
                    Some(p) => self.copy(p, s.ty)?,
                    None => Value::One(head),
                };
                self.set_local(*l, v);
                true
            }
            (TPat::BindRef(l, _), _) => {
                if let Some(p) = s.ptr {
                    self.set_local(*l, Value::One(Word::Ref(p)));
                }
                true
            }
            (TPat::Range(lo, hi), Word::Int(v)) => {
                let v = if *s.ty == Ty::I32 {
                    v as i32 as i64
                } else {
                    v as i64
                };
                (*lo..=*hi).contains(&v)
            }
            (TPat::Variant(i, inner), Word::Int(tag)) => {
                if tag as usize != *i {
                    return Ok(false);
                }
                let Some(inner) = inner else { return Ok(true) };
                let payload = match s.ty {
                    Ty::Enum(id) => self.p.types.enums[*id].variants[*i].1.as_ref(),
                    _ => None,
                };
                let (Some(ptr), Some(ty)) = (s.ptr, payload) else {
                    return self.trap(TrapKind::MemoryFault);
                };
                self.matches(inner, &self.subject(ptr.plus(1), ty))?
            }
            _ => false,
        })
    }
}
