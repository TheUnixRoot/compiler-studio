//! Emuladores, intérprete y periféricos ante programas largos o que agotan sus recursos.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use compiler_core::backend::TargetArch;
use compiler_core::devices::{Outcome, Trap, TrapKind, Verdict, CONSOLE_LIMIT};
use compiler_core::examples::EXAMPLES;
use compiler_core::{baseline, compile, eval, vm, Compilation};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn build(src: &str, t: TargetArch, level: u8) -> Compilation {
    let c = compile(src, t, level);
    assert!(c.output.is_some(), "{:?}", c.diagnostics);
    c
}

/// Emulador e intérprete.
fn both(src: &str, t: TargetArch, level: u8) -> (Outcome, Outcome) {
    let c = build(src, t, level);
    let run = vm::run(&c.output.unwrap(), 20_000_000).outcome;
    (
        run,
        eval::run(&c.program.unwrap(), t.platform(), 20_000_000),
    )
}

fn kind(o: &Outcome) -> Option<TrapKind> {
    o.trap.as_ref().map(|t: &Trap| t.kind)
}

#[test]
fn imprimir_con_la_consola_llena_no_recorre_la_cadena() {
    let text = "a".repeat(60_000);
    let src = format!("fn main() {{ loop {{ print_str(\"{text}\"); }} }}");
    let c = build(&src, TargetArch::Rv32im, 2);
    let start = Instant::now();
    let o = vm::run(&c.output.unwrap(), 4_000_000).outcome;
    // Recorriéndola serían decenas de gigabytes.
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(
        (kind(&o), o.steps),
        (Some(TrapKind::StepLimit), 4_000_000),
        "un ciclo por instrucción"
    );
    assert_eq!(o.devices.console().len(), CONSOLE_LIMIT);
    assert!(o.devices.truncated);
}

#[test]
fn la_consola_justa_no_se_da_por_recortada() {
    // 256 KiB = 64 × 4096.
    let text = "b".repeat(4096);
    let src = |n: u32| {
        format!("fn main() {{ for _i in 0..{n} {{ print_str(\"{text}\"); }} print_str(\"\"); }}")
    };
    for (n, truncated) in [(64, false), (65, true)] {
        let (run, oracle) = both(&src(n), TargetArch::Rv32im, 1);
        assert_eq!(run.devices.truncated, truncated, "{n}");
        assert_eq!(run.compare(&oracle), Verdict::Match);
    }
}

#[test]
fn los_fotogramas_repetidos_conservan_la_pantalla() {
    let src = "fn main() {
        mmio_write(0x4000400C, 0);
        mmio_write(0x40000000, 7);
        mmio_write(0x4000400C, 0);
        mmio_write(0x4000400C, 0);
        mmio_write(0x40000004, 8);
    }";
    let (run, oracle) = both(src, TargetArch::Rv32im, 1);
    assert_eq!(run.compare(&oracle), Verdict::Match);
    assert_eq!(run.devices.frames(), 3);
    assert_eq!(run.devices.screen().unwrap()[..2], [7, 0]);
    let clear = "fn main() {
        mmio_write(0x40004008, 5);
        mmio_write(0x4000400C, 0);
        mmio_write(0x40004008, 6);
        mmio_write(0x4000400C, 0);
    }";
    let (run, _) = both(clear, TargetArch::Rv32im, 1);
    assert!(run.devices.screen().unwrap().iter().all(|p| *p == 6));
}

#[test]
fn el_tipo_de_panico_no_depende_de_que_quepa_su_mensaje() {
    let print = "for i in 0..45000 { print_i32(100000 + i); }";
    let division = format!("fn d(a: i32) -> i32 {{ 1 / a }}\nfn main() -> i32 {{ {print} d(0) }}");
    let index = format!(
        "fn f(i: i32) -> i32 {{ let a = [1, 2]; a[i] / (i - 2) }}\nfn main() -> i32 {{ {print} f(2) }}"
    );
    for level in 0..=2 {
        for (src, expected) in [
            (&division, TrapKind::DivisionByZero),
            (&index, TrapKind::IndexOutOfBounds),
        ] {
            let (run, oracle) = both(src, TargetArch::Rv32im, level);
            assert!(run.devices.truncated);
            assert_eq!(kind(&run), Some(expected), "-O{level}");
            assert_eq!(run.compare(&oracle), Verdict::Match);
        }
    }
}

#[test]
fn el_puerto_recuerda_el_ultimo_valor() {
    for t in [TargetArch::MiniMips, TargetArch::MiniArm] {
        for n in [300, 70_000] {
            let src = format!("fn main() {{ for i in 0..{n} {{ print_i32(i); }} }}");
            let (run, oracle) = both(&src, t, 2);
            assert_eq!(run.devices.port_last(), Some(n - 1));
            assert_eq!(run.compare(&oracle), Verdict::Match);
        }
        let (run, _) = both("fn main() { mmio_write(0xFC, 9); }", t, 2);
        assert_eq!(run.devices.port_last(), Some(9));
        let (run, _) = both("fn main() {}", t, 2);
        assert_eq!(run.devices.port_last(), None);
    }
}

#[test]
fn un_marco_enorme_desborda_la_pila() {
    // 300 arrays de 64 KB: el marco baja mucho más allá del final de la pila.
    let mut src = String::from("fn main() -> i32 {\n let mut s = 0;\n");
    for i in 0..300 {
        writeln!(src, " let a{i} = [s; 16000]; s += a{i}[(s & 7) + {i}];").unwrap();
    }
    src += " s\n}";
    for level in [0, 2] {
        let (run, oracle) = both(&src, TargetArch::Rv32im, level);
        assert_eq!(kind(&run), Some(TrapKind::StackOverflow), "{:?}", run.trap);
        assert!(matches!(run.compare(&oracle), Verdict::Inconclusive(_)));
    }
}

#[test]
fn un_aviso_detiene_los_dos_motores() {
    let src = "fn main() { let mut i = 0; while i >= 0 { i = (i + 1) & 1023; } }";
    for t in TargetArch::ALL {
        let c = build(src, t, 2);
        let (out, program) = (c.output.unwrap(), c.program.unwrap());
        let stop = AtomicBool::new(false);
        let (run, oracle) = std::thread::scope(|s| {
            let run = s.spawn(|| vm::run_until(&out, u64::MAX, &stop).outcome);
            let oracle = s.spawn(|| eval::run_until(&program, t.platform(), u64::MAX, &stop));
            std::thread::sleep(Duration::from_millis(20));
            stop.store(true, Ordering::Relaxed);
            (run.join().unwrap(), oracle.join().unwrap())
        });
        assert_eq!(kind(&run), Some(TrapKind::TimeLimit));
        assert_eq!(kind(&oracle), Some(TrapKind::TimeLimit));
        assert!(run.steps > 0 && oracle.steps > 0);
        assert!(
            matches!(run.compare(&oracle), Verdict::Inconclusive(why) if why.contains("límite de tiempo"))
        );
    }
}

#[test]
fn el_codigo_de_referencia_es_el_de_o0() {
    for e in &EXAMPLES {
        for t in e.targets {
            let base = baseline(&build(e.source, *t, 2)).unwrap();
            let o0 = build(e.source, *t, 0).output.unwrap();
            assert_eq!(base.assembly(), o0.assembly(), "{} {}", e.name, t.id());
        }
    }
    assert!(baseline(&compile("fn main() { x }", TargetArch::Rv32im, 2)).is_none());
}
