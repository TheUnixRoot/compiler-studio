//! Regresiones del análisis semántico: tipos, constantes, patrones y código que no termina.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use compiler_core::backend::TargetArch;
use compiler_core::devices::{Platform, TrapKind, Verdict};
use compiler_core::diag::render;
use compiler_core::tast::Ty;
use compiler_core::{check, compile, eval, vm};
use std::time::{Duration, Instant};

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

/// Como `ret`, con `body` dentro de `main`.
#[track_caller]
fn main_ret(body: &str) -> i32 {
    ret(&format!("fn main() -> i32 {{ {body} }}"))
}

/// Diagnósticos del programa como (código, columna), comprobando que están completos.
#[track_caller]
fn diags(src: &str, errors: bool) -> Vec<(String, u32)> {
    let c = check(src);
    let text = render(&c.diagnostics, src, "t.rs");
    c.diagnostics
        .iter()
        .filter(|d| d.is_error() == errors)
        .map(|d| {
            assert!(
                !d.label.is_empty() && (!errors || d.hint.is_some()),
                "{text}"
            );
            (d.code.clone(), d.span.col)
        })
        .collect()
}

/// El programa da exactamente estos errores; devuelve su presentación.
#[track_caller]
fn rejects(src: &str, codes: &[&str]) -> String {
    let c = check(src);
    let shown = render(&c.diagnostics, src, "t.rs");
    assert!(c.program.is_none(), "debía rechazarse:\n{src}");
    let found = diags(src, true);
    let found: Vec<&str> = found.iter().map(|d| d.0.as_str()).collect();
    assert_eq!(found, codes, "{shown}");
    shown
}

/// Códigos de los avisos del programa.
#[track_caller]
fn warnings(src: &str) -> Vec<String> {
    diags(src, false).into_iter().map(|d| d.0).collect()
}

// --- Tamaños -----------------------------------------------------------------

#[test]
fn no_hay_arrays_de_elementos_sin_tamano() {
    let e = "struct E {} struct F { a: E, b: E } fn main() { ";
    rejects(&format!("{e} let _a = [[E {{}}; 9]; 9]; }}"), &["S0003"]);
    rejects(&format!("{e} let _a = [E {{}}, E {{}}]; }}"), &["S0003"]);
    rejects(
        &format!("{e} let _a = [F {{ a: E {{}}, b: E {{}} }}; 3]; }}"),
        &["S0003"],
    );
    rejects(
        "struct E {} struct S { v: [[E; 9]; 9] } fn main() { }",
        &["S0003"],
    );
    rejects(
        "struct E {} const A: [E; 9] = [E {}; 9]; fn main() { }",
        &["S0003", "S0003"],
    );
}

#[test]
fn los_structs_vacios_anidados_tienen_limite() {
    // Cada nivel duplica los valores sin ocupar ni una palabra.
    let mut src = "struct S0 {}".to_owned();
    for i in 0..40 {
        src += &format!(" struct S{} {{ a: S{i}, b: S{i} }}", i + 1);
    }
    src += " fn main() { }";
    let shown = render(&check(&src).diagnostics, &src, "t.rs");
    assert!(shown.contains("error[S0004]"), "{shown}");
    assert!(!shown.contains("error[E0072]"), "{shown}");
}

#[test]
fn los_arrays_anidados_por_inferencia_tienen_limite() {
    let nest = |n| {
        let body = "let a = [a]; ".repeat(n);
        format!("fn main() {{ let a = [1]; {body} let _b = a; }}")
    };
    assert!(check(&nest(80)).program.is_some());
    rejects(&nest(4000), &["S0004"]);
}

#[test]
fn una_cadena_larga_de_structs_no_es_recursiva() {
    let mut src = String::new();
    for i in 0..2000 {
        src += &format!("struct S{i} {{ a: S{} }}\n", i + 1);
    }
    src += "struct S2000 { a: i32 }\nfn main() { }";
    assert_eq!(diags(&src, true), []);
    rejects(
        "struct A { b: B } struct B { a: [A; 2] } fn main() { }",
        &["E0072"],
    );
}

// --- Constantes --------------------------------------------------------------

#[test]
fn una_longitud_puede_depender_de_arrays_y_structs() {
    let main =
        "struct S { v: [i32; N] } fn main() -> i32 { let s = S { v: [1, 2, 3, 9] }; s.v[3] }";
    for n in [
        "const N: i32 = A[0]; const A: [i32; 2] = [4, 5];",
        "const N: i32 = A.len(); const A: [i32; 4] = [0; 4];",
        "const N: i32 = P.x; const P: P2 = P2 { x: M, y: 1 }; struct P2 { x: i32, y: i32 } const M: i32 = 4;",
        "const N: i32 = A[1] - A[0]; const A: [i32; B.len()] = [1, 5]; const B: [i32; 2] = [0; 2];",
    ] {
        assert_eq!(ret(&format!("{n} {main}")), 9);
    }
    assert_eq!(
        ret("const A: [i32; 2] = [3, 4]; const P: S = S { n: 5 }; struct S { n: i32 }
             fn f(v: &[i32; A[0]]) -> i32 { v[2] }
             fn main() -> i32 { let v = [7; A.len()]; let w = [8; P.n]; f(&[1, 2, 6]) + v[1] + w[4] }"),
        21
    );
}

#[test]
fn los_ciclos_entre_constantes_y_tipos_se_detectan() {
    for src in [
        "const N: i32 = A[0]; const A: [i32; N] = [1]; fn main() { }",
        "const A: [i32; A.len()] = [1]; fn main() { }",
        "const A: i32 = B[0]; const B: [i32; A] = [A; A]; struct S { a: [i32; B.len()] } fn main() { }",
        "struct S { v: [i32; N] } const N: i32 = A.len(); const A: [S; 1] = [S { v: [1] }]; fn main() { }",
        "struct S { v: [i32; N] } const N: i32 = S { v: [1] }.v[0]; fn main() { }",
    ] {
        rejects(src, &["E0391"]);
    }
}

#[test]
fn un_error_anterior_no_hace_fallar_las_constantes() {
    let src = "const N: i32 = 3; fn f(_a: Nope) {} fn main() -> i32 { match 5 { N => 1, 4 => 2, _ => 3 } }";
    rejects(src, &["E0412"]);
    assert!(warnings(src).is_empty());
    rejects(
        "fn main() { let _a = [0; -3]; let _b = [0; 0]; let _c = [0; 99999999]; let _d = [0; true]; }",
        &["S0004", "S0004", "S0004", "E0308"],
    );
}

#[test]
fn desbordarse_en_una_constante_es_un_solo_error() {
    let src = "const D: u32 = 0 - 1; fn main() -> i32 { D as i32 }";
    rejects(src, &["E0080"]);
    assert!(warnings(src).is_empty());
    let min = "const M: i32 = -2147483648;";
    rejects(
        &format!("{min} const K: i32 = -M; fn main() -> i32 {{ K }}"),
        &["E0080"],
    );
    assert_eq!(ret(&format!("{min} fn main() -> i32 {{ M }}")), i32::MIN);
    assert_eq!(
        warnings(&format!("{min} fn main() -> i32 {{ -M }}")),
        ["arithmetic_overflow"]
    );
}

#[test]
fn las_longitudes_con_usize_lo_explican() {
    let src = "const N: i32 = 3; fn main() { let _a = [0; N as usize]; }";
    let shown = rejects(src, &["E0412"]);
    assert!(shown.contains("como longitud"), "{shown}");
    rejects("fn main() { let n = 3; let _a = [0; n]; }", &["E0435"]);
}

// --- Código que no termina ----------------------------------------------------

#[test]
fn un_return_dentro_de_un_operando_no_se_pierde() {
    for body in [
        "match (return 5) { _ => 7 }",
        "match (return 5) { x if x > 2 => x, _ => 1 }",
        "let _x = (return 5) as u32; 7",
        "let _x = !(return 5); 7",
        "let _x = -(return 5); 7",
        "let _x = [return 5; 3]; 7",
        "let _x = &(return 5); 7",
        "let x = return 5; x + 1",
        "let x = return 5; let v = [x; 3]; v[0]",
        "let x: [i32; 2] = return 5; x[1]",
        "*(return 5)",
        "(return 5).x",
        "(return 5)[0]",
        "(return 5).len()",
        "let v = [1, 2]; v[return 5]",
        "let mut v = [1, 2]; v[return 5] = 3; v[0]",
        "for i in (return 5)..3 { print_i32(i); } 7",
    ] {
        assert_eq!(main_ret(body), 5, "{body}");
    }
    assert_eq!(
        ret("fn f(a: &i32) -> i32 { *a } fn main() -> i32 { f(&(return 5)); 7 }"),
        5
    );
}

#[test]
fn un_break_dentro_de_un_operando_no_se_pierde() {
    assert_eq!(
        main_ret("let mut n = 0; loop { n += 1; let _x = -(break); } n + 7"),
        8
    );
    assert_eq!(
        main_ret("let mut n = 0; while n < 5 { n += 1; match (continue) { _ => {} } } n"),
        5
    );
    assert_eq!(
        main_ret("let mut n = 0; loop { n += 1; let _t = [if n == 4 { break } else { 2 }; 2]; } n"),
        4
    );
}

#[test]
fn el_valor_final_inalcanzable_tambien_se_comprueba() {
    for body in [
        "return 5; \"hola\"",
        "return 5; { }",
        "let x: i32 = { return 5; [true] }; x",
        "let c = 1 > 2; let x: i32 = if c { return 5; \"hola\" } else { 3 }; x",
        "let c = 1 > 2; let x: i32 = match c { true => { return 5; \"hola\" } _ => 3 }; x",
    ] {
        rejects(&format!("fn main() -> i32 {{ {body} }}"), &["E0308"]);
    }
    assert_eq!(main_ret("return 5; { 3 }"), 5);
}

#[test]
fn una_llamada_con_un_argumento_que_no_termina_tampoco_termina() {
    let g = "fn g(_a: i32) {} fn main() -> i32 { let c = 1 > 2;";
    assert_eq!(ret(&format!("{g} g(return 1); }}")), 1);
    assert_eq!(
        ret(&format!(
            "{g} if c {{ g(return 1); }} else {{ g(return 2); }} }}"
        )),
        2
    );
    // Aquí el final sí se alcanza.
    rejects(&format!("{g} if c {{ g(return 1); }} }}"), &["E0308"]);
}

#[test]
fn no_se_sale_del_bucle_desde_la_condicion_del_while() {
    rejects(
        "fn main() { loop { while { if true { break; } true } {} } }",
        &["E0590"],
    );
    rejects("fn main() { while { continue; } {} }", &["E0590"]);
    assert_eq!(
        main_ret(
            "let mut n = 0; while { loop { n += 1; if n > 3 { break; } } n < 6 } { n += 10; } n"
        ),
        15
    );
}

#[test]
fn un_programa_con_tipos_erroneos_no_se_da_por_bueno() {
    let mut p = check("fn main() -> i32 { 1 }").program.unwrap();
    assert!(p.is_typed());
    p.fns[0].body.ty = Ty::I32;
    if let Some(tail) = &mut p.fns[0].body.tail {
        tail.ty = Ty::Error;
    }
    assert!(!p.is_typed());
}

// --- Patrones ----------------------------------------------------------------

#[test]
fn el_match_no_decide_el_tipo_de_un_entero() {
    assert_eq!(
        main_ret("let s = 0; match s { 1 => {} _ => {} } let u: u32 = s; u as i32 + 4"),
        4
    );
    assert_eq!(
        main_ret(
            "let x = 3; let r = match x { 0..=2147483647 => 1, 2147483648..=4294967295 => 2 };
             let _y: u32 = x; r"
        ),
        1
    );
    let late = |arms: &str| {
        format!(
            "fn main() -> i32 {{ let x = 3; let r = match x {{ {arms} }}; let _y: u32 = x; r }}"
        )
    };
    rejects(&late("-1 => 1, _ => 2"), &["L0006"]);
    rejects(&late("0..=9 => 1"), &["E0004"]);
}

#[test]
fn el_sufijo_de_un_patron_cuenta() {
    let on = |ty, pat| {
        format!("fn main() -> i32 {{ let x: {ty} = 3; match x {{ {pat} => 1, _ => 2 }} }}")
    };
    rejects(&on("i32", "5u32"), &["E0308"]);
    rejects(&on("u32", "1..=5i32"), &["E0308"]);
    assert_eq!(ret(&on("u32", "1u32..=5")), 1);
}

#[test]
fn un_match_erroneo_declara_las_variables_de_sus_patrones() {
    let e = "enum E { A(i32), B }";
    rejects(
        &format!("{e} fn main() -> i32 {{ match nada {{ E::A(x) => x, E::B => 0 }} }}"),
        &["E0425"],
    );
    // Los errores de las guardas y de los demás brazos se siguen viendo.
    rejects(
        &format!("{e} fn main() -> i32 {{ match \"a\" {{ E::A(x) if x > no => x, _ => 0 }} }}"),
        &["S0007", "E0425"],
    );
    rejects(
        &format!("{e} fn main() -> i32 {{ match E::B {{ E::Z(x) => x, E::B(y) => y, _ => 0 }} }}"),
        &["E0599", "E0023"],
    );
}

#[test]
fn muchos_comodines_con_guarda_se_revisan_deprisa() {
    let variants: Vec<String> = (0..4000).map(|i| format!("V{i}")).collect();
    let src = format!(
        "enum E {{ {} }} fn f(e: &E, b: bool) -> i32 {{ match e {{ {} if b => 1, _ => 2 }} }}
         fn main() -> i32 {{ f(&E::V0, false) }}",
        variants.join(","),
        vec!["_"; 12_000].join("|")
    );
    let start = Instant::now();
    assert!(check(&src).program.is_some());
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn la_cobertura_por_variantes_sigue_siendo_exacta() {
    let f = |arms: &str| {
        format!(
            "enum E {{ A(bool), B }} fn f(e: &E, _b: bool) -> i32 {{ match e {{ {arms} }} }}
             fn main() -> i32 {{ f(&E::A(true), false) }}"
        )
    };
    let all = "E::A(true) => 1, E::A(false) => 2, E::B => 3";
    assert_eq!(ret(&f(all)), 1);
    assert!(warnings(&f(all)).is_empty());
    for extra in ["_ => 4", "_ if _b => 4", "E::A(_) => 4"] {
        let src = f(&format!("{all}, {extra}"));
        assert_eq!(warnings(&src), ["unreachable_patterns"], "{extra}");
    }
    rejects(&f("E::A(true) => 1, E::B => 3, _ if _b => 4"), &["E0004"]);
}

// --- Nombres y mensajes ------------------------------------------------------

#[test]
fn el_guion_bajo_no_es_un_nombre() {
    assert_eq!(
        ret(
            "const _: i32 = 3; const _: u32 = 4; fn f(_: i32, _: i32) -> i32 { 3 }
             fn main() -> i32 { let mut n = 0; for _ in 0..4 { n += f(1, 2); } n }"
        ),
        12
    );
    rejects("const _: i32 = true; fn main() { }", &["E0308"]);
    rejects(
        "fn f(_: i32) -> i32 { _ + 1 } fn main() { f(3); }",
        &["E0425"],
    );
    rejects("fn main() { for _ in 0..3 { print_i32(_); } }", &["E0425"]);
    rejects("fn _() {} fn main() { }", &["E0428"]);
}

#[test]
fn las_ramas_aceptan_una_referencia_mutable_donde_basta_una_compartida() {
    let vars = "let mut a = 1; let x = 2; let b = true;";
    for (value, want) in [
        ("if b { &x } else { &mut a }", 2),
        ("if b { &mut a } else { &x }", 1),
        ("match b { true => &mut a, false => &x }", 1),
        ("{ &mut a }", 1),
    ] {
        let body = format!("{vars} let r: &i32 = {value}; *r + (x + b as i32) * 0");
        assert_eq!(main_ret(&body), want, "{value}");
    }
}

#[test]
fn lo_usado_en_una_expresion_erronea_no_se_da_por_no_usado() {
    let src = "enum E { A(i32), B } fn f(a: i32, b: i32) -> E { E::A(a, b) }
               fn main() { let v = 3; no[v]; f(1, 2); }";
    rejects(src, &["E0061", "E0425"]);
    assert!(warnings(src).is_empty());
}

#[test]
fn los_mensajes_sugieren_codigo_que_existe() {
    let shown = rejects("fn main() { let _x = 1 + true; }", &["E0308"]);
    assert!(shown.contains("as i32"), "{shown}");
    let shown = rejects("fn main() { let _x = 1u32 + true; }", &["E0308"]);
    assert!(shown.contains("as u32"), "{shown}");
    let shown = rejects(
        "fn main() -> i32 { let v = [1, 2]; { v }.len() }",
        &["S0009"],
    );
    assert!(!shown.contains("solo existe en arrays"), "{shown}");
    rejects("fn main() -> i32 { let v = 3; v.len() }", &["E0599"]);
    rejects("const A: i32 = return 3; fn main() { }", &["E0572"]);
}

// --- `break` dentro del valor de otro `break` ---------------------------------

#[test]
fn un_break_dentro_del_valor_de_otro_decide_el_tipo_del_bucle() {
    let p = "struct P { x: i32 } fn eat(p: P) -> i32 { p.x }";
    let once = "let p = loop { break { break P { x: 4 }; }; };";
    assert_eq!(
        ret(&format!("{p} fn main() -> i32 {{ {once} eat(p) + 1 }}")),
        5
    );
    rejects(
        &format!("{p} fn main() -> i32 {{ {once} eat(p) + eat(p) }}"),
        &["E0382"],
    );
    assert_eq!(
        main_ret("let x: u32 = loop { break { break 7; }; }; x as i32"),
        7
    );
    let f = "fn f(c: bool) -> i32 { loop { break { if c { break 1; } 2 }; } }";
    assert_eq!(
        ret(&format!(
            "{f} fn main() -> i32 {{ f(true) + f(false) * 10 }}"
        )),
        21
    );
    for body in [
        "loop { break { if c { break 1; } true }; };",
        "loop { break { if c { break; } 5 }; }",
    ] {
        rejects(
            &format!("fn main() {{ let c = 1 < 2; {body} }}"),
            &["E0308"],
        );
    }
}

// --- `let _ = lugar;` ---------------------------------------------------------

#[test]
fn descartar_un_lugar_lo_evalua() {
    let items = "struct P { x: i32 }
        fn f(n: &mut i32) -> i32 { *n += 1; *n }
        fn mk(n: &mut i32) -> P { *n += 5; P { x: 1 } }";
    for (body, want) in [
        ("let a = [1, 2]; let _ = a[f(&mut n)];", 1),
        ("let a = [1, 2]; let _: i32 = a[f(&mut n)];", 1),
        ("let _ = mk(&mut n).x;", 5),
        // Ni lo mueve ni lo lee.
        (
            "let a = [P { x: 3 }, P { x: 9 }]; let _ = a[f(&mut n)]; n += a[1].x;",
            10,
        ),
        (
            "let p = P { x: 3 }; let _ = p; n += p.x; let q = p; let _ = p.x; n += q.x;",
            6,
        ),
        (
            "let mut a = [1, 2]; let r = &mut a; let _ = a[f(&mut n)]; n += r[1];",
            3,
        ),
        ("let x = return 8; let _ = x;", 8),
    ] {
        let src = format!("{items} fn main() -> i32 {{ let mut n = 0; {body} n }}");
        assert_eq!(ret(&src), want, "{body}");
    }
    let src =
        format!("{items} fn main() {{ let mut n = 1; let a = [1, 2]; let _ = a[f(&mut n)]; }}");
    for t in TargetArch::ALL {
        let c = compile(&src, t, 2);
        let run = vm::run(&c.output.unwrap(), 10_000).outcome;
        assert_eq!(run.trap.unwrap().kind, TrapKind::IndexOutOfBounds);
        let oracle = eval::run(&c.program.unwrap(), t.platform(), 10_000);
        assert_eq!(oracle.trap.unwrap().kind, TrapKind::IndexOutOfBounds);
    }
    rejects("fn main() { let a = [1, 2]; let _ = a[2]; }", &["E0080"]);
    // Indexar sí exige que el array exista.
    let moved = "let a = [P { x: 3 }]; let b = a; let _ = a[0]; b[0].x";
    rejects(
        &format!("struct P {{ x: i32 }} fn main() -> i32 {{ {moved} }}"),
        &["E0382"],
    );
}

// --- Referencias en operaciones -----------------------------------------------

#[test]
fn una_referencia_compartida_sirve_de_operando() {
    let vars = "let v = 5; let r = &v; let q = &3;";
    for (e, want) in [
        ("-r + r * q + (r << 1) + (1 << q) + !q + 7 / r - r % q", 23),
        ("(r < q) as i32 + (r == r) as i32", 1),
        ("{ let mut x = 1; x += r; x <<= q; x }", 48),
        ("{ let b = &true; (!b | (b ^ false)) as i32 }", 1),
    ] {
        assert_eq!(main_ret(&format!("{vars} {e}")), want, "{e}");
    }
}

#[test]
fn donde_hace_falta_el_valor_se_pide_seguir_la_referencia() {
    let vars = "let mut v = 5; let mut w = 1;";
    for (code, body) in [
        ("E0369", "let r = &v; r < 6;"),
        ("E0369", "let r = &v; 6 == r;"),
        ("E0369", "let r = &mut v; r + 1;"),
        ("E0369", "let r = &mut v; 1 + r;"),
        ("E0369", "let r = &mut v; w += r;"),
        ("E0369", "let r = &mut v; let s = &w; r < s;"),
        ("E0369", "let r = &mut v; let s = &mut w; r == s;"),
        ("E0600", "let r = &mut v; -r;"),
        ("E0605", "let r = &v; r as u32;"),
        ("E0277", "let r = &v; for i in 0..r { print_i32(i); }"),
        ("E0277", "let r = &v; for i in r..9 { print_i32(i); }"),
        ("E0277", "let r = &v; let a = [1, 2]; w = a[r];"),
    ] {
        let shown = rejects(&format!("fn main() {{ {vars} {body} }}"), &[code]);
        assert!(shown.contains("escribe `*r`"), "{body}:\n{shown}");
    }
    let shown = rejects("fn main() { let v = 1; let _x = &v + 1; }", &["E0369"]);
    assert!(shown.contains("quita el `&`"), "{shown}");
}

// --- Constantes: nombres y evaluación -----------------------------------------

#[test]
fn el_nombre_de_una_constante_no_sirve_para_una_variable() {
    for main in [
        "fn main() -> i32 { let X = 5; X }",
        "fn main() -> i32 { let mut s = 0; for X in 0..5 { s += X; } s }",
        "fn f(X: i32) -> i32 { X } fn main() -> i32 { f(3) }",
    ] {
        let src = format!("const X: i32 = 3; {main}");
        let shown = rejects(&src, &["E0005"]);
        assert!(shown.contains("la constante se declara aquí"), "{shown}");
    }
    assert_eq!(
        ret("const X: i32 = 3; fn main() -> i32 { let _ = X; match 3 { X => 1, _ => 2 } }"),
        1
    );
}

#[test]
fn el_resto_tambien_se_desborda() {
    let min = "(-2147483647 - 1) % -1";
    rejects(
        &format!("const M: i32 = {min}; fn main() -> i32 {{ M }}"),
        &["E0080"],
    );
    let src = format!("fn main() -> i32 {{ {min} }}");
    assert_eq!(warnings(&src), ["arithmetic_overflow"]);
    assert_eq!(ret(&src), 0);
}

#[test]
fn lo_que_no_se_evalua_no_falla() {
    for e in [
        "false && 1 / 0 == 0",
        "false && 1 << 40 == 0",
        "false && A[5] == 0",
    ] {
        let src = format!(
            "const A: [i32; 2] = [1, 2]; const B: bool = {e};
             fn main() -> i32 {{ let b = {e}; (B || b) as i32 }}"
        );
        assert_eq!(ret(&src), 0, "{e}");
    }
    for body in [
        "(true || 1 / 0 == 0) as i32",
        "if false { 1 / 0 } else { 1 }",
        "if true { 1 } else { 1 / 0 }",
        "while false && true { print_i32(1 / 0); } 1",
        "if true { return 1; print_i32(1 / 0); } 2",
    ] {
        assert_eq!(main_ret(body), 1, "{body}");
    }
    for e in ["true && 1 / 0 == 0", "false || 1 % 0 == 0", "1 << 32 == 0"] {
        rejects(
            &format!("const B: bool = {e}; fn main() {{ let _ = B; }}"),
            &["E0080"],
        );
        rejects(&format!("fn main() {{ let _b = {e}; }}"), &["E0080"]);
    }
}

#[test]
fn un_literal_con_signo_o_negado_toma_el_tipo_de_la_conversion() {
    assert_eq!(main_ret("let x = !4294967295 as u32; x as i32"), 0);
    assert_eq!(main_ret("let x = !-1 as i32; x"), 0);
    assert_eq!(main_ret("let x = { 4294967295 } as u32; x as i32"), -1);
    assert_eq!(main_ret("let x = -1i32 as u32; x as i32"), -1);
    let shown = rejects("fn main() { let _x = -1 as u32; }", &["E0600"]);
    assert!(shown.contains("`-1i32 as u32`"), "{shown}");
}

#[test]
fn ramas_que_no_terminan_con_un_valor_inalcanzable() {
    for body in [
        "if c { return 1; 0 } else { return 2; 0 }",
        "match c { true => { return 1; 0 }, false => { return 2; 0 } }",
    ] {
        let src = format!("fn g(c: bool) -> i32 {{ {body} }} fn main() -> i32 {{ g(true) }}");
        assert_eq!(ret(&src), 1);
    }
    rejects(
        "fn g(c: bool) -> i32 { if c { return 1; true } else { return 2; 0 } } fn main() { g(true); }",
        &["E0308"],
    );
}

#[test]
fn los_indices_de_len_se_comprueban_en_las_constantes() {
    let a = "const A: [[i32; 2]; 2] = [[1, 2], [3, 4]];";
    let main = "fn main() -> i32 { N }";
    rejects(
        &format!("{a} const N: i32 = A[5].len() as i32; {main}"),
        &["E0080"],
    );
    let ok = format!("{a} const N: i32 = A[1].len() as i32; {main}");
    assert_eq!(ret(&ok), 2);
}

#[test]
fn una_variable_tapa_a_la_funcion() {
    let f = "fn n(v: i32) -> i32 { v }";
    rejects(&format!("{f} fn main() {{ let n = 1; n(n); }}"), &["E0618"]);
    rejects("fn main() { let print_i32 = 3; print_i32(4); }", &["E0618"]);
    let ok = format!("{f} fn main() -> i32 {{ {{ let n = 1; print_i32(n); }} n(2) }}");
    assert_eq!(ret(&ok), 2);
}

#[test]
fn solo_se_repite_lo_que_rust_repite() {
    let p = "struct P { x: i32 } const Q: P = P { x: 4 };";
    for v in ["P { x: 1 }", "[P { x: 1 }]"] {
        rejects(
            &format!("{p} fn main() {{ let _a = [{v}; 3]; }}"),
            &["E0277"],
        );
    }
    let src =
        format!("{p} fn main() -> i32 {{ let a = [Q; 3]; let b = [[1; 2]; 3]; a[2].x + b[2][1] }}");
    assert_eq!(ret(&src), 5);
}

#[test]
fn el_indice_no_cambia_la_referencia_que_se_suma() {
    let vars = "let x = 1; let y = 10; let mut r = &x; let mut a = [0, 0];";
    let shown = rejects(
        &format!("fn main() {{ {vars} a[{{ r = &y; 0 }}] += r; }}"),
        &["S0010"],
    );
    assert!(shown.contains("calcula antes el índice"), "{shown}");
    let body = format!("{vars} a[{{ r = &y; 0 }}] += *r; a[1] += r; a[0] * 100 + a[1]");
    assert_eq!(main_ret(&body), 110);
}

#[test]
fn comparar_con_una_referencia_explicita() {
    let shown = rejects(
        "fn main() { let a = 1; let r = &a; if r == &a {} }",
        &["E0369"],
    );
    assert!(shown.contains("a `&entero` y `&entero`"), "{shown}");
    assert!(shown.contains("sin `&`, y con `*`"), "{shown}");
}

#[test]
fn valores_inalcanzables_de_tipos_distintos_sin_tipo_esperado() {
    let program = |v: &str| {
        format!("fn g(c: bool) -> i32 {{ let _v = {v}; 7 }} fn main() -> i32 {{ g(true) }}")
    };
    for v in [
        "if c { return 1; 0 } else { return 2; true }",
        "match c { true => { return 1; 0 }, _ => { return 2; true } }",
        "if c { return 1; } else if c { return 1; 0 } else { return 2; true }",
    ] {
        rejects(&program(v), &["E0308"]);
    }
    for v in [
        "if c { return 1; 0 } else { return 2; 5u32 }",
        "if c { return 1; } else { return 2; true }",
    ] {
        assert_eq!(ret(&program(v)), 1);
    }
}
