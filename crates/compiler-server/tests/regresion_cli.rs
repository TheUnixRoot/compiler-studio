//! Mensajes, códigos de salida y ficheros de la línea de órdenes.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::{Command, Output};

fn command(args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_compiler-studio"));
    c.args(args);
    c
}

fn studio(args: &[&str]) -> Output {
    command(args).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Carpeta propia de cada prueba.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("compiler-studio-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(target_os = "linux")]
#[test]
fn sin_poder_escribir_en_stderr_los_codigos_son_los_mismos() {
    let dir = folder("stderr");
    let write = |name: &str, src: &str| {
        let path = dir.join(name);
        std::fs::write(&path, src).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let warning = write("aviso.rs", "fn main() {\n let x = 1;\n}\n");
    let bad = write("mal.rs", "fn main() { x }");
    let run = |args: &[&str]| {
        let full = std::fs::OpenOptions::new().write(true).open("/dev/full");
        let o = command(args).stderr(full.unwrap()).output().unwrap();
        (o.status.code(), text(&o.stdout))
    };
    let (code, asm) = run(&["compile", &warning, "-t", "rv32im"]);
    assert_eq!(code, Some(0));
    assert!(asm.contains("_start:"));
    assert_eq!(run(&["compile", &bad, "-t", "rv32im"]).0, Some(1));
    assert_eq!(run(&["run", &bad, "-t", "rv32im"]).0, Some(1));
    assert_eq!(run(&["compile", "nada.rs", "-t", "rv32im"]).0, Some(2));
    assert_eq!(run(&["compile"]).0, Some(2));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn la_salida_no_sobrescribe_el_fuente() {
    let dir = folder("salida");
    let source = "fn main() -> i32 { 7 }\n";
    std::fs::write(dir.join("a.rs"), source).unwrap();
    let compile = |out: &str| {
        let args = ["compile", "a.rs", "-t", "rv32im", "-o", out];
        command(&args).current_dir(&dir).output().unwrap()
    };
    let same = [PathBuf::from("a.rs"), "./a.rs".into(), dir.join("a.rs")];
    for out in same {
        let o = compile(out.to_str().unwrap());
        assert_eq!(o.status.code(), Some(2));
        assert!(text(&o.stderr).contains("sobrescribiría"));
        assert_eq!(std::fs::read_to_string(dir.join("a.rs")).unwrap(), source);
    }
    // Repetir la compilación sobre la salida anterior sí es normal.
    for _ in 0..2 {
        assert!(compile("a.s").status.success());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn la_ayuda_esta_en_espanol() {
    let calls: [&[&str]; 9] = [
        &["--help"],
        &["-h"],
        &["help"],
        &["help", "run"],
        &["serve", "--help"],
        &["compile", "--help"],
        &["compile", "-h"],
        &["run", "--help"],
        &["healthcheck", "--help"],
    ];
    for args in calls {
        let o = studio(args);
        assert!(o.status.success());
        let help = text(&o.stdout);
        assert!(help.contains("Uso: compiler-studio"), "{help}");
        for english in [
            "Usage", "Commands", "Options", "OPTIONS", "COMMAND", "rguments", "rint ", "ossible",
            "efault", "see ", "LEVEL", "PORT", "CYCLES",
        ] {
            assert!(!help.contains(english), "{args:?}: {english}\n{help}");
        }
    }
    assert!(text(&studio(&["--version"]).stdout).starts_with("compiler-studio "));
}

#[test]
fn los_errores_de_uso_estan_en_espanol() {
    let cases: [(&[&str], &str); 14] = [
        (&["compile", "example:01"], "falta --target <DESTINO>"),
        (
            &["compile", "a.rs", "-t", "x86"],
            "rv32im, mini-mips, mini-arm",
        ),
        (&["compile", "a.rs", "-t"], "falta el valor de --target"),
        (
            &["compile", "a.rs", "-t", "rv32im", "-O7"],
            "debe ser 0, 1 o 2",
        ),
        (&["serve", "--port", "99999"], "entre 0 y 65535"),
        (
            &["run", "a.rs", "-t", "rv32im", "--max-cycles", "50000001"],
            "entre 0 y 50000000",
        ),
        (
            &["run", "a.rs", "-t", "rv32im", "--json", "--json"],
            "repetido",
        ),
        (&["run", "a.rs", "b.rs", "-t", "rv32im"], "`b.rs`"),
        (&["compile", "--nada"], "no se esperaba `--nada`"),
        (&["compilar"], "no existe la orden `compilar`"),
        (
            &["compile", "nada.rs", "-t", "rv32im"],
            "no existe el fichero",
        ),
        (
            &["compile", "example:01", "-t", "rv32im", "-o", "no/existe.s"],
            "no existe el fichero o la carpeta",
        ),
        (&["healthcheck", "--port", "1"], "conexión rechazada"),
        (
            &["serve", "--host", "un nombre imposible"],
            "no se encuentra esa dirección",
        ),
    ];
    for (args, expected) in cases {
        let o = studio(args);
        let err = text(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains(expected), "{args:?}: {err}");
        for english in ["error:", "os error", "Usage", "try '", "invalid", "the "] {
            assert!(!err.contains(english), "{args:?}: {err}");
        }
    }
}

#[test]
fn la_salida_recortada_se_avisa() {
    let dir = folder("recorte");
    let run = |n: u32| {
        let src = format!("fn main() {{ for i in 0..{n} {{ print_i32(100000 + i); }} }}");
        std::fs::write(dir.join("a.rs"), src).unwrap();
        let args = ["run", "a.rs", "-t", "rv32im"];
        let o = command(&args).current_dir(&dir).output().unwrap();
        assert_eq!(o.status.code(), Some(0));
        text(&o.stdout)
    };
    let notice = "salida recortada: solo se muestran los primeros 256 KiB";
    assert!(run(45_000).contains(notice));
    assert!(!run(10).contains("recortada"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// La prueba deja sin sitio la salida estándar: el servidor se queda detenido en el anuncio y se
/// puede mirar qué señales atiende ya.
#[cfg(target_os = "linux")]
#[test]
fn las_senales_se_atienden_antes_de_anunciar_el_servidor() {
    use std::io::Write;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    const SIGINT: u64 = 1 << 1;
    const SIGTERM: u64 = 1 << 14;
    for (name, bits) in [("-INT", SIGINT), ("-TERM", SIGTERM)] {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        while writer.write(&[b' '; 4096]).is_ok() {}
        writer.set_nonblocking(false).unwrap();
        let mut server = command(&["serve", "--host", "127.0.0.1", "--port", "0"])
            .stdout(OwnedFd::from(writer))
            .spawn()
            .unwrap();
        let pid = server.id().to_string();
        let handled = || {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
            let mask = status.lines().find_map(|l| l.strip_prefix("SigCgt:"));
            u64::from_str_radix(mask.unwrap().trim(), 16).unwrap() & bits != 0
        };
        let start = Instant::now();
        while !handled() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let ready = handled();
        // Sin nadie que lea, el anuncio falla y el servidor sigue.
        drop(reader);
        assert!(Command::new("kill")
            .args([name, &pid])
            .status()
            .unwrap()
            .success());
        let code = server.wait().unwrap().code();
        assert!(ready, "{name} no se atiende todavía");
        assert_eq!(code, Some(0));
    }
}

#[test]
fn la_salida_por_la_uart_se_muestra() {
    let dir = folder("uart");
    let src = "fn main() { mmio_write(0x40020000, 72); mmio_write(0x40020000, 105); }";
    std::fs::write(dir.join("a.rs"), src).unwrap();
    let args = ["run", "a.rs", "-t", "rv32im"];
    let o = command(&args).current_dir(&dir).output().unwrap();
    assert!(text(&o.stdout).contains("UART: \"Hi\""), "{o:?}");
    std::fs::remove_dir_all(dir).unwrap();
}
