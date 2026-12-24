//! Ejecutable `compiler-studio`.

use clap::Parser;
use compiler_server::cli::{self, Cli, Command, ServeArgs, EXIT_USAGE};
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Notify;

/// Tiempo que se espera a las peticiones en curso al cerrar.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

fn main() -> ExitCode {
    let cli = Cli::parse();
    let stdout = std::io::stdout();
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
                    eprintln!("Error: {e}\nPulsa Intro para cerrar.");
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
            eprintln!("Error: {e}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn serve(args: ServeArgs, try_next_ports: bool) -> Result<u8, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("no se pudo iniciar el entorno asíncrono: {e}"))?;
    runtime.block_on(async {
        let listener = bind(&args, try_next_ports).await?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("dirección local desconocida: {e}"))?;
        let url = browser_url(addr);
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
        let stop = Arc::new(Notify::new());
        let notified = stop.clone();
        let server = axum::serve(listener, compiler_server::app())
            .with_graceful_shutdown(async move { notified.notified().await });
        tokio::select! {
            r = async { server.await } => r.map_err(|e| format!("el servidor se detuvo: {e}")),
            // Lo que esté a medias tiene un margen; un cliente colgado no impide salir.
            () = async {
                shutdown().await;
                stop.notify_one();
                tokio::time::sleep(SHUTDOWN_GRACE).await;
            } => Ok(()),
        }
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
    let mut error = String::new();
    for port in args.port..=last {
        match TcpListener::bind((args.host.as_str(), port)).await {
            Ok(l) => return Ok(l),
            Err(e) => {
                error = format!("no se puede escuchar en {}:{port}: {e}", args.host);
            }
        }
    }
    Err(format!("{error}. Prueba con otro puerto: --port 9000"))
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
        eprintln!("No se pudo abrir el navegador; visita {url}");
    }
}

/// Espera a Ctrl+C o, en Unix, a SIGTERM (`docker stop`).
async fn shutdown() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = term => {}
    }
}
