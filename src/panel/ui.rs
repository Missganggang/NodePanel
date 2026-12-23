//! The web interface, built into the program.

use super::App;
use axum::{
    Router,
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use rust_embed::Embed;
use std::sync::Arc;

#[derive(Embed)]
#[folder = "web/dist"]
struct Files;

pub fn router() -> Router<Arc<App>> {
    // Addresses inside the page are relative, which needs the slash at the end.
    Router::new()
        .route(
            "/",
            get(async |uri: axum::extract::OriginalUri| {
                axum::response::Redirect::permanent(&format!("{}/", uri.path()))
            }),
        )
        .route("/assets/{*path}", get(asset))
}

pub async fn index() -> Response {
    let Some(page) = Files::get("index.html") else {
        return (StatusCode::NOT_FOUND, "The web interface was not built into this program")
            .into_response();
    };
    let policy = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
                  frame-ancestors 'none'; base-uri 'none'; form-action 'self'";
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, policy),
        ],
        page.data,
    )
        .into_response()
}

async fn asset(Path(path): Path<String>) -> Response {
    let Some(file) = Files::get(&format!("assets/{path}")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let kind = mime_guess::from_path(&path).first_or_octet_stream();
    (
        [
            (header::CONTENT_TYPE, kind.as_ref()),
            // The file names contain a hash of the content.
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        file.data,
    )
        .into_response()
}
