//! Recursos que gasta el compilador y capacidad de cada destino.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use compiler_core::backend::{CompiledOutput, TargetArch};
use compiler_core::devices::Verdict;
use compiler_core::diag::Diagnostic;
use compiler_core::{compile, eval, vm};
use std::time::{Duration, Instant};
use TargetArch::{MiniArm, MiniMips, Rv32im};

fn ok(src: &str, t: TargetArch, level: u8) -> CompiledOutput {
    let c = compile(src, t, level);
    c.output
        .unwrap_or_else(|| panic!("{t:?} -O{level}: {:?}", c.diagnostics))
}

fn error(src: &str, t: TargetArch, level: u8) -> Diagnostic {
    let c = compile(src, t, level);
    assert!(c.output.is_none(), "{t:?} -O{level}");
    c.diagnostics.into_iter().find(|d| d.is_error()).unwrap()
}

/// Ejecuta en el emulador, comprueba que coincide con el intérprete y devuelve el resultado.
fn verified(src: &str, t: TargetArch, level: u8) -> i32 {
    let c = compile(src, t, level);
    let Some(out) = &c.output else {
        panic!("{t:?} -O{level}: {:?}\n{src}", c.diagnostics)
    };
    let expected = eval::run(c.program.as_ref().unwrap(), t.platform(), 10_000_000);
    let got = vm::run(out, 50_000_000).outcome;
    assert!(
        matches!(got.compare(&expected), Verdict::Match),
        "{t:?} -O{level}: {:?} {:?} / {:?} {:?}\n{src}",
        got.trap,
        got.ret,
        expected.trap,
        expected.ret,
    );
    got.ret
}

fn main_with(body: &str) -> String {
    format!("fn main() -> i32 {{ let mut x = 1; {body} x }}")
}

/// Memoria máxima que ha ocupado este proceso, en MiB.
#[cfg(target_os = "linux")]
fn peak_mib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
    let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kib / 1024
}

#[cfg(target_os = "linux")]
#[test]
fn la_memoria_no_crece_con_el_cuadrado_del_programa() {
    let calls = format!(
        "fn f(x: i32) -> i32 {{ x + 1 }} {}",
        main_with(&"x = f(x);".repeat(2000))
    );
    let returns: String = (0..1700)
        .map(|i| format!("if x * {i} == y {{ return {i}; }}"))
        .collect();
    let returns = format!(
        "fn f(x: i32, y: i32) -> i32 {{ {returns} x }} fn main() -> i32 {{ f(3, 5) + f(4, 6) }}"
    );
    for src in [calls, returns] {
        ok(&src, Rv32im, 2);
        compile(&src, MiniMips, 1);
        let mib = peak_mib();
        assert!(mib < 500, "{mib} MiB");
    }
}

#[test]
fn muchas_variables_y_condiciones_en_poco_tiempo() {
    let n = 1200;
    let mut src = String::from("fn main() -> i32 { let mut s = 0;");
    (0..n).for_each(|i| src += &format!("let mut v{i:x}={};", i % 9));
    src += "while s < 9 {";
    (0..2 * n).for_each(|i| src += &format!("if v{0:x}>s{{v{0:x}+=1}}", i % n));
    src += "s += 3; } s }";
    let start = Instant::now();
    assert_eq!(verified(&src, Rv32im, 2), 9);
    assert!(start.elapsed() < Duration::from_secs(12));
}

#[test]
fn los_temporales_comparten_sitio() {
    // Cada copia ocupa 50 palabras y `dmem` tiene 252: solo caben si se reaprovechan.
    let calls: String = (0..9).map(|i| format!("a = f(a[{i}] + 1);")).collect();
    let src = format!(
        "fn f(k: i32) -> [i32; 50] {{ [k; 50] }}\n\
         fn main() -> i32 {{ let mut a = [3; 50]; {calls} a[5] }}"
    );
    for t in TargetArch::ALL {
        for level in 0..3 {
            assert_eq!(verified(&src, t, level), 12);
        }
    }
    // 64 KB por llamada en una pila de 1 MiB.
    let src = format!(
        "fn f(a: [i32; 16000]) -> [i32; 16000] {{ let mut b = a; b[3] += 1; b }}\n\
         fn main() -> i32 {{ let mut a = [0; 16000]; {} a[3] }}",
        "a = f(a);".repeat(20)
    );
    let stack = |level| ok(&src, Rv32im, level).stats.stack_bytes;
    assert!(stack(0) <= 4 * 64_100 && stack(2) <= 6 * 64_100);
}

#[test]
fn lo_que_vive_a_la_vez_no_comparte_sitio() {
    let helpers = "fn mk(a: i32, b: i32) -> [i32; 4] { [a, b, a + b, a - b] }\n\
        fn rot(a: [i32; 4]) -> [i32; 4] { [a[1], a[2], a[3], a[0]] }\n\
        fn sum(a: [i32; 4], b: [i32; 4], k: i32) -> i32 { a[0] + b[1] * 2 + a[3] + b[2] + k }\n\
        fn at(a: &[i32; 4], i: i32) -> i32 { a[i as u32 % 4] }\n";
    let bodies = [
        // Temporales anidados de una misma expresión.
        "x = sum(rot(mk(x, 2)), mk(3, sum(mk(x, 5), rot(mk(6, x)), 7)), at(&mk(8, 9), x));",
        // La referencia alarga la vida del temporal hasta el final del bloque.
        "let r = &mk(4, 5); let b = mk(6, 7); x = at(r, 0) * 100 + b[0]; x += at(r, x);",
        // Una variable de fuera del bucle frente a las de cada vuelta.
        "let mut a = mk(1, 2); for i in 0..5 { { let b = mk(a[0], i); x += b[i as u32 % 4]; } \
         { let c = mk(x, i); a[1] = c[2]; } a = rot(rot(a)); } x += a[0];",
        "let mut i = 0; let a = [mk(1, 2), mk(3, 4)]; while at(&a[i as u32 % 2], i) < 9 && i < 8 \
         { if i % 2 == 0 { let b = mk(i, x); x += b[2]; } else { let c = mk(x, i); x -= c[3]; } \
         i += 1; } x += a[1][2];",
    ];
    for body in bodies {
        for t in TargetArch::ALL {
            for level in 0..3 {
                verified(&(helpers.to_owned() + &main_with(body)), t, level);
            }
        }
    }
}

#[test]
fn integrar_no_agota_la_pila_de_una_funcion_recursiva() {
    // `h` llama a `f` a través de `g`: el array tampoco puede acabar en el marco de `g`.
    let array = "let mut a = [0; 600]; let mut i = 0u32; \
                 while i < 600 { a[i] = n + i as i32; i += 1; } a[(n & 511) as u32]";
    let direct = format!(
        "fn t(n: i32) -> i32 {{ {array} }}\n\
         fn f(n: i32) -> i32 {{ if n == 0 {{ 0 }} else {{ let k = t(n); f(n - 1) + k }} }}\n\
         fn main() -> i32 {{ f(500) }}"
    );
    let mutual = format!(
        "fn t(n: i32) -> i32 {{ {array} }}\n\
         fn g(n: i32) -> i32 {{ let k = t(n); f(n - 1) + k }}\n\
         fn f(n: i32) -> i32 {{ if n == 0 {{ 0 }} else {{ g(n) * 3 }} }}\n\
         fn main() -> i32 {{ f(500) }}"
    );
    for src in [direct, mutual] {
        for level in 0..3 {
            verified(&src, Rv32im, level);
        }
    }
}

#[test]
fn las_divisiones_seguidas_no_agotan_los_registros() {
    let program = |n: usize| {
        format!(
            "fn main() -> i32 {{ let mut x = 1000000 + mmio_read(0xF0) as i32; let mut y = 3; {} x }}",
            "x = x / y + 9; y = y % x + 1;".repeat(n)
        )
    };
    // Cada división añade siempre lo mismo.
    let size = |t, n| ok(&program(n), t, 2).stats.instructions;
    assert!(size(MiniMips, 4) <= 256, "{}", size(MiniMips, 4));
    for t in [MiniMips, MiniArm] {
        let (a, b, c) = (size(t, 3), size(t, 6), size(t, 9));
        assert!(c - b <= b - a + 12, "{t:?}: {a} {b} {c}");
        verified(&program(80), t, 2);
    }
}

#[test]
fn un_salto_que_no_alcanza_es_un_error() {
    let src = format!(
        "fn main() -> i32 {{ let mut x = 7; let mut i = mmio_read(0xF0) as i32; \
         while i < 2 {{ {} i += 1; }} x }}",
        "x ^= x << i;".repeat(3500)
    );
    let d = error(&src, MiniMips, 2);
    assert_eq!(d.code, "T0004");
    assert!(d.label.contains("beq") && d.hint.is_some(), "{d:?}");
}

#[test]
fn la_recursion_con_agregados_se_explica() {
    let cola =
        "fn f(n: i32, a: [i32; 2]) -> i32 { if n == 0 { a[0] } else { f(n - 1, [a[1], a[0]]) } }\n\
        fn main() -> i32 { f(3, [1, 2]) }";
    let otra = "fn f(n: i32) -> i32 { if n == 0 { 0 } else { f(n - 1) + n } }\n\
        fn main() -> i32 { f(3) }";
    for t in [MiniMips, MiniArm] {
        let d = error(cola, t, 2);
        assert_eq!(d.code, "T0001");
        assert!(!d.message.contains("no está en posición de cola"), "{d:?}");
        assert!(d.message.contains("array") && d.hint.unwrap().contains("escalares"));
        let d = error(otra, t, 2);
        assert!(d.message.contains("no está en posición de cola"), "{d:?}");
    }
}

#[test]
fn rangos_que_llegan_a_los_extremos() {
    let src = "fn f(a: i32) -> i32 { match a { 0 => 1, -5..=-1 => 2, 7..=2147483647 => 3, \
        -2147483648..=-9 => 4, _ => 5 } }\n\
        fn main() -> i32 { let mut s = 0; for a in -10..9 { s = s * 6 + f(a); } \
        s ^ f(2147483647) ^ f(-2147483648) }";
    for t in TargetArch::ALL {
        for level in 0..3 {
            verified(src, t, level);
        }
    }
}

#[test]
fn miles_de_alternativas_repetidas_con_una_guarda_con_efectos() {
    let pats = vec!["1"; 16_000].join("|");
    let src = format!(
        "fn main() -> i32 {{ let mut c = 0; match 5 {{ {pats} if {{ c += 1; c == 0 }} => 1, _ => 0 }} }}"
    );
    for t in [Rv32im, MiniMips] {
        let start = Instant::now();
        assert_eq!(verified(&src, t, 1), 0);
        let took = start.elapsed();
        assert!(took < Duration::from_secs(5), "{t:?}: {took:?}");
    }
}

#[test]
fn los_datos_pueden_ocupar_toda_la_dmem() {
    let program = |n: u32| {
        format!(
            "fn main() -> i32 {{ let mut a = [1; 60]; let mut b = [2; {n}]; a[3] = 5; b[7] = 6;
             let mut s = 0; for i in 0..60 {{ s += a[i]; }} for i in 0..{n} {{ s += b[i]; }} s }}"
        )
    };
    for t in [MiniMips, MiniArm] {
        for level in 0..3 {
            assert_eq!(verified(&program(192), t, level), 64 + 388);
            assert_eq!(ok(&program(192), t, level).stats.data_words, 252);
            assert_eq!(error(&program(193), t, level).code, "T0002");
        }
    }
}
