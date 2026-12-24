//! Límites, cancelación y conexiones del servidor.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::body::{Body, Bytes, HttpBody};
use axum::http::{header, Request, StatusCode};
use axum::routing::get;
use axum::Router;
use compiler_core::backend::TargetArch;
use compiler_core::devices::{TrapKind, Verdict};
use compiler_server::api;
use compiler_server::report::{Limits, RunReport, MAX_CYCLES};
use compiler_server::serve::serve;
use http_body_util::BodyExt;
use hyper::body::Frame;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::future::pending;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};
use tower::ServiceExt;

const FOREVER: &str =
    "fn main() { let mut i = 0; while i >= 0 { i = (i + 1) & 1023; mmio_write(0x40004008, i); } }";

fn post(path: &str, body: Body) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .unwrap()
}

async fn send(req: Request<Body>) -> (StatusCode, Value) {
    let res = compiler_server::app().oneshot(req).await.unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn los_errores_de_la_peticion_estan_en_espanol() {
    let cases = [
        ("{}", "`source`"),
        (r#"{"source": 5, "target": "rv32im"}"#, "`target`"),
        ("{", "JSON"),
    ];
    for (body, expected) in cases {
        let (s, v) = send(post("/api/compile", body.into())).await;
        let text = v["error"].as_str().unwrap();
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(text.contains(expected), "{text}");
        for english in ["Failed", "missing", "field", "line", "column"] {
            assert!(!text.contains(english), "{text}");
        }
    }
    let req = Request::post("/api/compile").body("{}".into()).unwrap();
    let (s, v) = send(req).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("Content-Type"));
}

#[tokio::test]
async fn max_cycles_por_encima_del_tope_se_rechaza() {
    let run = |n: u64| {
        let body = json!({ "source": "fn main() {}", "target": "rv32im", "max_cycles": n });
        send(post("/api/run", body.to_string().into()))
    };
    let (s, v) = run(MAX_CYCLES + 1).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("50000000"), "{v}");
    let (s, v) = run(MAX_CYCLES).await;
    assert_eq!((s, &v["oracle_match"]), (StatusCode::OK, &json!(true)));
}

#[tokio::test]
async fn el_informe_lleva_el_ultimo_valor_del_puerto() {
    for (target, last) in [("mini-arm", json!(299)), ("rv32im", Value::Null)] {
        let source = "fn main() { for i in 0..300 { print_i32(i); } }";
        let body = json!({ "source": source, "target": target });
        let (_, v) = send(post("/api/run", body.to_string().into())).await;
        assert_eq!(v["port_last"], last);
    }
}

#[test]
fn el_limite_de_tiempo_no_es_una_discrepancia() {
    let limits = Limits {
        cycles: u64::MAX,
        time: Duration::from_millis(50),
        stop: &AtomicBool::new(false),
    };
    let r = RunReport::new(FOREVER, TargetArch::Rv32im, 2, "main.rs", &limits);
    assert!(r.ok && !r.oracle_match);
    let trap = r.trap.unwrap();
    assert_eq!(trap.kind, TrapKind::TimeLimit);
    assert!(trap.message.contains("límite de tiempo"));
    assert!(matches!(r.oracle, Some(Verdict::Inconclusive(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn si_el_cliente_se_va_su_hueco_queda_libre() {
    let app = compiler_server::app();
    let body = |source: &str| json!({ "source": source, "target": "rv32im" }).to_string();
    // De sobra para ocupar todos los huecos, uno por núcleo.
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let left = (0..4 * cores).map(|_| {
        let req = post("/api/run", body(FOREVER).into());
        let app = app.clone();
        tokio::spawn(tokio::time::timeout(
            Duration::from_millis(200),
            app.oneshot(req),
        ))
    });
    let left: Vec<_> = left.collect();
    for r in left {
        assert!(r.await.unwrap().is_err(), "debía seguir en marcha");
    }
    let start = Instant::now();
    let req = post("/api/run", body("fn main() {}").into());
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let waited = start.elapsed();
    assert!(waited < Duration::from_secs(3), "{waited:?}");
}

/// Cuerpo que nunca llega.
struct Silent;

impl HttpBody for Silent {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        Poll::Pending
    }
}

#[tokio::test(start_paused = true)]
async fn un_cuerpo_que_no_llega_caduca() {
    let (s, v) = send(post("/api/run", Body::new(Silent))).await;
    assert_eq!(s, StatusCode::REQUEST_TIMEOUT);
    assert!(v["error"].as_str().unwrap().contains("a tiempo"));
}

#[tokio::test]
async fn las_conexiones_ociosas_se_cierran() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let idle = Duration::from_millis(200);
    let server = tokio::spawn(serve(listener, compiler_server::app(), idle, stopped));

    let mut silent = TcpStream::connect(addr).await.unwrap();
    let mut half = TcpStream::connect(addr).await.unwrap();
    half.write_all(b"GET / HTTP/1.1\r\nHost:").await.unwrap();
    let mut used = TcpStream::connect(addr).await.unwrap();
    let get = b"GET /api/health HTTP/1.1\r\nHost: a\r\n\r\n";
    used.write_all(get).await.unwrap();

    let closed = async {
        let mut reply = Vec::new();
        assert_eq!(silent.read_to_end(&mut reply).await.unwrap(), 0);
        half.read_to_end(&mut reply).await.unwrap();
        reply.clear();
        // Mantener la conexión abierta tras una respuesta tampoco es para siempre.
        used.read_to_end(&mut reply).await.unwrap();
        assert!(reply.starts_with(b"HTTP/1.1 200"));
    };
    tokio::time::timeout(Duration::from_secs(5), closed)
        .await
        .expect("siguen abiertas");

    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("el servidor no se detiene")
        .unwrap();
    assert!(TcpStream::connect(addr).await.is_err());
}

/// Respuesta sin fin; al soltarla devuelve su permiso.
struct Endless {
    _permit: OwnedSemaphorePermit,
}

impl HttpBody for Endless {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(&[0; 65536])))))
    }
}

#[tokio::test]
async fn quien_no_lee_pierde_la_conexion_y_quien_lee_despacio_no() {
    let open = Arc::new(Semaphore::new(1));
    let permits = open.clone();
    let endless = move || async move {
        Body::new(Endless {
            _permit: permits.try_acquire_owned().unwrap(),
        })
    };
    let app = Router::new().route("/", get(endless));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let idle = Duration::from_millis(400);
    tokio::spawn(serve(listener, app, idle, pending::<()>()));

    client
        .write_all(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n")
        .await
        .unwrap();
    let mut chunk = vec![0; 1 << 20];
    let start = Instant::now();
    while start.elapsed() < 2 * idle {
        client.read_exact(&mut chunk).await.unwrap();
        tokio::time::sleep(idle / 20).await;
    }
    assert_eq!(open.available_permits(), 0, "se cortó a quien sí leía");
    let released = tokio::time::timeout(Duration::from_secs(5), open.acquire()).await;
    assert!(released.is_ok(), "la respuesta sigue en memoria");
}

#[tokio::test]
async fn los_resultados_sin_enviar_tienen_un_tope() {
    let compile = |app: &Router| {
        let body = json!({ "source": "fn main() {}", "target": "rv32im" });
        app.clone()
            .oneshot(post("/compile", body.to_string().into()))
    };
    let app = api::router(api::MAX_UNSENT);
    let reply = compile(&app).await.unwrap().into_body();
    let size = reply.collect().await.unwrap().to_bytes().len();

    // Sitio para un resultado, no para dos.
    let app = api::router(size + size / 2);
    let unsent = compile(&app).await.unwrap();
    assert_eq!(unsent.status(), StatusCode::OK);
    let rejected = compile(&app).await.unwrap();
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = rejected.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert!(v["error"].as_str().unwrap().contains("sin enviar"), "{v}");
    drop(unsent);
    assert_eq!(compile(&app).await.unwrap().status(), StatusCode::OK);
}
