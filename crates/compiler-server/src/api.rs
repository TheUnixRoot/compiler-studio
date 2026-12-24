//! API REST.

use crate::report::{CompileReport, Limits, RunReport, MAX_CYCLES, MAX_TIME};
use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Json, Request as HttpRequest, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use compiler_core::backend::{TargetArch, IMEM_SMALL, IMEM_WORDS};
use compiler_core::examples::EXAMPLES;
use compiler_core::{compile, MAX_SOURCE};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Escapar el fuente en JSON puede multiplicar su tamaño.
const MAX_BODY: usize = 6 * MAX_SOURCE + 4096;
/// Tiempo para recibir el cuerpo de una petición.
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// Bytes de resultados sin enviar que se guardan a la vez. Un cliente que no lee no ocupa un
/// hueco de trabajo, pero sí memoria.
pub const MAX_UNSENT: usize = 128 * 1024 * 1024;
const FILE: &str = "main.rs";

#[derive(Clone)]
struct Capacity {
    /// Trabajos pesados a la vez: los demás esperan su turno.
    work: Arc<Semaphore>,
    /// Bytes que aún caben sin enviar: si no hay sitio, la petición se rechaza.
    unsent: Arc<Semaphore>,
}

pub fn router(max_unsent: usize) -> Router {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let capacity = Capacity {
        work: Arc::new(Semaphore::new(cores.max(2))),
        unsent: Arc::new(Semaphore::new(max_unsent)),
    };
    Router::new()
        .route("/health", get(health))
        .route("/targets", get(targets))
        .route("/examples", get(|| async { Json(EXAMPLES) }))
        .route("/compile", post(compile_route))
        .route("/run", post(run_route))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "ruta de la API desconocida") })
        .method_not_allowed_fallback(|| async {
            error(
                StatusCode::METHOD_NOT_ALLOWED,
                "método no permitido en esta ruta",
            )
        })
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(capacity)
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error": message.into() })),
    )
        .into_response()
}

async fn health() -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "name": "compiler-studio",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Serialize)]
struct Target {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    instruction_set: &'static [&'static str],
    recursion: bool,
    strings: bool,
    imem_words: Option<usize>,
    imem_small: Option<usize>,
}

async fn targets() -> impl IntoResponse {
    let all = TargetArch::ALL.map(|t| {
        let soft = t.is_soft();
        Target {
            id: t.id(),
            name: t.name(),
            description: match t {
                TargetArch::Rv32im => "SoC RISC-V con pila, MMIO y pantalla de 64×64",
                _ => "Procesador mínimo en BRAM, sin pila: la salida va al puerto 0xFC",
            },
            instruction_set: t.instruction_set(),
            recursion: !soft,
            strings: !soft,
            imem_words: soft.then_some(IMEM_WORDS),
            imem_small: soft.then_some(IMEM_SMALL),
        }
    });
    Json(json!({ "targets": all, "opt_levels": [0, 1, 2], "max_source": MAX_SOURCE }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    source: String,
    target: String,
    #[serde(default = "default_level")]
    opt_level: u8,
    #[serde(default)]
    max_cycles: Option<u64>,
}

fn default_level() -> u8 {
    2
}

/// Lee el cuerpo de la petición o explica por qué no sirve.
async fn read(http: HttpRequest) -> Result<Request, Response> {
    let body = Json::<Request>::from_request(http, &());
    let Ok(body) = tokio::time::timeout(BODY_TIMEOUT, body).await else {
        return Err(error(
            StatusCode::REQUEST_TIMEOUT,
            "la petición no ha llegado completa a tiempo",
        ));
    };
    let why = match body {
        Ok(Json(r)) => return Ok(r),
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Err(error(e.status(), "la petición es demasiado grande"));
        }
        Err(JsonRejection::MissingJsonContentType(_)) => {
            "falta la cabecera `Content-Type: application/json`"
        }
        Err(JsonRejection::JsonSyntaxError(_)) => "el cuerpo no es JSON bien formado",
        Err(JsonRejection::JsonDataError(_)) => {
            "se espera un objeto con `source` y `target` (textos) y, si se quiere, \
             `opt_level` (0, 1 o 2) y `max_cycles` (entero)"
        }
        Err(_) => "no se ha podido leer el cuerpo",
    };
    Err(error(
        StatusCode::BAD_REQUEST,
        format!("la petición no es válida: {why}"),
    ))
}

/// Avisa al trabajo en curso cuando se descarta la petición: el cliente se ha ido.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Resultado en JSON que ocupa su sitio hasta que se termina de enviar.
struct Unsent {
    json: Vec<u8>,
    _room: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Unsent {
    fn as_ref(&self) -> &[u8] {
        &self.json
    }
}

fn respond(result: &impl Serialize, unsent: Arc<Semaphore>) -> Response {
    let Ok(json) = serde_json::to_vec(result) else {
        return internal_error();
    };
    let room = u32::try_from(json.len()).map(|n| unsent.try_acquire_many_owned(n));
    let Ok(Ok(room)) = room else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "el servidor tiene demasiados resultados sin enviar; inténtalo de nuevo en unos segundos",
        );
    };
    let body = Bytes::from_owner(Unsent { json, _room: room });
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

fn internal_error() -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, "error interno")
}

/// Comprueba la petición y ejecuta `work` fuera de los hilos del servidor. `work` recibe un
/// aviso que pasa a `true` si ya nadie espera el resultado.
async fn heavy<T: Serialize>(
    capacity: Capacity,
    http: HttpRequest,
    work: impl FnOnce(&Request, TargetArch, &AtomicBool) -> T + Send + 'static,
) -> Response {
    let req = match read(http).await {
        Ok(r) => r,
        Err(response) => return response,
    };
    let Some(target) = TargetArch::from_id(&req.target) else {
        let ids = TargetArch::ALL.map(TargetArch::id).join(", ");
        return error(
            StatusCode::BAD_REQUEST,
            format!("destino desconocido; los disponibles son: {ids}"),
        );
    };
    if req.opt_level > 2 {
        return error(StatusCode::BAD_REQUEST, "`opt_level` debe ser 0, 1 o 2");
    }
    if req.max_cycles.is_some_and(|n| n > MAX_CYCLES) {
        return error(
            StatusCode::BAD_REQUEST,
            format!("`max_cycles` no puede pasar de {MAX_CYCLES}"),
        );
    }
    let Ok(slot) = capacity.work.acquire_owned().await else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "el servidor se está cerrando",
        );
    };
    let guard = StopOnDrop(Arc::default());
    let stop = guard.0.clone();
    let done = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        respond(&work(&req, target, &stop), capacity.unsent)
    });
    done.await.unwrap_or_else(|_| internal_error())
}

async fn compile_route(State(capacity): State<Capacity>, http: HttpRequest) -> Response {
    heavy(capacity, http, |r, target, _| {
        CompileReport::new(&compile(&r.source, target, r.opt_level), &r.source, FILE)
    })
    .await
}

async fn run_route(State(capacity): State<Capacity>, http: HttpRequest) -> Response {
    heavy(capacity, http, |r, target, stop| {
        let limits = Limits {
            cycles: r.max_cycles.unwrap_or(MAX_CYCLES),
            time: MAX_TIME,
            stop,
        };
        RunReport::new(&r.source, target, r.opt_level, FILE, &limits)
    })
    .await
}
