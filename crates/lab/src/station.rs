//! Prometheus of the station in the hut.
//!
//! The few minutes of the fixture repeat all the time, so any question about the past
//! has an answer and equal questions have equal answers.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use ala::config::{STATION_INSTANCE, load_edge_in_lab, load_lab};
use ala::domain::UtcInstant;
use ala::node::{READY, log};
use lab::Outcome;
use serde_json::{Value, json};
use url::Url;

const PERIOD_S: i64 = 300;
const MAX_SECONDS: i64 = 2 * 3600;
/// Questions about the time in this file are refused, two numbers of Unix seconds.
const REFUSED: &str = "station.refused";
const TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_MAX_BYTES: u64 = 8192;

pub fn station(lab: &Path, project: &Path, edge: &Path) -> Outcome<Infallible> {
    let settings = load_lab(project, lab)?.node;
    let fixture = settings.fixtures_dir().join("prometheus.synthetic.json");
    let fixture: Value = serde_json::from_slice(&fs::read(fixture)?)?;
    let edge = load_edge_in_lab(project, edge, lab)?;
    let url = edge.node.local.prometheus_url.expose();
    let address: SocketAddr = format!(
        "{}:{}",
        url.host_str().ok_or("no host of the station")?,
        url.port_or_known_default()
            .ok_or("no port of the station")?
    )
    .parse()?;
    let listener = TcpListener::bind(address)?;
    writeln!(io::stdout(), "{READY}")?;
    loop {
        let (stream, _) = listener.accept()?;
        let refused = fs::read_to_string(settings.root.join(REFUSED)).unwrap_or_default();
        let refused: Vec<i64> = refused
            .split_whitespace()
            .filter_map(|number| number.parse().ok())
            .collect();
        if let Err(error) = answer(stream, &fixture, &refused) {
            log("station", format_args!("question is not answered: {error}"));
        }
    }
}

fn answer(mut stream: TcpStream, fixture: &Value, refused: &[i64]) -> Outcome<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut line = String::new();
    let mut reader = BufReader::new((&stream).take(REQUEST_MAX_BYTES));
    reader.read_line(&mut line)?;
    // The client may not see an answer that comes before its request ends.
    let mut header = String::new();
    while reader.read_line(&mut header)? > 2 {
        header.clear();
    }
    let path = line
        .strip_prefix("GET ")
        .and_then(|line| line.split(' ').next())
        .ok_or("not a GET request")?;
    let url = Url::parse("http://station.test")?.join(path)?;
    let (code, body) = match select(&url, fixture, refused) {
        Some(series) => (
            "200 OK",
            json!({"status": "success", "data": {"resultType": "matrix", "result": series}}),
        ),
        None => (
            "400 Bad Request",
            json!({"status": "error", "errorType": "bad_data", "error": "not understood"}),
        ),
    };
    log(
        "station",
        format_args!("{code}: {}", url.query().unwrap_or("")),
    );
    let body = body.to_string();
    write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}

/// Understands only a range of series chosen by their names and the instance.
fn select(url: &Url, fixture: &Value, refused: &[i64]) -> Option<Vec<Value>> {
    if url.path() != "/api/v1/query" {
        return None;
    }
    let parameters: HashMap<_, _> = url.query_pairs().collect();
    let to: UtcInstant = parameters.get("time")?.parse().ok()?;
    let to = to.second().unix();
    if matches!(refused, [from, end] if (*from..*end).contains(&to)) {
        return None;
    }
    let (labels, range) = parameters
        .get("query")?
        .strip_prefix("{__name__=~\"")?
        .split_once("}[")?;
    let seconds: i64 = range.strip_suffix("s]")?.parse().ok()?;
    let (names, instance) = labels.split_once("\",instance=\"")?;
    if !(1..=MAX_SECONDS).contains(&seconds) {
        return None;
    }
    if instance.strip_suffix('"')? != STATION_INSTANCE {
        return Some(Vec::new());
    }
    let mut found = Vec::new();
    for series in fixture["data"]["result"].as_array()? {
        let name = series["metric"]["__name__"].as_str()?;
        if !names.split('|').any(|asked| asked == name) {
            continue;
        }
        let samples: HashMap<i64, &Value> = series["values"]
            .as_array()?
            .iter()
            .filter_map(|sample| Some((sample[0].as_i64()?.rem_euclid(PERIOD_S), &sample[1])))
            .collect();
        let values: Vec<_> = (to - seconds + 1..=to)
            .filter_map(|time| Some(json!([time, samples.get(&time.rem_euclid(PERIOD_S))?])))
            .collect();
        found.push(json!({"metric": series["metric"], "values": values}));
    }
    Some(found)
}
