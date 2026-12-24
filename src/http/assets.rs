//! The web interface, compiled into the binary by `build.rs`.

use std::io::Read;

use axum::{
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

use crate::error::Error;

// Each file has its name, whether it is compressed, and its content.
include!(concat!(env!("OUT_DIR"), "/assets.rs"));

pub async fn serve(method: Method, uri: Uri, headers: HeaderMap) -> Response {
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
        return respond(path, file, cache, &headers);
    }
    // The interface has its own router, so every other address is the app.
    match find("index.html") {
        Some(file) => respond("index.html", file, "no-cache", &headers),
        None => (
            StatusCode::NOT_FOUND,
            "This build has no web interface. Run `npm run build` in web/, then build again.\n",
        )
            .into_response(),
    }
}

fn find(path: &str) -> Option<(bool, &'static [u8])> {
    let index = ASSETS.binary_search_by_key(&path, |(name, _, _)| name);
    let (_, compressed, content) = ASSETS[index.ok()?];
    Some((compressed, content))
}

fn respond(
    path: &str,
    (compressed, content): (bool, &'static [u8]),
    cache: &'static str,
    headers: &HeaderMap,
) -> Response {
    let content_type = match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    };
    let described = [
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, cache),
        (header::VARY, "accept-encoding"),
    ];
    if !compressed {
        return (described, content).into_response();
    }
    let accepted = headers.get(header::ACCEPT_ENCODING);
    if accepted.is_some_and(|accepted| accepted.as_bytes().windows(4).any(|w| w == b"gzip")) {
        let encoding = [(header::CONTENT_ENCODING, "gzip")];
        return (described, encoding, content).into_response();
    }
    let mut whole = Vec::new();
    match flate2::read::GzDecoder::new(content).read_to_end(&mut whole) {
        Ok(_) => (described, whole).into_response(),
        Err(err) => Error::Internal(err.to_string()).into_response(),
    }
}
