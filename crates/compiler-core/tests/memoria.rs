//! Variables que comparten sitio, referencias y agregados por valor.
//!
//! `ir::run` avisa si se lee una variable después de escribir en otra que podría ocupar su sitio, así
//! que estos programas comprueban la vida de cada una aunque el resultado salga bien por casualidad.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Rng;
use compiler_core::backend::TargetArch;
use compiler_core::devices::{Outcome, TrapKind, Verdict};
use compiler_core::diag::render;
use compiler_core::{compile, eval, ir, vm};
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};

/// Ejecuta en el intérprete, en la IR y en el emulador, y comprueba que coinciden.
fn same(src: &str, t: TargetArch, level: u8) -> Option<Outcome> {
    let c = compile(src, t, level);
    let (Some(p), Some(out)) = (&c.program, &c.output) else {
        let full = c.diagnostics.iter().any(|d| d.code == "T0002");
        assert!(full, "{src}\n{}", render(&c.diagnostics, src, "t.rs"));
        return None;
    };
    let expected = eval::run(p, t.platform(), 5_000_000);
    let m = c.ir_after.as_ref().unwrap();
    for (engine, got) in [
        ("IR", ir::run(m, t.platform(), 20_000_000)),
        ("VM", vm::run(out, 50_000_000).outcome),
    ] {
        assert!(
            matches!(got.compare(&expected), Verdict::Match),
            "{engine} {t:?} -O{level}: {} {:?}, no {} {:?}\n{src}\n{}",
            got.ret,
            got.trap,
            expected.ret,
            expected.trap,
            ir::dump(m).0
        );
    }
    Some(expected)
}

fn returns(src: &str, targets: &[TargetArch], value: i32) {
    for t in targets {
        for level in 0..3 {
            let got = same(src, *t, level).map(|o| o.ret);
            assert_eq!(got, Some(value), "{t:?} -O{level}\n{src}");
        }
    }
}

const ALL: &[TargetArch] = &TargetArch::ALL;
const RV32: &[TargetArch] = &[TargetArch::Rv32im];

#[test]
fn el_literal_prestado_vive_tanto_como_la_referencia() {
    let bodies = [
        (
            "let mut r = &5; { r = &7; } let a = 100; let q = &a; *q + *r",
            107,
        ),
        (
            "let r = { let z = 4; if z > 3 { &6 } else { &7 } }; let y = 2; let q = &y; *r * 10 + *q",
            62,
        ),
        (
            "let mut r = &1; { let z = &[1, 2, 3]; r = &z[2]; } let y = [2; 3]; *r * 10 + y[1]",
            32,
        ),
        // La vuelta siguiente usa el literal de la anterior.
        (
            "let mut r = &1; let mut s = 0; for i in 0..4 { { let b = [i; 3]; s = s * 3 + *r + b[1]; } \
             if i == 1 { r = &-5; } } s",
            34,
        ),
        (
            "let mut e = &E::A; { e = &E::B(7); } let y = [2; 3]; f(e) * 10 + y[0]",
            72,
        ),
    ];
    let head = "enum E { A, B(i32) } fn f(e: &E) -> i32 { match e { E::B(x) => *x, _ => 0 } }";
    for (body, value) in bodies {
        returns(&format!("{head} fn main() -> i32 {{ {body} }}"), ALL, value);
    }
}

#[test]
fn el_literal_de_un_argumento_libera_su_sitio() {
    // 4 palabras por llamada: no caben a la vez en `dmem`.
    let calls: String = (0..90)
        .map(|i| format!("x += s(&[{i}, 1, 2, 3]);"))
        .collect();
    let src = format!(
        "fn s(a: &[i32; 4]) -> i32 {{ a[0] + a[3] }} fn main() -> i32 {{ let mut x = 0; {calls} x }}"
    );
    for t in TargetArch::ALL {
        assert!(compile(&src, t, 0)
            .diagnostics
            .iter()
            .all(|d| d.code != "T0002"));
    }
    returns(&src, RV32, 90 * 89 / 2 + 270);
}

#[test]
fn integrar_una_funcion_que_aun_llama_a_otra() {
    let src =
        "fn h(n: i32) -> i32 { let a = [n; 40]; let mut s = 0; for i in 0..40 { s += a[i]; } s }\n\
        fn k(n: i32) -> i32 { if n > 0 { g([n; 40], n - 1) } else { 0 } }\n\
        fn g(p: [i32; 40], n: i32) -> i32 { let x = h(9); let mut s = x; \
        for i in 0..40 { s = s * 3 + p[i]; } s + k(n) }\n\
        fn main() -> i32 { k(0) + g([1; 40], 0) }";
    returns(src, RV32, -378_641_800);
}

#[test]
fn el_valor_asignado_se_lee_antes_que_el_indice() {
    let src = "#[derive(Clone, Copy)] struct C { x: i32 } fn g(c: &mut C) -> i32 { c.x = 9; 0 }\n\
        fn main() -> i32 { let mut y = C { x: 1 }; let mut v = [y; 1]; v[g(&mut y)] = y; \
        v[0].x * 10 + y.x }";
    returns(src, ALL, 19);
}

#[test]
fn la_guarda_se_repite_con_cada_alternativa() {
    let guard = |arms: &str| format!("fn main() -> i32 {{ let mut n = 0; let r = {arms}; r + n }}");
    let cases = [
        ("match 1 { 1 | _ if { n += 1; n == 2 } => 50, _ => 0 }", 52),
        ("match 1 { 1 | 0..=3 | _ if { n += 1; false } => 50, _ => 0 }", 3),
        ("match 9 { 1 | 0..=3 | _ if { n += 1; false } => 50, _ => 0 }", 1),
        // Tras una alternativa que siempre encaja también se prueban las demás.
        ("match 1 { _ | 1 | 2 if { n += 1; n == 2 } => 50, _ => 0 }", 52),
        ("match 1 { 1 | 1 if { n += 1; n == 3 } => 50, 1 | _ if { n += 1; n == 4 } => 60, _ => 0 }", 64),
    ];
    for (arms, value) in cases {
        returns(&guard(arms), ALL, value);
    }
    let variants = "enum E { A, B(i32) } fn main() -> i32 { let mut n = 0; let e = E::B(2); \
        match e { E::A | E::B(2) | E::B(5) | E::B(1..=3) if { n += 1; false } => 50, _ => n } }";
    returns(variants, ALL, 2);
}

#[test]
fn la_guarda_repetida_no_puede_mover() {
    let src = "fn f(a: [i32; 2]) -> bool { a[0] > 5 }\n\
        fn main() -> i32 { let a = [1, 2]; match 1 { 1 | _ if f(a) => 1, _ => 0 } }";
    let c = compile(src, TargetArch::Rv32im, 0);
    assert!(c.diagnostics.iter().any(|d| d.code == "E0382"));
    let one = src.replace("1 | _ if", "1 if");
    returns(&one, RV32, 0);
}

#[test]
fn los_valores_que_esperan_tienen_un_limite() {
    // Cada nivel guarda 16384 palabras mientras llama al siguiente.
    let head =
        "const A: [i32; 16384] = [1; 16384]; fn f(a: [i32; 16384], z: i32) -> i32 { a[0] + z }";
    let bodies = [
        "fn g(n: i32) -> i32 { if n == 0 { 0 } else { f(A, g(n - 1)) } } fn main() -> i32 { g(N) }",
        "fn g(v: &mut [[i32; 16384]; 1], n: i32) -> i32 { if n > 0 { v[g(v, n - 1)] = A; } 0 } \
         fn main() -> i32 { let mut v = [A]; g(&mut v, N) }",
    ];
    for body in bodies {
        let run = |n: &str| {
            let c = compile(
                &format!("{head} {}", body.replace('N', n)),
                TargetArch::Rv32im,
                0,
            );
            let p = c.program.unwrap_or_else(|| panic!("{:?}", c.diagnostics));
            eval::run(&p, TargetArch::Rv32im.platform(), 30_000_000).trap
        };
        assert_eq!(run("9"), None);
        assert_eq!(run("900").unwrap().kind, TrapKind::StackOverflow);
    }
}

// --- Programas aleatorios ------------------------------------------------------

/// Genera programas con temporales, referencias que cambian de destino y agregados por valor.
struct Gen {
    rng: Rng,
    /// Con recursión mutua, que los *soft-cores* no admiten.
    recursive: bool,
    names: usize,
    loops: usize,
    ints: Vec<String>,
    /// Arrays que se mueven y se vuelven a asignar.
    arrays: Vec<String>,
    points: Vec<String>,
    /// Variables que nunca cambian: las referencias pueden apuntar a las anteriores a ellas.
    fixed: Vec<String>,
    /// Nombre y cuántas `fixed` había al declararla.
    refs: Vec<(String, usize)>,
}

const HEAD: &str = "#[derive(Clone, Copy)] struct P { x: i32, y: i32 }
enum E { A, B(i32) }
const K: [i32; 4] = [4, 3, 2, 1];
fn mk(a: i32, b: i32) -> [i32; 4] { [a, b, a + b, a - b] }
fn rot(a: [i32; 4]) -> [i32; 4] { [a[1], a[2], a[3], a[0]] }
fn inc(mut a: [i32; 4], k: i32) -> [i32; 4] { a[(k) & 3] += k; a }
fn at(a: &[i32; 4], i: i32) -> i32 { a[(i) & 3] }
fn sum(a: [i32; 4], b: [i32; 4], k: i32) -> i32 { a[0] + b[1] * 2 + a[3] + b[2] + k }
fn pt(a: i32) -> P { P { x: a, y: a + 1 } }
fn bump(p: &mut P) -> i32 { p.x += 1; p.y ^= p.x; p.y }
fn pay(e: &E) -> i32 { match e { E::B(x) => *x, E::A => 1 } }
fn pair(a: P, b: P) -> i32 { a.x * 2 + b.y }
";
/// `big` ocupa demasiado para integrarla en `rc`, que está en un ciclo y no tiene variables
/// propias. `main` entra en el ciclo por `rb`, así que `rc` y `ra` sí se integran en ella.
const CYCLE: &str = "fn big(n: i32) -> i32 { let mut a = [n; 20]; for i in 0..20 { a[i] += i * n; } a[(n) & 3] + a[17] }
fn rb(n: i32) -> i32 { if n > 0 { rc([n; 4], n - 1) - ra([n + 1; 4], n - 2) } else { 2 } }
fn rc(p: [i32; 4], n: i32) -> i32 { let x = big(n + 1); x + p[(x) & 3] * 5 + rb(n) }
fn ra(p: [i32; 4], n: i32) -> i32 { let t = sum(mk(n, 7), rot(mk(3, n)), 1); t * 3 + p[2] + p[(n) & 3] + rb(n) }
";

impl Gen {
    fn program(seed: u64, recursive: bool) -> String {
        let mut g = Gen {
            rng: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            recursive,
            names: 0,
            loops: 0,
            ints: vec!["n".into()],
            arrays: vec!["m".into()],
            points: vec!["p".into()],
            fixed: vec!["K".into()],
            refs: vec![("r".into(), 1)],
        };
        let count = 3 + g.rng.below(5);
        let body = g.stmts(count, 2);
        let last = g.int(2);
        format!(
            "{HEAD}{}fn main() -> i32 {{ let mut n = {}; let mut m = [1, 2, 3, 4]; let mut p = pt(5); \
             let mut r = &K;\n{body}print_i32(n); print_i32(at(r, 1)); \
             p.x ^ m[0] ^ m[3] ^ {last} }}\n",
            if recursive { CYCLE } else { "" },
            if recursive { "rb(0)" } else { "2" }
        )
    }

    fn name(&mut self) -> String {
        self.names += 1;
        format!("v{}", self.names)
    }

    fn block(&mut self, count: usize, depth: usize) -> String {
        let marks = [&self.ints, &self.arrays, &self.points, &self.fixed].map(Vec::len);
        let refs = self.refs.len();
        let out = self.stmts(count, depth);
        self.ints.truncate(marks[0]);
        self.arrays.truncate(marks[1]);
        self.points.truncate(marks[2]);
        self.fixed.truncate(marks[3]);
        self.refs.truncate(refs);
        out
    }

    fn stmts(&mut self, count: usize, depth: usize) -> String {
        (0..count).map(|_| self.stmt(depth)).collect()
    }

    fn stmt(&mut self, depth: usize) -> String {
        let choice = self.rng.below(if depth == 0 { 11 } else { 16 });
        let (n, v) = (self.rng.pick(&self.ints).clone(), self.name());
        match choice {
            0 => {
                let e = self.int(3);
                self.ints.push(v.clone());
                format!("let mut {v} = {e};\n")
            }
            1 | 2 => {
                let op = *self.rng.pick(&["=", "+=", "^="]);
                format!("{n} {op} {};\n", self.int(3))
            }
            3 => {
                let e = self.array(2);
                let fixed = self.rng.chance(60);
                let list = if fixed {
                    &mut self.fixed
                } else {
                    &mut self.arrays
                };
                list.push(v.clone());
                format!("let {}{v} = {e};\n", if fixed { "" } else { "mut " })
            }
            4 => {
                let a = self.rng.pick(&self.arrays).clone();
                match self.rng.below(3) {
                    0 => format!("{a} = rot(rot({a}));\n"),
                    1 => format!("{a} = inc({a}, {});\n", self.literal()),
                    _ => format!("{a} = {};\n", self.array(2)),
                }
            }
            5 => {
                let a = self.rng.pick(&self.arrays).clone();
                format!("{a}[({}) & 3] = {};\n", self.int(1), self.int(2))
            }
            6 => {
                let e = self.shared(self.fixed.len());
                self.refs.push((v.clone(), self.fixed.len()));
                format!("let mut {v} = {e};\n")
            }
            7 | 8 => {
                let (r, seen) = self.rng.pick(&self.refs).clone();
                format!("{r} = {};\n", self.shared(seen))
            }
            9 => {
                let p = self.point();
                self.points.push(v.clone());
                format!("let mut {v} = {p};\n")
            }
            10 => {
                // El índice cambia el valor que se está guardando.
                let p = self.rng.pick(&self.points).clone();
                format!(
                    "let mut {v} = [{p}; 4]; {v}[(bump(&mut {p})) & 3] = {p}; {n} += {v}[2].x + {v}[1].y;\n"
                )
            }
            11 | 12 => {
                let inner = 1 + self.rng.below(4);
                format!("{{\n{}}}\n", self.block(inner, depth - 1))
            }
            13 => {
                let c = self.int(2);
                let (a, b) = (1 + self.rng.below(3), 1 + self.rng.below(2));
                let (then, els) = (self.block(a, depth - 1), self.block(b, depth - 1));
                format!("if {c} > 2 {{\n{then}}} else {{\n{els}}}\n")
            }
            _ if self.loops < 2 => {
                self.loops += 1;
                let count = 1 + self.rng.below(4);
                let body = self.block(count, depth - 1);
                self.loops -= 1;
                let laps = 2 + self.rng.below(2);
                format!("for {v} in 0..{laps} {{\nn += {v};\n{body}}}\n")
            }
            _ => String::new(),
        }
    }

    fn literal(&mut self) -> String {
        match self.rng.below(12) {
            0 => "-7".into(),
            k => k.to_string(),
        }
    }

    /// Referencia a un array: un literal, otra referencia o una de las `seen` primeras fijas.
    fn shared(&mut self, seen: usize) -> String {
        match self.rng.below(6) {
            0 | 1 => format!("&{}", self.rng.pick(&self.fixed[..seen]).clone()),
            2 => {
                let old: Vec<_> = self.refs.iter().filter(|r| r.1 <= seen).collect();
                format!("&*{}", self.rng.pick(&old).0)
            }
            3 => {
                let l: Vec<String> = (0..4).map(|_| self.literal()).collect();
                format!("{{ let c = &[{}]; c }}", l.join(", "))
            }
            _ => {
                let l: Vec<String> = (0..4).map(|_| self.literal()).collect();
                format!("&[{}]", l.join(", "))
            }
        }
    }

    fn array(&mut self, depth: usize) -> String {
        if depth == 0 {
            return format!("[{}, {}, 1, 2]", self.literal(), self.int(0));
        }
        let d = depth - 1;
        match self.rng.below(4) {
            0 => format!("[{}; 4]", self.int(d)),
            1 => format!("rot({})", self.array(d)),
            2 => format!("inc({}, {})", self.array(d), self.int(d)),
            _ => format!("mk({}, {})", self.int(d), self.int(d)),
        }
    }

    fn point(&mut self) -> String {
        match self.rng.below(3) {
            0 => format!("pt({})", self.int(1)),
            1 => format!("P {{ y: {}, x: {} }}", self.int(1), self.int(1)),
            _ => self.rng.pick(&self.points).clone(),
        }
    }

    fn int(&mut self, depth: usize) -> String {
        if depth == 0 {
            return match self.rng.below(5) {
                0 => self.literal(),
                1 => format!("{}.y", self.rng.pick(&self.points)),
                2 => format!("{}[2]", self.rng.pick(&self.arrays)),
                _ => self.rng.pick(&self.ints).clone(),
            };
        }
        let d = depth - 1;
        match self.rng.below(16) {
            0 | 1 => {
                let r = self.rng.pick(&self.refs).0.clone();
                format!("at({r}, {})", self.int(d))
            }
            2 => format!("at(&{}, {})", self.array(d), self.int(d)),
            3 => format!("at({}, {})", self.shared(1), self.int(d)),
            4 => format!("sum({}, {}, {})", self.array(d), self.array(d), self.int(d)),
            5 => format!("bump(&mut {})", self.rng.pick(&self.points)),
            6 => {
                let (a, b) = (self.point(), self.point());
                format!("pair({a}, {b})")
            }
            7 => format!("pay(&E::B({}))", self.int(d)),
            8 => format!("{{ let t = {}; t[1] - t[3] }}", self.array(d)),
            9 => {
                let n = self.rng.pick(&self.ints).clone();
                format!(
                    "(match 1 + {} {{ {} | 0..=9 | _ if {{ {n} += 1; {n} & 1 == 0 }} => {}, _ => {} }})",
                    self.int(d),
                    self.rng.below(4),
                    self.int(d),
                    self.int(d)
                )
            }
            10 if self.recursive => format!("rb(({}) & 3)", self.int(d)),
            12 if self.recursive => format!("rc({}, 0)", self.array(d)),
            11 => format!(
                "(if {} < 3 {{ {} }} else {{ {} }})",
                self.int(d),
                self.int(d),
                self.int(d)
            ),
            _ => {
                let op = *self.rng.pick(&["+", "-", "^"]);
                let mut out = String::new();
                let _ = write!(out, "({} {op} {})", self.int(d), self.int(d));
                out
            }
        }
    }
}

#[test]
fn programas_aleatorios() {
    let n: u64 = std::env::var("FUZZ").map_or(300, |v| v.parse().unwrap());
    let start: u64 = std::env::var("SEED").map_or(1, |v| v.parse().unwrap());
    let run = AtomicU64::new(0);
    std::thread::scope(|s| {
        for t in 0..2 {
            let run = &run;
            s.spawn(move || {
                for seed in (start + t..start + n).step_by(2) {
                    let recursive = seed % 3 != 0;
                    let src = Gen::program(seed, recursive);
                    for t in if recursive { RV32 } else { ALL } {
                        for level in 0..3 {
                            let done = same(&src, *t, level).is_some();
                            run.fetch_add(done as u64, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
    let run = run.into_inner();
    assert!(run > 3 * n, "solo {run} ejecuciones de {n} programas");
}
