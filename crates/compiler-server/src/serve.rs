//! Bucle de conexiones HTTP. A diferencia de `axum::serve`, cierra las que no envían nada.

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use std::future::Future;
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

/// Tiempo para enviar las cabeceras; también lo que dura abierta una conexión sin peticiones.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Tiempo que se espera a las peticiones en curso al cerrar.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// Conexiones abiertas a la vez: las siguientes esperan en la cola del sistema.
const MAX_CONNECTIONS: usize = 1024;

/// Atiende conexiones hasta que termina `stop`.
pub async fn serve(listener: TcpListener, app: Router, idle: Duration, stop: impl Future) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let open = GracefulShutdown::new();
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new()).header_read_timeout(idle);
    tokio::pin!(stop);
    loop {
        let next = async {
            let slot = slots.clone().acquire_owned().await;
            (slot, listener.accept().await)
        };
        let (slot, stream) = tokio::select! {
            _ = &mut stop => break,
            (slot, r) = next => match r {
                Ok((stream, _)) => (slot, stream),
                Err(e) => {
                    let of_client = matches!(
                        e.kind(),
                        ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset
                    );
                    // Sin descriptores libres: se espera a que se cierre alguna conexión.
                    if !of_client {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    continue;
                }
            },
        };
        let service = TowerToHyperService::new(app.clone());
        let conn = open.watch(http.serve_connection(TokioIo::new(stream), service));
        tokio::spawn(async move {
            // El error solo dice que el cliente se fue o no envió nada a tiempo.
            let _ = conn.await;
            drop(slot);
        });
    }
    drop(listener);
    // Lo que esté a medias tiene un margen; un cliente colgado no impide salir.
    let _ = tokio::time::timeout(SHUTDOWN_GRACE, open.shutdown()).await;
}
