//! Regresiones del lexer, del parser y de la presentación de diagnósticos.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use compiler_core::backend::TargetArch;
use compiler_core::devices::{Platform, Verdict};
use compiler_core::diag::render;
use compiler_core::{check, compile, eval, vm};

fn main_with(body: &str) -> String {
    format!("fn main() -> i32 {{ {body} }}")
}

/// Valor de `main`, igual en el intérprete y en los tres destinos.
#[track_caller]
fn ret(src: &str) -> i32 {
    let c = check(src);
    let shown = render(&c.diagnostics, src, "t.rs");
    let p = c.program.unwrap_or_else(|| panic!("no compila:\n{shown}"));
    let expected = eval::run(&p, Platform::Soc, 100_000);
    assert_eq!(expected.trap, None, "{src}");
    for t in TargetArch::ALL {
        for level in [0, 2] {
            let c = compile(src, t, level);
            let oracle = eval::run(&c.program.unwrap(), t.platform(), 100_000);
            let run = vm::run(&c.output.unwrap(), 1_000_000).outcome;
            assert_eq!(
                run.compare(&oracle),
                Verdict::Match,
                "{t:?} -O{level}\n{src}"
            );
        }
    }
    expected.ret
}

/// Errores del programa como (código, línea, columna), comprobando que están completos.
#[track_caller]
fn errors(src: &str) -> Vec<(String, u32, u32)> {
    let c = check(src);
    assert!(c.program.is_none(), "debía rechazarse:\n{src}");
    let text = render(&c.diagnostics, src, "t.rs");
    c.diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| {
            assert!(!d.label.is_empty() && d.hint.is_some(), "{text}");
            (d.code.clone(), d.span.line, d.span.col)
        })
        .collect()
}

/// El programa da un solo error, con ese código y en esa posición; devuelve su presentación.
#[track_caller]
fn only(src: &str, code: &str, line: u32, col: u32) -> String {
    let shown = render(&check(src).diagnostics, src, "t.rs");
    assert_eq!(errors(src), [(code.to_owned(), line, col)], "{shown}");
    shown
}

#[test]
fn brazo_con_bloque_sin_coma_ante_un_patron_con_signo() {
    let program = |v: i32, first: &str, second: &str| {
        main_with(&format!(
            "let a = {v}; match a {{ 0 => {first} {second} => {{ 2 }} _ => {{ 3 }} }}"
        ))
    };
    for first in ["{ 1 }", "if a == 0 { 1 } else { 9 }", "match a { _ => 1 }"] {
        for second in ["-1", "| -1"] {
            assert_eq!(ret(&program(0, first, second)), 1);
            assert_eq!(ret(&program(-1, first, second)), 2);
            assert_eq!(ret(&program(7, first, second)), 3);
        }
    }
    // Con coma, y con un cuerpo que no es un bloque, todo sigue igual.
    assert_eq!(ret(&program(-1, "{ 1 },", "-1")), 2);
    assert_eq!(ret(&program(0, "4 - 1,", "-1")), 3);
}

#[test]
fn brazos_demasiado_anidados() {
    for n in [100, 3_000] {
        let src = main_with(&format!(
            "{}1{}",
            "match 1 { _ => ".repeat(n),
            " }".repeat(n)
        ));
        let codes = errors(&src);
        assert!(codes.iter().all(|e| e.0 == "P0002"), "{codes:?}");
    }
}

#[test]
fn caracteres_que_necesitan_escape() {
    for (raw, hint) in [
        ("'", r"escribe `'\''`"),
        ("\n", r"escribe `'\n'`"),
        ("\r\n", r"escribe `'\n'`"),
        ("\t", r"escribe `'\t'`"),
    ] {
        let src = main_with(&format!("print_hex('{raw}' as u32); 0"));
        let shown = only(&src, "L0011", 1, 30);
        assert!(shown.contains(hint), "{shown}");
    }
    let src = r"print_hex('\'' as u32 + '\n' as u32 + '\t' as u32 + 'ñ' as u32 + '_' as u32); 0";
    assert_eq!(ret(&main_with(src)), 0);
}

#[test]
fn literales_de_caracter_incorrectos() {
    for (text, code) in [
        ("'ab'", "L0011"),
        ("'12'", "L0011"),
        ("'+-'", "L0011"),
        (r"'\nb'", "L0011"),
        ("''", "E0762"),
        ("'1", "E0762"),
        (r"'\'", "E0762"),
        (r"'\q'", "L0007"),
        (r"'\u{zz}'", "L0007"),
    ] {
        only(&main_with(&format!("print_hex({text}); 0")), code, 1, 30);
    }
    only("fn main() {\n  let c = '\n;}", "E0762", 2, 11);
}

#[test]
fn etiquetas_de_bucle() {
    let src =
        "fn main() -> i32 {\n  'a: loop {\n    if true { continue 'a; }\n    break 'a 1;\n  }\n}";
    let shown = only(src, "L0012", 2, 3);
    assert!(shown.contains("no hay etiquetas de bucle"), "{shown}");
    only("fn f(x: &'a i32) {} fn main() {}", "L0009", 1, 10);
}

/// En una línea muy larga siempre se ve la marca principal con su fragmento.
#[test]
fn lineas_muy_largas() {
    let gap = " ".repeat(200);
    let marked = |src: &str, text: &str| {
        let shown = render(&check(src).diagnostics, src, "t.rs");
        let rows: Vec<&str> = shown.lines().collect();
        let at = rows.iter().position(|r| r.contains('^')).expect(&shown);
        let source = rows[..at].iter().rfind(|r| r.starts_with("1 |")).unwrap();
        let from = rows[at].chars().position(|c| c == '^').unwrap();
        let len = rows[at].matches('^').count();
        let under: String = source.chars().skip(from).take(len).collect();
        assert_eq!(under, text, "{shown}");
        shown
    };
    marked(&main_with(&format!("{gap}nada")), "nada");
    // Una marca secundaria lejana no desplaza a la principal.
    let far = main_with(&format!("let v = [1]; let _w = v;{gap}v[0]"));
    let shown = marked(&far, "v[0]");
    assert!(shown.contains("(columna 42) `v` se movió aquí"), "{shown}");
    let near = main_with(&format!("let v = [1];{gap}let _w = v; v[0]"));
    let shown = marked(&near, "v[0]");
    assert!(shown.contains(" - `v` se movió aquí"), "{shown}");
    // Las cortas se muestran desde el principio.
    assert!(!marked(&main_with("nada"), "nada").contains('…'));
}

#[test]
fn error_dentro_de_un_match_sin_errores_falsos() {
    for (arms, code, col) in [
        ("1 => print_i32(1), 2 -> print_i32(2), _ => {}", "P0001", 36),
        ("1..5 => {} _ => {}", "P0004", 16),
        ("5..=1 => {} _ => {}", "E0030", 15),
        ("1 = 2, _ => { if e == 1 { e = 1; } }", "P0001", 17),
    ] {
        let src = format!(
            "fn main() -> i32 {{\n    let mut e = 3;\n    match e {{ {arms} }}\n    let z = 1;\n    z\n}}\nfn g() {{}}"
        );
        only(&src, code, 3, col);
    }
    // El error está en mitad de una expresión mayor.
    let src = "fn main() -> i32 {\n  let x = 1 + match 1 { 2 -> 3, _ => 4 } + 5;\n  x\n}";
    only(src, "P0001", 2, 27);
    let src = "fn main() -> i32 {\n  if 1 2 { 1 } else if true { 3 } else { 4 }\n}";
    only(src, "P0001", 2, 8);
    // Tras recuperarse se siguen viendo los errores siguientes.
    let src = "fn main() {\n  match 1 { 1 -> 2 }\n  let = 1;\n}\nfn g( {}";
    let lines: Vec<u32> = errors(src).iter().map(|e| e.1).collect();
    assert_eq!(lines, [2, 3, 5]);
}

#[test]
fn elementos_dentro_de_una_funcion() {
    for item in [
        "const N: i32 = 3;",
        "const T: [i32; 2] = [1, 2];",
        "struct P { x: i32 }",
        "enum E { A, B }",
        "fn g() -> i32 { let y = 1; y }",
    ] {
        let src = format!("fn main() -> i32 {{\n  {item}\n  let z = 1;\n  z\n}}\nfn h() {{}}");
        only(&src, "P0007", 2, 3);
    }
    let src = "fn main() {\n  const N: i32 = 3;\n  let = 1;\n}";
    let lines: Vec<u32> = errors(src).iter().map(|e| e.1).collect();
    assert_eq!(lines, [2, 3]);
    // Un parámetro mal escrito no arrastra al cuerpo de la función.
    only(
        "fn f(a) { const N: i32 = 3; let z = N; }\nfn main() {}",
        "P0001",
        1,
        7,
    );
}

#[test]
fn posicion_de_lo_que_falta() {
    let src = "fn main() -> i32 { print_str(\"a\"); let ñ = \"áéíóú\" 0 }";
    let shown = only(src, "P0001", 1, 51);
    let last = shown.lines().rfind(|l| l.contains('^')).unwrap();
    assert_eq!(last, format!("  | {}^ falta `;` aquí", " ".repeat(50)));
    let src = "fn main() {\n  let s = \"uno\n  dos\"\n  let t = 1;\n}";
    only(src, "P0001", 3, 7);
}

#[test]
fn rango_entre_parentesis() {
    for range in ["(0..8)", "(0..=7)", "(0..8).rev()"] {
        let src = main_with(&format!(
            "for i in {range} {{ print_i32(i); }} let z = 1; z"
        ));
        let shown = only(&src, "P0010", 1, 31);
        assert!(shown.contains("`for i in 0..8`"), "{shown}");
    }
    let sum = "let mut s = 0; for i in (1)..(2 + 2) { s += i; } s";
    assert_eq!(ret(&main_with(sum)), 6);
}

#[test]
fn return_como_elemento_o_extremo_de_un_rango() {
    for body in [
        "let a = [return 5, 1]; a[0]",
        "let a = [1, return 5, 2]; a[0]",
        "let a: [u32; 2] = [return 5, 1]; a[0] as i32",
        "for i in 0..(return 5) { print_i32(i); } 1",
        "for i in (return 5)..3u32 { print_hex(i); } 1",
        "for i in (return 5)..(return 6) { print_i32(i); } 1",
        "loop { let a = [break 5, true]; if a[1] {} }",
    ] {
        assert_eq!(ret(&main_with(body)), 5, "{body}");
    }
    let src = main_with("let a = [return 5, 1, true]; a[0]");
    only(&src, "E0308", 1, 42);
}

#[test]
fn coma_que_falta_entre_campos() {
    for (src, line, col) in [
        ("struct P { x: i32 y: i32 } fn main() {}", 1, 18),
        ("struct P {\n  x: i32\n  pub y: i32,\n} fn main() {}", 2, 9),
        ("enum E { A B(i32) } fn main() {}", 1, 11),
        ("enum E { A(i32) B } fn main() {}", 1, 16),
        (
            "struct P { x: i32 } fn main() { let p = P { x: 1 y: 2 }; }",
            1,
            49,
        ),
    ] {
        let shown = only(src, "P0001", line, col);
        assert!(shown.contains("falta `,` aquí"), "{shown}");
    }
    // Si lo que sigue no es otro campo, falta la llave.
    let shown = only("struct P { x: i32\nfn main() {}", "P0001", 2, 1);
    assert!(shown.contains("se esperaba `}`"), "{shown}");
}

#[test]
fn menor_que_tras_una_conversion_necesita_parentesis() {
    let shown = only(
        &main_with("let x = 3; if x as u32 < 4 { 1 } else { 0 }"),
        "P0004",
        1,
        43,
    );
    assert!(shown.contains("`(x as u32) < y`"), "{shown}");
    only(
        &main_with("let x = 3; (x as u32 << 2) as i32"),
        "P0004",
        1,
        41,
    );
    let body =
        "let x = 3; ((x as u32) < 4 && x as u32 <= 3 && x as i32 > 2 && x as u32 >> 1 == 1) as i32";
    assert_eq!(ret(&main_with(body)), 1);
}
