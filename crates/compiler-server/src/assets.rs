//! Interfaz web incrustada en el ejecutable.

use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web"]
struct Web;

/// Sirve un fichero estático; `/` devuelve `index.html`.
pub async fn serve(uri: Uri) -> Response {
    let path = match uri.path().trim_start_matches('/') {
        "" => "index.html",
        p => p,
    };
    match Web::get(path) {
        Some(file) => (
            [
                (header::CONTENT_TYPE, content_type(file.metadata.mimetype())),
                // El contenido cambia con cada versión del binario: se revalida siempre.
                (header::CACHE_CONTROL, "no-cache".to_owned()),
            ],
            file.data,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "404: no encontrado\n").into_response(),
    }
}

fn content_type(mime: &str) -> String {
    if mime.starts_with("text/") {
        format!("{mime}; charset=utf-8")
    } else {
        mime.to_owned()
    }
}

/// Cabeceras de seguridad para todas las respuestas. La interfaz no usa nada externo.
pub async fn security_headers(mut res: Response) -> Response {
    let h = res.headers_mut();
    let mut set = |name, value| {
        h.insert(name, HeaderValue::from_static(value));
    };
    set(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'self'",
    );
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(header::REFERRER_POLICY, "no-referrer");
    res
}
