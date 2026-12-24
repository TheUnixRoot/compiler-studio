//! Ejecutable `compiler-studio`.

use clap::Parser;
use compiler_server::cli::{self, Cli, Command, ServeArgs, EXIT_USAGE};
use compiler_server::serve::IDLE_TIMEOUT;
use compiler_server::texts;
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::process::ExitCode;
use tokio::net::TcpListener;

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
        compiler_server::serve::serve(listener, app, IDLE_TIMEOUT, shutdown()).await;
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
    let mut error = String::new();
    for port in args.port..=last {
        match TcpListener::bind((args.host.as_str(), port)).await {
            Ok(l) => return Ok(l),
            Err(e) => {
                // Sin código del sistema, lo que ha fallado es buscar el nombre.
                let why = match e.raw_os_error() {
                    Some(_) => texts::io_cause(&e),
                    None => "no se encuentra esa dirección".to_owned(),
                };
                error = format!("no se puede escuchar en {}:{port}: {why}", args.host);
            }
        }
    }
    Err(format!(
        "{error}. Prueba con otro puerto o dirección: --port 9000 --host 127.0.0.1"
    ))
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
