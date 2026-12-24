//! El ejecutable real, tal como lo usa una persona.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::{Command, Output};

fn studio(args: &[&str]) -> Output {
    let exe = env!("CARGO_BIN_EXE_compiler-studio");
    Command::new(exe).args(args).output().unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

fn temp(name: &str, text: &str) -> String {
    let dir = std::env::temp_dir().join(format!("compiler-studio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn compile_emite_cada_formato() {
    let compile = |args: &[&str]| studio(&[&["compile", "example:01", "--target"], args].concat());
    let o = compile(&["rv32im"]);
    assert!(o.status.success());
    assert!(out(&o).contains("_start:"));
    assert!(out(&compile(&["mini-mips", "--emit", "ir"])).contains("fn main("));
    let hex = out(&compile(&["mini-arm", "-O", "1", "--emit", "hex"]));
    assert!(hex.lines().all(|l| u32::from_str_radix(l, 16).is_ok()));
    let v: serde_json::Value =
        serde_json::from_str(&out(&compile(&["mini-arm", "-O0", "--emit", "json"]))).unwrap();
    assert_eq!(
        (v["ok"].as_bool(), v["opt_level"].as_u64()),
        (Some(true), Some(0))
    );
    let o = compile(&["rv32im", "--emit", "hex"]);
    assert_eq!(o.status.code(), Some(2));
    let path = temp("salida.s", "");
    assert!(compile(&["mini-mips", "-o", &path]).status.success());
    assert!(std::fs::read_to_string(&path).unwrap().contains("fin0:"));
}

#[test]
fn run_verifica_y_muestra_la_consola() {
    for t in ["rv32im", "mini-mips", "mini-arm"] {
        for level in ["-O0", "-O1", "-O2"] {
            let o = studio(&["run", "example:03", "--target", t, level, "--verify"]);
            assert!(o.status.success());
            let text = out(&o);
            assert!(
                text.starts_with("136 42 17\n") && text.contains('✓'),
                "{text}"
            );
        }
    }
    let o = studio(&["run", "example:06", "--target", "rv32im", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(
        v["console"],
        "10! y cuenta atrás:\n3628800\n3\n2\n1\npasos: 74\n"
    );
}

#[test]
fn codigos_de_salida() {
    let run = |name: &str, src: &str| {
        let path = temp(name, src);
        studio(&["run", &path, "--target", "rv32im", "--verify"])
    };
    let o = run("mal.rs", "fn main() {\n    let x = 1;\n    x = 2;\n}\n");
    assert_eq!(o.status.code(), Some(1));
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(
        err.contains("E0384") && err.contains("mal.rs:3:") && err.contains('^'),
        "{err}"
    );
    let o = run(
        "trap.rs",
        "fn d(a: i32) -> i32 { 1 / a }\nfn main() -> i32 { d(0) }",
    );
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(
        run("bucle.rs", "fn main() { loop {} }").status.code(),
        Some(4)
    );
    assert_eq!(
        studio(&["run", "no-existe.rs", "-t", "rv32im"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(studio(&["compile", "example:01"]).status.code(), Some(2));
}

#[test]
fn examples_lista_y_muestra() {
    assert_eq!(out(&studio(&["examples"])).lines().count(), 7);
    assert!(out(&studio(&["examples", "05"])).contains("fn quicksort"));
    assert_eq!(studio(&["examples", "99"]).status.code(), Some(2));
}
