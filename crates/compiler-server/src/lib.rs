//! Servidor web y CLI de compiler-studio.

pub mod api;
pub mod assets;
pub mod cli;
pub mod report;
pub mod serve;
pub mod texts;

use axum::Router;

/// Aplicación completa: API bajo `/api` e interfaz web en el resto de rutas.
pub fn app() -> Router {
    Router::new()
        .nest("/api", api::router(api::MAX_UNSENT))
        .fallback(assets::serve)
        .layer(axum::middleware::map_response(assets::security_headers))
}
