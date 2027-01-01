//! The page of the map, built into the program. It needs nothing from outside.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::{CONTENT_SECURITY_POLICY, REFERRER_POLICY};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::IntoResponse;
use axum::routing::get;

use ala::config::DepartureMarks;
use ala::domain::Sha256Digest;
use serde_json::json;

use crate::basemap::Basemap;
use crate::http::{ASK, Form, JPEG, JSON, PAGE_LEVEL, Refusal, Tag, Tagged, gzip};
use crate::place::Place;

/// Even a mistake in the page cannot load anything from another address.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
                      img-src 'self' data:; font-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const SCRIPT: &str = "text/javascript; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";
const FONT: &str = "font/woff2";

/// For an address with the digest of its contents.
const KEEP: &str = "public, max-age=31536000, immutable";

const INDEX: &str = include_str!("../web/index.html");
/// The tab goes before the section that it shares the place with.
const DEPARTURES: [&str; 2] = [
    r#"<section id="hours" aria-label="По часам">"#,
    include_str!("../web/departures.html"),
];

/// Named apart from the other files, because there may be none.
const RELIEF: &str = r#"<link rel="prefetch" href="/assets/relief.jpg">"#;

/// Name, type and contents.
type Source = (&'static str, &'static str, Bytes);

const FILES: &[(&str, &str, &[u8])] = &[
    ("app.js", SCRIPT, include_bytes!("../web/app.js")),
    ("camera.js", SCRIPT, include_bytes!("../web/camera.js")),
    ("data.js", SCRIPT, include_bytes!("../web/data.js")),
    ("map.js", SCRIPT, include_bytes!("../web/map.js")),
    ("plots.js", SCRIPT, include_bytes!("../web/plots.js")),
    ("table.js", SCRIPT, include_bytes!("../web/table.js")),
    ("theme.js", SCRIPT, include_bytes!("../web/theme.js")),
    ("style.css", CSS, include_bytes!("../web/style.css")),
    ("licenses.txt", TEXT, include_bytes!("../web/licenses.txt")),
    (
        "leaflet.js",
        SCRIPT,
        include_bytes!("../web/vendor/leaflet.js"),
    ),
    (
        "leaflet.css",
        CSS,
        include_bytes!("../web/vendor/leaflet.css"),
    ),
    (
        "JetBrainsMono-Regular.woff2",
        FONT,
        include_bytes!("../web/vendor/JetBrainsMono-Regular.woff2"),
    ),
    (
        "JetBrainsMono-Bold.woff2",
        FONT,
        include_bytes!("../web/vendor/JetBrainsMono-Bold.woff2"),
    ),
];
/// Served only together with the tab.
const DEPARTURE_FILES: &[(&str, &str, &[u8])] = &[
    (
        "departures.js",
        SCRIPT,
        include_bytes!("../web/departures.js"),
    ),
    ("summary.js", SCRIPT, include_bytes!("../web/summary.js")),
    (
        "departures.css",
        CSS,
        include_bytes!("../web/departures.css"),
    ),
];

/// The tab of departures is there when its marks are.
pub fn routes<S: Clone + Send + Sync + 'static>(
    place: &Place<'_>,
    basemap: Basemap,
    departures: Option<DepartureMarks>,
) -> Result<Router<S>, Box<dyn Error>> {
    let mut html = html(place, departures)?;
    let tab = departures.map_or(&[][..], |_| DEPARTURE_FILES);
    let own = (FILES.iter().chain(tab))
        .map(|&(name, kind, content)| (name, kind, Bytes::from_static(content)));
    let mut files: Vec<Source> = own.collect();
    files.push(("base.json", JSON, basemap.base));
    match basemap.relief {
        Some(relief) => files.push(("relief.jpg", JPEG, relief)),
        None => html = html.replacen(RELIEF, "", 1),
    }
    let page = Page::new(&html, &files);
    Ok(Router::new()
        .route("/", get(index))
        .route("/assets/{digest}/{name}", get(kept_asset))
        // A tab that was opened before the digests came into the addresses still asks here.
        .route("/assets/{name}", get(asset))
        .with_state(Arc::new(page)))
}

/// The page with the names of the place. What its programs need is inside as well: they do not
/// have to wait for one more answer, and there is none that could fail.
fn html(
    place: &Place<'_>,
    departures: Option<DepartureMarks>,
) -> Result<String, serde_json::Error> {
    // Nothing in the data may end the element that holds it.
    let data = place.json()?.replace('<', "\\u003c");
    let document = departures.map_or_else(|| INDEX.to_owned(), with_tab);
    Ok(document
        .replace("{area}", &escaped(place.area.name))
        .replace("{timezone}", &escaped(place.timezone))
        .replace("{cell_m}", &place.grid.cell_m.to_string())
        // Names have no braces, so nothing in them is taken for a place to fill.
        .replace("{place}", &data))
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;")
}

fn with_tab(marks: DepartureMarks) -> String {
    let DepartureMarks {
        min_gust_ms,
        max_cold_c,
        min_water_mm,
    } = marks;
    let marks = json!({ "gust": min_gust_ms, "cold": max_cold_c, "water": min_water_mm });
    let [place, tab] = DEPARTURES;
    let tab = tab.replace("{marks}", &marks.to_string());
    INDEX.replacen(place, &format!("{tab}{place}"), 1)
}

async fn index(State(page): State<Arc<Page>>, headers: HeaderMap) -> impl IntoResponse {
    page.index.answer(ASK, &headers)
}

async fn asset(
    State(page): State<Arc<Page>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Refusal> {
    Ok(page.file(&name)?.answer(ASK, &headers))
}

/// Files of another build are refused: a tab of that build may not understand the present ones.
async fn kept_asset(
    State(page): State<Arc<Page>>,
    Path((digest, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Refusal> {
    if digest != page.digest {
        return Err(Refusal::NOT_FOUND);
    }
    Ok(page.file(&name)?.answer(KEEP, &headers))
}

/// Everything that the browser reads before it asks for a forecast.
struct Page {
    /// Of all files together, because they name each other.
    digest: String,
    index: File,
    files: Vec<(&'static str, File)>,
}

impl Page {
    fn new(html: &str, sources: &[Source]) -> Self {
        let mut all = String::new();
        let mut files = Vec::with_capacity(sources.len());
        for (name, content_type, content) in sources {
            let file = File::new(content_type, content.clone());
            all.push_str(&format!("{name} {content_type} {}\n", file.digest));
            files.push((*name, file));
        }
        let digest = Sha256Digest::of(all.as_bytes()).to_string();
        let html = html.replace("\"/assets/", &format!("\"/assets/{digest}/"));
        Self {
            index: File::new(HTML, html.into()),
            digest,
            files,
        }
    }

    fn file(&self, name: &str) -> Result<&File, Refusal> {
        let found = self.files.iter().find(|(known, _)| *known == name);
        found.map(|(_, file)| file).ok_or(Refusal::NOT_FOUND)
    }
}

struct File {
    content_type: &'static str,
    digest: Sha256Digest,
    plain: Bytes,
    /// Absent for what is compressed by its nature.
    packed: Option<Bytes>,
}

impl File {
    fn new(content_type: &'static str, plain: Bytes) -> Self {
        let is_text = !matches!(content_type, JPEG | FONT);
        Self {
            content_type,
            digest: Sha256Digest::of(&plain),
            packed: is_text
                .then(|| gzip(&plain, PAGE_LEVEL).ok().map(Bytes::from))
                .flatten(),
            plain,
        }
    }

    fn answer(&self, cache: &'static str, headers: &HeaderMap) -> impl IntoResponse + use<> {
        let tag = Tag::whole(self.digest);
        let (form, body) = match &self.packed {
            Some(packed) => {
                let form = Form::agreed(tag, headers);
                let body = if form.is_packed() {
                    packed
                } else {
                    &self.plain
                };
                (form, body)
            }
            None => (Form::only(tag, headers), &self.plain),
        };
        let security: [(HeaderName, HeaderValue); 2] = [
            (CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY)),
            (REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
        ];
        let page = Tagged {
            body: (!form.is_known()).then(|| body.clone()),
            content_type: self.content_type,
            cache,
            form,
        };
        (security, page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_change_of_the_files_changes_their_addresses() {
        type Plain = (&'static str, &'static str, &'static [u8]);
        let digest = |sources: &[Plain]| {
            let sources = (sources.iter()).map(|&(name, kind, text)| (name, kind, text.into()));
            Page::new("", &sources.collect::<Vec<Source>>()).digest
        };
        let usual: [Plain; 2] = [("a.js", SCRIPT, b"1"), ("b.js", SCRIPT, b"2")];
        let mut all = vec![digest(&usual)];
        for change in [
            ("a.js", SCRIPT, b"3" as &[u8]),
            ("c.js", SCRIPT, b"1"),
            ("a.js", TEXT, b"1"),
        ] {
            all.push(digest(&[change, usual[1]]));
        }
        assert_eq!(all[0], digest(&usual));
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 4);
    }
}
