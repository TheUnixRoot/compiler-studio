//! Bucle de conexiones HTTP. A diferencia de `axum::serve`, cierra las que no avanzan.

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use std::future::Future;
use std::io::{self, ErrorKind, IoSlice};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::Sleep;

/// Tiempo para enviar las cabeceras; también lo que dura abierta una conexión sin peticiones
/// o cuyo cliente no lee la respuesta.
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
        let conn =
            open.watch(http.serve_connection(TokioIo::new(NoStall::new(stream, idle)), service));
        tokio::spawn(async move {
            // El error solo dice que el cliente se fue o dejó de enviar o de leer.
            let _ = conn.await;
            drop(slot);
        });
    }
    drop(listener);
    // Lo que esté a medias tiene un margen; un cliente colgado no impide salir.
    let _ = tokio::time::timeout(SHUTDOWN_GRACE, open.shutdown()).await;
}

/// Conexión cuya escritura falla si el cliente pasa `limit` sin aceptar ningún dato: hyper solo
/// limita el tiempo de las cabeceras.
struct NoStall {
    stream: TcpStream,
    limit: Duration,
    /// Corre mientras hay una escritura detenida.
    timer: Option<Pin<Box<Sleep>>>,
}

impl NoStall {
    fn new(stream: TcpStream, limit: Duration) -> Self {
        NoStall {
            stream,
            limit,
            timer: None,
        }
    }

    fn check(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if written.is_ready() {
            self.timer = None;
            return written;
        }
        let limit = self.limit;
        self.timer
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)))
            .as_mut()
            .poll(cx)
            .map(|()| Err(ErrorKind::TimedOut.into()))
    }
}

impl AsyncRead for NoStall {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for NoStall {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.check(cx, written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.check(cx, written)
    }

    /// Sin esto, hyper copiaría cada respuesta entera antes de enviarla.
    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    // En TCP, vaciar y cerrar no esperan al cliente.
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
