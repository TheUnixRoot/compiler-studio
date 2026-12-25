//! Mini Borrow Checker léxico.
//!
//! Recorre el AST tipado con un estado abstracto (partes movidas y préstamos activos) y lo combina
//! en las bifurcaciones y los bucles. Reglas:
//!
//! - sin `mut` no se puede reasignar ni prestar como `&mut`;
//! - mover un valor no `Copy` impide volver a usarlo;
//! - un `&mut x` no convive con ningún otro préstamo de `x`. El préstamo que se guarda en una
//!   variable dura hasta que termina el ámbito de esa variable; el que se pasa a una función, hasta
//!   que esta vuelve; el de un valor temporal, hasta que se ha usado;
//! - la guarda de un `match` solo puede leer el valor examinado y lo que captura el patrón;
//! - una referencia no puede sobrevivir a su dueño.

use super::Sig;
use crate::diag::{Diagnostic, Diagnostics};
use crate::span::Span;
use crate::tast::*;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

/// Trabajo máximo, en entradas del estado recorridas: acota los bucles anidados, que se analizan
/// varias veces. Son unos dos segundos.
const BUDGET: u32 = 400_000_000;
/// Lo que cuestan, en la misma unidad, visitar un nodo y copiar o buscar una entrada.
const NODE_COST: usize = 30;
const ENTRY_COST: usize = 20;
/// Préstamos activos a la vez. Cada bifurcación anidada puede guardar su propia copia del estado,
/// así que este límite es el que acota la memoria.
const MAX_LOANS: usize = 10_000;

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

/// Quién mantiene vivo un préstamo. Los que no son variables se numeran por orden de creación.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Holder {
    /// Una llamada cuyos argumentos aún se están evaluando.
    Call(u32),
    /// Un `match` mientras se evalúa una guarda.
    Guard(u32),
    Var(LocalId),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LoanKey {
    holder: Holder,
    owner: LocalId,
    path: Path,
    mutable: bool,
}

type MoveKey = (LocalId, Path);

#[derive(Clone, Copy, Debug)]
struct Moved {
    at: Span,
    /// Nivel del bucle en cuya vuelta anterior se movió; 0 si fue en este mismo recorrido.
    lap: u32,
}

/// Los mapas se comparten al bifurcar y solo se copian si una rama los cambia.
#[derive(Clone, Debug, Default)]
struct State {
    moved: Rc<BTreeMap<MoveKey, Moved>>,
    loans: Rc<BTreeMap<LoanKey, Span>>,
}

/// Descuenta lo que cuesta recorrer `s`. Un estado demasiado grande agota el presupuesto.
fn charge(budget: &mut u32, s: &State) {
    if s.loans.len() > MAX_LOANS {
        *budget = 0;
    }
    spend(budget, s.moved.len() + s.loans.len());
}

/// Mapa listo para modificarse. Si estaba compartido, la copia se descuenta de `budget`.
fn own<'m, K: Ord + Clone, V: Clone>(
    map: &'m mut Rc<BTreeMap<K, V>>,
    budget: &mut u32,
) -> &'m mut BTreeMap<K, V> {
    if Rc::strong_count(map) > 1 {
        spend(budget, map.len() * ENTRY_COST);
    }
    Rc::make_mut(map)
}

fn spend(budget: &mut u32, work: usize) {
    *budget = budget.saturating_sub(work.min(u32::MAX as usize) as u32);
}

/// Añade a `into` lo que le falta de `other`. Devuelve si había algo nuevo.
fn absorb<K: Ord + Clone, V: Clone>(
    into: &mut Rc<BTreeMap<K, V>>,
    other: &Rc<BTreeMap<K, V>>,
    budget: &mut u32,
) -> bool {
    if Rc::ptr_eq(into, other) {
        return false;
    }
    spend(budget, other.len() * ENTRY_COST);
    let new: Vec<(K, V)> = other
        .iter()
        .filter(|(k, _)| !into.contains_key(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if new.is_empty() {
        return false;
    }
    own(into, budget).extend(new);
    true
}

/// Cambia el nivel de los movimientos marcados con `from`.
fn relabel(moved: &mut Rc<BTreeMap<MoveKey, Moved>>, from: u32, to: u32, budget: &mut u32) {
    spend(budget, moved.len());
    if moved.values().any(|m| m.lap == from) {
        for m in own(moved, budget).values_mut().filter(|m| m.lap == from) {
            m.lap = to;
        }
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
    /// Pasar por un lugar sin leerlo: basta con que no se haya movido.
    Reach,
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
    /// Valores de `depth`, `live` y `temps` fuera del bucle.
    depth: u32,
    live: usize,
    temps: u32,
}

/// Lugar que examina un `match`.
#[derive(Clone, Copy)]
struct Subject<'a> {
    local: LocalId,
    path: &'a Path,
    place: &'a Place,
    /// Escrito `match &mut x`.
    mutable: bool,
}

struct Checker<'a> {
    types: &'a Types,
    f: &'a TFn,
    diags: &'a mut Diagnostics,
    /// `None`: código inalcanzable.
    state: Option<State>,
    depth: u32,
    local_depth: Vec<u32>,
    /// Variables declaradas que siguen vivas, y cuántas había al declarar cada una.
    live: usize,
    born: Vec<usize>,
    /// Capturas del patrón cuya guarda se está evaluando.
    guarded: Vec<LocalId>,
    /// Referencias por las que pasa un lugar cuyos índices se están evaluando.
    indexing: Vec<LocalId>,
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
            live: 0,
            born: vec![0; f.locals.len()],
            guarded: Vec::new(),
            indexing: Vec::new(),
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
        if run && *c.budget > 0 {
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
        let f = self.f;
        for &p in &f.params {
            // Lo que guarda un parámetro `&T` viene de quien llama: vive más que los demás.
            self.depth = !matches!(f.locals[p].ty, Ty::Ref(..)) as u32;
            self.declare(p);
        }
        self.depth = 1;
        self.block(&f.body);
        if *self.budget == 0 {
            self.diags.push(
                Diagnostic::error("S0008", f.span, "función demasiado compleja")
                    .label("el comprobador de préstamos ha agotado su límite")
                    .hint("reduce el anidamiento de bucles, usa menos referencias o divide la función"),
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
        self.born[l] = self.live;
        self.live += 1;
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

    /// Se va a recorrer el estado: lo descuenta. Sin presupuesto se deja de analizar, como en el
    /// código inalcanzable, para no seguir trabajando hasta el final de la función.
    fn scan(&mut self) {
        if let Some(s) = &self.state {
            charge(self.budget, s);
        }
        if *self.budget == 0 {
            self.state = None;
        }
    }

    fn forget(&mut self, l: LocalId) {
        self.scan();
        let Some(s) = &mut self.state else { return };
        let ended = |k: &LoanKey| k.owner == l || k.holder == Holder::Var(l);
        if s.moved.keys().any(|(o, _)| *o == l) {
            own(&mut s.moved, self.budget).retain(|(o, _), _| *o != l);
        }
        if s.loans.keys().any(ended) {
            own(&mut s.loans, self.budget).retain(|k, _| !ended(k));
        }
    }

    /// El temporal de un lugar tiene un solo uso: cuando acaba, lo que tenía prestado queda libre.
    fn release(&mut self, p: &Place) {
        let Root::Temp(l, _) = &p.root else { return };
        self.scan();
        let Some(s) = &mut self.state else { return };
        let held = |k: &LoanKey| k.holder == Holder::Var(*l);
        if s.loans.keys().any(held) {
            own(&mut s.loans, self.budget).retain(|k, _| !held(k));
        }
    }

    /// Ejecuta `f` en un ámbito nuevo. El resultado no puede apuntar a sus variables.
    fn scoped(&mut self, f: impl FnOnce(&mut Self) -> Prov) -> Prov {
        let mark = self.live;
        self.depth += 1;
        let prov = f(self);
        self.depth -= 1;
        let prov = self.leave(prov, self.depth);
        if self.live > mark {
            self.end_since(mark, self.temps);
            self.live = mark;
        }
        prov
    }

    /// Olvida las variables y los préstamos temporales posteriores a esas marcas.
    fn end_since(&mut self, live: usize, temps: u32) {
        self.scan();
        let Some(s) = &mut self.state else { return };
        let born = &self.born;
        let ended = |k: &LoanKey| {
            born[k.owner] >= live
                || match k.holder {
                    Holder::Var(h) => born[h] >= live,
                    Holder::Call(n) | Holder::Guard(n) => n > temps,
                }
        };
        if s.moved.keys().any(|(o, _)| born[*o] >= live) {
            own(&mut s.moved, self.budget).retain(|(o, _), _| born[*o] < live);
        }
        if s.loans.keys().any(ended) {
            own(&mut s.loans, self.budget).retain(|k, _| !ended(k));
        }
    }

    /// Saca un valor al ámbito `depth`: comprueba que sus dueños llegan vivos y olvida a los demás.
    fn leave(&mut self, prov: Prov, depth: u32) -> Prov {
        spend(self.budget, prov.len());
        for o in &prov {
            self.check_lifetime(o, depth);
        }
        prov.into_iter()
            .filter(|o| self.local_depth[o.owner] <= depth)
            .collect()
    }

    /// El dueño del préstamo debe vivir al menos hasta el ámbito `depth`.
    fn check_lifetime(&mut self, o: &Origin, depth: u32) {
        // A través de una referencia se presta lo apuntado, que ya figura con su propio dueño.
        let outlives = self.local_depth[o.owner] <= depth || !direct(&o.path);
        if outlives || self.state.is_none() {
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
        let mark = self.indexing.len();
        for proj in &p.proj {
            match &proj.kind {
                ProjKind::Index(i, _) => {
                    self.expr(i, false);
                }
                ProjKind::Deref(_) => self.indexing.extend(local),
                ProjKind::Field(_) => {}
            }
        }
        self.indexing.truncate(mark);
        local
    }

    fn access(&mut self, local: LocalId, path: &Path, p: &Place, how: Access) {
        self.checks = self.checks.saturating_add(1);
        self.scan();
        let Some(state) = &self.state else { return };
        let f = self.f;

        // 1. ¿Sigue teniendo valor?
        let hit = state.moved.iter().find(|((o, m), _)| {
            let relevant = if how == Access::Write {
                // Asignar entero lo que se movió es válido; asignar una parte, no.
                m.len() < path.len() && path.starts_with(m)
            } else {
                overlap(m, path)
            };
            *o == local && relevant
        });
        if let Some(((_, m), moved)) = hit {
            let d = self.use_after_move(local, path, p, how, m, *moved);
            self.diags.push(d);
            return;
        }
        if how == Access::Reach {
            return;
        }

        // 2. ¿Se puede modificar?
        if matches!(how, Access::Write | Access::Mut) && !self.check_mutable(local, path, p, how) {
            return;
        }
        if !matches!(how, Access::Read | Access::Shared) && self.guarded.contains(&local) {
            let what = self.show(local, path);
            let (code, verb) = if how == Access::Move {
                ("E0507", "mover")
            } else {
                ("E0510", "modificar")
            };
            let msg = format!("no se puede {verb} `{what}` en la guarda del `match`");
            self.diags.push(
                Diagnostic::error(code, p.span, msg)
                    .label("la guarda solo puede leer lo que captura el patrón")
                    .hint("hazlo en el cuerpo del brazo, cuando ya se ha elegido"),
            );
            return;
        }
        if how == Access::Write && path.is_empty() && self.indexing.contains(&local) {
            let what = self.show(local, path);
            self.diags.push(
                Diagnostic::error(
                    "E0510",
                    p.span,
                    format!("no se puede asignar a `{what}` dentro de un índice"),
                )
                .label("el array se alcanza a través de esta referencia")
                .hint("calcula el índice antes, en otra sentencia"),
            );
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
            let what = self.show(local, path);
            let kind = if k.mutable { "`&mut`" } else { "`&`" };
            let owner = self.show(local, &k.path);
            let in_guard = matches!(k.holder, Holder::Guard(_));
            let (code, msg, label) = match how {
                Access::Read | Access::Reach => (
                    "E0503",
                    format!("no se puede usar `{what}`: está prestado como `&mut`"),
                    "se usa mientras está prestado",
                ),
                Access::Write | Access::Mut if in_guard => (
                    "E0510",
                    format!("no se puede modificar `{what}` en la guarda del `match`"),
                    "el `match` aún lo está examinando",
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
            let taken = if in_guard {
                format!("el `match` examina aquí `{owner}`")
            } else {
                format!("`{owner}` se presta aquí con {kind}")
            };
            let hint = match k.holder {
                Holder::Var(h) if !f.locals[h].name.is_empty() => format!(
                    "el préstamo dura hasta el final del ámbito de `{}`; ciérralo antes con `{{ … }}`",
                    f.locals[h].name
                ),
                Holder::Var(_) => "el préstamo dura mientras se usa el valor temporal; guarda antes \
                    en una variable lo que necesites"
                    .to_owned(),
                Holder::Call(_) => "el préstamo dura hasta que termina la llamada; hazlo en dos \
                    sentencias"
                    .to_owned(),
                Holder::Guard(_) => "hazlo antes del `match` o en el cuerpo del brazo".to_owned(),
            };
            self.diags.push(
                Diagnostic::error(code, p.span, msg)
                    .label(label)
                    .also(*at, taken)
                    .hint(hint),
            );
        }
    }

    /// Error por usar `path` cuando `gone`, que lo solapa, ya se movió.
    fn use_after_move(
        &self,
        local: LocalId,
        path: &[Step],
        p: &Place,
        how: Access,
        gone: &[Step],
        moved: Moved,
    ) -> Diagnostic {
        let info = &self.f.locals[local];
        let (what, gone_name) = (self.show(local, path), self.show(local, gone));
        let verb = match how {
            Access::Write => "asignación a una parte de",
            Access::Shared | Access::Mut => "préstamo de",
            _ => "uso de",
        };
        let msg = format!("{verb} un valor movido: `{what}`");
        let mut d = Diagnostic::error("E0382", p.span, msg);
        d = if moved.lap > 0 {
            d.label("se movió en la vuelta anterior del bucle")
                .also(moved.at, "se mueve aquí, dentro de un bucle")
        } else {
            d.label(if gone.len() > path.len() {
                format!("`{gone_name}` ya se había movido")
            } else {
                "se usa después de haberse movido".to_owned()
            })
            .also(moved.at, format!("`{gone_name}` se movió aquí"))
        };
        d.hint(if how == Access::Write {
            format!("guarda el valor en una variable y vuelve a asignar `{gone_name}` entero")
        } else if let Ty::Ref(true, _) = info.ty {
            // No hay `&&mut T`: solo sirve prestar de nuevo lo apuntado.
            format!("en lugar de moverlo, vuelve a prestarlo en un bloque: `{{ let r = &mut *{gone_name}; … }}`")
        } else if moved.lap > 0 {
            "mueve el valor fuera del bucle, o presta con `&` en lugar de moverlo".to_owned()
        } else {
            let ty = self.types.show(&info.ty);
            format!("`{ty}` no es `Copy`: pásalo por referencia con `&` si quieres seguir usándolo")
        })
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
        let prov = self.read_place(p);
        self.release(p);
        prov
    }

    /// Cada uso de una constante es un valor nuevo que se puede mover, pero no uno de sus elementos.
    fn stuck_in_const(&self, p: &Place) -> bool {
        matches!(p.root, Root::Const(_))
            && p.proj.iter().any(|p| matches!(p.kind, ProjKind::Index(..)))
            && !self.types.is_rust_copy(&p.ty)
    }

    fn read_place(&mut self, p: &'a Place) -> Prov {
        let Some(local) = self.walk_place(p, false) else {
            if self.stuck_in_const(p) {
                self.diags.push(
                    Diagnostic::error(
                        "E0508",
                        p.span,
                        "no se puede mover un elemento fuera de un array constante",
                    )
                    .label(format!("`{}` no es `Copy`", self.types.show(&p.ty)))
                    .hint("préstalo con `&`, o copia por separado las partes que necesites"),
                );
            }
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
                    .hint(if self.can_be_copy(&p.ty) {
                        "préstalo con `&`, copia sus campos, o añade `#[derive(Clone, Copy)]` al tipo"
                    } else {
                        "préstalo con `&` o copia por separado las partes que necesites"
                    }),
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
        self.mark_moved(local, path, p.span);
        prov
    }

    /// ¿Bastaría con añadir `#[derive(Clone, Copy)]` al tipo?
    fn can_be_copy(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Struct(id) => {
                let mut fields = self.types.structs[*id].fields.iter();
                fields.all(|(_, t)| self.types.is_copy(t))
            }
            Ty::Enum(_) => true,
            _ => false,
        }
    }

    fn mark_moved(&mut self, local: LocalId, path: Path, at: Span) {
        if let Some(s) = &mut self.state {
            let moved = Moved { at, lap: 0 };
            own(&mut s.moved, self.budget)
                .entry((local, path))
                .or_insert(moved);
        }
    }

    fn lend(&mut self, holder: Holder, o: Origin) {
        spend(self.budget, ENTRY_COST);
        if let Some(s) = &mut self.state {
            let key = LoanKey {
                holder,
                owner: o.owner,
                path: o.path,
                mutable: o.mutable,
            };
            own(&mut s.loans, self.budget).entry(key).or_insert(o.span);
        }
    }

    fn held_by(&mut self, l: LocalId) -> Prov {
        self.scan();
        let Some(s) = &self.state else {
            return Vec::new();
        };
        s.loans
            .iter()
            .filter(|(k, _)| k.holder == Holder::Var(l))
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
        // `r = &mut *r`: quien tenía prestado `*r` era el valor que se sobrescribe.
        for o in prov.into_iter().filter(|o| o.owner != l) {
            self.check_lifetime(&o, self.local_depth[l]);
            self.lend(Holder::Var(l), o);
        }
    }

    fn borrow(&mut self, mutable: bool, p: &'a Place, span: Span, extend: bool) -> Prov {
        let prov = self.borrow_place(mutable, p, span, extend);
        if !extend {
            self.release(p);
        }
        prov
    }

    fn borrow_place(&mut self, mutable: bool, p: &'a Place, span: Span, extend: bool) -> Prov {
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
        self.origins(local, path, mutable, span)
    }

    /// Préstamos que arrastra una referencia a `path`.
    fn origins(&mut self, local: LocalId, path: Path, mutable: bool, span: Span) -> Prov {
        // A través de una referencia se heredan los préstamos que esta ya mantenía.
        let through = !direct(&path);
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
            let filled = |(o, m): &MoveKey| *o == local && m.starts_with(&path);
            if s.moved.keys().any(filled) {
                own(&mut s.moved, self.budget).retain(|k, _| !filled(k));
            }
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

    /// Añade a `into` los préstamos de otro camino que aún no tiene: en un `match` con muchos
    /// brazos casi todos se repiten.
    fn gather(&mut self, into: &mut Prov, more: Prov) {
        if into.is_empty() || more.is_empty() {
            into.extend(more);
            return;
        }
        spend(self.budget, (into.len() + more.len()) * ENTRY_COST);
        let key = |o: &Origin| (o.owner, o.path.clone(), o.mutable);
        let known: BTreeSet<_> = into.iter().map(key).collect();
        into.extend(more.into_iter().filter(|o| !known.contains(&key(o))));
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

    /// Une dos caminos que llegan al mismo punto. Devuelve si `other` aportaba algo.
    fn merge(&mut self, into: &mut Option<State>, other: Option<State>) -> bool {
        if *self.budget == 0 {
            return false;
        }
        match (into.as_mut(), other) {
            (_, None) => false,
            (None, other) => {
                *into = other;
                true
            }
            (Some(a), Some(b)) => {
                let moved = absorb(&mut a.moved, &b.moved, self.budget);
                absorb(&mut a.loans, &b.loans, self.budget) || moved
            }
        }
    }

    /// Analiza el cuerpo de un bucle hasta que el estado de entrada se estabiliza.
    /// `body` devuelve `true` si el bucle puede terminar por su condición.
    fn repeat(&mut self, mut body: impl FnMut(&mut Self) -> Option<State>) -> Prov {
        let mut entry = self.state.clone();
        let mut exit: Option<State> = None;
        let mut prov = Vec::new();
        let level = self.loops.len() as u32 + 1;
        // El estado solo crece, así que termina; el presupuesto acota el peor caso.
        while *self.budget > 0 {
            self.loops.push(LoopCx {
                depth: self.depth,
                live: self.live,
                temps: self.temps,
                ..Default::default()
            });
            self.state = entry.clone();
            let on_condition = body(self);
            let mut back = self.state.take();
            let cx = self.loops.pop().unwrap_or_default();
            self.merge(&mut back, cx.continues);
            exit = on_condition;
            self.merge(&mut exit, cx.breaks);
            prov = cx.prov;
            if let Some(s) = &mut back {
                relabel(&mut s.moved, 0, level, self.budget);
            }
            if !self.merge(&mut entry, back) {
                break;
            }
        }
        if let Some(s) = &mut exit {
            relabel(&mut s.moved, level, 0, self.budget);
        }
        self.state = exit;
        prov
    }

    /// Sale del bucle o vuelve a su principio: acaba lo que empezó dentro de él.
    fn jump(&mut self, is_break: bool, prov: Prov) {
        if self.state.is_none() {
            return;
        }
        let Some(mut l) = self.loops.pop() else {
            return;
        };
        let prov = self.leave(prov, l.depth);
        self.end_since(l.live, l.temps);
        let state = self.state.take();
        if is_break {
            self.gather(&mut l.prov, prov);
            self.merge(&mut l.breaks, state);
        } else {
            self.merge(&mut l.continues, state);
        }
        self.loops.push(l);
    }

    fn all(&mut self, args: &'a [TExpr]) {
        // Los préstamos de cada argumento siguen vivos mientras se evalúan los siguientes.
        let mark = self.temps;
        for a in args {
            for o in self.expr(a, false) {
                self.temps += 1;
                self.lend(Holder::Call(self.temps), o);
            }
        }
        if self.temps > mark {
            self.end_since(self.live, mark);
        }
    }

    /// Analiza una expresión. `extend`: es el valor directo de un `let`.
    fn expr(&mut self, e: &'a TExpr, extend: bool) -> Prov {
        if *self.budget == 0 || self.diags.full() {
            return Vec::new();
        }
        spend(self.budget, NODE_COST);
        match &e.kind {
            TExprKind::Int(_) | TExprKind::Str(_) | TExprKind::Unit => {}
            TExprKind::Read(p) => return self.read(p),
            TExprKind::Discard(p) => {
                if let Some(l) = self.walk_place(p, false) {
                    // Solo importa que exista el array que se indexa.
                    let path = self.steps(p);
                    if let Some(i) = path.iter().rposition(|s| *s == Step::Index) {
                        self.access(l, &path[..i].into(), p, Access::Reach);
                    }
                }
                self.release(p);
            }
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
                let mut out = start;
                self.merge(&mut out, after);
                self.state = out;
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
                        self.gather(&mut prov, p);
                        self.merge(&mut out, other);
                    }
                    None => {
                        self.merge(&mut out, start);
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
        let (place, borrow) = match s {
            Scrutinee::Value(v) => match &v.kind {
                TExprKind::Read(p) => (Some(p), None),
                _ => {
                    self.expr(v, false);
                    (None, None)
                }
            },
            Scrutinee::Place(p, borrow) => (Some(p), *borrow),
        };
        let mut path: Path = Rc::from([]);
        let mut local = None;
        if let Some(p) = place {
            local = self.walk_place(p, false);
            path = self.steps(p);
            let how = match borrow {
                None => Access::Read,
                Some(false) => Access::Shared,
                Some(true) => Access::Mut,
            };
            if let Some(l) = local {
                self.access(l, &path, p, how);
            } else if self.stuck_in_const(p) {
                let whole = |p: &TPat| matches!(p, TPat::Bind(_));
                if arms.iter().any(|a| a.pats.iter().any(whole)) {
                    self.whole_capture(p.span);
                }
            }
        }
        let subject = place.zip(local).map(|(place, local)| Subject {
            local,
            path: &path,
            place,
            mutable: borrow == Some(true),
        });
        // Cada brazo parte del estado en el que los anteriores no se han elegido.
        let mut start = self.state.take();
        let mut out: Option<State> = None;
        let mut prov = Vec::new();
        for a in arms {
            if let Some(g) = &a.guard {
                // Si el patrón no encaja, la guarda ni se evalúa. Con varias alternativas se puede
                // repetir, y cada vez un préstamo puede pasar a otra variable, como en un bucle.
                for _ in 0..a.pats.len() {
                    self.state = start.clone();
                    self.guard(g, &a.pats, subject);
                    let failed = self.state.take();
                    if !self.merge(&mut start, failed) {
                        break;
                    }
                }
            }
            let (end, p) = self.branch(&start, |c| {
                c.scoped(|c| {
                    for pat in &a.pats {
                        c.bind(pat, subject, false);
                    }
                    if let Some(p) = place {
                        c.release(p);
                    }
                    c.expr(&a.body, false)
                })
            });
            self.gather(&mut prov, p);
            self.merge(&mut out, end);
        }
        self.state = out;
        prov
    }

    /// Evalúa una guarda. Mientras tanto el valor examinado sigue prestado al `match` y de lo que
    /// captura el patrón solo se puede leer: el movimiento llega después, si la guarda se cumple.
    fn guard(&mut self, g: &'a TExpr, pats: &'a [TPat], subject: Option<Subject<'_>>) {
        self.scoped(|c| {
            let (bound, mark) = (c.guarded.len(), c.temps);
            for pat in pats {
                c.bind(pat, subject, true);
            }
            if let Some(s) = subject {
                c.temps += 1;
                let o = Origin {
                    owner: s.local,
                    path: s.path.clone(),
                    mutable: s.mutable,
                    span: s.place.span,
                };
                c.lend(Holder::Guard(c.temps), o);
            }
            c.expr(g, false);
            c.end_since(c.live, mark);
            c.guarded.truncate(bound);
            Vec::new()
        });
    }

    fn whole_capture(&mut self, at: Span) {
        self.diags.push(
            Diagnostic::error("E0507", at, "no se puede mover fuera de aquí")
                .label("un brazo captura el valor completo")
                .hint("usa `_` en lugar de un nombre"),
        );
    }

    fn bind(&mut self, pat: &TPat, subject: Option<Subject<'_>>, in_guard: bool) {
        match pat {
            TPat::Variant(_, Some(inner)) => {
                if let TPat::Bind(l) = **inner {
                    self.declare(l);
                    return;
                }
                self.bind(inner, subject, in_guard);
            }
            TPat::Bind(l) => {
                self.declare(*l);
                let ty = &self.f.locals[*l].ty;
                let (Some(s), false) = (subject, self.types.is_copy(ty)) else {
                    return;
                };
                if in_guard {
                    self.guarded.push(*l);
                    return;
                }
                // Capturar un enum entero lo mueve.
                if s.path.iter().any(|s| !matches!(s, Step::Field(_))) {
                    self.whole_capture(s.place.span);
                    return;
                }
                self.access(s.local, s.path, s.place, Access::Move);
                let shown = self.show(s.local, s.path);
                self.event(
                    EventKind::Move,
                    s.local,
                    s.place.span,
                    format!("`{shown}` se mueve al patrón"),
                );
                self.mark_moved(s.local, s.path.clone(), s.place.span);
            }
            TPat::BindRef(l, mutable) => {
                self.declare(*l);
                let Some(s) = subject else { return };
                if in_guard {
                    self.guarded.push(*l);
                } else {
                    let (how, kind) = if *mutable {
                        (Access::Mut, EventKind::BorrowMut)
                    } else {
                        (Access::Shared, EventKind::BorrowShared)
                    };
                    self.access(s.local, s.path, s.place, how);
                    let shown = self.show(s.local, s.path);
                    self.event(
                        kind,
                        s.local,
                        s.place.span,
                        format!("el patrón presta el dato de `{shown}`"),
                    );
                }
                let prov = self.origins(s.local, s.path.clone(), *mutable, s.place.span);
                self.hold(*l, prov);
            }
            TPat::Wild | TPat::Range(..) | TPat::Variant(_, None) => {}
        }
    }
}

/// Valor formado solo por literales: siempre es el mismo.
pub(crate) fn is_literal(e: &TExpr) -> bool {
    match &e.kind {
        TExprKind::Int(_) | TExprKind::Str(_) => true,
        TExprKind::Unary(_, a) | TExprKind::Cast(a) | TExprKind::Repeat(a, _) => is_literal(a),
        TExprKind::Array(v) => v.iter().all(is_literal),
        TExprKind::Struct(_, f) => f.iter().all(|(_, e)| is_literal(e)),
        TExprKind::Enum(_, _, p) => p.as_ref().is_none_or(|e| is_literal(e)),
        _ => false,
    }
}
