//! API REST.

use crate::report::{CompileReport, RunReport, MAX_CYCLES};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Json, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use compiler_core::backend::{TargetArch, IMEM_SMALL, IMEM_WORDS};
use compiler_core::examples::EXAMPLES;
use compiler_core::{compile, MAX_SOURCE};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Escapar el fuente en JSON puede multiplicar su tamaño.
const MAX_BODY: usize = 6 * MAX_SOURCE + 4096;
const FILE: &str = "main.rs";

/// Trabajos pesados a la vez: los demás esperan su turno.
type Slots = Arc<Semaphore>;

pub fn router() -> Router {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let slots: Slots = Arc::new(Semaphore::new(cores.max(2)));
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
        .with_state(slots)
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

type Body = Result<Json<Request>, JsonRejection>;

/// Comprueba la petición y ejecuta `work` fuera de los hilos del servidor.
async fn heavy<T: Serialize + Send + 'static>(
    slots: Slots,
    body: Body,
    work: impl FnOnce(&Request, TargetArch) -> T + Send + 'static,
) -> Response {
    let req = match body {
        Ok(Json(r)) => r,
        Err(e) => {
            return match e.status() {
                StatusCode::PAYLOAD_TOO_LARGE => {
                    error(e.status(), "la petición es demasiado grande")
                }
                _ => error(
                    StatusCode::BAD_REQUEST,
                    format!("la petición no es válida: {}", e.body_text()),
                ),
            }
        }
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
    let Ok(slot) = slots.acquire_owned().await else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "el servidor se está cerrando",
        );
    };
    let done = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        work(&req, target)
    });
    match done.await {
        Ok(r) => Json(r).into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "error interno"),
    }
}

async fn compile_route(State(slots): State<Slots>, body: Body) -> Response {
    heavy(slots, body, |r, target| {
        CompileReport::new(&compile(&r.source, target, r.opt_level), &r.source, FILE)
    })
    .await
}

async fn run_route(State(slots): State<Slots>, body: Body) -> Response {
    heavy(slots, body, |r, target| {
        let max = r.max_cycles.unwrap_or(MAX_CYCLES);
        RunReport::new(&r.source, target, r.opt_level, max, FILE)
    })
    .await
}
