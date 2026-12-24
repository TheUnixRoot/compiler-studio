//! Lexer, parser, tipos, exhaustividad, Mini Borrow Checker e intérprete de referencia.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use compiler_core::devices::{Platform, TrapKind};
use compiler_core::diag::render;
use compiler_core::{check, eval};

/// Ejecuta un programa válido y devuelve (retorno, consola).
fn run(src: &str) -> (i32, String) {
    let c = check(src);
    let shown = render(&c.diagnostics, src, "t.rs");
    let p = c.program.unwrap_or_else(|| panic!("no compila:\n{shown}"));
    let o = eval::run(&p, Platform::Soc, 10_000_000);
    assert_eq!(o.trap, None, "{src}");
    (o.ret, o.devices.console())
}

fn ret(body: &str) -> i32 {
    run(&format!("fn main() -> i32 {{ {body} }}")).0
}

fn trap(src: &str) -> TrapKind {
    let c = check(src);
    let shown = render(&c.diagnostics, src, "t.rs");
    let p = c.program.unwrap_or_else(|| panic!("no compila:\n{shown}"));
    eval::run(&p, Platform::Soc, 1_000_000)
        .trap
        .expect("debía fallar")
        .kind
}

/// Comprueba que hay un error con ese código justo en el texto marcado con `«…»`.
#[track_caller]
fn fails(code: &str, marked: &str) {
    let start = marked.find('«').expect("falta «");
    let src = marked.replace(['«', '»'], "");
    let end = marked.find('»').expect("falta »") - '«'.len_utf8();
    let before = &src[..start];
    let line = before.matches('\n').count() as u32 + 1;
    let col = before.rsplit('\n').next().unwrap_or("").chars().count() as u32 + 1;
    let c = check(&src);
    let shown = render(&c.diagnostics, &src, "t.rs");
    assert!(c.program.is_none(), "debía rechazarse:\n{src}");
    let hit = c
        .diagnostics
        .iter()
        .find(|d| d.is_error() && d.code == code && (d.span.line, d.span.col) == (line, col));
    let d = hit.unwrap_or_else(|| panic!("no hay {code} en {line}:{col}\n{shown}"));
    assert_eq!(
        &src[d.span.start as usize..d.span.end as usize],
        &src[start..end],
        "{shown}"
    );
    assert!(shown.contains('^'), "{shown}");
}

/// Compila sin ningún diagnóstico.
#[track_caller]
fn clean(src: &str) {
    let c = check(src);
    let shown = render(&c.diagnostics, src, "t.rs");
    assert!(c.diagnostics.is_empty(), "{shown}");
}

// --- Programas válidos -------------------------------------------------------

#[test]
fn expresiones_y_precedencia() {
    assert_eq!(ret("1 + 2 * 3 - 4 / 2"), 5);
    assert_eq!(ret("(1 + 2) * 3"), 9);
    assert_eq!(ret("7 % 4 + (-7) % 4 + -7 / 2"), -3);
    assert_eq!(ret("1 | 6 & 3 ^ 8"), 1 | ((6 & 3) ^ 8));
    assert_eq!(ret("1 << 4 >> 2"), 4);
    assert_eq!(ret("-16 >> 2"), -4);
    assert_eq!(ret("((0u32 - 16) >> 28) as i32"), 15);
    assert_eq!(ret("!5"), !5);
    assert_eq!(ret("0xFF + 0b101 + 0o17 + 1_000"), 255 + 5 + 15 + 1000);
    assert_eq!(ret("-2147483648"), i32::MIN);
    assert_eq!(ret("let a = 2147483647; a + 1"), i32::MIN);
    assert_eq!(
        ret("let a = -2147483648; let b = -1; a / b + a % b"),
        i32::MIN
    );
    assert_eq!(ret("if 1 < 2 && 3 >= 3 || false { 10 } else { 20 }"), 10);
    assert_eq!(ret("-1i32 as u32 as i32"), -1);
    assert_eq!(ret("(4294967295 as u32 > 1) as i32"), 1);
    assert_eq!(ret("true as i32 + ('A' as u32) as i32"), 66);
}

#[test]
fn cortocircuito() {
    let src = "fn t(x: i32) -> bool { print_i32(x); x > 1 }
        fn main() { if t(1) && t(2) { } if t(3) || t(4) { } let _ = t(5) || t(6); }";
    assert_eq!(run(src).1, "135");
}

#[test]
fn control_de_flujo() {
    assert_eq!(ret("let mut s = 0; for i in 0..10 { if i == 7 { break; } if i % 2 == 0 { continue; } s += i; } s"), 9);
    assert_eq!(ret("let mut s = 0; for i in 1..=4 { s += i; } s"), 10);
    assert_eq!(ret("let mut n = 0; while n < 5 { n += 2; } n"), 6);
    assert_eq!(
        ret("let mut n = 0; let x = loop { n += 1; if n == 4 { break n * 10; } }; x"),
        40
    );
    assert_eq!(ret("let y = { let a = 3; a * a }; y"), 9);
    assert_eq!(ret("for i in 5..2 { return i; } 1"), 1);
    assert_eq!(
        ret("let mut n = 0; for i in 2147483646..=2147483647 { n += 1; if i < 0 { return 9; } } n"),
        2
    );
}

#[test]
fn structs_arrays_y_referencias() {
    let src = "
        struct Punto { x: i32, y: i32 }
        struct Caja { a: Punto, v: [i32; 3] }
        fn mover(p: &mut Punto, dx: i32) { p.x += dx; (*p).y -= dx; }
        fn suma(v: &[i32; 3]) -> i32 { let mut s = 0; for i in 0..v.len() { s += v[i]; } s }
        fn doblar(v: &mut [i32; 3]) { for i in 0..3 { v[i] *= 2; } }
        fn nueva(x: i32) -> Caja { Caja { v: [x; 3], a: Punto { x, y: 0 } } }
        fn main() -> i32 {
            let mut c = nueva(5);
            mover(&mut c.a, 3);
            doblar(&mut c.v);
            c.v[1] = 100;
            print_i32(c.a.x); print_char(32); print_i32(c.a.y); print_char(32);
            suma(&c.v)
        }";
    assert_eq!(run(src), (120, "8 -3 ".to_owned()));
}

#[test]
fn enums_y_match() {
    let src = "
        enum Op { Push(i32), Flag(bool), Add, Halt }
        fn f(o: &Op) -> i32 { match o { Op::Push(v) => *v, Op::Flag(b) => if *b { 1 } else { 2 }, Op::Add => 3, Op::Halt => 4 } }
        fn g(o: &mut Op) { match o { Op::Push(v) => { *v += 1; } _ => {} } }
        fn h(n: i32) -> i32 { match n { 0 => 10, 1 | 2 => 20, 3..=9 => 30, x if x < 0 => -x, _ => 40 } }
        fn main() -> i32 {
            let mut p = Op::Push(41);
            g(&mut p);
            let t = match p { Op::Push(0) => 0, Op::Push(v) => v, _ => 9 };
            t * 1000000 + f(&Op::Flag(false)) * 100000 + f(&Op::Add) * 10000 + h(2) * 100 + h(-7) + h(5) - f(&Op::Halt)
        }";
    assert_eq!(run(src).0, 42_232_033);
}

#[test]
fn constantes() {
    let src = "
        const TOTAL: i32 = N * 2 + 1;
        const N: i32 = 4;
        #[derive(Clone, Copy)]
        enum E { A(i32), B }
        const TABLA: [[i32; N]; 2] = [[1, 2, 3, N], [5; N]];
        const PROG: [E; 3] = [E::A(TABLA[0][2]), E::B, E::A(7)];
        fn main() -> i32 {
            let mut s = TOTAL;
            for i in 0..3 { s += match PROG[i] { E::A(v) => v, E::B => 100 }; }
            let copia = TABLA;
            s + copia[1][3] + TABLA[0][3]
        }";
    assert_eq!(run(src).0, 9 + 3 + 100 + 7 + 5 + 4);
}

#[test]
fn recursion_y_consola() {
    let src = "fn fib(n: i32) -> i32 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() { print_str(\"fib=\"); print_i32(fib(15)); print_char(10); print_hex(48879); }";
    assert_eq!(run(src).1, "fib=610\n0x0000beef");
}

#[test]
fn inferencia_de_enteros() {
    let src = "fn f(x: u32) -> u32 { x }
        fn main() -> i32 { let mut a = 0; a += f(3000000000); let v = [0, a]; (v[1] >> 28) as i32 }";
    assert_eq!(run(src).0, 11);
}

#[test]
fn errores_de_ejecucion() {
    assert_eq!(
        trap("fn main() -> i32 { let a = [1, 2]; let mut i = 0; while i < 9 { i += 1; } a[i] }"),
        TrapKind::IndexOutOfBounds
    );
    assert_eq!(
        trap("fn main() -> i32 { let a = [1, 2]; let mut i = 0; i -= 1; a[i] }"),
        TrapKind::IndexOutOfBounds
    );
    assert_eq!(
        trap("fn d(a: i32, b: i32) -> i32 { a / b } fn main() -> i32 { d(1, 0) }"),
        TrapKind::DivisionByZero
    );
    assert_eq!(trap("fn main() { loop {} }"), TrapKind::StepLimit);
    assert_eq!(
        trap("fn f(n: i32) -> i32 { f(n + 1) + 1 } fn main() -> i32 { f(0) }"),
        TrapKind::StackOverflow
    );
    assert_eq!(
        trap("fn main() { let mut a = 0x4000_4000u32; a += 0x100; mmio_write(a, 1); }"),
        TrapKind::BadMmio
    );
}

#[test]
fn pantalla_y_gpio() {
    let src = "fn main() { mmio_write(0x40004008, 7); mmio_write(0x40000004, 0xFF); mmio_write(0x4000400C, 1);
        mmio_write(0x40000008, 9); mmio_write(0x40030000, 0x1FFFF); mmio_write(0x40030008, mmio_read(0x40004000)); }";
    let p = check(src).program.expect("compila");
    let o = eval::run(&p, Platform::Soc, 1000);
    let px = o.devices.screen().expect("hay pantalla");
    assert_eq!((px.len(), px[0], px[1], px[2]), (4096, 7, 0xFF, 7));
    assert_eq!((o.devices.leds, o.devices.seven_seg), (0xFFFF, 64));
}

// --- Borrow checker ----------------------------------------------------------

#[test]
fn mutar_lo_inmutable() {
    fails(
        "E0384",
        "fn main() { let x = 1;\n    «x» = 2; print_i32(x); }",
    );
    fails("E0384", "fn main() -> i32 { let x = 1; «x» += 2; x }");
    fails(
        "E0594",
        "fn main() { let a = [1, 2];\n «a[0]» = 5; print_i32(a[0]); }",
    );
    fails(
        "E0596",
        "fn f(x: &mut i32) { *x = 1; } fn main() { let y = 1; f(&mut «y»); }",
    );
    fails(
        "E0384",
        "fn f(x: i32) -> i32 { «x» = 1; x } fn main() { f(1); }",
    );
}

#[test]
fn uso_tras_mover() {
    let s = "struct P { x: i32 }\nfn come(p: P) -> i32 { p.x }\n";
    fails(
        "E0382",
        &format!("{s}fn main() -> i32 {{ let p = P {{ x: 1 }};\n  let q = p;\n  «p.x» + q.x }}"),
    );
    fails(
        "E0382",
        &format!("{s}fn main() -> i32 {{ let p = P {{ x: 1 }}; come(p) + come(«p») }}"),
    );
    fails(
        "E0382",
        "fn main() -> i32 { let a = [1, 2]; let b = a; «a[0]» + b[0] }",
    );
    fails(
        "E0382",
        &format!(
            "{s}fn main() -> i32 {{ let p = P {{ x: 1 }}; if p.x > 0 {{ come(p); }}\n «p.x» }}"
        ),
    );
    fails("E0382", &format!("{s}fn main() {{ let p = P {{ x: 1 }}; let mut i = 0; while i < 2 {{ come(«p»); i += 1; }} }}"));
    clean(&format!(
        "{s}fn main() {{ let p = P {{ x: 1 }}; loop {{ come(p); break; }} }}"
    ));
    clean(&format!(
        "{s}fn main() -> i32 {{ let mut p = P {{ x: 1 }}; come(p); p = P {{ x: 2 }}; p.x }}"
    ));
    clean(&format!(
        "{s}fn main() -> i32 {{ let p = P {{ x: 1 }}; if p.x > 0 {{ come(p) }} else {{ p.x }} }}"
    ));
}

#[test]
fn mover_fuera_de_un_prestamo() {
    let s = "struct P { x: i32 }\nfn come(p: P) -> i32 { p.x }\n";
    fails(
        "E0507",
        &format!("{s}fn f(p: &P) -> i32 {{ come(«*p») }} fn main() {{ f(&P {{ x: 1 }}); }}"),
    );
    fails(
        "E0508",
        &format!("{s}fn main() {{ let a = [P {{ x: 1 }}, P {{ x: 2 }}]; come(«a[0]»); }}"),
    );
}

#[test]
fn aliasing_xor_mutabilidad() {
    let f = "fn f(a: &mut i32, b: &i32) { *a = *b; }\nfn g(a: &mut i32, b: &mut i32) { *a = *b; *b = 1; }\n";
    fails(
        "E0502",
        &format!("{f}fn main() {{ let mut x = 1; f(&mut x, &«x»); }}"),
    );
    fails(
        "E0499",
        &format!("{f}fn main() {{ let mut x = 1; g(&mut x, &mut «x»); }}"),
    );
    fails(
        "E0499",
        "fn main() { let mut x = 1; let a = &mut x;\n let b = &mut «x»; *a = 1; *b = 2; }",
    );
    fails(
        "E0502",
        "fn main() { let mut x = 1; let a = &mut x; let b = &«x»; *a = *b; }",
    );
    fails(
        "E0502",
        "fn main() { let mut x = 1; let b = &x; let a = &mut «x»; *a = *b; }",
    );
    fails(
        "E0506",
        "fn main() -> i32 { let mut x = 1; let b = &x; «x» = 2; *b }",
    );
    fails(
        "E0503",
        "fn main() -> i32 { let mut x = 1; let b = &mut x; *b = 2; «x» }",
    );
    fails(
        "E0499",
        &format!("{f}fn h(r: &mut i32) {{ g(r, «r»); }} fn main() {{ let mut x = 1; h(&mut x); }}"),
    );
    fails("E0594", "fn f(r: &i32) { «*r» = 1; } fn main() { f(&1); }");
    fails(
        "E0594",
        "fn f(r: &[i32; 2]) { «r[0]» = 1; } fn main() { f(&[1, 2]); }",
    );
    fails("E0505", "struct P { x: i32 } fn main() -> i32 { let p = P { x: 1 }; let r = &p; let q = «p»; r.x + q.x }");
    clean(&format!("{f}fn main() {{ let mut x = 1; {{ let a = &mut x; *a = 3; }} let b = &x; let mut y = 0; f(&mut y, b); g(&mut x_(), &mut y); }} fn x_() -> i32 {{ 1 }}"));
    clean(&format!("{f}struct P {{ a: i32, b: i32 }} fn main() {{ let mut p = P {{ a: 1, b: 2 }}; g(&mut p.a, &mut p.b); f(&mut p.a, &p.b); }}"));
    clean("fn f(a: &i32, b: &i32) -> i32 { *a + *b } fn main() -> i32 { let x = 1; let r = &x; f(r, &x) + f(r, r) }");
}

#[test]
fn referencias_que_no_viven_bastante() {
    fails(
        "E0597",
        "fn main() -> i32 { let a = 1; let mut r = &a; { let b = 2; r = &«b»; } *r }"
            .replace("&«b»", "«&b»")
            .as_str(),
    );
    fails(
        "E0597",
        "fn main() -> i32 { let r = { let b = 2; «&b» }; *r }",
    );
    fails(
        "E0716",
        "fn f() -> i32 { 1 } fn main() -> i32 { let a = 1; let mut r = &a; r = «&f()»; *r }",
    );
    clean("fn f() -> i32 { 1 } fn main() -> i32 { let r = &f(); *r }");
}

// --- Tipos -------------------------------------------------------------------

#[test]
fn errores_de_tipos() {
    fails("E0308", "fn main() -> i32 { let x: i32 = «true»; x }");
    fails("E0308", "fn main() -> i32 { let x: u32 = 1; 1i32 + «x» }");
    fails("E0277", "fn main() -> i32 { let a = [1, 2]; a[«true»] }");
    fails("E0608", "fn main() -> i32 { let a = 3; «a»[0] }");
    fails("E0308", "fn main() { if «1» { } }");
    fails(
        "E0308",
        "fn main() -> i32 { if true { 1 } else { «false» } }",
    );
    fails("E0425", "fn main() -> i32 { «y» }");
    fails(
        "E0061",
        "fn f(a: i32) -> i32 { a } fn main() -> i32 { «f(1, 2)» }",
    );
    fails(
        "E0609",
        "struct P { x: i32 } fn main() -> i32 { let p = P { x: 1 }; p.«z» }",
    );
    fails(
        "E0063",
        "struct P { x: i32, y: i32 } fn main() { let _p = «P { x: 1 }»; }",
    );
    fails("E0600", "fn main() { let x = 1u32; print_hex(«-x»); }");
    fails(
        "E0605",
        "fn main() { let b = «1 as bool»; print_i32(b as i32); }",
    );
    fails("E0106", "struct S { r: «&i32» } fn main() {}");
    fails("E0072", "struct S { s: «[S; 2]» } fn main() {}");
    let d = check("fn f() {}").diagnostics;
    assert!(d.iter().any(|d| d.code == "E0601"), "{d:?}");
}

#[test]
fn match_no_exhaustivo() {
    let e = "enum E { A, B(i32), C }\n";
    fails("E0004", &format!("{e}fn f(e: &E) -> i32 {{ match «e» {{ E::A => 1, E::B(v) => *v }} }} fn main() {{ f(&E::C); }}"));
    fails(
        "E0004",
        "fn main() -> i32 { let x = 3; match «x» { 0 => 1, 1 => 2 } }",
    );
    fails(
        "E0004",
        "fn main() -> i32 { let x = 3; match «x > 1» { true => 1 } }",
    );
    fails("E0004", &format!("{e}fn main() -> i32 {{ let e = E::A; match «e» {{ E::A | E::C => 1, E::B(0..=5) => 2 }} }}"));
    fails(
        "E0004",
        "fn main() -> i32 { let x = 3; match «x» { n if n > 1 => 1 } }",
    );
    let d =
        check("fn f(b: bool) -> i32 { match b { true => 1 } } fn main() { f(true); }").diagnostics;
    assert!(d[0].message.contains("`false`"), "{d:?}");
    clean(
        "fn f(b: bool) -> i32 { match b { true => 1, false => 0 } } fn main() -> i32 { f(true) }",
    );
}

#[test]
fn constantes_no_validas() {
    fails("E0080", "fn main() -> i32 { «1 / 0» }");
    fails("E0080", "fn main() -> i32 { let x = 5; «x % 0» }");
    fails("E0080", "const Z: i32 = «1 / 0»; fn main() -> i32 { Z }");
    fails(
        "E0080",
        "const Z: i32 = «2147483647 + 1»; fn main() -> i32 { Z }",
    );
    fails("E0080", "fn main() -> i32 { let a = [1, 2]; a[«2»] }");
    fails("E0080", "fn main() -> i32 { let a = [1, 2]; a[«-1»] }");
    fails(
        "E0391",
        "const A: i32 = B; const B: i32 = «A»; fn main() -> i32 { A }",
    );
    fails("S0004", "fn main() { let a = [0; «100000000»]; }");
    fails("L0006", "fn main() -> i32 { «2147483648» }");
    fails("L0006", "fn main() -> i32 { «99999999999» }");
}

#[test]
fn errores_de_sintaxis() {
    let d = check("fn main() {\n  let x = 1\n  let y = 2; }").diagnostics;
    assert_eq!(
        (d[0].code.as_str(), d[0].span.line, d[0].span.col),
        ("P0001", 2, 12)
    );
    fails("P0006", "fn main() «{» let x = 1;");
    fails("P0009", "fn main() { if 1 «<» 2 < 3 { } }");
    fails("P0004", "fn main() { «println»!(\"hola\"); }");
    fails("E0765", "fn main() { print_str(«\"»hola); }");
    fails(
        "L0009",
        "fn f<«'a»>() {} fn main() {}"
            .replace("<«'a»>()", "(x: &«'a» i32)")
            .as_str(),
    );
}

#[test]
fn entradas_hostiles_del_frontend() {
    let deep = |a: &str, b: &str, n: usize| {
        format!("fn main() -> i32 {{ {}1{} }}", a.repeat(n), b.repeat(n))
    };
    for src in [
        deep("(", ")", 50_000),
        deep("-", "", 50_000),
        deep("{", "}", 30_000),
        deep("1+", "", 30_000),
        deep("if true {", "} else { 1 }", 5_000),
        deep("&", "", 60_000),
        format!("fn main() {{ {} }}", "if true {} else ".repeat(4000) + "{}"),
        format!("fn main() {{ let {} = 1; }}", "a".repeat(60_000)),
        format!(
            "fn f(x: {}i32{}) {{}} fn main() {{}}",
            "[".repeat(20_000),
            ";1]".repeat(15_000)
        ),
        "/*".repeat(30_000),
        "\"".repeat(9_999),
        "x".repeat(70_000),
        "\u{0}\u{1}\u{202e}ñ€😀".repeat(3_000),
        format!(
            "{}fn main() {{}}",
            (0..900)
                .map(|i| format!("const C{i}: i32 = C{};", i + 1))
                .collect::<String>()
        ),
    ] {
        let c = check(&src);
        assert!(c.program.is_none() && !c.diagnostics.is_empty());
        let text = render(&c.diagnostics, &src, "t.rs");
        assert!(text.len() < 200_000, "{}", text.len());
    }
}
