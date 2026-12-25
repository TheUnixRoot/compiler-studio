//! Mini Borrow Checker: programas que antes se aceptaban o rechazaban mal. Los resultados esperados
//! son los de `rustc`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use compiler_core::backend::TargetArch;
use compiler_core::diag::render;
use compiler_core::{check, compile, vm};
use std::fmt::Write;
use std::time::{Duration, Instant};

const E: &str = "enum E { A(i32), B }
fn show(e: &E) { match e { E::A(v) => print_i32(*v), E::B => print_i32(0) } }
";
const S: &str = "struct S { x: i32, y: i32 }
fn eat(mut s: S) -> i32 { s.x += 50; s.x }
";

/// El programa compila y escribe `console` en los tres destinos.
#[track_caller]
fn prints(console: &str, src: &str) {
    for target in TargetArch::ALL {
        for level in [0, 2] {
            let c = compile(src, target, level);
            let shown = render(&c.diagnostics, src, "t.rs");
            let out = c.output.unwrap_or_else(|| panic!("no compila:\n{shown}"));
            let o = vm::run(&out, 1_000_000).outcome;
            assert_eq!(o.trap, None, "{target:?} -O{level}:\n{src}");
            assert_eq!(o.devices.console(), console, "{target:?} -O{level}:\n{src}");
        }
    }
}

/// El primer error es `code`, señala el texto marcado con `«…»` y su aviso contiene `text`.
#[track_caller]
fn fails(code: &str, text: &str, marked: &str) {
    let start = marked.find('«').expect("falta «");
    let end = marked.find('»').expect("falta »") - '«'.len_utf8();
    let src = marked.replace(['«', '»'], "");
    let c = check(&src);
    let shown = render(&c.diagnostics, &src, "t.rs");
    assert!(c.program.is_none(), "debía rechazarse:\n{src}");
    let d = c.diagnostics.iter().find(|d| d.is_error()).expect("error");
    assert_eq!(d.code, code, "{shown}");
    assert_eq!(
        (d.span.start as usize, d.span.end as usize),
        (start, end),
        "{shown}"
    );
    assert!(shown.contains(text), "falta «{text}»:\n{shown}");
}

#[test]
fn la_guarda_no_modifica_lo_que_examina_el_match() {
    let text = "en la guarda del `match`";
    for main in [
        "let mut e = E::A(5); match e { E::A(v) if { «e» = E::A(9); v == 7 } => {} _ => {} }",
        "let mut e = E::A(5); match e { E::A(_) if bump(&mut «e») => {} _ => {} }",
        "let mut e = E::A(5); match &mut e { E::A(v) if add(«v») => {} _ => {} }",
        "let mut e = E::A(5); match &mut e { E::A(v) if { «*v» = 5; false } => {} _ => {} }",
        "let mut e = E::A(5); let r = &mut e;
         match r { E::A(_) if { «*r» = E::B; false } => {} _ => {} }",
        "let g = E::A(8); let e = E::A(5); let mut p = &e;
         match p { E::A(_) if { «p» = &g; false } => {} _ => {} } show(p);",
        "let mut x = 7; match x { 5 => {} n if { «x» = 9; n == 7 } => {} _ => {} }",
    ] {
        let src = format!(
            "{E}fn add(v: &mut i32) -> bool {{ *v += 1; false }}
            fn bump(e: &mut E) -> bool {{ *e = E::A(8); false }}
            fn main() {{ {main} }}"
        );
        fails("E0510", text, &src);
    }
}

#[test]
fn la_guarda_no_mueve_lo_que_examina_el_match() {
    let own =
        "fn own(mut e: E) -> bool { e = E::A(9); match e { E::A(v) => v == 0, E::B => false } }";
    fails(
        "E0505",
        "el `match` examina aquí `e`",
        &format!("{E}{own} fn main() {{ let e = E::A(7); match e {{ E::A(_) if own(«e») => {{}} _ => {{}} }} }}"),
    );
    fails(
        "E0507",
        "no se puede mover `w` en la guarda",
        &format!("{E}{own} fn main() {{ let e = E::A(7); match e {{ w if own(«w») => {{}} _ => {{}} }} }}"),
    );
}

#[test]
fn la_guarda_no_lee_lo_que_el_patron_presta_como_mut() {
    fails(
        "E0502",
        "ya está prestado como `&mut`",
        &format!(
            "{E}fn is_a(e: &E) -> bool {{ match e {{ E::A(_) => true, E::B => false }} }}
            fn f(r: &mut E) {{ match r {{ E::A(v) if is_a(&«*r») => {{ *v = 1; }} _ => {{}} }} }}
            fn main() {{ f(&mut E::B); }}"
        ),
    );
}

#[test]
fn una_guarda_que_puede_no_evaluarse_no_devuelve_lo_movido() {
    // Con `E::B` la primera guarda no se ejecuta y `s` sigue movido.
    fails(
        "E0382",
        "`s` se movió aquí",
        &format!(
            "{E}{S}fn main() {{
                let e = E::B;
                let mut s = S {{ x: 1, y: 2 }};
                eat(s);
                match &e {{
                    E::A(_) if {{ s = S {{ x: 3, y: 4 }}; false }} => {{}}
                    _ => print_i32(«s.x»),
                }}
            }}"
        ),
    );
}

#[test]
fn los_prestamos_de_un_brazo_acaban_con_el() {
    prints(
        "2",
        &format!(
            "{E}fn main() {{
                let mut e = E::A(1);
                match &mut e {{
                    E::A(v) if *v > 3 => {{ *v = 1; }}
                    E::A(v) => {{ *v = 2; }}
                    E::B => {{}}
                }}
                show(&e);
            }}"
        ),
    );
}

#[test]
fn una_guarda_fallida_no_mueve_el_valor() {
    prints(
        "1",
        &format!(
            "{E}fn main() {{
                let e = E::A(1);
                let c = false;
                match e {{ y if c => show(&y), z => show(&z) }}
            }}"
        ),
    );
    // Si la guarda se cumple, sí se mueve.
    fails(
        "E0382",
        "`e` se movió aquí",
        &format!(
            "{E}fn main() {{
                let e = E::A(1);
                let c = true;
                match e {{ y if c => show(&y), _ => {{}} }}
                show(&«e»);
            }}"
        ),
    );
}

#[test]
fn un_break_no_suelta_los_argumentos_ya_evaluados() {
    fails(
        "E0505",
        "`s` se presta aquí con `&`",
        &format!(
            "{S}fn f(a: &S, b: i32) -> i32 {{ a.x + b }}
            fn main() {{
                let s = S {{ x: 1, y: 2 }};
                print_i32(f(&s, {{ loop {{ break; }} eat(«s») }}));
            }}"
        ),
    );
    fails(
        "E0499",
        "`x` se presta aquí con `&mut`",
        "fn f(a: &mut i32, b: &mut i32) { *a += *b; }
        fn main() { let mut x = 1; f(&mut x, { loop { break; } &mut «x» }); }",
    );
    // Los préstamos de una llamada interrumpida dentro del bucle sí acaban.
    prints(
        "5",
        "fn f(a: &mut i32, b: i32) { *a += b; }
        fn main() {
            let mut x = 1;
            loop { f(&mut x, { break; }); }
            x = 5;
            print_i32(x);
        }",
    );
}

#[test]
fn el_prestamo_de_un_temporal_acaba_al_usarlo() {
    prints(
        "1257",
        &format!(
            "{E}{S}fn main() {{
                let mut p = S {{ x: 1, y: 1 }};
                let c = p.y == 1;
                let q = S {{ x: 2, y: 2 }};
                print_i32({{ &p }}.x);
                p.x = 2;
                print_i32((if c {{ &p }} else {{ &q }}).x);
                p.x = 3;
                let y = {{ &p }}.x;
                while {{ &p }}.x < 5 {{ p.x += 1; }}
                print_i32(p.x + y - 3);
                let mut e = E::A(1);
                let mut g = E::B;
                match (if c {{ &mut e }} else {{ &mut g }}) {{ E::A(v) => {{ *v = 3; }} E::B => {{}} }}
                e = E::A(7);
                show(&e);
            }}"
        ),
    );
}

#[test]
fn un_temporal_no_sale_del_match_que_lo_examina() {
    fails(
        "E0716",
        "el valor temporal no vive lo suficiente",
        &format!(
            "{E}fn main() {{
                let mut a = 1;
                let r = match &mut «E::A(3)» {{ E::A(v) => v, E::B => &mut a }};
                *r = 2;
            }}"
        ),
    );
}

#[test]
fn prestar_a_traves_de_una_referencia_no_depende_de_su_ambito() {
    prints(
        "342",
        &format!(
            "{E}{S}fn main() {{
                let mut a = 1;
                let mut b = 2;
                let mut out = &mut a;
                {{ let inner = &mut b; out = inner; }}
                *out += 1;
                print_i32(*out);
                let mut e = E::A(4);
                {{ let r = &mut e; match r {{ E::A(v) => {{ out = v; }} E::B => {{}} }} }}
                print_i32(*out);
                let mut s = S {{ x: 1, y: 2 }};
                let p = &mut s;
                let r = {{ let q = &mut *p; if *out == 0 {{ &mut q.x }} else {{ &mut q.y }} }};
                print_i32(*r);
            }}"
        ),
    );
    // Lo apuntado sí tiene que vivir más que la referencia.
    fails(
        "E0597",
        "`b` no vive lo suficiente",
        "fn main() {
            let mut a = 1;
            let mut out = &mut a;
            { let mut b = 2; let inner = «&mut b»; out = inner; }
            print_i32(*out);
        }",
    );
}

#[test]
fn un_parametro_referencia_vive_mas_que_los_demas() {
    fails(
        "E0597",
        "`s` no vive lo suficiente",
        &format!("{S}fn f(mut r: &i32, s: S) {{ r = «&s.x»; print_i32(*r); }} fn main() {{ f(&1, S {{ x: 1, y: 2 }}); }}"),
    );
}

#[test]
fn lo_inalcanzable_no_presta() {
    prints(
        "1",
        "fn f(mut r: &i32) { print_i32(*r); let x = 2; return; r = &x; print_i32(*r); }
        fn main() { f(&1); }",
    );
}

#[test]
fn break_mueve_una_referencia_mutable() {
    fails(
        "E0382",
        "`v` se movió aquí",
        "fn f(v: &mut i32) -> i32 { let a = *(loop { break v; }); «*v» + a }
        fn main() { let mut x = 1; print_i32(f(&mut x)); }",
    );
    prints(
        "4",
        "fn f(v: &mut i32) -> i32 { let a: &mut i32 = loop { break v; }; *a += 3; *a }
        fn main() { let mut x = 1; print_i32(f(&mut x)); }",
    );
}

#[test]
fn volver_a_prestar_sobre_la_misma_variable() {
    prints(
        "2",
        "fn main() { let mut a = 1; let mut r = &mut a; r = &mut *r; *r = 2; print_i32(*r); }",
    );
    // El dueño sigue prestado.
    fails(
        "E0506",
        "`a` se presta aquí con `&mut`",
        "fn main() { let mut a = 1; let mut r = &mut a; r = &mut *r; «a» = 3; *r = 2; }",
    );
}

#[test]
fn match_sobre_mut_presta_aunque_no_capture_nada() {
    let arms = "{ E::A(_) => print_i32(1), E::B => print_i32(0) }";
    fails(
        "E0596",
        "decláralo mutable: `let mut e`",
        &format!("{E}fn main() {{ let e = E::A(1); match &mut «e» {arms} }}"),
    );
    fails(
        "E0502",
        "`e` se presta aquí con `&`",
        &format!(
            "{E}fn main() {{ let mut e = E::A(1); let r = &e; match &mut «e» {arms} show(r); }}"
        ),
    );
    let src = format!("{E}fn main() {{ let mut e = E::A(1); match &mut e {arms} }}");
    prints("1", &src);
    let shown = render(&check(&src).diagnostics, &src, "t.rs");
    assert!(!shown.contains("no necesita ser `mut`"), "{shown}");
}

#[test]
fn solo_se_habla_de_bucles_si_el_valor_se_movio_en_la_vuelta_anterior() {
    let new = "let mut s = S { x: 1, y: 2 };";
    for body in [
        format!("{new} «s.x» = eat(s);"),
        format!("let mut i = 0; while i < 2 {{ {new} «s.x» = eat(s); i += 1; }}"),
    ] {
        let src = format!("{S}fn main() {{ {body} }}");
        fails("E0382", "`s` se movió aquí", &src);
        fails("E0382", "vuelve a asignar `s` entero", &src);
    }
    fails(
        "E0382",
        "se movió en la vuelta anterior del bucle",
        &format!("{S}fn main() {{ {new} let mut i = 0; while i < 2 {{ i += eat(«s»); }} }}"),
    );
}

#[test]
fn las_pistas_se_pueden_seguir() {
    fails(
        "E0382",
        "`{ let r = &mut *a; … }`",
        "fn main() { let mut p = 1; let a = &mut p; let b = a; *b = 2; print_i32(«*a»); }",
    );
    prints(
        "2",
        "fn main() { let mut p = 1; let a = &mut p; { let r = &mut *a; *r = 2; } print_i32(*a); }",
    );
    let src = "fn main() { let a = [[1, 2], [3, 4]]; let b = «a[0]»; print_i32(b[0]); }";
    fails("E0508", "copia por separado las partes", src);
}

#[test]
fn el_trabajo_no_depende_del_tamano_del_estado() {
    let program = |depth: usize| {
        let mut s =
            String::from("fn main() { let c = mmio_read(0xF0) == 0; let x = 1; let y = 2;\n");
        for i in 0..2500 {
            write!(s, "let _{i:x}=&x;").unwrap();
        }
        s += "\nlet mut _r = &x;\n";
        for k in 0..depth {
            writeln!(s, "while c {{ let mut _r{k} = &x;").unwrap();
        }
        s += &"if c{}".repeat(1000);
        for k in (0..depth).rev() {
            let outer = if k == 0 {
                String::new()
            } else {
                (k - 1).to_string()
            };
            writeln!(s, "_r{outer} = &y; }}").unwrap();
        }
        s + "}"
    };
    let start = Instant::now();
    assert!(check(&program(3)).program.is_some());
    let deep = check(&program(12));
    assert!(deep.diagnostics.iter().any(|d| d.code == "S0008"));
    // En la práctica son dos segundos; el margen es para máquinas cargadas.
    let took = start.elapsed();
    assert!(took < Duration::from_secs(30), "{took:?}");
}

/// Mil referencias distintas en `r`, que se copian en otras `copies`; después, `rest`.
fn many_loans(copies: usize, rest: &str) -> String {
    let mut s = String::from("fn main() { let c = mmio_read(0xF0) == 0; let mut r = &c;\n");
    for i in 0..1000 {
        write!(s, "let x{i}=c;r=&x{i};").unwrap();
    }
    for i in 0..copies {
        write!(s, "let _{i}=r;").unwrap();
    }
    s + rest + "}"
}

#[test]
fn al_agotar_el_presupuesto_se_deja_de_trabajar() {
    let start = Instant::now();
    let c = check(&many_loans(550, &"let a=1;".repeat(3500)));
    assert!(c.diagnostics.iter().any(|d| d.code == "S0008"));
    // Es inmediato; el margen es para máquinas cargadas.
    let took = start.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn las_copias_del_estado_tienen_limite() {
    let nested = format!("{}{}", "if c{let z=&c;".repeat(80), "}".repeat(80));
    let deep = check(&many_loans(200, &nested));
    assert!(deep.diagnostics.iter().any(|d| d.code == "S0008"));
    // Los brazos repiten los mismos préstamos: se guardan una sola vez.
    let arms = format!("let _q=match 1{{{}_=>r}};", "1=>r,".repeat(2000));
    assert!(check(&many_loans(5, &arms)).program.is_some());
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
    let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert!(kib < 300 * 1024, "{kib} KiB");
}

#[test]
fn un_prestamo_avanza_con_cada_repeticion_de_la_guarda() {
    let program = |pats: &str, x: &str| {
        format!(
            "fn main() {{ let z = 0; let mut c = &z; {{ let x = 1;
             let mut a = &z; let mut b = &z;
             match 5 {{ {pats} if {{ c = b; b = a; a = {x}; false }} => {{}} _ => {{}} }} }}
             print_i32(*c); }}"
        )
    };
    fails(
        "E0597",
        "no vive lo suficiente",
        &program("5 | 5 | 5", "«&x»"),
    );
    // Con dos vueltas el préstamo de `x` no llega hasta `c`.
    prints("0", &program("5 | 5 | 5", "&z"));
}

#[test]
fn los_elementos_de_una_constante_no_se_mueven() {
    let c = "struct S { v: i32 } enum E { A(i32), B }
        const Q: [S; 2] = [S { v: 1 }, S { v: 2 }]; const ES: [E; 2] = [E::A(7), E::B];
        const M: [[i32; 2]; 2] = [[1, 2], [3, 4]]; const U: S = S { v: 8 };";
    let main = |body: &str| format!("{c} fn main() {{ {body} }}");
    fails(
        "E0508",
        "`S` no es `Copy`",
        &main("let s = «Q[1]»; print_i32(s.v);"),
    );
    fails(
        "E0508",
        "",
        &main("let mut s = U; s = «Q[1]»; print_i32(s.v);"),
    );
    fails(
        "E0507",
        "",
        &main("match «ES[0]» { E::B => {} e => { match e { _ => {} } } }"),
    );
    prints(
        "24887",
        &main(
            "let s = &Q[1]; print_i32(s.v); let f = M[1]; print_i32(f[1]);
             let u = U; let w = U; print_i32(u.v); print_i32(w.v);
             match ES[0] { E::A(v) => print_i32(v), _ => {} }",
        ),
    );
}
