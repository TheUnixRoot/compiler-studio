//! Bajada del AST tipado a IR.
//!
//! Los escalares viven en registros virtuales, salvo que se tome su dirección. Structs, enums y
//! arrays viven en memoria: se construyen en su destino y se pasan a las funciones por puntero.

use crate::ast::BinOp;
use crate::devices::{PrintKind, TrapKind};
use crate::ir::*;
use crate::sema::is_literal;
use crate::tast::*;
use std::collections::HashMap;
use std::sync::Arc;

/// A partir de este tamaño, en palabras, copiar o rellenar usa un bucle.
const UNROLL: u32 = 8;

pub fn lower(p: &TProgram) -> Module {
    let mut cx = ModuleCx {
        p,
        globals: Vec::new(),
        global_ids: HashMap::new(),
        strs: Vec::new(),
        str_ids: HashMap::new(),
    };
    let fns = p.fns.iter().map(|f| FnCx::lower(&mut cx, f)).collect();
    Module {
        fns,
        main: p.main,
        globals: cx.globals,
        strs: cx.strs,
    }
}

struct ModuleCx<'p> {
    p: &'p TProgram,
    globals: Vec<Global>,
    global_ids: HashMap<ConstId, GlobalId>,
    strs: Vec<Arc<str>>,
    str_ids: HashMap<Arc<str>, StrId>,
}

impl ModuleCx<'_> {
    fn str_id(&mut self, s: &Arc<str>) -> StrId {
        if let Some(id) = self.str_ids.get(s) {
            return *id;
        }
        let id = self.strs.len();
        self.strs.push(s.clone());
        self.str_ids.insert(s.clone(), id);
        id
    }

    fn global(&mut self, c: ConstId) -> GlobalId {
        if let Some(id) = self.global_ids.get(&c) {
            return *id;
        }
        let p = self.p;
        let def = &p.consts[c];
        let mut words = Vec::new();
        self.flatten(&def.value, &def.ty, &mut words);
        let id = self.globals.len();
        self.globals.push(Global {
            name: def.name.clone(),
            line: def.span.line,
            words,
        });
        self.global_ids.insert(c, id);
        id
    }

    fn flatten(&mut self, v: &ConstVal, ty: &Ty, out: &mut Vec<Word>) {
        match v {
            ConstVal::Int(v) => out.push(Word::Int(*v)),
            ConstVal::Str(s) => {
                let id = self.str_id(s);
                out.push(Word::Str(id));
            }
            ConstVal::Agg(items) => {
                for (i, v) in items.iter().enumerate() {
                    let t = match ty {
                        Ty::Array(t, _) => t,
                        Ty::Struct(id) => &self.p.types.structs[*id].fields[i].1,
                        _ => ty,
                    };
                    self.flatten(v, t, out);
                }
            }
            ConstVal::Enum(tag, payload) => {
                out.push(Word::Int(*tag));
                if self.p.types.words(ty) > 1 {
                    out.push(Word::Int(*payload));
                }
            }
            ConstVal::Unit => {}
        }
    }
}

/// Dónde vive una variable.
#[derive(Clone, Copy)]
enum Home {
    Reg(Reg),
    Mem(Addr),
}

/// Dónde está un lugar ya evaluado.
#[derive(Clone, Copy)]
enum Loc {
    Reg(Reg),
    Mem(Addr),
    /// Constante escalar.
    Const(ConstId),
}

/// Qué hacer con el valor de una expresión.
#[derive(Clone, Copy)]
enum Dest {
    Discard,
    Reg(Reg),
    Mem(Addr),
}

struct LoopCx {
    exit: BlockId,
    next: BlockId,
    dest: Dest,
}

struct FnCx<'a, 'p> {
    cx: &'a mut ModuleCx<'p>,
    src: &'p TFn,
    f: Func,
    /// Bloque en construcción; `None` si el código es inalcanzable.
    cur: Option<BlockId>,
    reached: Vec<bool>,
    homes: Vec<Option<Home>>,
    loops: Vec<LoopCx>,
    /// Puntero al resultado, si la función devuelve un agregado.
    sret: Option<Reg>,
    line: u32,
    /// Instante actual y variables en memoria cuyo ámbito sigue abierto.
    clock: u64,
    open: Vec<SlotId>,
}

const ZERO: Operand = Operand::Imm(0);

fn condition(op: BinOp, signed: bool) -> Option<(Cond, bool)> {
    let (lt, ge) = if signed {
        (Cond::Lt, Cond::Ge)
    } else {
        (Cond::LtU, Cond::GeU)
    };
    Some(match op {
        BinOp::Eq => (Cond::Eq, false),
        BinOp::Ne => (Cond::Ne, false),
        BinOp::Lt => (lt, false),
        BinOp::Ge => (ge, false),
        BinOp::Gt => (lt, true),
        BinOp::Le => (ge, true),
        _ => return None,
    })
}

fn arith(op: BinOp, signed: bool) -> Op {
    match op {
        BinOp::Add => Op::Add,
        BinOp::Sub => Op::Sub,
        BinOp::Mul => Op::Mul,
        BinOp::Div if signed => Op::Div,
        BinOp::Div => Op::DivU,
        BinOp::Rem if signed => Op::Rem,
        BinOp::Rem => Op::RemU,
        BinOp::And => Op::And,
        BinOp::Or => Op::Or,
        BinOp::Xor => Op::Xor,
        BinOp::Shl => Op::Shl,
        BinOp::Shr if signed => Op::Sar,
        BinOp::Shr => Op::Shr,
        _ => Op::Set(condition(op, signed).map_or(Cond::Eq, |c| c.0)),
    }
}

/// ¿Puede evaluarse `e` sin modificar ninguna variable?
fn is_simple(e: &TExpr) -> bool {
    match &e.kind {
        TExprKind::Int(_) | TExprKind::Str(_) | TExprKind::Unit => true,
        TExprKind::Read(p) | TExprKind::Len(p, _) | TExprKind::Ref(_, p) => simple_place(p),
        TExprKind::Unary(_, a) | TExprKind::Cast(a) | TExprKind::Repeat(a, _) => is_simple(a),
        TExprKind::Binary(_, a, b) | TExprKind::And(a, b) | TExprKind::Or(a, b) => {
            is_simple(a) && is_simple(b)
        }
        TExprKind::Array(v) => v.iter().all(is_simple),
        TExprKind::Struct(_, v) => v.iter().all(|(_, e)| is_simple(e)),
        TExprKind::Enum(_, _, v) => v.iter().all(|e| is_simple(e)),
        // Una función solo puede cambiar variables cuya dirección se haya tomado, y esas no
        // se guardan en registros.
        TExprKind::Call(_, v) | TExprKind::Intrinsic(_, v) => v.iter().all(is_simple),
        _ => false,
    }
}

fn simple_place(p: &Place) -> bool {
    let index = |p: &Proj| match &p.kind {
        ProjKind::Index(i, _) => is_simple(i),
        _ => true,
    };
    let root = match &p.root {
        Root::Temp(_, e) => is_simple(e),
        _ => true,
    };
    root && p.proj.iter().all(index)
}

/// ¿Puede escribir en memoria calcular dónde está `p`?
fn place_writes(p: &Place) -> bool {
    let index = |p: &Proj| matches!(&p.kind, ProjKind::Index(i, _) if writes_memory(i));
    matches!(&p.root, Root::Temp(_, e) if writes_memory(e)) || p.proj.iter().any(index)
}

/// ¿Puede `e` escribir en memoria?
fn writes_memory(e: &TExpr) -> bool {
    match &e.kind {
        TExprKind::Int(_) | TExprKind::Str(_) | TExprKind::Unit => false,
        TExprKind::Read(p) | TExprKind::Len(p, _) | TExprKind::Ref(_, p) => place_writes(p),
        TExprKind::Unary(_, a) | TExprKind::Cast(a) => writes_memory(a),
        TExprKind::Binary(_, a, b) | TExprKind::And(a, b) | TExprKind::Or(a, b) => {
            writes_memory(a) || writes_memory(b)
        }
        _ => true,
    }
}

/// ¿Hay algún valor que encaje en los dos patrones?
fn overlap(a: &TPat, b: &TPat) -> bool {
    match (a, b) {
        (TPat::Range(a, b), TPat::Range(c, d)) => a <= d && c <= b,
        (TPat::Variant(i, a), TPat::Variant(j, b)) => {
            let inner = a.as_ref().zip(b.as_ref());
            i == j && inner.is_none_or(|(a, b)| overlap(a, b))
        }
        _ => true,
    }
}

/// ¿Hay que volver a evaluar la guarda con otra alternativa del mismo brazo? Solo se nota si tiene
/// efectos.
fn retries_guard(arm: &TArm) -> bool {
    let repeated = |(k, p): (usize, &TPat)| arm.pats[k + 1..].iter().any(|q| overlap(p, q));
    arm.guard.as_ref().is_some_and(writes_memory) && arm.pats.iter().enumerate().any(repeated)
}

/// Temporal al que apunta `e`, si es una referencia compartida a un literal.
fn shared_literal(e: &TExpr) -> Option<LocalId> {
    match &e.kind {
        TExprKind::Ref(false, p) => match &p.root {
            Root::Temp(l, v) if is_literal(v) => Some(*l),
            _ => None,
        },
        _ => None,
    }
}

impl<'a, 'p> FnCx<'a, 'p> {
    fn lower(cx: &'a mut ModuleCx<'p>, src: &'p TFn) -> Func {
        let sret = src.ret.is_aggregate();
        let mut c = FnCx {
            cx,
            src,
            f: Func {
                name: src.name.clone(),
                params: Vec::new(),
                returns: src.ret.is_scalar(),
                regs: Vec::new(),
                slots: Vec::new(),
                blocks: Vec::new(),
                line: src.span.line,
            },
            cur: None,
            reached: Vec::new(),
            homes: vec![None; src.locals.len()],
            loops: Vec::new(),
            sret: None,
            line: src.span.line,
            clock: 0,
            open: Vec::new(),
        };
        let entry = c.block();
        c.reached[entry] = true;
        c.cur = Some(entry);
        if sret {
            let r = c.f.named_reg("ret".into());
            c.f.params.push(r);
            c.sret = Some(r);
        }
        for &p in &src.params {
            let info = &src.locals[p];
            if c.words(&info.ty) == 0 {
                continue;
            }
            let r = c.f.named_reg(info.name.clone());
            c.f.params.push(r);
            if info.ty.is_aggregate() {
                c.homes[p] = Some(Home::Mem(Addr::new(Base::Reg(r), 0)));
            } else if info.addr_taken {
                let home = c.home(p);
                c.write_home(home, Operand::Reg(r));
            } else {
                c.homes[p] = Some(Home::Reg(r));
            }
        }
        let dest = if let Some(r) = c.sret {
            Dest::Mem(Addr::new(Base::Reg(r), 0))
        } else if c.f.returns {
            Dest::Reg(c.f.new_reg())
        } else {
            Dest::Discard
        };
        c.tblock(&src.body, dest);
        c.line = src.body.tail.as_ref().map_or(c.line, |t| t.span.line);
        let v = match dest {
            Dest::Reg(r) => Some(Operand::Reg(r)),
            _ => None,
        };
        c.end(Term::Ret(v));
        let end = c.tick();
        for s in c.f.slots.iter_mut().filter(|s| s.life.1 == 0) {
            s.life.1 = end;
        }
        c.f
    }

    // --- Construcción --------------------------------------------------------

    fn block(&mut self) -> BlockId {
        self.f.blocks.push(Block {
            insts: Vec::new(),
            term: Term::Ret(None),
            term_line: 0,
        });
        self.reached.push(false);
        self.f.blocks.len() - 1
    }

    fn emit(&mut self, inst: Inst) {
        if let Some(b) = self.cur {
            self.f.blocks[b].insts.push(Instr {
                inst,
                line: self.line,
            });
        }
    }

    fn end(&mut self, term: Term) {
        let Some(b) = self.cur.take() else { return };
        for s in term.succs() {
            self.reached[s] = true;
        }
        self.f.blocks[b].term = term;
        self.f.blocks[b].term_line = self.line;
    }

    fn jump(&mut self, b: BlockId) {
        self.end(Term::Jump(b));
    }

    /// Sigue en `b`, o en ningún sitio si nadie salta allí.
    fn start(&mut self, b: BlockId) {
        self.cur = Some(b).filter(|b| self.reached[*b]);
    }

    fn branch(&mut self, cond: Cond, a: Operand, b: Operand, then: BlockId, els: BlockId) {
        self.end(Term::Br {
            cond,
            a,
            b,
            then,
            els,
        });
    }

    fn bin(&mut self, op: Op, a: Operand, b: Operand) -> Operand {
        let dst = self.f.new_reg();
        self.emit(Inst::Bin { op, dst, a, b });
        Operand::Reg(dst)
    }

    fn load(&mut self, addr: Addr) -> Operand {
        let dst = self.f.new_reg();
        self.emit(Inst::Load { dst, addr });
        Operand::Reg(dst)
    }

    fn words(&self, t: &Ty) -> u32 {
        self.cx.p.types.words(t)
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Variable en memoria que vive hasta el final del ámbito actual.
    fn slot(&mut self, name: Arc<str>, words: u32) -> Addr {
        let life = (self.tick(), 0);
        self.f.slots.push(Slot { name, words, life });
        self.open.push(self.f.slots.len() - 1);
        Addr::new(Base::Slot(self.f.slots.len() - 1), 0)
    }

    /// Acaba el ámbito de las variables abiertas a partir de la número `from`.
    fn close(&mut self, from: usize) {
        let now = self.tick();
        for s in self.open.drain(from..) {
            self.f.slots[s].life.1 = now;
        }
    }

    fn scoped(&mut self, body: impl FnOnce(&mut Self)) {
        let from = self.open.len();
        body(self);
        self.close(from);
    }

    fn home(&mut self, l: LocalId) -> Home {
        if let Some(h) = self.homes[l] {
            return h;
        }
        let info = &self.src.locals[l];
        let h = if info.ty.is_aggregate() || info.addr_taken {
            let words = self.words(&info.ty);
            Home::Mem(self.slot(info.name.clone(), words))
        } else {
            Home::Reg(self.f.named_reg(info.name.clone()))
        };
        self.homes[l] = Some(h);
        h
    }

    /// El temporal de `&literal` vive toda la función: `sema` deja que la referencia acabe en
    /// cualquier variable, también en una de fuera de un bucle.
    fn keep_literal(&mut self, l: LocalId) {
        // Un argumento ya tiene su sitio; ver `call`.
        if self.homes[l].is_some() {
            return;
        }
        if let Home::Mem(Addr {
            base: Base::Slot(s),
            ..
        }) = self.home(l)
        {
            self.open.pop();
            self.f.slots[s].life = (0, 0);
        }
    }

    fn write_home(&mut self, h: Home, src: Operand) {
        match h {
            Home::Reg(dst) => self.emit(Inst::Copy { dst, src }),
            Home::Mem(addr) => self.emit(Inst::Store { addr, src }),
        }
    }

    fn put(&mut self, dest: Dest, src: Operand) {
        match dest {
            Dest::Discard => {}
            Dest::Reg(dst) => self.emit(Inst::Copy { dst, src }),
            Dest::Mem(addr) => self.emit(Inst::Store { addr, src }),
        }
    }

    fn lea(&mut self, addr: Addr) -> Operand {
        if let Addr {
            base: Base::Reg(r),
            off: 0,
        } = addr
        {
            return Operand::Reg(r);
        }
        let dst = self.f.new_reg();
        self.emit(Inst::Lea { dst, addr });
        Operand::Reg(dst)
    }

    /// `addr + i`, con `i` en bytes.
    fn offset(&mut self, addr: Addr, i: Operand) -> Addr {
        let base = self.lea(Addr { off: 0, ..addr });
        match self.bin(Op::Add, base, i) {
            Operand::Reg(r) => Addr::new(Base::Reg(r), addr.off),
            Operand::Imm(_) => addr,
        }
    }

    /// Ejecuta `body(i)` para cada palabra `i` (en bytes) de `from..to`.
    fn each_word(&mut self, from: u32, to: u32, body: impl Fn(&mut Self, Operand)) {
        let i = self.f.new_reg();
        let (head, done) = (self.block(), self.block());
        self.emit(Inst::Copy {
            dst: i,
            src: Operand::Imm(from * 4),
        });
        self.jump(head);
        self.start(head);
        body(self, Operand::Reg(i));
        self.emit(Inst::Bin {
            op: Op::Add,
            dst: i,
            a: Operand::Reg(i),
            b: Operand::Imm(4),
        });
        self.branch(Cond::Lt, Operand::Reg(i), Operand::Imm(to * 4), head, done);
        self.start(done);
    }

    fn copy_words(&mut self, to: Addr, from: Addr, words: u32) {
        if words > UNROLL {
            return self.each_word(0, words, |c, i| {
                let (from, to) = (c.offset(from, i), c.offset(to, i));
                let src = c.load(from);
                c.emit(Inst::Store { addr: to, src });
            });
        }
        for i in 0..words {
            let src = self.load(from.plus(4 * i));
            self.emit(Inst::Store {
                addr: to.plus(4 * i),
                src,
            });
        }
    }

    // --- Lugares -------------------------------------------------------------

    fn place(&mut self, p: &'p Place) -> Loc {
        let mut loc = match &p.root {
            Root::Local(l) => match self.home(*l) {
                Home::Reg(r) => {
                    // Un índice podría reasignar la referencia que se está siguiendo.
                    if !p.proj.is_empty() && !simple_place(p) {
                        Loc::Reg(self.hold(Operand::Reg(r)))
                    } else {
                        Loc::Reg(r)
                    }
                }
                Home::Mem(a) => Loc::Mem(a),
            },
            Root::Const(c) if self.cx.p.consts[*c].ty.is_aggregate() => {
                Loc::Mem(Addr::new(Base::Global(self.cx.global(*c)), 0))
            }
            Root::Const(c) => Loc::Const(*c),
            Root::Temp(l, e) => {
                let home = self.home(*l);
                self.expr(e, Self::home_dest(home));
                match home {
                    Home::Reg(r) => Loc::Reg(r),
                    Home::Mem(a) => Loc::Mem(a),
                }
            }
        };
        let mut ty = match &p.root {
            Root::Local(l) | Root::Temp(l, _) => &self.src.locals[*l].ty,
            Root::Const(c) => &self.cx.p.consts[*c].ty,
        };
        for proj in &p.proj {
            match (&proj.kind, ty) {
                (ProjKind::Deref(_), _) => {
                    let ptr = match self.read_loc(loc) {
                        Operand::Reg(r) => r,
                        v => self.hold(v),
                    };
                    loc = Loc::Mem(Addr::new(Base::Reg(ptr), 0));
                }
                (ProjKind::Field(i), Ty::Struct(id)) => {
                    let types = &self.cx.p.types;
                    let off = types.structs[*id].offset(*i, types);
                    if let Loc::Mem(a) = loc {
                        loc = Loc::Mem(a.plus(4 * off));
                    }
                }
                (ProjKind::Index(e, len), _) => {
                    let i = self.scalar(e);
                    self.line = e.span.line;
                    let size = 4 * self.words(&proj.ty);
                    let Loc::Mem(a) = loc else { continue };
                    match i {
                        Operand::Imm(v) if v < *len => loc = Loc::Mem(a.plus(v * size)),
                        _ => {
                            self.emit(Inst::Bounds { idx: i, len: *len });
                            let off = if size.is_power_of_two() {
                                self.bin(Op::Shl, i, Operand::Imm(size.trailing_zeros()))
                            } else {
                                self.bin(Op::Mul, i, Operand::Imm(size))
                            };
                            loc = Loc::Mem(self.offset(a, off));
                        }
                    }
                }
                _ => {}
            }
            ty = &proj.ty;
        }
        loc
    }

    fn home_dest(h: Home) -> Dest {
        match h {
            Home::Reg(r) => Dest::Reg(r),
            Home::Mem(a) => Dest::Mem(a),
        }
    }

    fn read_loc(&mut self, loc: Loc) -> Operand {
        match loc {
            Loc::Reg(r) => Operand::Reg(r),
            Loc::Mem(a) => self.load(a),
            Loc::Const(c) => match &self.cx.p.consts[c].value {
                ConstVal::Int(v) => Operand::Imm(*v),
                ConstVal::Str(s) => {
                    let id = self.cx.str_id(s);
                    let dst = self.f.new_reg();
                    self.emit(Inst::Str { dst, id });
                    Operand::Reg(dst)
                }
                _ => ZERO,
            },
        }
    }

    fn address(&mut self, loc: Loc) -> Addr {
        match loc {
            Loc::Mem(a) => a,
            Loc::Const(c) => Addr::new(Base::Global(self.cx.global(c)), 0),
            Loc::Reg(r) => {
                // `sema` marca toda variable prestada, así que no debería ocurrir.
                let a = self.slot("".into(), 1);
                self.emit(Inst::Store {
                    addr: a,
                    src: Operand::Reg(r),
                });
                a
            }
        }
    }

    /// Copia `v` a un registro propio, a salvo de asignaciones posteriores.
    fn hold(&mut self, v: Operand) -> Reg {
        let dst = self.f.new_reg();
        self.emit(Inst::Copy { dst, src: v });
        dst
    }

    // --- Expresiones ---------------------------------------------------------

    /// Evalúa un escalar que se usará después de evaluar `later`.
    fn scalar_before(&mut self, e: &'p TExpr, later: &[&TExpr]) -> Operand {
        let v = self.scalar(e);
        match v {
            Operand::Reg(_) if !later.iter().all(|e| is_simple(e)) => Operand::Reg(self.hold(v)),
            v => v,
        }
    }

    fn scalar(&mut self, e: &'p TExpr) -> Operand {
        self.line = e.span.line;
        match &e.kind {
            TExprKind::Int(v) => Operand::Imm(*v),
            TExprKind::Read(p) => {
                let loc = self.place(p);
                self.read_loc(loc)
            }
            TExprKind::Unary(op, a) => {
                let v = self.scalar(a);
                self.line = e.span.line;
                match (op, v) {
                    (TUnOp::Neg, Operand::Imm(v)) => Operand::Imm(v.wrapping_neg()),
                    (TUnOp::Neg, v) => self.bin(Op::Sub, ZERO, v),
                    (TUnOp::BitNot, v) => self.bin(Op::Xor, v, Operand::Imm(u32::MAX)),
                    (TUnOp::BoolNot, v) => self.bin(Op::Xor, v, Operand::Imm(1)),
                }
            }
            TExprKind::Binary(op, a, b) => {
                let signed = a.ty != Ty::U32;
                let x = self.scalar_before(a, &[b]);
                let y = self.scalar(b);
                self.line = e.span.line;
                self.arith(*op, signed, x, y)
            }
            TExprKind::Cast(a) if a.ty.is_aggregate() => {
                let loc = match &a.kind {
                    TExprKind::Read(p) => self.place(p),
                    _ => {
                        let words = self.words(&a.ty);
                        let tmp = self.slot("".into(), words);
                        self.expr(a, Dest::Mem(tmp));
                        Loc::Mem(tmp)
                    }
                };
                self.read_loc(loc)
            }
            TExprKind::Cast(a) => self.scalar(a),
            TExprKind::Len(p, n) => {
                let effects = |p: &Proj| matches!(p.kind, ProjKind::Index(..));
                if matches!(p.root, Root::Temp(..)) || p.proj.iter().any(effects) {
                    self.place(p);
                }
                Operand::Imm(*n)
            }
            _ => {
                let r = self.f.new_reg();
                self.expr(e, Dest::Reg(r));
                Operand::Reg(r)
            }
        }
    }

    fn arith(&mut self, op: BinOp, signed: bool, mut a: Operand, mut b: Operand) -> Operand {
        if matches!(op, BinOp::Div | BinOp::Rem) && b.imm().is_none_or(|v| v == 0) {
            self.emit(Inst::NonZero { src: b });
        }
        if let Some((_, true)) = condition(op, signed) {
            std::mem::swap(&mut a, &mut b);
        }
        self.bin(arith(op, signed), a, b)
    }

    /// Salta a `then` o a `els` según el valor de `e`.
    fn cond(&mut self, e: &'p TExpr, then: BlockId, els: BlockId) {
        self.line = e.span.line;
        match &e.kind {
            TExprKind::Int(v) => self.jump(if *v != 0 { then } else { els }),
            TExprKind::Unary(TUnOp::BoolNot, a) => self.cond(a, els, then),
            TExprKind::And(a, b) => {
                let mid = self.block();
                self.cond(a, mid, els);
                self.start(mid);
                self.cond(b, then, els);
            }
            TExprKind::Or(a, b) => {
                let mid = self.block();
                self.cond(a, then, mid);
                self.start(mid);
                self.cond(b, then, els);
            }
            TExprKind::Binary(op, a, b) if condition(*op, true).is_some() => {
                let signed = a.ty != Ty::U32;
                let mut x = self.scalar_before(a, &[b]);
                let mut y = self.scalar(b);
                self.line = e.span.line;
                let (cond, swap) = condition(*op, signed).unwrap_or((Cond::Eq, false));
                if swap {
                    std::mem::swap(&mut x, &mut y);
                }
                self.branch(cond, x, y, then, els);
            }
            _ => {
                let v = self.scalar(e);
                self.branch(Cond::Ne, v, ZERO, then, els);
            }
        }
    }

    fn tblock(&mut self, b: &'p TBlock, dest: Dest) {
        self.scoped(|c| {
            for s in &b.stmts {
                match s {
                    TStmt::Let(l, e) => c.init(*l, e),
                    TStmt::Expr(e) => c.scoped(|c| c.expr(e, Dest::Discard)),
                }
            }
            if let Some(e) = &b.tail {
                c.expr(e, dest);
            }
        });
    }

    fn init(&mut self, l: LocalId, e: &'p TExpr) {
        if self.words(&self.src.locals[l].ty) == 0 {
            return self.expr(e, Dest::Discard);
        }
        let h = Self::home_dest(self.home(l));
        match &e.kind {
            // `let r = &valor;` alarga la vida del temporal hasta el final del bloque.
            TExprKind::Ref(..) => self.expr(e, h),
            _ => self.scoped(|c| c.expr(e, h)),
        }
    }

    /// Evalúa `e` y deja su valor en `dest`. Escribir el destino es siempre lo último que hace con
    /// los escalares; los agregados se construyen por partes.
    fn expr(&mut self, e: &'p TExpr, dest: Dest) {
        self.line = e.span.line;
        match &e.kind {
            TExprKind::Unit => {}
            TExprKind::Discard(p) => {
                self.place(p);
            }
            TExprKind::Read(p) if !e.ty.is_scalar() => {
                let loc = self.place(p);
                if let (Loc::Mem(from), Dest::Mem(to)) = (loc, dest) {
                    let words = self.words(&e.ty);
                    self.copy_words(to, from, words);
                }
            }
            TExprKind::Int(_)
            | TExprKind::Read(_)
            | TExprKind::Unary(..)
            | TExprKind::Binary(..)
            | TExprKind::Cast(_)
            | TExprKind::Len(..) => {
                let v = self.scalar(e);
                self.put(dest, v);
            }
            TExprKind::Str(s) => {
                let id = self.cx.str_id(s);
                let dst = self.f.new_reg();
                self.emit(Inst::Str { dst, id });
                self.put(dest, Operand::Reg(dst));
            }
            TExprKind::And(..) | TExprKind::Or(..) => {
                let (t, f, end) = (self.block(), self.block(), self.block());
                self.cond(e, t, f);
                for (b, v) in [(t, 1), (f, 0)] {
                    self.start(b);
                    self.put(dest, Operand::Imm(v));
                    self.jump(end);
                }
                self.start(end);
            }
            TExprKind::Assign(p, v) => self.scoped(|c| c.assign(p, v)),
            TExprKind::AssignOp(op, p, v) => {
                let mut y = self.scalar(v);
                if y.reg().is_some() && !simple_place(p) {
                    y = Operand::Reg(self.hold(y));
                }
                let loc = self.place(p);
                self.line = e.span.line;
                let x = self.read_loc(loc);
                let r = self.arith(*op, p.ty != Ty::U32, x, y);
                self.write_loc(loc, r);
            }
            TExprKind::Call(f, args) => self.scoped(|c| c.call(e, *f, args, dest)),
            TExprKind::Intrinsic(i, args) => {
                let mut ops = Vec::new();
                for (n, a) in args.iter().enumerate() {
                    let later: Vec<&TExpr> = args[n + 1..].iter().collect();
                    ops.push(self.scalar_before(a, &later));
                }
                self.line = e.span.line;
                self.intrinsic(*i, &ops, dest);
            }
            TExprKind::Array(items) => {
                let size = match &e.ty {
                    Ty::Array(t, _) => 4 * self.words(t),
                    _ => 0,
                };
                for (i, v) in items.iter().enumerate() {
                    self.expr(v, Self::part(dest, i as u32 * size));
                }
            }
            TExprKind::Repeat(v, n) => self.repeat(v, *n, dest),
            TExprKind::Struct(id, fields) => {
                let types = &self.cx.p.types;
                for (i, v) in fields {
                    let off = types.structs[*id].offset(*i, types);
                    self.expr(v, Self::part(dest, 4 * off));
                }
            }
            TExprKind::Enum(id, tag, payload) => {
                let has_payload = self.cx.p.types.enums[*id].has_payload();
                let v = match payload {
                    Some(p) => self.scalar(p),
                    None => ZERO,
                };
                self.line = e.span.line;
                self.put(dest, Operand::Imm(*tag as u32));
                if has_payload {
                    self.put(Self::part(dest, 4), v);
                }
            }
            TExprKind::Ref(_, p) => {
                if let Some(l) = shared_literal(e) {
                    self.keep_literal(l);
                }
                let loc = self.place(p);
                let a = self.address(loc);
                let v = self.lea(a);
                self.put(dest, v);
            }
            TExprKind::If(c, t, f) => {
                let (then, end) = (self.block(), self.block());
                let els = if f.is_some() { self.block() } else { end };
                self.cond(c, then, els);
                self.start(then);
                self.tblock(t, dest);
                self.jump(end);
                if let Some(f) = f {
                    self.start(els);
                    self.expr(f, dest);
                    self.jump(end);
                }
                self.start(end);
            }
            TExprKind::While(c, b) => {
                let (head, body, exit) = (self.block(), self.block(), self.block());
                self.jump(head);
                self.start(head);
                self.cond(c, body, exit);
                self.start(body);
                self.body(b, exit, head, Dest::Discard);
                self.jump(head);
                self.start(exit);
            }
            TExprKind::Loop(b) => {
                let (head, exit) = (self.block(), self.block());
                self.jump(head);
                self.start(head);
                self.body(b, exit, head, dest);
                self.jump(head);
                self.start(exit);
            }
            TExprKind::For {
                var,
                lo,
                hi,
                inclusive,
                body,
            } => self.for_loop(*var, lo, hi, *inclusive, body),
            TExprKind::Match(s, arms) => self.match_expr(s, arms, dest),
            TExprKind::Block(b) => self.tblock(b, dest),
            TExprKind::Break(v) => {
                let Some(l) = self.loops.last() else { return };
                let (exit, dest) = (l.exit, l.dest);
                if let Some(v) = v {
                    self.expr(v, dest);
                }
                self.jump(exit);
            }
            TExprKind::Continue => {
                if let Some(l) = self.loops.last() {
                    let next = l.next;
                    self.jump(next);
                }
            }
            TExprKind::Return(v) => {
                let r = match (v, self.sret) {
                    (Some(v), Some(r)) => {
                        self.expr(v, Dest::Mem(Addr::new(Base::Reg(r), 0)));
                        None
                    }
                    (Some(v), None) if self.f.returns => Some(self.scalar(v)),
                    (Some(v), None) => {
                        self.expr(v, Dest::Discard);
                        None
                    }
                    (None, _) => None,
                };
                self.line = e.span.line;
                self.end(Term::Ret(r));
            }
        }
    }

    fn part(dest: Dest, off: u32) -> Dest {
        match dest {
            Dest::Mem(a) => Dest::Mem(a.plus(off)),
            // Los agregados descartados se evalúan solo por sus efectos.
            _ => Dest::Discard,
        }
    }

    fn write_loc(&mut self, loc: Loc, src: Operand) {
        match loc {
            Loc::Reg(dst) => self.emit(Inst::Copy { dst, src }),
            Loc::Mem(addr) => self.emit(Inst::Store { addr, src }),
            Loc::Const(_) => {}
        }
    }

    fn assign(&mut self, p: &'p Place, v: &'p TExpr) {
        let words = self.words(&p.ty);
        let line = v.span.line;
        if p.ty.is_aggregate() {
            let from = match &v.kind {
                // Basta la dirección si el valor no puede cambiar mientras se calcula el destino.
                TExprKind::Read(src)
                    if simple_place(p)
                        && (matches!(src.root, Root::Const(_)) || !place_writes(p)) =>
                {
                    self.place(src)
                }
                _ => {
                    let tmp = self.slot("".into(), words);
                    self.expr(v, Dest::Mem(tmp));
                    Loc::Mem(tmp)
                }
            };
            let to = self.place(p);
            self.line = line;
            if let (Loc::Mem(from), Loc::Mem(to)) = (from, to) {
                self.copy_words(to, from, words);
            }
        } else if words == 0 {
            self.expr(v, Dest::Discard);
        } else if let (Root::Local(l), true) = (&p.root, p.proj.is_empty()) {
            self.init(*l, v);
        } else {
            let mut x = self.scalar(v);
            if x.reg().is_some() && !simple_place(p) {
                x = Operand::Reg(self.hold(x));
            }
            let loc = self.place(p);
            self.line = line;
            self.write_loc(loc, x);
        }
    }

    fn call(&mut self, e: &'p TExpr, f: FnId, args: &'p [TExpr], dest: Dest) {
        let mut ops = Vec::new();
        if e.ty.is_aggregate() {
            let to = match dest {
                Dest::Mem(a) => a,
                _ => {
                    let words = self.words(&e.ty);
                    self.slot("".into(), words)
                }
            };
            let to = self.lea(to);
            ops.push(to);
        }
        for (i, a) in args.iter().enumerate() {
            let later = &args[i + 1..];
            let words = self.words(&a.ty);
            if words == 0 {
                self.expr(a, Dest::Discard);
            } else if a.ty.is_aggregate() {
                // Basta un puntero al original si se mueve y nadie lo cambia entretanto.
                let from = match &a.kind {
                    TExprKind::Read(p)
                        if !self.cx.p.types.is_copy(&a.ty)
                            && !matches!(p.root, Root::Const(_))
                            && !later.iter().any(writes_memory) =>
                    {
                        self.place(p)
                    }
                    _ => {
                        let tmp = self.slot("".into(), words);
                        self.expr(a, Dest::Mem(tmp));
                        Loc::Mem(tmp)
                    }
                };
                let addr = self.address(from);
                let v = self.lea(addr);
                ops.push(v);
            } else {
                // Nadie puede guardar la referencia: muere al volver la llamada.
                if let Some(l) = shared_literal(a) {
                    self.home(l);
                }
                let later: Vec<&TExpr> = later.iter().collect();
                let v = self.scalar_before(a, &later);
                ops.push(v);
            }
        }
        self.line = e.span.line;
        let dst = if e.ty.is_scalar() {
            Some(self.f.new_reg())
        } else {
            None
        };
        let at = self.tick();
        self.emit(Inst::Call {
            dst,
            f,
            args: ops,
            at,
        });
        if let Some(r) = dst {
            self.put(dest, Operand::Reg(r));
        }
        if e.ty == Ty::Never {
            self.end(Term::Ret(None));
        }
    }

    fn intrinsic(&mut self, i: Intrinsic, ops: &[Operand], dest: Dest) {
        let op = |n: usize| ops.get(n).copied().unwrap_or(ZERO);
        let print = |kind| Inst::Print { kind, src: op(0) };
        let inst = match i {
            Intrinsic::PrintI32 => print(PrintKind::Int),
            Intrinsic::PrintHex => print(PrintKind::Hex),
            Intrinsic::PrintChar => print(PrintKind::Char),
            Intrinsic::PrintStr => Inst::PrintStr { src: op(0) },
            Intrinsic::MmioWrite => Inst::MmioWrite {
                addr: op(0),
                src: op(1),
            },
            Intrinsic::MmioRead => {
                let dst = self.f.new_reg();
                self.emit(Inst::MmioRead { dst, addr: op(0) });
                return self.put(dest, Operand::Reg(dst));
            }
        };
        self.emit(inst);
    }

    fn repeat(&mut self, v: &'p TExpr, n: u32, dest: Dest) {
        let elem = self.words(&v.ty);
        let total = elem * n;
        let Dest::Mem(to) = dest else {
            return self.expr(v, Dest::Discard);
        };
        if total == 0 {
            return self.expr(v, Dest::Discard);
        }
        if !v.ty.is_aggregate() {
            let src = self.scalar(v);
            if total <= UNROLL {
                for i in 0..n {
                    self.emit(Inst::Store {
                        addr: to.plus(4 * i),
                        src,
                    });
                }
            } else {
                self.each_word(0, total, |c, i| {
                    let addr = c.offset(to, i);
                    c.emit(Inst::Store { addr, src });
                });
            }
            return;
        }
        // Se construye el primero y se copia hacia delante.
        self.expr(v, Dest::Mem(to));
        if total <= UNROLL {
            for i in 1..n {
                self.copy_words(to.plus(4 * i * elem), to, elem);
            }
        } else if total > elem {
            self.each_word(0, total - elem, |c, i| {
                let from = c.offset(to, i);
                let src = c.load(from);
                c.emit(Inst::Store {
                    addr: from.plus(4 * elem),
                    src,
                });
            });
        }
    }

    // --- Bucles y `match` ----------------------------------------------------

    fn body(&mut self, b: &'p TBlock, exit: BlockId, next: BlockId, dest: Dest) {
        self.loops.push(LoopCx { exit, next, dest });
        self.tblock(b, Dest::Discard);
        self.loops.pop();
    }

    fn for_loop(
        &mut self,
        var: LocalId,
        lo: &'p TExpr,
        hi: &'p TExpr,
        inclusive: bool,
        body: &'p TBlock,
    ) {
        let line = lo.span.line;
        let signed = lo.ty != Ty::U32;
        let from = self.scalar_before(lo, &[hi]);
        let to = match self.scalar(hi) {
            Operand::Reg(r) => Operand::Reg(self.hold(Operand::Reg(r))),
            v => v,
        };
        self.line = line;
        // Si el cuerpo toma la dirección de la variable, el contador va aparte.
        let home = self.home(var);
        let i = match home {
            Home::Reg(r) => r,
            Home::Mem(_) => self.f.new_reg(),
        };
        self.emit(Inst::Copy { dst: i, src: from });
        let (head, start, next, exit) = (self.block(), self.block(), self.block(), self.block());
        self.jump(head);
        self.start(head);
        let i = Operand::Reg(i);
        let (lt, ge) = if signed {
            (Cond::Lt, Cond::Ge)
        } else {
            (Cond::LtU, Cond::GeU)
        };
        if inclusive {
            self.branch(ge, to, i, start, exit);
        } else {
            self.branch(lt, i, to, start, exit);
        }
        self.start(start);
        if let Home::Mem(addr) = home {
            self.emit(Inst::Store { addr, src: i });
        }
        self.body(body, exit, next, Dest::Discard);
        self.jump(next);
        self.start(next);
        self.line = line;
        if inclusive {
            // Sin esto, `..=i32::MAX` no terminaría.
            let more = self.block();
            self.branch(Cond::Eq, i, to, exit, more);
            self.start(more);
        }
        if let Operand::Reg(dst) = i {
            self.emit(Inst::Bin {
                op: Op::Add,
                dst,
                a: i,
                b: Operand::Imm(1),
            });
        }
        self.jump(head);
        self.start(exit);
    }

    fn match_expr(&mut self, s: &'p Scrutinee, arms: &'p [TArm], dest: Dest) {
        let line = self.line;
        // El valor se guarda aparte: los brazos pueden modificar la variable.
        let subject = match s {
            Scrutinee::Value(e) => {
                let v = match self.scalar(e) {
                    Operand::Reg(r) => Operand::Reg(self.hold(Operand::Reg(r))),
                    v => v,
                };
                Subject {
                    value: v,
                    addr: None,
                    ty: &e.ty,
                }
            }
            Scrutinee::Place(p, _) => {
                let loc = self.place(p);
                let addr = self.address(loc);
                self.line = line;
                Subject {
                    value: self.load(addr),
                    addr: Some(addr),
                    ty: &p.ty,
                }
            }
        };
        let end = self.block();
        for (n, arm) in arms.iter().enumerate() {
            // `sema` garantiza que alguno encaja: el último no necesita comprobarse.
            let last = n + 1 == arms.len();
            let next = self.block();
            let count = arm.pats.len();
            let hit = self.block();
            // Para seguir tras una guarda que falla hay que saber por qué alternativa se llegó.
            let retry = retries_guard(arm);
            let which = retry.then(|| self.f.new_reg());
            let mut misses = Vec::new();
            for (k, pat) in arm.pats.iter().enumerate() {
                let miss = if k + 1 == count { next } else { self.block() };
                self.line = arm.body.span.line;
                let here = if retry { self.block() } else { hit };
                if last && k + 1 == count {
                    self.jump(here);
                } else {
                    self.test(pat, &subject, here, miss);
                }
                if let Some(dst) = which {
                    self.start(here);
                    let src = Operand::Imm(k as u32);
                    self.emit(Inst::Copy { dst, src });
                    self.jump(hit);
                    self.reached[miss] |= k + 1 < count;
                }
                misses.push(miss);
                self.start(miss);
            }
            self.start(hit);
            // `sema` no admite variables cuando hay varias alternativas.
            if let [pat] = &arm.pats[..] {
                self.bind(pat, &subject);
            }
            let miss = if retry { self.block() } else { next };
            self.arm(arm, miss, end, dest);
            if let Some(which) = which {
                self.start(miss);
                for (k, miss) in misses[..count - 1].iter().enumerate() {
                    let other = self.block();
                    let k = Operand::Imm(k as u32);
                    self.branch(Cond::Eq, Operand::Reg(which), k, *miss, other);
                    self.start(other);
                }
                self.jump(next);
            }
            self.start(next);
        }
        self.end(Term::Trap(TrapKind::MemoryFault));
        self.start(end);
    }

    fn arm(&mut self, arm: &'p TArm, miss: BlockId, end: BlockId, dest: Dest) {
        if let Some(g) = &arm.guard {
            let ok = self.block();
            self.cond(g, ok, miss);
            self.start(ok);
        }
        self.expr(&arm.body, dest);
        self.jump(end);
    }

    fn payload(&mut self, s: &Subject<'p>, variant: usize) -> Subject<'p> {
        let ty = match s.ty {
            Ty::Enum(id) => self.cx.p.types.enums[*id].variants[variant].1.as_ref(),
            _ => None,
        };
        let addr = s.addr.map(|a| a.plus(4));
        Subject {
            value: addr.map_or(ZERO, |a| self.load(a)),
            addr,
            ty: ty.unwrap_or(s.ty),
        }
    }

    fn test(&mut self, pat: &TPat, s: &Subject<'p>, hit: BlockId, miss: BlockId) {
        match pat {
            TPat::Wild | TPat::Bind(_) | TPat::BindRef(..) => self.jump(hit),
            TPat::Range(lo, hi) => {
                let (lo, hi) = (*lo, *hi);
                let signed = *s.ty != Ty::U32;
                let (min, max, lt, ge) = if signed {
                    (i32::MIN as i64, i32::MAX as i64, Cond::Lt, Cond::Ge)
                } else {
                    (0, u32::MAX as i64, Cond::LtU, Cond::GeU)
                };
                if lo == hi {
                    return self.branch(Cond::Eq, s.value, Operand::Imm(lo as u32), hit, miss);
                }
                if lo > min {
                    let ok = self.block();
                    self.branch(ge, s.value, Operand::Imm(lo as u32), ok, miss);
                    self.start(ok);
                }
                if hi < max {
                    self.branch(lt, s.value, Operand::Imm((hi + 1) as u32), hit, miss);
                } else {
                    self.jump(hit);
                }
            }
            TPat::Variant(i, inner) => {
                let refutable = inner.as_deref().filter(|p| matches!(p, TPat::Range(..)));
                let ok = if refutable.is_some() {
                    self.block()
                } else {
                    hit
                };
                self.branch(Cond::Eq, s.value, Operand::Imm(*i as u32), ok, miss);
                if let Some(p) = refutable {
                    self.start(ok);
                    let inner = self.payload(s, *i);
                    self.test(p, &inner, hit, miss);
                }
            }
        }
    }

    fn bind(&mut self, pat: &TPat, s: &Subject<'p>) {
        match pat {
            TPat::Bind(l) => {
                let home = self.home(*l);
                match (home, s.addr) {
                    (Home::Mem(to), Some(from)) if s.ty.is_aggregate() => {
                        let words = self.words(s.ty);
                        self.copy_words(to, from, words);
                    }
                    _ => self.write_home(home, s.value),
                }
            }
            TPat::BindRef(l, _) => {
                if let Some(a) = s.addr {
                    let v = self.lea(a);
                    let home = self.home(*l);
                    self.write_home(home, v);
                }
            }
            TPat::Variant(i, Some(p)) if p.has_bindings() => {
                let inner = match **p {
                    // Solo hace falta la dirección.
                    TPat::BindRef(..) => Subject {
                        value: ZERO,
                        addr: s.addr.map(|a| a.plus(4)),
                        ty: s.ty,
                    },
                    _ => self.payload(s, *i),
                };
                self.bind(p, &inner);
            }
            _ => {}
        }
    }
}

/// Lo que examina un patrón: su palabra (valor o discriminante) y dónde está.
struct Subject<'p> {
    value: Operand,
    addr: Option<Addr>,
    ty: &'p Ty,
}
