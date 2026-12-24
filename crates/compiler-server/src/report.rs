//! Resultados de compilar y ejecutar, comunes a la API y a `--json`.

use compiler_core::astview;
use compiler_core::backend::{CodeStats, TargetArch, IMEM_SMALL, IMEM_WORDS};
use compiler_core::devices::{Trap, Verdict};
use compiler_core::diag::Diagnostic;
use compiler_core::opt::OptStats;
use compiler_core::sema::BorrowReport;
use compiler_core::{baseline, compile, eval, ir, vm, Compilation};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::Duration;

/// Ciclos que se simulan como mucho.
pub const MAX_CYCLES: u64 = 50_000_000;
/// Tiempo real que puede durar una ejecución.
pub const MAX_TIME: Duration = Duration::from_secs(20);
/// Pasos del intérprete de referencia, que avanza más por paso que el emulador por ciclo.
const MAX_ORACLE_STEPS: u64 = 30_000_000;

#[derive(Debug, Serialize)]
pub struct Stats {
    #[serde(flatten)]
    pub code: CodeStats,
    /// Instrucciones con `-O0`, para mostrar el ahorro.
    pub baseline_instructions: Option<u32>,
    /// Capacidad de `imem` del *soft-core* (256) y de su versión mínima (64).
    pub bram_capacity: Option<usize>,
    pub bram_small: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct CompileReport {
    pub ok: bool,
    pub target: TargetArch,
    pub opt_level: u8,
    pub diagnostics: Vec<Diagnostic>,
    /// Los mismos diagnósticos como texto, al estilo de `rustc`.
    pub rendered: String,
    pub ast_summary: astview::Summary,
    pub borrow_report: BorrowReport,
    pub ir_before_opt: String,
    /// Línea del fuente de cada línea de IR; 0 si ninguna.
    pub ir_before_map: Vec<u32>,
    pub ir_after_opt: String,
    pub ir_after_map: Vec<u32>,
    pub opt_stats: OptStats,
    pub assembly: String,
    /// Línea del fuente de cada línea de ensamblador; 0 si ninguna.
    pub line_map: Vec<u32>,
    /// Palabra de la memoria de programa en que empieza cada línea de ensamblador.
    pub addresses: Vec<Option<u32>>,
    pub bram_hex: Option<String>,
    pub stats: Option<Stats>,
}

impl CompileReport {
    /// `file` es el nombre que aparece en los diagnósticos.
    pub fn new(c: &Compilation, source: &str, file: &str) -> Self {
        let dump = |m: &Option<ir::Module>| m.as_ref().map(ir::dump).unwrap_or_default();
        let (ir_before_opt, ir_before_map) = dump(&c.ir_before);
        let (ir_after_opt, ir_after_map) = dump(&c.ir_after);
        let out = c.output.as_ref();
        let stats = out.map(|o| {
            let soft = c.target.is_soft();
            let baseline = match c.level {
                0 => Some(o.stats.instructions),
                _ => baseline(c).map(|b| b.stats.instructions),
            };
            Stats {
                code: o.stats.clone(),
                baseline_instructions: baseline,
                bram_capacity: soft.then_some(IMEM_WORDS),
                bram_small: soft.then_some(IMEM_SMALL),
            }
        });
        let mut next = 0;
        let addresses = out.map(|o| {
            let at = |words| {
                let here = next;
                next += words;
                (words > 0).then_some(here)
            };
            o.lines.iter().map(|l| l.words).map(at).collect()
        });
        CompileReport {
            ok: out.is_some(),
            target: c.target,
            opt_level: c.level,
            diagnostics: c.diagnostics.clone(),
            rendered: compiler_core::diag::render(&c.diagnostics, source, file),
            ast_summary: c.ast.clone(),
            borrow_report: c.borrow.clone(),
            ir_before_opt,
            ir_before_map,
            ir_after_opt,
            ir_after_map,
            opt_stats: c.opt.clone(),
            assembly: out.map(|o| o.assembly()).unwrap_or_default(),
            line_map: out.map(|o| o.line_map()).unwrap_or_default(),
            addresses: addresses.unwrap_or_default(),
            bram_hex: out.and_then(|o| o.hex()),
            stats,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Register {
    pub name: String,
    pub value: u32,
}

#[derive(Debug, Serialize)]
pub struct Gpio {
    pub leds: u32,
    pub seven_seg: u32,
}

#[derive(Debug, Serialize)]
pub struct RunReport {
    /// Compiló y se ejecutó, aunque el programa terminara con un error.
    pub ok: bool,
    pub target: TargetArch,
    pub opt_level: u8,
    pub diagnostics: Vec<Diagnostic>,
    pub rendered: String,
    pub console: String,
    pub console_truncated: bool,
    /// `None` si `main` no devuelve nada o no terminó.
    pub return_value: Option<i32>,
    pub cycles: u64,
    pub registers: Vec<Register>,
    pub trap: Option<Trap>,
    /// El código generado hace exactamente lo mismo que el intérprete de referencia.
    pub oracle_match: bool,
    pub oracle: Option<Verdict>,
    pub oracle_steps: u64,
    /// Pantalla de 64×64 en RGB, tres bytes por píxel, si el programa la usa.
    pub framebuffer_b64: Option<String>,
    pub frames: u32,
    pub gpio: Option<Gpio>,
    /// Valores escritos en el puerto de salida de los *soft-cores*.
    pub port: Vec<u32>,
    /// El último valor del puerto, que `port` puede no contener: solo guarda los primeros.
    pub port_last: Option<u32>,
    pub uart: String,
    pub stats: Option<CodeStats>,
}

/// Hasta dónde puede llegar una ejecución.
pub struct Limits<'a> {
    pub cycles: u64,
    pub time: Duration,
    /// Al ponerlo a `true` desde otro hilo, la ejecución se detiene enseguida.
    pub stop: &'a AtomicBool,
}

impl RunReport {
    pub fn new(source: &str, target: TargetArch, level: u8, file: &str, limits: &Limits) -> Self {
        let c = compile(source, target, level);
        let mut r = RunReport {
            ok: false,
            target,
            opt_level: c.level,
            rendered: compiler_core::diag::render(&c.diagnostics, source, file),
            diagnostics: Vec::new(),
            console: String::new(),
            console_truncated: false,
            return_value: None,
            cycles: 0,
            registers: Vec::new(),
            trap: None,
            oracle_match: false,
            oracle: None,
            oracle_steps: 0,
            framebuffer_b64: None,
            frames: 0,
            gpio: None,
            port: Vec::new(),
            port_last: None,
            uart: String::new(),
            stats: None,
        };
        if let (Some(p), Some(out)) = (&c.program, &c.output) {
            // El intérprete y el emulador no comparten nada: se ejecutan a la vez.
            let stop = limits.stop;
            let (oracle, run) = std::thread::scope(|s| {
                let (done, finished) = channel::<()>();
                s.spawn(move || {
                    if finished.recv_timeout(limits.time) == Err(RecvTimeoutError::Timeout) {
                        stop.store(true, Ordering::Relaxed);
                    }
                });
                let run = s.spawn(|| vm::run_until(out, limits.cycles, stop));
                let oracle = eval::run_until(p, target.platform(), MAX_ORACLE_STEPS, stop);
                let run = run.join();
                drop(done);
                (oracle, run)
            });
            if let Ok(run) = run {
                r.fill(run, &oracle, out.returns);
                r.stats = Some(out.stats.clone());
            }
        }
        r.diagnostics = c.diagnostics;
        r
    }

    fn fill(
        &mut self,
        run: vm::RunResult,
        oracle: &compiler_core::devices::Outcome,
        returns: bool,
    ) {
        let verdict = run.outcome.compare(oracle);
        let d = &run.outcome.devices;
        self.ok = true;
        self.console = d.console();
        self.console_truncated = d.truncated;
        self.return_value = (returns && run.outcome.trap.is_none()).then_some(run.outcome.ret);
        self.cycles = run.outcome.steps;
        self.registers = run
            .machine
            .registers
            .into_iter()
            .map(|(name, value)| Register { name, value })
            .collect();
        self.oracle_match = verdict == Verdict::Match;
        self.oracle = Some(verdict);
        self.oracle_steps = oracle.steps;
        self.framebuffer_b64 = d.screen().map(|px| base64(&rgb(&px)));
        self.frames = d.frames();
        self.gpio = d.gpio_used.then_some(Gpio {
            leds: d.leds,
            seven_seg: d.seven_seg,
        });
        // La consola ya muestra los valores; con un bucle largo serían demasiados.
        self.port = d.port().iter().copied().take(256).collect();
        self.port_last = d.port_last();
        self.uart = d.uart();
        // El emulador no conoce la línea de un pánico, pero el intérprete sí.
        self.trap = run.outcome.trap.map(|mut t| {
            let same = oracle.trap.as_ref().filter(|o| o.kind == t.kind);
            t.line = t.line.or(same.and_then(|o| o.line));
            t
        });
    }
}

fn rgb(pixels: &[u32]) -> Vec<u8> {
    let bytes = pixels.iter().map(|p| p.to_be_bytes());
    bytes.flat_map(|[_, r, g, b]| [r, g, b]).collect()
}

/// Base64 estándar con relleno.
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let at = |i: usize| c.get(i).copied().unwrap_or(0) as usize;
        let v = at(0) << 16 | at(1) << 8 | at(2);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i <= c.len() {
                ABC[v >> shift & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_del_rfc_4648() {
        for (a, b) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(a.as_bytes()), b);
        }
    }
}
