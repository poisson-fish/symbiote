//! Only these immutable public assets are eligible for the shell cache.
use super::api::App;
use axum::{Router, http::header, routing::get};
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<App>> {
    let mut router = Router::new();
    let assets: &[(&str, &str, &'static [u8])] = &[
        #[cfg(chat_ui)]
        (
            "/",
            "text/html; charset=utf-8",
            include_bytes!("../../../web/gateway.html"),
        ),
        #[cfg(chat_ui)]
        (
            "/app.js",
            "application/javascript",
            include_bytes!("../../../web/dist/app.js"),
        ),
        #[cfg(chat_ui)]
        (
            "/style.css",
            "text/css",
            include_bytes!("../../../web/dist/style.css"),
        ),
        #[cfg(chat_ui)]
        (
            "/mark.png",
            "image/png",
            include_bytes!("../../../web/dist/mark.png"),
        ),
        #[cfg(chat_ui)]
        (
            "/geist.woff2",
            "font/woff2",
            include_bytes!("../../../web/dist/geist.woff2"),
        ),
        #[cfg(chat_ui)]
        (
            "/licenses.txt",
            "text/plain; charset=utf-8",
            include_bytes!("../../../web/licenses.txt"),
        ),
        #[cfg(not(chat_ui))]
        (
            "/",
            "text/html; charset=utf-8",
            include_bytes!("signin.html"),
        ),
        (
            "/signin.js",
            "application/javascript",
            include_bytes!("signin.js"),
        ),
        #[cfg(not(chat_ui))]
        (
            "/app.js",
            "application/javascript",
            include_bytes!("app.js"),
        ),
        #[cfg(not(chat_ui))]
        ("/style.css", "text/css", include_bytes!("style.css")),
        (
            "/manifest.webmanifest",
            "application/manifest+json",
            include_bytes!("manifest.webmanifest"),
        ),
        #[cfg(chat_ui)]
        (
            "/sw.js",
            "application/javascript",
            concat!("self.chat = true;\n", include_str!("sw.js")).as_bytes(),
        ),
        #[cfg(not(chat_ui))]
        ("/sw.js", "application/javascript", include_bytes!("sw.js")),
        ("/icon-192.png", "image/png", include_bytes!("icon-192.png")),
        ("/icon-512.png", "image/png", include_bytes!("icon-512.png")),
        (
            "/client.wasm",
            "application/wasm",
            include_bytes!(concat!(env!("OUT_DIR"), "/client.wasm")),
        ),
    ];
    for &(path, mime, body) in assets {
        router = router.route(
            path,
            get(move || async move { ([(header::CONTENT_TYPE, mime)], body) }),
        );
    }
    router
}
