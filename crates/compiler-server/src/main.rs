//! Ejecutable `compiler-studio`.

use clap::Parser;
use compiler_server::cli::{self, Cli, Command, ServeArgs, EXIT_USAGE};
use compiler_server::serve::IDLE_TIMEOUT;
use compiler_server::texts;
use std::future::Future;
use std::io::{ErrorKind, IsTerminal, Write};
use std::net::SocketAddr;
use std::process::ExitCode;
use tokio::net::{lookup_host, TcpListener};

/// Como `eprintln!`, pero sin `panic` si no se puede escribir.
fn complain(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

fn main() -> ExitCode {
    let stdout = std::io::stdout();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) if e.use_stderr() => {
            complain(&format!("Error: {}", texts::usage(&e)));
            return ExitCode::from(EXIT_USAGE);
        }
        // `--help` y `--version` también llegan como errores.
        Err(e) => {
            let _ = write!(stdout.lock(), "{}", texts::help(&e.render().to_string()));
            return ExitCode::SUCCESS;
        }
    };
    let result = match cli.command {
        Some(Command::Compile(args)) => cli::compile_file(&args, &mut stdout.lock()),
        Some(Command::Run(args)) => cli::run_file(&args, &mut stdout.lock()),
        Some(Command::Examples { nombre }) => {
            cli::list_examples(nombre.as_deref(), &mut stdout.lock())
        }
        Some(Command::Healthcheck { port }) => cli::healthcheck(port),
        Some(Command::Serve(args)) => serve(args, false),
        None => {
            // Sin argumentos (doble clic en Windows): abre el navegador si es una sesión de
            // escritorio y, si el 8080 está ocupado, prueba los siguientes.
            let args = ServeArgs {
                host: "0.0.0.0".into(),
                port: 8080,
                open: cfg!(windows),
            };
            let result = serve(args, true);
            if cfg!(windows) && std::io::stdin().is_terminal() {
                if let Err(e) = &result {
                    complain(&format!("Error: {e}\nPulsa Intro para cerrar."));
                    let _ = std::io::stdin().read_line(&mut String::new());
                    return ExitCode::from(EXIT_USAGE);
                }
            }
            result
        }
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            complain(&format!("Error: {e}"));
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn serve(args: ServeArgs, try_next_ports: bool) -> Result<u8, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            format!(
                "no se pudo iniciar el entorno asíncrono: {}",
                texts::io_cause(&e)
            )
        })?;
    runtime.block_on(async {
        let listener = bind(&args, try_next_ports).await?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("dirección local desconocida: {}", texts::io_cause(&e)))?;
        let url = browser_url(addr);
        // Antes de anunciarlo: quien lea el anuncio ya puede pedir que se cierre.
        let stop = shutdown();
        // Una sola línea fácil de analizar por scripts, con volcado inmediato.
        // Que no se pueda escribir no impide servir.
        let mut out = std::io::stdout();
        let _ = writeln!(
            out,
            "compiler-studio escuchando en {url}  (Ctrl+C para salir)"
        );
        let _ = out.flush();
        if args.open {
            open_browser(&url);
        }
        let app = compiler_server::app();
        compiler_server::serve::serve(listener, app, IDLE_TIMEOUT, stop).await;
        Ok::<(), String>(())
    })?;
    // Una simulación en curso no debe retrasar la salida.
    runtime.shutdown_background();
    Ok(0)
}

async fn bind(args: &ServeArgs, try_next_ports: bool) -> Result<TcpListener, String> {
    let last = if try_next_ports {
        args.port.saturating_add(10)
    } else {
        args.port
    };
    // El nombre se busca una sola vez y aparte: así su error se distingue en cualquier sistema.
    let mut addrs: Vec<SocketAddr> = lookup_host((args.host.as_str(), args.port))
        .await
        .map(Iterator::collect)
        .unwrap_or_default();
    if addrs.is_empty() {
        return Err(cannot_listen(
            args,
            args.port,
            "no se encuentra esa dirección",
        ));
    }
    let mut error = String::new();
    for port in args.port..=last {
        addrs.iter_mut().for_each(|a| a.set_port(port));
        // De una en una: `bind` con varias solo da el error de la última, y en un equipo sin IPv6
        // el de `::1` taparía que el puerto está ocupado.
        let mut cause = None;
        for addr in &addrs {
            match TcpListener::bind(addr).await {
                Ok(l) => return Ok(l),
                Err(e) if cause.is_none() || e.kind() == ErrorKind::AddrInUse => cause = Some(e),
                Err(_) => {}
            }
        }
        if let Some(e) = cause {
            error = cannot_listen(args, port, &texts::io_cause(&e));
        }
    }
    Err(error)
}

fn cannot_listen(args: &ServeArgs, port: u16, why: &str) -> String {
    format!(
        "no se puede escuchar en {}:{port}: {why}. \
         Prueba con otro puerto o dirección: --port 9000 --host 127.0.0.1",
        args.host
    )
}

/// `0.0.0.0` no es navegable en Windows: se muestra `localhost`.
fn browser_url(addr: SocketAddr) -> String {
    if addr.ip().is_unspecified() {
        format!("http://localhost:{}", addr.port())
    } else {
        format!("http://{addr}")
    }
}

fn open_browser(url: &str) {
    use std::process::{Command, Stdio};
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    let spawned = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if spawned.is_err() {
        complain(&format!("No se pudo abrir el navegador; visita {url}"));
    }
}

/// Termina con Ctrl+C o, en Unix, con SIGTERM (`docker stop`). Las señales se atienden desde la
/// llamada, no desde que se espera.
#[cfg(unix)]
fn shutdown() -> impl Future<Output = ()> {
    use tokio::signal::unix::{signal, Signal, SignalKind};
    async fn arrives(signal: std::io::Result<Signal>) {
        match signal {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    }
    let ctrl_c = arrives(signal(SignalKind::interrupt()));
    let term = arrives(signal(SignalKind::terminate()));
    async {
        tokio::select! {
            () = ctrl_c => {}
            () = term => {}
        }
    }
}

#[cfg(windows)]
fn shutdown() -> impl Future<Output = ()> {
    let ctrl_c = tokio::signal::windows::ctrl_c();
    async {
        match ctrl_c {
            Ok(mut c) => {
                c.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    }
}
