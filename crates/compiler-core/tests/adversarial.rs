//! Entradas hostiles: siempre un diagnóstico limpio, nunca un pánico, un cuelgue ni un desbordamiento.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use compiler_core::backend::TargetArch;
use compiler_core::devices::{TrapKind, Verdict};
use compiler_core::diag::render;
use compiler_core::{compile, eval, vm, MAX_SOURCE};
use std::time::{Duration, Instant};

/// Códigos de error al compilar para cada destino, comprobando que el diagnóstico está completo.
fn errors(src: &str) -> Vec<String> {
    let mut codes = Vec::new();
    for t in TargetArch::ALL {
        for level in [0, 2] {
            let start = Instant::now();
            let c = compile(src, t, level);
            assert!(start.elapsed() < Duration::from_secs(20), "demasiado lento");
            assert!(c.output.is_none(), "se esperaba un error");
            for d in c.diagnostics.iter().filter(|d| d.is_error()) {
                assert!(d.code != "ICE", "error interno: {d:?}");
                assert!(d.hint.is_some(), "sin pista: {d:?}");
                assert!(d.span.line > 0 && d.span.col > 0 && !d.label.is_empty());
            }
            let text = render(&c.diagnostics, src, "main.rs");
            assert!(
                text.contains("main.rs:") && text.contains('^') && text.contains("pista:"),
                "{}",
                &text[..text.len().min(900)]
            );
            codes = c
                .diagnostics
                .iter()
                .filter(|d| d.is_error())
                .map(|d| d.code.clone())
                .collect();
        }
    }
    codes
}

/// Primer error; el programa no debe dar otros.
fn only(src: &str) -> String {
    let e = errors(src);
    assert_eq!(e.len(), 1, "{e:?}\n{src}");
    e[0].clone()
}

/// Error de ejecución en los destinos indicados, comprobado contra el intérprete.
fn traps(src: &str, targets: &[TargetArch], kind: TrapKind) {
    for t in targets {
        for level in 0..3 {
            let c = compile(src, *t, level);
            let out = c.output.unwrap_or_else(|| panic!("{:?}", c.diagnostics));
            let oracle = eval::run(&c.program.unwrap(), t.platform(), 300_000);
            let run = vm::run(&out, 3_000_000).outcome;
            assert_eq!(run.trap.as_ref().unwrap().kind, kind, "{t:?} -O{level}");
            let verdict = run.compare(&oracle);
            if kind.is_resource() {
                assert!(matches!(verdict, Verdict::Inconclusive(_)), "{verdict:?}");
            } else {
                assert_eq!(verdict, Verdict::Match);
            }
        }
    }
}

fn main_with(body: &str) -> String {
    format!("fn main() -> i32 {{ {body} }}")
}

#[test]
fn anidamiento_extremo() {
    let n = 30_000;
    let nested = |open: &str, middle: &str, close: &str, n: usize| {
        main_with(&format!("{}{middle}{}", open.repeat(n), close.repeat(n)))
    };
    let cases = [
        nested("(", "1", ")", n),
        nested("{", "1", "}", n),
        nested("-", "1", "", 2 * n),
        nested("[", "1", "]", n),
        nested("if true { ", "1", " } else { 0 }", 2500),
        nested("while false { ", "", " }", 4000) + " ",
        nested("match 1 { _ => ", "1", " }", 3500),
        nested("f(", "1", ")", 15_000),
        main_with(&format!("1{}", " + 1".repeat(15_000))),
        main_with(&format!(
            "let a = [0]; {}0{}",
            "a[".repeat(n / 2),
            "]".repeat(n / 2)
        )),
        format!(
            "fn f(x: {}i32{}) {{}} fn main() {{}}",
            "[".repeat(9000),
            "; 1]".repeat(9000)
        ),
        format!("fn f(x: {}i32) {{}} fn main() {{}}", "&".repeat(n)),
        // Sin cerrar.
        main_with(&"(".repeat(n)),
        "fn main() {".to_owned() + &"{".repeat(n),
        "/*".repeat(n),
    ];
    for src in cases {
        assert!(src.len() <= MAX_SOURCE);
        assert!(!errors(&src).is_empty());
    }
}

#[test]
fn literales_e_identificadores_gigantes() {
    assert_eq!(only(&main_with(&"9".repeat(60_000))), "L0006");
    assert_eq!(only(&main_with("4294967296")), "L0006");
    assert_eq!(only(&main_with("0xFFFFFFFFF")), "L0006");
    assert!(!errors(&main_with("2147483648")).is_empty());
    assert!(!errors("fn main() { let x: u32 = -1; }").is_empty());
    let name = "a".repeat(60_000);
    assert!(!errors(&main_with(&format!("let {name} = 1; 0"))).is_empty());
    assert_eq!(only(&" ".repeat(MAX_SOURCE + 1)), "L0010");
}

#[test]
fn arrays_enormes() {
    for body in [
        "let a = [0; 100000000]; a[0]",
        "let a = [[0; 60000]; 60000]; a[0][0]",
        "let a = [[[[0; 1000]; 1000]; 1000]; 1000]; 0",
        "let a: [i32; 4294967295] = [0; 4294967295]; 0",
    ] {
        assert!(!errors(&main_with(body)).is_empty());
    }
    let src = "struct S { a: [i32; 9000], b: [i32; 9000] }\n\
        fn main() -> i32 { let s = [S { a: [0; 9000], b: [0; 9000] }]; 0 }";
    assert!(!errors(src).is_empty());
    // Un tipo que se contiene a sí mismo no tiene tamaño.
    assert!(!errors("struct S { s: S } fn main() {}").is_empty());
    assert!(!errors("struct A { b: B } struct B { a: [A; 2] } fn main() {}").is_empty());
}

#[test]
fn division_por_cero() {
    assert_eq!(only(&main_with("1 / 0")), "E0080");
    assert_eq!(only(&main_with("1 % 0")), "E0080");
    assert_eq!(
        only("const A: i32 = 1 / 0;\nfn main() -> i32 { A }"),
        "E0080"
    );
    let run = "fn d(a: i32, b: i32) -> i32 { a / b }\nfn main() -> i32 { d(1, 0) }";
    traps(run, &TargetArch::ALL, TrapKind::DivisionByZero);
    traps(
        &run.replace('/', "%"),
        &TargetArch::ALL,
        TrapKind::DivisionByZero,
    );
}

#[test]
fn indices_fuera_de_rango() {
    assert_eq!(only(&main_with("let a = [1, 2]; a[2]")), "E0080");
    assert_eq!(only(&main_with("let a = [1, 2]; a[-1]")), "E0080");
    let run = "fn f(a: &[i32; 4], i: i32) -> i32 { a[i] }\n\
        fn main() -> i32 { let a = [1, 2, 3, 4]; print_i32(f(&a, 3)); f(&a, INDICE) }";
    for i in ["4", "-1", "2147483647", "(0 - 2147483647 - 1)"] {
        let src = run.replace("INDICE", i);
        traps(&src, &TargetArch::ALL, TrapKind::IndexOutOfBounds);
    }
}

#[test]
fn programas_que_no_terminan() {
    traps(
        "fn main() { loop {} }",
        &TargetArch::ALL,
        TrapKind::StepLimit,
    );
    traps(
        "fn f(n: i32) -> i32 { f(n + 1) }\nfn main() -> i32 { let x = 0; while x == 0 {} f(0) }",
        &TargetArch::ALL,
        TrapKind::StepLimit,
    );
    let rec = "fn f(n: i32) -> i32 { f(n + 1) + 1 }\nfn main() -> i32 { f(0) }";
    traps(rec, &[TargetArch::Rv32im], TrapKind::StackOverflow);
    let c = compile(rec, TargetArch::MiniArm, 2);
    assert_eq!(c.diagnostics[0].code, "T0001");
}

#[test]
fn propiedad_en_flujo_de_control() {
    let program = |body: &str| {
        format!(
            "struct S {{ a: i32 }}\nfn usa(s: S) -> i32 {{ s.a }}\n\
             fn dos(a: &mut S, b: &mut S) -> i32 {{ a.a + b.a }}\n\
             fn mut_y_valor(a: &mut S, b: i32) -> i32 {{ a.a + b }}\n\
             fn main() -> i32 {{ let mut s = S {{ a: 1 }}; let mut i = 0; {body} }}"
        )
    };
    for (body, code) in [
        ("if i == 0 { usa(s); } s.a", "E0382"),
        ("if i == 0 { usa(s); } else { i = 1; } usa(s)", "E0382"),
        ("while i < 2 { usa(s); i += 1; } i", "E0382"),
        ("loop { usa(s); if i > 0 { break; } } i", "E0382"),
        ("for k in 0..2 { usa(s); } i", "E0382"),
        ("match i { 0 => usa(s), _ => 0 }; s.a", "E0382"),
        ("usa(s) + usa(s)", "E0382"),
        ("dos(&mut s, &mut s)", "E0499"),
        ("i + dos(&mut s, &mut s) * 2", "E0499"),
        ("let r = &mut s; let q = &mut s; r.a + q.a", "E0499"),
        ("let r = &s; s.a = 2; r.a", "E0506"),
        ("let r = &mut s; mut_y_valor(&mut s, r.a)", "E0499"),
    ] {
        // Los avisos no cuentan: solo importa que el primer error sea el esperado.
        assert_eq!(errors(&program(body))[0], code, "{body}");
    }
    for body in [
        "if i == 0 { usa(s) } else { s.a }",
        "loop { i += usa(s); break; } i",
        "while i < 2 { s = S { a: i }; i += 1; usa(s); s = S { a: 0 }; } usa(s)",
        "mut_y_valor(&mut s, i) + mut_y_valor(&mut s, 2)",
    ] {
        let c = compile(&program(body), TargetArch::Rv32im, 2);
        assert!(c.output.is_some(), "{body}: {:?}", c.diagnostics);
    }
}

#[test]
fn bytes_aleatorios_no_rompen_el_frontend() {
    let tokens = [
        "fn",
        "main",
        "(",
        ")",
        "{",
        "}",
        "let",
        "mut",
        "=",
        ";",
        "1",
        "0",
        "x",
        "&",
        "[",
        "]",
        ",",
        "->",
        "i32",
        "if",
        "else",
        "while",
        "loop",
        "match",
        "=>",
        "_",
        "..",
        "..=",
        "+",
        "-",
        "*",
        "/",
        "<<",
        "struct",
        "enum",
        "S",
        ":",
        "::",
        ".",
        "break",
        "return",
        "\"a\"",
        "'b'",
        "//",
        "/*",
        "*/",
        "\n",
        "const",
        "for",
        "in",
        "as",
        "u32",
        "bool",
        "true",
        "!",
        "&&",
        "||",
        "|",
        "\\",
        "\"",
        "ñ",
        "🦀",
        "#[derive(Clone, Copy)]",
        "\0",
        "\r\n",
        "\t",
    ];
    let mut x = 0x2545_F491u32;
    let mut next = |n: usize| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as usize % n
    };
    for round in 0..4000 {
        let mut src = String::from(if round % 2 == 0 {
            "fn main() { let x = 1; "
        } else {
            ""
        });
        for _ in 0..1 + next(40) {
            src.push_str(tokens[next(tokens.len())]);
            src.push(' ');
        }
        if round % 4 == 0 {
            src.push('}');
        }
        let c = compile(&src, TargetArch::ALL[round % 3], (round % 3) as u8);
        assert!(c.output.is_some() || c.diagnostics.iter().any(|d| d.is_error()));
        assert!(c.diagnostics.iter().all(|d| d.code != "ICE"), "{src}");
        render(&c.diagnostics, &src, "main.rs");
    }
}

#[test]
fn programas_grandes_se_compilan_deprisa() {
    let cases = [
        format!(
            "fn main() -> i32 {{ let mut x = 5; {} x }}",
            "x = x * 3 + 1; ".repeat(4000)
        ),
        format!(
            "fn main() -> i32 {{ let mut x = mmio_read(0xF0) as i32; {} x }}",
            "if x > 3 { x = x - 7; } ".repeat(2600)
        ),
        format!(
            "fn main() -> i32 {{ let mut a = [0; 150]; {} a[3] }}",
            (0..3000)
                .map(|i| format!("a[{}] = {i}; ", i % 150))
                .collect::<String>()
        ),
    ];
    for src in cases {
        for t in TargetArch::ALL {
            let start = Instant::now();
            let c = compile(&src, t, 2);
            assert!(c.output.is_some(), "{:?}", c.diagnostics);
            let took = start.elapsed();
            assert!(took < Duration::from_secs(15), "{t:?}: {took:?}");
        }
    }
}
