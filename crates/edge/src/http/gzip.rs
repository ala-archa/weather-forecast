//! Packing of answers. The map goes over plain HTTP, where browsers take nothing better than gzip.

use std::io::{self, Write};

use axum::http::HeaderMap;
use axum::http::header::ACCEPT_ENCODING;
use flate2::Compression;
use flate2::write::GzEncoder;

/// For the files of the page, they are packed once.
pub const PAGE_LEVEL: u32 = 9;
/// For answers that are packed for every request. Higher levels take several times longer and
/// save a few hundred bytes of a layer.
pub const ANSWER_LEVEL: u32 = 5;

pub fn gzip(bytes: &[u8], level: u32) -> io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(level));
    encoder.write_all(bytes)?;
    encoder.finish()
}

/// Whether the client takes gzip. Without the header nothing is known of it, so it does not.
pub fn is_accepted(headers: &HeaderMap) -> bool {
    let codings = headers
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','));
    let mut others = false;
    for coding in codings {
        let mut parts = coding.split(';').map(str::trim);
        let name = parts.next().unwrap_or_default();
        let is_wanted = parts.all(|part| match part.split_once('=') {
            Some((key, quality)) if key.trim().eq_ignore_ascii_case("q") => {
                quality.trim().parse::<f32>().is_ok_and(|q| q > 0.0)
            }
            _ => false,
        });
        if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
            return is_wanted;
        }
        others |= name == "*" && is_wanted;
    }
    others
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn only_a_client_that_takes_gzip_gets_it() {
        let accepted = |values: &[&'static str]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append(ACCEPT_ENCODING, HeaderValue::from_static(value));
            }
            is_accepted(&headers)
        };
        for values in [
            &["gzip"] as &[_],
            &["gzip, deflate, br, zstd"],
            &["deflate,GZIP;q=0.5"],
            &["br", "gzip"],
            &["*"],
            &["x-gzip ; q = 1.0"],
        ] {
            assert!(accepted(values), "{values:?}");
        }
        for values in [
            &[] as &[_],
            &[""],
            &["identity"],
            &["gzip;q=0"],
            &["gzip; Q=0.000, br"],
            &["*, gzip;q=0"],
            &["gzip;q=0, *"],
            &["*;q=0"],
            &["gzip;q=x"],
            &["gzipped"],
        ] {
            assert!(!accepted(values), "{values:?}");
        }
    }
}
