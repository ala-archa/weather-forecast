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

const INDEX: &str = include_str!("../web/index.html");
/// The tab goes before the section that it shares the place with.
#[cfg(feature = "departures")]
const DEPARTURES: [&str; 2] = [
    r#"<section aria-label="Час и точка">"#,
    include_str!("../web/departures.html"),
];

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route(
            "/",
            get(async |headers: HeaderMap| file(HTML, index().as_bytes(), &headers)),
        )
        .route("/assets/{name}", get(asset))
}

#[cfg(not(feature = "departures"))]
fn index() -> &'static str {
    INDEX
}

#[cfg(feature = "departures")]
fn index() -> String {
    let [place, tab] = DEPARTURES;
    INDEX.replacen(place, &format!("{tab}{place}"), 1)
}

async fn asset(Path(name): Path<String>, headers: HeaderMap) -> Result<impl IntoResponse, Refusal> {
    let (content_type, body): (_, &[u8]) = match name.as_str() {
        "app.js" => (SCRIPT, include_bytes!("../web/app.js")),
        "data.js" => (SCRIPT, include_bytes!("../web/data.js")),
        "style.css" => (CSS, include_bytes!("../web/style.css")),
        #[cfg(feature = "departures")]
        "departures.js" => (SCRIPT, include_bytes!("../web/departures.js")),
        #[cfg(feature = "departures")]
        "summary.js" => (SCRIPT, include_bytes!("../web/summary.js")),
        #[cfg(feature = "departures")]
        "departures.css" => (CSS, include_bytes!("../web/departures.css")),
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
