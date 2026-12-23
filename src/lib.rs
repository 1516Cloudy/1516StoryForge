pub mod db;
pub mod domain;
pub mod error;
pub mod gradio;
pub mod import;
pub mod jobs;
pub mod models;
pub mod providers;
pub mod writing;

use crate::{
    db::Db,
    error::{ApiError, ApiResult},
};
use axum::{
    extract::{DefaultBodyLimit, Request, State},
    http::{header, Method, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tower_http::services::ServeDir;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub client: reqwest::Client,
    pub data_dir: Arc<PathBuf>,
}

impl AppState {
    pub fn open(path: &Path) -> ApiResult<Self> {
        std::fs::create_dir_all(path.join("media"))?;
        let db = Db::open(&path.join("studio.sqlite3"))?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(180))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("1516StoryForge/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| ApiError::internal("无法初始化 HTTP 客户端"))?;
        Ok(Self {
            db,
            client,
            data_dir: Arc::new(path.to_path_buf()),
        })
    }
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../web/index.html"))
}
async fn javascript() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../web/app.js"),
    )
}
async fn icon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("../desktop/icons/128x128.png").as_slice(),
    )
}
async fn stylesheet() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../web/style.css"),
    )
}
async fn health(State(_): State<AppState>) -> Json<serde_json::Value> {
    Json(
        json!({"status":"ok", "version":env!("CARGO_PKG_VERSION"), "ffmpeg_available": jobs::ffmpeg_available().await}),
    )
}

// Local APIs must not be writable from arbitrary websites opened in the same browser.
async fn same_origin(request: Request, next: Next) -> Response {
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        if let Some(origin) = request.headers().get(header::ORIGIN) {
            let origin = origin
                .to_str()
                .ok()
                .and_then(|s| reqwest::Url::parse(s).ok());
            let host = request
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok());
            let origin_host = origin.as_ref().map(|u| match u.port() {
                Some(port) => format!("{}:{port}", u.host_str().unwrap_or_default()),
                None => u.host_str().unwrap_or_default().to_owned(),
            });
            if origin_host.as_deref() != host {
                return ApiError(StatusCode::FORBIDDEN, "拒绝跨站写入请求".into()).into_response();
            }
        }
        if request
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            == Some("cross-site")
        {
            return ApiError(StatusCode::FORBIDDEN, "拒绝跨站写入请求".into()).into_response();
        }
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response
        .headers_mut()
        .insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; media-src 'self' https: http: blob:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'".parse().unwrap());
    response
}

pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(javascript))
        .route("/icon.png", get(icon))
        .route("/style.css", get(stylesheet))
        .route("/api/health", get(health))
        .merge(domain::router())
        .merge(providers::router())
        .merge(jobs::router())
        .merge(writing::router())
        .nest_service("/media", ServeDir::new(state.data_dir.join("media")))
        .fallback(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error":"请求的资源不存在"})),
            )
        })
        .layer(DefaultBodyLimit::max(12 * 1024 * 1024))
        .layer(middleware::from_fn(same_origin))
        .with_state(state)
}
