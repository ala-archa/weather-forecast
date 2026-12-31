//! The page of the map, built into the program. It needs nothing from outside.

use axum::Router;
use axum::extract::Path;
use axum::http::header::{CONTENT_SECURITY_POLICY, REFERRER_POLICY};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::IntoResponse;
use axum::routing::get;

use ala::domain::Sha256Digest;

use crate::http::{Refusal, Tag, Tagged};

/// Even a mistake in the page cannot load anything from another address.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
                      img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const SCRIPT: &str = "text/javascript; charset=utf-8";

const INDEX: &[u8] = include_bytes!("../web/index.html");

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route(
            "/",
            get(async |headers: HeaderMap| file(HTML, INDEX, &headers)),
        )
        .route("/assets/{name}", get(asset))
}

async fn asset(Path(name): Path<String>, headers: HeaderMap) -> Result<impl IntoResponse, Refusal> {
    let (content_type, body): (_, &[u8]) = match name.as_str() {
        "app.js" => (SCRIPT, include_bytes!("../web/app.js")),
        "data.js" => (SCRIPT, include_bytes!("../web/data.js")),
        "style.css" => (CSS, include_bytes!("../web/style.css")),
        _ => return Err(Refusal::NOT_FOUND),
    };
    Ok(file(content_type, body, &headers))
}

fn file(content_type: &'static str, body: &[u8], headers: &HeaderMap) -> impl IntoResponse + use<> {
    let tag = Tag::whole(Sha256Digest::of(body));
    let body = (!tag.is_known(headers)).then(|| body.to_vec());
    let security: [(HeaderName, HeaderValue); 2] = [
        (CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY)),
        (REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
    ];
    let page = Tagged {
        tag,
        content_type,
        body,
    };
    (security, page)
}
