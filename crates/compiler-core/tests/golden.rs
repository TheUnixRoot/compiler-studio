//! Invariante de oro: AST == IR == emulador de cada destino, en los tres niveles.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Gen, BATTERY, BATTERY_RV32};
use compiler_core::backend::TargetArch;
use compiler_core::devices::Verdict;
use compiler_core::diag::render;
use compiler_core::examples::EXAMPLES;
use compiler_core::{compile, eval, ir, vm};
use std::sync::atomic::{AtomicU64, Ordering};

const CYCLES: u64 = 60_000_000;

/// `None` si el destino rechaza el programa; si no, si la ejecución fue concluyente.
fn golden(name: &str, src: &str, target: TargetArch, level: u8) -> Option<bool> {
    golden_with(name, src, target, level, 1_000_000)
}

fn golden_with(name: &str, src: &str, target: TargetArch, level: u8, steps: u64) -> Option<bool> {
    let c = compile(src, target, level);
    let shown = render(&c.diagnostics, src, "t.rs");
    let (Some(p), Some(out)) = (&c.program, &c.output) else {
        let expected = ["E0080", "T0002"];
        let codes = c.diagnostics.iter().filter(|d| d.is_error());
        for d in codes {
            assert!(
                expected.contains(&d.code.as_str()),
                "{name} {target:?} -O{level}:\n{src}\n{shown}"
            );
        }
        return None;
    };
    let oracle = eval::run(p, target.platform(), steps);
    let ir = ir::run(c.ir_after.as_ref().unwrap(), target.platform(), 20_000_000);
    let run = vm::run(out, CYCLES).outcome;
    let mut good = true;
    for (engine, o) in [("IR", &ir), ("VM", &run)] {
        match o.compare(&oracle) {
            Verdict::Match => {}
            Verdict::Inconclusive(_) => good = false,
            Verdict::Mismatch(why) => panic!(
                "{name} {target:?} -O{level} {engine}: {why}\n{src}\n{}\n{}\n{:?}\n{:?}\n{:?}",
                ir::dump(c.ir_after.as_ref().unwrap()).0,
                out.assembly(),
                o.trap,
                o.devices.console(),
                oracle.devices.console(),
            ),
        }
    }
    Some(good)
}

#[test]
fn bateria_en_los_tres_destinos() {
    for (name, src) in BATTERY {
        for target in TargetArch::ALL {
            for level in 0..3 {
                assert_eq!(golden(name, src, target, level), Some(true), "{name}");
            }
        }
    }
}

#[test]
fn bateria_rv32() {
    for (name, src) in BATTERY_RV32 {
        for level in 0..3 {
            let r = golden(name, src, TargetArch::Rv32im, level);
            assert_eq!(r, Some(true), "{name}");
        }
    }
}

fn fuzz(target: TargetArch) {
    let n: u64 = std::env::var("FUZZ").map_or(400, |v| v.parse().unwrap());
    let start: u64 = std::env::var("SEED").map_or(1, |v| v.parse().unwrap());
    let (good, seen) = (AtomicU64::new(0), AtomicU64::new(0));
    std::thread::scope(|s| {
        for t in 0..2 {
            let (good, seen) = (&good, &seen);
            s.spawn(move || {
                for seed in (start + t..start + n).step_by(2) {
                    let src = Gen::program(seed, seed % 3 == 0 || !target.is_soft());
                    for level in 0..3 {
                        let r = golden(&format!("semilla {seed}"), &src, target, level);
                        seen.fetch_add(1, Ordering::Relaxed);
                        good.fetch_add((r == Some(true)) as u64, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    let (good, seen) = (good.into_inner(), seen.into_inner());
    assert!(good * 10 > seen * 7, "solo {good} de {seen} concluyentes");
}

#[test]
fn fuzz_rv32() {
    fuzz(TargetArch::Rv32im);
}

#[test]
fn fuzz_mips() {
    fuzz(TargetArch::MiniMips);
}

#[test]
fn fuzz_arm() {
    fuzz(TargetArch::MiniArm);
}

#[test]
fn ejemplos() {
    for e in &EXAMPLES {
        for target in TargetArch::ALL {
            for level in 0..3 {
                let name = format!("{} {target:?} -O{level}", e.name);
                if e.targets.contains(&target) {
                    let c = compile(e.source, target, level);
                    let shown = render(&c.diagnostics, e.source, e.name);
                    assert!(c.diagnostics.is_empty(), "{name}:\n{shown}");
                    assert_eq!(
                        golden_with(e.name, e.source, target, level, 100_000_000),
                        Some(true),
                        "{name}"
                    );
                } else {
                    let c = compile(e.source, target, level);
                    assert!(c.output.is_none(), "{name}");
                    let d = &c.diagnostics[0];
                    assert!(d.is_error() && d.code.starts_with('T') && d.hint.is_some());
                }
            }
        }
    }
}
