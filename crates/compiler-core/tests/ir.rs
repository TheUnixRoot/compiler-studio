//! Bajada a IR y optimizador: todos los niveles equivalen al intérprete de referencia.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use common::{Gen, BATTERY, BATTERY_RV32};
use compiler_core::devices::{Platform, Verdict};
use compiler_core::diag::{render, Diagnostic};
use compiler_core::ir::{self, Inst, Module};
use compiler_core::opt::{optimize, Config};
use compiler_core::{check, eval, lower};

fn module(src: &str) -> Module {
    let c = check(src);
    let shown = render(&c.diagnostics, src, "t.rs");
    let p = c
        .program
        .unwrap_or_else(|| panic!("no compila:\n{src}\n{shown}"));
    let m = lower::lower(&p);
    ir::verify(&m).unwrap();
    m
}

const CONFIGS: [(u8, bool); 6] = [
    (0, false),
    (1, false),
    (2, false),
    (0, true),
    (1, true),
    (2, true),
];

/// Compara el oráculo con la IR en todos los niveles. Devuelve si la ejecución fue concluyente.
fn equivalent(name: &str, src: &str) -> bool {
    let c = check(src);
    let shown = render(&c.diagnostics, src, "t.rs");
    let Some(p) = c.program else {
        // El generador puede escribir un índice constante fuera de rango: rechazarlo es correcto.
        let expected = |d: &Diagnostic| !d.is_error() || d.code == "E0080";
        assert!(
            c.diagnostics.iter().all(expected),
            "{name} no compila:\n{src}\n{shown}"
        );
        return false;
    };
    let oracle = eval::run(&p, Platform::Soc, 2_000_000);
    let raw = module(src);
    let mut conclusive = false;
    for (level, no_calls) in CONFIGS {
        let mut m = raw.clone();
        optimize(&mut m, Config { level, no_calls });
        if let Err(e) = ir::verify(&m) {
            panic!("{name} -O{level} {no_calls}: {e}\n{src}");
        }
        let got = ir::run(&m, Platform::Soc, 20_000_000);
        match got.compare(&oracle) {
            Verdict::Match => conclusive = true,
            Verdict::Inconclusive(_) => {}
            Verdict::Mismatch(why) => panic!(
                "{name} -O{level} sin_llamadas={no_calls}: {why}\n{src}\n{}\n{:?}\n{:?}\n{:?}",
                ir::dump(&m).0,
                got.trap,
                got.devices.console(),
                oracle.devices.console(),
            ),
        }
    }
    conclusive
}

#[test]
fn bateria() {
    for (name, src) in BATTERY.iter().chain(BATTERY_RV32) {
        assert!(equivalent(name, src), "{name} no es concluyente");
    }
}

#[test]
fn programas_aleatorios() {
    let n: u64 = std::env::var("FUZZ").map_or(1500, |v| v.parse().unwrap());
    let start: u64 = std::env::var("SEED").map_or(1, |v| v.parse().unwrap());
    let threads = 4;
    let good = AtomicU64::new(0);
    std::thread::scope(|s| {
        for t in 0..threads {
            let good = &good;
            s.spawn(move || {
                for seed in (start + t..start + n).step_by(threads as usize) {
                    let src = Gen::program(seed, true);
                    if equivalent(&format!("semilla {seed}"), &src) {
                        good.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    let good = good.into_inner();
    assert!(
        good * 10 > n * 8,
        "solo {good} de {n} programas concluyentes"
    );
}

fn calls(m: &Module, f: &str) -> usize {
    let id = m.fns.iter().position(|x| &*x.name == f);
    let hit = |i: &&ir::Instr| matches!(i.inst, Inst::Call { f, .. } if Some(f) == id);
    m.fns.iter().flat_map(|f| f.insts()).filter(hit).count()
}

#[test]
fn fibonacci_de_cola_no_llama() {
    let src = BATTERY.iter().find(|b| b.0 == "fib_cola").unwrap().1;
    let mut m = module(src);
    assert_eq!(calls(&m, "fib"), 2);
    let s = optimize(
        &mut m,
        Config {
            level: 2,
            no_calls: false,
        },
    );
    assert_eq!(
        m.fns
            .iter()
            .flat_map(|f| f.insts())
            .filter(|i| matches!(i.inst, Inst::Call { .. }))
            .count(),
        0
    );
    assert!(
        s.passes
            .iter()
            .any(|p| p.name.contains("TCO") && p.changes == 1),
        "{s:?}"
    );
    assert!(s.after < s.before, "{s:?}");
    // A -O1 la recursión sigue ahí.
    let mut m = module(src);
    optimize(
        &mut m,
        Config {
            level: 1,
            no_calls: false,
        },
    );
    assert_eq!(calls(&m, "fib"), 2);
}

#[test]
fn constantes_y_codigo_muerto_desaparecen() {
    let mut m = module(
        "fn main() -> i32 { let a = 6 * 7; let _b = a * 2 + 0; let c = (a & 0) + a; if c > 100 { print_i32(1); } let v = [1, 2, 3]; c + v[2] - 3 }",
    );
    optimize(
        &mut m,
        Config {
            level: 1,
            no_calls: false,
        },
    );
    assert_eq!(m.fns.len(), 1);
    assert_eq!(m.size(), 1, "{}", ir::dump(&m).0);
    assert_eq!(
        m.fns[0].blocks[0].term,
        ir::Term::Ret(Some(ir::Operand::Imm(42)))
    );
}

#[test]
fn los_indices_de_un_for_no_se_comprueban() {
    let mut m = module("fn main() -> i32 { let mut a = [0; 8]; for i in 0..8 { a[i] = i * i; } let mut s = 0; for i in 0..a.len() { s += a[i]; } s }");
    optimize(
        &mut m,
        Config {
            level: 1,
            no_calls: false,
        },
    );
    let checks = m.fns[0]
        .insts()
        .filter(|i| matches!(i.inst, Inst::Bounds { .. }));
    assert_eq!(checks.count(), 0, "{}", ir::dump(&m).0);
}

#[test]
fn un_indice_que_siempre_falla_corta_el_bloque() {
    // Lo que sigue a la comprobación no se ejecuta, pero tampoco puede leer un registro sin definir.
    let src = "fn main() -> i32 { let mut a = [3, 4]; for i in -2..-1 { a[i] += 5; } a[0] }";
    assert!(equivalent("índice negativo", src));
}
