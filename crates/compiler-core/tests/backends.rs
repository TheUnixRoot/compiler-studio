//! Optimización, mapas de líneas y diagnósticos específicos de cada destino.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use compiler_core::backend::{CompiledOutput, TargetArch};
use compiler_core::examples::{find, EXAMPLES};
use compiler_core::{compile, vm};

fn ok(src: &str, t: TargetArch, level: u8) -> CompiledOutput {
    let c = compile(src, t, level);
    c.output
        .unwrap_or_else(|| panic!("{t:?} -O{level}: {:?}", c.diagnostics))
}

fn cycles(o: &CompiledOutput) -> u64 {
    vm::run(o, 100_000_000).outcome.steps
}

#[test]
fn o2_mejora_a_o0() {
    let constantes = "const K: i32 = 6;\nfn doble(x: i32) -> i32 { x * 2 }\n\
        fn main() -> i32 { let sin_usar = K * 77; let _x = sin_usar; let a = K * 7 + 0; \
        print_i32(doble(a) - a * 1); doble(a) }";
    let fib = find("01").unwrap().source;
    for src in [fib, constantes] {
        for t in TargetArch::ALL {
            let (a, b) = (ok(src, t, 0), ok(src, t, 2));
            assert!(b.stats.instructions < a.stats.instructions, "{t:?}");
            assert!(cycles(&b) < cycles(&a), "{t:?}");
        }
    }
    for e in &EXAMPLES {
        for t in e.targets {
            assert!(cycles(&ok(e.source, *t, 2)) < cycles(&ok(e.source, *t, 0)));
        }
    }
}

#[test]
fn tco_quita_la_pila() {
    let src = "fn baja(n: i32, s: i32) -> i32 { if n == 0 { s } else { baja(n - 1, s + n) } }\n\
        fn main() -> i32 { baja(200000, 0) }";
    // Sin TCO, 200 000 marcos no caben en 1 MiB.
    assert!(vm::run(&ok(src, TargetArch::Rv32im, 0), 10_000_000)
        .outcome
        .trap
        .is_some());
    for t in TargetArch::ALL {
        let r = vm::run(&ok(src, t, 2), 10_000_000).outcome;
        assert_eq!((r.trap, r.ret), (None, (200_000i64 * 200_001 / 2) as i32));
    }
}

#[test]
fn solo_instrucciones_permitidas() {
    let mips = [
        "add", "sub", "and", "or", "slt", "addi", "lw", "sw", "beq", "j",
    ];
    let arm = [
        "ADD", "SUB", "AND", "ORR", "MOV", "CMP", "LDR", "STR", "B", "BEQ", "BNE",
    ];
    for e in EXAMPLES.iter().filter(|e| e.targets.len() == 3) {
        for (t, set) in [
            (TargetArch::MiniMips, &mips[..]),
            (TargetArch::MiniArm, &arm),
        ] {
            for level in 0..3 {
                let o = ok(e.source, t, level);
                for l in o.lines.iter().filter(|l| l.words > 0) {
                    let name = l.text.split_whitespace().next().unwrap();
                    assert!(set.contains(&name), "{t:?}: {}", l.text);
                }
                assert!(o.stats.bram_words.unwrap() <= 256, "{} {t:?}", e.name);
                assert_eq!(
                    o.words.as_ref().unwrap().len(),
                    o.stats.instructions as usize
                );
                assert_eq!(o.hex().unwrap().lines().count(), o.words.unwrap().len());
            }
        }
    }
}

#[test]
fn mapa_de_lineas() {
    for t in TargetArch::ALL {
        let o = ok(
            "fn main() {\n    let a = mmio_read(0xF0);\n\n    print_i32(7);\n}",
            TargetArch::MiniMips,
            1,
        );
        assert_eq!(o.line_map().len(), o.assembly().lines().count());
        for e in EXAMPLES.iter().filter(|e| e.targets.contains(&t)) {
            let o = ok(e.source, t, 2);
            let lines = e.source.lines().count() as u32;
            let map = o.line_map();
            assert_eq!(map.len(), o.assembly().lines().count());
            assert!(map.iter().all(|l| *l <= lines));
            let mut distinct: Vec<_> = map.iter().filter(|l| **l > 0).collect();
            distinct.sort();
            distinct.dedup();
            assert!(distinct.len() > 3, "{} {t:?}", e.name);
        }
    }
}

/// Código, línea y columna del primer error.
fn error(src: &str, t: TargetArch) -> (String, u32) {
    for level in 0..3 {
        let c = compile(src, t, level);
        assert!(c.output.is_none(), "{src}");
        assert!(c.diagnostics[0].hint.is_some());
    }
    let c = compile(src, t, 0);
    let d = &c.diagnostics[0];
    let line = src[..d.span.start as usize].matches('\n').count() as u32 + 1;
    (d.code.clone(), line)
}

#[test]
fn limites_de_los_soft_cores() {
    for t in [TargetArch::MiniMips, TargetArch::MiniArm] {
        let fact = "fn fact(n: i32) -> i32 {\n    if n < 2 { return 1; }\n    n * fact(n - 1)\n}\n\
            fn main() -> i32 { fact(5) }";
        assert_eq!(error(fact, t), ("T0001".into(), 3));
        let mutua = "fn a(n: i32) -> i32 { if n < 1 { 0 } else { b(n - 1) + 1 } }\n\
            fn b(n: i32) -> i32 { if n < 1 { 0 } else { a(n - 1) + 1 } }\nfn main() -> i32 { a(5) }";
        assert_eq!(error(mutua, t).0, "T0001");
        let texto = "fn main() {\n    print_str(\"hola\");\n}";
        assert_eq!(error(texto, t), ("T0006".into(), 2));
        let grande = "fn main() -> i32 {\n    let a = [1; 300];\n    let i = mmio_read(0xF0) as i32;\n    a[i & 63]\n}";
        assert_eq!(error(grande, t).0, "T0002");
        let fuera = "fn main() {\n\n    mmio_write(0x4000_0000, 1);\n}";
        assert_eq!(error(fuera, t), ("T0003".into(), 3));
        // Solo se aconseja RV32IM si la dirección existe allí.
        for (addr, sirve) in [
            ("0x4000_0000", true),
            ("0x7", false),
            ("0x5000_0000", false),
        ] {
            let c = compile(&format!("fn main() {{ mmio_write({addr}, 1); }}"), t, 2);
            let hint = c.diagnostics[0].hint.as_deref().unwrap_or_default();
            assert_eq!(hint.contains("RV32IM"), sirve, "{addr}: {hint}");
        }
        // Cada llamada integra cuatro copias de la siguiente.
        let mut bomba = String::from("fn f0(x: i32) -> i32 { x ^ 3 }\n");
        for i in 1..12 {
            let p = i - 1;
            bomba += &format!("fn f{i}(x: i32) -> i32 {{ f{p}(f{p}(f{p}(f{p}(x)))) }}\n");
        }
        bomba += "fn main() -> i32 { f11(1) }";
        assert_eq!(error(&bomba, t).0, "T0005");
    }
}

#[test]
fn aviso_de_bram_llena() {
    let mut src = String::from("fn main() {\n    let mut x = mmio_read(0xF0) as i32;\n");
    for i in 0..150 {
        src += &format!("    x = (x ^ {i}) + 1; print_i32(x);\n");
    }
    src += "}";
    for t in [TargetArch::MiniMips, TargetArch::MiniArm] {
        let c = compile(&src, t, 2);
        assert!(c.output.unwrap().stats.bram_words.unwrap() > 256);
        assert_eq!(c.diagnostics[0].code, "T0004");
    }
}
