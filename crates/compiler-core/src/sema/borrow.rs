//! Mini Borrow Checker léxico.
//!
//! Recorre el AST tipado con un estado abstracto (partes movidas y préstamos activos) y lo combina
//! en las bifurcaciones y los bucles. Reglas:
//!
//! - sin `mut` no se puede reasignar ni prestar como `&mut`;
//! - mover un valor no `Copy` impide volver a usarlo;
//! - un `&mut x` no convive con ningún otro préstamo de `x`. El préstamo que se guarda en una
//!   variable dura hasta que termina el ámbito de esa variable; el que se pasa a una función, hasta
//!   que esta vuelve;
//! - una referencia no puede sobrevivir a su dueño.

use super::Sig;
use crate::diag::{Diagnostic, Diagnostics};
use crate::span::Span;
use crate::tast::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

/// Nodos visitados como máximo: acota los bucles anidados, que se analizan dos veces.
const BUDGET: u32 = 4_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Declare,
    Move,
    BorrowShared,
    BorrowMut,
    Reborrow,
    Mutate,
    ScopeEnd,
}

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub kind: EventKind,
    pub var: String,
    pub text: String,
    pub span: Span,
}

#[derive(Clone, Debug, Serialize)]
pub struct VarReport {
    pub name: String,
    pub ty: String,
    pub param: bool,
    pub mutable: bool,
    /// `true`: se copia al usarla; `false`: se mueve.
    pub copy: bool,
    pub span: Span,
    pub moves: u32,
    pub borrows_shared: u32,
    pub borrows_mut: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct FnReport {
    pub name: String,
    pub line: u32,
    pub variables: Vec<VarReport>,
    pub events: Vec<Event>,
}

/// Traza de lo comprobado, para la pestaña «AST & Borrow Checker».
#[derive(Clone, Debug, Default, Serialize)]
pub struct BorrowReport {
    pub functions: Vec<FnReport>,
    /// Accesos a variables comprobados.
    pub checks: u32,
    pub moves: u32,
    pub borrows: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Step {
    Deref,
    Field(usize),
    /// Todos los elementos cuentan como uno: los índices no se comparan.
    Index,
}

type Path = Rc<[Step]>;

/// ¿Designan zonas de memoria que se tocan?
fn overlap(a: &[Step], b: &[Step]) -> bool {
    a.iter().zip(b).all(|(x, y)| x == y)
}

/// Quién mantiene vivo un préstamo.
type Holder = Option<LocalId>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LoanKey {
    holder: Holder,
    /// Orden de creación de los temporales; 0 en los guardados en variables.
    temp: u32,
    owner: LocalId,
    path: Path,
    mutable: bool,
}

type MoveKey = (LocalId, Path);

#[derive(Clone, Debug, Default)]
struct State {
    moved: BTreeMap<MoveKey, Span>,
    loans: BTreeMap<LoanKey, Span>,
}

impl State {
    /// Añade lo de `other`. Devuelve si había algo nuevo.
    fn join(&mut self, other: &State) -> bool {
        let before = (self.moved.len(), self.loans.len());
        for (k, v) in &other.moved {
            self.moved.entry(k.clone()).or_insert(*v);
        }
        for (k, v) in &other.loans {
            self.loans.entry(k.clone()).or_insert(*v);
        }
        before != (self.moved.len(), self.loans.len())
    }
}

/// Préstamos que arrastra un valor de tipo referencia.
type Prov = Vec<Origin>;

#[derive(Clone, Debug)]
struct Origin {
    owner: LocalId,
    path: Path,
    mutable: bool,
    span: Span,
}

#[derive(Clone, Copy, PartialEq)]
enum Access {
    Read,
    Write,
    Move,
    Shared,
    Mut,
}

#[derive(Default)]
struct LoopCx {
    breaks: Option<State>,
    continues: Option<State>,
    prov: Prov,
    /// Profundidad de ámbito fuera del bucle.
    depth: u32,
}

struct Checker<'a> {
    types: &'a Types,
    f: &'a TFn,
    diags: &'a mut Diagnostics,
    /// `None`: código inalcanzable.
    state: Option<State>,
    depth: u32,
    local_depth: Vec<u32>,
    scopes: Vec<Vec<LocalId>>,
    loops: Vec<LoopCx>,
    temps: u32,
    budget: &'a mut u32,
    mutated: Vec<bool>,
    seen: HashSet<(u32, u32, EventKind)>,
    report: FnReport,
    checks: u32,
}

pub(super) fn check(
    types: &Types,
    sigs: &[Sig],
    fns: &[TFn],
    diags: &mut Diagnostics,
) -> BorrowReport {
    let mut out = BorrowReport::default();
    let mut budget = BUDGET;
    // Con errores de tipos los cuerpos están incompletos: solo se informa de las variables.
    let run = !diags.has_errors() && fns.len() == sigs.len();
    for f in fns {
        let mut c = Checker {
            types,
            f,
            diags: &mut *diags,
            state: Some(State::default()),
            depth: 0,
            local_depth: vec![0; f.locals.len()],
            scopes: Vec::new(),
            loops: Vec::new(),
            temps: 0,
            budget: &mut budget,
            mutated: vec![false; f.locals.len()],
            seen: HashSet::new(),
            report: FnReport {
                name: f.name.to_string(),
                line: f.span.line,
                variables: Vec::new(),
                events: Vec::new(),
            },
            checks: 0,
        };
        if run {
            c.function();
        }
        c.variables();
        out.checks += c.checks;
        out.functions.push(c.report);
    }
    for v in out.functions.iter().flat_map(|f| &f.variables) {
        out.moves += v.moves;
        out.borrows += v.borrows_shared + v.borrows_mut;
    }
    out
}

fn direct(steps: &[Step]) -> bool {
    !steps.contains(&Step::Deref)
}

impl<'a> Checker<'a> {
    fn function(&mut self) {
        self.scopes.push(Vec::new());
        self.depth = 1;
        for &p in &self.f.params {
            self.declare(p);
        }
        let f = self.f;
        self.block(&f.body);
        if *self.budget == 0 {
            self.diags.push(
                Diagnostic::error("S0008", f.span, "función demasiado compleja")
                    .label("el comprobador de préstamos ha agotado su límite")
                    .hint("reduce el anidamiento de bucles o divide la función"),
            );
            return;
        }
        if self.diags.has_errors() {
            return;
        }
        for (l, m) in f.locals.iter().zip(&self.mutated) {
            if l.mutable && !m && !l.name.is_empty() && !l.name.starts_with('_') {
                self.diags.push(
                    Diagnostic::warning(
                        "unused_mut",
                        l.span,
                        format!("`{}` no necesita ser `mut`", l.name),
                    )
                    .label("nunca se modifica")
                    .hint("quita `mut`"),
                );
            }
        }
    }

    fn variables(&mut self) {
        for l in self.f.locals.iter().filter(|l| !l.name.is_empty()) {
            let count = |k: EventKind| {
                let hit = |e: &&Event| e.kind == k && *e.var == *l.name;
                self.report.events.iter().filter(hit).count() as u32
            };
            let v = VarReport {
                name: l.name.to_string(),
                ty: self.types.show(&l.ty).to_string(),
                param: l.param,
                mutable: l.mutable,
                copy: self.types.is_copy(&l.ty),
                span: l.span,
                moves: count(EventKind::Move),
                borrows_shared: count(EventKind::BorrowShared),
                borrows_mut: count(EventKind::BorrowMut) + count(EventKind::Reborrow),
            };
            self.report.variables.push(v);
        }
        self.report
            .events
            .sort_by_key(|e| (e.span.start, e.span.end));
    }

    // --- Traza y mensajes ----------------------------------------------------

    fn event(&mut self, kind: EventKind, local: LocalId, span: Span, text: String) {
        const MAX_EVENTS: usize = 2000;
        let l = &self.f.locals[local];
        if l.name.is_empty() || self.report.events.len() >= MAX_EVENTS {
            return;
        }
        if self.seen.insert((span.start, local as u32, kind)) {
            self.report.events.push(Event {
                kind,
                var: l.name.to_string(),
                text,
                span,
            });
        }
    }

    /// Nombre legible de un lugar: `p.x`, `*r`, `a[_]`.
    fn show(&self, local: LocalId, path: &[Step]) -> String {
        let l = &self.f.locals[local];
        let mut s = if l.name.is_empty() {
            "<temporal>".to_owned()
        } else {
            l.name.to_string()
        };
        let mut ty = &l.ty;
        for (i, step) in path.iter().enumerate() {
            match (step, ty) {
                (Step::Deref, Ty::Ref(_, t)) => {
                    // `(*r).x` se escribe `r.x`.
                    if i + 1 == path.len() {
                        s = format!("*{s}");
                    }
                    ty = t;
                }
                (Step::Field(k), Ty::Struct(id)) => {
                    let Some((n, t)) = self.types.structs[*id].fields.get(*k) else {
                        break;
                    };
                    s = format!("{s}.{n}");
                    ty = t;
                }
                (Step::Index, Ty::Array(t, _)) => {
                    s.push_str("[_]");
                    ty = t;
                }
                _ => break,
            }
        }
        s
    }

    // --- Ámbitos -------------------------------------------------------------

    fn declare(&mut self, l: LocalId) {
        self.local_depth[l] = self.depth;
        if let Some(s) = self.scopes.last_mut() {
            s.push(l);
        }
        let info = &self.f.locals[l];
        let kind = if self.types.is_copy(&info.ty) {
            "Copy"
        } else {
            "Move"
        };
        let text = format!(
            "{}{}: {} ({kind})",
            if info.mutable { "mut " } else { "" },
            info.name,
            self.types.show(&info.ty),
        );
        self.event(EventKind::Declare, l, info.span, text);
        // Una nueva vuelta del bucle estrena la variable.
        self.forget(l);
    }

    fn forget(&mut self, l: LocalId) {
        if let Some(s) = &mut self.state {
            s.moved.retain(|(o, _), _| *o != l);
            s.loans.retain(|k, _| k.holder != Some(l) && k.owner != l);
        }
    }

    /// Ejecuta `f` en un ámbito nuevo. El resultado no puede apuntar a sus variables.
    fn scoped(&mut self, f: impl FnOnce(&mut Self) -> Prov) -> Prov {
        self.scopes.push(Vec::new());
        self.depth += 1;
        let prov = f(self);
        self.depth -= 1;
        for o in &prov {
            self.check_lifetime(o, self.depth);
        }
        for l in self.scopes.pop().unwrap_or_default() {
            self.forget(l);
        }
        prov.into_iter()
            .filter(|o| self.local_depth[o.owner] <= self.depth)
            .collect()
    }

    /// El dueño del préstamo debe vivir al menos hasta el ámbito `depth`.
    fn check_lifetime(&mut self, o: &Origin, depth: u32) {
        if self.local_depth[o.owner] <= depth {
            return;
        }
        let l = &self.f.locals[o.owner];
        let d = if l.name.is_empty() {
            Diagnostic::error("E0716", o.span, "el valor temporal no vive lo suficiente")
                .label("se destruye mientras aún está prestado")
                .hint("guárdalo antes en una variable con `let`")
        } else {
            Diagnostic::error(
                "E0597",
                o.span,
                format!("`{}` no vive lo suficiente", l.name),
            )
            .label("el préstamo dura más que la variable")
            .also(l.span, "la variable se declara en este ámbito interior")
            .hint("declara la variable en el mismo ámbito que la referencia")
        };
        self.diags.push(d);
    }

    // --- Accesos -------------------------------------------------------------

    fn steps(&self, p: &Place) -> Path {
        p.proj
            .iter()
            .map(|p| match p.kind {
                ProjKind::Deref(_) => Step::Deref,
                ProjKind::Field(i) => Step::Field(i),
                ProjKind::Index(..) => Step::Index,
            })
            .collect()
    }

    /// Evalúa los índices y el temporal de un lugar. Devuelve su variable, si la tiene.
    fn walk_place(&mut self, p: &'a Place, extend: bool) -> Option<LocalId> {
        let local = match &p.root {
            Root::Local(l) => Some(*l),
            Root::Const(_) => None,
            Root::Temp(l, e) => {
                let prov = self.expr(e, false);
                // `let r = &valor;` alarga la vida del temporal hasta el final del ámbito.
                self.depth += !extend as u32;
                self.declare(*l);
                self.depth -= !extend as u32;
                self.hold(*l, prov);
                Some(*l)
            }
        };
        for proj in &p.proj {
            if let ProjKind::Index(i, _) = &proj.kind {
                self.expr(i, false);
            }
        }
        local
    }

    fn access(&mut self, local: LocalId, path: &Path, p: &Place, how: Access) {
        self.checks = self.checks.saturating_add(1);
        let Some(state) = &self.state else { return };
        let f = self.f;
        let info = &f.locals[local];
        let what = self.show(local, path);

        // 1. ¿Sigue teniendo valor?
        let hit = state
            .moved
            .iter()
            .map(|((o, m), at)| (*o, m, *at))
            .find(|(o, m, _)| {
                let relevant = if how == Access::Write {
                    // Asignar entero lo que se movió es válido; asignar una parte, no.
                    m.len() < path.len() && path.starts_with(m)
                } else {
                    overlap(m, path)
                };
                *o == local && relevant
            });
        if let Some((_, m, at)) = hit {
            let moved = self.show(local, m);
            let ty = self.types.show(&info.ty).to_string();
            let verb = match how {
                Access::Write => "asignación a una parte de",
                Access::Shared | Access::Mut => "préstamo de",
                _ => "uso de",
            };
            let partial = m.len() > path.len();
            let mut d =
                Diagnostic::error("E0382", p.span, format!("{verb} un valor movido: `{what}`"));
            d = if at.start >= p.span.start {
                d.label("se movió en la vuelta anterior del bucle")
                    .also(at, "se mueve aquí, dentro de un bucle")
                    .hint("mueve el valor fuera del bucle, o presta con `&` en lugar de moverlo")
            } else {
                d.label(if partial {
                    format!("`{moved}` ya se había movido")
                } else {
                    "se usa después de haberse movido".to_owned()
                })
                .also(at, format!("`{moved}` se movió aquí"))
                .hint(format!(
                    "`{ty}` no es `Copy`: pásalo por referencia con `&` si quieres seguir usándolo"
                ))
            };
            self.diags.push(d);
            return;
        }

        // 2. ¿Se puede modificar?
        if matches!(how, Access::Write | Access::Mut) && !self.check_mutable(local, path, p, how) {
            return;
        }

        // 3. ¿Hay préstamos que lo impidan?
        let shared_ok = matches!(how, Access::Read | Access::Shared);
        let Some(state) = &self.state else { return };
        let hit = state
            .loans
            .iter()
            .find(|(k, _)| k.owner == local && (k.mutable || !shared_ok) && overlap(&k.path, path));
        if let Some((k, at)) = hit {
            let kind = if k.mutable { "`&mut`" } else { "`&`" };
            let owner = self.show(local, &k.path);
            let (code, msg, label) = match how {
                Access::Read => (
                    "E0503",
                    format!("no se puede usar `{what}`: está prestado como `&mut`"),
                    "se usa mientras está prestado",
                ),
                Access::Write => (
                    "E0506",
                    format!("no se puede asignar a `{what}`: está prestado"),
                    "se modifica mientras está prestado",
                ),
                Access::Move => (
                    "E0505",
                    format!("no se puede mover `{what}`: está prestado"),
                    "se mueve mientras está prestado",
                ),
                Access::Mut if k.mutable => (
                    "E0499",
                    format!("no se puede prestar `{what}` como `&mut` más de una vez a la vez"),
                    "segundo préstamo mutable",
                ),
                Access::Mut => (
                    "E0502",
                    format!("no se puede prestar `{what}` como `&mut`: ya está prestado como `&`"),
                    "préstamo mutable",
                ),
                Access::Shared => (
                    "E0502",
                    format!("no se puede prestar `{what}` como `&`: ya está prestado como `&mut`"),
                    "préstamo compartido",
                ),
            };
            let holder = k.holder.map(|h| f.locals[h].name.clone());
            let mut d = Diagnostic::error(code, p.span, msg).label(label);
            d = d.also(*at, format!("`{owner}` se presta aquí con {kind}"));
            d = match holder {
                Some(h) if !h.is_empty() => d.hint(format!(
                    "el préstamo dura hasta el final del ámbito de `{h}`; ciérralo antes con `{{ … }}`"
                )),
                _ => d.hint(
                    "el préstamo dura hasta que termina la llamada; hazlo en dos sentencias",
                ),
            };
            self.diags.push(d);
        }
    }

    fn check_mutable(&mut self, local: LocalId, path: &[Step], p: &Place, how: Access) -> bool {
        let info = &self.f.locals[local];
        let what = self.show(local, path);
        let through_shared = p
            .proj
            .iter()
            .any(|p| matches!(p.kind, ProjKind::Deref(false)));
        let write = how == Access::Write;
        if through_shared {
            let (code, msg) = if write {
                (
                    "E0594",
                    format!("no se puede asignar a `{what}`: está tras una referencia `&`"),
                )
            } else {
                (
                    "E0596",
                    format!(
                        "no se puede prestar `{what}` como `&mut`: está tras una referencia `&`"
                    ),
                )
            };
            let mut d = Diagnostic::error(code, p.span, msg)
                .label("a través de `&` solo se puede leer")
                .also(info.span, "esta referencia no es mutable");
            d = d.hint(if info.param {
                format!("cambia el parámetro a `{}: &mut …`", info.name)
            } else {
                "toma la referencia con `&mut`".to_owned()
            });
            self.diags.push(d);
            return false;
        }
        if !direct(path) {
            return true;
        }
        self.mutated[local] = true;
        if info.mutable {
            return true;
        }
        let d = if write {
            let code = if path.is_empty() { "E0384" } else { "E0594" };
            Diagnostic::error(
                code,
                p.span,
                format!(
                    "no se puede modificar `{what}`: `{}` no es `mut`",
                    info.name
                ),
            )
            .label("se asigna a una variable inmutable")
        } else {
            Diagnostic::error(
                "E0596",
                p.span,
                format!(
                    "no se puede prestar `{what}` como `&mut`: `{}` no es `mut`",
                    info.name
                ),
            )
            .label("préstamo mutable de una variable inmutable")
        };
        let kw = if info.param { "" } else { "let " };
        self.diags.push(
            d.also(info.span, "se declara inmutable")
                .hint(format!("decláralo mutable: `{kw}mut {}`", info.name)),
        );
        false
    }

    /// Leer un lugar como valor: copia o movimiento.
    fn read(&mut self, p: &'a Place) -> Prov {
        let Some(local) = self.walk_place(p, false) else {
            return Vec::new();
        };
        let path = self.steps(p);
        if self.types.is_copy(&p.ty) {
            self.access(local, &path, p, Access::Read);
            // Copiar un `&T` alarga el préstamo que lleva dentro.
            return match p.ty {
                Ty::Ref(..) => self.held_by(local),
                _ => Vec::new(),
            };
        }
        let shown = self.show(local, &path);
        let ty = self.types.show(&p.ty).to_string();
        if let Some(step) = path.iter().find(|s| !matches!(s, Step::Field(_))) {
            let (code, msg) = if *step == Step::Deref {
                (
                    "E0507",
                    format!("no se puede mover `{shown}` fuera de una referencia"),
                )
            } else {
                (
                    "E0508",
                    format!("no se puede mover un elemento fuera del array `{shown}`"),
                )
            };
            self.access(local, &path, p, Access::Read);
            self.diags.push(
                Diagnostic::error(code, p.span, msg)
                    .label(format!("`{ty}` no es `Copy`"))
                    .hint("préstalo con `&`, copia sus campos, o añade `#[derive(Clone, Copy)]` al tipo"),
            );
            return Vec::new();
        }
        self.access(local, &path, p, Access::Move);
        let prov = match p.ty {
            Ty::Ref(..) => self.held_by(local),
            _ => Vec::new(),
        };
        self.event(
            EventKind::Move,
            local,
            p.span,
            format!("`{shown}` se mueve (`{ty}` no es `Copy`)"),
        );
        if let Some(s) = &mut self.state {
            s.moved.entry((local, path)).or_insert(p.span);
        }
        prov
    }

    fn held_by(&self, l: LocalId) -> Prov {
        let Some(s) = &self.state else {
            return Vec::new();
        };
        s.loans
            .iter()
            .filter(|(k, _)| k.holder == Some(l))
            .map(|(k, span)| Origin {
                owner: k.owner,
                path: k.path.clone(),
                mutable: k.mutable,
                span: *span,
            })
            .collect()
    }

    /// La variable `l` pasa a mantener vivos los préstamos de `prov`.
    fn hold(&mut self, l: LocalId, prov: Prov) {
        for o in prov {
            self.check_lifetime(&o, self.local_depth[l]);
            if let Some(s) = &mut self.state {
                let key = LoanKey {
                    holder: Some(l),
                    temp: 0,
                    owner: o.owner,
                    path: o.path,
                    mutable: o.mutable,
                };
                s.loans.entry(key).or_insert(o.span);
            }
        }
    }

    fn borrow(&mut self, mutable: bool, p: &'a Place, span: Span, extend: bool) -> Prov {
        let Some(local) = self.walk_place(p, extend) else {
            return Vec::new();
        };
        if let Root::Temp(_, e) = &p.root {
            // El contenido constante de un `&[1, 2]` puede compartirse siempre.
            if !mutable && is_literal(e) {
                return Vec::new();
            }
        }
        let path = self.steps(p);
        let how = if mutable { Access::Mut } else { Access::Shared };
        self.access(local, &path, p, how);
        let shown = self.show(local, &path);
        let (kind, text) = match (mutable, direct(&path)) {
            (false, _) => (
                EventKind::BorrowShared,
                format!("préstamo compartido `&{shown}`"),
            ),
            (true, true) => (
                EventKind::BorrowMut,
                format!("préstamo mutable `&mut {shown}`"),
            ),
            (true, false) => (
                EventKind::Reborrow,
                format!("nuevo préstamo mutable `&mut {shown}`"),
            ),
        };
        self.event(kind, local, span, text);
        // A través de una referencia se heredan los préstamos que esta ya mantenía.
        let through = path.contains(&Step::Deref);
        let mut prov = if through {
            self.held_by(local)
        } else {
            Vec::new()
        };
        let shared_ref = matches!(self.f.locals[local].ty, Ty::Ref(false, _));
        if !(through && shared_ref) {
            prov.push(Origin {
                owner: local,
                path,
                mutable,
                span,
            });
        }
        prov
    }

    /// Asignación; `reads` si antes se lee el valor (`x += 1`).
    fn write(&mut self, p: &'a Place, reads: bool) {
        let Some(local) = self.walk_place(p, false) else {
            return;
        };
        let path = self.steps(p);
        if reads {
            self.access(local, &path, p, Access::Read);
        }
        self.access(local, &path, p, Access::Write);
        let shown = self.show(local, &path);
        self.event(
            EventKind::Mutate,
            local,
            p.span,
            format!("se modifica `{shown}`"),
        );
        if let Some(s) = &mut self.state {
            s.moved
                .retain(|(o, m), _| *o != local || !m.starts_with(&path));
        }
    }

    // --- Recorrido -----------------------------------------------------------

    fn block(&mut self, b: &'a TBlock) -> Prov {
        self.scoped(|c| {
            for s in &b.stmts {
                match s {
                    TStmt::Let(l, e) => {
                        let prov = c.expr(e, true);
                        c.declare(*l);
                        c.hold(*l, prov);
                    }
                    TStmt::Expr(e) => {
                        c.expr(e, false);
                    }
                }
            }
            match &b.tail {
                Some(e) => c.expr(e, false),
                None => Vec::new(),
            }
        })
    }

    /// Ejecuta `f` desde el estado actual y devuelve el estado en el que acaba.
    fn branch(
        &mut self,
        start: &Option<State>,
        f: impl FnOnce(&mut Self) -> Prov,
    ) -> (Option<State>, Prov) {
        self.state = start.clone();
        let prov = f(self);
        (self.state.take(), prov)
    }

    fn merge(into: &mut Option<State>, other: Option<State>) -> bool {
        match (into.as_mut(), other) {
            (_, None) => false,
            (None, other) => {
                *into = other;
                true
            }
            (Some(a), Some(b)) => a.join(&b),
        }
    }

    /// Analiza el cuerpo de un bucle hasta que el estado de entrada se estabiliza.
    /// `body` devuelve `true` si el bucle puede terminar por su condición.
    fn repeat(&mut self, mut body: impl FnMut(&mut Self) -> Option<State>) -> Prov {
        let mut entry = self.state.clone();
        let mut exit: Option<State> = None;
        let mut prov = Vec::new();
        // El estado solo crece, así que termina; el presupuesto acota el peor caso.
        while *self.budget > 0 {
            self.loops.push(LoopCx {
                depth: self.depth,
                ..Default::default()
            });
            self.state = entry.clone();
            let on_condition = body(self);
            let mut back = self.state.take();
            let cx = self.loops.pop().unwrap_or_default();
            Self::merge(&mut back, cx.continues);
            exit = on_condition;
            Self::merge(&mut exit, cx.breaks);
            prov = cx.prov;
            if !Self::merge(&mut entry, back) {
                break;
            }
        }
        self.state = exit;
        prov
    }

    /// Sale del bucle o vuelve a su principio: los préstamos de los ámbitos interiores acaban.
    fn jump(&mut self, is_break: bool, prov: Prov) {
        let Some(mut s) = self.state.take() else {
            return;
        };
        let Some(depth) = self.loops.last().map(|l| l.depth) else {
            return;
        };
        for o in &prov {
            self.check_lifetime(o, depth);
        }
        let deep = |l: LocalId| self.local_depth[l] > depth;
        s.moved.retain(|(o, _), _| !deep(*o));
        s.loans
            .retain(|k, _| !deep(k.owner) && k.holder.is_some_and(|h| !deep(h)));
        if let Some(l) = self.loops.last_mut() {
            let slot = if is_break {
                l.prov.extend(prov);
                &mut l.breaks
            } else {
                &mut l.continues
            };
            Self::merge(slot, Some(s));
        }
    }

    fn all(&mut self, args: &'a [TExpr]) {
        // Los préstamos de cada argumento siguen vivos mientras se evalúan los siguientes.
        let mark = self.temps;
        for a in args {
            let prov = self.expr(a, false);
            for o in prov {
                self.temps += 1;
                let key = LoanKey {
                    holder: None,
                    temp: self.temps,
                    owner: o.owner,
                    path: o.path,
                    mutable: o.mutable,
                };
                if let Some(s) = &mut self.state {
                    s.loans.insert(key, o.span);
                }
            }
        }
        if let Some(s) = &mut self.state {
            s.loans.retain(|k, _| k.holder.is_some() || k.temp <= mark);
        }
    }

    /// Analiza una expresión. `extend`: es el valor directo de un `let`.
    fn expr(&mut self, e: &'a TExpr, extend: bool) -> Prov {
        if *self.budget == 0 {
            return Vec::new();
        }
        *self.budget -= 1;
        match &e.kind {
            TExprKind::Int(_) | TExprKind::Str(_) | TExprKind::Unit => {}
            TExprKind::Read(p) => return self.read(p),
            TExprKind::Len(p, _) => {
                if let Some(l) = self.walk_place(p, false) {
                    let path = self.steps(p);
                    self.access(l, &path, p, Access::Read);
                }
            }
            TExprKind::Unary(_, a) | TExprKind::Cast(a) | TExprKind::Repeat(a, _) => {
                self.expr(a, false);
            }
            TExprKind::Binary(_, a, b) => {
                self.expr(a, false);
                self.expr(b, false);
            }
            TExprKind::And(a, b) | TExprKind::Or(a, b) => {
                self.expr(a, false);
                let start = self.state.clone();
                let (after, _) = self.branch(&start, |c| c.expr(b, false));
                self.state = start;
                Self::merge(&mut self.state, after);
            }
            TExprKind::Assign(p, v) => {
                let prov = self.expr(v, false);
                self.write(p, false);
                if let (Root::Local(l), true) = (&p.root, p.proj.is_empty()) {
                    self.hold(*l, prov);
                }
            }
            TExprKind::AssignOp(_, p, v) => {
                self.expr(v, false);
                self.write(p, true);
            }
            TExprKind::Call(_, args) | TExprKind::Intrinsic(_, args) | TExprKind::Array(args) => {
                self.all(args);
            }
            TExprKind::Struct(_, fields) => {
                for (_, v) in fields {
                    self.expr(v, false);
                }
            }
            TExprKind::Enum(_, _, v) => {
                if let Some(v) = v {
                    self.expr(v, false);
                }
            }
            TExprKind::Ref(m, p) => return self.borrow(*m, p, e.span, extend),
            TExprKind::If(c, t, f) => {
                self.expr(c, false);
                let start = self.state.take();
                let (mut out, mut prov) = self.branch(&start, |c| c.block(t));
                match f {
                    Some(f) => {
                        let (other, p) = self.branch(&start, |c| c.expr(f, false));
                        prov.extend(p);
                        Self::merge(&mut out, other);
                    }
                    None => {
                        Self::merge(&mut out, start);
                    }
                }
                self.state = out;
                return prov;
            }
            TExprKind::While(c, b) => {
                self.repeat(|k| {
                    k.expr(c, false);
                    let exit = k.state.clone();
                    k.block(b);
                    exit
                });
            }
            TExprKind::Loop(b) => {
                return self.repeat(|k| {
                    k.block(b);
                    None
                });
            }
            TExprKind::For {
                var, lo, hi, body, ..
            } => {
                self.expr(lo, false);
                self.expr(hi, false);
                self.repeat(|k| {
                    let exit = k.state.clone();
                    k.scoped(|k| {
                        k.declare(*var);
                        k.block(body)
                    });
                    exit
                });
            }
            TExprKind::Match(s, arms) => return self.match_arms(s, arms),
            TExprKind::Block(b) => return self.block(b),
            TExprKind::Break(v) => {
                let prov = match v {
                    Some(v) => self.expr(v, false),
                    None => Vec::new(),
                };
                self.jump(true, prov);
            }
            TExprKind::Continue => self.jump(false, Vec::new()),
            TExprKind::Return(v) => {
                if let Some(v) = v {
                    self.expr(v, false);
                }
                self.state = None;
            }
        }
        Vec::new()
    }

    fn match_arms(&mut self, s: &'a Scrutinee, arms: &'a [TArm]) -> Prov {
        let mut place = None;
        match s {
            Scrutinee::Value(v) => {
                self.expr(v, false);
            }
            Scrutinee::Place(p) => {
                if let Some(l) = self.walk_place(p, false) {
                    let path = self.steps(p);
                    self.access(l, &path, p, Access::Read);
                    place = Some((l, path, p));
                }
            }
        }
        // Cada brazo parte del estado en el que las guardas anteriores han fallado.
        let mut start = self.state.take();
        let mut out: Option<State> = None;
        let mut prov = Vec::new();
        for a in arms {
            let mut failed: Option<State> = None;
            let guarded = a.guard.is_some();
            let place = place.clone();
            let (end, p) = self.branch(&start, |c| {
                c.scoped(|c| {
                    for pat in &a.pats {
                        c.bind(pat, place.as_ref());
                    }
                    if let Some(g) = &a.guard {
                        c.expr(g, false);
                        failed = c.state.clone();
                    }
                    c.expr(&a.body, false)
                })
            });
            prov.extend(p);
            Self::merge(&mut out, end);
            if guarded {
                Self::merge(&mut start, failed);
            }
        }
        self.state = out;
        prov
    }

    fn bind(&mut self, pat: &TPat, place: Option<&(LocalId, Path, &'a Place)>) {
        match pat {
            TPat::Variant(_, Some(inner)) => {
                if let TPat::Bind(l) = **inner {
                    self.declare(l);
                    return;
                }
                self.bind(inner, place);
            }
            TPat::Bind(l) => {
                self.declare(*l);
                let ty = &self.f.locals[*l].ty;
                if let (Some((owner, path, p)), false) = (place, self.types.is_copy(ty)) {
                    // Capturar un enum entero lo mueve.
                    if path.iter().any(|s| !matches!(s, Step::Field(_))) {
                        self.diags.push(
                            Diagnostic::error("E0507", p.span, "no se puede mover fuera de aquí")
                                .label("este brazo captura el valor completo")
                                .hint("usa `_` en lugar de un nombre"),
                        );
                        return;
                    }
                    self.access(*owner, path, p, Access::Move);
                    let shown = self.show(*owner, path);
                    self.event(
                        EventKind::Move,
                        *owner,
                        p.span,
                        format!("`{shown}` se mueve al patrón"),
                    );
                    if let Some(s) = &mut self.state {
                        s.moved.entry((*owner, path.clone())).or_insert(p.span);
                    }
                }
            }
            TPat::BindRef(l, mutable) => {
                self.declare(*l);
                if let Some((owner, path, p)) = place {
                    let how = if *mutable {
                        Access::Mut
                    } else {
                        Access::Shared
                    };
                    self.access(*owner, path, p, how);
                    let kind = if *mutable {
                        EventKind::BorrowMut
                    } else {
                        EventKind::BorrowShared
                    };
                    let shown = self.show(*owner, path);
                    self.event(
                        kind,
                        *owner,
                        p.span,
                        format!("el patrón presta el dato de `{shown}`"),
                    );
                    let mut prov = self.held_by(*owner);
                    prov.push(Origin {
                        owner: *owner,
                        path: path.clone(),
                        mutable: *mutable,
                        span: p.span,
                    });
                    self.hold(*l, prov);
                }
            }
            TPat::Wild | TPat::Range(..) | TPat::Variant(_, None) => {}
        }
    }
}

/// Valor formado solo por literales: siempre es el mismo.
fn is_literal(e: &TExpr) -> bool {
    match &e.kind {
        TExprKind::Int(_) | TExprKind::Str(_) => true,
        TExprKind::Unary(_, a) | TExprKind::Cast(a) | TExprKind::Repeat(a, _) => is_literal(a),
        TExprKind::Array(v) => v.iter().all(is_literal),
        TExprKind::Struct(_, f) => f.iter().all(|(_, e)| is_literal(e)),
        TExprKind::Enum(_, _, p) => p.as_ref().is_none_or(|e| is_literal(e)),
        _ => false,
    }
}
