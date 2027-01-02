//! The same run from the public storage of Open-Meteo. It has a file for every variable, and
//! only the bytes with the needed nodes are taken from it.
//!
//! The files do not have all that the API gives: humidity, pressure at the surface, speed and
//! direction of the wind are calculated here as the API does it.

#[cfg(test)]
mod tests;

use std::ops::Range;

use serde::Serialize;
use url::Url;

use ala::domain::{Sha256Digest, SurfaceNode, UtcInstant, UtcSecond};
use ala::store::Purpose;

use super::{
    AnswerError, CENTRAL, GRID, HOUR_S, LAST_LEAD_H, LoadError, Loader, Node, Place, Received,
    VARIABLES, expected, is_around, lock,
};
use crate::download::{Ask, DownloadError, Part};
use crate::nwp::om::{Array, OmError, Parts, Times};

pub const URL: &str = "https://openmeteo.s3.amazonaws.com/data_run/ecmwf_ifs/";
/// Version of everything that makes the kept bytes from the received ones.
pub(super) const PARSER: &str = "open-meteo-om-1";

pub(in crate::nwp) const IN_FLIGHT: usize = 1;
pub(in crate::nwp) const STARTS_PER_SECOND: u32 = 4;
/// Points of the whole grid.
const GRID_POINTS: u64 = 6_599_680;
/// Any bytes tell the size and the version of a file, these also tell what it is.
const START_BYTES: u64 = 3;
/// A real request takes less than 5 kB.
const REQUEST_MAX_BYTES: u64 = 100_000;
/// A real file costs about 15 kB. What a damaged one asks for must not eat up the budget.
const FILE_MAX_BYTES: u64 = 200_000;
const LEADS: usize = LAST_LEAD_H as usize + 1;
const ZERO_C: f64 = 273.15;

/// The station that the API was asked for when it gave the nodes below.
const KNOWN_STATION: (f64, f64) = (42.53494, 74.528937);
/// Latitude, longitude and height of the nodes as the API has given them on 31.12.2026. The
/// files do not have them. They spare that station its first run from the API, any other one
/// takes the nodes from there.
const NODES: [(f64, f64, f64); 9] = [
    (42.7065, 74.44609, 1569.0),
    (42.636204, 74.469025, 2399.0),
    (42.636204, 74.60177, 2434.0),
    (42.495605, 74.382355, 3608.0),
    (42.495605, 74.51471, 3687.0),
    (42.495605, 74.647064, 3731.0),
    (42.425304, 74.40529, 3400.0),
    (42.425304, 74.537445, 3527.0),
    (42.425304, 74.6696, 3662.0),
];

/// One variable of a run.
struct File {
    name: &'static str,
    /// As the file names it.
    unit: &'static str,
    /// Gusts, precipitation and radiation say nothing about the start of the run.
    first_lead_h: usize,
    /// Outside of it a value is damaged and not rare weather.
    limits: (f64, f64),
}

const fn file(
    name: &'static str,
    unit: &'static str,
    first_lead_h: usize,
    limits: (f64, f64),
) -> File {
    File {
        name,
        unit,
        first_lead_h,
        limits,
    }
}

const FILES: [File; 10] = [
    file("temperature_2m", "°C", 0, (-100.0, 65.0)),
    file("dew_point_2m", "°C", 0, (-120.0, 50.0)),
    file("pressure_msl", "Pa", 0, (85_000.0, 110_000.0)),
    file("wind_u_component_10m", "m/s", 0, (-150.0, 150.0)),
    file("wind_v_component_10m", "m/s", 0, (-150.0, 150.0)),
    file("wind_gusts_10m", "m/s", 1, (0.0, 150.0)),
    file("precipitation", "mm", 1, (0.0, 500.0)),
    file("cloud_cover", "%", 0, (0.0, 100.0)),
    file("shortwave_radiation", "W/m²", 1, (0.0, 1500.0)),
    file("cape", "J/kg", 0, (0.0, 2e4)),
];

/// A file of which some bytes have come.
struct Opened {
    url: Url,
    version: String,
    bytes: u64,
    parts: Parts,
    spent: u64,
    requests: Vec<Piece>,
}

/// What stays of an answer besides its values.
#[derive(Serialize)]
struct Piece {
    offset: u64,
    bytes: usize,
    received_at: String,
    sha256: String,
}

#[derive(Serialize)]
struct FileNote {
    url: String,
    etag: String,
    bytes: u64,
    requests: Vec<Piece>,
}

/// Says where the fields of a run have come from.
#[derive(Serialize)]
struct Description {
    format: &'static str,
    run: String,
    last_used_time: String,
    files: Vec<FileNote>,
}

/// Values of a variable by the node and the lead.
struct Values {
    values: Vec<Vec<Option<f32>>>,
    /// By the lead.
    errors: Vec<f64>,
}

impl Loader {
    /// Asks for the starts of all files of a run. Without one that is gone for good every run
    /// would be awaited for ever, and the API would never replace the files.
    async fn open_all(&self, run: UtcSecond) -> Result<Vec<Opened>, LoadError> {
        let mut opened = Vec::with_capacity(FILES.len());
        for file in &FILES {
            opened.push(self.open(run, file).await?);
        }
        Ok(opened)
    }

    /// Whether the storage has the whole run.
    pub(super) async fn touch(&self, run: UtcSecond) -> Result<(), LoadError> {
        self.open_all(run).await.map(|_| ())
    }

    /// Takes nothing before all files are there: they do not come at the same moment.
    pub(super) async fn receive_files(&self, run: UtcSecond) -> Result<Received, LoadError> {
        let surfaces = self.surfaces()?;
        let opened = self.open_all(run).await?;
        let first_seen = self.clock()?;
        let (mut all, mut files) = (Vec::with_capacity(FILES.len()), Vec::new());
        for (file, mut opened) in FILES.iter().zip(opened) {
            let mut values = self.values(run, file, &mut opened, &surfaces).await;
            if is_replaced(&values) {
                opened = self.open(run, file).await?;
                values = self.values(run, file, &mut opened, &surfaces).await;
            }
            all.push(values?);
            files.push(FileNote {
                url: opened.url.into(),
                etag: opened.version,
                bytes: opened.bytes,
                requests: opened.requests,
            });
        }
        let folder = folder(&self.route.base, run)?;
        let wrong = |source| LoadError::Answer {
            url: folder.to_string(),
            source,
        };
        let heights: Vec<f64> = surfaces.iter().filter_map(|one| one.surface_m).collect();
        // As many as there are names.
        let all: [Values; FILES.len()] = all.try_into().map_err(|_| wrong(AnswerError::Empty))?;
        let all = as_the_api(all, &heights);
        let nodes = surfaces.iter().enumerate().map(|(number, surface)| {
            let values = all.iter().map(|one| one.values[number].clone()).collect();
            let node = Node {
                surface: *surface,
                leads: LAST_LEAD_H + 1,
                values,
            };
            (surface.index, node)
        });
        check(run, &all).map_err(wrong)?;
        let last_used_time = run.checked_add(i64::from(LAST_LEAD_H) * HOUR_S)?;
        let description = serde_json::to_vec(&Description {
            format: "ala-om-run-1",
            run: run.to_string(),
            last_used_time: last_used_time.to_string(),
            files,
        })?;
        Ok(Received {
            nodes: nodes.collect(),
            leads: LAST_LEAD_H + 1,
            errors: all.iter().map(|one| one.errors.clone()).collect(),
            uri: format!("{folder}#requests={}", Sha256Digest::of(&description)),
            description,
            first_seen,
            received_at: self.clock()?.max(first_seen),
        })
    }

    fn clock(&self) -> Result<UtcInstant, LoadError> {
        (self.now)().ok_or(LoadError::Clock)
    }

    /// Nodes in the order of their numbers. Their heights are those that the API has given
    /// last, a new model surface is known only from it. Nodes of another place are never
    /// taken.
    fn surfaces(&self) -> Result<Vec<SurfaceNode>, LoadError> {
        let built_in: Option<Vec<SurfaceNode>> =
            (self.points[CENTRAL] == KNOWN_STATION).then(|| {
                let nodes = NODES.iter().filter_map(|(lat, lon, height)| {
                    Some(SurfaceNode {
                        index: Place::of(*lat, *lon)?.index,
                        lat: *lat,
                        lon: *lon,
                        surface_m: Some(*height),
                    })
                });
                nodes.collect()
            });
        let known = lock(&self.keeper)
            .catalog
            .last_geometry(&self.source, GRID, super::PARSER)?;
        let known = known.map(|geometry| geometry.nodes().to_vec());
        let is_usable = |known: &Vec<SurfaceNode>| {
            let is_here = match &built_in {
                Some(built_in) => {
                    let places = known.iter().map(|node| node.index);
                    places.eq(built_in.iter().map(|node| node.index))
                }
                None => is_around(&self.points, known),
            };
            is_here && known.iter().all(|node| node.surface_m.is_some())
        };
        known
            .filter(is_usable)
            .or(built_in)
            .ok_or(LoadError::NoNodes)
    }

    async fn open(&self, run: UtcSecond, file: &File) -> Result<Opened, LoadError> {
        let url = address(&self.route.base, run, file)?;
        let answer = self.part(&url, 0..START_BYTES, None).await?;
        let (Some(bytes), Some(version)) = (answer.object_bytes, answer.version) else {
            return Err(failed(
                &url,
                OmError::Unsupported("a file without a size and a version"),
            ));
        };
        let mut opened = Opened {
            url,
            version,
            bytes,
            parts: Parts::new(bytes),
            spent: 0,
            requests: Vec::new(),
        };
        self.add(&mut opened, 0, &answer.body)?;
        Ok(opened)
    }

    async fn part(
        &self,
        url: &Url,
        range: Range<u64>,
        version: Option<String>,
    ) -> Result<crate::download::Answer, LoadError> {
        let ask = Ask {
            url: url.clone(),
            part: Some(Part {
                first: range.start,
                last: range.end.saturating_sub(1),
            }),
            version,
            limit: REQUEST_MAX_BYTES,
            purpose: Purpose::Data,
        };
        match self.route.downloader.get(&self.route.provider, &ask).await {
            Ok(answer) => Ok(answer),
            Err(failed) if matches!(failed.error, DownloadError::Missing) => {
                Err(LoadError::Unavailable)
            }
            Err(failed) => Err(LoadError::Download {
                url: url.to_string(),
                source: Box::new(failed),
            }),
        }
    }

    fn add(&self, opened: &mut Opened, offset: u64, body: &[u8]) -> Result<(), LoadError> {
        opened.requests.push(Piece {
            offset,
            bytes: body.len(),
            received_at: self.clock()?.to_string(),
            sha256: Sha256Digest::of(body).to_string(),
        });
        let added = opened.parts.add(offset, body.to_vec());
        added.map_err(|error| failed(&opened.url, error))
    }

    async fn fetch(&self, opened: &mut Opened, range: Range<u64>) -> Result<(), LoadError> {
        opened.spent = opened.spent.saturating_add(range.end - range.start);
        if opened.spent > FILE_MAX_BYTES || range.end - range.start > REQUEST_MAX_BYTES {
            return Err(failed(&opened.url, OmError::TooLarge("the needed part")));
        }
        let version = Some(opened.version.clone());
        let answer = self.part(&opened.url, range.clone(), version).await?;
        self.add(opened, range.start, &answer.body)
    }

    /// Repeats a step of the reading until all bytes for it have come.
    async fn step<T>(
        &self,
        opened: &mut Opened,
        step: impl Fn(&Parts) -> Result<T, OmError>,
    ) -> Result<T, LoadError> {
        loop {
            match step(&opened.parts) {
                Err(OmError::Absent(range)) => self.fetch(opened, range).await?,
                other => return other.map_err(|error| failed(&opened.url, error)),
            }
        }
    }

    async fn values(
        &self,
        run: UtcSecond,
        file: &File,
        opened: &mut Opened,
        surfaces: &[SurfaceNode],
    ) -> Result<Values, LoadError> {
        let array = self
            .step(opened, |parts| Array::read(parts, GRID_POINTS))
            .await?;
        let times = self
            .step(opened, |parts| array.times(parts, run, file.unit))
            .await?;
        let first = first_step(&times, run, file).ok_or_else(|| LoadError::Answer {
            url: opened.url.to_string(),
            source: AnswerError::Hours,
        })?;
        let points: Vec<u64> = surfaces.iter().map(|one| u64::from(one.index)).collect();
        loop {
            let missing = array.missing(&opened.parts, &points);
            let missing = missing.map_err(|error| failed(&opened.url, error))?;
            if missing.is_empty() {
                break;
            }
            for range in missing {
                self.fetch(opened, range).await?;
            }
        }
        let mut values = Vec::with_capacity(points.len());
        for point in points {
            let all = array.values(&opened.parts, point);
            let all = all.map_err(|error| failed(&opened.url, error))?;
            let used = all.into_iter().skip(first).take(LEADS - file.first_lead_h);
            let node: Vec<_> = std::iter::repeat_n(None, file.first_lead_h)
                .chain(used)
                .collect();
            let (low, high) = file.limits;
            let is_wrong = |value: &&f32| !(low..=high).contains(&f64::from(**value));
            if let Some(value) = node.iter().flatten().find(is_wrong) {
                return Err(LoadError::Answer {
                    url: opened.url.to_string(),
                    source: AnswerError::Impossible(f64::from(*value), file.unit),
                });
            }
            values.push(node);
        }
        Ok(Values {
            values,
            errors: vec![array.packing_error(); LEADS],
        })
    }
}

fn is_replaced<T>(result: &Result<T, LoadError>) -> bool {
    matches!(result, Err(LoadError::Download { source, .. })
        if matches!(source.error, DownloadError::Changed))
}

fn failed(url: &Url, error: OmError) -> LoadError {
    LoadError::Answer {
        url: url.to_string(),
        source: error.into(),
    }
}

/// The time is written as in `2026-12-29T00:00:00Z`.
fn folder(base: &Url, run: UtcSecond) -> Result<Url, LoadError> {
    let text = run.to_string();
    let (day, time) = text.split_once('T').ok_or(LoadError::Run)?;
    let hour = time.get(..2).ok_or(LoadError::Run)?;
    base.join(&format!("{}/{hour}00Z/", day.replace('-', "/")))
        .map_err(|_| LoadError::Run)
}

fn address(base: &Url, run: UtcSecond, file: &File) -> Result<Url, LoadError> {
    folder(base, run)?
        .join(&format!("{}.om", file.name))
        .map_err(|_| LoadError::Run)
}

/// Number of the step with the first lead. Up to the last used one all steps have to be an
/// hour long, a sum over three hours must not be taken for that over one.
fn first_step(times: &Times, run: UtcSecond, file: &File) -> Option<usize> {
    let time = |lead_h: usize| run.checked_add(lead_h as i64 * HOUR_S).ok();
    let first = times.step(time(file.first_lead_h)?)?;
    let times = times.all();
    let is_hourly = (file.first_lead_h..LEADS)
        .zip(first..)
        .all(|(lead_h, step)| times.get(step).copied() == time(lead_h));
    let has_start = file.first_lead_h == 0 || first == 0 || times.get(first - 1) == Some(&run);
    (is_hourly && has_start).then_some(first)
}

/// Variables of the API in its order.
fn as_the_api(files: [Values; FILES.len()], heights: &[f64]) -> [Values; VARIABLES.len()] {
    let [
        temperature,
        dew_point,
        sea_level,
        u,
        v,
        gust,
        water,
        cloud,
        light,
        cape,
    ] = files;
    let plain = |one: f64, other: f64| (one - other).abs();
    let around = |one: f64, other: f64| {
        let apart = plain(one, other);
        apart.min(360.0 - apart)
    };
    let humidity = combined(
        (&temperature, &dew_point),
        heights,
        |temperature, dew_point, _| relative_humidity(temperature, dew_point),
        plain,
    );
    let pressure = combined((&sea_level, &temperature), heights, surface_pressure, plain);
    let speed = combined((&u, &v), heights, |u, v, _| u.hypot(v), plain);
    let direction = combined((&u, &v), heights, |u, v, _| wind_direction(u, v), around);
    [
        temperature,
        humidity,
        pressure,
        speed,
        direction,
        gust,
        water,
        cloud,
        light,
        cape,
    ]
}

/// Calculates a variable from two others and the height of the node. Its error is that in
/// the corners of what both may be.
fn combined(
    (one, other): (&Values, &Values),
    heights: &[f64],
    calculate: impl Fn(f64, f64, f64) -> f64,
    apart: impl Fn(f64, f64) -> f64,
) -> Values {
    let mut errors = vec![0.0_f64; LEADS];
    let node = |((one_node, other_node), height): ((&Vec<_>, &Vec<_>), &f64)| {
        let pairs = one_node.iter().zip(other_node).enumerate();
        let values = pairs.map(
            |(lead_h, (first, second)): (usize, (&Option<f32>, &Option<f32>))| {
                let (first, second) = (f64::from((*first)?), f64::from((*second)?));
                let value = calculate(first, second, *height);
                for (sign, other_sign) in [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)] {
                    let corner = calculate(
                        first + sign * one.errors[lead_h],
                        second + other_sign * other.errors[lead_h],
                        *height,
                    );
                    errors[lead_h] = errors[lead_h].max(apart(corner, value));
                }
                Some(value as f32)
            },
        );
        values.collect()
    };
    let values = one.values.iter().zip(&other.values).zip(heights);
    Values {
        values: values.map(node).collect(),
        errors,
    }
}

/// A run with a value that is not good is not kept at all, so that the API can give it as a
/// whole.
fn check(run: UtcSecond, all: &[Values]) -> Result<(), AnswerError> {
    for (number, lead_h, _) in expected(run, LAST_LEAD_H + 1)? {
        let (variable, lead_h) = (&VARIABLES[number], lead_h as usize);
        let values = all[number].values.iter().map(|node| node[lead_h]);
        if let Some(reason) = variable.rejection(&values.collect::<Vec<_>>()) {
            return Err(AnswerError::Values {
                name: variable.name,
                lead_h,
                reason,
            });
        }
    }
    Ok(())
}

/// In percent over liquid water, from °C.
fn relative_humidity(temperature: f64, dew_point: f64) -> f64 {
    let exponent = |celsius: f64| 17.625 * celsius / (243.04 + celsius);
    (100.0 * (exponent(dew_point) - exponent(temperature)).exp()).min(100.0)
}

/// In hPa at the height of the node, from Pa at the sea level and °C at the node.
fn surface_pressure(sea_level: f64, temperature: f64, height: f64) -> f64 {
    sea_level / 100.0 * (1.0 + 0.0065 * height / (temperature + ZERO_C)).powf(-5.255_781_292_87)
}

/// Where the wind comes from, in degrees from the north. That is 360 and not 0, and a calm
/// has 270, as in the API.
fn wind_direction(u: f64, v: f64) -> f64 {
    let degrees = 270.0 - v.atan2(u).to_degrees();
    if degrees > 360.0 {
        degrees - 360.0
    } else {
        degrees
    }
}
