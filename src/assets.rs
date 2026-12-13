use axum::{
    Router,
    body::Body,
    http::{Response, StatusCode, header},
    routing::get,
};
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "frontend/"]
struct Frontend;

pub fn router(dev_demo: bool) -> Router {
    Router::new()
        .route("/", get(move || async move { index(dev_demo) }))
        .route("/start", get(|| async {
            response(Body::from(r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>ATELIER</title><p id="session-status">正在连接本地工作区。</p><script type="module" src="/session.js"></script></html>"#), "text/html; charset=utf-8")
        }))
        .route("/session.js", get(|| async { asset("session.js", "text/javascript; charset=utf-8") }))
        .route(
            "/styles.css",
            get(|| async { asset("styles.css", "text/css; charset=utf-8") }),
        )
        .route(
            "/app.js",
            get(|| async { asset("app.js", "text/javascript; charset=utf-8") }),
        )
        .route(
            "/jigsaw.js",
            get(|| async { asset("jigsaw.js", "text/javascript; charset=utf-8") }),
        )
        .route(
            "/workbench.js",
            get(|| async { asset("workbench.js", "text/javascript; charset=utf-8") }),
        )
        .route(
            "/model-patches.js",
            get(|| async { asset("model-patches.js", "text/javascript; charset=utf-8") }),
        )
}

fn index(dev_demo: bool) -> Response<Body> {
    let file = Frontend::get("index.html").expect("embedded index.html");
    let html = std::str::from_utf8(&file.data).expect("UTF-8 index.html");
    let flag = if dev_demo {
        "<html data-dev-demo=\"true\" "
    } else {
        concat!(
            "<html data-live=\"true\" data-version=\"",
            env!("CARGO_PKG_VERSION"),
            "\" "
        )
    };
    let body = Body::from(html.replacen("<html ", flag, 1));
    response(body, "text/html; charset=utf-8")
}

fn asset(path: &str, content_type: &'static str) -> Response<Body> {
    match Frontend::get(path) {
        Some(file) => response(Body::from(file.data.into_owned()), content_type),
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .expect("valid response"),
    }
}

fn response(body: Body, content_type: &'static str) -> Response<Body> {
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(body)
        .expect("valid asset response")
}
