//! Línea de órdenes: `serve`, `compile`, `run`, `examples` y `healthcheck`.

use crate::report::{CompileReport, Limits, RunReport, MAX_CYCLES, MAX_TIME};
use crate::texts::io_cause;
use clap::{Args, Parser, Subcommand, ValueEnum};
use compiler_core::backend::TargetArch;
use compiler_core::devices::{Verdict, CONSOLE_LIMIT};
use compiler_core::examples::{self, EXAMPLES};
use compiler_core::{compile, MAX_SOURCE};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Código de salida: el programa Mini-Rust no compila.
pub const EXIT_COMPILE: u8 = 1;
/// Código de salida: argumentos no válidos o fichero ilegible.
pub const EXIT_USAGE: u8 = 2;
/// Código de salida: el programa terminó con un error de ejecución.
pub const EXIT_TRAP: u8 = 3;
/// Código de salida: `--verify` no pudo confirmar que coincide con el intérprete.
pub const EXIT_VERIFY: u8 = 4;

#[derive(Parser)]
#[command(
    name = "compiler-studio",
    version,
    about = "Compilador educativo de Mini-Rust para RV32IM, Mini-MIPS32 y Mini-ARM32",
    after_help = "Sin orden, arranca la interfaz web en http://localhost:8080"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Arranca la interfaz web y la API
    Serve(ServeArgs),
    /// Compila un programa
    Compile(CompileArgs),
    /// Compila y ejecuta un programa en el emulador del destino
    Run(RunArgs),
    /// Lista los ejemplos o muestra el código de uno
    Examples {
        /// Nombre o número, por ejemplo `01`
        nombre: Option<String>,
    },
    /// Comprueba que el servidor local responde
    #[command(hide = true)]
    Healthcheck {
        /// Puerto del servidor
        #[arg(long, value_name = "PUERTO", default_value_t = 8080, value_parser = port)]
        port: u16,
    },
}

#[derive(Args, Clone)]
pub struct ServeArgs {
    /// Dirección en la que escucha; `127.0.0.1` solo admite conexiones de esta máquina
    #[arg(long, value_name = "DIRECCIÓN", default_value = "0.0.0.0")]
    pub host: String,
    /// Puerto en el que escucha
    #[arg(long, value_name = "PUERTO", default_value_t = 8080, value_parser = port)]
    pub port: u16,
    /// Abre el navegador
    #[arg(long)]
    pub open: bool,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Target {
    Rv32im,
    MiniMips,
    MiniArm,
}

impl From<Target> for TargetArch {
    fn from(t: Target) -> Self {
        match t {
            Target::Rv32im => TargetArch::Rv32im,
            Target::MiniMips => TargetArch::MiniMips,
            Target::MiniArm => TargetArch::MiniArm,
        }
    }
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
pub enum Emit {
    /// Ensamblador, listo para el simulador
    Asm,
    /// Representación intermedia optimizada
    Ir,
    /// Palabras para BRAM (solo soft-cores)
    Hex,
    /// Informe completo
    Json,
}

#[derive(Args)]
pub struct Common {
    /// Fichero `.rs`, `-` para la entrada estándar o `example:01`
    pub archivo: String,
    /// Procesador de destino
    #[arg(long, short, value_name = "DESTINO", value_enum)]
    pub target: Target,
    /// Nivel de optimización: 0, 1 o 2
    #[arg(short = 'O', long = "opt", value_name = "NIVEL", default_value_t = 2, value_parser = level)]
    pub level: u8,
}

#[derive(Args)]
pub struct CompileArgs {
    #[command(flatten)]
    pub common: Common,
    /// Qué se escribe
    #[arg(long, value_name = "FORMATO", value_enum, default_value = "asm")]
    pub emit: Emit,
    /// Fichero de salida; por defecto, la salida estándar
    #[arg(short, value_name = "FICHERO")]
    pub output: Option<PathBuf>,
}

#[derive(Args)]
pub struct RunArgs {
    #[command(flatten)]
    pub common: Common,
    /// Falla si el resultado no coincide con el intérprete de referencia
    #[arg(long)]
    pub verify: bool,
    /// Escribe el informe completo en JSON
    #[arg(long)]
    pub json: bool,
    /// Ciclos que se simulan como mucho; no puede pasar del valor por defecto
    #[arg(long, value_name = "CICLOS", default_value_t = MAX_CYCLES, value_parser = max_cycles)]
    pub max_cycles: u64,
}

fn port(s: &str) -> Result<u16, String> {
    s.parse()
        .map_err(|_| "debe ser un número entre 0 y 65535".to_owned())
}

fn level(s: &str) -> Result<u8, String> {
    match s {
        "0" => Ok(0),
        "1" => Ok(1),
        "2" => Ok(2),
        _ => Err("debe ser 0, 1 o 2".to_owned()),
    }
}

fn max_cycles(s: &str) -> Result<u64, String> {
    let n = s.parse().ok().filter(|n| *n <= MAX_CYCLES);
    n.ok_or_else(|| format!("debe ser un número entre 0 y {MAX_CYCLES}"))
}

/// Nombre para los diagnósticos y código fuente.
fn read_source(name: &str) -> Result<(String, String), String> {
    if let Some(id) = name.strip_prefix("example:") {
        let e = examples::find(id).ok_or_else(|| {
            format!("no hay ningún ejemplo `{id}`; mira `compiler-studio examples`")
        })?;
        return Ok((format!("{}.rs", e.name), e.source.to_owned()));
    }
    // Un byte más que el límite basta para que el compilador lo rechace con su mensaje.
    let limit = MAX_SOURCE as u64 + 1;
    let mut bytes = Vec::new();
    let read = if name == "-" {
        std::io::stdin().lock().take(limit).read_to_end(&mut bytes)
    } else {
        std::fs::File::open(name).and_then(|f| f.take(limit).read_to_end(&mut bytes))
    };
    read.map_err(|e| format!("no se puede leer {name}: {}", io_cause(&e)))?;
    if bytes.len() > MAX_SOURCE {
        return Err(format!(
            "{name} supera el límite de {} KiB",
            MAX_SOURCE / 1024
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("{name} no es texto UTF-8"))?;
    let shown = if name == "-" { "<entrada>" } else { name };
    Ok((shown.to_owned(), text))
}

fn io_error(e: std::io::Error) -> String {
    format!("no se puede escribir la salida: {}", io_cause(&e))
}

/// Escribe los diagnósticos. Que no se pueda no cambia el resultado de la compilación.
fn show_diagnostics(rendered: &str) {
    let _ = std::io::stderr().write_all(rendered.as_bytes());
}

fn write_file(path: &Path, text: &str, input: &str) -> Result<(), String> {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    // `-` y `example:01` no son ficheros aunque exista uno con ese nombre.
    let from_file = input != "-" && !input.starts_with("example:");
    if from_file && real(path).is_some_and(|p| Some(p) == real(Path::new(input))) {
        return Err(format!(
            "la salida sobrescribiría el propio fuente, {input}; elige otro nombre con -o"
        ));
    }
    std::fs::write(path, text)
        .map_err(|e| format!("no se puede escribir {}: {}", path.display(), io_cause(&e)))
}

fn to_json(v: &impl serde::Serialize) -> Result<String, String> {
    let text = serde_json::to_string_pretty(v).map_err(|e| format!("JSON: {e}"))?;
    Ok(text + "\n")
}

pub fn compile_file(a: &CompileArgs, out: &mut dyn Write) -> Result<u8, String> {
    let (file, source) = read_source(&a.common.archivo)?;
    let c = compile(&source, a.common.target.into(), a.common.level);
    let report = CompileReport::new(&c, &source, &file);
    if a.emit != Emit::Json {
        show_diagnostics(&report.rendered);
    }
    let ok = report.ok;
    let text = match a.emit {
        Emit::Json => to_json(&report)?,
        _ if !ok => return Ok(EXIT_COMPILE),
        Emit::Asm => report.assembly,
        Emit::Ir => report.ir_after_opt,
        Emit::Hex => report.bram_hex.ok_or(
            "`--emit hex` solo existe para mini-mips y mini-arm: RV32IM usa el ensamblador",
        )?,
    };
    match &a.output {
        Some(path) => write_file(path, &text, &a.common.archivo)?,
        None => out.write_all(text.as_bytes()).map_err(io_error)?,
    }
    Ok(if ok { 0 } else { EXIT_COMPILE })
}

pub fn run_file(a: &RunArgs, out: &mut dyn Write) -> Result<u8, String> {
    let (file, source) = read_source(&a.common.archivo)?;
    let target = a.common.target.into();
    let limits = Limits {
        cycles: a.max_cycles,
        time: MAX_TIME,
        stop: &AtomicBool::new(false),
    };
    let r = RunReport::new(&source, target, a.common.level, &file, &limits);
    if a.json {
        out.write_all(to_json(&r)?.as_bytes()).map_err(io_error)?;
    } else {
        show_diagnostics(&r.rendered);
        if r.ok {
            summary(&r, out).map_err(io_error)?;
        }
    }
    Ok(if !r.ok {
        EXIT_COMPILE
    } else if a.verify && !r.oracle_match {
        EXIT_VERIFY
    } else if r.trap.is_some() {
        EXIT_TRAP
    } else {
        0
    })
}

fn summary(r: &RunReport, out: &mut dyn Write) -> std::io::Result<()> {
    write!(out, "{}", r.console)?;
    if !r.console.is_empty() && !r.console.ends_with('\n') {
        writeln!(out)?;
    }
    writeln!(out, "── {} -O{}", r.target.name(), r.opt_level)?;
    if r.console_truncated {
        let kib = CONSOLE_LIMIT / 1024;
        writeln!(
            out,
            "   salida recortada: solo se muestran los primeros {kib} KiB"
        )?;
    }
    if !r.uart.is_empty() {
        writeln!(out, "   UART: {:?}", r.uart)?;
    }
    match (&r.trap, r.return_value) {
        (Some(t), _) => {
            let line = t.line.map(|l| format!(" (línea {l})")).unwrap_or_default();
            writeln!(out, "   error de ejecución: {}{line}", t.message)?;
        }
        (None, Some(v)) => writeln!(out, "   main devuelve {v}")?,
        (None, None) => writeln!(out, "   main termina sin valor")?,
    }
    let size = r.stats.as_ref().map_or(0, |s| s.instructions);
    writeln!(out, "   {size} instrucciones, {} ciclos", r.cycles)?;
    if r.framebuffer_b64.is_some() {
        writeln!(out, "   pantalla: {} fotogramas", r.frames)?;
    }
    if let Some(g) = &r.gpio {
        writeln!(
            out,
            "   LED 0x{:04x}   7 segmentos 0x{:x}",
            g.leds, g.seven_seg
        )?;
    }
    match &r.oracle {
        Some(Verdict::Match) => writeln!(out, "   ✓ coincide con el intérprete de referencia"),
        Some(Verdict::Mismatch(why)) => {
            writeln!(
                out,
                "   ✗ NO coincide con el intérprete de referencia: {why}"
            )
        }
        Some(Verdict::Inconclusive(why)) => writeln!(out, "   ? sin verificar: {why}"),
        None => Ok(()),
    }
}

pub fn list_examples(name: Option<&str>, out: &mut dyn Write) -> Result<u8, String> {
    let text = match name {
        Some(n) => examples::find(n)
            .ok_or_else(|| format!("no hay ningún ejemplo `{n}`"))?
            .source
            .to_owned(),
        None => EXAMPLES
            .iter()
            .map(|e| {
                let targets: Vec<&str> = e.targets.iter().map(|t| t.id()).collect();
                format!(
                    "{:<24}{}  [{}]\n",
                    e.name,
                    e.description,
                    targets.join(", ")
                )
            })
            .collect(),
    };
    out.write_all(text.as_bytes()).map_err(io_error)?;
    Ok(0)
}

/// Consulta `/api/health` sin depender de `curl` en la imagen de Docker.
pub fn healthcheck(port: u16) -> Result<u8, String> {
    let timeout = Duration::from_secs(3);
    let probe = || -> std::io::Result<String> {
        let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), timeout)?;
        s.set_read_timeout(Some(timeout))?;
        s.set_write_timeout(Some(timeout))?;
        s.write_all(b"GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut reply = String::new();
        s.take(4096).read_to_string(&mut reply)?;
        Ok(reply)
    };
    match probe() {
        Ok(r) if r.starts_with("HTTP/1.1 200") => Ok(0),
        Ok(r) => Err(format!(
            "respuesta inesperada: {}",
            r.lines().next().unwrap_or("(vacía)")
        )),
        Err(e) => Err(format!(
            "el servidor no responde en el puerto {port}: {}",
            io_cause(&e)
        )),
    }
}
