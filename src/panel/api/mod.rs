//! What the web interface, and scripts with an API token, talk to.

mod account;
mod customers;
mod data;
mod exits;
mod inbounds;
mod money;
mod nodes;
mod overview;
pub mod settings;

use super::{
    App, auth,
    error::{ApiError, ApiResult},
};
use axum::{
    Router,
    extract::{FromRequest, FromRequestParts, Request, rejection::JsonRejection},
    http::{StatusCode, header, request::Parts},
    middleware,
    response::{IntoResponse, Response},
};
use serde::{Serialize, de::DeserializeOwned};
use std::sync::Arc;

type Shared = axum::extract::State<Arc<App>>;
type Who = axum::Extension<auth::Actor>;

pub fn router(app: &Arc<App>) -> Router {
    let protected = Router::new()
        .merge(account::router())
        .merge(customers::router())
        .merge(data::router())
        .merge(exits::router())
        .merge(inbounds::router())
        .merge(money::router())
        .merge(nodes::router())
        .merge(overview::router())
        .merge(settings::router())
        .route_layer(middleware::from_fn_with_state(app.clone(), auth::require_admin));
    let api = account::public_router().merge(protected).fallback(async || {
        ApiError::new(StatusCode::NOT_FOUND, "not_found", "There is no such address")
    });
    Router::new().nest("/api", api).merge(super::ui::router()).with_state(app.clone())
}

/// JSON in requests and replies. A body that does not fit is answered in the usual error format.
struct Json<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Json<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> ApiResult<Self> {
        match axum::Json::from_request(request, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(e) => Err(ApiError::new(
                match e {
                    JsonRejection::JsonDataError(_) => StatusCode::UNPROCESSABLE_ENTITY,
                    ref other => other.status(),
                },
                "request_invalid",
                e.body_text(),
            )),
        }
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

struct Query<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for Query<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> ApiResult<Self> {
        match axum::extract::Query::from_request_parts(parts, state).await {
            Ok(axum::extract::Query(value)) => Ok(Self(value)),
            Err(e) => Err(ApiError::new(e.status(), "request_invalid", e.body_text())),
        }
    }
}

struct Path<T>(T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for Path<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> ApiResult<Self> {
        match axum::extract::Path::from_request_parts(parts, state).await {
            Ok(axum::extract::Path(value)) => Ok(Self(value)),
            Err(e) => Err(ApiError::new(StatusCode::NOT_FOUND, "not_found", e.body_text())),
        }
    }
}

const DONE: ApiResult<StatusCode> = Ok(StatusCode::NO_CONTENT);

fn download(name: &str, kind: &'static str, data: impl Into<axum::body::Body>) -> Response {
    let disposition = format!("attachment; filename=\"{name}\"");
    (
        [(header::CONTENT_TYPE, kind.to_string()), (header::CONTENT_DISPOSITION, disposition)],
        data.into(),
    )
        .into_response()
}

/// A CSV file that spreadsheet programs open correctly, including Chinese names.
fn csv(name: &str, rows: impl IntoIterator<Item = Vec<String>>) -> Response {
    let mut out = String::from("\u{feff}");
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .map(|cell| {
                // A leading = + - @ would be run as a formula by spreadsheet programs.
                let risky =
                    cell.starts_with(['=', '+', '-', '@', '\t']) && cell.parse::<f64>().is_err();
                let cell = if risky { format!("'{cell}") } else { cell.clone() };
                format!("\"{}\"", cell.replace('"', "\"\""))
            })
            .collect();
        out += &cells.join(",");
        out += "\r\n";
    }
    download(name, "text/csv; charset=utf-8", out)
}
