//! The web interface, compiled into the binary by `build.rs`.

use axum::{
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

use crate::error::Error;

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

pub async fn serve(method: Method, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") {
        return Error::NotFound("This address does not exist.".into()).into_response();
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if let Some(file) = find(path) {
        // Vite puts a hash of the content in these names, so they never change.
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return respond(path, file, cache);
    }
    // The interface has its own router, so every other address is the app.
    match find("index.html") {
        Some(file) => respond("index.html", file, "no-cache"),
        None => (
            StatusCode::NOT_FOUND,
            "This build has no web interface. Run `npm run build` in web/, then build again.\n",
        )
            .into_response(),
    }
}

fn find(path: &str) -> Option<&'static [u8]> {
    ASSETS
        .binary_search_by_key(&path, |(name, _)| name)
        .ok()
        .map(|index| ASSETS[index].1)
}

fn respond(path: &str, file: &'static [u8], cache: &'static str) -> Response {
    let content_type = match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, cache),
        ],
        file,
    )
        .into_response()
}
